// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The definition of the OLED for gamescope: which file is whose, what the running gamescope loaded, and the copies of
//! definitions it replaced.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use dk::Error;

use super::user_file;
use crate::backups;
use crate::core::device::processes;
use crate::core::root::read_text;
use crate::core::store::{Replace, write_file};
use crate::core::{Account, Op, Root};

pub const NAME: &str = "ayaneo.ayaneo3.oled.lua";
pub const OURS: &[u8] = include_bytes!("../../../assets/ayaneo.ayaneo3.oled.lua");
/// The first line of every version since 1.2.0.
const MARKER: &[u8] = b"-- Managed by AYANEO 3 Companion\n";
/// The versions before the marker.
const OLD_VERSIONS: [&str; 2] = [
    "98de33235379f187b9d0eeb1460016b71fbc808c7cecff574774bbae64a130d4",
    "f52b721078df6336855c543da325a908477382cd8f313d395a7eabf1ad9f0b21",
];
pub const MAX_BYTES: u64 = 32 * 1024;
/// Its folder among the backups.
pub const BACKUPS: &str = "display-definition";
/// Which gamescope loaded which definition of ours, for the next start of the plugin: every update takes the file away
/// and writes it anew, so its time says nothing then. In `/run`: it is true only for this boot's gamescope.
const LOADED: &str = "run/ayaneo3companion-display";
/// `/proc/<pid>/stat` counts in these on every x86 Linux (`USER_HZ`).
const TICKS_PER_SECOND: u64 = 100;

/// In the user's own folder, which SteamOS updates keep.
pub fn path(user: &Account) -> PathBuf {
    user.home.join(".config/gamescope/scripts").join(NAME)
}

/// Where releases up to 1.2.0 put it; a SteamOS update wipes it.
fn old_path(root: &Root) -> PathBuf {
    let folder = root.path("etc/gamescope/scripts/00-gamescope/displays");
    folder.join(NAME)
}

/// Whether SteamOS describes this display itself; ours would only override that.
pub fn native(root: &Root) -> bool {
    let folder = root.path("usr/share/gamescope/scripts/00-gamescope/displays");
    std::fs::metadata(folder.join(NAME)).is_ok_and(|info| info.is_file())
}

/// With the line ends of Linux.
fn lines(data: &[u8]) -> Vec<u8> {
    let next = data.iter().skip(1).map(Some).chain([None]);
    let pairs = data.iter().zip(next);
    let kept = pairs.filter(|pair| *pair != (&b'\r', Some(&b'\n')));
    kept.map(|(byte, _)| *byte).collect()
}

/// Whether this plugin wrote it, in any version.
fn is_owned(data: &[u8]) -> bool {
    let data = lines(data);
    data.starts_with(MARKER) || OLD_VERSIONS.contains(&dk::fs::sha256(&data).as_str())
}

/// What is in the place of a definition.
pub struct Found {
    pub exists: bool,
    pub link: bool,
    /// `None` also when it cannot be read safely.
    pub data: Option<Vec<u8>>,
}

impl Found {
    /// With `owner` only that user's file is read: another's was planted there.
    pub fn at(path: &Path, owner: Option<u32>) -> Self {
        let info = std::fs::symlink_metadata(path);
        Self {
            exists: info.is_ok(),
            link: info.is_ok_and(|info| info.is_symlink()),
            data: read(path, owner),
        }
    }

    /// The user's own definition.
    pub fn of(user: &Account) -> Self {
        Self::at(&path(user), Some(user.uid))
    }

    /// Ours, in any version.
    pub fn owned(&self) -> bool {
        self.data.as_deref().is_some_and(is_owned)
    }

    /// Ours as this version has it.
    pub fn current(&self) -> bool {
        self.data.as_deref().is_some_and(|data| lines(data) == OURS)
    }

    /// Somebody else's.
    pub fn conflict(&self) -> bool {
        self.exists && !self.owned()
    }
}

fn read(path: &Path, owner: Option<u32>) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = user_file(path, owner, false).ok()??;
    let mut data = vec![];
    file.take(MAX_BYTES + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= MAX_BYTES).then_some(data)
}

/// Whether the old place still has one of ours.
pub fn old_one(root: &Root) -> bool {
    Found::at(&old_path(root), None).owned()
}

/// Remove ours from the old place.
pub fn remove_old(op: &Op) -> Result<(), Error> {
    op.require("display definition")?;
    if old_one(&op.env.root) {
        std::fs::remove_file(old_path(&op.env.root))?;
    }
    Ok(())
}

/// The definition of somebody else that ours replaced last.
/// deliberate: also one the user deleted since; telling the two apart could lose one that has to come back.
pub fn replaced(op: &Op) -> Option<Vec<u8>> {
    let folder = op.env.root.path(backups::FOLDER).join(BACKUPS);
    let mut copies: Vec<_> = std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let ours = name.starts_with(&format!("{NAME}-")) && name.ends_with(".bak");
            // 1.5.0 wrote local time into the name, so the file's own time comes first
            ours.then_some((entry.metadata().ok()?.modified().ok()?, name, entry.path()))
        })
        .collect();
    copies.sort();
    let mut data = copies
        .iter()
        .rev()
        .filter_map(|(_, _, path)| read(path, None));
    data.find(|data| !is_owned(data))
}

/// Keep a copy of somebody else's definition before it is replaced.
pub fn keep(op: &Op, data: &[u8]) -> Result<(), Error> {
    if replaced(op).as_deref() == Some(data) {
        return Ok(());
    }
    let stamp = dk::time::iso(dk::time::now_secs());
    let stamp = stamp.replace(['-', ':', 'Z'], "").replace('T', "-");
    let name = format!("{NAME}-{stamp}-{}.bak", &dk::fs::sha256(data)[..12]);
    let copy = backups::folder(&op.env.root, BACKUPS)?.join(name);
    let how = Replace {
        strict_sync: true, // it is the only copy from here on
        ..Replace::default()
    };
    write_file(&op.diag, &copy, data, how)?;
    match read(&copy, None).as_deref() == Some(data) {
        true => Ok(()),
        false => Err(Error::refusal(
            "the existing display definition could not be backed up",
        )),
    }
}

/// One run of gamescope: no other has this number and start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Session {
    pid: u32,
    ticks: u64,
}

impl Session {
    /// What [`LOADED`] says when this run loaded the definition as this version has it.
    fn loaded_ours(self) -> String {
        format!("{} {} {}", self.pid, self.ticks, dk::fs::sha256(OURS))
    }
}

/// What is known about the running gamescope. It reads definitions only when it starts.
#[derive(Default)]
pub struct Gamescope {
    last: Option<u32>,
    /// The run that loaded our definition.
    loaded: Option<Session>,
}

impl Gamescope {
    /// The run, and when it began.
    fn running(&mut self, root: &Root) -> Option<(Session, SystemTime)> {
        let uptime = read_text(&root.path("proc/uptime"), 512).ok()?;
        let uptime: f64 = uptime.split_whitespace().next()?.parse().ok()?;
        let uptime = Duration::try_from_secs_f64(uptime).ok()?;
        let known = self.last.map(|pid| root.path(&format!("proc/{pid}")));
        let session = known.into_iter().chain(processes(root)).find_map(session);
        self.last = session.map(|session| session.pid);
        let session = session?;
        let began = Duration::from_millis(session.ticks * (1000 / TICKS_PER_SECOND));
        Some((session, SystemTime::now().checked_sub(uptime)? + began))
    }

    /// Note whether the run loaded our definition; before anything moves a copy of it.
    pub fn remember(&mut self, root: &Root, user: &Account) {
        self.look(root, user);
    }

    fn look(&mut self, root: &Root, user: &Account) -> Option<Session> {
        let (session, began) = self.running(root)?;
        let places = [(path(user), Some(user.uid)), (old_path(root), None)];
        let loaded = places.iter().any(|(path, owner)| {
            let written = std::fs::symlink_metadata(path).and_then(|info| info.modified());
            written.is_ok_and(|written| written <= began) && Found::at(path, *owner).current()
        });
        if self.loaded != Some(session) {
            let note = root.path(LOADED);
            if loaded {
                // when this fails, the next update asks for a restart that is not needed
                let _ = std::fs::write(note, session.loaded_ours());
                self.loaded = Some(session);
            } else if read_text(&note, 512) == Ok(session.loaded_ours()) {
                self.loaded = Some(session);
            }
        }
        Some(session)
    }

    /// Whether the run shows another definition than the files now ask for. Not knowing is no reason to ask for a
    /// restart.
    pub fn restart_needed(&mut self, root: &Root, user: &Account, installed: bool) -> bool {
        let session = self.look(root, user);
        session.is_some() && (self.loaded == session) != installed
    }
}

fn session(process: PathBuf) -> Option<Session> {
    if read_text(&process.join("comm"), 64).ok()? != "gamescope-wl" {
        return None;
    }
    let stat = read_text(&process.join("stat"), 4096).ok()?;
    // the name in brackets may hold anything; the start is the 20th field after it
    let ticks = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
    Some(Session {
        pid: process.file_name()?.to_str()?.parse().ok()?,
        ticks: ticks.parse().ok()?,
    })
}
