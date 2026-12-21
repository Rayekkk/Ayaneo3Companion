// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Copies of what the plugin replaces for good (the factory speaker calibration, display definitions): root's own files
//! in `/home`. SteamOS keeps `/var` per system slot, so an update leaves behind what is there; `/home` is shared.

use std::path::{Path, PathBuf};

use dk::Error;
use dk::fs::{Content, WriteOptions};

use crate::core::Root;

/// Where they are, a folder for each kind.
pub const FOLDER: &str = "home/.ayaneo3companion-backups";
/// Where older versions kept them.
const OLD_FOLDER: &str = "var/lib/ayaneo3-companion";
/// Far more than any of them has.
const MAX_BYTES: usize = 16 * 1024 * 1024;

/// The folder for this kind of copy, made for root alone and never reached through a link.
pub fn folder(root: &Root, name: &str) -> Result<PathBuf, Error> {
    let top = root.path(FOLDER);
    let folder = top.join(name);
    for folder in [&top, &folder] {
        match std::fs::symlink_metadata(folder) {
            Ok(info) if info.is_dir() => {}
            Ok(_) => return Err(Error::refusal("the backup folder is not a plain folder")),
            Err(_) => std::fs::create_dir_all(folder)?,
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(folder)
}

/// Copy what older versions kept under these names to [`FOLDER`]; the originals stay, and a copy that is there is never
/// replaced. Returns how many were copied. One that fails does not hold back the others.
pub fn migrate(root: &Root, names: &[&str]) -> Result<usize, Error> {
    let mut copied = 0;
    let mut failed = None;
    for name in names {
        let source = root.path(OLD_FOLDER).join(name);
        if source.is_symlink() || !source.is_dir() {
            continue;
        }
        for item in std::fs::read_dir(source)?.flatten() {
            if !item.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let leaf = item.file_name();
            if std::fs::symlink_metadata(root.path(FOLDER).join(name).join(&leaf)).is_ok() {
                continue;
            }
            let target = folder(root, name).map(|folder| folder.join(&leaf));
            match target.and_then(|target| copy(&item.path(), &target)) {
                Ok(()) => copied += 1,
                Err(error) => failed = Some(error),
            }
        }
    }
    failed.map_or(Ok(copied), Err)
}

fn copy(source: &Path, target: &Path) -> Result<(), Error> {
    let data = dk::fs::read_bytes(source, MAX_BYTES, Some(true))?;
    let options = WriteOptions {
        mode: Some(0o600),
        no_links: Some(true),
        ..WriteOptions::default()
    };
    // atomic: a copy cut short would be taken for a good one at every later start
    dk::fs::write_atomic(target, Content::Bytes(&data), &options)?;
    match dk::fs::read_bytes(target, MAX_BYTES, Some(true))? == data {
        true => Ok(()),
        false => Err(Error::refusal("a backup copy could not be verified")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::Scratch;

    #[test]
    fn old_audio_copies_are_brought_over_once_and_stay_where_they_were() {
        let root = Scratch::new();
        let old = |name: &str| format!("{OLD_FOLDER}/{name}");
        let new = |name: &str| format!("{FOLDER}/{name}");
        root.write(&old("audio-calibration/factory.bin"), "factory");
        root.write(&old("audio-calibration/second.bin"), "second");
        root.write(&old("backups/one"), "one");
        root.write(&old("display-definition/not asked for"), "x");
        root.write(&old("firmware/cirrus/alias"), "x");
        root.write(&new("audio-calibration/second.bin"), "already here");
        let names = ["audio-calibration", "backups", "none"];
        assert_eq!(migrate(&root.root(), &names).unwrap(), 2);
        assert_eq!(root.read(&new("audio-calibration/factory.bin")), "factory");
        let kept = root.read(&new("audio-calibration/second.bin"));
        assert_eq!(kept, "already here");
        assert_eq!(root.read(&new("backups/one")), "one");
        assert_eq!(root.read(&old("backups/one")), "one");
        assert!(!root.0.join(new("display-definition")).exists());
        assert!(!root.0.join(new("firmware")).exists());
        assert_eq!(migrate(&root.root(), &names).unwrap(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_audio_copies_are_for_root_alone_and_never_behind_a_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = Scratch::new();
        root.write(&format!("{OLD_FOLDER}/backups/one"), "one");
        migrate(&root.root(), &["backups"]).unwrap();
        for (path, mode) in [("", 0o700), ("backups", 0o700), ("backups/one", 0o600)] {
            let info = std::fs::metadata(root.0.join(FOLDER).join(path)).unwrap();
            assert_eq!(info.permissions().mode() & 0o777, mode, "{path}");
        }
        std::fs::remove_dir_all(root.0.join(FOLDER)).unwrap();
        let elsewhere = root.0.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        symlink(&elsewhere, root.0.join(FOLDER)).unwrap();
        let error = migrate(&root.root(), &["backups"]).unwrap_err();
        assert_eq!(error.message(), "the backup folder is not a plain folder");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    }

    #[test]
    fn a_definition_copy_above_the_old_limit_is_still_migrated() {
        let root = Scratch::new();
        let content = "x".repeat(20 * 1024);
        root.write(
            &format!("{OLD_FOLDER}/display-definition/screen.lua"),
            &content,
        );
        assert_eq!(migrate(&root.root(), &["display-definition"]).unwrap(), 1);
        assert_eq!(
            root.read(&format!("{FOLDER}/display-definition/screen.lua")),
            content
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_never_writes_outside_the_backup_folder_through_a_link() {
        use std::os::unix::fs::symlink;
        let root = Scratch::new();
        root.write("old/source.bin", "new");
        root.write("elsewhere/victim.bin", "old");
        let source = root.0.join("old/source.bin");
        symlink(root.0.join("elsewhere"), root.0.join("linked")).unwrap();
        let error = copy(&source, &root.0.join("linked/victim.bin")).unwrap_err();
        assert_eq!(error.name(), dk::fs::UNSAFE_PATH);
        assert_eq!(root.read("elsewhere/victim.bin"), "old");
        symlink(
            root.0.join("elsewhere/victim.bin"),
            root.0.join("file-link"),
        )
        .unwrap();
        let error = copy(&source, &root.0.join("file-link")).unwrap_err();
        assert_eq!(error.name(), dk::fs::UNSAFE_PATH);
        assert_eq!(root.read("elsewhere/victim.bin"), "old");
    }
}
