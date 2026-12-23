// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::core::testing::run;

fn chosen() -> Console {
    let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
    console.tick();
    console.sent();
    console
}

fn choice() -> Config {
    Config::saved(&json!({"color": "ff0000"}))
}

async fn look(console: &Console) {
    console
        .controller
        .look(console.op(Kind::Work))
        .await
        .unwrap();
}

#[test]
fn an_eject_cuts_the_power_until_a_module_was_lifted_and_both_are_in_again() {
    run(async {
        let console = chosen();
        assert_eq!(console.state("module_left")["label"], "Joystick / Cross");
        console.firmware.lock().latches = 4;
        let began = console.env.clock.now();
        let eject = console.call("eject_modules", json!("left")).await;
        assert_eq!(eject.unwrap(), Value::Null);
        assert!(console.env.clock.now() - began >= Duration::from_secs(3));
        let sent = ["check", "eject 07", "check", "check", "check", "check"];
        assert_eq!(console.sent(), sent);
        assert_eq!(console.root.read(POWER), "0\n");
        assert_eq!(console.state("modules_reconnecting"), true);
        assert_eq!(console.state("module_left")["status"], "ejecting");
        assert_eq!(console.state("module_right")["label"], "Joystick / ABXY");
        // the modules still lie in their places
        console.run_for(60);
        assert_eq!(console.root.read(POWER), "0\n");
        assert_eq!(console.state("tm_guard_status"), "Waiting for modules");
        let error = console.call("eject_modules", json!("both")).await;
        let error = error.unwrap_err();
        let text = "reinsert both modules before ejecting again";
        assert_eq!(error.message(), text);

        console.root.write(MODULES, "right\n");
        console.run_for(5);
        assert_eq!(console.root.read(POWER), "0\n");
        assert_eq!(console.state("modules_connected"), false);
        assert_eq!(console.state("module_left")["status"], "disconnected");
        assert_eq!(console.state("module_right")["status"], "unpowered");
        assert_eq!(console.sent(), [""; 0]);

        console.root.write(MODULES, "both\n");
        console.firmware.lock().show(&found().look());
        console.run_for(2);
        assert_eq!(console.root.read(POWER), "1\n");
        assert!(console.shows(&choice()));
        assert_eq!(console.state("modules_reconnecting"), false);
        assert_eq!(console.state("modules_connected"), true);
        assert_eq!(console.state("module_left")["status"], "connected");
        assert!(!console.sent().contains(&"reset".to_owned()));
    });
}

#[test]
fn without_a_choice_an_eject_and_a_reset_carry_what_the_controller_reports() {
    run(async {
        let console = Console::new();
        // a report no choice of the panel could give
        console.firmware.lock().report[7..15].copy_from_slice(&[3, 1, 2, 3, 2, 4, 5, 6]);
        console.firmware.lock().report[23] = 0x55;
        console.call("reset_modules", json!(null)).await.unwrap();
        console.call("eject_modules", json!("both")).await.unwrap();
        let sent = console.firmware.lock().sent.clone();
        let looks: Vec<_> = sent.iter().filter(|frame| frame[4] == 0x09).collect();
        assert_eq!(looks.len(), 4, "reset, its lights, confirmed, eject");
        for frame in looks {
            assert_eq!(frame[8..16], [3, 1, 2, 3, 2, 4, 5, 6]);
            assert_eq!(frame[24], 0x55);
        }
        assert!(!console.sent().contains(&"save".to_owned()));
        assert_eq!(console.settings(), json!({}));
    });
}

#[test]
fn latches_that_do_not_open_leave_the_power_on() {
    run(async {
        let console = chosen();
        console.firmware.lock().latches = 100;
        let error = console.call("eject_modules", json!("BOTH")).await;
        let error = error.unwrap_err();
        assert_eq!(
            error.message(),
            "Magic Module eject timed out; controller power was left on"
        );
        assert!(error.is_refusal());
        assert_eq!(console.sent().len(), 22);
        assert_eq!(console.root.read(POWER), "1\n");
        assert_eq!(console.state("modules_reconnecting"), false);
        assert_eq!(console.state("modules_connected"), true);
        console.firmware.lock().latches = 0;
        console.tick();
        assert_eq!(console.state("module_left")["status"], "connected");
    });
}

/// 1.5.0 first said that the modules were being ejected.
#[test]
fn a_side_that_does_not_exist_changes_nothing() {
    run(async {
        let console = chosen();
        let before = console.controller.state();
        for side in [json!("sideways"), json!(null), json!(7), json!("")] {
            let error = console.call("eject_modules", side).await.unwrap_err();
            assert!(error.is_refusal());
            assert_eq!(error.message(), "invalid controller module selection");
        }
        assert_eq!(console.controller.state(), before);
        assert_eq!(console.sent(), [""; 0]);
    });
}

/// 1.5.0 refused the reset on the panel: without power there is no vendor node.
#[test]
fn a_module_pushed_straight_back_in_is_brought_back_by_a_reset() {
    run(async {
        let console = chosen();
        console.call("eject_modules", json!("right")).await.unwrap();
        let node = std::fs::read(console.path(HIDRAW)).unwrap();
        std::fs::remove_file(console.path(HIDRAW)).unwrap();
        look(&console).await;
        assert_eq!(console.state("controller_supported"), false);
        assert_eq!(console.state("module_reset_supported"), true);
        assert_eq!(console.state("module_eject_supported"), false);
        assert_eq!(console.state("modules_connected"), true);
        console.sent();
        std::fs::write(console.path(HIDRAW), node).unwrap();
        console.call("reset_modules", json!(null)).await.unwrap();
        assert_eq!(console.root.read(POWER), "1\n");
        assert_eq!(
            console.sent(),
            ["check", "reset", "look", "look", "check", "save", "check"]
        );
        assert_eq!(console.state("modules_reconnecting"), false);
        assert_eq!(console.state("module_right")["code"], 0x50);
    });
}

#[test]
fn a_reset_needs_both_modules_and_an_answer() {
    run(async {
        let console = chosen();
        console.root.write(MODULES, "left\n");
        let error = console.call("reset_modules", json!(null)).await;
        let text = "insert both Magic Modules before resetting";
        assert_eq!(error.unwrap_err().message(), text);
        assert_eq!(console.sent(), [""; 0]);
        console.root.write(MODULES, "both\n");
        console.firmware.lock().report[32] = 0;
        let error = console.call("reset_modules", json!(null)).await;
        let text = "controller has not identified both Magic Modules yet";
        assert_eq!(error.unwrap_err().message(), text);
        assert_eq!(console.state("modules_reconnecting"), false);
        assert_eq!(console.state("module_left")["status"], "detecting");
        console.firmware.lock().report[32] = 0x44;
        console.run_for(2);
        assert_eq!(console.state("module_left")["code"], 0x44);
    });
}

#[test]
fn a_reset_also_writes_the_button_table() {
    run(async {
        let console = chosen();
        console.controller.desk.state().button_fix = true;
        console.call("reset_modules", json!(null)).await.unwrap();
        let sent = [
            "check", "reset", "look", "table", "reset", "look", "save", "look", "check", "check",
        ];
        assert_eq!(console.sent(), sent, "stored once");
    });
}

#[test]
fn a_module_swapped_by_hand_gets_its_lights_back() {
    let console = chosen();
    console.root.write(MODULES, "left\n");
    console.tick();
    assert_eq!(console.state("modules_reconnecting"), false);
    assert_eq!(console.state("modules_connected"), false);
    console.root.write(MODULES, "both\n");
    // the report has the colours, the new module's LEDs do not
    console.tick();
    assert_eq!(console.sent(), ["check", "look", "check"]);
}

#[test]
fn a_controller_away_on_purpose_is_no_failure() {
    run(async {
        let console = chosen();
        console.call("eject_modules", json!("both")).await.unwrap();
        std::fs::remove_file(console.path(HIDRAW)).unwrap();
        console.run_for(5);
        assert_eq!(console.state("controller_error"), "");
        console.root.write(MODULES, "left\n");
        console.run_for(5);
        assert_eq!(console.state("controller_error"), "");
        // both are in again: it takes a moment, and only later it is one that does not come back
        console.root.write(MODULES, "both\n");
        console.run_for(5);
        look(&console).await;
        assert_eq!(console.state("controller_error"), "");
        console.run_for(30);
        look(&console).await;
        assert_eq!(
            console.state("controller_error"),
            "AYANEO vendor HID interface not found"
        );
    });
}

#[test]
fn a_controller_found_without_power_gets_it() {
    let console = Console::new();
    console.root.write(POWER, "0\n");
    console.tick();
    assert_eq!(console.root.read(POWER), "1\n");
    assert_eq!(console.state("module_left")["status"], "connected");
}

/// TM Guard cuts the power, and the open panel looks at any moment of it.
#[test]
fn a_controller_that_loses_its_power_on_purpose_is_no_failure() {
    run(async {
        let console = chosen();
        console.tick();
        std::fs::remove_file(console.path(HIDRAW)).unwrap();
        let op = console.op(Kind::Work);
        let session = Session::enter(&op, &console.controller.desk, "test");
        session.unwrap().power_cycle().unwrap();
        look(&console).await;
        assert_eq!(console.state("controller_supported"), false);
        assert_eq!(console.state("controller_error"), "");
        console.run_for(35);
        look(&console).await;
        assert_ne!(console.state("controller_error"), "");
    });
}

/// 1.5.0 left it off: with the plugin gone the console had no buttons.
#[test]
fn an_unload_after_an_eject_gives_the_power_back_unless_a_module_is_out() {
    run(async {
        for (modules, power) in [("both\n", "1\n"), ("left\n", "0\n"), ("none\n", "0\n")] {
            let console = chosen();
            console.call("eject_modules", json!("both")).await.unwrap();
            console.root.write(MODULES, modules);
            for _ in 0..2 {
                let unload = console.controller.unload(console.op(Kind::Cleanup));
                unload.await.unwrap();
                assert_eq!(console.root.read(POWER), power, "{modules}");
            }
        }
    });
}

#[test]
fn another_console_is_never_touched() {
    run(async {
        let console = Console::saved(
            json!({"controller": {"color": "ff0000"}, "controller_baseline": {}, "button_fix_enabled": true}),
        );
        let product = "sys/class/dmi/id/product_name";
        console.root.write(product, "AYANEO 2S\n");
        console.root.write(POWER, "0\n");
        for (rpc, arg) in [
            ("set_controller", json!({})),
            ("set_vibration_gain", json!(1)),
            ("eject_modules", json!("left")),
            ("reset_modules", json!(null)),
            ("set_button_fix", json!(true)),
        ] {
            let error = console.call(rpc, arg).await.unwrap_err();
            let text = error.message();
            assert!(text.ends_with("is restricted to AYANEO 3"), "{rpc}: {text}");
        }
        let test = console.call("test_vibration", json!(500)).await.unwrap();
        let text = "vibration control is restricted to AYANEO 3";
        assert_eq!(test["error"], text);
        let unload = console.controller.unload(console.op(Kind::Cleanup));
        unload.await.unwrap();
        assert_eq!(console.root.read(POWER), "0\n");
        assert_eq!(console.sent(), [""; 0]);
        let state = Controller::new(&console.env).state();
        assert_eq!(state["controller_supported"], false);
        assert_eq!(state["controller_error"], "This device is not an AYANEO 3");
        assert_eq!(state["module_eject_supported"], false);
        assert_eq!(state["module_reset_supported"], false);
    });
}

#[test]
fn tm_guard_and_lights_go_on_where_the_embedded_controller_cannot_be_read() {
    let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
    let folder = console.path("sys/devices/platform/ayaneo-ec");
    std::fs::remove_dir_all(folder).unwrap();
    console.run_for(3);
    assert!(console.shows(&choice()));
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
    let failed = console.env.diag.records();
    let failed = failed.iter().filter(|r| r["event"] == "module_check");
    assert_eq!(failed.count(), 1, "said once");
}

/// The panel asks for the state all the time: that alone never sends the controller anything.
#[test]
fn a_look_only_detects() {
    run(async {
        let console = Console::new();
        look(&console).await;
        assert_eq!(console.state("controller_supported"), true);
        assert_eq!(console.state("module_eject_supported"), true);
        assert_eq!(console.state("button_fix_installed"), false);
        console.root.write(MODULES, "right\n");
        console.root.write(POWER, "0\n");
        look(&console).await;
        assert_eq!(console.state("module_left")["status"], "disconnected");
        assert_eq!(console.root.read(POWER), "0\n");
        assert_eq!(console.sent(), [""; 0]);
        console
            .root
            .write(HIDRAW_UEVENT, "HID_ID=0003:00001C4F:00000002\n");
        look(&console).await;
        assert_eq!(console.state("controller_supported"), false);
        assert_eq!(console.state("module_eject_supported"), false);
    });
}

/// A look from the panel while a session is resetting the controller must not believe a node that is briefly missing
/// and overwrite what the session published.
#[test]
fn a_look_during_a_reset_does_not_overwrite_the_sessions_state() {
    use std::sync::atomic::{AtomicBool, Ordering};
    run(async {
        let console = chosen();
        let ran = Arc::new(AtomicBool::new(false));
        let seen = ran.clone();
        let desk = console.controller.desk.clone();
        let root = console.root.0.clone();
        let op = console.op(Kind::Work);
        console.firmware.lock().during = Some(Box::new(move |frame| {
            if frame[4] == 0x09 && frame[20] == 0x88 {
                seen.store(true, Ordering::SeqCst);
                std::fs::remove_file(root.join(HIDRAW)).unwrap();
                super::super::look(&op, &desk).unwrap();
                let state = desk.state();
                assert_eq!(state.phase, crate::controller::modules::Phase::Resetting);
                assert_eq!(
                    state.supported,
                    Some(true),
                    "the node is only gone for the reset"
                );
                assert!(state.error.is_empty(), "{}", state.error);
            }
        }));
        console.call("reset_modules", json!(null)).await.unwrap();
        assert!(
            ran.load(Ordering::SeqCst),
            "the look ran while the reset was in progress"
        );
    });
}

#[test]
fn a_new_controller_reports_tm_guard_on_before_anything_was_loaded() {
    let console = Console::new();
    let state = Controller::new(&console.env).state();
    assert_eq!(state["tm_guard_enabled"], true);
    assert_eq!(state["tm_guard_status"], "Monitoring");
}

#[test]
fn preparing_the_controller_loads_the_ec_driver_when_the_kernel_has_none() {
    run(async {
        let console = Console::new();
        // older kernel: the controller's power only through ec_sys, not yet writable
        std::fs::remove_dir_all(console.path("sys/devices/platform/ayaneo-ec")).unwrap();
        let mut registers = [0x77u8; 256];
        registers[0x2D] = 0xFE;
        registers[0x2F] = 0;
        console.root.write("sys/kernel/debug/ec/ec0/io", registers);
        console
            .root
            .write("sys/module/ec_sys/parameters/write_support", "N\n");
        let op = console.op(Kind::Work);
        super::super::prepare(&op).await;
        assert_eq!(
            console.env.programs.ran(),
            ["modprobe ec_sys write_support=1"]
        );
    });
}

#[test]
fn preparing_on_another_console_leaves_the_reason_in_the_log() {
    run(async {
        let console = Console::new();
        let product = "sys/class/dmi/id/product_name";
        console.root.write(product, "AYANEO 2S\n");
        let op = console.op(Kind::Work);
        super::super::prepare(&op).await;
        assert_eq!(
            console.env.programs.ran(),
            [""; 0],
            "no module is loaded on another console"
        );
        assert!(
            console.env.diag.find("ec_driver_unavailable").is_some(),
            "the failed preparation is logged"
        );
    });
}

/// As the core runs it: the monitor beside the calls.
#[test]
fn the_monitor_starts_follows_and_ends_with_the_module() {
    run(async {
        let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
        let start = console.controller.start(console.op(Kind::Start));
        start.await.unwrap();
        assert_eq!(console.state("controller")["color"], "ff0000");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(console.shows(&choice()));
        console.firmware.lock().show(&found().look());
        console.env.clock.sleep_until(Some(Duration::from_secs(60)));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(console.shows(&choice()), "at once after a sleep");
        let unload = console.controller.unload(console.op(Kind::Cleanup));
        unload.await.unwrap();
        console.sent();
        console.env.clock.advance(Duration::from_secs(60));
        tokio::time::sleep(Duration::from_secs(10)).await;
        assert_eq!(console.sent(), [""; 0]);
    });
}
