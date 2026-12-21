// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::core::testing::run;
use crate::core::work::STOPPED;

/// Look again and again for a while without moving the fake clock.
async fn settle(what: impl Fn() -> bool, what_text: &str) {
    for _ in 0..200 {
        if what() {
            return;
        }
        tokio::task::yield_now().await;
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("{what_text}");
}

#[test]
fn a_failed_look_does_not_end_the_monitor() {
    run(async {
        let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
        let product = "sys/class/dmi/id/product_name";
        console.root.write(product, "AYANEO 2S\n");
        let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
        let desk = console.controller.desk.clone();
        let task = tokio::task::spawn_local(super::super::watch::watch(op, desk, false));
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        settle(
            || console.env.diag.find("worker_failed").is_some(),
            "the failed tick was not run",
        )
        .await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!task.is_finished(), "another console ended the monitor");
        console.root.write(product, "AYANEO 3\n");
        tokio::time::sleep(Duration::from_millis(500)).await;
        settle(
            || console.controller.state().get("controller_supported") == Some(&json!(true)),
            "the monitor did not go on",
        )
        .await;
        stop.request();
        let result = task.await.unwrap();
        assert_eq!(result.unwrap_err().name(), STOPPED);
    });
}

#[test]
fn a_stop_before_the_button_table_is_due_is_not_a_failure() {
    let console = Console::saved(json!({"controller": {"color": "ff0000"}}));
    console.controller.desk.state().button_fix = true;
    let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = Session::enter(&op, &console.controller.desk, "monitoring").unwrap();
    session.memory.buttons_pending = true;
    stop.request();
    let error = session.tick(false).unwrap_err();
    assert_eq!(error.name(), STOPPED);
    let records = console.env.diag.records();
    assert!(
        records.iter().all(|record| {
            record["event"] != "controller_check" && record["event"] != "button_table_not_restored"
        }),
        "{records:?}"
    );
}

#[test]
fn a_stop_while_looking_for_the_button_table_is_not_a_failure() {
    let console = Console::saved(json!({"controller": {"ff_gain": 60}}));
    console.controller.desk.state().button_fix = true;
    console.firmware.lock().mode = 0;
    let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
    let mut session = Session::enter(&op, &console.controller.desk, "monitoring").unwrap();
    session.memory.buttons_pending = true;
    let mut checks = 0;
    console.firmware.lock().during = Some(Box::new(move |frame| {
        if frame[4] == 0x08 {
            checks += 1;
            if checks == 2 {
                stop.request();
            }
        }
    }));
    let error = session.tick(false).unwrap_err();
    assert_eq!(error.name(), STOPPED);
    assert!(!session.memory.force);
    assert_eq!(console.gain(), None, "the gain was written after the stop");
    let records = console.env.diag.records();
    assert!(
        records.iter().all(|record| ![
            "button_table_not_restored",
            "controller_check",
            "gain_restored"
        ]
        .contains(&record["event"].as_str().unwrap_or_default())),
        "{records:?}"
    );
}

#[test]
fn a_stopped_start_stops_the_module_read_without_a_failure() {
    let console = Console::new();
    let (op, stop) = op(&console.env, Name::Controller, Kind::Start);
    let mut session = Session::enter(&op, &console.controller.desk, "monitoring").unwrap();
    stop.request();
    let error = session.tick(false).unwrap_err();
    assert_eq!(error.name(), STOPPED);
    assert_eq!(console.sent(), [""; 0]);
    assert!(console.env.diag.find("module_check").is_none());
}

#[test]
fn a_failed_module_read_waits_before_it_is_tried_again() {
    let console = Console::new();
    console.tick();
    std::fs::remove_dir_all(console.path("sys/devices/platform/ayaneo-ec")).unwrap();
    assert_eq!(console.tick(), Duration::from_millis(500));
    assert!(
        console.env.diag.find("module_check").is_some(),
        "failed once"
    );
    console.env.clock.advance(Duration::from_millis(500));
    console.root.write(POWER, "1\n");
    console.root.write(MODULES, "both\n");
    console.tick();
    let ok = || {
        console
            .env
            .diag
            .records()
            .into_iter()
            .filter(|record| {
                record["event"] == "module_check" && record["context"]["status"] == "ok"
            })
            .count()
    };
    assert_eq!(ok(), 0, "no retry before the one second backoff");
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert_eq!(ok(), 1, "the backoff time was ignored");
}

#[test]
fn a_node_that_comes_back_exactly_at_its_retry_time_is_found() {
    let console = Console::new();
    std::fs::remove_file(console.path(HIDRAW)).unwrap();
    assert_eq!(console.tick(), Duration::from_millis(500));
    assert_eq!(console.state("controller_supported"), false);
    console.root.write(HIDRAW, "a node");
    console.env.clock.advance(Duration::from_secs(2));
    console.tick();
    assert_eq!(console.state("controller_supported"), true);
}

#[test]
fn a_node_lost_while_modules_return_is_looked_for_every_tick() {
    let console = Console::new();
    std::fs::remove_file(console.path(HIDRAW)).unwrap();
    let (op, _) = op(&console.env, Name::Controller, Kind::Work);
    {
        let mut session = Session::enter(&op, &console.controller.desk, "monitoring").unwrap();
        session.memory.restore = true;
        session.tick(false).unwrap();
    }
    assert_eq!(console.state("controller_supported"), false);
    console.root.write(HIDRAW, "a node");
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert_eq!(console.state("controller_supported"), true);
}

#[test]
fn a_failed_gain_write_is_not_brought_back_before_its_retry_time() {
    let console = Console::saved(json!({"controller": {"color": "ff0000", "ff_gain": 60}}));
    std::fs::remove_file(console.path(PAD)).unwrap();
    std::fs::create_dir(console.path(PAD)).unwrap();
    console.tick();
    assert!(console.env.diag.find("gain_not_restored").is_some());
    std::fs::remove_dir(console.path(PAD)).unwrap();
    console.root.write(PAD, [0u8; 30]);
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert_eq!(
        console.gain(),
        None,
        "retried before the two second backoff"
    );
    console.env.clock.advance(Duration::from_millis(1500));
    console.tick();
    assert_eq!(
        console.gain(),
        Some(39321),
        "not retried at the backoff time"
    );
}

#[test]
fn the_gain_is_written_only_for_a_new_gamepad() {
    let console = Console::saved(json!({"controller": {"color": "ff0000", "ff_gain": 60}}));
    console.tick();
    assert_eq!(console.gain(), Some(39321));
    let restored = || {
        console
            .env
            .diag
            .records()
            .into_iter()
            .filter(|record| record["event"] == "gain_restored")
            .count()
    };
    assert_eq!(restored(), 1);
    for _ in 0..3 {
        console.env.clock.advance(Duration::from_millis(500));
        console.tick();
    }
    assert_eq!(
        restored(),
        1,
        "the gain was written again on the same gamepad"
    );
    std::fs::remove_file(console.path(PAD)).unwrap();
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert!(
        console.env.diag.find("gain_not_restored").is_none(),
        "a missing gamepad was asked for the gain"
    );
}

/// Without a recent power loss the node is looked for again after its retry time, not on every tick; a clock
/// younger than that time must not underflow the deadline.
#[test]
fn a_missing_node_is_looked_for_again_after_its_retry_time() {
    let console = Console::saved_at(json!({}), Clock::fake_at(Duration::from_millis(100)));
    std::fs::remove_file(console.path(HIDRAW)).unwrap();
    assert_eq!(console.tick(), Duration::from_millis(500));
    assert_eq!(console.state("controller_supported"), false);
    console.root.write(HIDRAW, "a node");
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert_eq!(
        console.state("controller_supported"),
        false,
        "the node was looked up again before the two second retry time"
    );
    console.env.clock.advance(Duration::from_millis(1500));
    console.tick();
    assert_eq!(console.state("controller_supported"), true);
}

/// While the gamepad of TM mode is still coming, the controller is asked again after a tick and never before; a
/// clock younger than that tick must not underflow the deadline.
#[test]
fn a_controller_still_arriving_is_asked_again_after_a_tick() {
    let console = Console::saved_at(
        json!({"controller": {"color": "ff0000"}}),
        Clock::fake_at(Duration::from_millis(100)),
    );
    console.tick();
    console.sent();
    console.firmware.lock().mode = 3;
    console.renew(HIDRAW);
    assert_eq!(console.tick(), Duration::from_millis(500));
    assert_eq!(console.state("tm_guard_status"), "Leaving TM mode");
    assert_eq!(console.sent(), ["check"]);
    console.tick();
    assert_eq!(
        console.sent(),
        [""; 0],
        "the controller was asked again before the tick was over"
    );
    console.env.clock.advance(Duration::from_millis(500));
    console.tick();
    assert_eq!(
        console.sent(),
        ["check"],
        "the controller was not asked again when the tick was over"
    );
    assert_eq!(console.state("tm_guard_status"), "Leaving TM mode");
}

/// Byte 18 = 0 is between two modes: a gamepad left in its TM identity is not reset until the controller settles.
#[test]
fn a_stale_pad_is_not_reset_while_the_controller_is_between_modes() {
    let console = Console::new();
    console.press_tm();
    console.firmware.lock().mode = 0;
    console.tick();
    assert!(
        console.firmware.lock().usb_resets.is_empty(),
        "a reset while the controller is between modes"
    );
    assert!(console.env.diag.find("gamepad_reset").is_none());
}

/// A gamepad that is there is not reset because a stale USB entry still names its TM identity.
#[test]
fn a_gamepad_that_is_present_is_not_reset_for_a_stale_usb_entry() {
    let console = Console::new();
    console.press_tm();
    console.firmware.lock().mode = 2;
    console.root.write(PAD, [0u8; 30]);
    console.tick();
    assert!(
        console.firmware.lock().usb_resets.is_empty(),
        "a reset although the gamepad is there"
    );
    assert!(console.env.diag.find("gamepad_reset").is_none());
}
