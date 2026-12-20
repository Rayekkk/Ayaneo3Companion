// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! InputPlumber's half of the key binding: a capability map that gives LC, RC, LC1 and RC1 a button each.
//!
//! InputPlumber sorts its maps by file name and takes the last one of an id, so ours has the name of the stock map and
//! wins from /etc. Only a file this plugin made is ever replaced or removed, and a link never followed.

use std::path::PathBuf;
use std::time::Duration;

use dk::Error;
use dk::fs::{Content, WriteOptions};
use dk::process::Options;

use crate::core::Op;

const MAP: &str = "etc/inputplumber/capability_maps.d/ayaneo_type7.yaml";
/// Names only this plugin ever used: a whole device definition and two maps of early versions.
const OLD_NAMES: [&str; 3] = [
    "etc/inputplumber/devices.d/01-ayaneo3-companion.yaml",
    "etc/inputplumber/capability_maps.d/01-ayaneo3-companion-aya7.yaml",
    "etc/inputplumber/capability_maps.d/ayaneo3-companion.yaml",
];
const MARKER: &[u8] = b"# Managed by AYANEO 3 Companion\n";
/// The map from before there was a marker.
const UNMARKED: &str = "a01579e9efc1a9e785412c3c9f6f6882814e97ba112cc76c4c530f37a8b44402";
const LIMIT: usize = 1024 * 1024;

/// Files of ours and what was in them.
pub type Files = Vec<(PathBuf, Vec<u8>)>;

fn refusal(text: &str) -> Error {
    Error::refusal(text)
}

/// Without Windows line ends, which a checkout can bring.
fn lines(data: Vec<u8>) -> Vec<u8> {
    let mut data = data.into_iter().peekable();
    let mut out = vec![];
    while let Some(byte) = data.next() {
        if byte != b'\r' || data.peek() != Some(&b'\n') {
            out.push(byte);
        }
    }
    out
}

fn read(path: &std::path::Path) -> Result<Vec<u8>, Error> {
    dk::fs::read_bytes(path, LIMIT, Some(true))
}

fn ours(op: &Op) -> Result<Vec<u8>, Error> {
    Ok(lines(read(
        &op.env.plugin.join("assets/ayaneo3-companion.yaml"),
    )?))
}

fn marked(data: &[u8]) -> bool {
    let head = &data[..data.len().min(256)];
    head.windows(MARKER.len()).any(|part| part == MARKER) || dk::fs::sha256(data) == UNMARKED
}

/// The files there are of this plugin.
pub fn owned(op: &Op) -> Files {
    let file = |name: &str| {
        let path = op.env.root.path(name);
        read(&path).ok().map(|data| (path, data))
    };
    let map = file(MAP).filter(|(_, data)| marked(&lines(data.clone())));
    map.into_iter()
        .chain(OLD_NAMES.iter().filter_map(|name| file(name)))
        .collect()
}

/// Whether the current map is in place.
pub fn installed(op: &Op) -> bool {
    let map = read(&op.env.root.path(MAP));
    map.is_ok_and(|map| ours(op).is_ok_and(|ours| ours == map))
}

/// Whether the map is in place and nothing of an older version beside it.
pub fn current(op: &Op) -> bool {
    installed(op) && owned(op).len() == 1
}

/// Refuse what is not this plugin's to change; `replace`: the map is about to be written.
pub fn admit(op: &Op, replace: bool) -> Result<(), Error> {
    for name in [MAP].iter().chain(&OLD_NAMES) {
        let info = std::fs::symlink_metadata(op.env.root.path(name));
        if info.is_ok_and(|info| info.is_symlink()) {
            return Err(refusal("refusing a symlinked InputPlumber override"));
        }
    }
    let map = op.env.root.path(MAP);
    if replace && map.exists() && !owned(op).iter().any(|(path, _)| *path == map) {
        return Err(refusal("another aya7 InputPlumber override already exists"));
    }
    Ok(())
}

fn write(path: &std::path::Path, data: &[u8]) -> Result<(), Error> {
    let options = WriteOptions {
        mode: Some(0o644),
        no_links: Some(true),
        folder_mode: Some(0o755),
        ..Default::default()
    };
    dk::fs::write_atomic(path, Content::Bytes(data), &options).map(drop)
}

/// Put the map in place and take older ones away.
pub fn install(op: &Op) -> Result<(), Error> {
    op.require("key-binding setup")?;
    admit(op, true)?;
    let map = op.env.root.path(MAP);
    write(&map, &ours(op)?)?;
    for (path, _) in owned(op) {
        if path != map {
            std::fs::remove_file(path)?;
        }
    }
    match installed(op) {
        true => Ok(()),
        false => Err(refusal("the InputPlumber map was not kept")),
    }
}

/// Take every file of this plugin away; `false`: there was none.
pub fn remove(op: &Op) -> Result<bool, Error> {
    let files = owned(op);
    for (path, _) in &files {
        std::fs::remove_file(path)?;
    }
    Ok(!files.is_empty())
}

/// Have exactly these files again; what could not be done.
pub fn put_back(op: &Op, files: &Files) -> Vec<Error> {
    let mut failures = vec![];
    for (path, _) in owned(op) {
        if !files.iter().any(|(kept, _)| *kept == path) {
            failures.extend(std::fs::remove_file(path).err().map(Error::from));
        }
    }
    for (path, data) in files {
        let foreign = path.exists() && !owned(op).iter().any(|(owned, _)| owned == path);
        let result = match foreign {
            true => Err(refusal("the override changed outside Companion")),
            false => write(path, data),
        };
        failures.extend(result.err());
    }
    failures
}

/// InputPlumber reads its maps when it starts. `wait`: until it has.
pub async fn restart_input_plumber(op: &Op, wait: bool) -> Result<(), Error> {
    let waits = ["/usr/bin/systemctl", "restart", "inputplumber"];
    let queues = [waits[0], "--no-block", waits[1], waits[2]];
    let argv: &[&str] = if wait { &waits } else { &queues };
    let limit = Duration::from_secs(20);
    // Dropping the run kills the child (dk::process::run); a stop must not wait for the restart limit.
    let done = tokio::select! {
        biased;
        error = op.interrupted() => return Err(error),
        done = op.env.programs.run(argv, limit, Options::default()) => done,
    };
    match done {
        Ok(done) if done.returncode == 0 => Ok(()),
        _ => Err(refusal("InputPlumber could not be restarted")),
    }
}
