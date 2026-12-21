// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What the fan's processes read of the system, over a folder in the place of `/` and a bus of our own.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::Command;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use dk::{Error, Map, Value, json};
use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};

use super::bench::{Bench, until};
use crate::core::Clock;
use crate::core::testing::{Scratch, alone};
use crate::fan::backup::independent_hard_max;
use crate::fan::client::{accepted, recovered};
use crate::fan::guardian::{check_awake, stop_release};
use crate::fan::hwmon::outcome_of;
use crate::fan::sleep::{Login, SleepGuard};
use crate::fan::system::{
    Channel, Console, Files, Host, Sensors, check_owners, fan_unowned, last_session, open_fan,
    own_fan, runs_a_fan,
};

const HWMON: &str = "sys/class/hwmon";

#[track_caller]
fn fails<T>(result: Result<T, Error>, name: &str, text: &str) {
    let error = result.err().expect(text);
    assert_eq!((error.name(), error.message()), (name, text));
}

// ---- what the guardian told the plugin

/// What the guardian says about a fan that is back, with one thing missing or wrong.
#[test]
fn only_a_proven_end_is_believed() {
    let packet = json!({"kind": "closed", "active": false, "automatic": true, "error": "", "session": "session-a",
        "override": null, "automatic_reads": 3});
    let unconfirmed = "Fan recovery readback was not confirmed.";
    let invalid = "Invalid fan watchdog status; recovery required.";
    accepted("session-a", packet.clone()).unwrap();
    for (key, value, text) in [
        (
            "session",
            json!("session-b"),
            "Fan watchdog session changed; recovery required.",
        ),
        ("override", json!(false), unconfirmed),
        ("override", json!(0), unconfirmed),
        ("automatic_reads", json!(1), unconfirmed),
        ("active", json!(true), unconfirmed),
        ("error", json!({}), invalid),
        ("kind", json!("other"), invalid),
    ] {
        let mut other = packet.clone();
        other[key] = value;
        fails(accepted("session-a", other), "RuntimeError", text);
    }
    let mut other = packet.clone();
    other.as_object_mut().unwrap().shift_remove("override");
    fails(accepted("session-a", other), "RuntimeError", unconfirmed);
    // a start can be refused before there is a session, but says why
    let refusal = |error: &str| json!({"kind": "closed", "active": false, "automatic": false, "error": error});
    accepted("", refusal("Another app is controlling the fan.")).unwrap();
    let missing = "Missing fan watchdog session; recovery required.";
    fails(accepted("", refusal("")), "RuntimeError", missing);
}

#[test]
fn only_the_receipt_of_this_session_proves_a_release() {
    let object = |value: Value| value.as_object().unwrap().clone();
    let lost = "Fan watchdog connection lost; recovery is being checked.";
    let seen = object(json!({"session": "session-a", "error": lost, "rpm": 1800, "active": true}));
    let receipt = json!({"session": "session-a", "monotonic": 10.0, "automatic": true, "active": false,
        "reason": "Fan owner died", "outcome": "retry", "state": {"override": null, "automatic_reads": 3}});
    let known = recovered(&seen, object(receipt.clone()), 9.0, 11.0).unwrap();
    assert_eq!(
        Value::Object(known),
        json!({"session": "session-a", "error": "Fan owner died", "rpm": 1800, "active": false, "override": null,
            "automatic_reads": 3, "kind": "closed", "automatic": true, "target": 0, "stop_verified": false,
            "outcome": "retry"})
    );
    // a reason of the session itself says more
    let mut own = seen.clone();
    own.insert("error".into(), json!("Invalid APU temperature reading."));
    let known = recovered(&own, object(receipt.clone()), 9.0, 11.0).unwrap();
    assert_eq!(known["error"], "Invalid APU temperature reading.");
    for (key, value) in [
        ("/session", json!("session-b")),
        ("/monotonic", json!(8.9)), // before our last command
        ("/monotonic", json!(11.1)),
        ("/automatic", json!(false)),
        ("/active", json!(true)),
        ("/state/override", json!(30)),
        ("/state/automatic_reads", json!(2)),
        ("/state", json!(null)),
    ] {
        let mut other = receipt.clone();
        *other.pointer_mut(key).unwrap() = value;
        assert_eq!(recovered(&seen, object(other), 9.0, 11.0), None, "{key}");
    }
    assert_eq!(recovered(&seen, Map::new(), 9.0, 11.0), None);
    assert_eq!(recovered(&Map::new(), object(receipt), 9.0, 11.0), None);
}

// ---- the ports and their owners

/// The path of the program is gone when Decky has deleted the plugin's folder for an update.
#[test]
fn the_processes_run_this_very_program() {
    let command = Console.program("fan-backup", &["3".into()]);
    assert_eq!(command.get_program(), "/proc/self/exe");
    assert!(command.get_args().eq(["fan-backup", "3"]));
}

/// Nothing is opened before that.
#[test]
fn the_processes_need_what_only_the_plugin_passes_on() {
    for args in [vec![], vec!["x".to_owned()]] {
        assert_eq!(crate::fan::guardian(&args), 2);
        assert_eq!(crate::fan::backup(&args), 2);
    }
}

/// 1.5.0 looked for the names anywhere in a command line: a viewer of hhd's log kept Fan Control off, `python -m hhd`
/// did not.
#[test]
fn a_fan_controller_is_known_by_what_runs_not_by_what_is_mentioned() {
    for (comm, cmdline, expected) in [
        (
            "hhd",
            "/usr/bin/python3\0/usr/bin/hhd\0--user\0deck\0",
            true,
        ),
        ("python3", "/usr/bin/python3\0-m\0hhd\0--user\0deck\0", true),
        ("python3", "python3\0-um\0hhd.plugins\0", true),
        ("python3", "/opt/hhd/venv/bin/python\0-c\0x\0", true),
        (
            "python3",
            "/usr/bin/python3\0-X\0dev\0/usr/share/jupiter-fan-control/main.py\0--run\0",
            true,
        ),
        ("fancontrol.py", "python3\0x\0", true),
        ("bash", "/bin/bash\0/usr/sbin/fancontrol\0", true),
        ("ayaneo-fan-cont", "/home/deck/ayaneo-fan-control\0", true),
        ("jupiter-fan-con", "", true),
        ("tail", "tail\0-f\0/var/log/hhd.log\0", false),
        (
            "less",
            "less\0/usr/share/jupiter-fan-control/readme\0",
            false,
        ),
        (
            "systemctl",
            "systemctl\0status\0fancontrol.service\0",
            false,
        ),
        (
            "python3",
            "python3\0/home/deck/backup.py\0/opt/hhd\0",
            false,
        ),
        ("bash", "bash\0-c\0grep /hhd hhd. /proc/modules\0", false),
        ("bash", "bash\0-i\0", false),
        ("hhd-ui", "/opt/hhd-ui/hhd-ui\0--no-sandbox\0", false),
        ("kworker/0:1", "", false),
    ] {
        assert_eq!(runs_a_fan(comm, cmdline.as_bytes()), expected, "{cmdline}");
    }
}

/// Options of the interpreter itself: a shell's `-m`, code after `-c` and long options are not controller names.
#[test]
fn interpreter_options_are_not_fan_controllers() {
    for (comm, cmdline, expected) in [
        ("bash", "bash\0-m\0-x\0/usr/sbin/fancontrol\0", true),
        ("bash", "bash\0-c\0fancontrol\0", false),
        ("python3", "python3\0-c\0hhd\0", false),
        ("bash", "bash\0--norc\0/usr/sbin/fancontrol\0", true),
    ] {
        assert_eq!(
            runs_a_fan(comm, cmdline.as_bytes()),
            expected,
            "{cmdline:?}"
        );
    }
}

#[test]
fn another_controller_is_found_among_the_processes() {
    let bench = Bench::new();
    let root = bench.root();
    std::fs::create_dir(bench.path("proc/300")).unwrap(); // ended while it was looked at
    bench.other(301, "steam\n", "/home/deck/steam\0");
    bench.other(std::process::id(), "hhd\n", "hhd\0"); // ourselves
    check_owners(&root).unwrap();
    bench.other(302, "hhd\n", "/usr/bin/python3\0/usr/bin/hhd\0");
    let text = "Another app is controlling the fan.";
    fails(check_owners(&root), "RuntimeError", text);
}

/// A process can hold the look up; that says nothing about an owner.
#[test]
fn a_look_that_takes_too_long_is_given_up() {
    let bench = Bench::new();
    bench.other(301, "one", "");
    let line = bench.path("proc/301/cmdline");
    std::fs::remove_file(&line).unwrap();
    nix::unistd::mkfifo(&line, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            // open once it is being read, which then waits for the end
            let _held = std::fs::OpenOptions::new().write(true).open(&line).unwrap();
            std::thread::sleep(Duration::from_millis(600));
        });
        let text = "Fan ownership scan exceeded its time budget.";
        fails(check_owners(&bench.root()), "Retry", text);
    });
}

#[test]
fn the_owners_lock_is_ours_alone() {
    let bench = Bench::new();
    let root = bench.root();
    let folder = bench.run("");
    assert!(fan_unowned(&root)); // there is no lock yet
    let held = own_fan(&root).unwrap();
    assert!(!fan_unowned(&root));
    let busy = "Another Fan Control instance still owns fan recovery.";
    fails(own_fan(&root), "Retry", busy);
    drop(held);
    let mode = |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o755);
    fails(
        own_fan(&root),
        "RuntimeError",
        "Unsafe fan runtime directory.",
    );
    mode(0o700);
    std::fs::hard_link(bench.run("owner.lock"), bench.path("other")).unwrap();
    fails(own_fan(&root), "RuntimeError", "Unsafe fan ownership file.");
    std::fs::remove_file(bench.run("owner.lock")).unwrap();
    symlink(bench.path("other"), bench.run("owner.lock")).unwrap();
    assert!(own_fan(&root).is_err());
    assert!(!fan_unowned(&root)); // not surely
    std::fs::remove_file(bench.run("owner.lock")).unwrap();
    let private = nix::sys::stat::Mode::S_IRWXU;
    nix::unistd::mkfifo(&bench.run("owner.lock"), private).unwrap();
    fails(own_fan(&root), "RuntimeError", "Unsafe fan ownership file.");
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::create_dir(bench.path("elsewhere")).unwrap();
    symlink(
        bench.path("elsewhere"),
        bench.path("run/ayaneo3companion-fan"),
    )
    .unwrap();
    fails(
        own_fan(&root),
        "RuntimeError",
        "Unsafe fan runtime directory.",
    );
}

#[test]
fn something_else_in_the_place_of_the_runtime_folder_is_refused() {
    let bench = Bench::new();
    let (root, run) = (bench.root(), bench.path("run"));
    let folder = run.join("ayaneo3companion-fan");
    let mode = |path: &Path, mode| {
        std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    };
    std::fs::write(&folder, "").unwrap();
    mode(&folder, 0o700);
    let text = "Unsafe fan runtime directory.";
    fails(own_fan(&root), "RuntimeError", text);
    std::fs::remove_file(&folder).unwrap();
    if !nix::unistd::geteuid().is_root() {
        mode(&run, 0o500);
        let error = own_fan(&root).unwrap_err();
        mode(&run, 0o700);
        assert_eq!(error.name(), "PermissionError"); // why there is none, not that there is none
    }
}

#[test]
fn the_backup_sets_full_speed_only_over_the_speed_of_a_running_session() {
    let bench = Bench::new();
    let _held = own_fan(&bench.root()).unwrap();
    let files = Files::create(&bench.root()).unwrap();
    bench.poke_duty(77);
    let mut fan = open_fan(&*bench.host()).unwrap();
    let mut hard_max = |temperature| independent_hard_max(&mut fan, &files, temperature);
    files.own_target(30).unwrap();
    hard_max(100.0).unwrap(); // the fan is with the firmware
    files.mark("armed").unwrap();
    hard_max(99.9).unwrap();
    files.mark("stop").unwrap();
    hard_max(100.0).unwrap(); // the release has begun: no target any more, and no fault
    assert_eq!((bench.duty(), files.has("hard-max")), (Some(30), false));
    files.unmark("stop").unwrap();
    hard_max(100.0).unwrap();
    assert_eq!((bench.duty(), files.has("hard-max")), (Some(100), true));
    assert_eq!(files.owned_target(), Ok(100));
    bench.poke("pwm1", 128);
    let text = "Fan ownership changed before independent hard maximum.";
    fails(hard_max(100.0), "RuntimeError", text);
    assert_eq!(bench.duty(), Some(50));
}

#[test]
fn a_release_that_never_works_says_why_once() {
    let bench = Bench::new();
    let _held = own_fan(&bench.root()).unwrap();
    let files = Files::create(&bench.root()).unwrap();
    bench.poke_duty(77);
    let mut fan = open_fan(&*bench.host()).unwrap();
    // a duty this session never took
    let released = stop_release(&mut fan, &files, "why", "pause", true);
    let text = "Fan recovery is pending: Foreign fan override; ownership was never armed.";
    fails(released, "RuntimeError", text);
    assert_eq!(bench.duty(), Some(30));
    files.mark("armed").unwrap();
    bench.mark("release-fails", "1000");
    let released = stop_release(&mut fan, &files, "why", "pause", true);
    let text = "Fan recovery is pending: Transient EC error";
    fails(released, "RuntimeError", text);
    assert!(files.has("stop"));
}

#[test]
fn a_marker_is_there_until_it_is_taken_away() {
    let bench = Bench::new();
    let _held = own_fan(&bench.root()).unwrap();
    let files = Files::create(&bench.root()).unwrap();
    files.unmark("armed").unwrap(); // none is fine
    files.mark("armed").unwrap();
    assert!(files.has("armed"));
    files.unmark("armed").unwrap();
    assert!(!files.has("armed"));
    std::fs::create_dir(bench.run(&files.session).join("armed")).unwrap();
    assert!(files.unmark("armed").is_err());
}

#[test]
fn the_first_cause_of_a_fault_stays() {
    let bench = Bench::new();
    let _held = own_fan(&bench.root()).unwrap();
    std::fs::create_dir(bench.run("session-old")).unwrap();
    let files = Files::create(&bench.root()).unwrap();
    assert!(!bench.run("session-old").exists());
    let sample = json!({"rpm": 1800, "name": "k10temp", "nested": {"a": 1}, "flag": true});
    let sample = sample.as_object().unwrap().clone();
    files.record_fault(&"x".repeat(2000), "tach", "fault", sample);
    files.record_fault("later", "release", "retry", Map::new());
    let record = bench.json("last-fault.json");
    assert_eq!(record["reason"], "x".repeat(512));
    assert_eq!(record["sample"], json!({"rpm": 1800, "name": "k10temp"}));
    let info = std::fs::metadata(bench.run("last-fault.json")).unwrap();
    assert_eq!(info.permissions().mode() & 0o777, 0o600);
    let next = Files::create(&bench.root()).unwrap();
    next.record_fault("another session", "tach", "fault", Map::new());
    let record = bench.json("last-fault.json");
    assert_eq!(record["reason"], "another session");
    // a file of 8 KiB is none of ours
    for (size, reason) in [(8191, "another session"), (8192, "new")] {
        let text = std::fs::read_to_string(bench.run("last-fault.json")).unwrap();
        std::fs::write(bench.run("last-fault.json"), format!("{text:size$}")).unwrap();
        next.record_fault("new", "tach", "fault", Map::new());
        assert_eq!(bench.json("last-fault.json")["reason"], reason);
    }
    assert!(last_session(&bench.root()).is_empty());
    std::fs::write(bench.run("last.json"), "[]").unwrap();
    assert!(last_session(&bench.root()).is_empty());
}

#[test]
fn a_sleep_shows_in_the_time_spent_suspended() {
    let clock = Clock::fake();
    let mut before = None;
    let mut slept = |seconds: Option<f64>| {
        clock.sleep_until(seconds.map(Duration::from_secs_f64));
        check_awake(&clock, &mut before)
    };
    slept(Some(1000.0)).unwrap(); // before the session
    slept(Some(1000.5)).unwrap(); // no more than the clocks may differ
    slept(None).unwrap();
    let text = "Suspend/resume detected; firmware automatic restored.";
    fails(slept(Some(1001.5)), "Pause", text);
}

// ---- the sensors

#[test]
fn both_sensors_and_their_limits() {
    let bench = Bench::new();
    let root = bench.root();
    let mut sensors = Sensors::open(&root).unwrap();
    bench.heat(10, 105);
    let read = sensors.read().unwrap();
    assert_eq!(read.highest(), 105.0);
    assert_eq!(read.to_json(), json!({"k10temp": 10.0, "amdgpu": 105.0}));
    for (cpu, gpu) in [(9, 50), (50, 106), (106, 50)] {
        bench.heat(cpu, gpu);
        let text = "Invalid APU temperature reading.";
        fails(sensors.read(), "RuntimeError", text);
        assert_eq!(sensors.last["code"], "sensor_range");
    }
    bench
        .scratch
        .write(&format!("{HWMON}/hwmon1/temp1_input"), "x\n");
    assert_eq!(outcome_of(&sensors.read().err().unwrap()), "fault");
    assert_eq!(sensors.last["sensor_name"], "k10temp"); // still 106 °C
    std::fs::remove_dir_all(bench.path(&format!("{HWMON}/hwmon0"))).unwrap();
    let text = "Both independent APU sensors are required.";
    fails(Sensors::open(&root), "Retry", text);
}

/// 1.5.0 turned the fan off for good when an external graphics card was connected or unplugged.
#[test]
fn an_external_card_is_not_the_apu() {
    let bench = Bench::new();
    let root = bench.root();
    bench.heat(45, 44);
    let card = |hwmon: u32, label: &str, temperature: u32| {
        let folder = format!("{HWMON}/hwmon{hwmon}");
        bench.scratch.write(&format!("{folder}/name"), "amdgpu\n");
        bench
            .scratch
            .write(&format!("{folder}/in0_label"), "vddgfx\n");
        let temperature = format!("{temperature}000\n");
        bench
            .scratch
            .write(&format!("{folder}/temp1_input"), &temperature);
        if !label.is_empty() {
            bench.scratch.write(&format!("{folder}/in1_label"), label);
        }
    };
    // the only one is taken as it is
    assert_eq!(
        Sensors::open(&root).unwrap().read().unwrap().highest(),
        45.0
    );
    card(7, "", 90);
    let ambiguous = "Ambiguous APU temperature sensors.";
    fails(Sensors::open(&root), "RuntimeError", ambiguous); // neither shows an APU's rail
    let label = format!("{HWMON}/hwmon1/in1_label");
    bench.scratch.write(&label, "vddnb\n");
    let mut sensors = Sensors::open(&root).unwrap();
    assert_eq!(sensors.read().unwrap().to_json()["amdgpu"], 44.0);
    card(8, "vddnb\n", 50);
    fails(Sensors::open(&root), "RuntimeError", ambiguous);
}

#[test]
fn a_device_unplugged_while_they_are_listed_is_worth_another_try() {
    let bench = Bench::new();
    // its folder is listed, its files are gone already
    std::fs::create_dir(bench.path(&format!("{HWMON}/hwmon9"))).unwrap();
    let error = Sensors::open(&bench.root()).err().unwrap();
    assert_eq!(error.name(), "Retry", "{error}");
}

/// A sensor read that takes longer than a sample period is stale, not a reading.
#[test]
fn a_slow_sensor_read_is_not_a_reading() {
    const SHIM: &str = r#"#define _GNU_SOURCE
#include <dlfcn.h>
#include <stddef.h>
#include <sys/types.h>
#include <unistd.h>
typedef ssize_t (*pread_fn)(int, void *, size_t, off_t);
ssize_t pread64(int fd, void *buf, size_t count, off_t offset) {
    static pread_fn real;
    if (!real) real = (pread_fn)dlsym(RTLD_NEXT, "pread64");
    usleep(300000);
    return real(fd, buf, count, offset);
}
"#;
    let scratch = Scratch::new();
    let source = scratch.0.join("slow-pread.c");
    let library = scratch.0.join("slow-pread.so");
    std::fs::write(&source, SHIM).unwrap();
    let built = Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg(&source)
        .arg("-ldl")
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let done = alone("fan::tests::system::a_slow_sensor_read_alone")
        .env("LD_PRELOAD", &library)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&done.stdout);
    let errors = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{output} {errors}");
}

#[test]
#[ignore = "started by a_slow_sensor_read_is_not_a_reading"]
fn a_slow_sensor_read_alone() {
    let bench = Bench::new();
    let mut sensors = Sensors::open(&bench.root()).unwrap();
    let text = "Stale/slow APU temperature acquisition.";
    fails(sensors.read(), "Retry", text);
    assert_eq!(sensors.last["code"], "sensor_acquisition_timeout");
}

#[test]
fn packets_never_wait_for_the_other_side() {
    let (ours, theirs) = Channel::pair().unwrap();
    assert!(!ours.readable(0.0).unwrap());
    theirs.send(&json!({"a": 1})).unwrap();
    theirs.send(&json!({"b": 2})).unwrap();
    assert_eq!(ours.receive().unwrap().unwrap(), b"{\"a\":1}");
    let full = (0..100_000).find_map(|_| theirs.send(&json!("x".repeat(4000))).err());
    assert_eq!(full.unwrap().name(), "BlockingIOError");
    ours.receive().unwrap();
    theirs.finish().unwrap();
    while ours.receive().unwrap().is_some() {}
    assert!(ours.readable(0.0).unwrap());
}

// ---- sleep

/// A string on the bus.
fn text(data: &mut Vec<u8>, text: &str) {
    data.resize(data.len().next_multiple_of(4), 0);
    data.extend((text.len() as u32).to_le_bytes());
    data.extend(text.as_bytes());
    data.push(0);
}

fn message(kind: u8, fields: &[(u8, &str)], reply_to: u32, files: u32, body: &[u8]) -> Vec<u8> {
    let mut head = vec![];
    for (code, value) in fields {
        head.resize(head.len().next_multiple_of(8), 0);
        match code {
            8 => {
                head.extend([8, 1, b'g', 0, value.len() as u8]);
                head.extend(value.as_bytes());
                head.push(0);
            }
            _ => {
                head.extend([*code, 1, b's', 0]);
                text(&mut head, value);
            }
        }
    }
    for (code, value) in [(5, reply_to), (9, files)] {
        if value > 0 {
            head.resize(head.len().next_multiple_of(8), 0);
            head.extend([code, 1, b'u', 0]);
            head.extend(value.to_le_bytes());
        }
    }
    let mut data = vec![b'l', kind, 0, 1];
    for number in [body.len() as u32, 1, head.len() as u32] {
        data.extend(number.to_le_bytes());
    }
    data.extend(head);
    data.resize(data.len().next_multiple_of(8), 0);
    data.extend(body);
    data
}

const LOGIN1: &str = "org.freedesktop.login1";

fn sleep_signal(sender: &str, preparing: bool) -> Vec<u8> {
    let interface = "org.freedesktop.login1.Manager";
    let member = "PrepareForSleep";
    let fields = [(2, interface), (3, member), (7, sender), (8, "b")];
    message(4, &fields, 0, 0, &u32::from(preparing).to_le_bytes())
}

fn owner_changed(name: &str) -> Vec<u8> {
    let mut body = vec![];
    for value in [name, ":1.5", ""] {
        text(&mut body, value);
    }
    let interface = "org.freedesktop.DBus";
    let fields = [
        (2, interface),
        (3, "NameOwnerChanged"),
        (7, interface),
        (8, "sss"),
    ];
    message(4, &fields, 0, 0, &body)
}

/// What the bus does differently from a console that is awake.
#[derive(Clone, Copy, PartialEq)]
enum Odd {
    Nothing,
    Preparing,
    SleepBetween,
    Refuses(&'static str, &'static str),
    NoOwner,
    NoFile,
    NoAnswer(&'static str),
    Hangup,
    NoAuth,
}

/// A bus with login1 on it, its connection, what it was asked, and the other end of the inhibitor.
struct FakeBus {
    bench: Bench,
    asked: mpsc::Receiver<(&'static str, Vec<u8>)>,
    stream: mpsc::Receiver<UnixStream>,
    inhibitor: UnixStream,
}

impl FakeBus {
    fn new(odd: Odd) -> Self {
        let bench = Bench::new();
        let listener = UnixListener::bind(bench.path("bus")).unwrap();
        let (inhibitor, given) = UnixStream::pair().unwrap();
        let (asked, asks) = mpsc::channel();
        let (streams, stream) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut bus, _) = listener.accept().unwrap();
            let _ = streams.send(bus.try_clone().unwrap());
            let _ = serve(&mut bus, odd, &asked, given);
        });
        Self {
            bench,
            asked: asks,
            stream,
            inhibitor,
        }
    }

    fn open(&self) -> Result<Login, Error> {
        Login::open(&self.bench.path("bus"))
    }
}

fn line(bus: &mut UnixStream) -> std::io::Result<String> {
    let mut line = vec![];
    while !line.ends_with(b"\r\n") {
        let mut byte = [0];
        bus.read_exact(&mut byte)?;
        line.extend(byte);
    }
    Ok(String::from_utf8(line).unwrap())
}

fn serve(
    bus: &mut UnixStream,
    odd: Odd,
    asked: &mpsc::Sender<(&'static str, Vec<u8>)>,
    inhibitor: UnixStream,
) -> std::io::Result<()> {
    let uid = nix::unistd::geteuid().to_string();
    let uid: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    assert_eq!(line(bus)?, format!("\0AUTH EXTERNAL {uid}\r\n"));
    if odd == Odd::NoAuth {
        return bus.write_all(b"REJECTED EXTERNAL\r\n");
    }
    bus.write_all(b"OK 0123456789abcdef\r\n")?;
    assert_eq!(line(bus)?, "NEGOTIATE_UNIX_FD\r\n");
    bus.write_all(b"AGREE_UNIX_FD\r\n")?;
    assert_eq!(line(bus)?, "BEGIN\r\n");
    let mut inhibitor = Some(inhibitor);
    loop {
        let mut data = vec![0; 16];
        bus.read_exact(&mut data)?;
        let number = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let (body, serial, fields) = (number(4), number(8), number(12));
        let more = (fields as usize).next_multiple_of(8) + body as usize;
        data.resize(16 + more, 0);
        bus.read_exact(&mut data[16..])?;
        let is = |member: &&&str| {
            let mut field = vec![3, 1, b's', 0];
            text(&mut field, member);
            data.windows(field.len()).any(|part| part == field)
        };
        let members = ["Hello", "AddMatch", "GetNameOwner", "Inhibit", "Get"];
        let member = *members.iter().find(is).unwrap();
        asked.send((member, data)).unwrap();
        let reply = |signature: &str, body: &[u8]| {
            message(2, &[(7, ":1.5"), (8, signature)], serial, 0, body)
        };
        let mut words = vec![];
        match odd {
            Odd::Refuses(what, name) if what == member => {
                text(&mut words, "no");
                let fields = [(4, name), (7, ":1.5"), (8, "s")];
                bus.write_all(&message(3, &fields, serial, 0, &words))?;
                continue;
            }
            Odd::NoAnswer(what) if what == member => continue,
            Odd::Hangup if member == "Inhibit" => return bus.shutdown(std::net::Shutdown::Both),
            _ => {}
        }
        match member {
            "Hello" => {
                text(&mut words, ":1.99");
                bus.write_all(&reply("s", &words))?;
                bus.write_all(&owner_changed(":1.99"))?; // a signal for someone else
            }
            "GetNameOwner" => {
                let mut late = vec![];
                text(&mut late, ":1.6");
                let fields = [(7, ":1.6"), (8, "s")];
                bus.write_all(&message(2, &fields, serial + 100, 0, &late))?; // answers another call
                let error = [(4, "org.example.Error"), (7, ":1.5"), (8, "s")];
                bus.write_all(&message(3, &error, serial + 100, 0, &late))?; // and so does this
                text(&mut words, if odd == Odd::NoOwner { "" } else { ":1.5" });
                bus.write_all(&reply("s", &words))?;
            }
            "Inhibit" if odd == Odd::NoFile => bus.write_all(&reply("h", &[0; 4]))?,
            "Inhibit" => {
                if odd == Odd::SleepBetween {
                    bus.write_all(&sleep_signal(":1.5", true))?;
                }
                let data = message(2, &[(7, ":1.5"), (8, "h")], serial, 1, &[0; 4]);
                let given = inhibitor.take().unwrap();
                let (parts, files) = ([std::io::IoSlice::new(&data)], [given.as_raw_fd()]);
                let rights = [ControlMessage::ScmRights(&files)];
                let flags = MsgFlags::empty();
                let sent = sendmsg::<()>(bus.as_raw_fd(), &parts, &rights, flags, None)?;
                assert_eq!(sent, data.len());
            }
            "Get" => {
                let preparing = u8::from(odd == Odd::Preparing);
                let value = [1, b'b', 0, 0, preparing, 0, 0, 0];
                bus.write_all(&reply("v", &value))?;
            }
            _ => bus.write_all(&reply("", &[]))?,
        }
    }
}

fn held(inhibitor: &UnixStream) -> bool {
    inhibitor.set_nonblocking(true).unwrap();
    let mut inhibitor = inhibitor;
    matches!(inhibitor.read(&mut [0]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

#[test]
fn the_inhibitor_is_held_as_long_as_the_session() {
    let bus = FakeBus::new(Odd::Nothing);
    let mut login = bus.open().unwrap();
    let asked: Vec<_> = bus.asked.try_iter().collect();
    let members: Vec<_> = asked.iter().map(|(member, _)| *member).collect();
    // the signals first: no sleep can begin unseen between two of them
    let order = [
        "Hello",
        "AddMatch",
        "AddMatch",
        "GetNameOwner",
        "Inhibit",
        "Get",
    ];
    assert_eq!(members, order);
    // each call has a number of its own, never 0
    let serials = asked.iter().map(|(_, data)| data[8..12].to_vec());
    assert!(serials.eq((1..=6u32).map(|n| n.to_le_bytes().to_vec())));
    let mut arguments = vec![];
    let why = "Release custom fan override before sleep";
    for argument in ["sleep", "Ayaneo3Companion", why, "delay"] {
        text(&mut arguments, argument);
    }
    assert!(asked[4].1.ends_with(&arguments));
    // the guardian looks in every round: a quiet bus is not waited for
    let began = Instant::now();
    for _ in 0..20 {
        login.check().unwrap();
    }
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(held(&bus.inhibitor));
    drop(login);
    assert!(!held(&bus.inhibitor));
}

#[test]
fn a_session_never_starts_into_a_sleep() {
    let preparing = "Sleep is preparing; fan control remains off.";
    let requested = "Suspend requested; firmware automatic restored before sleep.";
    let refused = "org.freedesktop.login1.OperationInProgress";
    for (odd, text) in [
        (Odd::Preparing, preparing),
        (Odd::SleepBetween, requested),
        (Odd::Refuses("Inhibit", refused), preparing),
    ] {
        let bus = FakeBus::new(odd);
        fails(bus.open(), "Pause", text);
        assert!(until(1.0, || !held(&bus.inhibitor)));
    }
}

#[test]
fn no_protection_no_fan() {
    let outcome = |odd| outcome_of(&FakeBus::new(odd).open().err().unwrap()).to_owned();
    assert_eq!(outcome(Odd::NoOwner), "fault");
    assert_eq!(outcome(Odd::NoFile), "fault");
    assert_eq!(outcome(Odd::Hangup), "pause"); // the bus went away
    assert_eq!(outcome(Odd::NoAnswer("Inhibit")), "retry");
    assert_eq!(outcome(Odd::NoAnswer("Hello")), "retry");
    let denied = "org.freedesktop.DBus.Error.AccessDenied";
    for odd in [Odd::NoAuth, Odd::Refuses("Inhibit", denied)] {
        let error = FakeBus::new(odd).open().err().unwrap();
        assert_eq!(error.name(), "PermissionError", "{error}");
    }
    assert!(Login::open(Path::new("/nowhere/bus")).is_err());
}

#[test]
fn a_refusal_of_the_bus_keeps_its_cause() {
    for (name, outcome) in [
        ("org.freedesktop.DBus.Error.ServiceUnknown", "fault"),
        ("org.freedesktop.DBus.Error.NameHasNoOwner", "fault"),
        ("org.freedesktop.DBus.Error.NoReply", "retry"),
        ("org.freedesktop.DBus.Error.Timeout", "retry"),
        ("org.freedesktop.DBus.Error.Failed", "fault"),
    ] {
        let bus = FakeBus::new(Odd::Refuses("Inhibit", name));
        let error = bus.open().err().unwrap();
        let text = "Fan suspend protection is unavailable.";
        assert_eq!(
            (error.message(), outcome_of(&error)),
            (text, outcome),
            "{name}"
        );
    }
}

#[test]
fn every_sign_of_a_sleep_ends_the_session() {
    let check = |signals: &[Vec<u8>]| {
        let bus = FakeBus::new(Odd::Nothing);
        let mut login = bus.open().unwrap();
        let mut stream = bus.stream.recv().unwrap();
        for signal in signals {
            stream.write_all(signal).unwrap();
        }
        login.check()
    };
    let awake = sleep_signal(":1.5", false);
    check(&[]).unwrap();
    check(&[awake.clone(), owner_changed("org.example")]).unwrap();
    let requested = "Suspend requested; firmware automatic restored before sleep.";
    fails(
        check(&[awake.clone(), sleep_signal(":1.5", true)]),
        "Pause",
        requested,
    );
    let restarted = "login1 restarted; fan sleep protection must be renewed.";
    fails(check(&[owner_changed(LOGIN1)]), "Pause", restarted);
    let foreign = "Unexpected sleep signal owner; fan control withdrawn.";
    fails(
        check(&[sleep_signal(":1.6", true)]),
        "RuntimeError",
        foreign,
    );
    let flood = "Fan sleep event queue exceeded its bounded budget.";
    fails(check(&vec![awake; 40]), "RuntimeError", flood);
    // the bus goes away
    let bus = FakeBus::new(Odd::Nothing);
    let mut login = bus.open().unwrap();
    let stream = bus.stream.recv().unwrap();
    stream.shutdown(std::net::Shutdown::Both).unwrap();
    assert_eq!(outcome_of(&login.check().unwrap_err()), "pause");
}
