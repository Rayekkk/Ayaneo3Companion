// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Real guardians and backups, real sockets, locks and SIGKILLs, over files that play the `ayaneo_ec` device. The test
//! program starts itself again as `fan-guardian` and `fan-backup` ([`worker`]). Time is real here: what is tested are
//! the limits between processes.

use std::os::fd::AsRawFd;
use std::os::unix::fs::symlink;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use dk::{Error, Map, Value, json};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use super::bench::{AUTOMATIC_RPM, Bench, CURVE, flat, stat, until};
use crate::core::testing::{alone, env, op, run};
use crate::core::work::Kind;
use crate::core::{Env, Module, Name, Root};
use crate::fan::client::{Client, Local};
use crate::fan::hwmon::{Attributes, TIMED_OUT, fault, retry};
use crate::fan::policy::{BALANCED, HARD_MAX_C, Settings};
use crate::fan::system::{Channel, Host, Times, fan_unowned, monotonic, sleep};
use crate::fan::{Fan, Hardware, Watchdog};

/// Whose name makes a sensor the GPU's.
const GPU: &str = "sys/class/hwmon/hwmon1/name";

fn pid(client: &Client, which: &str) -> Pid {
    Pid::from_raw(client.snapshot()[which].as_i64().unwrap() as i32)
}

fn send(client: &Client, which: &str, signal: Signal) {
    kill(pid(client, which), signal).unwrap();
}

/// Whether the signal was sent to the stopped process, which has not taken it yet.
fn waiting(process: Pid, signal: Signal) -> bool {
    let status = std::fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    let pending = status.lines().find_map(|line| line.strip_prefix("ShdPnd:"));
    let pending = u64::from_str_radix(pending.unwrap().trim(), 16).unwrap();
    pending & 1 << (signal as u32 - 1) != 0
}

/// Until the guardian reports this.
#[track_caller]
fn reports(client: &Client, seconds: f64, wanted: impl Fn(&Map<String, Value>) -> bool) {
    let seen = until(seconds, || {
        client.pump().unwrap();
        wanted(&client.snapshot())
    });
    assert!(seen, "{:?}", client.snapshot());
}

/// How the session ended, for the plugin.
#[track_caller]
fn ended(client: &Client, seconds: f64) -> (String, String) {
    assert!(until(seconds, || client.pump().is_err()), "still runs");
    client.close().unwrap();
    let state = client.snapshot();
    assert_eq!(state["active"], false);
    assert_eq!(state["automatic"], true);
    let text = |key: &str| state[key].as_str().unwrap().to_owned();
    (text("outcome"), text("error"))
}

/// Start in a thread of its own, as the plugin does.
fn starting(bench: &Bench) -> (Arc<Client>, std::thread::JoinHandle<Result<(), dk::Error>>) {
    let client = Arc::new(bench.client());
    let same = client.clone();
    (client, std::thread::spawn(move || same.start()))
}

// ---- the end of the plugin, the guardian, the backup

#[test]
fn a_killed_plugin_gives_the_fan_back() {
    let bench = Bench::new();
    let mut plugin = bench.program("plugin").spawn().unwrap();
    assert!(until(6.0, || bench.marked("plugin-runs")));
    assert_eq!(bench.duty(), Some(30));
    plugin.kill().unwrap();
    plugin.wait().unwrap();
    assert_eq!(bench.released(3.0)["outcome"], "pause");
    bench.no_fault();
}

#[test]
fn a_silent_plugin_loses_nothing() {
    let bench = Bench::new();
    let client = bench.running();
    let backup = pid(&client, "backup_pid");
    let worked = || {
        let stat = stat(backup.as_raw()).unwrap();
        stat[11].parse::<u32>().unwrap() + stat[12].parse::<u32>().unwrap()
    };
    let before = worked();
    sleep(3.5); // longer than the backup waits for the guardian
    // hundredths of a second of the processor: it sleeps between its looks
    assert!(worked() - before < 35, "{}", worked() - before);
    reports(&client, 1.0, |state| {
        state["sampled_at"].as_f64() > Some(monotonic() - 1.0)
    });
    assert_eq!(client.snapshot()["active"], true);
    assert_eq!(bench.duty(), Some(30));
    client.close().unwrap();
}

#[test]
fn a_killed_guardian_is_recovered_by_its_backup() {
    let bench = Bench::new();
    let client = bench.running();
    let backup = pid(&client, "backup_pid");
    let holds_back_sleep = |pid: Pid| bench.marked(&format!("inhibitor-{pid}"));
    assert!(holds_back_sleep(pid(&client, "guardian_pid")) && holds_back_sleep(backup));
    send(&client, "guardian_pid", Signal::SIGKILL);
    assert_eq!(bench.released(2.0)["reason"], "Fan owner died");
    assert!(!holds_back_sleep(backup));
    assert_eq!(
        ended(&client, 2.0),
        ("retry".into(), "Fan owner died".into())
    );
    let state = client.snapshot();
    assert_eq!(state["override"], Value::Null);
    assert_eq!(state["automatic_reads"], 3);
    let record = bench.json("last-fault.json");
    assert_eq!(record["session"], state["session"]);
    assert_eq!(record["outcome"], "retry");
    assert!(client.configure(true, &CURVE).is_err());
}

/// The backup of 1.5.0 was a copy of the guardian's own memory: an error at its end ran on into the guardian's code.
#[test]
fn the_backup_is_a_program_of_its_own() {
    let bench = Bench::new();
    let client = bench.started();
    let runs = |which: &str, role: &str| {
        let line = std::fs::read(format!("/proc/{}/cmdline", pid(&client, which))).unwrap();
        line.split(|byte| *byte == 0)
            .any(|arg| arg == role.as_bytes())
    };
    assert!(runs("guardian_pid", "fan-guardian") && !runs("guardian_pid", "fan-backup"));
    assert!(runs("backup_pid", "fan-backup") && !runs("backup_pid", "fan-guardian"));
    client.close().unwrap();
}

#[test]
fn a_killed_backup_ends_the_session() {
    let bench = Bench::new();
    let client = bench.running();
    send(&client, "backup_pid", Signal::SIGKILL);
    let receipt = bench.released(3.0);
    assert_eq!(receipt["reason"], "Independent backup watchdog died.");
    assert_eq!(ended(&client, 1.0).0, "retry");
}

/// A session at 0 % (a forced stop, the worst to be left with) whose two processes are killed.
fn killed(bench: &Bench, order: [&str; 2]) -> Client {
    let client = bench.running_at(&flat(0, 100));
    for process in order {
        bench.send(pid(&client, process), Signal::SIGSTOP).unwrap(); // neither sees the end of the other
    }
    for process in order {
        send(&client, process, Signal::SIGKILL);
    }
    assert!(until(2.0, || fan_unowned(&bench.root())));
    assert_eq!(bench.duty(), Some(0));
    client
}

/// Nobody is left to release the fan, so its next session does, whichever of the two died first.
#[test]
fn the_next_session_frees_what_two_killed_processes_left() {
    for order in [
        ["guardian_pid", "backup_pid"],
        ["backup_pid", "guardian_pid"],
    ] {
        let bench = Bench::new();
        let client = killed(&bench, order);
        let folder = bench.run(client.snapshot()["session"].as_str().unwrap());
        let began = monotonic();
        assert!(client.close().is_err()); // no proof
        assert!(monotonic() - began < 1.0, "nobody is left to wait for");
        assert!(client.gone() && folder.exists());
        let next = bench.started();
        assert_eq!(bench.duty(), None);
        assert!(!folder.exists());
        next.close().unwrap();
        bench.released(0.5);
    }
}

/// The next session frees the fan before it reads anything that may fail.
#[test]
fn a_failed_first_reading_never_leaves_an_old_duty() {
    for (failure, class) in [
        ("no sensor", "Retry"),
        ("too hot", "Fault"),
        ("no tach", "Fault"),
    ] {
        let bench = Bench::new();
        killed(&bench, ["guardian_pid", "backup_pid"]);
        match failure {
            "no sensor" => bench.scratch.write(GPU, "nvme\n"),
            "too hot" => bench.heat(106, 44),
            _ => bench.mark("tach", "none"),
        }
        let error = bench.client().start().unwrap_err();
        assert_eq!(bench.duty(), None, "{failure}: {error:?}");
        assert_eq!(error.name(), class, "{failure}: {error:?}");
        assert!(bench.freed(0.5));
    }
}

/// The module over the real processes.
async fn begun(bench: &Bench, env: &Env, enabled: bool) -> Fan {
    let mut state = Settings::default().to_json();
    state["enabled"] = json!(enabled);
    let saved = json!({ "state": state }).to_string();
    bench.scratch.write("settings/fan_settings.json", saved);
    let fan = Fan::with(Arc::new(Local(bench.host())));
    let start = op(env, Name::Fan, Kind::Start).0;
    fan.start(start).await.unwrap();
    fan
}

#[test]
fn a_curve_goes_on_once_the_missing_sensor_is_back() {
    run(async {
        let bench = Bench::new();
        killed(&bench, ["guardian_pid", "backup_pid"]);
        bench.scratch.write(GPU, "nvme\n");
        let env = env(&bench.scratch);
        let fan = begun(&bench, &env, true).await;
        let wait = || tokio::time::sleep(Duration::from_millis(100));
        while env.diag.find("session_ended").is_none() {
            wait().await;
        }
        assert_eq!(bench.duty(), None);
        bench.scratch.write(GPU, "amdgpu\n");
        for _ in 0..50 {
            wait().await;
        }
        assert_eq!(bench.duty(), Some(38));
        let state = op(&env, Name::Fan, Kind::Work).0;
        let state = fan.call(state, "fan_get_state", vec![]).await.unwrap();
        assert_eq!(state["settings"]["enabled"], true);
        assert_eq!(state["error"], "");
        fan.closing();
        fan.unload(op(&env, Name::Fan, Kind::Cleanup).0)
            .await
            .unwrap();
        bench.released(0.5);
    });
}

/// As while login1 or the bus restarts.
#[test]
fn a_curve_goes_on_once_the_system_bus_is_back() {
    run(async {
        let bench = Bench::new();
        bench.mark("no-bus", "");
        let env = env(&bench.scratch);
        let fan = begun(&bench, &env, true).await;
        let wait = || tokio::time::sleep(Duration::from_millis(100));
        while env.diag.find("session_ended").is_none() {
            wait().await;
        }
        // its backup ends in real time, the waits between the starts do not
        assert!(until(10.0, || fan_unowned(&bench.root())));
        bench.unmark("no-bus");
        for _ in 0..50 {
            wait().await;
        }
        assert_eq!(bench.duty(), Some(38));
        fan.closing();
        let end = op(&env, Name::Fan, Kind::Cleanup).0;
        fan.unload(end).await.unwrap();
        bench.released(0.5);
    });
}

/// With Fan Control off and at an uninstall nothing else would ever free the fan.
#[test]
fn an_old_duty_is_released_without_a_temperature() {
    run(async {
        // also when nothing at all can be read of the fan: then the release has no proof, and says so
        for uninstall in [false, true] {
            let bench = Bench::new();
            let env = env(&bench.scratch);
            let fan = begun(&bench, &env, false).await;
            killed(&bench, ["guardian_pid", "backup_pid"]);
            bench.mark("tach", "none");
            let seen = Local(bench.host()).read_automatic();
            assert_eq!(seen["ownership"]["state"], "unavailable");
            match uninstall {
                true => {
                    let end = op(&env, Name::Fan, Kind::Cleanup).0;
                    assert!(fan.uninstall(end).await.is_err());
                }
                false => drop(begun(&bench, &env, false).await),
            }
            assert_eq!(bench.duty(), None);
            assert!(env.diag.find("orphan_release_failed").is_some());
        }
        for uninstall in [false, true] {
            let bench = Bench::new();
            let env = env(&bench.scratch);
            let fan = begun(&bench, &env, false).await;
            killed(&bench, ["guardian_pid", "backup_pid"]);
            bench.heat(106, 44);
            let seen = Local(bench.host()).read_automatic();
            assert_eq!(seen["valid"], false);
            let reason = "Invalid APU temperature reading.";
            assert_eq!(seen["ownership"]["reason"], reason);
            assert_eq!(seen["ownership"]["blocked"], true); // no curve runs without a temperature
            assert_eq!(seen["ownership"]["state"], "external_override");
            let fan = match uninstall {
                true => {
                    let end = op(&env, Name::Fan, Kind::Cleanup).0;
                    fan.uninstall(end).await.unwrap();
                    fan
                }
                false => begun(&bench, &env, false).await,
            };
            assert_eq!(bench.duty(), None);
            assert!(env.diag.find("orphan_release_failed").is_none());
            let state = op(&env, Name::Fan, Kind::Work).0;
            let state = fan.call(state, "fan_get_state", vec![]).await.unwrap();
            assert_eq!(state["error"], "");
            bench.released(0.5);
        }
    });
}

/// The firmware had the fan since: a duty that is set later is another tool's.
#[test]
fn a_look_ends_what_two_killed_processes_left() {
    run(async {
        for start in [false, true] {
            let bench = Bench::new();
            let env = env(&bench.scratch);
            let mut fan = begun(&bench, &env, false).await;
            killed(&bench, ["guardian_pid", "backup_pid"]);
            let before = Local(bench.host()).last_session();
            bench.poke("pwm1_enable", 2);
            match start {
                true => fan = begun(&bench, &env, false).await,
                false => {
                    let look = op(&env, Name::Fan, Kind::Work).0;
                    fan.call(look, "fan_get_state", vec![]).await.unwrap();
                }
            }
            bench.poke_duty(128);
            let end = op(&env, Name::Fan, Kind::Cleanup).0;
            fan.uninstall(end).await.unwrap();
            assert_eq!(bench.duty(), Some(50));
            // the rest of it stays: a fault of this boot counts at the next start
            let last = Local(bench.host()).last_session();
            assert_eq!(last["session"], before["session"]);
            assert!(env.diag.find("foreign_override_left").is_some());
        }
    });
}

/// Its start gives up after nine refused releases; then the choice is off, and the old duty goes all the same.
#[test]
fn a_start_that_cannot_release_at_first_leaves_no_old_duty() {
    run(async {
        let bench = Bench::new();
        killed(&bench, ["guardian_pid", "backup_pid"]);
        bench.mark("release-fails", "9");
        let env = env(&bench.scratch);
        let fan = begun(&bench, &env, true).await;
        while env.diag.find("control_fault").is_none() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // waits for what the monitor still does
        let off = op(&env, Name::Fan, Kind::Work).0;
        let state = fan.call(off, "fan_set_enabled", vec![json!(false)]);
        assert_eq!(state.await.unwrap()["settings"]["enabled"], false);
        assert_eq!(bench.duty(), None);
        bench.released(0.5);
    });
}

/// Turned off before its first session, which would have released it.
#[test]
fn an_old_duty_goes_also_when_the_fan_is_turned_off_right_after_the_start() {
    run(async {
        let bench = Bench::new();
        killed(&bench, ["guardian_pid", "backup_pid"]);
        assert_eq!(bench.duty(), Some(0));
        let env = env(&bench.scratch);
        let fan = begun(&bench, &env, true).await;
        let off = op(&env, Name::Fan, Kind::Work).0;
        let state = fan.call(off, "fan_set_enabled", vec![json!(false)]);
        let state = state.await.unwrap();
        assert_eq!(state["ownership"]["state"], "firmware_auto");
        assert_eq!(state["error"], "");
        bench.released(0.5);
    });
}

/// Killed one after the other, the second has time to release.
#[test]
fn the_one_that_lives_longer_releases() {
    for order in [
        ["guardian_pid", "backup_pid"],
        ["backup_pid", "guardian_pid"],
    ] {
        let bench = Bench::new();
        let client = bench.running();
        send(&client, order[0], Signal::SIGKILL);
        assert!(until(1.0, || bench.duty().is_none()));
        let _ = bench.send(pid(&client, order[1]), Signal::SIGKILL);
        assert!(bench.freed(1.0));
    }
}

#[test]
fn a_hanging_guardian_is_killed() {
    let bench = Bench::new();
    let client = bench.running();
    bench.mark("hang", "20");
    let receipt = bench.released(7.0);
    assert_eq!(receipt["reason"], "Fan owner progress lease expired");
    assert_eq!(ended(&client, 1.0).0, "retry");
    assert_eq!(client.returncode(), Some(-9));
}

/// The two writes of a start and the one of a change. After the first one the fan runs at whatever duty the EC still had.
#[test]
fn a_guardian_killed_between_two_writes_is_recovered() {
    for position in [1, 2, 3] {
        let bench = Bench::new();
        let client = bench.started();
        bench.mark("kill-after-write", &position.to_string());
        let started = client.configure(true, &CURVE);
        assert_eq!(started.is_ok(), position == 3);
        if position == 3 {
            let _ = client.configure(true, &flat(100, 100));
        }
        assert!(until(4.0, || client.gone()));
        assert_eq!(client.returncode(), Some(-9));
        bench.released(4.0);
    }
}

#[test]
fn sigterm_releases_after_the_transaction() {
    let bench = Bench::new();
    let client = bench.running();
    bench.mark("term-after-write", "3");
    let _ = client.configure(true, &flat(100, 100));
    let receipt = bench.released(3.0);
    let text = "Stopped by SIGTERM; firmware automatic restored.";
    assert_eq!(receipt["reason"], text);
    assert_eq!(receipt["outcome"], "pause");
    client.close().unwrap();
    assert_eq!(client.returncode(), Some(0));

    let bench = Bench::new();
    let client = bench.running();
    let backup = pid(&client, "backup_pid");
    send(&client, "guardian_pid", Signal::SIGTERM);
    send(&client, "backup_pid", Signal::SIGTERM);
    assert_eq!(bench.released(3.0)["outcome"], "pause");
    assert!(!bench.marked(&format!("inhibitor-{backup}")));
    bench.no_fault();
}

/// It takes no fault for what is none, and does not kill a guardian that can still end by itself.
#[test]
fn a_backup_told_to_end_releases_the_fan() {
    let bench = Bench::new();
    let client = bench.running();
    let guardian = pid(&client, "guardian_pid");
    bench.send(guardian, Signal::SIGSTOP).unwrap();
    send(&client, "backup_pid", Signal::SIGTERM);
    assert!(until(4.0, || bench.inhibitors() == [guardian.as_raw()]));
    assert_eq!(bench.duty(), None);
    kill(guardian, Signal::SIGCONT).unwrap();
    assert_eq!(ended(&client, 3.0).0, "pause");
    assert_eq!(client.returncode(), Some(0));
    bench.no_fault();
}

/// Decky deletes the plugin's folder before an update stops the plugin.
#[test]
fn a_deleted_plugin_folder_takes_no_protection_away() {
    let bench = Bench::new();
    bench.mark("own-program", "");
    bench.mark("delete-program", ""); // between the start of the guardian and of its backup
    let client = bench.running();
    assert!(!bench.path("plugin").exists());
    assert_eq!(bench.duty(), Some(30));
    send(&client, "guardian_pid", Signal::SIGKILL);
    assert_eq!(bench.released(2.0)["reason"], "Fan owner died");
}

// ---- stopping

#[test]
fn a_stop_during_the_start_releases_and_ends() {
    let bench = Bench::new();
    bench.poke_duty(77); // what an earlier session left
    bench.mark("hang", "0.6");
    let (client, start) = starting(&bench);
    assert!(until(3.0, || !bench.marked("hang")));
    let began = monotonic();
    client.withdraw();
    // it may have become ready just before it heard of the stop
    if start.join().unwrap().is_ok() {
        client.close().unwrap();
    }
    assert!(monotonic() - began < 4.0);
    bench.released(1.0);

    assert_eq!(bench.client().close(), Ok(())); // one that never started has nothing to prove
    let stopped = bench.client();
    stopped.withdraw();
    assert!(stopped.start().is_err());
    assert!(stopped.gone());
}

/// Nothing in it waits for a limit of its own, the shortest of which is 2 s. A stop that the load of the computer held up
/// is tried again. That the backup is told of it is seen in the next test.
#[test]
fn a_stop_is_quick() {
    let took = || {
        let bench = Bench::new();
        let client = bench.running();
        let began = monotonic();
        client.withdraw();
        assert!(until(10.0, || bench.duty().is_none()));
        client.close().unwrap();
        let took = monotonic() - began;
        let state = client.snapshot();
        assert_eq!(state["kind"], "closed");
        assert_eq!(state["outcome"], "pause");
        assert_eq!(client.returncode(), Some(0));
        assert_eq!(bench.released(0.5)["outcome"], "pause");
        assert!(!bench.run(state["session"].as_str().unwrap()).exists());
        bench.no_fault();
        took
    };
    let tries = Vec::from_iter((0..5).map(|_| took()).take_while(|took| *took >= 2.0));
    assert!(tries.len() < 5, "{tries:?}");
}

/// While its backup lives the fan is not free, but it is not waited for without a limit.
#[test]
fn a_guardian_gives_its_backup_two_seconds_to_end() {
    let bench = Bench::new();
    let client = bench.running();
    let session = client.snapshot()["session"].as_str().unwrap().to_owned();
    let backup = pid(&client, "backup_pid");
    bench.send(backup, Signal::SIGSTOP).unwrap();
    let channel = client.channel().unwrap();
    let began = monotonic();
    client.withdraw();
    let closed = until_packet(&channel, |packet| packet["kind"] == "closed");
    assert!(monotonic() - began >= 2.0, "{closed}");
    // left to its own next look it would take up to half a second more
    assert!(waiting(backup, Signal::SIGTERM), "it was not told");
    assert_eq!(closed["automatic"], true);
    assert!(until(10.0, || client.gone()));
    assert!(bench.run(&session).exists(), "the backup still needs it");
    kill(backup, Signal::SIGCONT).unwrap();
    bench.released(5.0);
    assert!(until(5.0, || !bench.run(&session).exists()));
    bench.no_fault();
}

/// The guardian cannot prove the release any more, so the plugin waits for its backup's.
#[test]
fn a_release_by_the_backup_is_waited_for() {
    let bench = Bench::new();
    let client = bench.running();
    bench.mark("release-fails", "4"); // each costs it a tenth of a second
    send(&client, "guardian_pid", Signal::SIGKILL);
    assert_eq!(client.close(), Ok(()));
    assert_eq!(client.snapshot()["error"], "Fan owner died");
    bench.released(0.5);
}

#[test]
fn a_release_is_repeated_until_it_works() {
    let bench = Bench::new();
    let client = bench.running();
    // the backup's whole first round; then it looks for a guardian that is already gone
    bench.mark("release-fails", "8");
    send(&client, "guardian_pid", Signal::SIGKILL);
    bench.released(6.0);
    assert_eq!(bench.content("release-fails").unwrap(), "0");
}

/// /run is full: what cannot be written down never keeps the override.
#[test]
fn a_full_run_folder_never_holds_up_a_release() {
    for killed in [false, true] {
        let bench = Bench::new();
        let client = bench.running();
        let session = bench.run(client.snapshot()["session"].as_str().unwrap());
        // a link to nowhere cannot be opened for writing, and is not there when asked for
        symlink("/nowhere/stop", session.join("stop")).unwrap();
        std::fs::create_dir(session.join("reason.json")).unwrap();
        match killed {
            true => send(&client, "guardian_pid", Signal::SIGKILL),
            false => client.withdraw(),
        }
        let last = bench.run("last.json");
        let _ = std::fs::remove_file(&last);
        let _ = std::fs::create_dir(&last);
        assert!(until(6.0, || bench.duty().is_none()));
        assert!(bench.freed(4.0));
    }
}

// ---- what the guardian decides

#[test]
fn a_curve_runs_stops_and_is_turned_off() {
    let bench = Bench::new();
    let client = bench.running();
    let state = client.snapshot();
    assert_eq!(state["target"], 30);
    assert_eq!(state["override"], 30);
    assert_eq!(state["active"], true);
    assert_eq!(state["automatic"], false);
    let temperatures = json!({"k10temp": 45.0, "amdgpu": 44.0});
    assert_eq!(state["temperatures"], temperatures);
    // a stop is not the firmware's own control
    client.configure(true, &flat(0, 100)).unwrap();
    // 5 s, then 5 % every 2 s
    reports(&client, 25.0, |state| state["stop_verified"] == true);
    let state = client.snapshot();
    assert_eq!(state["target"], 0);
    assert_eq!(state["override"], 0);
    // it starts again at once when it gets warm
    bench.heat(99, 60);
    reports(&client, 1.5, |state| state["target"].as_i64() >= Some(10));
    client.configure(false, &CURVE).unwrap();
    let state = client.snapshot();
    assert_eq!(state["automatic"], true);
    assert_eq!(state["override"], Value::Null);
    assert_eq!(state["stop_verified"], false);
    assert_eq!(bench.duty(), None);
    bench.heat(45, 44);
    client.configure(true, &CURVE).unwrap();
    assert_eq!(bench.duty(), Some(30));
    client.close().unwrap();
    bench.no_fault();
}

#[test]
fn the_hotter_sensor_counts() {
    let bench = Bench::new();
    bench.heat(45, 85);
    let client = bench.running_at(&BALANCED);
    assert_eq!(client.snapshot()["target"], 92);
    bench.heat(72, 47);
    reports(&client, 1.5, |state| {
        state["temperatures"]["k10temp"] == 72.0
    });
    assert_eq!(client.snapshot()["active"], true);
    client.close().unwrap();
    bench.no_fault();
}

#[test]
fn a_hundred_degrees_is_full_speed_whatever_the_curve_says() {
    let bench = Bench::new();
    let client = bench.running_at(&flat(10, 40));
    bench.heat(60, HARD_MAX_C as i64);
    assert!(until(1.5, || bench.duty() == Some(100)));
    reports(&client, 1.5, |state| state["target"] == 100);
    sleep(1.0); // the guardian and its backup agree on it
    reports(&client, 1.0, |state| {
        state["override"] == 100 && state["active"] == true
    });
    client.close().unwrap();
}

/// The fan's lock held for a moment longer than the backup waits for it is no reason to kill the guardian.
#[test]
fn a_slow_transaction_at_a_hundred_degrees_is_not_killed_by_its_backup() {
    let bench = Bench::new();
    let client = bench.running_at(&flat(10, 40));
    bench.heat(60, HARD_MAX_C as i64);
    bench.mark("hang", "1.0"); // longer than the backup waits for the fan, shorter than its lease
    reports(&client, 5.0, |state| {
        state["target"] == 100 && state["override"] == 100 && state["active"] == true
    });
    bench.no_fault();
    client.close().unwrap();
}

/// A backup that sees the guardian's ownership gone fails the session instead of swallowing it.
#[test]
fn a_backup_faults_when_another_writer_takes_the_fan() {
    let bench = Bench::new();
    let client = bench.running_at(&flat(10, 40));
    bench.heat(60, HARD_MAX_C as i64);
    assert!(until(1.5, || bench.duty() == Some(100)));
    reports(&client, 1.5, |state| state["target"] == 100);
    sleep(1.0); // the guardian and its backup agree on the hard maximum
    bench
        .send(pid(&client, "guardian_pid"), Signal::SIGSTOP)
        .unwrap();
    bench.poke_duty(50);
    let text = "Fan ownership changed before independent hard maximum.";
    assert_eq!(ended(&client, 5.0), ("fault".into(), text.into()));
    let record = bench.json("last-fault.json");
    assert_eq!(record["stage"], "backup_sensor");
    assert_eq!(record["reason"], text);
    assert_eq!(record["outcome"], "fault");
    bench.released(2.0);
}

/// The backup's target is no foreign one: the guardian takes it over, and goes on from there.
#[test]
fn full_speed_set_by_the_backup_is_taken_over() {
    let bench = Bench::new();
    let client = bench.running();
    let session = client.snapshot()["session"].as_str().unwrap().to_owned();
    bench.full_speed(&session, 100);
    reports(&client, 4.0, |state| state["target"] == 100);
    assert!(!bench.run(&session).join("hard-max").exists());
    assert_eq!(client.snapshot()["active"], true);
    client.close().unwrap();
    bench.no_fault();
}

/// Full speed of the fan alone does not prove that the backup set it.
#[test]
fn full_speed_the_backup_did_not_write_down_is_a_fault() {
    let bench = Bench::new();
    let client = bench.running();
    let session = client.snapshot()["session"].as_str().unwrap().to_owned();
    bench.full_speed(&session, 30);
    let text = "Independent hard maximum readback changed.";
    assert_eq!(ended(&client, 4.0), ("fault".into(), text.into()));
    bench.released(1.0);
}

#[test]
fn a_curve_set_at_a_hundred_degrees_starts_with_full_speed() {
    let bench = Bench::new();
    let client = bench.running_at(&flat(10, 40));
    let [guardian, backup] = ["guardian_pid", "backup_pid"].map(|which| pid(&client, which));
    for process in [backup, guardian] {
        bench.send(process, Signal::SIGSTOP).unwrap(); // the command is the first thing it sees then
    }
    bench.heat(HARD_MAX_C as i64, 60);
    let channel = client.channel().unwrap();
    let curve = flat(11, 40);
    let command = json!({"op": "configure", "enabled": true, "curve": curve, "revision": 2});
    channel.send(&command).unwrap();
    kill(guardian, Signal::SIGCONT).unwrap();
    let answer = until_packet(&channel, |packet| packet["kind"] == "configured");
    assert_eq!(answer["revision"], 2);
    assert_eq!(answer["target"], 100);
    kill(backup, Signal::SIGCONT).unwrap();
    client.close().unwrap();
}

#[test]
fn the_backup_cools_beside_a_frozen_guardian() {
    let bench = Bench::new();
    let client = bench.running_at(&flat(0, 40));
    bench
        .send(pid(&client, "guardian_pid"), Signal::SIGSTOP)
        .unwrap();
    bench.heat(100, 60);
    assert!(until(1.5, || bench.duty() == Some(100)));
    bench.released(6.0);
    assert!(until(1.0, || client.gone()));
    assert_eq!(client.returncode(), Some(-9));
}

#[test]
fn a_fan_that_does_not_turn_is_given_back() {
    for tach in ["0", "400"] {
        let bench = Bench::new();
        bench.mark("tach-grace", "1");
        bench.mark("tach", tach);
        let client = bench.running_at(&flat(10, 100));
        let text = "Fan did not reach a stable running speed.";
        assert_eq!(ended(&client, 5.0), ("fault".into(), text.into()));
        assert_eq!(bench.json("last-fault.json")["stage"], "tach");
        bench.released(1.0);
    }
}

/// The rotor coasts: that is neither a fault yet nor a stop already.
#[test]
fn a_fan_gets_its_time_to_stop() {
    let bench = Bench::new();
    bench.mark("tach", "900");
    let client = bench.running_at(&flat(0, 100));
    let first = client.snapshot()["samples"].as_i64().unwrap();
    reports(&client, 10.0, |state| {
        state["samples"].as_i64() >= Some(first + 4)
    });
    let state = client.snapshot();
    assert_eq!(state["active"], true);
    assert_eq!(state["stop_verified"], false);
    bench.mark("tach", "0");
    reports(&client, 4.0, |state| state["stop_verified"] == true);
    client.close().unwrap();
    bench.no_fault();
}

/// The answer to a new curve says so only when the fan stands still.
#[test]
fn the_answer_to_a_stop_tells_whether_the_fan_stands_still() {
    for (tach, curve, stands) in [
        ("0", flat(0, 100), true),
        ("900", flat(0, 100), false),
        ("0", CURVE, false),
    ] {
        let bench = Bench::new();
        bench.mark("tach", tach);
        let client = bench.started();
        let channel = client.channel().unwrap();
        let command = json!({"op": "configure", "enabled": true, "curve": curve, "revision": 1});
        channel.send(&command).unwrap();
        let answer = until_packet(&channel, |packet| packet["kind"] == "configured");
        assert_eq!(answer["stop_verified"], stands, "{answer}");
        client.close().unwrap();
    }
}

/// Without any cooling, each time the curve changes.
#[test]
fn a_lower_curve_slows_the_fan() {
    let bench = Bench::new();
    let client = bench.running();
    assert_eq!(client.snapshot()["writes"], 1);
    client.configure(true, &flat(60, 100)).unwrap();
    reports(&client, 4.0, |state| state["target"] == 60);
    assert_eq!(client.snapshot()["writes"], 2);
    client.configure(true, &flat(10, 100)).unwrap();
    reports(&client, 15.0, |state| state["target"].as_i64() < Some(60));
    client.close().unwrap();
}

/// The first packet of this kind.
#[track_caller]
fn until_packet(channel: &Channel, wanted: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..50 {
        assert!(channel.readable(5.0).unwrap(), "silent");
        let packet = channel.receive().unwrap().expect("the end");
        let packet = serde_json::from_slice(&packet).unwrap();
        if wanted(&packet) {
            return packet;
        }
    }
    panic!("not among 50 packets");
}

/// The fan, the sensors, the socket and /run are used as often as planned, not as often as possible.
#[test]
fn a_session_keeps_its_pace() {
    let bench = Bench::new();
    let client = bench.started();
    let channel = client.channel().unwrap();
    let telemetry = |least: i64| {
        until_packet(&channel, |packet| {
            packet["kind"] == "telemetry" && packet["samples"].as_i64() >= Some(least)
        })
    };
    // once a second without a curve
    let first = telemetry(1);
    let later = telemetry(first["samples"].as_i64().unwrap() + 2);
    let at = |packet: &Value| packet["sampled_at"].as_f64().unwrap();
    assert!(at(&later) - at(&first) > 1.999, "{first} {later}");
    assert_eq!(later["stop_verified"], false); // it stands still by the firmware's will
    // with one the fan and the report each half a second, the receipt each two
    let receipt = || bench.json("last.json");
    let before = receipt()["monotonic"].as_f64().unwrap();
    assert!(until(4.0, || receipt()["monotonic"].as_f64() > Some(before)));
    // half-way between two receipts: the one written at the command is then less than two
    // seconds before the next periodic one, so collecting it would break the pace below
    sleep(1.0);
    client.configure(true, &CURVE).unwrap();
    // the command writes one receipt at once; it is not one of the two-second receipts
    let written = receipt()["monotonic"].as_f64().unwrap();
    while channel.receive().is_ok() {}
    let (began, looks) = (monotonic(), bench.looks());
    let (mut reports, mut receipts, mut pulses) = (0, vec![], vec![]);
    let session = client.snapshot()["session"].as_str().unwrap().to_owned();
    let seen = until(20.0, || {
        while channel.receive().is_ok() {
            reports += 1;
        }
        let at = receipt()["monotonic"].as_f64();
        if let Some(at) = at.filter(|at| *at > written && receipts.last() != Some(at)) {
            receipts.push(at);
        }
        let pulse = bench.json(&format!("{session}/pulse.json"))["monotonic"].as_f64();
        pulses.extend(pulse.filter(|at| pulses.last() != Some(at)));
        receipts.len() == 4
    });
    assert!(seen, "{receipts:?}");
    let looks = bench.looks() - looks;
    let most = (monotonic() - began) / 0.5 + 2.0;
    assert!(f64::from(reports) <= most, "{reports} reports, not {most}");
    assert!(f64::from(looks) <= most, "{looks} readings, not {most}");
    let most = (monotonic() - began) + 2.0; // a sign of life each second
    assert!(pulses.len() as f64 <= most, "{pulses:?}");
    let spaced = receipts.windows(2).all(|pair| pair[1] - pair[0] > 1.999);
    assert!(spaced, "{receipts:?}");
    client.close().unwrap();
}

/// As with a plugin that hangs: what cannot be told to it is left out.
#[test]
fn a_session_goes_on_while_nobody_reads_its_reports() {
    let bench = Bench::new();
    let (ours, its) = Channel::pair().unwrap();
    let same = Channel(its.0.try_clone().unwrap());
    let mut program = bench.host().program("fan-guardian", &["0".into()]);
    let mut guardian = program.stdin(its.0).spawn().unwrap();
    drop(program);
    until_packet(&ours, |packet| packet["kind"] == "ready");
    let command = json!({"op": "configure", "enabled": true, "curve": CURVE, "revision": 1});
    ours.send(&command).unwrap();
    until_packet(&ours, |packet| packet["kind"] == "configured");
    while same.send(&json!({"kind": "x"})).is_ok() {}
    drop(same);
    let full = monotonic();
    let receipt = || bench.json("last.json");
    let later = until(20.0, || receipt()["monotonic"].as_f64() > Some(full + 2.0));
    assert!(later && receipt()["active"] == true, "{}", receipt());
    assert_eq!(bench.duty(), Some(30));
    drop(ours);
    assert!(guardian.wait().unwrap().success());
    assert_eq!(bench.released(1.0)["outcome"], "pause");
}

#[test]
fn saving_again_and_again_does_not_put_off_the_check_of_a_stop() {
    let bench = Bench::new();
    bench.mark("stop-settle", "1.5");
    bench.mark("tach", "900");
    let client = bench.running_at(&flat(0, 100));
    let gave_up = until(10.0, || {
        sleep(0.3);
        client.configure(true, &flat(0, 100)).is_err()
    });
    assert!(gave_up);
    let text = "Fan stop did not reach zero; firmware automatic restored.";
    assert_eq!(ended(&client, 1.0).1, text);
}

/// Another duty, the firmware's own curve, the full speed of a mode nobody here uses.
#[test]
fn a_foreign_writer_is_a_fault_with_its_readings() {
    for (name, value, key) in [
        ("pwm1", 128, "pwm"),
        ("pwm1_enable", 2, "mode"),
        ("pwm1_enable", 0, "mode"),
    ] {
        let bench = Bench::new();
        let client = bench.running();
        bench.poke(name, value);
        let text = "Fan override changed outside its owner.";
        assert_eq!(ended(&client, 2.0), ("fault".into(), text.into()));
        let record = bench.json("last-fault.json");
        assert_eq!(record["session"], client.snapshot()["session"]);
        assert_eq!(record["stage"], "ec_readback");
        assert_eq!(record["sample"][key], value);
        assert_eq!(record["sample"]["cpu_temperature"], 45.0);
        assert!(record["sample"]["sensor_started_at"].is_number());
        bench.released(1.0);
    }
}

/// A warm console: the kernel refuses `pwm1` with EIO while the firmware drives the fan.
#[test]
fn a_fan_is_shown_taken_and_given_back_without_the_firmwares_duty() {
    let bench = Bench::new();
    bench.mark("no-duty", "2");
    let seen = Local(bench.host()).read_automatic();
    assert_eq!(seen["valid"], true, "{seen}");
    assert_eq!(seen["rpm"], AUTOMATIC_RPM);
    assert_eq!(seen["ownership"]["state"], "firmware_auto");
    let client = bench.running();
    assert_eq!(bench.duty(), Some(30));
    assert!(client.snapshot()["pwm"].is_number());
    client.configure(false, &CURVE).unwrap();
    assert_eq!(bench.duty(), None);
    let state = client.snapshot();
    assert_eq!(state["automatic_reads"], 3);
    assert_eq!(state["pwm"], Value::Null, "not the duty from before");
    client.configure(true, &CURVE).unwrap();
    assert_eq!(bench.duty(), Some(30));
    send(&client, "guardian_pid", Signal::SIGKILL);
    assert_eq!(bench.released(2.0)["reason"], "Fan owner died");
}

#[test]
fn a_duty_of_ours_that_cannot_be_read_ends_the_session() {
    let bench = Bench::new();
    let client = bench.running();
    bench.mark("no-duty", "1");
    let text = "Fan pwm1 read failed.";
    assert_eq!(ended(&client, 2.0), ("retry".into(), text.into()));
    bench.released(1.0);
    // nor is the fan taken when what was written does not read back
    let client = bench.started();
    let refused = client.configure(true, &CURVE).unwrap_err();
    assert_eq!(refused.message(), text);
    bench.released(1.0);
}

#[test]
fn a_bad_temperature_is_a_fault() {
    let bench = Bench::new();
    let client = bench.running();
    bench.heat(106, 60);
    let text = "Invalid APU temperature reading.";
    assert_eq!(ended(&client, 2.0), ("fault".into(), text.into()));
    assert_eq!(bench.json("last-fault.json")["outcome"], "fault");
    bench.released(1.0);
}

#[test]
fn an_old_command_ends_the_session() {
    // an earlier one, and the last one once more
    for revision in [1, 2] {
        let bench = Bench::new();
        let client = bench.running();
        client.configure(false, &CURVE).unwrap();
        let stale =
            json!({"op": "configure", "enabled": true, "curve": CURVE, "revision": revision});
        client.channel().unwrap().send(&stale).unwrap();
        let text = "Stale/invalid fan configuration.";
        assert_eq!(ended(&client, 2.0), ("fault".into(), text.into()));
        bench.released(1.0);
    }
}

#[test]
fn a_guardian_that_does_not_answer_in_time_is_a_retry() {
    let bench = Bench::new();
    let client = bench.running();
    bench.mark("hang", "2.5"); // longer than the plugin waits, shorter than the backup does
    let error = client.configure(true, &flat(60, 100)).unwrap_err();
    assert_eq!(error.name(), TIMED_OUT);
    assert_eq!(client.timeout(), Some(error));
    client.close().unwrap();
    assert_eq!(client.snapshot()["automatic"], true);
    assert_eq!(bench.duty(), None);
}

// ---- sleep

#[test]
fn the_fan_is_released_before_the_console_sleeps() {
    let bench = Bench::new();
    let client = bench.running();
    bench.mark("prepare-sleep", "");
    let text = "Suspend requested before sleep";
    assert_eq!(ended(&client, 2.0), ("pause".into(), text.into()));
    bench.released(1.0);
    assert!(until(1.0, || bench.inhibitors().is_empty()));
    bench.unmark("prepare-sleep");
    bench.mark("sleep-in-progress", "");
    let error = bench.client().start().unwrap_err();
    assert_eq!(error.name(), "Pause"); // must not cost one of the few retries
    bench.unmark("sleep-in-progress");
    assert!(until(2.0, || fan_unowned(&bench.root())));
    bench.running().close().unwrap();
    bench.no_fault();
}

// ---- the start

#[test]
fn a_second_session_changes_nothing() {
    let bench = Bench::new();
    let first = bench.running();
    let error = bench.client().start().unwrap_err();
    assert_eq!(error.name(), "Retry");
    let text = "Another Fan Control instance still owns fan recovery.";
    assert_eq!(error.message(), text);
    first.pump().unwrap();
    assert_eq!(bench.duty(), Some(30));
    first.close().unwrap();
}

#[test]
fn the_fan_of_another_program_is_left_alone() {
    let bench = Bench::new();
    bench.other(
        77,
        "python3",
        "/usr/bin/python3\0/usr/bin/hhd\0--user\0deck\0",
    );
    bench.poke_duty(128);
    let text = "Another app is controlling the fan.";
    let client = bench.client();
    let error = client.start().unwrap_err();
    assert_eq!((error.name(), error.message()), ("Fault", text));
    assert!(client.gone());
    let session = client.snapshot()["session"].as_str().unwrap().to_owned();
    assert!(!bench.run(&session).exists());
    assert_eq!(bench.duty(), Some(50));
    let seen = Local(bench.host()).read_automatic();
    assert_eq!(seen["valid"], false);
    assert_eq!(seen["error"], text);
    assert_eq!(seen["ownership"]["blocked"], true);
    assert_eq!(seen["ownership"]["state"], "foreign_owner");
    assert_eq!(seen["ownership"]["reason"], text);
}

/// Neither process opens the fan of another console, whatever the plugin thinks.
#[test]
fn another_console_is_refused_by_the_processes_themselves() {
    let bench = Bench::new();
    bench.poke_duty(128);
    let product = "sys/class/dmi/id/product_name";
    bench.scratch.write(product, "AYANEO 2S\n");
    let text = "Fan Control supports only the AYANEO 3.";
    let error = bench.client().start().unwrap_err();
    assert_eq!((error.name(), error.message()), ("Fault", text));
    assert_eq!(Local(bench.host()).read_automatic()["error"], text);
    assert_eq!(bench.duty(), Some(50));
    assert!(!bench.run("").exists(), "not even a folder");
}

/// A console whose fan answers slowly.
struct Slow(Arc<dyn Host>);

impl Host for Slow {
    fn root(&self) -> Root {
        self.0.root()
    }

    fn fan(&self) -> Result<Box<dyn Attributes>, Error> {
        sleep(0.8);
        self.0.fan()
    }

    fn program(&self, _role: &str, _args: &[String]) -> Command {
        unreachable!("a look starts nothing")
    }
}

#[test]
fn a_look_that_took_long_is_no_reading() {
    let bench = Bench::new();
    let seen = Local(Arc::new(Slow(bench.host()))).read_automatic();
    assert_eq!(seen["valid"], false);
    let text = "Passive fan reading exceeded its time budget.";
    assert_eq!(seen["error"], text);
}

#[test]
fn the_console_itself_is_asked() {
    let bench = Bench::new();
    let local = Local(bench.host());
    let before = monotonic();
    let now = local.now();
    assert!((before..=monotonic()).contains(&now) && now != 1.0);
    assert!(local.last_session().is_empty());
    bench.running().close().unwrap();
    assert_eq!(local.last_session()["outcome"], "pause");
}

#[test]
fn what_a_killed_session_left_is_released_at_the_start() {
    let bench = Bench::new();
    // the manual mode of a killed session or of 1.2.x, and the full speed of mode 0
    for (mode, found) in [(1, json!(30)), (0, json!("mode 0"))] {
        bench.poke("pwm1", 77);
        bench.poke("pwm1_enable", mode);
        let look = || Local(bench.host()).read_automatic();
        let seen = look();
        assert_eq!(seen["ownership"]["state"], "external_override");
        assert_eq!(seen["ownership"]["blocked"], false);
        assert_eq!(seen["ownership"]["override"], found);
        assert_eq!(seen["automatic"], false);
        assert_eq!(
            bench.attribute("pwm1_enable"),
            mode,
            "looking changes nothing"
        );
        let client = bench.started();
        let state = client.snapshot();
        assert_eq!(state["override"], Value::Null);
        assert_eq!(state["automatic"], true);
        assert_eq!(state["rpm"], AUTOMATIC_RPM);
        client.close().unwrap();
        bench.released(0.5);
        let seen = look();
        assert_eq!(seen["ownership"]["state"], "firmware_auto");
        assert_eq!(seen["ownership"]["override"], Value::Null);
        assert_eq!(seen["valid"], true);
        assert_eq!(seen["automatic"], true);
        assert_eq!(seen["source"], "passive");
        // the receipt of the session stands: only one that says otherwise is corrected
        let receipt = bench.json("last.json");
        assert_eq!(receipt["automatic"], true);
        look();
        assert_eq!(bench.json("last.json"), receipt);
    }
}

/// Without a temperature there is no reading, but the firmware's own fan is no leftover.
#[test]
fn a_firmware_fan_without_a_temperature_is_nobodys_leftover() {
    let bench = Bench::new();
    bench.heat(106, 44);
    let seen = Local(bench.host()).read_automatic();
    assert_eq!(seen["error"], "Invalid APU temperature reading.");
    assert_eq!(seen["ownership"]["state"], "unavailable");
}

/// Killed right after it took the fan, a session still leaves the proof that the duty is its own.
#[test]
fn a_session_writes_down_at_once_that_it_has_the_fan() {
    let bench = Bench::new();
    let client = bench.started();
    assert!(until(2.0, || bench.json("last.json")["automatic"] == true));
    client.configure(true, &CURVE).unwrap();
    assert_eq!(bench.json("last.json")["automatic"], false);
    assert_eq!(bench.json("last.json")["active"], true);
    client.close().unwrap();
}

/// 1.5.0 forgot that it had begun: after a write that failed the fan stayed at a fixed speed.
#[test]
fn a_release_at_the_start_that_fails_is_finished() {
    let bench = Bench::new();
    bench.poke_duty(77);
    bench.mark("release-fails", "3");
    let error = bench.client().start().unwrap_err();
    assert_eq!(error.message(), "Transient EC error");
    let receipt = bench.released(3.0);
    assert_eq!(receipt["reason"], "Transient EC error");
    bench.running().close().unwrap();
}

// ---- a guardian that only says what a script says

/// Its socket is its standard input, its folder the one of the markers.
struct Scripted(Arc<dyn Host>, String);

impl Host for Scripted {
    fn root(&self) -> Root {
        self.0.root()
    }

    fn fan(&self) -> Result<Box<dyn Attributes>, Error> {
        self.0.fan()
    }

    fn program(&self, _role: &str, _args: &[String]) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", &self.1]);
        command.current_dir(self.root().path("test"));
        command
    }

    fn times(&self) -> Times {
        self.0.times()
    }
}

/// For the marker, but not for ever.
const WAIT: &str = "i=0; until [ -e go ] || [ $((i+=1)) -gt 3000 ]; do sleep 0.02; done\n";
const UNTIL_THE_END: &str = "cat <&0 >/dev/null\n";

fn says(kind: &str, more: Value) -> String {
    let mut packet = json!({"kind": kind, "session": "session-x", "active": false, "automatic": true, "error": ""});
    let more = more.as_object().unwrap().clone();
    packet.as_object_mut().unwrap().extend(more);
    format!("printf %s '{packet}' >&0\n")
}

#[track_caller]
fn scripted(bench: &Bench, script: &[&str]) -> Client {
    let script = says("ready", json!({})) + &script.concat();
    let client = Client::new(Arc::new(Scripted(bench.host(), script)));
    client.start().unwrap();
    client
}

#[test]
fn one_look_takes_everything_that_was_reported() {
    let bench = Bench::new();
    let telemetry = |samples: i64| says("telemetry", json!({ "samples": samples }));
    let (one, two, three) = (telemetry(1), telemetry(2), telemetry(3));
    let script = [WAIT, &one, &two, &three, "touch said\n", UNTIL_THE_END];
    let client = scripted(&bench, &script);
    assert!(client.connected() && !client.gone());
    bench.mark("go", "");
    assert!(until(10.0, || bench.marked("said")));
    client.pump().unwrap();
    assert_eq!(client.snapshot()["samples"], 3);
    // one client is one session
    let error = client.start().unwrap_err();
    assert_eq!(error.message(), "A fresh fan session is required.");
    client.pump().unwrap();
    assert!(client.close().is_err()); // it never said that the fan is back
}

/// It dies with our message unread, which the system reports as a reset before its last packet.
#[test]
fn the_last_words_of_a_dead_guardian_are_heard() {
    let bench = Bench::new();
    let closed = json!({"error": "Fan owner died", "outcome": "retry", "override": null, "automatic_reads": 3});
    let client = scripted(&bench, &[WAIT, &says("closed", closed)]);
    client.channel().unwrap().send(&json!({})).unwrap();
    bench.mark("go", "");
    assert!(until(10.0, || client.gone()));
    assert_eq!(client.pump().unwrap_err().message(), "Fan owner died");
    let state = client.snapshot();
    assert_eq!(state["kind"], "closed");
    assert_eq!(state["outcome"], "retry");
    assert_eq!(client.close(), Ok(()));
}

/// Killed by its backup, which failed first: the connection is gone a moment before the process.
#[test]
fn a_connection_lost_before_the_guardian_is_ready_is_a_retry() {
    let bench = Bench::new();
    let script = "exec 0<&-; sleep 0.5".to_owned();
    let client = Client::new(Arc::new(Scripted(bench.host(), script)));
    let error = client.start().unwrap_err();
    assert_eq!(error, retry("Fan watchdog exited before it was ready."));
}

#[test]
fn a_guardian_that_says_nothing_is_given_up() {
    let bench = Bench::new();
    let client = Arc::new(Client::new(Arc::new(Scripted(bench.host(), WAIT.into()))));
    let same = client.clone();
    let began = monotonic();
    let start = std::thread::spawn(move || (same.start(), monotonic()));
    assert!(until(30.0, || !client.connected() && monotonic() > began + 1.0));
    let given_up = monotonic() - began;
    bench.mark("go", "");
    let (started, _) = start.join().unwrap();
    assert_eq!(started.unwrap_err().name(), TIMED_OUT);
    assert!(given_up >= 3.0, "{given_up}");
}

#[test]
fn an_answer_that_is_not_the_wish_is_a_fault() {
    let answer = |active: bool, automatic: bool| {
        let more = json!({"revision": 1, "active": active, "automatic": automatic});
        says("configured", more)
    };
    for (enabled, active, automatic) in [
        (true, false, true),
        (true, false, false),
        (false, true, false),
        (false, false, false),
    ] {
        let bench = Bench::new();
        // after the command, which it waits for
        let script = [
            "head -c 1 <&0 >/dev/null\n",
            &answer(active, automatic),
            WAIT,
        ];
        let client = scripted(&bench, &script);
        let error = client.configure(enabled, &CURVE).unwrap_err();
        let text = "Fan intent was not confirmed by EC readback.";
        assert_eq!(error.message(), text, "{enabled} {active} {automatic}");
        bench.mark("go", "");
        assert!(client.close().is_err());
    }
}

/// /run can be full: then there is no receipt.
#[test]
fn the_last_packet_alone_decides_whether_the_fan_is_back() {
    let pending = "Fan recovery is pending: EC busy";
    let proven = json!({"override": null, "automatic_reads": 3});
    let unproven = json!({"automatic": false, "error": pending});
    for (last, result) in [(proven, Ok(())), (unproven, Err(fault(pending)))] {
        let bench = Bench::new();
        let client = scripted(&bench, &[UNTIL_THE_END, &says("closed", last)]);
        assert_eq!(client.close(), result);
        assert_eq!(client.snapshot()["kind"], "closed");
        assert!(!client.connected());
    }
}

#[test]
fn a_full_socket_is_no_lost_connection() {
    let bench = Bench::new();
    let client = scripted(&bench, &[WAIT, UNTIL_THE_END]);
    let channel = client.channel().unwrap();
    while channel.send(&json!("x".repeat(4000))).is_ok() {}
    let error = client.configure(true, &CURVE).unwrap_err();
    assert_eq!(error.errno(), Some(11));
    assert!(client.connected());
    channel.finish().unwrap(); // nothing can be sent any more
    let error = client.configure(true, &CURVE).unwrap_err();
    let lost = "Fan watchdog connection lost; recovery is being checked.";
    assert_eq!((error.name(), error.message()), ("Fault", lost));
    assert!(!client.connected());
    bench.mark("go", "");
    assert!(client.close().is_err());
}

#[test]
fn a_guardian_that_never_ends_is_not_waited_for_without_a_limit() {
    let bench = Bench::new();
    let client = Arc::new(scripted(&bench, &[WAIT]));
    let same = client.clone();
    let close = std::thread::spawn(move || same.close());
    assert!(until(40.0, || close.is_finished())); // 9 s
    let text = "Independent fan recovery is still running.";
    assert_eq!(close.join().unwrap(), Err(fault(text)));
    assert!(!client.gone());
    bench.mark("go", "");
    assert!(until(10.0, || client.gone()));
}

// ---- the remaining lease

/// The backup waits for what is left of the guardian's lease: at most half a second, and less as the pulse gets old.
#[test]
fn the_backup_waits_for_what_is_left_of_the_lease() {
    // 2.75 s of the 3 s lease are gone: 0.25 s stays, not the half-second cap and not no wait at all.
    assert_eq!(crate::fan::backup::lease_wait(100.0, 102.75), 0.25);
    // While the pulse is fresh it waits no longer than half a second between its looks.
    assert_eq!(crate::fan::backup::lease_wait(100.0, 100.0), 0.5);
    assert_eq!(crate::fan::backup::lease_wait(100.0, 102.5), 0.5);
    // An expired lease gives nothing left to wait for.
    assert_eq!(crate::fan::backup::lease_wait(100.0, 103.0), 0.0);
    assert_eq!(crate::fan::backup::lease_wait(100.0, 104.0), 0.0);
}

/// A slow interface is already past the sample period: the guardian samples again at once instead of waiting another
/// full period after every slow look.
#[test]
fn the_guardian_catches_up_after_a_slow_fan_read() {
    let bench = Arc::new(Bench::new());
    let client = bench.running();
    let stop = Arc::new(AtomicBool::new(false));
    let rearm = {
        let (stop, bench) = (stop.clone(), bench.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if !bench.marked("hang") {
                    bench.mark("hang", "0.1");
                }
                sleep(0.001);
            }
        })
    };
    sleep(0.5);
    let samples = || {
        for _ in 0..16 {
            if client.pump().is_err() {
                break;
            }
        }
        client.snapshot()["samples"].as_i64().unwrap()
    };
    let before = samples();
    let began = monotonic();
    while monotonic() - began < 7.0 {
        client.pump().unwrap();
        sleep(0.02);
    }
    let elapsed = monotonic() - began;
    let gained = samples() - before;
    stop.store(true, Ordering::Relaxed);
    rearm.join().unwrap();
    let _ = std::fs::remove_file(bench.path("test/hang"));
    // Three fan reads of 0.1 s make a sample take 0.3 s: already more than the 0.25 s period.
    // Waiting out a fresh period after it makes every sample take 0.55 s, almost half as many.
    assert!(
        gained >= 18,
        "{gained} samples in {elapsed:.2} s; a fixed wait gives about {}",
        (elapsed / 0.55) as i64
    );
    client.close().unwrap();
}

/// A report that cannot be sent for another reason than a full socket ends the session and gives the fan back.
#[test]
fn a_report_that_cannot_be_sent_ends_the_guardian() {
    let bench = Bench::new();
    let (ours, its) = Channel::pair().unwrap();
    let mut program = bench.host().program("fan-guardian", &["0".into()]);
    let mut guardian = program.stdin(its.0).spawn().unwrap();
    drop(program);
    until_packet(&ours, |packet| packet["kind"] == "ready");
    let command = json!({"op": "configure", "enabled": true, "curve": CURVE, "revision": 1});
    ours.send(&command).unwrap();
    until_packet(&ours, |packet| packet["kind"] == "configured");
    // Nobody will read reports any more: the guardian's next telemetry cannot be delivered.
    nix::sys::socket::shutdown(ours.0.as_raw_fd(), nix::sys::socket::Shutdown::Read).unwrap();
    let ended = until(4.0, || guardian.try_wait().unwrap().is_some());
    if !ended {
        let _ = guardian.kill();
        let _ = guardian.wait();
    }
    assert!(
        ended,
        "the guardian kept running although its reports could not be sent"
    );
    assert_eq!(bench.duty(), None);
    bench.released(2.0);
}

// ---- the plugin's socket

/// A reset reported before the packets that still wait in the queue still disconnects once the look's limit is hit.
#[test]
fn a_reset_before_more_packets_still_disconnects_after_the_queue_limit() {
    let bench = Bench::new();
    // One look reads the reset and at most 15 packets: the queue is not drained in it, so only the reset mark can
    // disconnect the client here. A second look would read the rest and see the plain end of the socket.
    let packets: String = (0..15)
        .map(|i| says("telemetry", json!({"samples": i})))
        .collect();
    let script = [WAIT, packets.as_str()];
    let client = scripted(&bench, &script);
    // The guardian will never read this: its death is then a reset, not a clean end.
    client.channel().unwrap().send(&json!({})).unwrap();
    bench.mark("go", "");
    assert!(until(5.0, || client.gone()));
    let result = client.pump();
    let state = client.snapshot();
    assert!(result.is_err(), "{state:?}");
    assert!(!client.connected());
    assert_eq!(state["kind"], "disconnected");
}

/// A failed read of the guardian's socket is an error, not a quiet end after a drained queue.
#[test]
fn a_read_error_of_the_guardian_socket_is_not_a_quiet_end() {
    let done = alone("fan::tests::process::a_read_error_of_the_guardian_socket_alone")
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&done.stdout);
    let errors = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "{output} {errors}");
}

#[test]
#[ignore = "started by a_read_error_of_the_guardian_socket_is_not_a_quiet_end"]
fn a_read_error_of_the_guardian_socket_alone() {
    let bench = Bench::new();
    let client = scripted(&bench, &[WAIT, UNTIL_THE_END]);
    let channel = client.channel().unwrap();
    let fd = channel.0.as_raw_fd();
    // The socket is gone behind the client's back; a read now fails with EBADF instead of saying EAGAIN.
    nix::unistd::close(fd).unwrap();
    let result = client.pump();
    bench.mark("go", "");
    let error = result.unwrap_err();
    assert_eq!(
        error.errno(),
        Some(nix::errno::Errno::EBADF as i32),
        "{error}"
    );
    // Forgotten on purpose: their owner must not close the number a second time.
    std::mem::forget(client);
    std::mem::forget(channel);
}
