// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! CPU Boost and the energy preference (EPP) in sysfs: finding them, and writing every CPU policy or none.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use dk::{Error, Value, json};

use super::io::Io;
use super::limits::{epp_named, epp_number, epp_valid};
use crate::core::device::supported;
use crate::core::{Op, Root};
use crate::diag::{Key, shown};

const CPU: &str = "sys/devices/system/cpu";
pub const UNSUPPORTED_MODEL: &str = "TDP control is available only on the AYANEO 3.";

/// An error's text without the path.
fn reason(error: io::Error) -> String {
    shown(&Error::from(error))
}

/// A CPU that is offline keeps its policy folder, whose files answer ENOENT, EBUSY or ENODEV: such a policy is left
/// out, so the others stay controllable.
fn is_offline(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || matches!(error.raw_os_error(), Some(2 | 16 | 19))
}

/// `<prefix><number>` folders of `parent` by their number.
fn numbered(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(parent).into_iter().flatten().flatten();
    let mut found: Vec<(u32, PathBuf)> = entries
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name.to_str()?.strip_prefix(prefix)?;
            let plain = number.bytes().all(|b| b.is_ascii_digit());
            Some((number.parse().ok().filter(|_| plain)?, entry.path()))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, path)| path).collect()
}

/// One folder for each CPUFreq policy; older kernels have only the CPUs' links to them.
fn policies(root: &Root) -> Vec<PathBuf> {
    let folders = |found: Vec<PathBuf>| Vec::from_iter(found.into_iter().filter(|p| p.is_dir()));
    let found = folders(numbered(&root.path(CPU).join("cpufreq"), "policy"));
    if !found.is_empty() {
        return found;
    }
    let cpus = numbered(&root.path(CPU), "cpu").into_iter();
    let mut seen = HashSet::new();
    let mut found = folders(cpus.map(|cpu| cpu.join("cpufreq")).collect());
    found.retain(|path| seen.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.clone())));
    found
}

/// `leaf` in every policy, all or none.
fn policy_files(root: &Root, leaf: &str, label: &str) -> Result<Vec<PathBuf>, String> {
    let files = policies(root).into_iter().map(|policy| policy.join(leaf));
    let files: Vec<PathBuf> = files.collect();
    match files.iter().filter(|path| path.exists()).count() {
        0 => Ok(vec![]),
        some if some == files.len() => Ok(files),
        _ => Err(format!("{label} is missing from one or more CPU policies")),
    }
}

/// What the files of the CPUs that run say.
fn read_all(io: &dyn Io, paths: Vec<PathBuf>) -> Result<Vec<(PathBuf, String)>, String> {
    let mut found = vec![];
    for path in paths {
        match io.read(&path) {
            Ok(text) => found.push((path, text)),
            Err(error) if is_offline(&error) => {}
            Err(error) => return Err(reason(error)),
        }
    }
    match found.is_empty() {
        true => Err("no online CPU policies".into()),
        false => Ok(found),
    }
}

/// CPU Boost as it is.
#[derive(Clone, Debug, Default)]
pub struct Boost {
    /// It can be read, and so written.
    pub available: bool,
    /// `None`: unknown, or policies differ.
    pub on: Option<bool>,
    pub error: String,
    files: Vec<(PathBuf, String)>,
}

fn boost_of(text: &str) -> Option<bool> {
    match text {
        "1" | "enabled" => Some(true),
        "0" | "disabled" => Some(false),
        _ => None,
    }
}

fn boost_files(root: &Root) -> Result<Vec<PathBuf>, String> {
    if !supported(root) {
        return Err(UNSUPPORTED_MODEL.into());
    }
    // in the kernel's order of preference; Valve's and HHD's kernels have the second
    for global in ["cpufreq/boost", "amd_pstate/cpb_boost"] {
        let path = root.path(CPU).join(global);
        if path.exists() {
            return Ok(vec![path]);
        }
    }
    policy_files(root, "boost", "CPU Boost")
}

impl Boost {
    /// Read it (blocking).
    pub fn read(root: &Root, io: &dyn Io) -> Self {
        let failed = |error: String| Self {
            error,
            ..Self::default()
        };
        let files = match boost_files(root) {
            Ok(files) if files.is_empty() => return Self::default(),
            Ok(files) => files,
            Err(error) => return failed(error),
        };
        let files = read_all(io, files).and_then(|files| {
            let odd = files.iter().find(|(_, text)| boost_of(text).is_none());
            match odd {
                Some((_, text)) => Err(format!("unexpected CPU Boost value {text:?}")),
                None => Ok(files),
            }
        });
        let files = match files {
            Ok(files) => files,
            Err(error) => return failed(format!("CPU Boost state unavailable: {error}")),
        };
        let first = boost_of(&files[0].1);
        let same = files.iter().all(|(_, text)| boost_of(text) == first);
        Self {
            available: true,
            on: first.filter(|_| same),
            error: match same {
                true => String::new(),
                false => "CPU Boost state is inconsistent across policies".into(),
            },
            files,
        }
    }

    /// Switch every policy, or none (blocking); `false`: all were so already.
    pub fn write(op: &Op, io: &dyn Io, on: bool) -> Result<bool, NotWritten> {
        op.require("CPU Boost control")
            .map_err(NotWritten::refused)?;
        let now = Self::read(&op.env.root, io);
        if !now.available {
            return Err(NotWritten::because(now.error, "CPU Boost is unsupported"));
        }
        let files = now.files.into_iter().map(|(path, before)| {
            // kernels differ in the words: answer in the one that was read
            let words = match boost_of(&before).is_some() && before.len() > 1 {
                true => ["disabled", "enabled"],
                false => ["0", "1"],
            };
            File::new(path, before, words[usize::from(on)])
        });
        let same = |a: &str, b: &str| match (boost_of(a), boost_of(b)) {
            (Some(a), Some(b)) => Ok(a == b),
            _ => Err("invalid CPU Boost readback".to_owned()),
        };
        transact(op, io, "CPU Boost", files.collect(), same, |wanted, _| {
            Ok(wanted.to_owned())
        })
    }
}

/// The energy preference as it is.
#[derive(Clone, Debug, Default)]
pub struct Epp {
    /// It can be read, and so written.
    pub available: bool,
    /// `None`: unknown, or policies differ.
    pub value: Option<String>,
    /// The names every policy takes.
    pub names: Vec<String>,
    /// Every policy takes 0 to 255 too.
    pub numbers: bool,
    pub number: Option<u8>,
    pub error: String,
    files: Vec<(PathBuf, String)>,
}

/// The names the kernel offers beside `path`, "custom" among them when it takes numbers.
fn offered(root: &Root, io: &dyn Io, path: &Path) -> Result<Vec<String>, String> {
    const LIST: &str = "energy_performance_available_preferences";
    let own = path.with_file_name(LIST);
    let source = match own.exists() {
        true => own,
        false => root.path(CPU).join("cpufreq").join(LIST),
    };
    if !source.exists() {
        return Err(LIST.into());
    }
    let text = io.read(&source).map_err(reason)?;
    let names: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
    let odd =
        |name: &&String| *name != "custom" && (!epp_valid(name) || epp_number(name).is_some());
    match names.iter().find(odd) {
        Some(odd) => Err(format!("invalid EPP preference {odd:?}")),
        None if names.is_empty() => Err("empty EPP preference list".into()),
        None => Ok(names),
    }
}

impl Epp {
    /// Read it (blocking).
    pub fn read(root: &Root, io: &dyn Io) -> Self {
        let failed = |error: String| Self {
            error,
            ..Self::default()
        };
        let files = match supported(root) {
            true => policy_files(root, "energy_performance_preference", "EPP"),
            false => Err(UNSUPPORTED_MODEL.into()),
        };
        let files = match files {
            Ok(files) if files.is_empty() => return Self::default(),
            Ok(files) => files,
            Err(error) => return failed(error),
        };
        let read = read_all(io, files).and_then(|files| {
            if !files.iter().all(|(_, text)| epp_valid(text)) {
                return Err("unexpected EPP value".into());
            }
            let lists = files.iter().map(|(path, _)| offered(root, io, path));
            Ok((lists.collect::<Result<Vec<_>, _>>()?, files))
        });
        let (lists, files) = match read {
            Ok(read) => read,
            Err(error) => return failed(format!("EPP state unavailable: {error}")),
        };
        let mut names = lists[0].clone();
        names.retain(|name| lists.iter().all(|list| list.contains(name)));
        let numbers = names.iter().any(|name| name == "custom");
        let mut seen = HashSet::new();
        names.retain(|name| name != "custom" && seen.insert(name.clone()));
        if names.is_empty() && !numbers {
            return failed("no EPP preference is supported by every CPU policy".into());
        }
        let first = &files[0].1;
        let number = |text: &str| epp_number(text).or_else(|| epp_named(text));
        let same = files.iter().all(|(_, text)| text == first);
        let number = number(first).filter(|n| files.iter().all(|(_, t)| number(t) == Some(*n)));
        // a name in one policy and its number in another still say the same
        let value = match same {
            true => Some(first.clone()),
            false => number.map(|number| number.to_string()),
        };
        Self {
            available: true,
            error: match value {
                Some(_) => String::new(),
                None => "EPP state is inconsistent across CPU policies".into(),
            },
            value,
            names,
            numbers,
            number,
            files,
        }
    }

    /// Whether this kernel takes the value as it is.
    pub fn takes(&self, value: &str) -> bool {
        match epp_number(value) {
            Some(_) => self.numbers,
            None => self.names.iter().any(|name| name == value),
        }
    }

    /// What is written for a saved value: an older kernel takes names only, so a number becomes the nearest one. The
    /// saved value stays, and is exact again on a newer kernel.
    pub fn nearest(&self, value: &str) -> Option<String> {
        if self.takes(value) {
            return Some(value.to_owned());
        }
        let number = epp_number(value)?;
        let names = self.names.iter();
        let known = names.filter_map(|name| Some((name, epp_named(name)?.abs_diff(number))));
        let (name, _) = known.min_by_key(|(_, distance)| *distance)?;
        Some(name.clone())
    }

    /// Set every policy, or none (blocking); `false`: all were so already.
    pub fn write(op: &Op, io: &dyn Io, value: &str) -> Result<bool, NotWritten> {
        op.require("EPP control").map_err(NotWritten::refused)?;
        let now = Self::read(&op.env.root, io);
        if !now.available {
            return Err(NotWritten::because(now.error, "EPP is unsupported"));
        }
        let Some(value) = now.nearest(value) else {
            return Err(NotWritten::because(
                String::new(),
                "invalid or unsupported EPP value",
            ));
        };
        let files = now.files.iter();
        let files = files.map(|(path, before)| File::new(path.clone(), before.clone(), &value));
        // the word itself counts: "power" where 255 was written is another program's
        let same = |a: &str, b: &str| match epp_valid(a) && epp_valid(b) {
            true => Ok(a == b),
            false => Err("invalid EPP readback".to_owned()),
        };
        // the kernel turns "default", and no other word, into the value of the boot
        let became = |wanted: &str, actual: &str| match wanted == "default" {
            false => Ok(wanted.to_owned()),
            true if now.takes(actual) => Ok(actual.to_owned()),
            true => Err("invalid default EPP readback".to_owned()),
        };
        transact(op, io, "EPP", files.collect(), same, became)
    }
}

/// Why a control was not changed.
#[derive(Debug)]
pub struct NotWritten {
    pub error: String,
    /// Nothing of ours is left in any policy.
    pub restored: bool,
    /// Something was written, also when it was put back.
    pub wrote: bool,
}

impl NotWritten {
    pub fn because(error: String, otherwise: &str) -> Self {
        Self {
            error: match error.is_empty() {
                true => otherwise.to_owned(),
                false => error,
            },
            restored: true,
            wrote: false,
        }
    }

    fn refused(error: Error) -> Self {
        Self::because(shown(&error), "")
    }
}

/// One policy's file in a change.
struct File {
    path: PathBuf,
    before: String,
    wanted: String,
    /// It may hold our value.
    changed: bool,
    /// Its CPU went offline meanwhile.
    offline: bool,
}

impl File {
    fn new(path: PathBuf, before: String, wanted: &str) -> Self {
        Self {
            path,
            before,
            wanted: wanted.to_owned(),
            changed: false,
            offline: false,
        }
    }

    /// `policy1/boost`
    fn name(&self) -> String {
        let mut parts = self.path.iter().rev().map(|part| part.to_string_lossy());
        let (leaf, folder) = (parts.next(), parts.next());
        format!(
            "{}/{}",
            folder.unwrap_or_default(),
            leaf.unwrap_or_default()
        )
    }

    /// Whether its CPU is gone. amd-pstate also refuses a write with EBUSY on a CPU that runs: there it can be read.
    fn gone(&self, io: &dyn Io, error: &io::Error) -> bool {
        is_offline(error) && io.read(&self.path).is_err_and(|error| is_offline(&error))
    }
}

/// Write every file and read it back; when one fails, put back what was written. `false`: nothing had to be written.
fn transact(
    op: &Op,
    io: &dyn Io,
    label: &str,
    mut files: Vec<File>,
    same: impl Fn(&str, &str) -> Result<bool, String>,
    became: impl Fn(&str, &str) -> Result<String, String>,
) -> Result<bool, NotWritten> {
    let written = write_all(io, &mut files, &same, &became);
    let wrote = files.iter().any(|file| file.changed);
    let Err(why) = written else {
        return Ok(wrote);
    };
    // another program's value is not ours to undo, so it does not count as left behind
    let (mut foreign, mut left) = (vec![], vec![]);
    for file in files.iter().rev().filter(|file| file.changed) {
        match put_back(io, file, &same) {
            Ok(true) => {}
            Ok(false) => {
                let text = format!("{} changed externally", file.name());
                // a "default" that was never read back may be the value we see
                match file.wanted == "default" {
                    true => left.push(text),
                    false => foreign.push(text),
                }
            }
            Err(error) => left.push(format!("{} rollback {error}", file.name())),
        }
    }
    let restored = left.is_empty();
    foreign.append(&mut left);
    let end = match foreign.is_empty() {
        true => "previous state restored".to_owned(),
        false => format!("rollback incomplete: {}", foreign.join("; ")),
    };
    op.event("cpu_power_write_failed")
        .warning()
        .detail(&why)
        .with(Key::Restored, restored)
        .repeat()
        .log();
    Err(NotWritten {
        error: format!("{label} write failed: {why}; {end}"),
        restored,
        wrote,
    })
}

fn write_all(
    io: &dyn Io,
    files: &mut [File],
    same: &impl Fn(&str, &str) -> Result<bool, String>,
    became: &impl Fn(&str, &str) -> Result<String, String>,
) -> Result<(), String> {
    for file in files.iter_mut() {
        if same(&file.before, &file.wanted)? {
            continue;
        }
        file.changed = true; // also when the write fails: it may have taken effect
        let written = io.write(&file.path, &file.wanted);
        match written.and_then(|()| io.read(&file.path)) {
            Ok(actual) => {
                file.wanted = became(&file.wanted, &actual)?;
                if !same(&actual, &file.wanted)? {
                    return Err(format!("{} readback mismatch", file.name()));
                }
            }
            Err(error) if file.gone(io, &error) => (file.changed, file.offline) = (false, true),
            Err(error) => return Err(reason(error)),
        }
    }
    // again: another program may have written an earlier policy meanwhile
    for file in files.iter().filter(|file| !file.offline) {
        match io.read(&file.path) {
            Ok(actual) if same(&actual, &file.wanted)? => {}
            Ok(_) => return Err(format!("{} final readback mismatch", file.name())),
            Err(error) if is_offline(&error) => {}
            Err(error) => return Err(reason(error)),
        }
    }
    Ok(())
}

/// `false`: it holds neither our value nor the one before, so it is left alone.
fn put_back(
    io: &dyn Io,
    file: &File,
    same: &impl Fn(&str, &str) -> Result<bool, String>,
) -> Result<bool, String> {
    let failed = |why: String| format!("failed: {why}");
    let gone_or = |error: io::Error| match file.gone(io, &error) {
        true => Ok(true),
        false => Err(failed(reason(error))),
    };
    let now = match io.read(&file.path) {
        Ok(now) => now,
        Err(error) => return gone_or(error),
    };
    if same(&now, &file.before).map_err(failed)? {
        return Ok(true);
    }
    if !same(&now, &file.wanted).map_err(failed)? {
        return Ok(false);
    }
    let written = io.write(&file.path, &file.before);
    match written.and_then(|()| io.read(&file.path)) {
        Ok(now) if same(&now, &file.before).map_err(failed)? => Ok(true),
        Ok(_) => Err("readback mismatch".into()),
        Err(error) => gone_or(error),
    }
}

/// Both controls for the panel, without how a change went.
pub fn status(boost: &Boost, epp: &Epp) -> Value {
    json!({
        "available": boost.available || epp.available,
        "cpu_boost": {
            "available": boost.available,
            "enabled": boost.on,
            "error": boost.error,
        },
        "epp": {
            "available": epp.available,
            "value": epp.value,
            "profiles": epp.names,
            "numeric_supported": epp.numbers,
            "numeric_value": epp.number,
            "error": epp.error,
            "min": 0,
            "max": 255,
        },
    })
}
