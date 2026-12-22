// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What the guardian, its backup and the plugin's own reading share: the temperature sensors, which other programs run
//! a fan, the lock of the one owner and the files of a session.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use dk::{Error, Map, Value, json};
use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::socket::{MsgFlags, recv, send};

use super::hwmon::{Attributes, Ec, Hwmon, fault, outcome_of, platform_check, retry};
use super::sleep::{Login, SleepGuard};
use crate::core::{Root, device};
use crate::diag::shown;

/// How often the sensors are read, and how long that may take.
pub const SAMPLE_S: f64 = 0.25;
const RUNTIME: &str = "run/ayaneo3companion-fan";

/// The longest waits of a session; tests shorten them.
#[derive(Clone, Copy)]
pub struct Times {
    /// Until a slow fan counts as stalled after its start.
    pub tach_grace: f64,
    /// Until a fan that was told to stop has to stand.
    pub stop_settle: f64,
}

impl Times {
    pub const REAL: Self = Self {
        tach_grace: 12.0,
        stop_settle: 20.0,
    };
}

/// What tests replace: where the files are, the fan's own, and how one of the two processes is started.
pub trait Host: Send + Sync {
    fn root(&self) -> Root;
    fn fan(&self) -> Result<Box<dyn Attributes>, Error> {
        Ok(Box::new(Hwmon::find(&self.root())?))
    }
    /// `fan-guardian` or `fan-backup` with its arguments.
    fn program(&self, role: &str, args: &[String]) -> Command;
    fn sleep(&self) -> Result<Box<dyn SleepGuard>, Error> {
        let bus = self.root().path("run/dbus/system_bus_socket");
        Ok(Box::new(Login::open(&bus)?))
    }
    fn times(&self) -> Times {
        Times::REAL
    }
}

/// The console.
pub struct Console;

impl Host for Console {
    fn root(&self) -> Root {
        Root::system()
    }

    /// This very program through `/proc/self/exe`, which still opens it after Decky deleted the plugin's folder or an
    /// update put another version there: a session never mixes two versions and never misses its backup.
    fn program(&self, role: &str, args: &[String]) -> Command {
        let mut command = Command::new("/proc/self/exe");
        command.arg(role).args(args);
        command
    }
}

/// The fan, on the right console only, behind the lock every process of ours shares. [`own_fan`] made the folder.
pub fn open_fan(host: &dyn Host) -> Result<Ec, Error> {
    let root = host.root();
    platform_check(&root)?;
    let lock = lock_file(&root, "ec.lock", true)?;
    Ok(Ec::new(host.fan()?, lock))
}

/// `flock` without waiting; `false`: someone else has it.
fn try_lock(file: &File) -> Result<bool, Error> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// CLOCK_MONOTONIC in seconds: the same clock in every process, which the session's files rely on.
pub fn monotonic() -> f64 {
    use nix::time::{ClockId, clock_gettime};
    let now = clock_gettime(ClockId::CLOCK_MONOTONIC).map(Duration::from);
    now.unwrap_or_default().as_secs_f64()
}

/// For a session that starts: a bus or login1 that fails now may just be restarting, so it is worth a retry.
pub fn protection(host: &dyn Host) -> Result<Box<dyn SleepGuard>, Error> {
    host.sleep().map_err(|error| match outcome_of(&error) {
        "pause" => error,
        _ => retry(shown(&error)),
    })
}

/// In a process without an event loop.
pub fn sleep(seconds: f64) {
    std::thread::sleep(Duration::from_secs_f64(seconds));
}

/// Whether there is something to read (also an end) within this many seconds.
pub fn readable(fd: BorrowedFd, seconds: f64) -> Result<bool, Error> {
    any_readable(&[fd], seconds)
}

/// The same for any of these.
pub fn any_readable(fds: &[BorrowedFd], seconds: f64) -> Result<bool, Error> {
    let ms = (seconds.max(0.0) * 1000.0).ceil() as i32;
    let timeout = PollTimeout::try_from(ms).unwrap_or(PollTimeout::ZERO);
    let fds = fds.iter().map(|fd| PollFd::new(*fd, PollFlags::POLLIN));
    match poll(&mut fds.collect::<Vec<_>>(), timeout) {
        Ok(count) => Ok(count > 0),
        Err(Errno::EINTR) => Ok(false),
        Err(errno) => Err(os(errno)),
    }
}

pub fn os(errno: Errno) -> Error {
    Error::os(Some(errno as i32), "")
}

/// The packets between the plugin and the guardian (a SEQPACKET socket, one JSON object each, never waiting).
pub struct Channel(pub OwnedFd);

impl Channel {
    pub fn pair() -> Result<(Self, Self), Error> {
        use nix::sys::socket::{AddressFamily, SockFlag, SockType, socketpair};
        let (family, kind) = (AddressFamily::Unix, SockType::SeqPacket);
        let (a, b) = socketpair(family, kind, None, SockFlag::SOCK_CLOEXEC).map_err(os)?;
        Ok((Self(a), Self(b)))
    }

    pub fn send(&self, value: &Value) -> Result<(), Error> {
        let flags = MsgFlags::MSG_DONTWAIT | MsgFlags::MSG_NOSIGNAL;
        send(self.0.as_raw_fd(), value.to_string().as_bytes(), flags).map_err(os)?;
        Ok(())
    }

    /// The next packet; `None`: the other side is gone.
    pub fn receive(&self) -> Result<Option<Vec<u8>>, Error> {
        let mut data = vec![0; 16384];
        let count = recv(self.0.as_raw_fd(), &mut data, MsgFlags::MSG_DONTWAIT).map_err(os)?;
        data.truncate(count);
        Ok((count > 0).then_some(data))
    }

    /// Nothing more will be sent: the guardian releases the fan and ends.
    pub fn finish(&self) -> Result<(), Error> {
        use nix::sys::socket::{Shutdown, shutdown};
        shutdown(self.0.as_raw_fd(), Shutdown::Write).map_err(os)
    }

    pub fn readable(&self, seconds: f64) -> Result<bool, Error> {
        readable(self.0.as_fd(), seconds)
    }
}

/// The APU's two temperature sensors, kept open.
pub struct Sensors {
    files: Vec<(&'static str, File)>,
    /// About the last reading, for a fault's record.
    pub last: Map<String, Value>,
}

/// What both sensors said, in °C.
#[derive(Clone)]
pub struct Temperatures(Vec<(&'static str, f64)>);

impl Temperatures {
    pub fn highest(&self) -> f64 {
        self.0.iter().map(|(_, t)| *t).fold(f64::MIN, f64::max)
    }

    pub fn to_json(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .map(|(k, t)| ((*k).into(), json!(t)))
                .collect(),
        )
    }
}

#[cfg(test)]
thread_local! {
    /// A slow device for the next sensor read on this thread only, so other tests are not delayed.
    static SLOW_SENSOR_READ: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// Test seam: the next sensor read on this thread takes `delay` longer.
#[cfg(test)]
pub(crate) fn delay_next_sensor_read(delay: Duration) {
    SLOW_SENSOR_READ.with(|slot| slot.set(Some(delay)));
}

#[cfg(test)]
fn slow_sensor_read() {
    if let Some(delay) = SLOW_SENSOR_READ.with(|slot| slot.take()) {
        std::thread::sleep(delay);
    }
}

impl Sensors {
    /// A device that goes away while they are listed (a graphics card being unplugged) is worth another try.
    pub fn open(root: &Root) -> Result<Self, Error> {
        Self::find(root).map_err(|error| match error.is_os() {
            true => retry(format!("APU temperature sensors: {}.", error.shown())),
            false => error,
        })
    }

    fn find(root: &Root) -> Result<Self, Error> {
        let (mut cpus, mut gpus) = (vec![], vec![]);
        for entry in std::fs::read_dir(root.path("sys/class/hwmon"))? {
            let folder = entry?.path();
            match std::fs::read_to_string(folder.join("name"))?.trim() {
                "k10temp" => cpus.push(folder),
                "amdgpu" => gpus.push(folder),
                _ => {}
            }
        }
        if gpus.len() > 1 {
            // an external card is an amdgpu too; the driver shows the VDDNB rail only for graphics inside an APU
            gpus.retain(|folder| {
                std::fs::read_to_string(folder.join("in1_label")).is_ok_and(|l| l.trim() == "vddnb")
            });
            if gpus.is_empty() {
                return Err(fault("Ambiguous APU temperature sensors."));
            }
        }
        if cpus.len() > 1 || gpus.len() > 1 {
            return Err(fault("Ambiguous APU temperature sensors."));
        }
        let (Some(cpu), Some(gpu)) = (cpus.pop(), gpus.pop()) else {
            return Err(retry("Both independent APU sensors are required."));
        };
        Ok(Self {
            files: vec![
                ("k10temp", File::open(cpu.join("temp1_input"))?),
                ("amdgpu", File::open(gpu.join("temp1_input"))?),
            ],
            last: Map::new(),
        })
    }

    pub fn read(&mut self) -> Result<Temperatures, Error> {
        let began = monotonic();
        self.last = Map::new();
        self.note("sensor_started_at", json!(began));
        let values = self.read_all();
        #[cfg(test)]
        slow_sensor_read();
        let finished = monotonic();
        self.note("sensor_finished_at", json!(finished));
        self.note("acquisition_ms", json!((finished - began) * 1000.0));
        let values = values?;
        if finished - began > SAMPLE_S {
            self.note("code", json!("sensor_acquisition_timeout"));
            return Err(retry("Stale/slow APU temperature acquisition."));
        }
        Ok(values)
    }

    fn note(&mut self, key: &str, value: Value) {
        self.last.insert(key.into(), value);
    }

    fn read_all(&mut self) -> Result<Temperatures, Error> {
        let mut values = vec![];
        for i in 0..self.files.len() {
            let name = self.files[i].0;
            self.note("sensor_name", json!(name));
            self.note("code", json!("sensor_io"));
            let mut data = [0; 64];
            let count = self.files[i].1.read_at(&mut data, 0);
            let count = count.map_err(|_| retry("APU temperature read failed."))?;
            self.note("code", json!("sensor_value_format"));
            let text = String::from_utf8_lossy(&data[..count]);
            let raw: i64 = text.trim().parse().map_err(|_| {
                Error::new(dk::INVALID, "The APU temperature is not a whole number.")
            })?;
            let temperature = raw as f64 / 1000.0;
            let channel = match name {
                "k10temp" => "cpu_temperature",
                _ => "gpu_temperature",
            };
            self.note(channel, json!(temperature));
            self.note("code", json!("sensor_range"));
            if !(10.0..=105.0).contains(&temperature) {
                return Err(fault("Invalid APU temperature reading."));
            }
            values.push((name, temperature));
        }
        self.last.shift_remove("code");
        self.last.shift_remove("sensor_name");
        Ok(Temperatures(values))
    }
}

/// Programs that run a fan curve of their own on systems like SteamOS.
const CONTROLLERS: [&str; 4] = ["jupiter-fan-control", "hhd", "ayaneo-fan", "fancontrol"];
/// The kernel cuts a process's name there.
const COMM: usize = 15;

/// Whether a process is one of them: by its own name and the program, script or module it runs, never by what else is
/// in its command line (the log a viewer shows, the service a tool asks for).
pub fn runs_a_fan(comm: &str, cmdline: &[u8]) -> bool {
    let (comm, cmdline) = (comm.trim(), String::from_utf8_lossy(cmdline));
    let mut args = cmdline.split('\0');
    let program = args.next().unwrap_or_default();
    let cut = |marker: &str| marker.get(..COMM) == Some(comm);
    let named = CONTROLLERS.iter().any(|m| is(comm, m) || cut(m));
    named || ours(program) || script(program, args)
}

/// A name of this controller, also as a file or with more behind it (`fancontrol.py`, `ayaneo-fan-control`). The
/// controller hhd has tools beside it that drive nothing (`hhd-ui`).
fn is(name: &str, marker: &str) -> bool {
    let rest = name.strip_prefix(marker);
    rest.is_some_and(|rest| {
        rest.is_empty() || rest.starts_with('.') || marker != "hhd" && rest.starts_with(['-', '_'])
    })
}

/// Whether a path is a controller's program or lies in its folder.
fn ours(path: &str) -> bool {
    path.split('/')
        .any(|part| CONTROLLERS.iter().any(|marker| is(part, marker)))
}

/// Whether an interpreter runs a controller's script or module.
fn script<'a>(program: &str, mut args: impl Iterator<Item = &'a str>) -> bool {
    let name = program.rsplit('/').next().unwrap_or_default();
    let python = name.starts_with("python");
    if !python && !["sh", "bash", "dash"].contains(&name) {
        return false;
    }
    while let Some(arg) = args.next() {
        // short options can be joined (`-um`)
        let last = match arg.starts_with('-') && !arg.starts_with("--") {
            true => arg.chars().last(),
            false => None,
        };
        match last {
            Some('m') if python => return args.next().is_some_and(ours),
            Some('c') => return false,
            Some('W' | 'X') if python => drop(args.next()),
            None if !arg.starts_with('-') => return ours(arg),
            _ => {}
        }
    }
    false
}

/// Refuse while another program drives the fan; before a session and every reading of the plugin. Writing to sysfs
/// leaves no open file, so only the programs themselves tell; later the readback catches a foreign writer.
pub fn check_owners(root: &Root) -> Result<(), Error> {
    let began = Instant::now();
    let own = root.path(&format!("proc/{}", std::process::id()));
    for folder in device::processes(root).filter(|folder| *folder != own) {
        // one that is gone by now drives nothing
        let read = |name: &str| std::fs::read(folder.join(name)).unwrap_or_default();
        if runs_a_fan(&String::from_utf8_lossy(&read("comm")), &read("cmdline")) {
            return Err(fault("Another app is controlling the fan."));
        }
        if began.elapsed() > Duration::from_millis(500) {
            return Err(retry("Fan ownership scan exceeded its time budget."));
        }
    }
    Ok(())
}

fn own_uid() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn private_folder(path: &Path) -> Result<(), Error> {
    match DirBuilder::new().mode(0o700).create(path) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => Ok(()),
    }
}

fn lock_file(root: &Root, name: &str, create: bool) -> Result<File, Error> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(create).mode(0o600);
    options.custom_flags(OFlag::O_NOFOLLOW.bits());
    Ok(options.open(root.path(RUNTIME).join(name))?)
}

/// The lock of the one owner of the fan: held by a session and its backup until the fan is back with the firmware, and
/// by the plugin for a moment while it reads.
pub fn own_fan(root: &Root) -> Result<File, Error> {
    let folder = root.path(RUNTIME);
    private_folder(&folder)?;
    let info = std::fs::symlink_metadata(&folder)?;
    if !info.is_dir() || info.uid() != own_uid() || info.mode() & 0o7777 != 0o700 {
        return Err(fault("Unsafe fan runtime directory."));
    }
    let file = lock_file(root, "owner.lock", true)?;
    let info = file.metadata()?;
    if !info.is_file() || info.uid() != own_uid() || info.nlink() != 1 {
        return Err(fault("Unsafe fan ownership file."));
    }
    match try_lock(&file) {
        Ok(true) => Ok(file),
        _ => Err(retry(
            "Another Fan Control instance still owns fan recovery.",
        )),
    }
}

/// Whether surely no session and no backup lives, so nobody can still write a receipt.
pub fn fan_unowned(root: &Root) -> bool {
    match lock_file(root, "owner.lock", false) {
        Ok(file) => try_lock(&file) == Ok(true),
        Err(e) => e.errno() == Some(Errno::ENOENT as i32),
    }
}

/// Replace a JSON file in `/run` (memory, written all the time): no fsync on the way of the fan.
fn replace(path: &Path, value: &Value) -> Result<(), Error> {
    let temporary = path.with_file_name(format!(".write-{}", dk::fs::token(6)));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let written = options
        .open(&temporary)
        .and_then(|mut file| file.write_all(value.to_string().as_bytes()))
        .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    Ok(written?)
}

/// The files of one session in `/run`: `pulse.json` (the owner lives), `owned-target.json`, `reason.json` (why it
/// ended: the first cause wins) and the markers `armed` (the override is ours), `stop` (no more targets) and
/// `hard-max` (the backup set full speed). Beside it `last.json` and `last-fault.json` outlive it.
pub struct Files {
    runtime: PathBuf,
    folder: PathBuf,
    pub session: String,
}

impl Files {
    /// A new session, with the owner's lock held: what killed ones left is removed.
    pub fn create(root: &Root) -> Result<Self, Error> {
        let runtime = root.path(RUNTIME);
        for entry in std::fs::read_dir(&runtime)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with("session-") {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        let session = format!("session-{}", dk::fs::token(6));
        let folder = runtime.join(&session);
        DirBuilder::new().mode(0o700).create(&folder)?;
        Ok(Self {
            runtime,
            folder,
            session,
        })
    }

    /// The one of the process that started this backup.
    pub fn of(root: &Root, session: &str) -> Self {
        let runtime = root.path(RUNTIME);
        Self {
            folder: runtime.join(session),
            runtime,
            session: session.into(),
        }
    }

    pub fn has(&self, marker: &str) -> bool {
        self.folder.join(marker).exists()
    }

    pub fn mark(&self, marker: &str) -> Result<(), Error> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false).mode(0o600);
        options.open(self.folder.join(marker))?;
        Ok(())
    }

    pub fn unmark(&self, marker: &str) -> Result<(), Error> {
        match std::fs::remove_file(self.folder.join(marker)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub fn write(&self, name: &str, value: Value) -> Result<(), Error> {
        replace(&self.folder.join(name), &value)
    }

    pub fn read(&self, name: &str) -> Result<Value, Error> {
        let data = std::fs::read(self.folder.join(name))?;
        serde_json::from_slice(&data).map_err(|e| Error::new(dk::INVALID, e.to_string()))
    }

    pub fn own_target(&self, pct: i64) -> Result<(), Error> {
        self.write("owned-target.json", json!({ "pct": pct }))
    }

    /// The target both processes agreed on last.
    pub fn owned_target(&self) -> Result<i64, Error> {
        let owned = self.read("owned-target.json")?;
        let pct = owned.get("pct").and_then(Value::as_i64);
        pct.ok_or_else(|| fault("The owned fan target is unreadable."))
    }

    pub fn pulse(&self, active: bool, target: i64) -> Result<(), Error> {
        let pulse = json!({"monotonic": monotonic(), "active": active, "target": target});
        self.write("pulse.json", pulse)
    }

    /// The receipt of the latest session.
    pub fn last(&self, value: Value) -> Result<(), Error> {
        replace(&self.runtime.join("last.json"), &value)
    }

    /// Why a session first failed, with the readings of that moment. Never delays the release.
    pub fn record_fault(
        &self,
        reason: &str,
        stage: &str,
        outcome: &str,
        mut sample: Map<String, Value>,
    ) {
        let path = self.runtime.join("last-fault.json");
        let known = std::fs::symlink_metadata(&path).is_ok_and(|i| i.is_file() && i.len() < 8192);
        if known
            && let Ok(data) = std::fs::read(&path)
            && let Ok(old) = serde_json::from_slice::<Value>(&data)
            && old["session"] == json!(self.session)
        {
            return;
        }
        sample.retain(|_, value| value.is_number() || value.is_string());
        let reason: String = reason.chars().take(512).collect();
        let _ = replace(
            &path,
            &json!({"session": self.session, "reason": reason, "stage": stage, "outcome": outcome,
                "monotonic": monotonic(), "sample": sample}),
        );
    }

    pub fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// The firmware has the fan, seen with the owner's lock held: what a killed session left is gone, so a duty that is set
/// later is not its own. Without room in `/run` its receipt stays as it was.
pub fn note_automatic(root: &Root) {
    let mut last = last_session(root);
    if last.is_empty() || last.get("automatic") == Some(&json!(true)) {
        return;
    }
    for (key, value) in [
        ("active", json!(false)),
        ("automatic", json!(true)),
        ("monotonic", json!(monotonic())),
    ] {
        last.insert(key.into(), value);
    }
    let _ = replace(&root.path(RUNTIME).join("last.json"), &Value::Object(last));
}

/// `last.json` of this boot (`/run` does not survive one); empty when there is none.
pub fn last_session(root: &Root) -> Map<String, Value> {
    let data = std::fs::read(root.path(RUNTIME).join("last.json")).unwrap_or_default();
    match serde_json::from_slice(&data) {
        Ok(Value::Object(receipt)) => receipt,
        _ => Map::new(),
    }
}
