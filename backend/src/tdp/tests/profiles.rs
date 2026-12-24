// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Game profiles: what runs for which game and power source, and which edits are allowed when.

use super::*;

/// The arguments of set_cpu_boost and set_epp for a game that has to be in front.
fn of(app: &str, value: impl Into<Value>, ac: bool) -> Value {
    json!([value.into(), app, ac, app, false])
}

/// The arguments of set_game_ac_profile.
fn ac(app: &str, watts: [i64; 3], separate: bool) -> Value {
    let [spl, sppt, fppt] = watts.map(|watts| watts * 1000);
    json!([app, spl, sppt, fppt, separate, "", false])
}

/// Playing game 7 with these profiles, on battery or the charger.
async fn playing(profiles: Value, charger: bool) -> Bench {
    let bench = Bench::new().with(profiles);
    bench.charger(charger);
    bench.play("7");
    bench.ready().await
}

#[test]
fn a_game_its_end_and_another_game_bring_their_limits_and_cpu_choices() {
    run(async {
        // the same limits: the CPU choices alone differ
        let profiles = json!({
            "7": game(json!(true), json!("204")),
            "8": game(json!(false), json!("26")),
        });
        let bench = playing(profiles, true).await;
        assert_eq!(
            (bench.cpu().as_str(), bench.state().smu),
            ("1 204", [15.0, 18.0, 25.0])
        );
        for (app, cpu, written) in [
            ("8", "0 26", "15/18/25"),
            ("", "0 77", "25/28/35"),
            ("9", "0 77", "25/28/35"),
        ] {
            bench.play(app);
            bench.pass_after(5).await;
            assert_eq!(bench.cpu(), cpu, "{app}");
            assert_eq!(bench.limits(), [written], "{app}");
        }
        let records = bench.env.diag.records();
        let reasons = records.iter().filter(|r| r["event"] == "limits_applied");
        let reasons = Vec::from_iter(reasons.map(|r| r["context"]["reason"].as_str().unwrap()));
        assert_eq!(reasons, ["game", "game", "global", "global"]);
    });
}

/// The panel waits for this answer before it shows the game's profile.
#[test]
fn the_game_the_panel_reports_is_applied_with_the_report() {
    run(async {
        let bench = Bench::new().with(json!({"7": game(json!(true), json!("204"))}));
        let bench = bench.ready().await;
        assert_eq!(
            bench.call("set_active_app", json!(["7"])).await,
            json!({"ok": true})
        );
        assert_eq!(bench.limits(), ["15/18/25"]);
        for app in [json!("7"), json!(7)] {
            bench.call("set_active_app", json!([app])).await;
        }
        assert_eq!(bench.limits(), [""; 0], "its heartbeat");
        for none in [json!("0"), json!("7"), json!(""), json!(null)] {
            bench.call("set_active_app", json!([none])).await;
        }
        assert_eq!(bench.limits(), ["25/28/35", "15/18/25", "25/28/35"]);
        bench.play("7");
        bench.pass_after(11).await;
        assert_eq!(bench.limits(), [""; 0], "the report holds");
        bench.pass_after(2).await;
        assert_eq!(bench.limits(), ["15/18/25"], "then the processes tell");
    });
}

#[test]
fn an_edit_of_a_game_makes_its_profile_and_leaves_global_alone() {
    run(async {
        let bench = playing(json!({}), true).await;
        bench.call("set_cpu_boost", of("7", true, false)).await;
        bench.call("set_epp", of("7", "204", false)).await;
        assert_eq!(bench.cpu(), "1 204");
        let file = bench.file();
        assert_eq!(file["settings"]["cpu_boost_enabled"], false);
        assert_eq!(file["settings"]["epp"], "77");
        let profile = bench.profile("7");
        assert_eq!(mw(&profile, ""), [25, 28, 35], "Global's");
        assert_eq!(
            (&profile["cpu_boost_enabled"], &profile["epp"]),
            (&json!(true), &json!("204"))
        );
        bench
            .call("apply_tdp", new("7", [15, 18, 25], "custom"))
            .await;
        assert_eq!(bench.limits(), ["15/18/25"]);
        let got = bench.call("get_game_profile", json!(["7"])).await;
        let half = limits(
            "",
            [15, 18, 25],
            json!({"cpu_boost_enabled": true, "epp": "204"}),
        );
        let (mut battery, mut charger) = (half.clone(), half);
        battery["preset"] = json!("custom");
        charger["ac_preset"] = json!("");
        let expected = json!({
            "exists": true, "active": true, "profile": battery, "ac_separate": false, "ac_profile": charger,
        });
        assert_eq!(got, expected);
    });
}

/// What nobody managed becomes Global's choice, else nothing could be put back when the game ends.
#[test]
fn the_cpu_before_the_first_game_comes_back_after_it() {
    let unmanaged = |profiles: Value| {
        let settings = limits("", [25, 28, 35], json!({}));
        let bench = Bench::new().saved(json!({"settings": settings, "game_profiles": profiles}));
        bench.play("7");
        bench
    };
    run(async {
        let bench = unmanaged(json!({})).ready().await;
        bench.hardware("0", "77");
        bench.call("set_cpu_boost", of("7", true, false)).await;
        bench.call("set_epp", of("7", "204", false)).await;
        let settings = &bench.file()["settings"];
        assert_eq!(
            (&settings["cpu_boost_enabled"], &settings["epp"]),
            (&json!(false), &json!("77"))
        );
        bench.play("");
        bench.pass_after(5).await;
        assert_eq!(bench.cpu(), "0 77");
    });
    run(async {
        // also when the limits' write resets them, and when the save fails
        let bench = unmanaged(json!({})).ready().await;
        bench.hardware("0", "77");
        bench.disk_full(true);
        bench.refusal("apply_tdp", new("7", [15, 18, 25], "")).await;
        assert_eq!(bench.cpu(), "0 77");
        bench.disk_full(false);
        assert!(bench.profile("7").is_null());
        bench.call("apply_tdp", new("7", [15, 18, 25], "")).await;
        assert_eq!(bench.cpu(), "0 77");
        assert_eq!(bench.profile("7")["epp"], "77");
    });
    run(async {
        // an old profile without them gets both with its charger half
        let bench = unmanaged(json!({"7": limits("", [15, 18, 25], json!({}))}))
            .ready()
            .await;
        bench.hardware("0", "77");
        bench
            .call("set_game_ac_profile", ac("7", [25, 28, 35], true))
            .await;
        let profile = bench.profile("7");
        assert_eq!(
            (&profile["ac_cpu_boost_enabled"], &profile["ac_epp"]),
            (&json!(false), &json!("77"))
        );
        assert_eq!(bench.cpu(), "0 77");
        assert_eq!(bench.limits(), ["25/28/35"]);
    });
    run(async {
        // a game's own value runs, so the global one is not known
        let bench = unmanaged(json!({"7": game(json!(true), json!(null))}))
            .ready()
            .await;
        let error = bench.refusal("set_cpu_boost", of("7", false, false)).await;
        let text = "cannot safely read the global CPU baseline; game setting was not saved";
        assert_eq!(error, text);
        assert_eq!(bench.profile("7")["cpu_boost_enabled"], true);
    });
}

#[test]
fn the_charger_half_runs_on_the_charger_only() {
    run(async {
        let bench = playing(json!({"7": game(json!(true), json!("204"))}), false).await;
        bench
            .call("set_game_ac_profile", ac("7", [25, 28, 35], true))
            .await;
        bench.call("set_cpu_boost", of("7", false, true)).await;
        let status = bench.call("set_epp", of("7", "26", true)).await;
        assert_eq!(
            (&status["profile"]["active"], &status["profile"]["epp"]),
            (&json!(false), &json!("26"))
        );
        assert_eq!((bench.cpu().as_str(), bench.limits().len()), ("1 204", 0));
        for (charger, cpu, written) in [(true, "0 26", "25/28/35"), (false, "1 204", "15/18/25")] {
            bench.charger(charger);
            bench.pass_after(5).await;
            assert_eq!(bench.cpu(), cpu);
            assert_eq!(bench.limits(), [written]);
            assert_eq!(bench.state().smu[0], if charger { 25.0 } else { 15.0 });
        }
        bench.charger(true);
        bench.pass_after(5).await;
        bench.wrote();
        // the battery half is edited without a trace in what runs
        bench.call("set_epp", of("7", "153", false)).await;
        assert_eq!(bench.cpu(), "0 26");
        let answer = bench
            .call("apply_tdp", new("7", [20, 22, 25], "custom"))
            .await;
        assert_eq!(
            (&answer["applied"], &answer["saved_only"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(bench.limits(), ["25/28/35"]);
        assert_eq!(mw(&bench.profile("7"), ""), [20, 22, 25]);
        let settings = &bench.file()["settings"];
        assert_eq!(
            [mw(settings, "active_"), mw(settings, "")],
            [[25, 28, 35]; 2]
        );
        // without a half of its own the charger runs the battery's
        bench
            .call("set_game_ac_profile", ac("7", [25, 28, 35], false))
            .await;
        assert_eq!(
            (bench.limits(), bench.cpu()),
            (vec!["20/22/25".to_owned()], "1 153".to_owned())
        );
    });
}

/// A charger half of an old version has no CPU choices: it keeps what it had when the battery half changes.
#[test]
fn an_old_charger_half_keeps_its_cpu_when_the_battery_half_changes() {
    run(async {
        let mut old = game(json!(false), json!("77"));
        old["ac_separate"] = json!(true);
        let old = limits("ac_", [25, 28, 35], old);
        let bench = playing(json!({"7": old}), true).await;
        bench.call("set_cpu_boost", of("7", true, false)).await;
        bench.call("set_epp", of("7", "204", false)).await;
        assert_eq!(bench.cpu(), "0 77");
        let profile = bench.profile("7");
        assert_eq!(
            (&profile["ac_cpu_boost_enabled"], &profile["ac_epp"]),
            (&json!(false), &json!("77"))
        );
        bench.hardware("1", "128");
        bench.call("reapply", json!([])).await;
        assert_eq!(bench.cpu(), "0 77");
        bench.charger(false);
        bench.pass_after(5).await;
        assert_eq!(bench.cpu(), "1 204");
    });
}

#[test]
fn global_changes_wait_while_a_games_profile_runs() {
    run(async {
        let bench = playing(json!({"7": game_with_ac()}), true).await;
        let answer = bench
            .call("apply_tdp", new("", [30, 43, 45], "performance"))
            .await;
        let message = "Global TDP settings saved. They will apply when no game profile is active.";
        let expected =
            json!({"ok": true, "applied": false, "saved_only": true, "message": message});
        assert_eq!(answer, expected);
        assert_eq!(bench.limits(), [""; 0]);
        let file = bench.file();
        assert_eq!(mw(&file["settings"], ""), [30, 43, 45]);
        assert_eq!(mw(&file["settings"], "active_"), [20, 27, 32]);
        assert_eq!(file["settings"]["active_preset"], "performance");

        bench.disk_full(true);
        let answer = bench
            .answer("apply_tdp", new("", [9, 9, 9], ""))
            .await
            .unwrap();
        let error = answer["error"].as_str().unwrap();
        assert!(
            error.starts_with("Could not save global TDP settings: "),
            "{error}"
        );
        assert_eq!(
            (&answer["applied"], &answer["saved_only"]),
            (&json!(false), &json!(false))
        );
        bench.disk_full(false);
        assert_eq!((bench.file(), bench.wrote().len()), (file, 0));

        bench.play("");
        bench.pass_after(5).await;
        assert_eq!(
            (bench.limits(), bench.cpu()),
            (vec!["30/43/45".to_owned()], "0 77".to_owned())
        );
        // a game without a profile runs Global
        bench.play("9");
        bench.pass_after(5).await;
        bench.wrote();
        let answer = bench
            .call("apply_tdp", new("", [10, 15, 20], "silent"))
            .await;
        assert_eq!(
            (&answer["applied"], bench.limits()),
            (&json!(true), vec!["10/15/20".to_owned()])
        );
    });
}

#[test]
fn a_profile_turned_off_is_kept_and_applied_by_nothing() {
    run(async {
        let saved = game_with_ac();
        let bench = playing(json!({"7": saved}), false).await;
        let kept = bench.file()["game_profiles"]["7"].clone();
        bench
            .call("set_game_profile_active", json!(["7", false]))
            .await;
        assert_eq!(
            (bench.limits(), bench.cpu()),
            (vec!["25/28/35".to_owned()], "0 77".to_owned())
        );
        let file = bench.file();
        assert_eq!(file["game_profiles"], json!({}));
        let inactive = file["inactive_game_profiles"]["7"]
            .as_object()
            .unwrap()
            .clone();
        for (key, value) in kept.as_object().unwrap() {
            assert_eq!(&inactive[key], value, "{key}");
        }
        let got = bench.call("get_game_profile", json!(["7"])).await;
        assert_eq!(
            (&got["exists"], &got["active"]),
            (&json!(true), &json!(false))
        );
        assert_eq!(mw(&got["profile"], ""), [15, 18, 25]);
        for charger in [true, false] {
            bench.charger(charger);
            bench.pass_after(5).await;
            bench.play("");
            bench.pass_after(5).await;
            bench.play("7");
            bench.pass_after(5).await;
            assert!(bench.limits().iter().all(|w| w == "25/28/35"));
            assert_eq!(bench.cpu(), "0 77");
        }
        // an edit that raced the switch would make a second profile and lose the tuned one
        let error = bench.refusal("set_epp", of("7", "204", false)).await;
        assert_eq!(
            error,
            "this game's profile is turned off; turn it on to change its CPU settings"
        );
        assert_eq!(bench.file()["game_profiles"], json!({}));

        bench
            .call("set_game_profile_active", json!(["7", true]))
            .await;
        assert_eq!(
            (bench.limits(), bench.cpu()),
            (vec!["15/18/25".to_owned()], "1 204".to_owned())
        );
        let file = bench.file();
        assert_eq!(file["inactive_game_profiles"], json!({}));
        assert_eq!(file["game_profiles"]["7"], Value::Object(inactive));

        bench.call("delete_game_profile", json!(["7"])).await;
        assert_eq!(
            (bench.limits(), bench.cpu()),
            (vec!["25/28/35".to_owned()], "0 77".to_owned())
        );
        assert_eq!(
            bench.call("get_game_profile", json!(["7"])).await["exists"],
            false
        );
        // turned on without one it starts as Global, and one that is not there cannot be turned off
        bench
            .call("set_game_profile_active", json!(["7", true]))
            .await;
        assert_eq!(mw(&bench.profile("7"), ""), [25, 28, 35]);
        assert_eq!(bench.profile("7")["epp"], "77");
        bench
            .call("set_game_profile_active", json!(["8", false]))
            .await;
        assert_eq!(bench.file()["inactive_game_profiles"], json!({}));
    });
}

/// Only a profile that is on can be changed, and its CPU settings work without RyzenAdj too. Its limits follow once
/// something sets them again.
#[test]
fn a_profile_is_turned_on_and_off_where_nothing_sets_limits() {
    for powerstation in [false, true] {
        run(async {
            let saved =
                json!({"settings": global(), "inactive_game_profiles": {"7": game_with_ac()}});
            let bench = Bench::new().saved(saved);
            bench.charger(false);
            bench.play("7");
            let bench = bench.ready().await;
            let helper = bench.helper_folder().join("ryzenadj");
            match powerstation {
                true => bench.state().services = Some((0, 0, "")),
                false => {
                    std::fs::remove_file(&helper).unwrap();
                    bench.refusal("reapply", json!([])).await; // it is noticed
                }
            }
            let caps = bench.call("get_caps", json!([])).await;
            assert_eq!(caps["tdp_available"], false);
            // beside PowerStation only what the user sets is written
            let cpu = |managed: &str| if powerstation { "0 77" } else { managed }.to_owned();
            bench.wrote();

            bench
                .call("set_game_profile_active", json!(["7", true]))
                .await;
            assert_eq!(bench.cpu(), cpu("1 204"));
            let file = bench.file();
            assert_eq!(file["inactive_game_profiles"], json!({}));
            assert_eq!(mw(&file["game_profiles"]["7"], ""), [15, 18, 25]);
            bench.call("set_epp", of("7", "128", false)).await;
            assert_eq!(bench.cpu().split(' ').next_back(), Some("128"));

            bench
                .call("set_game_profile_active", json!(["7", false]))
                .await;
            assert_eq!(bench.file()["game_profiles"], json!({}));
            assert_eq!(bench.file()["inactive_game_profiles"]["7"]["epp"], "128");
            if !powerstation {
                assert_eq!(bench.cpu(), "0 77");
            }
            assert_eq!(bench.limits(), [""; 0]);

            bench
                .call("set_game_profile_active", json!(["7", true]))
                .await;
            std::fs::write(&helper, HELPER).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&helper, PermissionsExt::from_mode(0o755)).unwrap();
            }
            bench.tdp.control.inner().helper = true;
            bench.state().services = Some((1, 0, "inactive\n"));
            bench.pass_after(90).await;
            assert_eq!(bench.limits(), ["15/18/25"]);
        });
    }
}

/// The game goes on with Global: without RyzenAdj its CPU settings at once, beside PowerStation all of it later.
#[test]
fn a_profile_is_deleted_where_nothing_sets_limits() {
    for powerstation in [false, true] {
        run(async {
            let saved = json!({"settings": global(), "game_profiles": {"7": game_with_ac()}});
            let bench = Bench::new().saved(saved);
            bench.charger(false);
            bench.play("7");
            let bench = bench.ready().await;
            assert_eq!(bench.cpu(), "1 204");
            if powerstation {
                bench.state().services = Some((0, 0, ""));
            } else {
                std::fs::remove_file(bench.helper_folder().join("ryzenadj")).unwrap();
                bench.refusal("reapply", json!([])).await; // it is noticed
            }
            bench.wrote();

            bench.call("delete_game_profile", json!(["7"])).await;
            assert_eq!(bench.file()["game_profiles"], json!({}));
            assert_eq!(bench.limits(), [""; 0]);
            if powerstation {
                assert_eq!(bench.cpu(), "1 204");
                bench.state().services = Some((1, 0, "inactive\n"));
                bench.pass_after(90).await;
                assert_eq!(bench.limits(), ["25/28/35"]);
            }
            assert_eq!(bench.cpu(), "0 77");
        });
    }
}

/// CPU Boost and EPP are already as the profile wants them, so nothing was written and nothing was put back.
#[test]
fn a_switch_that_wrote_nothing_is_not_told_as_undone() {
    run(async {
        let same = game(json!(false), json!("77"));
        let saved = json!({"settings": global(), "inactive_game_profiles": {"7": same}});
        let bench = Bench::new().saved(saved);
        bench.play("7");
        let bench = bench.ready().await;
        std::fs::remove_file(bench.helper_folder().join("ryzenadj")).unwrap();
        bench.refusal("reapply", json!([])).await; // it is noticed
        bench.wrote();
        bench.disk_full(true);
        let on = json!(["7", true]);
        let error = bench.refusal("set_game_profile_active", on).await;
        assert!(error.starts_with("TDP operation failed: "), "{error}");
        assert!(!error.contains("; "), "{error}");
        assert_eq!(bench.wrote(), [""; 0]);
        bench.disk_full(false);
    });
}

/// EPP failed after its write and could not be put back; the switch that then cannot be saved undoes it.
#[test]
fn a_failed_cpu_write_is_undone_with_the_switch() {
    run(async {
        let other = game(json!(false), json!("204"));
        let saved = json!({"settings": global(), "inactive_game_profiles": {"7": other}});
        let bench = Bench::new().saved(saved);
        bench.play("7");
        let bench = bench.ready().await;
        std::fs::remove_file(bench.helper_folder().join("ryzenadj")).unwrap();
        bench.refusal("reapply", json!([])).await; // it is noticed
        bench.state().breaks = Some(("epp0=204", "policy0/energy_performance_preference"));
        bench.state().heals = Some(2); // the reads of the write and of its own way back
        bench.disk_full(true);
        let on = json!(["7", true]);
        let error = bench.refusal("set_game_profile_active", on).await;
        assert!(error.ends_with("; previous target restored"), "{error}");
        assert_eq!(bench.cpu(), "0 77");
        bench.disk_full(false);
    });
}

/// Not knowing who sets the limits, or losing RyzenAdj just now, is a failure and changes no profile.
#[test]
fn a_profile_stays_as_it_is_when_the_limits_only_failed() {
    run(async {
        let bench = playing(json!({"7": game_with_ac()}), false).await;
        let before = bench.file();
        let off = json!(["7", false]);
        bench.state().services = Some((1, 1, ""));
        let error = bench.refusal("set_game_profile_active", off.clone()).await;
        assert!(error.starts_with("Could not verify"), "{error}");
        bench.state().services = Some((1, 0, "inactive\n"));
        std::fs::remove_file(bench.helper_folder().join("ryzenadj")).unwrap();
        let error = bench.refusal("set_game_profile_active", off.clone()).await;
        assert_eq!(error, "verified ryzenadj is unavailable");
        assert_eq!(bench.file(), before);
        // without it for good the CPU settings are all there is to undo
        bench.disk_full(true);
        let error = bench.refusal("set_game_profile_active", off).await;
        assert!(error.ends_with("; previous target restored"), "{error}");
        assert_eq!(bench.cpu(), "1 204");
        bench.disk_full(false);
        assert_eq!(bench.file(), before);
    });
}

#[test]
fn a_saved_profile_is_edited_without_the_hardware_and_never_the_running_games() {
    run(async {
        let profiles =
            json!({"1": game(json!(true), json!("204")), "7": game(json!(true), json!("204"))});
        let file = json!({
            "settings": global(), "game_profiles": profiles,
            "inactive_game_profiles": {"3": game(json!(true), json!("204"))},
        });
        let bench = Bench::new().saved(file);
        bench.play("7");
        let bench = bench.ready().await;
        bench.wrote();
        let stored = |app: &str| json!([20_000, 25_000, 30_000, app, "custom", "7", true]);
        let stored_ac = |app: &str| json!([app, 30_000, 35_000, 40_000, true, "performance", true]);
        let answer = bench.call("apply_tdp", stored("1")).await;
        let expected = json!({"ok": true, "applied": false, "saved_only": true, "stored": true});
        assert_eq!(answer, expected);
        bench.call("set_game_ac_profile", stored_ac("1")).await;
        bench
            .call("set_cpu_boost", json!([false, "1", true, "7", true]))
            .await;
        bench
            .call("set_epp", json!(["power", "1", false, "7", true]))
            .await;
        let profile = bench.profile("1");
        assert_eq!(
            [mw(&profile, ""), mw(&profile, "ac_")],
            [[20, 25, 30], [30, 35, 40]]
        );
        let cpu = ["epp", "ac_epp", "ac_cpu_boost_enabled", "ac_preset"].map(|key| &profile[key]);
        assert_eq!(json!(cpu), json!(["power", "204", false, "performance"]));
        assert_eq!(bench.wrote(), [""; 0]);

        let before = bench.file();
        let running = "game is running; change its settings as the running game";
        let unused = "this game has no profile in use";
        for (app, text) in [("7", running), ("3", unused), ("4", unused)] {
            assert_eq!(bench.refusal("apply_tdp", stored(app)).await, text);
            assert_eq!(
                bench.refusal("set_game_ac_profile", stored_ac(app)).await,
                text
            );
            let args = json!(["power", app, false, "7", true]);
            assert_eq!(bench.refusal("set_epp", args).await, text);
        }
        assert_eq!(
            bench.refusal("apply_tdp", stored("")).await,
            "invalid TDP request"
        );
        assert_eq!((bench.file(), bench.wrote().len()), (before, 0));
    });
}

#[test]
fn an_edit_that_no_longer_fits_is_refused_in_this_order() {
    run(async {
        let one = game(json!(true), json!("204"));
        let bench = playing(json!({"1": one, "7": one}), true).await;
        let before = (bench.file(), bench.cpu());
        let tdp = |app: &str, expected: Value, stored: bool| {
            json!([9000, 9000, 9000, app, "", expected, stored])
        };
        for (rpc, args, text) in [
            (
                "apply_tdp",
                tdp("1", json!("1"), false),
                "foreground game changed",
            ),
            (
                "apply_tdp",
                tdp("1", json!("1"), true),
                "foreground game changed",
            ),
            (
                "apply_tdp",
                tdp("", json!(""), false),
                "foreground game changed",
            ),
            (
                "apply_tdp",
                tdp("1", json!(null), false),
                "game is no longer active",
            ),
            (
                "set_game_ac_profile",
                ac("1", [9, 9, 9], true),
                "game is no longer active",
            ),
            (
                "set_cpu_boost",
                json!([true, "1", false, "1", true]),
                "foreground game changed",
            ),
            (
                "set_cpu_boost",
                json!([true, "1", false, null, false]),
                "game is no longer active",
            ),
            (
                "set_epp",
                json!(["power", "", false, "7", true]),
                "invalid CPU profile context",
            ),
            (
                "set_epp",
                json!(["power", "", true, null, false]),
                "invalid CPU profile context",
            ),
            (
                "set_epp",
                json!(["power", "1", true, "7", true]),
                "separate AC profile is disabled",
            ),
            (
                "set_epp",
                of("7", "999", false),
                "invalid or unsupported EPP value",
            ),
            (
                "set_epp",
                of("7", 77, false),
                "invalid or unsupported EPP value",
            ),
            (
                "set_epp",
                of("7", "custom", false),
                "invalid or unsupported EPP value",
            ),
            (
                "set_cpu_boost",
                of("7", 1, false),
                "invalid CPU Boost value",
            ),
            (
                "set_game_profile_active",
                json!(["../x", false]),
                "invalid profile request",
            ),
            (
                "set_game_profile_active",
                json!(["7", 1]),
                "invalid profile request",
            ),
        ] {
            assert_eq!(bench.refusal(rpc, args).await, text, "{rpc}");
        }
        assert_eq!(
            (bench.file(), bench.cpu(), bench.wrote().len()),
            (before.0, before.1, 0)
        );
        bench.call("set_plugin_enabled", json!([false])).await;
        for (rpc, args, text) in [
            ("apply_tdp", tdp("1", json!("1"), false), "plugin disabled"),
            (
                "set_epp",
                json!(["power", "1", false, "1", false]),
                "foreground game changed",
            ),
            ("set_epp", of("7", "power", false), "plugin disabled"),
            (
                "set_game_ac_profile",
                ac("7", [9, 9, 9], true),
                "plugin disabled",
            ),
        ] {
            assert_eq!(bench.refusal(rpc, args).await, text, "{rpc}");
        }
    });
}

#[test]
fn no_more_than_512_profiles_are_made_and_none_is_lost() {
    run(async {
        let one = game(json!(true), json!("204"));
        let many = (1..=514).map(|n| (n.to_string(), one.clone()));
        let file = json!({
            "settings": global(), "game_profiles": Value::Object(many.collect()),
            "inactive_game_profiles": {"900": one},
        });
        let bench = Bench::new().saved(file).ready().await;
        bench
            .call(
                "apply_tdp",
                json!([20_000, 22_000, 25_000, "1", "", "", true]),
            )
            .await;
        let count = |key: &str| bench.file()[key].as_object().unwrap().len();
        assert_eq!(
            (count("game_profiles"), count("inactive_game_profiles")),
            (514, 1)
        );
        bench.play("2000");
        let text = "TDP operation failed: maximum number of game profiles reached";
        for (rpc, args) in [
            ("set_game_profile_active", json!(["2000", true])),
            ("apply_tdp", new("2000", [9, 9, 9], "")),
            ("set_game_ac_profile", ac("2000", [9, 9, 9], true)),
        ] {
            assert_eq!(bench.refusal(rpc, args).await, text);
        }
        // one that comes back is no new one
        bench
            .call("set_game_profile_active", json!(["900", true]))
            .await;
        assert_eq!(
            (count("game_profiles"), count("inactive_game_profiles")),
            (515, 0)
        );
    });
}

/// The limit of 512 profiles counts the active and the inactive ones together.
#[test]
fn the_profile_limit_counts_active_and_inactive_profiles_together() {
    for (on, off, allowed) in [
        (500, 12, false),
        (512, 0, false),
        (100, 6, true),
        (1, 2, true),
    ] {
        run(async {
            let one = game(json!(true), json!("204"));
            let file = json!({
                "settings": global(),
                "game_profiles": Value::Object(
                    (1..=on).map(|n| (format!("a{n}"), one.clone())).collect()
                ),
                "inactive_game_profiles": Value::Object(
                    (1..=off).map(|n| (format!("i{n}"), one.clone())).collect()
                ),
            });
            let bench = Bench::new().saved(file).ready().await;
            bench.play("7");
            match bench.answer("apply_tdp", new("7", [9, 9, 9], "")).await {
                Ok(answer) => {
                    assert!(allowed, "{on}+{off} is at the limit: {answer}");
                    assert_eq!(answer["ok"], true);
                    let profiles = bench.file()["game_profiles"].as_object().unwrap().len();
                    assert_eq!(profiles, on + 1);
                }
                Err(error) => {
                    assert!(!allowed, "{on}+{off} is under the limit: {error}");
                    assert_eq!(
                        error.message(),
                        "TDP operation failed: maximum number of game profiles reached"
                    );
                }
            }
        });
    }
}

/// Another game's profile is not the running one, and a disabled plugin applies nothing.
#[test]
fn editing_another_profile_or_a_disabled_plugin_writes_nothing() {
    run(async {
        let bench = playing(
            json!({
                "7": game(json!(true), json!("204")),
                "8": game(json!(false), json!("26")),
            }),
            true,
        )
        .await;
        bench.wrote();
        bench
            .call("set_game_profile_active", json!(["8", false]))
            .await;
        assert_eq!(
            bench.wrote(),
            [""; 0],
            "another game's profile is not the running one"
        );
    });
    run(async {
        let bench = playing(json!({"7": game(json!(true), json!("204"))}), true).await;
        bench.call("set_plugin_enabled", json!([false])).await;
        bench.wrote();
        bench.call("delete_game_profile", json!(["7"])).await;
        assert_eq!(bench.wrote(), [""; 0], "a disabled plugin applies nothing");
    });
}

#[test]
fn a_read_changes_no_old_profile() {
    run(async {
        let mut old = limits(
            "",
            [15, 18, 25],
            json!({"preset": "Legacy", "ac_separate": true}),
        );
        old = limits("ac_", [30, 32, 35], old);
        old["ac_cpu_boost_enabled"] = json!("false");
        old["ac_epp"] = json!("custom");
        let bench = Bench::new().with(json!({"7": old}));
        bench.play("7");
        let before = bench.file();
        let args = json!(["7", true]);
        let status = bench.call("get_cpu_power_controls", args).await;
        let profile = &status["profile"];
        assert_eq!(
            (&profile["cpu_boost_enabled"], &profile["epp"]),
            (&json!(false), &json!("77"))
        );
        bench.call("get_settings", json!([])).await;
        bench.call("get_game_profile", json!(["7"])).await;
        assert_eq!(bench.file(), before);
        let bench = bench.ready().await;
        assert_eq!(bench.state().smu, [30.0, 32.0, 35.0]);
        assert_eq!(bench.cpu(), "0 77");
        assert_eq!(bench.profile("7"), before["game_profiles"]["7"]);
    });
}

#[test]
fn a_wake_a_start_and_the_looks_bring_the_games_cpu_back() {
    run(async {
        let bench = Bench::new().with(json!({"7": game_with_ac()}));
        bench.play("7");
        let bench = bench.started().await;
        bench.after(2.0).await;
        assert_eq!(
            (bench.cpu().as_str(), bench.state().smu),
            ("0 26", [20.0, 27.0, 32.0])
        );
        bench.hardware("1", "128");
        bench.env.clock.sleep_until(Some(Duration::from_secs(60)));
        bench.after(1.5).await;
        assert_eq!(bench.cpu(), "0 26");
        bench.hardware("1", "128");
        bench.after(2.0).await;
        assert_eq!(bench.cpu(), "0 26", "also when the limits hold");
        bench.unload().await;
    });
}

#[test]
fn a_global_cpu_change_waits_while_a_games_profile_runs() {
    run(async {
        let bench = playing(json!({"7": game(json!(true), json!("204"))}), true).await;
        bench.wrote();
        let answer = bench
            .call("set_epp", json!(["power", "", false, null, false]))
            .await;
        assert_eq!(bench.cpu(), "1 204");
        assert_eq!(answer["profile"]["active"], false);
        assert_eq!(bench.wrote(), [""; 0]);
        assert_eq!(bench.file()["settings"]["epp"], "power");
        let status = bench
            .call("get_cpu_power_controls", json!(["", false]))
            .await;
        assert_eq!(status["profile"]["active"], false);
        assert_eq!(bench.cpu(), "1 204");
    });
}

#[test]
fn a_charger_half_that_stays_off_has_no_frozen_cpu_choices() {
    run(async {
        let bench = playing(json!({"7": game(json!(false), json!("77"))}), true).await;
        bench
            .call("set_game_ac_profile", ac("7", [25, 28, 35], false))
            .await;
        let profile = bench.profile("7");
        assert!(profile.get("ac_epp").is_none(), "{profile}");
        assert!(profile.get("ac_cpu_boost_enabled").is_none(), "{profile}");
        bench.call("set_epp", of("7", "204", false)).await;
        bench
            .call("set_game_ac_profile", ac("7", [25, 28, 35], true))
            .await;
        assert_eq!(bench.profile("7")["ac_epp"], "204");
    });
}

#[test]
fn cpu_reads_still_answer_when_saved_settings_are_damaged() {
    run(async {
        let bench = Bench::new();
        bench.root.write(FILE, "{\"settings\": ");
        let answer = bench
            .answer("get_cpu_power_controls", json!(["7", false]))
            .await
            .unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["error"], "CPU power controls unavailable");
        assert_eq!(answer["profile"]["app_id"], "7");
        assert_eq!(answer["profile"]["active"], false);
        assert_eq!(answer["cpu_boost"]["available"], false);
        assert_eq!(answer["epp"]["available"], false);
    });
}

/// A preset leaves the user's own limits where the panel finds them again: of Global, a game and its charger half.
#[test]
fn own_limits_outlive_a_preset() {
    const SILENT: [i64; 3] = [10, 15, 20];
    let own =
        |half: &Value| ["spl", "sppt", "fppt"].map(|key| half[format!("custom_{key}")].clone());
    let watts = |w: [i64; 3]| w.map(|w| json!(w * 1000));
    let nothing = [Value::Null, Value::Null, Value::Null];
    run(async {
        // as 1.5.0 saved it, once without the name of the preset
        for name in ["custom", ""] {
            let saved = limits("", [12, 14, 18], json!({"active_preset": name}));
            let bench = Bench::new().saved(json!({"settings": saved})).ready().await;
            let state = bench.call("get_settings", json!([])).await;
            assert_eq!(own(&state), nothing);
            for (values, preset) in [(SILENT, "silent"), ([15, 25, 30], "balanced")] {
                bench.call("apply_tdp", new("", values, preset)).await;
            }
            assert_eq!(bench.limits(), ["10/15/20", "15/25/30"]);
            let state = bench.call("get_settings", json!([])).await;
            assert_eq!(own(&state), watts([12, 14, 18]));
        }

        let bench = Bench::new().with(json!({})).ready().await;
        bench.play("7");
        bench
            .call("apply_tdp", new("7", [9, 10, 11], "custom"))
            .await;
        let profile = bench.call("get_game_profile", json!(["7"])).await;
        assert_eq!(own(&profile["profile"]), nothing, "a game has its own");
        // the charger half as "This game + charger" makes it: the same limits, without a name
        for (watts, preset) in [([9, 10, 11], ""), (SILENT, "silent")] {
            let [spl, sppt, fppt] = watts.map(|w| w * 1000);
            let args = json!(["7", spl, sppt, fppt, true, preset, false]);
            bench.call("set_game_ac_profile", args).await;
        }
        let profile = bench.call("get_game_profile", json!(["7"])).await;
        assert_eq!(own(&profile["ac_profile"]), watts([9, 10, 11]));
        bench.call("apply_tdp", new("7", SILENT, "silent")).await;
        for (args, preset) in [([13, 14, 15], "custom"), ([30, 43, 45], "performance")] {
            let [spl, sppt, fppt] = args.map(|w| w * 1000);
            let args = json!(["7", spl, sppt, fppt, true, preset, false]);
            bench.call("set_game_ac_profile", args).await;
        }
        // Global while the game runs
        bench
            .call("apply_tdp", new("", [21, 22, 23], "custom"))
            .await;
        bench.call("apply_tdp", new("", SILENT, "silent")).await;
        let profile = bench.call("get_game_profile", json!(["7"])).await;
        assert_eq!(own(&profile["profile"]), watts([9, 10, 11]));
        assert_eq!(own(&profile["ac_profile"]), watts([13, 14, 15]));
        let state = bench.call("get_settings", json!([])).await;
        assert_eq!(own(&state), watts([21, 22, 23]));
        assert_eq!(mw(&bench.file()["settings"], ""), SILENT);
    });
    run(async {
        // out of range in the file: never outside what the sliders can show
        let saved = json!({"spl": 10000, "sppt": 15000, "fppt": 20000, "active_preset": "silent",
            "custom_spl": 90000, "custom_sppt": 90000, "custom_fppt": 90000});
        let bench = Bench::new().saved(json!({"settings": saved})).ready().await;
        let state = bench.call("get_settings", json!([])).await;
        assert_eq!(own(&state), watts([30, 43, 45]));
    });
}
