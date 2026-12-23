// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::core::testing::run;

fn red() -> Config {
    Config::saved(&json!({"color": "ff0000", "vibration": "low"}))
}

#[test]
fn without_a_choice_the_controllers_own_lights_are_shown_and_none_are_written() {
    let console = Console::new();
    console.run_for(20);
    assert!(console.sent().iter().all(|word| word == "check"));
    assert_eq!(console.state("controller"), found().json());
    assert_eq!(console.gain(), None);
    console.tick_after(true);
    console.renew(HIDRAW);
    console.run_for(2);
    assert!(console.sent().iter().all(|word| word == "check"));
    assert_eq!(console.settings(), json!({}));
}

#[test]
fn the_first_change_is_merged_into_what_the_controller_has_and_keeps_it_for_an_uninstall() {
    run(async {
        let console = Console::new();
        // also before the monitor ever looked
        let change = console.call("set_controller", json!({"color": "ff0000"}));
        assert_eq!(change.await.unwrap(), Value::Null);
        assert_eq!(console.sent(), ["check", "look", "check", "save"]);
        let mut expected = found().json();
        expected["color"] = json!("ff0000");
        assert_eq!(console.state("controller"), expected);
        assert_eq!(
            console.settings(),
            json!({"controller": expected, "controller_baseline": found().json()})
        );
        let change = console.call("set_controller", json!({"brightness": 40}));
        change.await.unwrap();
        expected["brightness"] = json!(40);
        assert_eq!(console.settings()["controller"], expected);
        let baseline = &console.settings()["controller_baseline"];
        assert_eq!(*baseline, found().json());
        assert!(console.shows(&Config::saved(&expected)));
    });
}

/// What was saved is the user's choice even where the controller's report cannot show it: lights off, or a colour the
/// firmware rounds on the way out and back.
#[test]
fn a_change_keeps_the_saved_colour_and_never_reads_it_back_from_the_report() {
    run(async {
        for (saved, changed) in [
            (
                json!({"rgb_mode": "off", "color": "6600ff"}),
                json!({"brightness": 50}),
            ),
            (
                json!({"rgb_mode": "solid", "color": "0011ff", "brightness": 100}),
                json!({"brightness": 40}),
            ),
        ] {
            let console = Console::saved(json!({"controller": saved}));
            console.call("set_controller", changed).await.unwrap();
            let settings = console.settings();
            assert_eq!(settings["controller"]["color"], saved["color"], "{saved}");
            assert_eq!(console.state("controller")["color"], saved["color"]);
        }
    });
}

#[test]
fn a_boolean_gain_from_the_panel_is_one_percent() {
    run(async {
        let console = Console::new();
        console
            .call("set_vibration_gain", json!(true))
            .await
            .unwrap();
        assert_eq!(console.state("controller")["ff_gain"], 1);
        assert_eq!(console.gain(), Some(655));
    });
}

#[test]
fn a_controller_that_does_not_say_what_it_shows_is_never_given_the_plugins_colours() {
    run(async {
        let console = Console::new();
        console.firmware.lock().mode = 0; // between two modes: the other bytes mean nothing
        for (rpc, arg) in [
            ("set_controller", json!({"brightness": 40})),
            ("eject_modules", json!("left")),
            ("reset_modules", json!(null)),
            ("set_button_fix", json!(true)),
        ] {
            let error = console.call(rpc, arg).await.unwrap_err();
            assert!(error.is_refusal(), "{rpc}");
            assert!(
                error.message().contains("did not report its lighting"),
                "{error}"
            );
        }
        let sent = console.sent();
        assert!(
            sent.iter()
                .all(|w| w == "check" || w.starts_with("slot") || w == "save"),
            "{sent:?}"
        );
        assert!(console.shows(&found()));
        assert_eq!(console.settings(), json!({}));
    });
}

#[test]
fn a_change_the_controller_does_not_confirm_is_not_saved() {
    run(async {
        let saved = json!({"controller": red().json()});
        let console = Console::saved(saved.clone());
        console.firmware.lock().show(&red().look());
        console.firmware.lock().forgets = true;
        let change = console.call("set_controller", json!({"color": "00ff00"}));
        let error = change.await.unwrap_err();
        assert_eq!(
            error.message(),
            "controller did not confirm the requested configuration; previous hardware settings restored"
        );
        assert_eq!(console.settings(), saved);
        assert_eq!(console.state("controller"), red().json());
        let twice = ["check", "look", "check", "look", "check", "look", "check"];
        assert_eq!(console.sent(), twice, "tried twice, then brought back");
    });
}

/// Killed after the controller took the first change ever and before that change is saved.
#[test]
fn what_the_controller_had_is_saved_before_the_first_change_reaches_it() {
    run(async {
        let console = Console::new();
        let file = console.path("settings/settings.json");
        let at_write = Arc::new(Mutex::new(None));
        let seen = at_write.clone();
        console.firmware.lock().during = Some(Box::new(move |frame| {
            if frame[4] == 0x09 {
                *seen.lock().unwrap() = Some(std::fs::read_to_string(&file).unwrap());
            }
        }));
        let change = json!({"color": "ff0000"});
        console.call("set_controller", change).await.unwrap();
        let left = at_write.lock().unwrap().take().unwrap();
        let again = Console::saved(serde_json::from_str(&left).unwrap());
        again.firmware.lock().report = console.firmware.lock().report;
        again.run_for(20);
        let change = json!({"brightness": 40});
        again.call("set_controller", change).await.unwrap();
        assert_eq!(again.settings()["controller_baseline"], found().json());
        let end = again.op(Kind::Cleanup);
        again.controller.uninstall(end).await.unwrap();
        assert!(again.shows(&found()));
    });
}

#[test]
fn a_first_change_that_was_taken_back_leaves_the_settings_as_they_were() {
    run(async {
        for saved in [json!({}), json!({"controller_baseline": red().json()})] {
            let console = Console::saved(saved.clone());
            if saved != json!({}) {
                console.firmware.lock().show(&red().look());
            }
            console.firmware.lock().forgets = true;
            let change = console.call("set_controller", json!({"color": "0000ff"}));
            let error = change.await.unwrap_err();
            let text = error.message();
            assert!(text.ends_with("; previous hardware settings restored"));
            assert_eq!(console.settings(), saved);
        }
    });
}

/// The controller takes the first change ever and then answers nothing more, so it cannot be taken back. 1.5.0 kept what
/// it had read first.
#[test]
fn what_the_controller_had_survives_a_change_that_could_not_be_taken_back() {
    run(async {
        for (restart, looked, rpc, arg) in [
            (false, false, "set_controller", json!({"brightness": 40})),
            (false, true, "set_controller", json!({"brightness": 40})),
            (true, true, "set_controller", json!({"brightness": 40})),
            (true, true, "set_vibration_gain", json!(40)),
        ] {
            let case = format!("{restart} {looked} {rpc}");
            let mut console = Console::new();
            let fakes = console.firmware.clone();
            console.firmware.lock().during = Some(Box::new(move |frame| {
                if frame[4] == 0x09 && fakes.lock().deaf.is_empty() {
                    fakes.lock().show(&red().look());
                    fakes.lock().deaf = vec![0x08, 0x09];
                }
            }));
            let change = console.call("set_controller", json!({"color": "ff0000"}));
            let error = change.await.unwrap_err();
            assert!(error.message().contains("rollback failed"), "{error}");
            assert!(!console.shows(&found()));
            assert!(console.settings()["controller"].is_null());
            {
                let mut firmware = console.firmware.lock();
                (firmware.during, firmware.deaf) = (None, vec![]);
            }
            if restart {
                let report = console.firmware.lock().report;
                console = Console::saved(console.settings());
                console.firmware.lock().report = report;
            }
            if looked {
                console.run_for(20);
                assert_eq!(console.state("controller"), found().json(), "{case}");
            }
            console.call(rpc, arg).await.unwrap();
            let saved = console.settings();
            assert_eq!(saved["controller_baseline"], found().json(), "{case}");
            let chosen = match rpc {
                "set_controller" => found().json()["color"].clone(),
                _ => Value::Null,
            };
            assert_eq!(saved["controller"]["color"], chosen, "{case}");
            let end = console.op(Kind::Cleanup);
            console.controller.uninstall(end).await.unwrap();
            assert!(console.shows(&found()), "{case}");
        }
    });
}

/// An update is an uninstall too: lights set elsewhere after it must not be taken for the refused change.
#[test]
fn an_original_without_a_choice_is_given_back_once() {
    run(async {
        for (chosen, deaf, kept) in [
            (json!(null), vec![0x08, 0x09], true),
            (json!(null), vec![], false),
            (json!({"ff_gain": 40}), vec![], false),
            (json!({"ff_gain": 40, "color": "00ff00"}), vec![], true),
        ] {
            let mut saved = json!({"controller_baseline": red().json(), "controller": chosen});
            if chosen.is_null() {
                saved.as_object_mut().unwrap().remove("controller");
            }
            let console = Console::saved(saved);
            let answers = deaf.is_empty();
            console.firmware.lock().deaf = deaf;
            let end = console.op(Kind::Cleanup);
            let done = console.controller.uninstall(end).await;
            assert_eq!(done.is_ok(), answers, "{chosen}");
            assert_eq!(console.shows(&red()), answers, "{chosen}");
            let baseline = &console.settings()["controller_baseline"];
            assert_eq!(baseline.is_null(), !kept, "{chosen}");
        }
    });
}

#[test]
fn a_change_that_cannot_be_saved_is_undone_on_both_devices() {
    run(async {
        let mut before = red().json();
        before["ff_gain"] = json!(30);
        let console = Console::saved(json!({"controller": before}));
        std::fs::remove_dir_all(console.path("settings")).unwrap();
        console.root.write("settings", "not a folder");
        let change = json!({"color": "00ff00", "ff_gain": 20});
        let error = console.call("set_controller", change).await.unwrap_err();
        let text = error.message();
        assert!(
            text.ends_with("; previous hardware settings restored"),
            "{text}"
        );
        assert!(!text.contains("ayaneo3-test"), "{text}");
        assert!(console.shows(&red()));
        assert_eq!(console.gain(), Some(19660));
        assert_eq!(console.state("controller"), before);
        let error = console.call("set_vibration_gain", json!(90)).await;
        let text = error.unwrap_err().message().to_owned();
        assert!(text.ends_with("; previous hardware settings restored"));
        assert_eq!(console.gain(), Some(19660));
    });
}

#[test]
fn a_missing_gamepad_is_named_when_the_gain_cannot_come_back() {
    run(async {
        let console = Console::saved(json!({"controller": red().json()}));
        std::fs::remove_file(console.path(PAD)).unwrap();
        let change = console.call("set_controller", json!({"ff_gain": 20}));
        let error = change.await.unwrap_err();
        assert_eq!(
            error.message(),
            "No rumble-capable input device found; hardware rollback failed: FF Gain: No rumble-capable input \
             device found"
        );
        // lights need no gamepad
        let change = console.call("set_controller", json!({"color": "00ff00"}));
        change.await.unwrap();
    });
}

#[test]
fn a_new_strength_is_felt_and_off_is_felt_before_it_is_set() {
    run(async {
        let console = Console::saved(json!({"controller": red().json()}));
        let set = async |level: &str| {
            let change = json!({"vibration": level});
            let call = console.call("set_controller_with_vibration_feedback", change);
            call.await.unwrap();
            std::mem::take(&mut console.firmware.lock().rumbles)
        };
        assert_eq!(set("medium").await, [(500, 36044)]);
        assert_eq!(set("off").await, [(500, 36044)]);
        assert_eq!(set("off").await, []);
        assert_eq!(set("high").await, [(500, 65535)]);
        assert!(!console.sent().contains(&"save".to_owned()));
        // the confirmation never keeps the setting from being applied
        std::fs::remove_file(console.path(PAD)).unwrap();
        assert_eq!(set("off").await, []);
        assert_eq!(console.settings()["controller"]["vibration"], "off");
    });
}

#[test]
fn a_test_rumble_is_as_strong_as_the_level_and_answers_in_plain_words() {
    run(async {
        let console = Console::saved(json!({"controller": red().json()}));
        for (asked, ms) in [(json!(500), 500), (json!(1), 100), (json!(9999), 2000)] {
            let answer = console.call("test_vibration", asked).await.unwrap();
            assert_eq!(answer, json!({"ok": true}));
            assert_eq!(console.firmware.lock().rumbles.pop(), Some((ms, 13107)));
        }
        console
            .call("set_controller", json!({"vibration": "off"}))
            .await
            .unwrap();
        let answer = console.call("test_vibration", json!(500)).await.unwrap();
        let text = "Vibration is Off - select a strength first";
        assert_eq!(answer, json!({"ok": false, "error": text}));
    });
}

#[test]
fn what_is_no_number_is_refused_in_plain_words_before_the_hardware() {
    run(async {
        let console = Console::new();
        for wrong in [json!("loud"), json!(null), json!([1])] {
            for rpc in ["set_vibration_gain", "test_vibration", "set_controller"] {
                let arg = match rpc {
                    "set_controller" => json!({"brightness": wrong}),
                    _ => wrong.clone(),
                };
                let error = console.call(rpc, arg).await.unwrap_err();
                assert!(error.is_refusal());
                assert_eq!(error.message(), "Expected a number", "{rpc}");
            }
        }
        let error = console.call("set_controller", json!("x")).await;
        let error = error.unwrap_err();
        assert_eq!(error.message(), "Expected controller settings");
        assert_eq!(console.sent(), [""; 0]);
        assert_eq!(console.gain(), None);
    });
}

#[test]
fn a_gain_chosen_while_the_controller_cannot_be_read_chooses_nothing_else() {
    run(async {
        let console = Console::new();
        std::fs::remove_file(console.path(HIDRAW)).unwrap();
        console.call("set_vibration_gain", json!(40)).await.unwrap();
        assert_eq!(console.gain(), Some(26214));
        assert_eq!(console.settings(), json!({"controller": {"ff_gain": 40}}));
        assert_eq!(console.state("controller")["ff_gain"], 40);
        // and so after a restart of the plugin, once it can be read
        let again = Console::saved(console.settings());
        again.run_for(6);
        assert!(again.sent().iter().all(|word| word == "check"));
        assert_eq!(again.gain(), Some(26214));
        let mut shown = found().json();
        shown["ff_gain"] = json!(40);
        assert_eq!(again.state("controller"), shown);
        again
            .call("set_controller", json!({"color": "ff0000"}))
            .await
            .unwrap();
        let saved = again.settings();
        assert_eq!(saved["controller"]["ff_gain"], 40);
        assert_eq!(saved["controller_baseline"], found().json());
    });
}

/// The gain belongs to the gamepad, so it needs no answer of the controller.
#[test]
fn an_uninstall_gives_the_gain_back_whatever_the_controller_says() {
    run(async {
        let baseline =
            json!({"controller": {"ff_gain": 40}, "controller_baseline": found().json()});
        let gain_alone = json!({"controller": {"ff_gain": 40}});
        for (settings, answers, done) in [
            (baseline.clone(), true, true),
            (baseline, false, false),
            (gain_alone.clone(), true, true),
            (gain_alone.clone(), false, true),
        ] {
            let case = format!("{settings} {answers}");
            let console = Console::saved(settings.clone());
            if !answers {
                std::fs::remove_file(console.path(HIDRAW)).unwrap();
            }
            console.tick();
            assert_eq!(console.gain(), Some(26214), "{case}");
            let end = console.op(Kind::Cleanup);
            let given = console.controller.uninstall(end).await;
            assert_eq!(given.is_ok(), done, "{case}: {given:?}");
            assert_eq!(console.gain(), Some(65535), "{case}");
            let kept = if done { &gain_alone } else { &settings };
            assert_eq!(console.settings(), *kept, "the choice stays");
        }
    });
}

#[test]
fn a_gain_chosen_first_chooses_nothing_else() {
    run(async {
        let console = Console::new();
        console
            .call("set_vibration_gain", json!(150))
            .await
            .unwrap();
        assert_eq!(console.gain(), Some(65535));
        assert_eq!(console.sent(), [""; 0]);
        assert_eq!(console.settings(), json!({"controller": {"ff_gain": 100}}));
        // once the lights are chosen, a gain keeps them
        let color = json!({"color": "ff0000"});
        console.call("set_controller", color).await.unwrap();
        console.call("set_vibration_gain", json!(40)).await.unwrap();
        let saved = console.settings();
        assert_eq!(saved["controller"]["color"], "ff0000");
        assert_eq!(saved["controller"]["ff_gain"], 40);
        assert_eq!(saved["controller_baseline"], found().json());
    });
}

#[test]
fn a_start_writes_the_choice_once_and_drift_is_repaired_without_a_store() {
    let console = Console::saved(json!({"controller": red().json()}));
    console.tick();
    assert_eq!(console.sent(), ["check", "look", "check"]);
    assert!(console.shows(&red()));
    assert_eq!(console.gain(), Some(65535));
    console.firmware.lock().show(&found().look());
    console.env.clock.advance(Duration::from_secs(5));
    console.tick();
    assert_eq!(console.sent(), ["check", "look", "check"]);
    assert!(console.shows(&red()));
}

/// 1.5.0 asked twice a second.
#[test]
fn a_healthy_controller_is_asked_once_in_five_seconds() {
    let console = Console::saved(json!({"controller": red().json()}));
    console.tick();
    console.sent();
    console.run_for(60);
    let sent = console.sent();
    assert!(sent.iter().all(|word| word == "check"), "{sent:?}");
    assert!((11..=12).contains(&sent.len()), "{}", sent.len());
}

#[test]
fn a_sleep_a_new_node_and_a_new_gamepad_are_followed_within_one_look() {
    let console = Console::saved(json!({"controller": red().json()}));
    console.tick();
    console.sent();
    let written = ["check", "look", "check"];
    console.tick_after(true);
    assert_eq!(
        console.sent(),
        written,
        "the LEDs may be dark after a sleep"
    );
    console.tick();
    assert_eq!(console.sent(), [""; 0]);
    console.renew(HIDRAW);
    console.tick();
    assert_eq!(console.sent(), written, "a reused name is another device");
    console.renew(PAD);
    assert_eq!(console.gain(), None);
    console.tick();
    assert_eq!(console.gain(), Some(65535));
    assert_eq!(console.sent(), ["check"]);
}

#[test]
fn the_gain_needs_no_vendor_interface_and_no_other_pad_gets_it() {
    let mut choice = red().json();
    choice["ff_gain"] = json!(60);
    let console = Console::saved(json!({"controller": choice}));
    std::fs::remove_file(console.path(HIDRAW)).unwrap();
    std::fs::remove_file(console.path(PAD)).unwrap();
    // an Xbox pad and a keyboard chip of the same kind on an outer port, InputPlumber's virtual pad
    input(
        &console.root,
        1,
        ["045e", "028e"],
        "usb-0000:c4:00.4-2/input0",
    );
    input(
        &console.root,
        2,
        ["1c4f", "0002"],
        "usb-0000:c4:00.4-1/input0",
    );
    input(
        &console.root,
        3,
        ["28de", "1205"],
        "usb-0000:c4:00.3-2/input0",
    );
    console.run_for(3);
    for other in 1..4 {
        let node = std::fs::read(console.path(&format!("dev/input/event{other}")));
        assert_eq!(node.unwrap(), [0; 30]);
    }
    assert_eq!(console.state("controller_supported"), false);
    assert_eq!(
        console.state("controller_error"),
        "AYANEO vendor HID interface not found"
    );
    console.root.write(PAD, [0; 31]);
    console.run_for(1);
    assert_eq!(console.gain(), Some(39321));
}

#[test]
fn the_hx_370s_gamepad_is_known_by_its_own_port() {
    let console = Console::saved(json!({"controller": {"ff_gain": 10, "color": "ff0000"}}));
    input(
        &console.root,
        7,
        ["1c4f", "0005"],
        "usb-0000:c7:00.0-2/input0",
    );
    console.tick();
    assert_eq!(console.gain(), Some(6554));
}

#[test]
fn a_controller_that_does_not_answer_is_asked_less_and_less_then_brought_back() {
    let console = Console::saved(json!({"controller": red().json()}));
    console.firmware.lock().deaf = vec![0x08];
    console.run_for(120);
    let asked = console.sent().len();
    assert!((12..=30).contains(&asked), "three times each: {asked}");
    assert_eq!(console.state("tm_guard_status"), "Waiting for controller");
    console.firmware.lock().deaf.clear();
    console.run_for(31);
    assert!(console.shows(&red()));
    assert_eq!(console.state("tm_guard_status"), "Monitoring");
}

/// The order of a reset and a change of colour is that of the controller's lock: the reset never writes the colours of
/// before it over the new ones.
#[test]
fn a_colour_changed_during_a_reset_stays() {
    run(async {
        let console = Console::saved(json!({"controller": red().json()}));
        let (tell, began) = std::sync::mpsc::channel();
        console.firmware.lock().during = Some(Box::new(move |frame| {
            if frame[4] == 0x09 && frame[20] == 0x88 {
                tell.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(50)); // the other change now waits for the lock
            }
        }));
        let (op, desk) = (console.op(Kind::Work), console.controller.desk.clone());
        let other = std::thread::spawn(move || {
            began.recv().unwrap();
            let fields = json!({"color": "00ff00"});
            let fields = fields.as_object().unwrap();
            super::super::calls::set_controller(&op, &desk, fields, false)
        });
        console.call("reset_modules", json!(null)).await.unwrap();
        other.join().unwrap().unwrap();
        let green = red().with(json!({"color": "00ff00"}).as_object().unwrap());
        assert!(console.shows(&green));
        assert_eq!(console.state("controller"), green.json());
        assert_eq!(console.settings()["controller"], green.json());
    });
}

#[test]
fn a_stop_does_not_wait_for_the_controllers_store() {
    run(async {
        let console = Console::saved(json!({"controller": red().json()}));
        let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
        console.firmware.lock().deaf = vec![0x05];
        console.firmware.lock().during = Some(Box::new(move |frame| {
            if frame[4] == 0x05 {
                stop.request();
            }
        }));
        let began = console.env.clock.now();
        let args = vec![json!({"color": "00ff00"})];
        let change = console.controller.call(op, "set_controller", args);
        change.await.unwrap();
        assert!(console.env.clock.now() - began < Duration::from_millis(300));
        assert_eq!(console.settings()["controller"]["color"], "00ff00");
    });
}
