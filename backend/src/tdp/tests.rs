// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The module over a console made of files: [`Machine`] answers the CPU's files, RyzenAdj and the services as the
//! AYANEO 3 does. No RyzenAdj is downloaded or run.

mod applying;
mod control;
mod cpu;
mod helper;
mod keeping;
mod loops;
mod profiles;
mod random;

use std::fs::File;
use std::future::Future;
use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use dk::net::Cancel;
use dk::process::Output;
use dk::{Error, Value, json};

use super::Tdp;
use super::helper::FOLDER;
use super::io::{Io, RealIo};
use crate::core::programs::{Programs, ended};
use crate::core::testing::{Scratch, env, op, run, vectors, vectors_of};
use crate::core::work::{Kind, Stop};
use crate::core::{Env, Module, Name, Op};

const POLICY: &str = "sys/devices/system/cpu/cpufreq/policy";
const BOOST_FILE: &str = "sys/devices/system/cpu/cpufreq/boost";
const ONLINE: &str = "sys/class/power_supply/ACAD/online";
const FILE: &str = "settings/tdp_settings.json";
/// The content of the tests' helper; its checksum is the pin.
const HELPER: &[u8] = b"ryzenadj of the tests";
const NAMES: &str = "default performance balance_performance balance_power power";
/// `ryzenadj --info` where the kernel keeps the SMU's table from it.
const BLOCKED: &str = "CPU Family: Hawk Point\nUnable to get memory access\nUnable to init power metric table: -5, \
                       this does not affect adjustments\n";

/// Error 5, as this system names it.
const BROKEN: &str = if cfg!(windows) {
    "Permission denied"
} else {
    "Input/output error"
};

type Hook = Box<dyn FnMut(&str) + Send>;

/// What a download does.
enum Archive {
    Offline,
    Bytes(Vec<u8>),
    /// Goes on until it is cancelled.
    Endless,
}

struct Behaviour {
    /// Every hardware write in order: "30/43/45", "boost=1", "epp0=power".
    log: Vec<String>,
    /// How often PowerStation was asked for, and `--info` run.
    asked: usize,
    infos: usize,
    /// What the SMU holds, in watts.
    smu: [f64; 3],
    readback: bool,
    /// How RyzenAdj ends a write; `None`: it cannot be started.
    code: Option<i32>,
    /// What `busctl` and `systemctl` answer; `None`: they cannot be started.
    services: Option<(i32, i32, &'static str)>,
    /// Writes of the CPU's files that begin like these fail, or change nothing.
    refused: Vec<&'static str>,
    ignored: Vec<&'static str>,
    /// From a write that begins like the first on, reads of files with the second in their name fail.
    breaks: Option<(&'static str, &'static str)>,
    broken: Option<&'static str>,
    /// After so many failed reads they work again.
    heals: Option<usize>,
    /// What the kernel makes of "default".
    default: &'static str,
    /// Called with each write and each program.
    hook: Option<Hook>,
    archive: Archive,
    downloads: usize,
}

struct Machine {
    root: PathBuf,
    state: Mutex<Behaviour>,
}

impl Machine {
    fn state(&self) -> MutexGuard<'_, Behaviour> {
        self.state.lock().unwrap()
    }

    fn seen(&self, what: &str) {
        let hook = self.state().hook.take();
        if let Some(mut hook) = hook {
            hook(what);
            self.state().hook.get_or_insert(hook);
        }
    }

    fn run(&self, argv: &[String]) -> Result<Output, Error> {
        let missing = || Err(Error::os(Some(2), "'x'"));
        self.seen(&argv.join(" "));
        let mut state = self.state();
        match argv[0].as_str() {
            "busctl" => {
                state.asked += 1;
                state
                    .services
                    .map_or_else(missing, |(bus, ..)| ended(bus, ""))
            }
            "systemctl" => ended(state.services.unwrap().1, state.services.unwrap().2),
            program => {
                let pinned = self.root.join(FOLDER).join("ryzenadj");
                assert_eq!(Path::new(program), pinned);
                if argv[1..] == ["--info"] {
                    state.infos += 1;
                    let [spl, sppt, fppt] = state.smu;
                    let table = format!(
                        "CPU Family: Hawk Point\n| STAPM LIMIT | {spl:.3} | stapm-limit |\n| PPT LIMIT FAST | {fppt:.3} | \
                         fast-limit |\n| PPT LIMIT SLOW | {sppt:.3} | slow-limit |\n| PPT LIMIT APU | 70.000 | apu |\n"
                    );
                    return match state.readback {
                        true => ended(0, &table),
                        false => ended(1, BLOCKED),
                    };
                }
                let code = match state.code {
                    None => return missing(),
                    Some(-1) => return Err(Error::new(dk::process::TIMED_OUT, "timed out")),
                    Some(code) => code,
                };
                let names = ["--stapm-limit=", "--slow-limit=", "--fast-limit="];
                assert_eq!(argv.len(), 4, "{argv:?}");
                let values = names.iter().zip(&argv[1..]).map(|(name, arg)| {
                    let value = arg.strip_prefix(name).unwrap();
                    value.parse::<f64>().unwrap() / 1000.0
                });
                let values: Vec<f64> = values.collect();
                state
                    .log
                    .push(format!("{}/{}/{}", values[0], values[1], values[2]));
                if code == 0 {
                    state.smu = [values[0].min(30.0), values[1].min(43.0), values[2]];
                }
                // a change of power may reset these too
                std::fs::write(self.root.join(BOOST_FILE), "1").unwrap();
                for policy in 0..2 {
                    let epp = format!("{POLICY}{policy}/energy_performance_preference");
                    std::fs::write(self.root.join(epp), "128").unwrap();
                }
                ended(code, "")
            }
        }
    }
}

impl Io for Machine {
    fn read(&self, path: &Path) -> io::Result<String> {
        let text = path.to_string_lossy().replace('\\', "/");
        let mut state = self.state();
        if state.broken.is_some_and(|part| text.contains(part)) && state.heals != Some(0) {
            state.heals = state.heals.map(|left| left - 1);
            return Err(io::Error::from_raw_os_error(5));
        }
        drop(state);
        RealIo.read(path)
    }

    fn write(&self, path: &Path, value: &str) -> io::Result<()> {
        let text = path.to_string_lossy().replace('\\', "/");
        let mut parts = text.rsplit('/');
        let (leaf, folder) = (parts.next().unwrap(), parts.next().unwrap());
        let name = match leaf {
            "energy_performance_preference" => format!("epp{}={value}", &folder[6..]),
            _ => format!("{leaf}={value}"),
        };
        self.state().log.push(name.clone());
        self.seen(&name);
        let state = &mut *self.state();
        if let Some((write, read)) = state.breaks
            && name.starts_with(write)
        {
            state.broken = Some(read);
        }
        let hit = |list: &[&str]| list.iter().any(|part| name.starts_with(part));
        if hit(&state.refused) {
            return Err(io::Error::from_raw_os_error(5));
        }
        if hit(&state.ignored) {
            return Ok(());
        }
        std::fs::write(
            path,
            if value == "default" {
                state.default
            } else {
                value
            },
        )
    }

    fn archive<'a>(
        &'a self,
        folder: &'a Path,
        cancel: Cancel,
    ) -> Pin<Box<dyn Future<Output = Result<File, Error>> + 'a>> {
        let mut state = self.state();
        state.downloads += 1;
        let bytes = match &state.archive {
            Archive::Offline => Err(Error::new("NetError", "The server could not be reached.")),
            Archive::Bytes(bytes) => Ok(Some(bytes.clone())),
            Archive::Endless => Ok(None),
        };
        Box::pin(async move {
            let Some(bytes) = bytes? else {
                while !cancel.is_cancelled() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                return Err(Error::new("NetError", "cancelled"));
            };
            // outside the helper's folder, which has to stay empty after a failure
            let mut file = File::options()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(folder.with_extension("archive"))?;
            file.write_all(&bytes)?;
            file.rewind()?;
            Ok(file)
        })
    }
}

/// A gzipped tar: a folder, a file that is not wanted, then this one.
fn archive_of(name: &str, content: &[u8]) -> Vec<u8> {
    let mut tar = vec![];
    for (name, kind, content) in [
        ("pkg/", b'5', &b""[..]),
        ("pkg/README", b'0', &[b'x'; 700]),
        (name, b'0', content),
    ] {
        let mut header = [0u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[124..135].copy_from_slice(format!("{:011o}", content.len()).as_bytes());
        header[156] = kind;
        tar.extend(header);
        tar.extend(content);
        tar.resize(tar.len().next_multiple_of(512), 0);
    }
    tar.extend([0; 1024]);
    let mut gz = flate2::write::GzEncoder::new(vec![], flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

/// A console with the module on it.
struct Bench {
    root: Scratch,
    env: Env,
    machine: Arc<Machine>,
    tdp: Tdp,
    op: Op,
    stop: Stop,
    sent: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Bench {
    /// On the charger, RyzenAdj there, its limits readable, only TDP turned on, CPU Boost off and EPP 77.
    fn new() -> Self {
        let root = Scratch::ayaneo3();
        root.write("proc/sys/kernel/random/boot_id", "boot-1");
        root.write("sys/class/power_supply/ACAD/type", "Mains");
        root.write(ONLINE, "1");
        root.write(&format!("{FOLDER}/ryzenadj"), HELPER);
        #[cfg(unix)]
        for (path, mode) in [
            (format!("{FOLDER}/ryzenadj"), 0o755),
            (FOLDER.into(), 0o700),
        ] {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(root.0.join(path), PermissionsExt::from_mode(mode)).unwrap();
        }
        for policy in 0..2 {
            let names = format!("{POLICY}{policy}/energy_performance_available_preferences");
            root.write(&names, format!("{NAMES} custom"));
        }
        let bench = Self::over(root);
        bench.hardware("0", "77");
        bench.saved(json!({"settings": {"enabled": true}, "baseline": {"pending": true}}))
    }

    /// With nothing saved, as after an installation.
    fn fresh(self) -> Self {
        std::fs::remove_file(self.root.0.join(FILE)).unwrap();
        self
    }

    /// The plugin started anew over the files of an earlier run.
    fn over(root: Scratch) -> Self {
        let mut env = env(&root);
        let sent: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let events = sent.clone();
        env.emit = Arc::new(move |event, payload| {
            events.lock().unwrap().push((event.to_owned(), payload));
        });
        let machine = Arc::new(Machine {
            root: root.0.clone(),
            state: Mutex::new(Behaviour {
                log: vec![],
                asked: 0,
                infos: 0,
                smu: [15.0, 25.0, 30.0],
                readback: true,
                code: Some(0),
                services: Some((1, 0, "inactive\n")),
                refused: vec![],
                ignored: vec![],
                breaks: None,
                broken: None,
                heals: None,
                default: "balance_performance",
                hook: None,
                archive: Archive::Offline,
                downloads: 0,
            }),
        });
        let console = machine.clone();
        env.programs = Programs::fake(move |argv| console.run(argv));
        let tdp = Tdp::with(&env, machine.clone(), &dk::fs::sha256(HELPER));
        let (op, stop) = op(&env, Name::Tdp, Kind::Work);
        Self {
            root,
            env,
            machine,
            tdp,
            op,
            stop,
            sent,
        }
    }

    /// With this settings file before the start.
    fn saved(self, values: Value) -> Self {
        self.root.write(FILE, values.to_string());
        self
    }

    /// With the global settings of most tests (25/28/35 W, Boost off, EPP 77) and these game profiles.
    fn with(self, profiles: Value) -> Self {
        self.saved(json!({"settings": global(), "game_profiles": profiles}))
    }

    fn without_helper(self) -> Self {
        std::fs::remove_dir_all(self.helper_folder()).unwrap();
        self
    }

    /// Started, but with its loops still: a test runs the passes.
    async fn ready(self) -> Self {
        let saved = self.tdp.control.saved.clone();
        self.op.blocking(move |op| saved.prepare(op)).await.unwrap();
        self.tdp.control.begin(&self.env, true);
        self.tdp.control.learn_readback(&self.op).await.unwrap();
        self.pass().await;
        self.wrote();
        self
    }

    /// Started as the core does it.
    async fn started(self) -> Self {
        self.start().await.unwrap();
        self
    }

    async fn start(&self) -> Result<(), Error> {
        self.tdp.start(self.op.clone()).await
    }

    async fn unload(&self) {
        self.stop.request();
        self.tdp.closing();
        let (op, _) = op(&self.env, Name::Tdp, Kind::Cleanup);
        self.tdp.unload(op).await.unwrap();
    }

    async fn uninstall(&self) -> Result<(), Error> {
        let (op, _) = op(&self.env, Name::Tdp, Kind::Cleanup);
        self.tdp.uninstall(op).await
    }

    /// This much time passes for the loops.
    async fn after(&self, seconds: f64) {
        const STEP: Duration = Duration::from_millis(250);
        for _ in 0..(seconds * 4.0) as usize {
            self.env.clock.advance(STEP);
            tokio::time::sleep(STEP).await;
        }
    }

    async fn pass(&self) {
        self.tdp.control.pass(&self.op).await.unwrap();
    }

    async fn pass_after(&self, seconds: u64) {
        self.env.clock.advance(Duration::from_secs(seconds));
        self.pass().await;
    }

    fn state(&self) -> MutexGuard<'_, Behaviour> {
        self.machine.state()
    }

    /// The hardware writes since the last call.
    fn wrote(&self) -> Vec<String> {
        std::mem::take(&mut self.state().log)
    }

    /// Only those of the limits.
    fn limits(&self) -> Vec<String> {
        let mut wrote = self.wrote();
        wrote.retain(|write| write.contains('/'));
        wrote
    }

    async fn answer(&self, rpc: &'static str, args: Value) -> Result<Value, Error> {
        let args = args.as_array().unwrap().clone();
        self.tdp.call(self.op.clone(), rpc, args).await
    }

    /// The answer of an accepted call; with `ok` only when it is flat.
    async fn call(&self, rpc: &'static str, args: Value) -> Value {
        let answer = self.answer(rpc, args).await.unwrap();
        assert_ne!(answer["ok"], false, "{rpc}: {answer}");
        answer
    }

    /// The text of a refused one.
    async fn refusal(&self, rpc: &'static str, args: Value) -> String {
        match self.answer(rpc, args).await {
            Ok(answer) => {
                assert_eq!(answer["ok"], false, "{rpc}: {answer}");
                answer["error"].as_str().unwrap().to_owned()
            }
            Err(error) => {
                assert!(error.is_refusal(), "{error:?}");
                error.message().to_owned()
            }
        }
    }

    /// The charger comes or goes, and the firmware lowers SPL to its battery value.
    fn charger(&self, on: bool) {
        self.root.write(ONLINE, if on { "1" } else { "0" });
        let smu = &mut self.state().smu;
        smu[0] = smu[0].min(28.0);
    }

    /// Steam runs this game, "" for none.
    fn play(&self, app: &str) {
        let _ = std::fs::remove_dir_all(self.root.0.join("proc/77"));
        if !app.is_empty() {
            let line = format!("reaper\0SteamLaunch\0AppId={app}\0");
            self.root.write("proc/77/cmdline", line);
        }
    }

    /// Something else sets the CPU.
    fn hardware(&self, boost: &str, epp: &str) {
        self.root.write(BOOST_FILE, boost);
        for policy in 0..2 {
            let path = format!("{POLICY}{policy}/energy_performance_preference");
            self.root.write(&path, epp);
        }
    }

    /// "0 77", or "0 77/power" when the policies differ.
    fn cpu(&self) -> String {
        let epp = |n| {
            let path = format!("{POLICY}{n}/energy_performance_preference");
            self.root.read(&path)
        };
        let (boost, first, second) = (self.root.read(BOOST_FILE), epp(0), epp(1));
        match first == second {
            true => format!("{boost} {first}"),
            false => format!("{boost} {first}/{second}"),
        }
    }

    /// The kernel takes numbers for EPP, or names only.
    fn kernel_takes(&self, names: &str) {
        for policy in 0..2 {
            let path = format!("{POLICY}{policy}/energy_performance_available_preferences");
            self.root.write(&path, names);
        }
    }

    /// Nothing can be saved any more, or again: a folder is in the file's place.
    fn disk_full(&self, full: bool) {
        let (file, away) = (self.root.0.join(FILE), self.root.0.join("away"));
        if full {
            std::fs::rename(&file, away).unwrap();
            std::fs::create_dir(file).unwrap();
        } else {
            std::fs::remove_dir(&file).unwrap();
            std::fs::rename(away, file).unwrap();
        }
    }

    fn helper_folder(&self) -> PathBuf {
        self.root.0.join(FOLDER)
    }

    fn file(&self) -> Value {
        serde_json::from_str(&self.root.read(FILE)).unwrap()
    }

    /// A saved profile in use.
    fn profile(&self, app: &str) -> Value {
        self.file()["game_profiles"][app].clone()
    }

    fn event(&self, name: &str) -> Value {
        let found = self.env.diag.find(name);
        found.unwrap_or_else(|| panic!("no {name}"))
    }

    fn sent(&self, event: &str) -> Vec<Value> {
        let sent = self.sent.lock().unwrap();
        let found = sent.iter().filter(|(name, _)| name == event);
        found.map(|(_, payload)| payload.clone()).collect()
    }

    fn preset(&self) -> Option<String> {
        self.env.power_preset.lock().unwrap().clone()
    }
}

/// `{"<prefix>spl": ...}` in milliwatts with more fields.
fn limits(prefix: &str, watts: [i64; 3], more: Value) -> Value {
    let mut values = more;
    for (name, watts) in ["spl", "sppt", "fppt"].iter().zip(watts) {
        values[format!("{prefix}{name}")] = json!(watts * 1000);
    }
    values
}

fn mw(from: &Value, prefix: &str) -> [i64; 3] {
    ["spl", "sppt", "fppt"].map(|name| from[format!("{prefix}{name}")].as_i64().unwrap() / 1000)
}

fn global() -> Value {
    let more = json!({"enabled": true, "cpu_boost_enabled": false, "epp": "77"});
    limits("", [25, 28, 35], more)
}

/// A game at 15/18/25 W with this CPU Boost and EPP.
fn game(boost: Value, epp: Value) -> Value {
    limits(
        "",
        [15, 18, 25],
        json!({"cpu_boost_enabled": boost, "epp": epp}),
    )
}

/// The same with a charger half of its own at 20/27/32 W, Boost off and EPP 26.
fn game_with_ac() -> Value {
    let more = json!({"ac_separate": true, "ac_cpu_boost_enabled": false, "ac_epp": "26"});
    let mut profile = limits("ac_", [20, 27, 32], more);
    let half = game(json!(true), json!("204"));
    profile
        .as_object_mut()
        .unwrap()
        .extend(half.as_object().unwrap().clone());
    profile
}

/// The arguments of apply_tdp as rpcs.rs completes them.
fn new(app: &str, watts: [i64; 3], preset: &str) -> Value {
    let [spl, sppt, fppt] = watts.map(|watts| watts * 1000);
    json!([spl, sppt, fppt, app, preset, null, false])
}
