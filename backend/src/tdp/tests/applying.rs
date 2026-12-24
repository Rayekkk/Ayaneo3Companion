// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The limits, who may write them, and the calls around them.

use super::super::control::POWERSTATION;
use super::super::limits::{self, hardware};
use super::*;
use crate::core::testing::trial::every_trouble;

const OFF_AND_ON: [&str; 2] = ["set_plugin_enabled", "set_advanced_tdp_control"];

#[test]
fn the_range_and_the_presets_are_those_of_1_5_0() {
    let constants = vectors_of("tdp", "constants");
    assert_eq!(constants["hard_min_mw"], limits::FLOOR);
    assert_eq!(constants["ceilings_mw"], json!(limits::CEILINGS));
    let most = hardware([50_000; 3], false);
    assert_eq!(constants["battery_ceilings_mw"], json!(most));
    assert_eq!(constants["presets"].as_object().unwrap().len(), 3);
    for (name, values) in limits::PRESETS {
        assert_eq!(constants["presets"][name], limits::watts(values));
    }
    for case in vectors("tdp", "clamp_triplet") {
        let given = case["in"].as_array().unwrap();
        let saved = json!({"spl": given[0], "sppt": given[1], "fppt": given[2]});
        let state = limits::settings(saved.as_object().unwrap().clone());
        let read = limits::base(&state);
        match given.len() {
            3 => assert_eq!(case["out"], json!(read), "{case}"),
            _ => assert_eq!(case["out"], json!(hardware(read, false)), "{case}"),
        }
    }
}

#[test]
fn nothing_above_the_ceilings_is_ever_written() {
    run(async {
        let bench = Bench::new().ready().await;
        bench.call("apply_tdp", new("", [60, 60, 60], "")).await;
        assert_eq!(bench.limits(), ["30/43/45"]);
        assert_eq!(mw(&bench.file()["settings"], ""), [30, 43, 45]);
        bench.call("apply_tdp", new("", [1, 1, 1], "")).await;
        bench.call("apply_tdp", new("", [20, 15, 18], "")).await;
        assert_eq!(bench.limits(), ["5/5/5", "20/20/20"]);
    });
}

#[test]
fn the_batterys_ceilings_lower_the_write_and_what_runs_but_not_the_choice() {
    run(async {
        let bench = Bench::new().ready().await;
        bench.charger(false);
        bench
            .call("apply_tdp", new("", [30, 43, 45], "performance"))
            .await;
        assert_eq!(bench.limits(), ["30/35/40"]);
        let saved = &bench.file()["settings"];
        assert_eq!([mw(saved, ""), mw(saved, "active_")], [[30, 43, 45]; 2]);
        bench.pass_after(5).await;
        let running = &bench.call("get_settings", json!([])).await["running"];
        let expected = json!({"spl": 30, "sppt": 35, "fppt": 40, "preset": "performance", "game": false, "held": true});
        assert_eq!(running, &expected);
        bench.wrote();
        bench.pass_after(5).await;
        assert_eq!(bench.limits(), [""; 0], "they are no drift");
        bench
            .call("apply_tdp", new("", [10, 15, 20], "silent"))
            .await;
        assert_eq!(bench.limits(), ["10/15/20"]);
        bench.charger(true);
        bench.call("apply_tdp", new("", [30, 43, 45], "")).await;
        assert_eq!(bench.limits(), ["30/43/45"]);
        bench.pass().await;
        let running = &bench.call("get_settings", json!([])).await["running"];
        assert_eq!(running["fppt"], 45);
    });
}

/// Else a choice of the user's would come back once something can set the limits again.
#[test]
fn it_is_turned_off_also_while_nothing_sets_the_limits() {
    run(async {
        for service in [true, false] {
            let bench = Bench::new().with(json!({})).ready().await;
            match service {
                true => bench.state().services = Some((0, 0, "active\n")),
                false => std::fs::remove_dir_all(bench.helper_folder()).unwrap(),
            }
            bench.refusal("reapply", json!([])).await;
            bench.wrote();
            bench.call("set_plugin_enabled", json!([false])).await;
            assert_eq!(bench.file()["settings"]["enabled"], false);
            assert_eq!(bench.limits(), [""; 0]);
        }
    });
}

#[test]
fn a_change_answers_flat_with_the_fields_of_1_5_0() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        let answer = bench
            .call("apply_tdp", new("", [10, 15, 20], "silent"))
            .await;
        let expected =
            json!({"ok": true, "cpu_power_errors": [], "applied": true, "saved_only": false});
        assert_eq!(answer, expected);
        for rpc in OFF_AND_ON {
            assert_eq!(bench.call(rpc, json!([true])).await["ok"], true);
            let error = bench.refusal(rpc, json!(["yes"])).await;
            assert_eq!(error, "enabled must be a boolean");
        }
        let answer = bench.call("reapply", json!([])).await;
        let expected = json!({"ok": true, "skipped": false, "cpu_power_errors": []});
        assert_eq!(answer, expected);
        for (rpc, args, text) in [
            (
                "apply_tdp",
                json!([1.5, 1, 1, "", "", null, false]),
                "invalid TDP request",
            ),
            (
                "apply_tdp",
                json!([true, 1, 1, "", "", null, false]),
                "invalid TDP request",
            ),
            (
                "apply_tdp",
                json!([1, 1, 1, "a b", "", null, false]),
                "invalid TDP request",
            ),
            (
                "apply_tdp",
                json!([1, 1, 1, "", "", "a b", false]),
                "invalid TDP request",
            ),
            (
                "set_game_ac_profile",
                json!(["", 1, 1, 1, true, "", false]),
                "invalid profile request",
            ),
            ("delete_game_profile", json!(["../x"]), "invalid app id"),
            ("set_active_app", json!(["a/b"]), "invalid app id"),
            ("set_panel_active", json!([1]), "active must be a boolean"),
        ] {
            assert_eq!(bench.refusal(rpc, args).await, text);
        }
        let none = bench.call("get_game_profile", json!([""])).await;
        assert_eq!(none["error"], "invalid app id");
    });
}

/// 1.5.0 tried to undo what it never wrote, which failed for the same reason, and told the user to check the limits.
#[test]
fn a_refusal_before_any_write_is_told_alone() {
    run(async {
        let bench = Bench::new().with(json!({"7": game_with_ac()}));
        bench.play("7");
        let bench = bench.ready().await;
        let unknown = "Could not verify whether PowerStation owns TDP control";
        let before = (bench.file(), bench.cpu());
        for (services, text) in [
            (Some((0, 0, "")), POWERSTATION.to_owned()),
            (Some((1, 0, "active\n")), POWERSTATION.to_owned()),
            (Some((1, 0, "maintenance\n")), POWERSTATION.to_owned()),
            (Some((1, 0, "odd\n")), unknown.to_owned()),
            (Some((1, 1, "inactive\n")), unknown.to_owned()),
            (None, format!("{unknown}: No such file or directory")),
        ] {
            bench.state().services = services;
            for (rpc, args) in [
                ("apply_tdp", new("7", [20, 25, 30], "")),
                (
                    "set_game_ac_profile",
                    json!(["7", 9000, 9000, 9000, true, "", false]),
                ),
                ("set_game_profile_active", json!(["7", false])),
                ("delete_game_profile", json!(["7"])),
                ("reapply", json!([])),
            ] {
                let own = ["set_game_profile_active", "delete_game_profile"].contains(&rpc);
                if own && text == POWERSTATION {
                    continue; // a profile can be turned off or deleted all the same
                }
                assert_eq!(bench.refusal(rpc, args).await, text, "{rpc}");
            }
            assert_eq!(bench.limits(), [""; 0]);
            assert_eq!((bench.file(), bench.cpu()), before);
            let caps = bench.call("get_caps", json!([])).await;
            assert_eq!(
                (&caps["tdp_available"], &caps["tdp_error"]),
                (&json!(false), &json!(text))
            );
            let owner = if text == POWERSTATION {
                "PowerStation"
            } else {
                "Unknown"
            };
            assert_eq!(caps["owner"], owner);
        }
        bench.state().services = Some((1, 4, ""));
        bench.call("reapply", json!([])).await;
        assert_eq!(bench.limits(), ["20/27/32"], "without the service");

        let file = bench.helper_folder().join("ryzenadj");
        std::fs::write(file, "another").unwrap();
        let text = "verified ryzenadj is unavailable";
        let error = bench.refusal("apply_tdp", new("7", [20, 25, 30], "")).await;
        assert_eq!(error, text);
        let error = bench.refusal("apply_tdp", new("7", [20, 25, 30], "")).await;
        assert_eq!(error, text);
    });
}

#[test]
fn a_write_asks_once_who_owns_the_limits() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        for (rpc, args) in [
            ("apply_tdp", new("", [10, 15, 20], "")),
            ("reapply", json!([])),
            ("set_plugin_enabled", json!([true])),
        ] {
            bench.state().asked = 0;
            bench.call(rpc, args).await;
            assert_eq!(bench.wrote().len(), 4, "limits, Boost and two EPP");
            assert_eq!(bench.state().asked, 1, "{rpc}");
        }
        bench.state().asked = 0;
        bench.pass_after(5).await;
        assert_eq!(bench.state().asked, 0, "nothing to write");
    });
}

#[test]
fn limits_the_hardware_refused_are_undone_and_so_is_what_cannot_be_saved() {
    let ac = json!(["7", 25_000, 28_000, 35_000, false, "", false]);
    for (rpc, args) in [
        ("apply_tdp", new("7", [9, 9, 9], "")),
        ("set_game_ac_profile", ac),
        ("delete_game_profile", json!(["7"])),
        ("set_game_profile_active", json!(["7", false])),
        ("set_plugin_enabled", json!([false])),
    ] {
        for disk in [false, true] {
            run(async {
                let bench = Bench::new().with(json!({"7": game_with_ac()}));
                bench.play("7");
                let bench = bench.ready().await;
                let before = (bench.file(), bench.cpu(), bench.state().smu);
                assert_eq!(before.2, [20.0, 27.0, 32.0]);
                if disk {
                    bench.disk_full(true);
                } else if rpc == "set_plugin_enabled" {
                    return; // it writes no limits
                } else {
                    // fails once
                    let machine = bench.machine.clone();
                    let mut codes = vec![Some(0), Some(1)];
                    bench.state().hook = Some(Box::new(move |what| {
                        if what.contains("--stapm") {
                            machine.state().code = codes.pop().unwrap_or(Some(0));
                        }
                    }));
                }
                let error = bench.refusal(rpc, args.clone()).await;
                assert!(
                    error.ends_with("; previous target restored"),
                    "{rpc}: {error}"
                );
                let start = if disk {
                    "TDP operation failed: "
                } else {
                    "TDP apply failed;"
                };
                assert!(error.starts_with(start), "{rpc}: {error}");
                assert!(!error.contains("ayaneo3-test"), "{error}");
                if disk {
                    bench.disk_full(false);
                }
                assert_eq!(
                    (bench.file(), bench.cpu(), bench.state().smu),
                    before,
                    "{rpc}"
                );
            });
        }
    }
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        bench.state().code = Some(-1);
        let error = bench.refusal("apply_tdp", new("", [9, 9, 9], "")).await;
        assert_eq!(error, "timeout; hardware rollback failed; check limits");
        bench.event("helper_timeout");
        // it may have written before it hung: the passes bring the saved limits back
        bench.state().code = Some(0);
        bench.wrote();
        bench.pass_after(5).await;
        assert_eq!(bench.limits(), ["25/28/35"]);
        bench.state().code = None;
        let error = bench.refusal("apply_tdp", new("", [9, 9, 9], "")).await;
        assert_eq!(error, "No such file or directory", "it did not even start");
    });
}

#[test]
fn turning_tdp_off_and_an_uninstall_write_no_limits() {
    run(async {
        let bench = Bench::new().with(json!({"7": game(json!(true), json!("204"))}));
        bench.play("7");
        let bench = bench.ready().await;
        assert_eq!(bench.cpu(), "1 204");
        bench.call("set_plugin_enabled", json!([false])).await;
        assert_eq!(bench.limits(), [""; 0]);
        assert_eq!(bench.cpu(), "0 77", "Global's");
        assert_eq!(bench.preset(), None);
        bench.charger(false);
        for _ in 0..3 {
            bench.pass_after(60).await;
        }
        assert_eq!(bench.limits(), [""; 0]);
        assert_eq!(bench.state().smu[0], 15.0, "what the SMU made of it");
        let error = bench.refusal("apply_tdp", new("", [9, 9, 9], "")).await;
        assert_eq!(error, "plugin disabled");
        let answer = bench.call("reapply", json!([])).await;
        assert_eq!(answer["skipped"], true);

        bench.call("set_plugin_enabled", json!([true])).await;
        assert_eq!(bench.limits(), ["15/18/25"]);
        assert_eq!(bench.cpu(), "1 204");
        let before = bench.file();
        bench.unload().await;
        bench.uninstall().await.unwrap();
        assert_eq!(bench.limits(), [""; 0]);
        assert_eq!(bench.file(), before);
    });
}

/// A stop meets a write. One that hangs may have set some of the limits, which are undone; a healthy one is not cut in
/// the middle. Either way the limits are those that are saved, and within the time of a stop.
#[test]
fn a_stop_during_a_write_leaves_the_limits_that_are_saved() {
    let short = Duration::from_millis(100);
    for (takes, again) in [
        (Duration::MAX, Duration::ZERO),
        (Duration::MAX, Duration::MAX),
        (short, short),
        // an undo may take longer than one run gets at least
        (Duration::MAX, Duration::from_secs(1)),
    ] {
        run(async {
            let bench = Bench::new().with(json!({})).ready().await;
            let began = Arc::new(tokio::sync::Notify::new());
            let programs = &bench.env.programs;
            programs.slow("--stapm-limit=", takes, began.clone());
            let apply = bench.answer("apply_tdp", new("", [20, 25, 30], ""));
            let stop = async {
                began.notified().await;
                bench.state().smu[0] = 20.0;
                programs.slow("--stapm-limit=", again, began.clone());
                let asked = tokio::time::Instant::now();
                bench.unload().await;
                bench.uninstall().await.unwrap();
                asked.elapsed()
            };
            let (applied, took) = tokio::join!(apply, stop);
            assert!(took <= Duration::from_millis(2500), "{took:?}");
            let saved = mw(&bench.file()["settings"], "").map(|watts| watts as f64);
            assert_eq!(applied.unwrap_err().name(), crate::core::work::STOPPED);
            // one that hangs also when it is undone cannot be helped
            if again != Duration::MAX {
                assert_eq!(bench.state().smu, saved);
            }
            assert_eq!(saved, [25.0, 28.0, 35.0]);
        });
    }
}

/// The write hung by itself; its undo hangs too when the stop comes, or the question who owns the limits does.
#[test]
fn a_stop_during_an_undo_is_quick() {
    for hangs in ["--stapm-limit=", "org.shadowblip.PowerStation"] {
        run(async {
            let bench = Bench::new().with(json!({})).ready().await;
            let began = Arc::new(tokio::sync::Notify::new());
            bench.env.programs.hang("--stapm-limit=", began.clone());
            let apply = bench.answer("apply_tdp", new("", [20, 25, 30], ""));
            let stop = async {
                began.notified().await;
                bench.env.programs.hang(hangs, began.clone());
                began.notified().await;
                let asked = tokio::time::Instant::now();
                bench.unload().await;
                bench.uninstall().await.unwrap();
                asked.elapsed()
            };
            let (_, took) = tokio::join!(apply, stop);
            assert!(took <= Duration::from_millis(2500), "{hangs}: {took:?}");
        });
    }
}

/// Only a stop shortens a run.
#[test]
fn a_slow_write_is_waited_for_without_a_stop() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        let slow = Duration::from_secs(4);
        bench
            .env
            .programs
            .slow("--stapm-limit=", slow, Arc::default());
        bench.call("apply_tdp", new("", [20, 25, 30], "")).await;
        assert_eq!(bench.state().smu, [20.0, 25.0, 30.0]);
    });
}

/// It wrote nothing, so there is nothing to undo and no limit to check.
#[test]
fn a_ryzenadj_that_cannot_be_started_is_told_alone() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        bench.state().code = None;
        let error = bench.refusal("apply_tdp", new("", [20, 25, 30], "")).await;
        assert_eq!(error, "No such file or directory");
        assert_eq!(bench.state().smu, [25.0, 28.0, 35.0]);
    });
}

/// A write that hangs must not hold the module past the stop budget; the uninstall still gives the CPU back.
#[test]
fn a_stop_ends_a_hanging_write_and_the_uninstall_still_gives_the_cpu_back() {
    run(async {
        let baseline = json!({"cpu_boost_enabled": false, "epp": "77"});
        let bench = Bench::new()
            .saved(json!({"settings": global(), "baseline": baseline}))
            .ready()
            .await;
        assert_eq!(bench.cpu(), "0 77");
        bench.hardware("1", "128");
        let began = Arc::new(tokio::sync::Notify::new());
        bench.env.programs.hang("--stapm-limit=", began.clone());
        let apply = bench.answer("apply_tdp", new("", [20, 25, 30], ""));
        let stop = async {
            began.notified().await;
            bench.stop.request();
            bench.tdp.closing();
            let (cleanup, _) = op(&bench.env, Name::Tdp, Kind::Cleanup);
            let unloaded =
                tokio::time::timeout(crate::core::life::STOP_LIMIT, bench.tdp.unload(cleanup))
                    .await;
            assert!(unloaded.is_ok(), "unload waited for the hung write");
            unloaded.unwrap().unwrap();
            let (cleanup, _) = op(&bench.env, Name::Tdp, Kind::Cleanup);
            let uninstalled =
                tokio::time::timeout(Duration::from_millis(500), bench.tdp.uninstall(cleanup))
                    .await;
            assert!(uninstalled.is_ok(), "uninstall had no time for the CPU");
            uninstalled.unwrap().unwrap();
        };
        let (applied, ()) = tokio::join!(apply, stop);
        let error = applied.unwrap_err();
        assert_eq!(error.name(), crate::core::work::STOPPED);
        assert_eq!(
            bench.cpu(),
            "0 77",
            "the uninstall put the CPU controls back"
        );
    });
}

#[test]
fn one_slider_for_custom_sets_the_boosts_and_keeps_what_was_there() {
    run(async {
        let saved = limits("", [20, 21, 22], json!({"active_preset": "custom"}));
        let bench = Bench::new().saved(json!({"settings": saved})).ready().await;
        bench.call("set_advanced_tdp_control", json!([false])).await;
        assert_eq!(bench.limits(), ["20/30/35"]);
        assert_eq!(mw(&bench.file()["settings"], ""), [20, 21, 22]);
        for (spl, written) in [(5, "5/15/20"), (27, "27/37/42"), (30, "30/40/45")] {
            bench.call("apply_tdp", new("", [spl; 3], "custom")).await;
            assert_eq!(bench.limits(), [written]);
        }
        bench
            .call("apply_tdp", new("", [10, 15, 20], "silent"))
            .await;
        assert_eq!(bench.limits(), ["10/15/20"], "a preset is no Custom");
        bench.call("set_advanced_tdp_control", json!([true])).await;
        assert_eq!(bench.limits(), [""; 0]);
        bench
            .call("apply_tdp", new("", [20, 21, 22], "custom"))
            .await;
        assert_eq!(bench.limits(), ["20/21/22"]);
    });
    let state = json!({"advanced_tdp_control": false});
    let mut profile = limits(
        "",
        [25, 25, 25],
        json!({"preset": "custom", "ac_separate": true}),
    );
    profile = limits("ac_", [30, 30, 30], profile);
    profile["ac_preset"] = json!("custom");
    let wanted = |ac| limits::wanted(state.as_object().unwrap(), profile.as_object(), ac);
    assert_eq!(wanted(false), [25_000, 35_000, 40_000]);
    assert_eq!(wanted(true), [30_000, 40_000, 45_000]);
}

#[test]
fn caps_tell_the_range_and_what_is_missing() {
    run(async {
        let bench = Bench::new().ready().await;
        let caps = bench.call("get_caps", json!([])).await;
        let expected = json!({
            "min": 5,
            "max": {"spl": 30, "sppt": 43, "fppt": 45},
            "battery_max": {"spl": 30, "sppt": 35, "fppt": 40},
            "tdp_available": true,
            "tdp_error": "",
            "owner": "RyzenAdj",
            "readback": true,
            "helper_retry_available": false,
            "presets": {
                "silent": {"spl": 10, "sppt": 15, "fppt": 20},
                "balanced": {"spl": 15, "sppt": 25, "fppt": 30},
                "performance": {"spl": 30, "sppt": 43, "fppt": 45},
            },
        });
        assert_eq!(caps, expected);
    });
}

/// The core calls the reads before the start, after a failed one and on any console.
#[test]
fn every_read_answers_before_the_start_and_on_another_console() {
    let only = "TDP control is available only on the AYANEO 3.";
    for (model, error) in [("AYANEO 3", ""), ("AYANEO 2S", only)] {
        run(async {
            let bench = Bench::new().fresh();
            bench.root.write("sys/class/dmi/id/product_name", model);
            let ready = bench.call("is_ready", json!([])).await;
            assert_eq!(
                ready,
                json!({"ready": false, "error": error, "settings_lost": false})
            );
            let settings = bench.call("get_settings", json!([])).await;
            assert_eq!(mw(&settings, ""), [15, 25, 30]);
            assert_eq!(settings["running"]["preset"], "balanced");
            assert_eq!(settings["enabled"], false);
            let caps = bench.call("get_caps", json!([])).await;
            assert_eq!(caps["tdp_available"], false);
            assert_eq!(caps["helper_retry_available"], error.is_empty());
            let why = match error {
                "" => "Downloading RyzenAdj, which sets the limits. This is needed once.",
                error => error,
            };
            assert_eq!(caps["tdp_error"], why);
            let source = bench.call("get_power_source", json!([])).await;
            assert_eq!(source, json!({"ac": true}));
            let info = bench.answer("get_tdp_info", json!([])).await.unwrap();
            let expected = json!({"ok": false, "error": "not ready", "values": {}});
            assert_eq!(info, expected);
            let none = bench.call("get_game_profile", json!(["7"])).await;
            assert_eq!(none["exists"], false);
            let cpu = bench.answer("get_cpu_power_controls", json!(["", false]));
            let cpu = cpu.await.unwrap();
            assert_eq!(cpu["ok"], error.is_empty());
            assert_eq!(cpu["cpu_boost"]["error"], error);
            for (rpc, arg) in [
                ("set_panel_active", json!(true)),
                ("set_active_app", json!("7")),
            ] {
                assert_eq!(bench.call(rpc, json!([arg])).await, json!({"ok": true}));
            }
            assert_eq!(bench.wrote(), [""; 0]);
            assert!(!bench.root.0.join(FILE).exists());
        });
    }
}

#[test]
fn no_write_reaches_another_console() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        bench
            .root
            .write("sys/class/dmi/id/product_name", "AYANEO 2S");
        for (rpc, args) in [
            ("apply_tdp", new("", [9, 9, 9], "")),
            ("reapply", json!([])),
            ("set_cpu_boost", json!([true, "", false, null, false])),
            ("set_epp", json!(["power", "", false, null, false])),
        ] {
            bench.refusal(rpc, args).await;
        }
        bench.pass_after(90).await;
        assert!(bench.uninstall().await.is_err());
        assert_eq!(bench.wrote(), [""; 0]);
    });
}

#[test]
fn saved_limits_written_as_text_or_bools_are_read_like_1_5_0() {
    let read = |values: Value| {
        let state = limits::settings(values.as_object().unwrap().clone());
        limits::base(&state)
    };
    assert_eq!(
        read(json!({"spl": "20000", "sppt": "25000", "fppt": "30000"})),
        [20_000, 25_000, 30_000]
    );
    assert_eq!(
        read(json!({"spl": true, "sppt": true, "fppt": true})),
        [5_000; 3]
    );
    assert_eq!(
        read(json!({"spl": false, "sppt": false, "fppt": false})),
        [5_000; 3]
    );
}

#[test]
fn only_a_plain_byte_is_an_epp_number() {
    assert_eq!(limits::epp_number("0"), Some(0));
    assert_eq!(limits::epp_number("255"), Some(255));
    assert!(limits::epp_valid("0"));
    for wrong in ["00", "01", "000", "0255"] {
        assert_eq!(limits::epp_number(wrong), None, "{wrong}");
        assert!(!limits::epp_valid(wrong), "{wrong}");
    }
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        bench
            .call("set_epp", json!(["0", "", false, null, false]))
            .await;
        assert_eq!(bench.cpu(), "0 0");
        let error = bench
            .refusal("set_epp", json!(["01", "", false, null, false]))
            .await;
        assert_eq!(error, "invalid or unsupported EPP value");
        assert_eq!(bench.cpu(), "0 0");
    });
}

#[test]
fn a_preset_name_with_other_values_is_a_custom_target() {
    assert!(limits::is_custom([20_000, 21_000, 22_000], "silent"));
    assert!(!limits::is_custom([10_000, 15_000, 20_000], "silent"));
    assert!(!limits::is_custom([15_000, 25_000, 30_000], "balanced"));
    let state = json!({"advanced_tdp_control": false});
    let target = limits::target(
        state.as_object().unwrap(),
        [20_000, 21_000, 22_000],
        "silent",
    );
    assert_eq!(target, [20_000, 30_000, 35_000]);
}

/// With a bug or a full disk at every step of every change (core/testing/trial.rs).
#[test]
fn a_change_that_went_wrong_works_when_made_again() {
    let changes = [
        (
            "apply_tdp",
            json!([20_000, 22_000, 25_000, "", "custom", null, false]),
        ),
        (
            "apply_tdp",
            json!([20_000, 22_000, 25_000, "7", "custom", null, false]),
        ),
        ("set_plugin_enabled", json!([false])),
        ("set_advanced_tdp_control", json!([true])),
        ("set_cpu_boost", json!([true, "", false, null, false])),
        ("set_epp", json!(["204", "7", false, null, false])),
        (
            "set_game_ac_profile",
            json!(["7", 25_000, 28_000, 35_000, true, "custom", false]),
        ),
        ("set_game_profile_active", json!(["7", false])),
        ("delete_game_profile", json!(["7"])),
        ("reapply", json!([])),
    ];
    let one = |rpc: &'static str, args: Value| {
        let profile =
            json!({"7": {"spl": 15000, "sppt": 18000, "fppt": 25000, "preset": "custom"}});
        let new = async || {
            let bench = Bench::new().with(profile.clone()).ready().await;
            bench.play("7");
            bench.call("set_active_app", json!(["7"])).await;
            bench.wrote();
            bench
        };
        run(every_trouble(
            &format!("{rpc} {args}"),
            new,
            |bench| &bench.env,
            async |bench| bench.answer(rpc, args.clone()).await,
            async |bench| {
                bench.pass_after(10).await;
                let settings = bench.call("get_settings", json!([])).await;
                let game = bench.call("get_game_profile", json!(["7"])).await;
                let (file, smu) = (bench.file(), bench.state().smu);
                for key in ["enabled", "spl", "active_spl", "cpu_boost_enabled", "epp"] {
                    assert_eq!(settings[key], file["settings"][key], "{key}");
                }
                assert_eq!(
                    game["active"],
                    !file["game_profiles"]["7"].is_null(),
                    "{game}"
                );
                json!([settings, game, file, smu, bench.cpu()])
            },
        ));
    };
    std::thread::scope(|scope| {
        for (rpc, args) in changes {
            scope.spawn(move || one(rpc, args));
        }
    });
}
