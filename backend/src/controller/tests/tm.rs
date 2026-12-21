// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::core::testing::run;

const UP: usize = 103;

fn chosen() -> Console {
    let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
    console.tick();
    console.sent();
    console
}

#[test]
fn a_tm_press_with_the_d_pad_held_costs_a_power_cycle_then_everything_comes_back() {
    let console = chosen();
    console.controller.desk.state().button_fix = true;
    console.press_tm();
    console.firmware.lock().held_keys = vec![UP];
    console.firmware.lock().table.clear();
    let wait = console.tick();
    assert_eq!(wait, Duration::from_secs(2));
    assert_eq!(
        console.sent(),
        ["check"],
        "nothing before the loss of power"
    );
    assert_eq!(console.root.read(POWER), "1\n");
    assert_eq!(console.firmware.lock().power_losses, 0);
    assert_eq!(console.state("tm_guard_status"), "Leaving TM mode");
    console.env.clock.advance(wait);
    console.renew(HIDRAW);
    console.tick();
    assert_eq!(console.firmware.lock().power_losses, 1);
    assert_eq!(
        console.sent(),
        ["check", "custom", "check", "look", "check"]
    );
    assert_eq!(console.firmware.lock().usb_resets, ["dev/bus/usb/001/007"]);
    assert_eq!(console.state("tm_guard_status"), "Custom mode restored");
    assert_eq!(console.state("tm_guard_recoveries"), 1);
    assert_eq!(console.gain(), Some(65535), "the gamepad is another one");
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert_eq!(console.sent(), ["check", "table", "reset", "look", "save"]);
    assert_eq!(console.firmware.lock().table[&0x12], [2, 0, 0x0F]);
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
    console.run_for(4);
    assert_eq!(console.sent(), [""; 0]);
}

#[test]
fn with_tm_guard_off_tm_mode_is_the_users_until_it_is_turned_on() {
    run(async {
        let console = chosen();
        console.call("set_tm_guard", json!(false)).await.unwrap();
        assert_eq!(console.state("tm_guard_status"), "Disabled");
        console.press_tm();
        console.firmware.lock().held_keys = vec![UP]; // real in TM mode
        console.run_for(20);
        assert!(console.sent().iter().all(|word| word == "check"));
        assert_eq!(console.state("tm_guard_status"), "Disabled");
        assert_eq!(console.state("tm_guard_recoveries"), 0);
        console.call("set_tm_guard", json!(true)).await.unwrap();
        assert_eq!(console.settings()["tm_guard_enabled"], true);
        let wait = console.tick();
        assert_eq!(console.state("tm_guard_status"), "Leaving TM mode");
        console.env.clock.advance(wait);
        console.tick();
        assert_eq!(console.state("tm_guard_recoveries"), 1);
        let error = console.call("set_tm_guard", json!("no")).await.unwrap_err();
        assert_eq!(error.message(), "Expected a boolean value");
    });
}

#[test]
fn a_firmware_that_keeps_tm_mode_loses_its_power_three_times_only() {
    let console = chosen();
    console.press_tm();
    console.firmware.lock().stubborn = true;
    console.run_for(400);
    assert_eq!(
        console.sent()[..2],
        ["check", "custom"],
        "the command first"
    );
    let cycles = || {
        let records = console.env.diag.records();
        let cycles = records
            .iter()
            .filter(|r| r["event"] == "controller_power_cycle");
        cycles.count()
    };
    assert_eq!(cycles(), 3);
    assert_eq!(
        console.state("tm_guard_status"),
        "Could not leave TM mode; press TM until the light is white"
    );
    assert_eq!(console.root.read(POWER), "1\n");
    // the user leaves it by hand; the next press has all its tries again
    console.firmware.lock().stubborn = false;
    console.firmware.lock().mode = 2;
    console.renew(HIDRAW);
    console.run_for(10);
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
    console.press_tm();
    console.run_for(10);
    assert_eq!(cycles(), 3, "the command alone was enough");
    assert_eq!(console.state("tm_guard_recoveries"), 1);
}

/// Byte 18 = 0 is between two modes: it is neither an exit from TM mode nor a settled custom mode.
#[test]
fn a_transient_zero_report_does_not_end_the_tm_exit_or_reset_the_cycle_limit() {
    let console = Console::new();
    console.press_tm();
    console.firmware.lock().stubborn = true;
    let cycles = || {
        let records = console.env.diag.records();
        records
            .iter()
            .filter(|r| r["event"] == "controller_power_cycle")
            .count()
    };
    let mut ticks = 0;
    while cycles() < 3 {
        let wait = console.tick();
        console.env.clock.advance(wait);
        ticks += 1;
        assert!(ticks < 2000);
    }
    // After the third cycle the controller is back in TM mode (3). The exit attempt then sees 0, the next look sees
    // 0 again, and the controller reports TM mode (3) once more.
    let fakes = console.firmware.clone();
    let mut scripted = false;
    console.firmware.lock().during = Some(Box::new(move |frame| {
        if frame[4] == 0x0A && !scripted {
            scripted = true;
            fakes.lock().modes = VecDeque::from([0, 0, 3]);
        }
    }));
    let wait = console.tick();
    console.env.clock.advance(wait);
    assert_eq!(
        console.state("tm_guard_recoveries"),
        0,
        "a transient 0 is no exit from TM mode"
    );
    console.run_for(120);
    let stuck = "Could not leave TM mode; press TM until the light is white";
    assert_eq!(
        console.state("tm_guard_status"),
        stuck,
        "the guard gives up after the third cycle"
    );
    assert_eq!(cycles(), 3, "the transient 0 did not reset the cycle limit");
    // The same reports during an ordinary look at a controller that already gave up, with no exit attempt between.
    console.firmware.lock().during = None;
    console.firmware.lock().modes = VecDeque::from([0, 0, 3]);
    console.run_for(120);
    assert_eq!(
        console.state("tm_guard_status"),
        stuck,
        "the guard still gives up after the transient 0"
    );
    assert_eq!(
        cycles(),
        3,
        "a transient 0 seen by the monitor did not reset the cycle limit"
    );
}

#[test]
fn an_arrow_left_held_is_freed_by_a_loss_of_power_but_one_of_another_keyboard_is_real() {
    let console = chosen();
    let other = "usb-0000:c4:00.4-2/input0";
    input(&console.root, 12, ["1c4f", "0002"], other);
    console.firmware.lock().held_keys = vec![38]; // L, from LC1
    console.run_for(2);
    assert_eq!(console.sent(), [""; 0]);
    console.firmware.lock().held_keys = vec![UP];
    let wait = console.tick();
    assert_eq!(wait, Duration::from_secs(2), "power-cycled at once");
    console.env.clock.advance(wait);
    console.run_for(3);
    assert!(console.firmware.lock().held_keys.is_empty());
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
    assert_eq!(console.state("tm_guard_recoveries"), 1);
}

#[test]
fn an_arrow_that_stays_costs_three_power_cycles_and_no_flood_of_commands() {
    let console = chosen();
    console.firmware.lock().held_keys = vec![UP];
    let cycles = || {
        let records = console.env.diag.records();
        let cycles = records
            .iter()
            .filter(|r| r["event"] == "controller_power_cycle");
        cycles.count()
    };
    for _ in 0..200 {
        let wait = console.tick();
        console.firmware.lock().held_keys = vec![UP];
        console.env.clock.advance(wait);
    }
    assert_eq!(cycles(), 3);
    console.sent();
    for _ in 0..20 {
        console.firmware.lock().held_keys = vec![UP];
        console.env.clock.advance(console.tick());
    }
    assert!(console.sent().len() <= 3);
}

#[test]
fn a_failed_button_table_is_tried_again_later_and_later() {
    let console = chosen();
    console.controller.desk.state().button_fix = true;
    console.press_tm();
    console.firmware.lock().held_keys = vec![UP];
    console.firmware.lock().deaf = vec![0x05];
    console.run_for(8);
    let stores = || console.sent().iter().filter(|word| *word == "save").count();
    assert_eq!(stores(), 1);
    console.run_for(8);
    assert_eq!(stores(), 0);
    console.run_for(8);
    assert_eq!(stores(), 1, "after ten seconds");
    console.run_for(8);
    assert_eq!(stores(), 0, "then after twenty");
    console.firmware.lock().deaf.clear();
    console.run_for(20);
    assert_eq!(stores(), 1);
    console.run_for(60);
    assert_eq!(stores(), 0);
}

#[test]
fn a_gamepad_left_in_its_tm_identity_by_an_earlier_run_is_reset() {
    let console = Console::new();
    console.press_tm();
    console.firmware.lock().mode = 2;
    console.tick();
    assert_eq!(console.firmware.lock().usb_resets, ["dev/bus/usb/001/007"]);
    console.run_for(10);
    assert_eq!(console.firmware.lock().usb_resets.len(), 1);
}

#[test]
fn a_stop_during_the_loss_of_power_gives_it_back_at_once() {
    let mut console = chosen();
    console.env.clock = Clock::real();
    let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
    let desk = console.controller.desk.clone();
    let began = std::time::Instant::now();
    let cycle = std::thread::spawn(move || {
        let mut session = Session::enter(&op, &desk, "monitoring").unwrap();
        session.power_cycle()
    });
    while console.root.read(POWER) != "0\n" {
        assert!(began.elapsed() < Duration::from_secs(60));
        std::thread::yield_now();
    }
    stop.request();
    let error = cycle.join().unwrap().unwrap_err();
    assert_eq!(error.name(), crate::core::work::STOPPED);
    assert_eq!(console.root.read(POWER), "1\n");
}

#[test]
fn a_controller_that_kept_its_power_is_not_switched() {
    let console = chosen();
    console.press_tm();
    console.firmware.lock().held_keys = vec![UP];
    // on, as far as can be read, but it cannot be turned off: the arrow stays too
    console.firmware.lock().power_losses = usize::MAX;
    let power = console.path(POWER);
    let readonly = |on| {
        let mut rights = std::fs::metadata(&power).unwrap().permissions();
        rights.set_readonly(on);
        std::fs::set_permissions(&power, rights).unwrap();
    };
    readonly(true);
    if std::fs::OpenOptions::new()
        .write(true)
        .open(&power)
        .is_err()
    {
        console.run_for(20); // not as root, who may write everything
        assert!(!console.sent().contains(&"custom".to_owned()));
        assert_eq!(console.state("tm_guard_recoveries"), 0);
    }
    readonly(false);
}

#[test]
fn the_power_a_module_swap_gave_counts_for_no_later_tm_press() {
    run(async {
        let console = chosen();
        console.call("eject_modules", json!("left")).await.unwrap();
        console.root.write(MODULES, "right\n");
        console.run_for(2);
        console.root.write(MODULES, "both\n");
        console.run_for(10);
        assert_eq!(console.root.read(POWER), "1\n");
        assert_eq!(console.state("tm_guard_status"), "Monitoring");
        console.sent();
        console.press_tm();
        console.firmware.lock().held_keys = vec![UP];
        console.tick();
        assert_eq!(
            console.sent(),
            ["check"],
            "nothing before the loss of power"
        );
    });
}

#[test]
fn a_button_table_that_tm_mode_wiped_is_written_after_a_restart() {
    run(async {
        let console = chosen();
        console.root.write(
            MAP,
            console
                .root
                .read("plugins/Ayaneo3Companion/assets/ayaneo3-companion.yaml"),
        );
        console
            .env
            .saved
            .update(&[("button_fix_enabled", Some(json!(true)))])
            .unwrap();
        console.controller.desk.state().button_fix = true;
        console.press_tm();
        console.firmware.lock().table.clear();
        let wait = console.tick();
        console.env.clock.advance(wait);
        console.tick(); // custom again; the table is due at the next look
        console
            .controller
            .unload(console.op(Kind::Cleanup))
            .await
            .unwrap();
        // the next run of the plugin
        let next = Controller::over(&console.env, Box::new(console.firmware.clone()));
        next.start(console.op(Kind::Start)).await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(next.state()["button_fix_installed"], true);
        assert_eq!(
            console.firmware.lock().table.get(&0x12),
            Some(&[2, 0, 0x0F])
        );
        assert_eq!(console.settings().get("button_table_pending"), None);
    });
}

#[test]
fn the_button_table_is_written_after_the_user_left_tm_mode_by_hand() {
    run(async {
        let console = chosen();
        console.controller.desk.state().button_fix = true;
        console.call("set_tm_guard", json!(false)).await.unwrap();
        console.press_tm();
        console.firmware.lock().table.clear();
        console.run_for(10);
        console.firmware.lock().mode = 2;
        console.renew(HIDRAW);
        console.run_for(30);
        assert_eq!(
            console.firmware.lock().table.get(&0x12),
            Some(&[2, 0, 0x0F])
        );
    });
}

/// Steam is to see InputPlumber's gamepad alone; a TM mode chosen on purpose needs its own, and without InputPlumber Steam
/// has only the internal one.
#[test]
fn the_gamepads_steam_could_take_for_a_second_one_are_hidden_while_tm_guard_and_inputplumber_run() {
    use crate::controller::hide::RULE;
    const RELOAD: &str = "/usr/bin/udevadm control --reload";
    const TRIGGER: &str =
        "/usr/bin/udevadm trigger --action=change --subsystem-match=input --subsystem-match=hidraw";
    run(async {
        let console = chosen();
        let rule = || std::fs::read_to_string(console.path(RULE)).ok();
        let internal = || rule().is_some_and(|rule| rule.contains("pci-0000:c4:00.3-usb-0:2:1.0"));
        let ran = || console.env.programs.ran();
        let start = || console.controller.start(console.op(Kind::Start));
        start().await.unwrap();
        let tm = rule().unwrap();
        for part in ["4001", "0428", "MODE=\"0000\"", "input|hidraw"] {
            assert!(tm.contains(part), "{tm}");
        }
        assert!(
            !internal(),
            "no InputPlumber: Steam has only the internal gamepad"
        );
        assert_eq!(ran(), [RELOAD, TRIGGER], "the TM pad's nodes are closed");
        console.root.write("proc/321/comm", "inputplumber\n");
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            internal() && ran() == [RELOAD, TRIGGER],
            "the internal gamepad's nodes are closed too"
        );
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(ran(), [""; 0], "nothing changed");
        std::fs::remove_dir_all(console.path("proc/321")).unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(rule().is_some() && !internal());
        assert_eq!(ran(), [RELOAD, TRIGGER], "its nodes are opened again");
        console.root.write("proc/654/comm", "inputplumber\n");
        console.call("set_tm_guard", json!(false)).await.unwrap();
        assert!(rule().is_none());
        console.call("set_tm_guard", json!(true)).await.unwrap();
        assert!(internal());
        ran();
        let unload = console.controller.unload(console.op(Kind::Cleanup));
        unload.await.unwrap();
        assert!(rule().is_none() && ran() == [RELOAD, TRIGGER]);
    });
}

#[test]
fn a_tm_press_without_the_d_pad_costs_no_power() {
    let console = chosen();
    console.controller.desk.state().button_fix = true;
    console.press_tm();
    console.firmware.lock().table.clear();
    console.tick();
    let sent = console.sent();
    assert_eq!(sent, ["check", "custom", "check", "look", "check"]);
    assert_eq!(console.firmware.lock().usb_resets, ["dev/bus/usb/001/007"]);
    assert_eq!(console.state("tm_guard_status"), "Custom mode restored");
    assert_eq!(console.state("tm_guard_recoveries"), 1);
    console.run_for(5);
    assert_eq!(console.firmware.lock().power_losses, 0);
    assert_eq!(console.firmware.lock().table[&0x12], [2, 0, 0x0F]);
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
    // and so does the next press
    console.press_tm();
    console.run_for(5);
    assert_eq!(console.firmware.lock().power_losses, 0);
    assert_eq!(console.state("tm_guard_recoveries"), 2);
}

/// The rule closes the nodes that are already there, so its removal has to open them again, also without InputPlumber
/// and also for hidraw.
#[test]
fn removing_the_tm_rule_reopens_its_nodes_without_inputplumber() {
    use crate::controller::hide::RULE;
    const RELOAD: &str = "/usr/bin/udevadm control --reload";
    const TRIGGER: &str =
        "/usr/bin/udevadm trigger --action=change --subsystem-match=input --subsystem-match=hidraw";
    run(async {
        let console = chosen();
        let rule = || std::fs::read_to_string(console.path(RULE)).ok();
        console
            .controller
            .start(console.op(Kind::Start))
            .await
            .unwrap();
        let tm = rule().unwrap();
        assert!(!tm.contains("pci-0000:c4:00.3-usb-0:2:1.0"));
        console.env.programs.ran();
        console.call("set_tm_guard", json!(false)).await.unwrap();
        assert!(rule().is_none());
        assert_eq!(
            console.env.programs.ran(),
            [RELOAD, TRIGGER],
            "the TM pad's input and hidraw nodes get their permissions back"
        );
        // with InputPlumber the internal gamepad is hidden as well, and opened again with the rule
        console.root.write("proc/321/comm", "inputplumber\n");
        console.call("set_tm_guard", json!(true)).await.unwrap();
        assert!(rule().unwrap().contains("pci-0000:c4:00.3-usb-0:2:1.0"));
        assert_eq!(console.env.programs.ran(), [RELOAD, TRIGGER]);
        console.call("set_tm_guard", json!(false)).await.unwrap();
        assert!(rule().is_none());
        assert_eq!(console.env.programs.ran(), [RELOAD, TRIGGER]);
    });
}

/// The file can already match while udev still holds the old rule: a failed reload or trigger has to be tried again on
/// the next pass, and a rule that was applied is not loaded again.
#[test]
fn a_failed_udev_reload_or_trigger_is_tried_again_until_it_works() {
    use crate::controller::hide::RULE;
    use crate::core::Programs;
    use crate::core::programs::ended;
    const RELOAD: &str = "/usr/bin/udevadm control --reload";
    const TRIGGER: &str =
        "/usr/bin/udevadm trigger --action=change --subsystem-match=input --subsystem-match=hidraw";
    run(async {
        let mut console = chosen();
        let mut reload_failed = false;
        let mut trigger_failed = false;
        console.env.programs = Programs::fake(move |argv| {
            let line = argv.join(" ");
            if line == RELOAD && !reload_failed {
                reload_failed = true;
                ended(1, "")
            } else if line == TRIGGER && !trigger_failed {
                trigger_failed = true;
                ended(1, "")
            } else {
                ended(0, "")
            }
        });
        let rule = || std::fs::read_to_string(console.path(RULE)).ok();
        console
            .controller
            .start(console.op(Kind::Start))
            .await
            .unwrap();
        let tm = rule().unwrap();
        assert_eq!(console.env.programs.ran(), [RELOAD], "the reload failed");
        assert!(console.env.diag.find("tm_gamepad_rule_failed").is_some());
        // The file is already right; the monitor retries the rule at its next pass.
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(rule().as_deref(), Some(tm.as_str()));
        assert_eq!(
            console.env.programs.ran(),
            [RELOAD, TRIGGER],
            "the trigger failed"
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(console.env.programs.ran(), [RELOAD, TRIGGER], "both worked");
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(console.env.programs.ran(), [""; 0], "nothing more to do");
    });
}

/// A hide still in its thread when the module unloads must not write the rule after cleanup removed it.
#[test]
fn a_hide_still_in_a_thread_cannot_bring_the_tm_rule_back_after_unload() {
    use crate::controller::hide::{RULE, hide};
    run(async {
        let console = chosen();
        let desk = console.controller.desk.clone();
        let rule = || std::fs::read_to_string(console.path(RULE)).ok();
        hide(&console.op(Kind::Work), &desk).await;
        assert!(rule().is_some(), "the rule is there while TM Guard is on");
        let (paused, was_paused) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let paused = std::sync::Mutex::new(Some(paused));
        let wait = std::sync::Mutex::new(wait);
        desk.hide().hook(move |cleanup| {
            if !cleanup {
                paused.lock().unwrap().take().unwrap().send(()).unwrap();
                wait.lock().unwrap().recv().unwrap();
            }
        });
        let work = console.op(Kind::Work);
        let task = tokio::task::spawn_local(async move {
            hide(&work, &desk).await;
        });
        was_paused.await.unwrap();
        console
            .controller
            .unload(console.op(Kind::Cleanup))
            .await
            .unwrap();
        assert!(rule().is_none(), "unload removed the rule");
        release.send(()).unwrap();
        task.await.unwrap();
        console
            .env
            .shared
            .drain(crate::core::Name::Controller)
            .await;
        assert!(
            rule().is_none(),
            "the hide still in its thread brought the rule back after unload"
        );
    });
}

#[test]
fn an_arrow_that_the_command_left_latched_costs_the_power_cycle_at_the_next_look() {
    let console = chosen();
    console.press_tm();
    console.tick();
    assert_eq!(console.state("tm_guard_recoveries"), 1);
    console.firmware.lock().held_keys = vec![UP];
    console.env.clock.advance(Duration::from_millis(500));
    assert_eq!(console.tick(), Duration::from_secs(2));
    console.run_for(8);
    assert_eq!(console.firmware.lock().power_losses, 1);
    assert!(console.firmware.lock().held_keys.is_empty());
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
}

/// The vendor node comes first: a command then could meet the gamepad in the middle of its enumeration.
#[test]
fn no_command_is_sent_before_the_gamepad_of_tm_mode_is_there() {
    let press = |console: &Console| {
        console.firmware.lock().mode = 3;
        console.renew(HIDRAW);
    };
    let half = Duration::from_millis(500);
    let console = chosen();
    press(&console);
    console.tick();
    assert_eq!(console.sent(), ["check"]);
    assert_eq!(console.state("tm_guard_status"), "Leaving TM mode");
    usb_pad(&console.root, ["4001", "0428"]);
    console.env.clock.advance(half);
    console.tick();
    assert!(console.sent().contains(&"custom".to_owned()));
    // one that keeps its ordinary identity is not waited for longer than it can take
    let console = chosen();
    press(&console);
    for _ in 0..3 {
        console.tick();
        assert!(!console.sent().contains(&"custom".to_owned()));
        console.env.clock.advance(half);
    }
    console.tick();
    assert!(console.sent().contains(&"custom".to_owned()));
}

/// Work that was stopped writes no rule and starts no udev program.
#[test]
fn a_stopped_hide_writes_no_rule_and_starts_no_program() {
    use crate::controller::hide::{RULE, hide};
    run(async {
        let console = Console::new();
        let desk = console.controller.desk.clone();
        let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
        stop.request();
        hide(&op, &desk).await;
        assert!(
            !console.path(RULE).exists(),
            "a stopped work leaves no rule"
        );
        assert_eq!(console.env.programs.ran(), [""; 0]);
        assert!(console.env.diag.find("tm_gamepad_rule_failed").is_none());
    });
}

/// The rule is read by udev; an old restrictive mode must not survive the plugin's rewrite.
#[cfg(unix)]
#[test]
fn rewriting_the_tm_rule_forces_it_readable_0644() {
    use std::os::unix::fs::PermissionsExt;

    use crate::controller::hide::{RULE, hide};
    run(async {
        let console = Console::new();
        let desk = console.controller.desk.clone();
        console.root.write(RULE, "old rule\n");
        std::fs::set_permissions(console.path(RULE), PermissionsExt::from_mode(0o600)).unwrap();
        hide(&console.op(Kind::Work), &desk).await;
        let mode = std::fs::metadata(console.path(RULE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644, "{mode:o}");
    });
}
