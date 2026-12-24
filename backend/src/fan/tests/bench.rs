// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! A console in a folder, for the tests with real processes: files play the `ayaneo_ec` device, and markers in `test/`
//! make things go wrong.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use dk::{Error, Value};
use nix::sys::signal::{SigSet, Signal, kill};
use nix::unistd::Pid;

use crate::core::Root;
use crate::core::testing::Scratch;
use crate::fan::client::Client;
use crate::fan::hwmon::{Attributes, Hwmon, fault, pause, pct_for};
use crate::fan::policy::{BALANCED, Curve, expected_rpm};
use crate::fan::sleep::{Login, SleepGuard};
use crate::fan::system::{Host, Times, fan_unowned, monotonic, sleep};
use crate::fan::{Watchdog, backup, guardian};

/// 30 % at the model's 45 °C.
pub const CURVE: Curve = [
    [0, 30],
    [20, 30],
    [35, 30],
    [50, 30],
    [65, 30],
    [80, 35],
    [90, 55],
    [100, 100],
];
/// What the firmware's own curve runs at.
pub const AUTOMATIC_RPM: i64 = 2100;
const FAN: &str = "sys/class/hwmon/hwmon5";

/// The same speed up to 85 °C.
pub fn flat(pct: i64, last: i64) -> Curve {
    let mut curve = BALANCED.map(|[t, _]| [t, pct]);
    curve[7][1] = last;
    curve
}

/// Ask again and again: another process decides when.
pub fn until(seconds: f64, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = monotonic() + seconds;
    while !condition() {
        if monotonic() > deadline {
            return false;
        }
        sleep(0.02);
    }
    true
}

/// `/proc/<pid>/stat` from the state on.
pub fn stat(pid: i32) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields = stat.rsplit_once(") ")?.1.split(' ');
    Some(fields.map(str::to_owned).collect())
}

/// Set in a process that a test started.
static WORKER: OnceLock<()> = OnceLock::new();

#[derive(Clone)]
struct Fake {
    folder: PathBuf,
    /// The guardian, not its backup or the plugin.
    owner: bool,
}

impl Fake {
    fn marker(&self, name: &str) -> PathBuf {
        self.folder.join("test").join(name)
    }

    fn marked(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.marker(name)).ok()
    }

    /// The test program, copied to where starting it is quick; a copy that may be deleted when the test asks for one.
    fn binary(&self) -> PathBuf {
        static COPY: OnceLock<(File, PathBuf)> = OnceLock::new();
        // by another process: a child of ours could still hold a file open for writing, which then cannot run
        let copy = |to: PathBuf| {
            let mut cp = Command::new("cp");
            let copied = cp.arg(std::env::current_exe().unwrap()).arg(&to).status();
            assert!(copied.unwrap().success());
            to
        };
        if self.marked("own-program").is_some() {
            return copy(self.folder.join("plugin/backend"));
        }
        let shared = || {
            let name = format!("fan-test-{}", std::process::id());
            let path = copy(std::env::temp_dir().join(name));
            let file = File::open(&path).unwrap();
            std::fs::remove_file(path).unwrap(); // runs without its name, so nothing is left behind
            let path = format!("/proc/{}/fd/{}", std::process::id(), file.as_raw_fd());
            (file, path.into())
        };
        COPY.get_or_init(shared).1.clone()
    }
}

impl Host for Fake {
    fn root(&self) -> Root {
        Root::at(&self.folder)
    }

    fn fan(&self) -> Result<Box<dyn Attributes>, Error> {
        if self.owner && self.marked("delete-program").is_some() {
            std::fs::remove_dir_all(self.folder.join("plugin")).unwrap();
        }
        Ok(Box::new(FakeFan {
            files: Hwmon::find(&self.root())?,
            fake: self.clone(),
            writes: 0,
        }))
    }

    fn program(&self, role: &str, args: &[String]) -> Command {
        let mut command = match WORKER.get() {
            Some(()) => Command::new("/proc/self/exe"), // as the real one does
            None => Command::new(self.binary()),
        };
        let worker = "fan::tests::bench::worker";
        command.args(["--exact", worker, "--ignored", "--test-threads=1"]);
        command.arg(&self.folder).arg(role).args(args);
        command
    }

    fn sleep(&self) -> Result<Box<dyn SleepGuard>, Error> {
        if self.marked("sleep-in-progress").is_some() {
            return Err(pause("Sleep is preparing; fan control remains off."));
        }
        if self.marked("no-bus").is_some() {
            return Ok(Box::new(Login::open(Path::new("/nowhere/bus"))?));
        }
        let mine = self.marker(&format!("inhibitor-{}", std::process::id()));
        std::fs::write(&mine, "")?;
        Ok(Box::new(FakeSleep(self.clone(), mine)))
    }

    fn times(&self) -> Times {
        let time = |name: &str, real: f64| match self.marked(name) {
            Some(seconds) => seconds.parse().unwrap(),
            None => real,
        };
        Times {
            tach_grace: time("tach-grace", Times::REAL.tach_grace),
            stop_settle: time("stop-settle", Times::REAL.stop_settle),
        }
    }
}

struct FakeSleep(Fake, PathBuf);

impl SleepGuard for FakeSleep {
    fn check(&mut self) -> Result<(), Error> {
        match self.0.marked("prepare-sleep") {
            Some(_) => Err(pause("Suspend requested before sleep")),
            None => Ok(()),
        }
    }
}

impl Drop for FakeSleep {
    fn drop(&mut self) {
        if attribute(&self.0.folder, "pwm1_enable") != 2 {
            std::fs::write(self.0.marker("slept-with-a-duty"), "").unwrap();
        }
        std::fs::remove_file(&self.1).unwrap();
    }
}

/// A value of the device; a writer may just have emptied the file, which sysfs never shows.
fn attribute(folder: &Path, name: &str) -> i64 {
    loop {
        let text = std::fs::read_to_string(folder.join(FAN).join(name)).unwrap();
        if let Ok(value) = text.trim().parse() {
            return value;
        }
    }
}

/// The device as measured on the console, but the fan follows at once.
struct FakeFan {
    files: Hwmon,
    fake: Fake,
    writes: u32,
}

impl FakeFan {
    fn get(&mut self, name: &str) -> i64 {
        self.files.read(name).unwrap().parse().unwrap()
    }

    /// In the middle of a transaction.
    fn hang(&self) -> Result<(), Error> {
        if let Some(seconds) = self.fake.marked("hang").filter(|_| self.fake.owner) {
            std::fs::remove_file(self.fake.marker("hang"))?;
            sleep(seconds.parse().unwrap());
        }
        Ok(())
    }

    fn die(&self, marker: &str, signal: Signal) {
        let position = self.fake.marked(marker).filter(|_| self.fake.owner);
        if position.is_some_and(|n| n.parse::<u32>().unwrap() == self.writes) {
            kill(Pid::this(), signal).unwrap();
        }
    }
}

impl Attributes for FakeFan {
    fn read(&mut self, name: &str) -> Result<String, Error> {
        self.hang()?;
        let refused =
            |mode: String| mode == attribute(&self.fake.folder, "pwm1_enable").to_string();
        if name == "pwm1" && self.fake.marked("no-duty").is_some_and(refused) {
            return Err(std::io::Error::from_raw_os_error(5).into()); // EIO
        }
        if name != "fan1_input" {
            return self.files.read(name);
        }
        if self.fake.owner {
            let looks = self.fake.marked("looks").map_or(0, |n| n.parse().unwrap());
            std::fs::write(self.fake.marker("looks"), (looks + 1_u32).to_string())?;
        }
        if let Some(rpm) = self.fake.marked("tach") {
            return Ok(rpm);
        }
        let pct = pct_for(self.get("pwm1"));
        let rpm = match self.get("pwm1_enable") {
            2 => AUTOMATIC_RPM,
            _ if pct < 10 => 0,
            _ => expected_rpm(pct).round() as i64,
        };
        Ok(rpm.to_string())
    }

    fn write(&mut self, name: &str, value: i64) -> Result<(), Error> {
        self.hang()?;
        let failures = self.fake.marked("release-fails");
        let failures = failures.map_or(0, |n| n.parse::<u32>().unwrap());
        match name {
            "pwm1_enable" if value == 2 && failures > 0 => {
                std::fs::write(
                    self.fake.marker("release-fails"),
                    (failures - 1).to_string(),
                )?;
                return Err(fault("Transient EC error"));
            }
            "pwm1_enable" => self.files.write(name, value)?,
            // ignored while the firmware drives the fan, else kept in whole percent
            "pwm1" if self.get("pwm1_enable") != 1 => {}
            "pwm1" => self.files.write(name, value * 100 / 255 * 255 / 100)?,
            _ => panic!("a write to {name}"),
        }
        self.writes += 1;
        self.die("kill-after-write", Signal::SIGKILL);
        self.die("term-after-write", Signal::SIGTERM);
        Ok(())
    }
}

/// Not a test: what the test program does when it was started as one of the processes.
#[test]
#[ignore = "started by the other tests"]
fn worker() {
    let args: Vec<String> = std::env::args().collect();
    let Some(at) = args.iter().position(|arg| arg == "--test-threads=1") else {
        return;
    };
    let [folder, role, args @ ..] = &args[at + 1..] else {
        return;
    };
    // A test runs beside the main thread of its program, which would end with a SIGTERM. Started once more with the
    // signal blocked, every thread has it so; the real processes have one thread only.
    let mut term = SigSet::empty();
    term.add(Signal::SIGTERM);
    if !SigSet::thread_get_mask().unwrap().contains(Signal::SIGTERM) {
        term.thread_block().unwrap();
        let all = std::env::args().map(|arg| CString::new(arg).unwrap());
        nix::unistd::execv(c"/proc/self/exe", &all.collect::<Vec<_>>()).unwrap();
    }
    WORKER.set(()).unwrap();
    let host = Fake {
        folder: folder.into(),
        owner: role == "fan-guardian",
    };
    let code = match role.as_str() {
        "fan-guardian" => guardian::run(&host, args),
        "fan-backup" => backup::run(&host, args),
        // the plugin that gets killed
        "plugin" => {
            let client = Client::new(Arc::new(host.clone()));
            client.start().unwrap();
            client.configure(true, &CURVE).unwrap();
            std::fs::write(host.marker("plugin-runs"), "").unwrap();
            loop {
                client.pump().unwrap();
                sleep(0.05);
            }
        }
        _ => 2,
    };
    std::process::exit(code);
}

/// A console at 45 °C, its fan with the firmware.
pub struct Bench {
    pub scratch: Scratch,
    fake: Fake,
}

impl Bench {
    pub fn new() -> Self {
        let scratch = Scratch::ayaneo3();
        for folder in ["test", "plugin", "run", "proc"] {
            std::fs::create_dir_all(scratch.0.join(folder)).unwrap();
        }
        for (file, text) in [
            ("sys/class/hwmon/hwmon0/name", "k10temp\n"),
            ("sys/class/hwmon/hwmon1/name", "amdgpu\n"),
            ("sys/class/hwmon/hwmon5/name", "ayaneo_ec\n"),
            // after a start of the console: a duty from before, which the firmware does not use
            ("sys/class/hwmon/hwmon5/pwm1_enable", "2\n"),
            ("sys/class/hwmon/hwmon5/pwm1", "201\n"),
            ("sys/class/hwmon/hwmon5/fan1_input", "2100\n"),
        ] {
            scratch.write(file, text);
        }
        let fake = Fake {
            folder: scratch.0.clone(),
            owner: false,
        };
        let bench = Self { scratch, fake };
        bench.heat(45, 44);
        bench
    }

    pub fn host(&self) -> Arc<dyn Host> {
        Arc::new(self.fake.clone())
    }

    pub fn root(&self) -> Root {
        self.fake.root()
    }

    pub fn program(&self, role: &str) -> Command {
        self.fake.program(role, &[])
    }

    /// At once: a worker never reads half of it.
    pub fn mark(&self, name: &str, content: &str) {
        let new = self.fake.marker(&format!("{name}.new"));
        std::fs::write(&new, content).unwrap();
        std::fs::rename(&new, self.fake.marker(name)).unwrap();
    }

    pub fn unmark(&self, name: &str) {
        std::fs::remove_file(self.fake.marker(name)).unwrap();
    }

    pub fn marked(&self, name: &str) -> bool {
        self.content(name).is_some()
    }

    pub fn content(&self, name: &str) -> Option<String> {
        self.fake.marked(name)
    }

    /// The processes that hold back the console's sleep.
    pub fn inhibitors(&self) -> Vec<i32> {
        let files = std::fs::read_dir(self.path("test")).unwrap().flatten();
        let pid = |name: &str| name.strip_prefix("inhibitor-")?.parse().ok();
        files
            .filter_map(|file| pid(file.file_name().to_str()?))
            .collect()
    }

    /// In place, as sysfs does it: the guardian keeps the files open.
    pub fn heat(&self, cpu: i64, gpu: i64) {
        for (hwmon, temperature) in [(0, cpu), (1, gpu)] {
            let path = self.path(&format!("sys/class/hwmon/hwmon{hwmon}/temp1_input"));
            let mut options = OpenOptions::new();
            let file = options.write(true).create(true).truncate(false);
            let text = format!("{:06}\n", temperature * 1000);
            let file = file.open(path).unwrap();
            file.write_all_at(text.as_bytes(), 0).unwrap();
        }
    }

    /// Another program that runs.
    pub fn other(&self, pid: u32, comm: &str, cmdline: &str) {
        self.scratch.write(&format!("proc/{pid}/comm"), comm);
        self.scratch.write(&format!("proc/{pid}/cmdline"), cmdline);
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.scratch.0.join(path)
    }

    pub fn run(&self, name: &str) -> PathBuf {
        self.path("run/ayaneo3companion-fan").join(name)
    }

    /// While the process is in no transaction; a stopped one really stands when this returns.
    pub fn send(&self, process: Pid, signal: Signal) -> nix::Result<()> {
        let _alone = self.alone();
        kill(process, signal)?;
        let stands = || stat(process.as_raw()).is_none_or(|stat| stat[0] == "T");
        assert!(signal != Signal::SIGSTOP || until(10.0, stands));
        Ok(())
    }

    /// No process of ours reads or writes the fan while this is held.
    fn alone(&self) -> Option<File> {
        let lock = File::open(self.run("ec.lock")).ok()?;
        lock.lock().unwrap();
        Some(lock)
    }

    pub fn attribute(&self, name: &str) -> i64 {
        attribute(&self.scratch.0, name)
    }

    /// Something else writes to the device.
    pub fn poke(&self, name: &str, value: i64) {
        let _alone = self.alone();
        self.scratch
            .write(&format!("{FAN}/{name}"), format!("{value}\n"));
    }

    /// A duty somebody left.
    pub fn poke_duty(&self, pwm: i64) {
        self.poke("pwm1_enable", 1);
        self.poke("pwm1", pwm);
    }

    /// What the backup does at 100 °C, whatever the temperature is; `owned`: the target it writes down.
    pub fn full_speed(&self, session: &str, owned: i64) {
        let _alone = self.alone();
        self.scratch.write(&format!("{FAN}/pwm1"), "255\n");
        let session = self.run(session);
        let owned = format!(r#"{{"pct": {owned}}}"#);
        std::fs::write(session.join("owned-target.json"), owned).unwrap();
        std::fs::write(session.join("hard-max"), "").unwrap();
    }

    /// How often the guardian has read the fan.
    pub fn looks(&self) -> u32 {
        let mut looks = None;
        // it may just be writing the next number
        until(5.0, || {
            looks = self.content("looks").and_then(|n| n.parse().ok());
            looks.is_some()
        });
        looks.unwrap()
    }

    /// The duty in percent; `None`: the firmware drives the fan.
    pub fn duty(&self) -> Option<i64> {
        (self.attribute("pwm1_enable") != 2).then(|| pct_for(self.attribute("pwm1")))
    }

    pub fn client(&self) -> Client {
        Client::new(self.host())
    }

    /// A session that is ready.
    #[track_caller]
    pub fn started(&self) -> Client {
        let client = self.client();
        client.start().unwrap();
        client
    }

    #[track_caller]
    pub fn running(&self) -> Client {
        self.running_at(&CURVE)
    }

    #[track_caller]
    pub fn running_at(&self, curve: &Curve) -> Client {
        let client = self.started();
        client.configure(true, curve).unwrap();
        client
    }

    /// A file of the sessions.
    pub fn json(&self, name: &str) -> Value {
        let data = std::fs::read(self.run(name)).unwrap_or_default();
        serde_json::from_slice(&data).unwrap_or_default()
    }

    /// Until the fan is with the firmware and nobody owns anything any more.
    pub fn freed(&self, seconds: f64) -> bool {
        until(seconds, || {
            fan_unowned(&self.root()) && self.duty().is_none()
        })
    }

    /// The same, with the receipt that proves it.
    #[track_caller]
    pub fn released(&self, seconds: f64) -> Value {
        let freed = self.freed(seconds);
        let receipt = self.json("last.json");
        assert!(freed, "not released: {receipt}, {:?}", self.duty());
        assert_eq!(receipt["automatic"], true, "{receipt}");
        assert_eq!(receipt["active"], false, "{receipt}");
        assert!(!self.marked("slept-with-a-duty"));
        receipt
    }

    pub fn no_fault(&self) {
        assert!(!self.run("last-fault.json").exists());
    }
}
