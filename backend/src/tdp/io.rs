// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The edge to the machine that a test has to make fail: the kernel's CPU files and the download of RyzenAdj. Programs
//! go through [`crate::core::Programs`].

use std::fs::File;
use std::future::Future;
use std::io;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use dk::Error;
use dk::net::{Cancel, Options, Redirects};

/// RyzenAdj 0.19.0 as its authors built it. A new version needs both checksums (the binary's is in `helper.rs`).
pub const ARCHIVE_URL: &str = "https://github.com/FlyGoat/RyzenAdj/releases/download/v0.19.0/ryzenadj-manylinux_2_28-x86_64.tar.gz";
pub const ARCHIVE_SHA256: &str = "d04547f111c6af3e40d3f210468adb884561618ddade0b640d90e50c88d03444";
/// GitHub answers a release file with a redirect to its storage.
const HOSTS: [&str; 3] = [
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

pub trait Io: Send + Sync {
    /// A small file without the space around it.
    fn read(&self, path: &Path) -> io::Result<String>;
    fn write(&self, path: &Path, value: &str) -> io::Result<()>;
    /// RyzenAdj's archive, its checksum confirmed, as a file without a name in `folder`.
    fn archive<'a>(
        &'a self,
        folder: &'a Path,
        cancel: Cancel,
    ) -> Pin<Box<dyn Future<Output = Result<File, Error>> + 'a>>;
}

/// The console itself.
pub struct RealIo;

pub fn archive_options(cancel: Cancel) -> Options<'static> {
    Options {
        redirects: Redirects::To(HOSTS[1..].iter().map(|host| (*host).to_owned()).collect()),
        deadline: Duration::from_secs(60),
        cancel: Some(cancel),
        limit: 32 << 20,
        ..Options::hosts(&HOSTS)
    }
}

impl Io for RealIo {
    fn read(&self, path: &Path) -> io::Result<String> {
        Ok(std::fs::read_to_string(path)?.trim().to_owned())
    }

    fn write(&self, path: &Path, value: &str) -> io::Result<()> {
        std::fs::write(path, value)
    }

    fn archive<'a>(
        &'a self,
        folder: &'a Path,
        cancel: Cancel,
    ) -> Pin<Box<dyn Future<Output = Result<File, Error>> + 'a>> {
        Box::pin(async move {
            let options = archive_options(cancel);
            let file = dk::net::spool(ARCHIVE_URL, folder, Some(ARCHIVE_SHA256), &options, None);
            Ok(file.await?)
        })
    }
}
