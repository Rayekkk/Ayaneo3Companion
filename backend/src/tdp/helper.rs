// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! RyzenAdj: one pinned binary in a folder only root can change, checked before every run.

use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use dk::net::Cancel;
use dk::process::{Options, system_env};
use dk::{Error, json};
use tokio::time::Instant;

use super::limits::{Mw, Object};
use crate::core::{Op, Root};
use crate::diag::Key;

/// Not in the plugin's folder, which Decky deletes with every update.
pub const FOLDER: &str = "var/lib/ayaneo3companion-tdp";
pub const BINARY_SHA256: &str = "18a61170efec95d2366355b9dd5c75a961a9e8008d42e3471f4f414a6faec471";
pub const CANCELLED: &str = "RyzenAdj download was cancelled";
const INFO_LIMIT: Duration = Duration::from_secs(3);
const WRITE_LIMIT: Duration = Duration::from_secs(5);
/// How long all runs together may take once the plugin is stopping: each answers within milliseconds or hangs, and the
/// rest has to fit into the time of a stop too.
const STOPPING: Duration = Duration::from_secs(2);
/// What each run gets even then, also a write that a stop meets: cut short, it leaves only some of the limits.
const AT_LEAST: Duration = Duration::from_millis(500);
/// The rows of `--info` the panel and the drift check use, by their exact names: "PPT LIMIT APU" is another limit.
const ROWS: [(&str, &str); 6] = [
    ("STAPM LIMIT", "spl_limit"),
    ("STAPM VALUE", "spl_value"),
    ("PPT LIMIT SLOW", "sppt_limit"),
    ("PPT VALUE SLOW", "sppt_value"),
    ("PPT LIMIT FAST", "fppt_limit"),
    ("PPT VALUE FAST", "fppt_value"),
];

/// Where the binary is and what it must be.
#[derive(Clone)]
pub struct Helper {
    folder: PathBuf,
    sha256: String,
    /// When the time of the stop is over.
    ends: OnceLock<Instant>,
}

/// What a run said; `code` is -1 when it was ended for taking too long.
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Whether `path` is a folder (or a file) that only we, root, can change, and no link.
fn ours(path: &Path, folder: bool) -> bool {
    let Ok(info) = fs::symlink_metadata(path) else {
        return false;
    };
    let kind = match folder {
        true => info.is_dir(),
        false => info.is_file(),
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let me = nix::unistd::geteuid().as_raw();
        kind && info.uid() == me && info.mode() & 0o022 == 0
    }
    #[cfg(not(unix))]
    kind
}

impl Helper {
    pub fn new(root: &Root, sha256: &str) -> Self {
        Self {
            folder: root.path(FOLDER),
            sha256: sha256.to_owned(),
            ends: OnceLock::new(),
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn path(&self) -> PathBuf {
        self.folder.join("ryzenadj")
    }

    /// Whether the pinned binary is there (blocking).
    pub fn verified(&self) -> bool {
        let path = self.path();
        ours(&self.folder, true)
            && ours(&path, false)
            && dk::fs::sha256_file(&path).is_ok_and(|found| found == self.sha256)
    }

    /// Make the folder and take away a binary that is not the pinned one; refused when others can change the folder
    /// (blocking).
    pub fn prepare(&self) -> Result<(), Error> {
        #[cfg_attr(not(unix), allow(unused_mut, reason = "only unix has a mode to set"))]
        let mut make = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
        if let Err(error) = make.create(&self.folder)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        if !ours(&self.folder, true) {
            return Err(Error::refusal(format!(
                "unsafe RyzenAdj directory /{FOLDER}"
            )));
        }
        match fs::remove_file(self.path()) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Put the binary of `archive` in place once its checksum is confirmed; nothing is left behind otherwise
    /// (blocking).
    pub fn install(&self, op: &Op, archive: impl Read, cancel: &Cancel) -> Result<(), Error> {
        let new = self.folder.join(".ryzenadj-new");
        let installed = self.unpack(archive, &new).and_then(|()| {
            if cancel.is_cancelled() {
                return Err(Error::other(CANCELLED));
            }
            Ok(fs::rename(&new, self.path())?)
        });
        if installed.is_err() {
            let _ = fs::remove_file(&new);
        }
        installed?;
        op.event("helper_installed")
            .with(Key::Source, "ryzenadj")
            .with(Key::Outcome, "verified")
            .log();
        Ok(())
    }

    fn unpack(&self, archive: impl Read, new: &Path) -> Result<(), Error> {
        let _ = fs::remove_file(new); // of a download the power ended
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o700);
        let mut file = options.open(new)?;
        if !unpack(flate2::read::GzDecoder::new(archive), "ryzenadj", &mut file)? {
            return Err(Error::refusal("ryzenadj binary not found inside tarball"));
        }
        drop(file); // Linux does not run a file that is open for writing
        let found = dk::fs::sha256_file(new)?;
        if found != self.sha256 {
            return Err(Error::refusal(format!(
                "ryzenadj binary checksum mismatch: got {found}, expected {}",
                self.sha256
            )));
        }
        Ok(())
    }

    /// What is left of the time of the stop, which begins with the first run that asks.
    fn left(&self) -> Duration {
        let ends = *self.ends.get_or_init(|| Instant::now() + STOPPING);
        ends.saturating_duration_since(Instant::now()).max(AT_LEAST)
    }

    /// Run it, only as the pinned binary; `None`: it is not that any more. `grace`: what a stop gives it to finish.
    async fn run(
        &self,
        op: &Op,
        args: &[&str],
        limit: Duration,
        grace: Duration,
    ) -> Result<Option<Ran>, Error> {
        let me = self.clone();
        if !op.blocking(move |_| Ok(me.verified())).await? {
            return Ok(None);
        }
        let path = self.path();
        let path = path.to_string_lossy();
        let argv = [&[&*path], args].concat();
        let options = Options {
            env: Some(system_env(&[("LC_ALL", "C")])),
            ..Options::default()
        };
        let stopped = async {
            let error = op.interrupted().await;
            self.left();
            tokio::time::sleep(grace).await;
            error
        };
        // an undo goes on during a stop, but only as long as that allows
        let late = async {
            op.stop_asked().await;
            tokio::time::sleep(self.left()).await;
        };
        // Dropping the run kills the child (dk::process::run); a stop must not wait for the write limit.
        let result = tokio::select! {
            biased;
            error = stopped => return Err(error),
            () = late => Err(Error::new(dk::process::TIMED_OUT, "timed out")),
            result = op.env.programs.run(&argv, limit, options) => result,
        };
        match result {
            Ok(ran) => Ok(Some(Ran {
                code: ran.returncode,
                stdout: ran.stdout_text(),
                stderr: ran.stderr_text().trim().to_owned(),
            })),
            Err(error) if error.name() == dk::process::TIMED_OUT => {
                op.event("helper_timeout")
                    .warning()
                    .with(Key::Source, "ryzenadj")
                    .with(Key::Stage, "execution")
                    .with(Key::Count, args.len() as i64)
                    .repeat()
                    .log();
                Ok(Some(Ran {
                    code: -1,
                    stdout: String::new(),
                    stderr: "timeout".into(),
                }))
            }
            Err(error) => Err(error),
        }
    }

    /// What `--info` says now; nothing in it where the kernel blocks the SMU's table (SteamOS without `iomem=relaxed`).
    pub async fn info(&self, op: &Op) -> Result<Option<Object>, Error> {
        let ran = self
            .run(op, &["--info"], INFO_LIMIT, Duration::ZERO)
            .await?;
        Ok(ran.map(|ran| match ran.code {
            0 => parse(&ran.stdout),
            _ => Object::new(),
        }))
    }

    /// The one way limits are written. The caller has asked for the model and lowered `target` to what may be written.
    pub async fn write(&self, op: &Op, [spl, sppt, fppt]: Mw) -> Result<Option<Ran>, Error> {
        let args = [
            format!("--stapm-limit={spl}"),
            format!("--slow-limit={sppt}"),
            format!("--fast-limit={fppt}"),
        ];
        let args = args.each_ref().map(String::as_str);
        self.run(op, &args, WRITE_LIMIT, AT_LEAST).await
    }
}

/// The known rows of `| STAPM LIMIT | 30.001 | stapm-limit |`; one whose value is no number is left out.
pub fn parse(text: &str) -> Object {
    let rows = text.lines().filter_map(|line| {
        let mut cells = line.trim().strip_prefix('|')?.split('|').map(str::trim);
        let (name, value) = (cells.next()?, cells.next()?);
        let (_, key) = ROWS
            .iter()
            .find(|(row, _)| name.eq_ignore_ascii_case(row))?;
        let value: f64 = value.parse().ok()?;
        (value.is_finite() && value >= 0.0).then(|| ((*key).to_owned(), json!(value)))
    });
    rows.collect()
}

/// Copy the first regular file called `name`, in any folder of a tar stream, to `out`; `false`: there is none.
/// shortcut: names longer than 100 bytes are not read, until a pinned archive has one.
fn unpack(mut tar: impl Read, name: &str, out: &mut impl Write) -> io::Result<bool> {
    const BLOCK: u64 = 512;
    let mut header = [0; BLOCK as usize];
    loop {
        match tar.read_exact(&mut header) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            result => result?,
        }
        if header.iter().all(|byte| *byte == 0) {
            return Ok(false);
        }
        let field = |range: std::ops::Range<usize>| {
            let bytes = header[range].split(|byte| *byte == 0).next();
            String::from_utf8_lossy(bytes.unwrap_or_default())
                .trim()
                .to_owned()
        };
        let size = u64::from_str_radix(&field(124..136), 8)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid tar header"))?;
        let regular = matches!(header[156], b'0' | 0);
        if regular && field(0..100).rsplit('/').next() == Some(name) {
            return match io::copy(&mut (&mut tar).take(size), out)? == size {
                true => Ok(true),
                false => Err(io::ErrorKind::UnexpectedEof.into()),
            };
        }
        let padded = size.div_ceil(BLOCK).saturating_mul(BLOCK);
        io::copy(&mut (&mut tar).take(padded), &mut io::sink())?;
    }
}
