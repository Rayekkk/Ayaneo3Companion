// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Keeping the limits: the start, the charger, a wake, drift, the panel's values, and what 1.2.x saved.

use super::super::control::Plan;
use super::super::limits::Object;
use super::*;

fn performance() -> Value {
    json!({"settings": limits("", [30, 43, 45], json!({"active_preset": "performance"}))})
}

#[test]
fn a_start_is_over_before_the_first_program_and_the_loop_applies_at_once() {
    run(async {
        let bench = Bench::new().saved(performance());
        bench.state().services = None; // not even an answer who owns the limits
        let bench = bench.started().await;
        assert_eq!(bench.state().asked, 0);
        assert_eq!(bench.state().infos, 0);
        let ready = bench.call("is_ready", json!([])).await;
        assert_eq!(
            ready,
            json!({"ready": true, "error": "", "settings_lost": false})
        );
        assert_eq!(bench.preset().as_deref(), Some("performance"));
        bench.after(1.0).await;
        assert_eq!(bench.limits(), [""; 0]);
        bench.event("limits_apply_failed");
        bench.state().services = Some((1, 0, "inactive"));
        bench.after(6.0).await;
        assert_eq!(bench.limits(), ["30/43/45"], "tried again after 5 s");
        assert_eq!(
            bench.event("limits_applied")["context"]["reason"],
            "startup"
        );
        bench.after(30.0).await;
        assert_eq!(bench.limits(), [""; 0]);
        bench.unload().await;
        assert_eq!(bench.preset(), None);
        bench.charger(false);
        bench.after(30.0).await;
        assert_eq!(bench.limits(), [""; 0], "its loops ended");
        bench.unload().await;
    });
}

#[test]
fn a_failed_target_is_tried_again_after_5_s_and_from_the_third_time_after_a_minute() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        bench.state().code = Some(1);
        bench.charger(false);
        let mut tries = vec![];
        for second in 0..140 {
            bench.pass_after(1).await;
            if !bench.limits().is_empty() {
                tries.push(second);
            }
        }
        assert_eq!(tries, [0, 5, 10, 70, 130]);
        bench.charger(true);
        bench.pass_after(1).await;
        assert_eq!(bench.limits(), ["30/43/45"], "another target does not wait");
    });
}

/// Until the battery's ceilings are written the console can turn off under load.
#[test]
fn an_unplugged_charger_is_followed_within_a_second() {
    run(async {
        let bench = Bench::new().saved(performance()).started().await;
        bench.after(3.0).await;
        bench.wrote();
        bench.charger(false);
        bench.after(1.25).await;
        assert_eq!(bench.limits()[0], "30/35/40");
        assert_eq!(bench.state().smu, [30.0, 35.0, 40.0]);
        assert_eq!(bench.sent("power_source"), [json!({"ac": false})]);
        assert_eq!(bench.event("limits_applied")["context"]["sppt"], 43);
        bench.unload().await;
    });
}

/// 1.5.0 wrote once after a wake, and looked several times only after a charger change.
#[test]
fn a_charger_change_and_a_wake_are_followed_by_four_more_looks() {
    for wake in [false, true] {
        run(async {
            let bench = Bench::new().saved(performance());
            bench.state().readback = false;
            let bench = bench.started().await;
            bench.after(3.0).await;
            bench.wrote();
            match wake {
                true => bench.env.clock.sleep_until(Some(Duration::from_secs(600))),
                false => bench.charger(false),
            }
            bench.after(14.0).await;
            let written = if wake { "30/43/45" } else { "30/35/40" };
            assert_eq!(bench.limits(), [written; 5], "wake: {wake}");
            bench.after(60.0).await;
            assert_eq!(bench.limits(), [""; 0]);
            bench.unload().await;
        });
    }
}

/// 1.5.0 kept a read for 15 s, so what the firmware did after the first look stayed unseen that long.
#[test]
fn what_the_firmware_does_late_is_seen_by_the_next_look() {
    run(async {
        let bench = Bench::new().saved(performance()).started().await;
        bench.after(3.0).await;
        for wake in [false, true] {
            match wake {
                true => bench.env.clock.sleep_until(Some(Duration::from_secs(600))),
                false => bench.charger(false),
            }
            bench.after(1.75).await;
            bench.wrote();
            for late in 0..3 {
                bench.state().smu[0] = 28.0;
                bench.after([1.5, 3.5, 7.0][late]).await;
                assert_eq!(bench.state().smu[0], 30.0, "wake {wake}, {late}");
                assert_eq!(bench.limits().len(), 1);
            }
            bench.after(10.0).await;
            assert_eq!(bench.limits(), [""; 0], "agreeing limits are not written");
        }
        bench.unload().await;
    });
}

#[test]
fn each_pass_sees_the_drift_of_the_last_five_seconds() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        for _ in 0..3 {
            bench.pass_after(5).await;
            assert_eq!(bench.limits(), [""; 0]);
            bench.state().smu[0] = 28.0;
            bench.pass_after(5).await;
            assert_eq!(bench.limits(), ["30/43/45"]);
        }
        bench.state().smu[0] = 29.2;
        bench.pass_after(5).await;
        assert_eq!(bench.limits(), [""; 0], "within a watt");
    });
    run(async {
        let bench = Bench::new().saved(performance());
        bench.state().readback = false;
        let bench = bench.ready().await;
        bench.state().smu[0] = 28.0;
        bench.pass_after(5).await;
        assert_eq!(bench.limits(), [""; 0], "it cannot be seen");
    });
}

/// Without readback there is nothing to read, so no keep, settle or sample runs `--info`.
#[test]
fn without_readback_the_info_program_is_never_run() {
    run(async {
        let bench = Bench::new().saved(performance());
        bench.state().readback = false;
        let bench = bench.ready().await;
        bench.state().infos = 0;
        bench.pass_after(5).await;
        bench.tdp.control.settle(&bench.op).await.unwrap();
        bench.tdp.control.refresh_info(&bench.op).await.unwrap();
        assert_eq!(bench.state().infos, 0, "there is no readback to look for");
        assert!(
            bench.tdp.control.inner().helper,
            "the helper is still there"
        );
        bench.unload().await;
    });
}

/// A read that should not happen at all must not condemn a binary that was changed meanwhile.
#[test]
fn without_readback_a_changed_binary_is_not_noticed_by_a_read() {
    run(async {
        let bench = Bench::new().saved(performance());
        bench.state().readback = false;
        let bench = bench.ready().await;
        std::fs::write(bench.helper_folder().join("ryzenadj"), "changed").unwrap();
        bench.state().infos = 0;
        bench.pass_after(5).await;
        bench.tdp.control.refresh_info(&bench.op).await.unwrap();
        assert!(bench.tdp.control.inner().helper);
        assert!(bench.env.diag.find("helper_verification_failed").is_none());
        assert_eq!(bench.state().infos, 0);
        bench.unload().await;
    });
}

#[test]
fn a_limit_the_smu_does_not_keep_is_left_after_three_tries_until_it_moves() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        let stuck = |at: f64| {
            let machine = bench.machine.clone();
            bench.state().smu[1] = at;
            bench.state().hook = Some(Box::new(move |what| {
                if what.ends_with("--info") {
                    machine.state().smu[1] = at;
                }
            }));
        };
        stuck(40.0);
        for _ in 0..8 {
            bench.pass_after(5).await;
        }
        assert_eq!(bench.limits(), ["30/43/45"; 3]);
        stuck(35.0);
        for _ in 0..8 {
            bench.pass_after(5).await;
        }
        assert_eq!(bench.limits().len(), 3);
        bench.state().hook = None;
        bench.state().smu[1] = 43.0;
        bench.pass_after(5).await;
        bench.state().smu[1] = 35.0;
        bench.pass_after(5).await;
        assert_eq!(bench.limits().len(), 1);
    });
}

/// Whether the panel may name the limits as running.
async fn held(bench: &Bench) -> bool {
    bench.call("get_settings", json!([])).await["running"]["held"] != false
}

/// A single refusal is only tried again; from the third the panel says so, until any write works.
#[test]
fn limits_that_ryzenadj_refuses_are_not_named_as_held() {
    run(async {
        for what in ["start", "game", "charger", "wake"] {
            let profile = limits("", [10, 15, 20], json!({"preset": "silent"}));
            let mut saved = performance();
            saved["game_profiles"] = json!({"7": profile});
            let bench = Bench::new().saved(saved);
            bench.state().code = Some(i32::from(what == "start"));
            let bench = bench.ready().await;
            bench.state().code = Some(1);
            match what {
                "game" => bench.play("7"),
                "charger" => bench.charger(false),
                "wake" => bench.env.clock.sleep_until(Some(Duration::from_secs(600))),
                _ => {}
            }
            if what != "start" {
                assert!(held(&bench).await, "{what}");
                bench.pass_after(5).await;
            }
            assert!(held(&bench).await, "{what}: one refusal");
            for _ in 0..2 {
                bench.pass_after(5).await;
            }
            assert!(!held(&bench).await, "{what}: refused three times");
            bench.pass_after(5).await;
            assert!(!held(&bench).await, "{what}: not tried yet");
            bench.state().code = Some(0);
            bench.pass_after(60).await;
            assert!(held(&bench).await, "{what}: it worked");
        }
    });
}

/// A RyzenAdj that cannot start sets nothing either; beside PowerStation nobody asked it.
#[test]
fn only_ryzenadjs_own_failures_say_that_the_limits_are_not_held() {
    run(async {
        for (starts, services, expected) in [
            (false, (1, 0, "inactive"), false),
            (true, (0, 0, "active"), true),
        ] {
            let bench = Bench::new().saved(performance()).ready().await;
            bench.state().services = Some(services);
            bench.state().code = starts.then_some(0);
            bench.charger(false);
            for _ in 0..30 {
                bench.pass_after(5).await;
            }
            assert_eq!(bench.limits(), [""; 0]);
            assert_eq!(held(&bench).await, expected, "starts: {starts}");
        }
    });
}

/// A write that works makes the new limits the ones that are named, also when the SMU then holds others.
#[test]
fn a_games_limits_that_are_not_kept_are_named_and_told_as_not_held() {
    run(async {
        let mut saved = performance();
        saved["game_profiles"] =
            json!({"7": limits("", [10, 15, 20], json!({"preset": "silent"}))});
        let bench = Bench::new().saved(saved).ready().await;
        let machine = bench.machine.clone();
        bench.state().hook = Some(Box::new(move |what| {
            if what.ends_with("--info") {
                machine.state().smu = [25.0, 30.0, 35.0];
            }
        }));
        bench.play("7");
        for _ in 0..5 {
            bench.pass_after(5).await;
        }
        let running = &bench.call("get_settings", json!([])).await["running"];
        let expected = json!({"spl": 10, "sppt": 15, "fppt": 20, "preset": "silent", "game": true, "held": false});
        assert_eq!(running, &expected);
    });
}

/// The user sets the same limits again: that they were not kept before says nothing about them now.
#[test]
fn limits_the_smu_does_not_keep_are_held_again_with_the_next_write() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        let machine = bench.machine.clone();
        bench.state().smu[1] = 35.0;
        bench.state().hook = Some(Box::new(move |what| {
            if what.ends_with("--info") {
                machine.state().smu[1] = 35.0;
            }
        }));
        for _ in 0..3 {
            bench.pass_after(5).await;
            assert!(held(&bench).await, "still tried");
        }
        bench.pass_after(5).await;
        assert!(!held(&bench).await);
        let same = async || {
            let same = new("", [30, 43, 45], "performance");
            bench.call("apply_tdp", same).await;
        };
        same().await;
        assert!(held(&bench).await);
        bench.pass_after(5).await;
        assert!(!held(&bench).await, "lowered again");
        bench.state().hook = None;
        same().await;
        bench.wrote();
        for _ in 0..20 {
            bench.pass_after(5).await;
            assert!(held(&bench).await);
        }
        assert_eq!(bench.limits(), [""; 0]);
    });
}

/// One decision goes by one read of the charger; what changes meanwhile is the next one's.
#[test]
fn a_charger_that_leaves_during_a_write_is_followed_by_another() {
    run(async {
        let bench = Bench::new().saved(performance()).started().await;
        bench.after(3.0).await;
        bench.wrote();
        let path = bench.root.0.join(ONLINE);
        bench.state().hook = Some(Box::new(move |what| {
            if what.starts_with("busctl") {
                std::fs::write(&path, "0").unwrap();
            }
        }));
        bench.call("reapply", json!([])).await;
        assert_eq!(bench.limits(), ["30/43/45"]);
        bench.after(1.25).await;
        assert_eq!(bench.limits()[0], "30/35/40");
        bench.unload().await;
    });
}

#[test]
fn a_change_seen_during_another_write_still_gets_its_own() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        let control = &bench.tdp.control;
        let now = control.now(&bench.op).await.unwrap();
        let state = control.saved.settings().unwrap();
        let plan = Plan::of(&state, &Object::new(), &now);
        bench.charger(false);
        control.note(&bench.op, false);
        let applied = control.apply_and_keep(&bench.op, state, &plan, &now, None);
        assert!(applied.await.unwrap().success);
        assert_eq!(bench.limits(), ["30/43/45"]);
        bench.state().readback = false;
        bench.pass().await;
        assert_eq!(bench.limits(), ["30/35/40"]);
    });
}

#[test]
fn a_write_during_the_looks_is_the_one_they_keep() {
    run(async {
        let bench = Bench::new().saved(performance());
        bench.state().readback = false;
        let bench = bench.started().await;
        bench.after(3.0).await;
        bench.charger(false);
        bench.after(2.0).await;
        bench.wrote();
        bench
            .call("apply_tdp", new("", [10, 15, 20], "silent"))
            .await;
        bench.after(14.0).await;
        let wrote = bench.limits();
        assert!(
            wrote.len() >= 3 && wrote.iter().all(|w| w == "10/15/20"),
            "{wrote:?}"
        );
        bench.unload().await;
    });
}

#[test]
fn the_panels_values_are_sent_while_it_is_open_and_as_old_as_their_read() {
    run(async {
        let bench = Bench::new().saved(performance()).started().await;
        bench.after(6.0).await;
        assert_eq!(bench.sent("tdp_info"), [json!(null); 0]);
        bench.call("set_panel_active", json!([true])).await;
        if cfg!(unix) {
            let rapl = "sys/class/powercap/intel-rapl:0";
            bench.root.write(&format!("{rapl}/name"), "package-0\n");
            bench.root.write(&format!("{rapl}/energy_uj"), "1000\n");
        }
        bench.after(2.25).await;
        let values = json!({"spl_limit": 30.0, "fppt_limit": 45.0, "sppt_limit": 43.0, "source": "ryzenadj"});
        let sent = bench.sent("tdp_info");
        assert_eq!(sent[0], json!({"ok": true, "values": values}));
        bench.state().infos = 0;
        bench.after(40.0).await;
        let infos = bench.state().infos;
        assert!(infos <= 14, "{infos}");
        let mut oldest = 0.0f64;
        for _ in 0..12 {
            bench.after(0.5).await;
            let info = bench.call("get_tdp_info", json!([])).await;
            assert_eq!(info["values"]["spl_limit"], 30.0, "{info}");
            oldest = oldest.max(info["sample_age_seconds"].as_f64().unwrap());
        }
        // 1.5.0 counted from the last look at its copy, so never more than 2 s
        assert!((2.5..5.5).contains(&oldest), "{oldest}");
        bench.after(90.0).await;
        let sent = bench.sent("tdp_info").len();
        bench.after(10.0).await;
        assert_eq!(bench.sent("tdp_info").len(), sent, "its lease is over");
        let info = bench.call("get_tdp_info", json!([])).await;
        assert_eq!(info["values"], json!({}));
        assert!(info["sample_age_seconds"].as_f64().unwrap() > 6.0);
        bench.unload().await;
    });
}

#[test]
fn the_fan_hears_the_preset_that_runs() {
    run(async {
        let mut profile = game_with_ac();
        profile["preset"] = json!("silent");
        profile["ac_preset"] = json!("performance");
        let mut settings = global();
        settings["active_preset"] = json!("balanced");
        let saved = json!({"settings": settings, "game_profiles": {"7": profile}});
        let bench = Bench::new().saved(saved).ready().await;
        assert_eq!(bench.preset().as_deref(), Some("balanced"));
        bench.play("7");
        bench.pass_after(5).await;
        assert_eq!(bench.preset().as_deref(), Some("performance"));
        bench.charger(false);
        bench.pass_after(5).await;
        assert_eq!(bench.preset().as_deref(), Some("silent"));
        let odd = new("7", [9, 9, 9], "max");
        bench.call("apply_tdp", odd).await;
        assert_eq!(bench.preset(), None, "not one of the fan's");
    });
}

#[test]
fn what_1_2_saved_is_taken_over_once() {
    let old = json!({
        "tdp": {"spl": 30, "sppt": 32, "fppt": 35},
        "tdp_preset": "Performance",
        "cpu_boost": false,
        "game_profiles": {
            "100": {"spl": 8, "sppt": 10, "fppt": 12, "preset": "Low power"},
            "200": {"spl": 5, "sppt": 8, "fppt": 10, "preset": "Minimum"},
            "300": {"spl": 32, "sppt": 35, "fppt": 37, "preset": "Max"},
            "bad id!": {"spl": 15, "sppt": 18, "fppt": 25, "preset": "Balanced"},
            "400": "corrupt",
        },
        "controller": {"brightness": 40},
    });
    let start = async |bench: &Bench| {
        bench.env.saved.load();
        bench.start().await.unwrap();
        bench.unload().await;
    };
    run(async {
        let bench = Bench::new().fresh();
        bench.root.write("settings/settings.json", old.to_string());
        start(&bench).await;
        let file = bench.file();
        assert_eq!(mw(&file["settings"], ""), [30, 43, 45]);
        assert_eq!(file["settings"]["active_preset"], "performance");
        assert_eq!(file["settings"]["cpu_boost_enabled"], false);
        let profiles = file["game_profiles"].as_object().unwrap();
        let read = profiles
            .iter()
            .map(|(id, p)| (&**id, mw(p, ""), p["preset"].as_str().unwrap()));
        let expected = [
            ("100", [10, 15, 20], "silent"),
            ("200", [5, 8, 10], "custom"),
            ("300", [30, 35, 37], "custom"),
        ];
        assert_eq!(Vec::from_iter(read), expected);
        // 1.2.x may have written CPU Boost
        assert_eq!(
            file["baseline"],
            json!({"pending": true, "after_boot": "boot-1"})
        );
        let rest: Value = serde_json::from_str(&bench.root.read("settings/settings.json")).unwrap();
        assert_eq!(rest, json!({"controller": {"brightness": 40}}));
    });
    run(async {
        // only other settings: from 1.2.x, which set its limits all the same, or of a new installation
        let other = json!({"controller": {"brightness": 40}}).to_string();
        for (settings, first, on) in [
            (&*other, true, true),
            (&other, false, false),
            ("{}", true, false),
        ] {
            let case = format!("{settings} {first}");
            let bench = match first {
                true => Bench::new().fresh(),
                false => Bench::new().saved(json!({"baseline": {"pending": true}})),
            };
            bench.root.write("settings/settings.json", settings);
            start(&bench).await;
            let state = bench.call("get_settings", json!([])).await;
            assert_eq!(state["enabled"], on, "{case}");
            assert_eq!(mw(&state, ""), [15, 25, 30], "{case}");
        }
    });
    run(async {
        let bench = Bench::new().with(json!({}));
        bench.root.write("settings/settings.json", old.to_string());
        start(&bench).await;
        assert_eq!(
            mw(&bench.file()["settings"], ""),
            [25, 28, 35],
            "it has its own"
        );
    });
    run(async {
        // damaged, and what can be read of its copy is not taken for the user's choice
        let bench = Bench::new().fresh();
        bench
            .root
            .write("settings/settings.json", &old.to_string()[..40]);
        start(&bench).await;
        assert_eq!(bench.file(), json!({"baseline": {"pending": true}}));
    });
}

#[test]
fn lost_settings_stop_the_module_and_are_not_written_over() {
    run(async {
        let bench = Bench::new();
        bench.root.write(FILE, "{\"settings\": ");
        let error = bench.start().await.unwrap_err();
        assert!(error.is_refusal());
        let text = "TDP settings recovery failed; saved power controls were left untouched. ";
        assert!(error.message().starts_with(text), "{error}");
        let ready = bench.call("is_ready", json!([])).await;
        let expected = json!({"ready": false, "error": error.message(), "settings_lost": true});
        assert_eq!(ready, expected);
        assert!(
            bench
                .refusal("get_settings", json!([]))
                .await
                .starts_with(text)
        );
        assert!(bench.uninstall().await.is_err());
        assert_eq!(bench.wrote(), [""; 0]);
    });
}

/// The CPU controls can still hold what the lost settings had put there: that is never taken for the system's own.
#[test]
fn lost_settings_can_be_given_up_and_the_system_is_read_after_a_boot_only() {
    run(async {
        let bench = Bench::new();
        bench.root.write("proc/sys/kernel/random/boot_id", "one\n");
        bench.root.write(FILE, "{\"settings\": ");
        assert!(bench.start().await.is_err());
        let reset = async || {
            let (op, _) = crate::core::testing::op(&bench.env, Name::Tdp, Kind::Work);
            bench.tdp.reset_settings(op).await
        };
        reset().await.unwrap();
        let marker = json!({"baseline": {"pending": true, "after_boot": "one"}});
        assert_eq!(bench.file(), marker);
        bench.start().await.unwrap();
        let ready = bench.call("is_ready", json!([])).await;
        let expected = json!({"ready": true, "error": "", "settings_lost": false});
        assert_eq!(ready, expected);
        let settings = bench.call("get_settings", json!([])).await;
        assert_eq!(settings["spl"], 15000);
        assert_eq!(settings["enabled"], false, "as after an installation");
        assert_eq!(bench.wrote(), [""; 0]);
        let error = reset().await.unwrap_err();
        assert_eq!(error.message(), crate::core::NOTHING_LOST);
    });
}

#[test]
fn a_target_whose_active_save_failed_is_saved_by_a_later_pass() {
    run(async {
        let saved =
            json!({"settings": global(), "game_profiles": {"7": game(json!(true), json!("204"))}});
        let bench = Bench::new().saved(saved).ready().await;
        assert_eq!(bench.limits(), [""; 0]);
        bench.play("7");
        bench.disk_full(true);
        let failed = bench.tdp.control.pass(&bench.op).await;
        assert!(failed.is_err(), "the settings could not be saved");
        assert_eq!(
            bench.limits(),
            ["15/18/25"],
            "the target reached the hardware"
        );
        assert_eq!(bench.state().smu, [15.0, 18.0, 25.0]);
        bench.disk_full(false);
        assert_eq!(mw(&bench.file()["settings"], "active_"), [25, 28, 35]);
        bench.pass_after(5).await;
        let running = &bench.call("get_settings", json!([])).await["running"];
        let expected = json!({"spl": 15, "sppt": 18, "fppt": 25, "preset": "custom", "game": true, "held": true});
        assert_eq!(running, &expected);
        assert_eq!(mw(&bench.file()["settings"], "active_"), [15, 18, 25]);
    });
}

#[test]
fn settings_without_profiles_are_no_fresh_install_for_1_2() {
    let old = json!({
        "tdp": {"spl": 30, "sppt": 32, "fppt": 35},
        "tdp_preset": "Performance",
        "cpu_boost": false,
    });
    run(async {
        let bench = Bench::new().saved(json!({"settings": global()}));
        bench.root.write("settings/settings.json", old.to_string());
        bench.env.saved.load();
        bench.start().await.unwrap();
        bench.unload().await;
        let file = bench.file();
        assert_eq!(mw(&file["settings"], ""), [25, 28, 35]);
        assert_eq!(file["settings"]["epp"], "77");
        assert!(file["game_profiles"].is_null(), "{file}");
        assert_eq!(
            file["baseline"],
            json!({"pending": true, "after_boot": "boot-1"})
        );
        let rest: Value = serde_json::from_str(&bench.root.read("settings/settings.json")).unwrap();
        assert_eq!(rest, old, "1.2 keys are left where they were");
    });
    run(async {
        let bench = Bench::new().saved(json!({"settings": global()}));
        bench.env.saved.load();
        bench.start().await.unwrap();
        bench.unload().await;
        assert_eq!(
            bench.file()["baseline"],
            json!({"pending": true, "after_boot": "boot-1"})
        );
    });
}

#[test]
fn a_pending_baseline_waits_out_the_boot_it_names() {
    run(async {
        let baseline = json!({"pending": true, "after_boot": "boot-1"});
        let saved = json!({"settings": global(), "game_profiles": {}, "baseline": baseline});
        let bench = Bench::new().saved(saved).ready().await;
        assert_eq!(bench.file()["baseline"], baseline);
        bench.hardware("0", "77");
        bench.wrote();
        bench
            .call("set_epp", json!(["power", "", false, null, false]))
            .await;
        assert_eq!(bench.cpu(), "0 power");
        assert_eq!(bench.file()["baseline"], baseline);
    });
}

#[test]
fn a_new_target_after_a_settled_drift_is_written_again() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        let machine = bench.machine.clone();
        let stuck = 40.0;
        bench.state().smu[1] = stuck;
        bench.state().hook = Some(Box::new(move |what| {
            if what.ends_with("--info") {
                machine.state().smu[1] = stuck;
            }
        }));
        for _ in 0..8 {
            bench.pass_after(5).await;
        }
        assert_eq!(bench.limits(), ["30/43/45"; 3]);
        bench.wrote();
        bench.pass_after(5).await;
        assert_eq!(bench.limits(), [""; 0], "given up for the same target");
        bench
            .call("apply_tdp", new("", [30, 38, 45], "custom"))
            .await;
        assert_eq!(bench.limits(), ["30/38/45"]);
        bench.pass_after(5).await;
        assert_eq!(bench.limits(), ["30/38/45"], "a new target is tried again");
    });
}

/// What another version keeps in the file outlives a change made in this one.
#[test]
fn a_change_keeps_the_keys_this_version_does_not_know() {
    run(async {
        let mut settings = global();
        settings["later"] = json!(1);
        let bench = Bench::new().saved(json!({
            "settings": settings,
            "game_profiles": {"7": {"spl": 15000, "sppt": 18000, "fppt": 25000, "preset": "custom", "later": [2]}},
            "later": {"kept": 3},
        }));
        let bench = bench.ready().await;
        bench
            .call("set_cpu_boost", json!([true, "", false, null, false]))
            .await;
        let ac = json!(["7", 25_000, 28_000, 35_000, true, "custom", true]);
        bench.call("set_game_ac_profile", ac).await;
        let file = bench.file();
        assert_eq!(file["settings"]["cpu_boost_enabled"], true);
        assert_eq!(file["game_profiles"]["7"]["ac_spl"], 25_000);
        assert_eq!(file["later"], json!({"kept": 3}));
        assert_eq!(file["settings"]["later"], 1);
        assert_eq!(file["game_profiles"]["7"]["later"], json!([2]));
    });
}

#[test]
fn partly_saved_1_2_settings_are_taken_over() {
    run(async {
        // only the global limits and their preset
        let old = json!({
            "tdp": {"spl": 30, "sppt": 32, "fppt": 35},
            "tdp_preset": "Performance",
        });
        let bench = Bench::new().fresh();
        bench.root.write("settings/settings.json", old.to_string());
        bench.env.saved.load();
        bench.start().await.unwrap();
        bench.unload().await;
        let file = bench.file();
        assert_eq!(mw(&file["settings"], ""), [30, 43, 45]);
        assert_eq!(file["settings"]["active_preset"], "performance");
        let rest: Value = serde_json::from_str(&bench.root.read("settings/settings.json")).unwrap();
        assert_eq!(rest, json!({}), "the old keys are taken away");
    });
    run(async {
        // only the CPU Boost choice
        let old = json!({"cpu_boost": false});
        let bench = Bench::new().fresh();
        bench.root.write("settings/settings.json", old.to_string());
        bench.env.saved.load();
        bench.start().await.unwrap();
        bench.unload().await;
        let file = bench.file();
        assert_eq!(file["settings"]["cpu_boost_enabled"], false);
        assert_eq!(mw(&file["settings"], ""), [15, 25, 30]);
        assert_eq!(file["settings"]["enabled"], true, "1.2 was on");
        let rest: Value = serde_json::from_str(&bench.root.read("settings/settings.json")).unwrap();
        assert_eq!(rest, json!({}), "the old keys are taken away");
    });
    run(async {
        // only the game profiles
        let old = json!({
            "game_profiles": {"100": {"spl": 8, "sppt": 10, "fppt": 12, "preset": "Low power"}},
        });
        let bench = Bench::new().fresh();
        bench.root.write("settings/settings.json", old.to_string());
        bench.env.saved.load();
        bench.start().await.unwrap();
        bench.unload().await;
        let file = bench.file();
        let profile = &file["game_profiles"]["100"];
        assert_eq!(mw(profile, ""), [10, 15, 20]);
        assert_eq!(profile["preset"], "silent");
        assert_eq!(file["settings"]["enabled"], true, "1.2 was on");
        let rest: Value = serde_json::from_str(&bench.root.read("settings/settings.json")).unwrap();
        assert_eq!(rest, json!({}), "the old keys are taken away");
    });
}

/// Without a readable boot id on either side the baseline stays pending: never take what may be our own values.
#[test]
fn a_pending_baseline_with_an_unreadable_or_empty_boot_id_is_left_pending() {
    let baseline = json!({"pending": true, "after_boot": "boot-1"});
    run(async {
        let pending = baseline.clone();
        let bench = Bench::new()
            .saved(json!({"settings": global(), "game_profiles": {}, "baseline": baseline}))
            .ready()
            .await;
        std::fs::remove_file(bench.root.0.join("proc/sys/kernel/random/boot_id")).unwrap();
        bench.hardware("0", "77");
        bench.wrote();
        let answer = bench
            .call("set_epp", json!(["power", "", false, null, false]))
            .await;
        assert_eq!(bench.cpu(), "0 power");
        assert_eq!(answer["profile"]["epp"], "power");
        assert_eq!(bench.file()["baseline"], pending);
        bench.unload().await;
    });
    run(async {
        let empty = json!({"pending": true, "after_boot": ""});
        let saved = json!({"settings": global(), "game_profiles": {}, "baseline": empty});
        let bench = Bench::new().saved(saved).ready().await;
        assert_eq!(bench.file()["baseline"], empty);
        bench.hardware("0", "77");
        bench.wrote();
        let answer = bench
            .call("set_epp", json!(["power", "", false, null, false]))
            .await;
        assert_eq!(bench.cpu(), "0 power");
        assert_eq!(answer["profile"]["epp"], "power");
        assert_eq!(bench.file()["baseline"], empty);
        bench.unload().await;
    });
}

/// A write that failed says nothing about what the SMU keeps.
#[test]
fn a_drift_whose_writes_failed_is_brought_back_once_they_work() {
    run(async {
        let bench = Bench::new().saved(performance()).ready().await;
        bench.state().smu[0] = 20.0;
        bench.state().services = Some((0, 0, "active")); // PowerStation came and lowered it
        for _ in 0..30 {
            bench.pass_after(5).await;
        }
        assert_eq!(bench.limits(), [""; 0]);
        bench.state().services = Some((1, 0, "inactive"));
        for _ in 0..13 {
            bench.pass_after(5).await;
        }
        assert_eq!(bench.limits(), ["30/43/45"]);
        assert_eq!(bench.state().smu[0], 30.0);
    });
}

/// Without a readback nothing else notices that the firmware's own limits stayed.
#[test]
fn the_last_look_after_a_charger_change_is_made_again_when_it_failed() {
    run(async {
        let bench = Bench::new().saved(performance());
        bench.state().readback = false;
        let bench = bench.started().await;
        bench.after(3.0).await;
        bench.charger(false);
        bench.after(8.0).await;
        bench.state().smu[0] = 28.0;
        bench.state().code = Some(1);
        bench.after(5.0).await;
        bench.wrote();
        bench.state().code = Some(0);
        bench.after(10.0).await;
        assert_eq!(bench.limits(), ["30/35/40"]);
        bench.after(60.0).await;
        assert_eq!(bench.limits(), [""; 0]);
        bench.unload().await;
    });
}

#[test]
fn a_write_that_works_ends_the_wait_after_the_failed_ones() {
    run(async {
        let bench = Bench::new().saved(performance()).started().await;
        bench.after(3.0).await;
        bench.state().code = Some(1);
        bench.charger(false);
        bench.after(11.0).await; // three passes failed: the next is due in a minute
        bench.state().code = Some(0);
        bench.after(1.5).await; // the last look
        assert_eq!(bench.state().smu, [30.0, 35.0, 40.0]);
        bench.state().smu[0] = 20.0;
        bench.after(10.0).await;
        assert_eq!(bench.state().smu[0], 30.0);
        bench.unload().await;
    });
}

/// A new installation leaves the console alone. Everything 1.5.0 saved, also only a game's profile, was with TDP on.
#[test]
fn tdp_starts_off_only_where_nothing_was_saved() {
    run(async {
        let bench = Bench::new().fresh().ready().await;
        assert_eq!(bench.wrote(), [""; 0]);
        let state = bench.call("get_settings", json!([])).await;
        assert_eq!(state["enabled"], false);
        bench.play("7");
        bench.pass_after(5).await;
        assert_eq!(bench.state().smu, [15.0, 25.0, 30.0]);
        assert_eq!(bench.wrote(), [""; 0]);
        // a choice for the CPU does not turn it on
        bench
            .call("set_epp", json!(["power", "", false, null, false]))
            .await;
        assert_eq!(bench.file()["settings"]["enabled"], false);
        bench.play("");
        bench.call("set_plugin_enabled", json!([true])).await;
        assert_eq!(bench.limits(), ["15/25/30"]);

        let profile = json!({"7": limits("", [10, 15, 20], json!({"preset": "silent"}))});
        let balanced = limits("", [15, 25, 30], json!({"active_preset": "balanced"}));
        for file in [
            json!({"settings": {}}),
            json!({"settings": balanced}),
            json!({"game_profiles": profile}),
            json!({"inactive_game_profiles": profile}),
        ] {
            let bench = Bench::new().saved(file.clone());
            bench.state().smu = [9.0, 9.0, 9.0];
            let bench = bench.ready().await;
            let state = bench.call("get_settings", json!([])).await;
            assert_eq!(state["enabled"], true, "{file}");
            assert_eq!(bench.state().smu, [15.0, 25.0, 30.0], "{file}");
        }
        let off = json!({"settings": {"enabled": false}, "game_profiles": profile});
        let bench = Bench::new().saved(off).ready().await;
        assert_eq!(
            bench.call("get_settings", json!([])).await["enabled"],
            false
        );
    });
}
