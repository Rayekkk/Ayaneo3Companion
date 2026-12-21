// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! `display-io write|unlink <uid> <gid> <config folder> <file name>`: one change in the user's gamescope scripts.
//!
//! A process of its own that gives root up before it touches anything: the kernel then applies the user's permissions
//! to their whole config tree, and a link planted there cannot lead a write of root elsewhere. The content comes on
//! stdin.

use std::io::Read;

use super::script::MAX_BYTES;

/// Ends with 0, 2 when there is nothing to remove, or 1 for any other failure.
pub fn run(args: &[String], input: impl Read) -> i32 {
    match change(args, input) {
        Ok(()) => 0,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && args[0] == "unlink" => 2,
        Err(_) => 1,
    }
}

#[cfg(not(unix))]
fn change(_args: &[String], _input: impl Read) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(unix)]
fn change(args: &[String], input: impl Read) -> std::io::Result<()> {
    use std::path::Path;

    let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
    let [what, uid, gid, config, name] = args else {
        return Err(invalid());
    };
    let (config, plain) = (Path::new(config), Path::new(name).file_name());
    if !config.is_absolute() || plain.is_none_or(|plain| plain != name.as_str()) {
        return Err(invalid());
    }
    let id = |text: &str| text.parse::<u32>().map_err(|_| invalid());
    become_user(id(uid)?, id(gid)?)?;
    match what.as_str() {
        "write" => {
            let mut data = vec![];
            input.take(MAX_BYTES + 1).read_to_end(&mut data)?;
            if data.len() as u64 > MAX_BYTES {
                return Err(invalid());
            }
            write(config, name, &data)
        }
        "unlink" => unlink(config, name),
        _ => Err(invalid()),
    }
}

/// For good, with no group left of root's. Nothing to do when the plugin itself is no root (a test).
#[cfg(unix)]
fn become_user(uid: u32, gid: u32) -> std::io::Result<()> {
    use nix::unistd::{Gid, Uid, geteuid, setgid, setgroups, setuid};
    if !geteuid().is_root() {
        return Ok(());
    }
    if uid == 0 {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    setgroups(&[])?;
    setgid(Gid::from_raw(gid))?;
    Ok(setuid(Uid::from_raw(uid))?)
}

/// `<config>/gamescope/scripts`; neither of the two may be a link.
#[cfg(unix)]
fn scripts(config: &std::path::Path, create: bool) -> std::io::Result<std::os::fd::OwnedFd> {
    use nix::errno::Errno;
    use nix::fcntl::{OFlag, open, openat};
    use nix::sys::stat::{Mode, mkdirat};

    let folder = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_CLOEXEC;
    if create {
        std::fs::create_dir_all(config)?;
    }
    let mut fd = open(config, folder, Mode::empty())?;
    for name in ["gamescope", "scripts"] {
        if create {
            match mkdirat(&fd, name, Mode::from_bits_truncate(0o755)) {
                Ok(()) | Err(Errno::EEXIST) => {}
                Err(e) => return Err(e.into()),
            }
        }
        fd = openat(&fd, name, folder | OFlag::O_NOFOLLOW, Mode::empty())?;
    }
    Ok(fd)
}

#[cfg(unix)]
fn write(config: &std::path::Path, name: &str, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    use nix::errno::Errno;
    use nix::fcntl::{AtFlags, OFlag, openat, renameat};
    use nix::sys::stat::{Mode, SFlag, fchmod, fstatat};
    use nix::unistd::{UnlinkatFlags, fsync, unlinkat};

    let folder = scripts(config, true)?;
    match fstatat(&folder, name, AtFlags::AT_SYMLINK_NOFOLLOW) {
        Ok(info) if info.st_mode & SFlag::S_IFMT.bits() != SFlag::S_IFREG.bits() => {
            return Err(std::io::Error::other("not a regular file"));
        }
        Ok(_) | Err(Errno::ENOENT) => {}
        Err(e) => return Err(e.into()),
    }
    let temporary = format!(".{name}.{}.tmp", std::process::id());
    let new = OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL | OFlag::O_CLOEXEC;
    let mode = Mode::from_bits_truncate(0o644);
    let file = openat(&folder, temporary.as_str(), new, mode)?;
    let written = (|| {
        fchmod(&file, mode)?; // whatever the umask: gamescope has to read it
        let mut file = std::fs::File::from(file);
        file.write_all(data)?;
        file.sync_all()?;
        renameat(&folder, temporary.as_str(), &folder, name)?;
        Ok(fsync(&folder)?)
    })();
    if written.is_err() {
        let _ = unlinkat(&folder, temporary.as_str(), UnlinkatFlags::NoRemoveDir);
    }
    written
}

#[cfg(unix)]
fn unlink(config: &std::path::Path, name: &str) -> std::io::Result<()> {
    use nix::unistd::{UnlinkatFlags, unlinkat};
    let folder = scripts(config, false)?;
    Ok(unlinkat(&folder, name, UnlinkatFlags::NoRemoveDir)?)
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::core::testing::Scratch;

    const NAME: &str = "a.lua";

    fn helper(what: &str, config: &str, name: &str, data: &[u8]) -> i32 {
        let args = [what, "1000", "1000", config, name].map(String::from);
        run(&args, data)
    }

    #[test]
    fn the_tree_is_made_and_the_file_is_readable_for_all() {
        let root = Scratch::new();
        let config = root.0.join("config");
        let config = config.to_str().unwrap();
        assert_eq!(helper("write", config, NAME, b"one"), 0);
        assert_eq!(helper("write", config, NAME, b"lua"), 0);
        let folder = root.0.join("config/gamescope/scripts");
        assert_eq!(root.read("config/gamescope/scripts/a.lua"), "lua");
        let info = std::fs::metadata(folder.join(NAME)).unwrap();
        assert_eq!(info.permissions().mode() & 0o777, 0o644);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let long = vec![b'x'; MAX_BYTES as usize + 1];
        assert_eq!(helper("write", config, NAME, &long), 1);
        assert_eq!(helper("write", config, NAME, &long[1..]), 0);
        assert_eq!(helper("unlink", config, NAME, b""), 0);
        assert_eq!(helper("unlink", config, NAME, b""), 2);
        for (what, config, name) in [
            ("write", "relative", "x"),
            ("write", config, "../x"),
            ("write", config, ".."),
            ("write", config, ""),
            ("chmod", config, "x"),
        ] {
            assert_eq!(helper(what, config, name, b""), 1, "{what} {config} {name}");
        }
        assert_eq!(run(&[], &b""[..]), 1);
        let args = ["write", "me", "1000", config, NAME].map(String::from);
        assert_eq!(run(&args, &b""[..]), 1);
    }

    #[test]
    fn links_and_what_is_no_file_are_refused() {
        let root = Scratch::new();
        let path = |name: &str| root.0.join(name);
        let config = path("config");
        let write = || helper("write", config.to_str().unwrap(), NAME, b"lua");
        std::fs::create_dir_all(path("elsewhere")).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        symlink(path("elsewhere"), config.join("gamescope")).unwrap();
        assert_eq!(write(), 1);
        assert_eq!(std::fs::read_dir(path("elsewhere")).unwrap().count(), 0);
        std::fs::remove_file(config.join("gamescope")).unwrap();
        let folder = config.join("gamescope/scripts");
        std::fs::create_dir_all(&folder).unwrap();
        root.write("victim", "keep");
        symlink(path("victim"), folder.join(NAME)).unwrap();
        assert_eq!(write(), 1);
        assert_eq!(root.read("victim"), "keep");
        std::fs::remove_file(folder.join(NAME)).unwrap();
        std::fs::create_dir(folder.join(NAME)).unwrap();
        assert_eq!(write(), 1);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    }

    #[test]
    fn a_temporary_file_or_link_already_there_is_not_reused() {
        let root = Scratch::new();
        let config = root.0.join("config");
        let folder = config.join("gamescope/scripts");
        std::fs::create_dir_all(&folder).unwrap();
        let temporary = format!(".{NAME}.{}.tmp", std::process::id());
        let in_folder = format!("config/gamescope/scripts/{temporary}");
        root.write(&in_folder, "stale temporary content");
        assert_eq!(helper("write", config.to_str().unwrap(), NAME, b"lua"), 1);
        assert!(!folder.join(NAME).exists());
        assert_eq!(root.read(&in_folder), "stale temporary content");
        std::fs::remove_file(folder.join(&temporary)).unwrap();
        root.write("victim", "keep this content");
        symlink(root.0.join("victim"), folder.join(&temporary)).unwrap();
        assert_eq!(helper("write", config.to_str().unwrap(), NAME, b"lua"), 1);
        assert!(!folder.join(NAME).exists());
        assert_eq!(root.read("victim"), "keep this content");
        let info = folder.join(&temporary).symlink_metadata().unwrap();
        assert!(info.file_type().is_symlink());
    }
}
