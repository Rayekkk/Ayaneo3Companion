// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Copies of what cannot be made again: the factory speaker calibration, display definitions of others.
//!
//! They are in `/home`, which every SteamOS slot shares. Up to 1.4.0 they were in `/var`, which a system update that
//! switches slots leaves behind.

use std::path::PathBuf;

use dk::Error;

use crate::core::Op;
use crate::core::store::{Replace, write_file};

/// Below the root of the file system.
pub const FOLDER: &str = "home/.ayaneo3companion-backups";
const OLD_FOLDER: &str = "var/lib/ayaneo3-companion";
/// Far above the largest of them.
const LIMIT: usize = 1024 * 1024;

/// The folder `name` of the backups, made when it is missing: root's alone, never through a link (blocking).
pub fn private_dir(op: &Op, name: &str) -> Result<PathBuf, Error> {
    op.require("backup folder")?;
    let top = op.env.root.path(FOLDER);
    let folder = top.join(name);
    for folder in [&top, &folder] {
        match std::fs::create_dir(folder) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        if !std::fs::symlink_metadata(folder)?.is_dir() {
            return Err(Error::refusal("the backup folder is not a real folder"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(folder)
}

/// Copy these folders of the old place; what is already there is never replaced and the originals stay. Returns how
/// many files were copied (blocking).
pub fn migrate(op: &Op, names: &[&str]) -> Result<usize, Error> {
    let mut copied = 0;
    for name in names {
        let old = op.env.root.path(OLD_FOLDER).join(name);
        if !std::fs::symlink_metadata(&old).is_ok_and(|info| info.is_dir()) {
            continue;
        }
        let entries: Result<Vec<_>, _> = std::fs::read_dir(old)?.collect();
        let mut entries = entries?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let target = op.env.root.path(FOLDER).join(name).join(entry.file_name());
            if !entry.file_type()?.is_file() || std::fs::symlink_metadata(&target).is_ok() {
                continue;
            }
            let data = dk::fs::read_bytes(&entry.path(), LIMIT, Some(true))?;
            private_dir(op, name)?;
            write_file(&op.diag, &target, &data, Replace::default())?;
            if dk::fs::read_bytes(&target, LIMIT, Some(true))? != data {
                return Err(Error::refusal("a backup could not be copied"));
            }
            copied += 1;
        }
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Name;
    use crate::core::testing::{Scratch, env, op};
    use crate::core::work::Kind;

    const NEW: &str = "home/.ayaneo3companion-backups";

    #[test]
    fn backups_are_copied_out_of_var_once_and_the_originals_stay() {
        let root = Scratch::ayaneo3();
        root.write(
            "var/lib/ayaneo3-companion/audio-calibration/a.bin",
            "factory",
        );
        root.write(
            "var/lib/ayaneo3-companion/display-definition/b.bak",
            "theirs",
        );
        root.write("var/lib/ayaneo3-companion/display-definition/folder/x", "x");
        root.write("var/lib/ayaneo3-companion/other/x", "x");
        let (op, _) = op(&env(&root), Name::Display, Kind::Start);
        let names = ["audio-calibration", "display-definition", "missing"];
        assert_eq!(migrate(&op, &names).unwrap(), 2);
        assert_eq!(
            root.read(&format!("{NEW}/audio-calibration/a.bin")),
            "factory"
        );
        assert_eq!(
            root.read(&format!("{NEW}/display-definition/b.bak")),
            "theirs"
        );
        assert_eq!(
            root.read("var/lib/ayaneo3-companion/audio-calibration/a.bin"),
            "factory"
        );
        for missing in ["other", "missing", "display-definition/folder"] {
            assert!(!root.0.join(NEW).join(missing).exists(), "{missing}");
        }
        root.write(&format!("{NEW}/audio-calibration/a.bin"), "newer");
        assert_eq!(migrate(&op, &names).unwrap(), 0);
        assert_eq!(
            root.read(&format!("{NEW}/audio-calibration/a.bin")),
            "newer"
        );
    }

    #[test]
    fn another_console_gets_no_folder() {
        let root = Scratch::of("AYANEO", "AYANEO 2");
        root.write(
            "var/lib/ayaneo3-companion/audio-calibration/a.bin",
            "factory",
        );
        let (op, _) = op(&env(&root), Name::Audio, Kind::Start);
        assert!(
            migrate(&op, &["audio-calibration"])
                .unwrap_err()
                .is_refusal()
        );
        assert!(!root.0.join(NEW).exists());
    }

    #[cfg(unix)]
    #[test]
    fn folders_are_private_and_never_links() {
        use std::os::unix::fs::PermissionsExt;
        let root = Scratch::ayaneo3();
        let (op, _) = op(&env(&root), Name::Audio, Kind::Work);
        let folder = private_dir(&op, "audio-calibration").unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        private_dir(&op, "audio-calibration").unwrap();
        for folder in [&folder, &root.0.join(NEW)] {
            let mode = std::fs::metadata(folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        let elsewhere = root.0.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.0.join(NEW).join("linked")).unwrap();
        let error = private_dir(&op, "linked").unwrap_err();
        assert!(
            error.is_refusal() && !error.message().contains('/'),
            "{error}"
        );
    }
}
