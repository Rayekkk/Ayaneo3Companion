// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::core::testing::{Fakes, Scratch, run};

const STEP: Duration = Duration::from_millis(10);

/// A change of `name` as the panel makes it.
async fn change(fakes: &Fakes, name: Name, rpc: &'static str) -> Result<Value, Error> {
    let owner = Owner::Module(name);
    fakes.core.call(owner, Runs::InTurn, rpc, vec![]).await
}

async fn own(fakes: &Fakes, rpc: &'static str) -> Result<Value, Error> {
    fakes
        .core
        .call(Owner::Plugin, Runs::Beside, rpc, vec![])
        .await
}

async fn refusal(fakes: &Fakes, name: Name) -> String {
    let error = change(fakes, name, "set").await.unwrap_err();
    assert!(error.is_refusal());
    error.message().to_owned()
}

fn stages(did: &[String], stage: &str) -> usize {
    did.iter().filter(|line| line.ends_with(stage)).count()
}

#[test]
fn a_change_answers_the_whole_state_unless_the_module_has_its_own() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        assert_eq!(stages(&fakes.did(), ".start"), 6);
        let answer = change(&fakes, Name::Audio, "set").await.unwrap();
        assert_eq!(answer["state"]["device"], "AYANEO 3");
        assert_eq!(answer["state"]["supported"], true);
        assert_eq!(answer["state"]["initializing"], false);
        assert_eq!(answer["state"]["fan_field"], 1);
        let tdp = fakes.module(Name::Tdp);
        tdp.on("set", |_, _| async { Ok(json!({"spl": 15})) });
        let answer = change(&fakes, Name::Tdp, "set").await.unwrap();
        assert_eq!(answer, json!({"ok": true, "state": {"spl": 15}}));
        tdp.on("set", |_, _| async {
            Ok(json!({"ok": false, "error": "No.", "source": "x"}))
        });
        let answer = change(&fakes, Name::Tdp, "set").await.unwrap();
        assert_eq!(answer["source"], "x");
    });
}

#[test]
fn another_console_starts_nothing_and_refuses_every_change() {
    run(async {
        let fakes = Fakes::over(Scratch::of("AYANEO", "AYANEO 2S"));
        fakes.core.start().await;
        assert_eq!(fakes.did(), [""; 0]);
        for name in Name::ALL {
            let text = refusal(&fakes, name).await;
            assert_eq!(text, "This device is not an AYANEO 3");
        }
        let state = own(&fakes, "get_state").await.unwrap()["state"].clone();
        assert_eq!(state["supported"], false);
        assert_eq!(state["initializing"], false);
        assert_eq!(state["device"], "AYANEO 2S");
        fakes.core.uninstall().await;
        assert_eq!(stages(&fakes.did(), ".uninstall"), 0);
    });
}

#[test]
fn a_slow_start_holds_back_only_its_module() {
    run(async {
        let fakes = Fakes::new();
        fakes.module(Name::Tdp).on("start", |op, _| async move {
            op.sleep(Duration::from_secs(60)).await?;
            Ok(Value::Null)
        });
        let core = fakes.core.clone();
        let start = tokio::task::spawn_local(async move { core.start().await });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(change(&fakes, Name::Controller, "set").await.is_ok());
        let text = refusal(&fakes, Name::Tdp).await;
        assert_eq!(text, "Plugin is still starting; try again shortly");
        let state = own(&fakes, "get_state").await.unwrap()["state"].clone();
        assert_eq!(state["initializing"], false, "TDP has a page of its own");
        start.await.unwrap();
        assert!(change(&fakes, Name::Tdp, "set").await.is_ok());
    });
}

#[test]
fn the_state_says_starting_until_the_modules_of_the_settings_had_their_turn() {
    run(async {
        let fakes = Fakes::new();
        assert_eq!(fakes.core.state()["initializing"], true);
        fakes.module(Name::Audio).on("start", |op, _| async move {
            op.sleep(Duration::from_secs(2)).await?;
            Ok(Value::Null)
        });
        let core = fakes.core.clone();
        let start = tokio::task::spawn_local(async move { core.start().await });
        let state = own(&fakes, "get_state").await.unwrap()["state"].clone();
        assert_eq!(state["initializing"], true);
        start.await.unwrap();
        assert_eq!(fakes.core.state()["initializing"], false);
    });
}

#[test]
fn a_module_that_fails_or_panics_leaves_the_others_and_says_why() {
    run(async {
        let fakes = Fakes::new();
        fakes.module(Name::Audio).fails("start", "No speakers.");
        fakes
            .module(Name::Fan)
            .on("start", |_, _| async { panic!("a bug") });
        fakes.core.start().await;
        assert_eq!(refusal(&fakes, Name::Audio).await, "No speakers.");
        assert_eq!(refusal(&fakes, Name::Fan).await, NOT_STARTED);
        assert!(change(&fakes, Name::Display, "set").await.is_ok());
        fakes
            .module(Name::Display)
            .on("set", |_, _| async { panic!("a bug") });
        let error = change(&fakes, Name::Display, "set").await.unwrap_err();
        assert!(!error.is_refusal());
        fakes
            .module(Name::Display)
            .on("set", |_, _| async { Ok(Value::Null) });
        assert!(change(&fakes, Name::Display, "set").await.is_ok());
    });
}

#[test]
fn lost_settings_stop_their_modules_only_until_they_are_reset() {
    run(async {
        let root = Scratch::ayaneo3();
        root.write("settings/settings.json", "\0\0\0");
        let fakes = Fakes::over(root);
        fakes.core.start().await;
        let mut did = fakes.did();
        did.sort();
        assert_eq!(did, ["fan.start", "tdp.start"]);
        assert!(change(&fakes, Name::Tdp, "set").await.is_ok());
        let text = refusal(&fakes, Name::Power).await;
        assert!(text.starts_with("Settings need recovery: "), "{text}");
        let error = fakes.core.state()["settings_error"].clone();
        assert!(error.as_str().unwrap().contains("No usable settings copy"));
        fakes.did();
        fakes.module(Name::Audio).on("start", |op, _| async move {
            op.sleep(STEP / 2).await?;
            Ok(Value::Null)
        });

        let state = own(&fakes, "reset_settings").await.unwrap()["state"].clone();
        assert_eq!(state["settings_error"], "");
        assert_eq!(state["initializing"], true);
        tokio::time::sleep(STEP).await;
        assert_eq!(stages(&fakes.did(), ".start"), 4);
        assert!(change(&fakes, Name::Power, "set").await.is_ok());
        assert_eq!(fakes.root.read("settings/settings.json").trim(), "{}");
        let kept = std::fs::read_dir(fakes.root.0.join("settings")).unwrap();
        let kept = kept.map(|e| e.unwrap().file_name().into_string().unwrap());
        assert!(kept.into_iter().any(|name| name.contains(".corrupt-")));
        let error = own(&fakes, "reset_settings").await.unwrap_err();
        assert!(error.message().contains("nothing to reset"));
    });
}

#[cfg(unix)]
#[test]
fn a_reset_keeps_settings_that_can_be_read_again() {
    use std::os::unix::fs::PermissionsExt;
    if nix::unistd::geteuid().is_root() {
        return; // root reads a file without permissions too
    }
    run(async {
        let root = Scratch::ayaneo3();
        root.write("settings/settings.json", r#"{"charge_bypass": true}"#);
        let file = root.0.join("settings/settings.json");
        let allow = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&file, mode).unwrap();
        };
        allow(0o000);
        let fakes = Fakes::over(root);
        fakes.core.start().await;
        assert_ne!(fakes.core.state()["settings_error"], "");
        allow(0o600);
        let state = own(&fakes, "reset_settings").await.unwrap()["state"].clone();
        assert_eq!(state["settings_error"], "");
        let kept = fakes.root.read("settings/settings.json");
        assert!(kept.contains("charge_bypass"), "{kept}");
        tokio::time::sleep(STEP).await;
        assert!(change(&fakes, Name::Power, "set").await.is_ok());
    });
}

#[test]
fn a_reset_keeps_settings_found_by_the_next_read() {
    run(async {
        let root = Scratch::ayaneo3();
        let original = r#"{"charge_bypass": true}"#;
        root.write("settings/settings.json", original);
        let fakes = Fakes::over(root);
        fakes.core.env.saved.fail_reads(2);
        fakes.core.start().await;
        assert_ne!(fakes.core.state()["settings_error"], "");
        fakes.core.env.saved.fail_reads(1);
        let outcome = own(&fakes, "reset_settings").await;
        assert_eq!(
            fakes.root.read("settings/settings.json"),
            original,
            "a failed re-read changed the file"
        );
        assert!(outcome.is_err());
        assert_ne!(fakes.core.state()["settings_error"], "");
        let state = own(&fakes, "reset_settings").await.unwrap()["state"].clone();
        assert_eq!(state["settings_error"], "");
        assert_eq!(fakes.root.read("settings/settings.json"), original);
        tokio::time::sleep(STEP).await;
        assert!(change(&fakes, Name::Power, "set").await.is_ok());
    });
}

#[test]
fn a_reset_that_cannot_be_saved_changes_nothing() {
    run(async {
        let root = Scratch::ayaneo3();
        root.write("settings/settings.json", "\0\0\0");
        let fakes = Fakes::over(root);
        fakes.core.start().await;
        std::fs::remove_dir_all(fakes.root.0.join("settings")).unwrap();
        fakes.root.write("settings", "not a folder");
        assert!(own(&fakes, "reset_settings").await.is_err());
        assert_ne!(fakes.core.state()["settings_error"], "");
        assert_eq!(stages(&fakes.did(), ".start"), 2);
    });
}

#[test]
fn a_module_with_lost_settings_of_its_own_starts_once_they_are_reset() {
    run(async {
        let fakes = Fakes::new();
        let tdp = fakes.module(Name::Tdp);
        tdp.fails("start", "Lost.");
        fakes.core.start().await;
        assert_eq!(refusal(&fakes, Name::Tdp).await, "Lost.");
        tdp.fails("reset", "Still lost.");
        let error = own(&fakes, "reset_tdp_settings").await.unwrap_err();
        assert_eq!(error.message(), "Still lost.");
        assert_eq!(refusal(&fakes, Name::Tdp).await, "Lost.");
        tdp.on("reset", |_, _| async { Ok(Value::Null) });
        let error = own(&fakes, "reset_tdp_settings").await.unwrap_err();
        assert_eq!(error.message(), "Lost.", "the start failed again");
        tdp.on("start", |_, _| async { Ok(Value::Null) });
        fakes.did();
        let answer = own(&fakes, "reset_tdp_settings").await.unwrap();
        assert_eq!(answer, json!({"ok": true}));
        assert_eq!(fakes.did(), ["tdp.reset", "tdp.start"]);
        assert!(change(&fakes, Name::Tdp, "set").await.is_ok());
        fakes.core.unload().await;
        assert!(own(&fakes, "reset_tdp_settings").await.is_err());
    });
}

#[test]
fn changes_of_a_module_wait_for_each_other_and_reads_do_not() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        let tdp = fakes.module(Name::Tdp);
        tdp.on("slow", |op, _| async move {
            op.sleep(Duration::from_secs(10)).await?;
            Ok(Value::Null)
        });
        let core = fakes.core.clone();
        let owner = Owner::Module(Name::Tdp);
        let slow = tokio::task::spawn_local(async move {
            core.call(owner, Runs::InTurn, "slow", vec![]).await
        });
        tokio::time::sleep(STEP).await;
        let began = Instant::now();
        let read = fakes.core.call(owner, Runs::Beside, "get", vec![]);
        read.await.unwrap();
        change(&fakes, Name::Fan, "set").await.unwrap();
        assert_eq!(began.elapsed(), Duration::ZERO);
        change(&fakes, Name::Tdp, "set").await.unwrap();
        assert!(began.elapsed() >= Duration::from_secs(9));
        slow.await.unwrap().unwrap();
    });
}

#[test]
fn a_change_goes_on_when_its_caller_left() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.module(Name::Power).on("set", |op, _| async move {
            op.sleep(Duration::from_secs(1)).await?;
            op.event("was_done").log();
            Ok(Value::Null)
        });
        let call = change(&fakes, Name::Power, "set");
        assert!(tokio::time::timeout(STEP, call).await.is_err());
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(fakes.core.env.diag.find("was_done").is_some());
    });
}

#[test]
fn looks_run_side_by_side_and_a_failed_one_leaves_the_state() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        for name in [Name::Audio, Name::Display] {
            fakes.module(name).on("look", |op, _| async move {
                op.sleep(Duration::from_secs(1)).await?;
                Err(Error::os(Some(5), "x"))
            });
        }
        fakes.did();
        let began = Instant::now();
        let (one, two) = tokio::join!(own(&fakes, "get_state"), own(&fakes, "get_state"));
        assert_eq!(one.unwrap()["state"]["audio_field"], 1);
        assert!(two.is_ok());
        assert_eq!(began.elapsed(), Duration::from_secs(1));
        assert_eq!(
            stages(&fakes.did(), ".look"),
            6,
            "both calls share one look"
        );
        assert!(fakes.core.env.diag.find("look_failed").is_some());
    });
}

#[test]
fn a_stop_is_told_to_all_first_and_waits_for_a_change_four_seconds_at_most() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.module(Name::Audio).on("set", |op, _| async move {
            let op = op.rollback();
            op.sleep(Duration::from_secs(60)).await?; // a change that does not listen
            Ok(Value::Null)
        });
        fakes
            .module(Name::Controller)
            .on("set", |op, _| async move {
                op.sleep(Duration::from_secs(60)).await?;
                Ok(Value::Null)
            });
        for name in [Name::Audio, Name::Controller] {
            let core = fakes.core.clone();
            tokio::task::spawn_local(async move {
                let owner = Owner::Module(name);
                core.call(owner, Runs::InTurn, "set", vec![]).await
            });
        }
        tokio::time::sleep(STEP).await;
        fakes.did();
        let began = Instant::now();
        fakes.core.unload().await;
        let took = began.elapsed();
        assert!(took >= STOP_LIMIT && took < STOP_LIMIT + Duration::from_secs(1));
        let did = fakes.did();
        assert!(
            did[..6].iter().all(|line| line.ends_with(".closing")),
            "{did:?}"
        );
        assert_eq!(stages(&did, ".unload"), 5);
        let late = fakes.core.env.diag.find("module_stop_timeout").unwrap();
        assert_eq!(late["context"]["modules"], "audio");
        assert_eq!(refusal(&fakes, Name::Fan).await, "Plugin is shutting down");
    });
}

#[test]
fn an_uninstall_unloads_first_and_one_failure_leaves_the_rest() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.module(Name::Power).fails("uninstall", "No.");
        fakes.module(Name::Tdp).fails("unload", "No.");
        fakes.did();
        fakes.core.uninstall().await;
        let did = fakes.did();
        assert_eq!(stages(&did, ".uninstall"), 6);
        for name in Name::ALL {
            let at = |stage: &str| {
                let line = format!("{}.{stage}", name.as_str());
                did.iter().position(|did| *did == line).unwrap()
            };
            assert!(at("unload") < at("uninstall"));
        }
        let failed = fakes.core.env.diag.records();
        let failed = failed
            .iter()
            .filter(|r| r["event"] == "module_stage_failed");
        assert_eq!(failed.count(), 2);
    });
}

#[test]
fn a_stop_during_the_start_starts_no_further_module() {
    run(async {
        let fakes = Fakes::new();
        for name in Name::ALL {
            fakes.module(name).on("start", |op, _| async move {
                op.sleep(Duration::from_secs(60)).await?;
                Ok(Value::Null)
            });
        }
        let core = fakes.core.clone();
        let start = tokio::task::spawn_local(async move { core.start().await });
        tokio::time::sleep(STEP).await;
        let began = Instant::now();
        fakes.core.unload().await;
        start.await.unwrap();
        assert!(began.elapsed() < Duration::from_secs(1));
        assert!(fakes.core.env.diag.find("module_start_failed").is_none());
        assert_eq!(stages(&fakes.did(), ".unload"), 6);
    });
}

#[test]
fn the_version_comes_with_the_users_home() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        let answer = own(&fakes, "get_version").await.unwrap();
        assert_eq!(answer["version"], "2.0.0");
        assert!(answer["home"].as_str().unwrap().ends_with("deck"));
        assert!(answer.get("state").is_none());
    });
}

#[test]
fn the_update_calls_answer_closed_after_a_stop_not_not_implemented() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.core.unload().await;
        for rpc in ["check_for_updates", "perform_update"] {
            let error = own(&fakes, rpc).await.unwrap_err();
            assert_eq!(error.name(), CLOSED, "{rpc}: {error}");
            assert_eq!(error.message(), "Plugin is shutting down", "{rpc}");
        }
    });
}

#[test]
fn a_stop_waits_for_running_calls_a_little_past_the_module_limit_and_says_so() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.module(Name::Audio).on("set", |op, _| async move {
            let op = op.rollback();
            op.sleep(Duration::from_secs(60)).await?;
            Ok(Value::Null)
        });
        let core = fakes.core.clone();
        tokio::task::spawn_local(async move {
            let owner = Owner::Module(Name::Audio);
            core.call(owner, Runs::InTurn, "set", vec![]).await
        });
        tokio::time::sleep(STEP).await;
        let began = Instant::now();
        fakes.core.unload().await;
        let took = began.elapsed();
        assert!(took >= STOP_LIMIT + Duration::from_millis(100), "{took:?}");
        let late = fakes.core.env.diag.find("shutdown_calls_timeout").unwrap();
        assert_eq!(late["level"], "warning");
    });
}

#[test]
fn a_stop_waits_for_a_call_that_ends_just_after_the_module_limit() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.module(Name::Audio).on("set", |_, _| async {
            tokio::time::sleep(Duration::from_millis(4040)).await;
            Ok(Value::Null)
        });
        let core = fakes.core.clone();
        let call = tokio::task::spawn_local(async move {
            let owner = Owner::Module(Name::Audio);
            core.call(owner, Runs::InTurn, "set", vec![]).await
        });
        tokio::time::sleep(STEP).await;
        let began = Instant::now();
        fakes.core.unload().await;
        let took = began.elapsed();
        assert!(took >= STOP_LIMIT + Duration::from_millis(20), "{took:?}");
        assert!(
            fakes.core.env.diag.find("shutdown_calls_timeout").is_none(),
            "the call ended inside the extra 100 ms"
        );
        call.await.unwrap().unwrap();
    });
}

#[test]
fn an_uninstall_gets_its_own_time_after_a_slow_unload() {
    run(async {
        let fakes = Fakes::new();
        fakes.core.start().await;
        fakes.module(Name::Audio).on("set", |_, _| async {
            tokio::time::sleep(Duration::from_millis(4040)).await;
            Ok(Value::Null)
        });
        fakes
            .module(Name::Audio)
            .on("uninstall", |op, _| async move {
                op.sleep(Duration::from_millis(50)).await?;
                Ok(Value::Null)
            });
        let core = fakes.core.clone();
        let call = tokio::task::spawn_local(async move {
            let owner = Owner::Module(Name::Audio);
            core.call(owner, Runs::InTurn, "set", vec![]).await
        });
        tokio::time::sleep(STEP).await;
        fakes.core.unload().await;
        call.await.unwrap().unwrap();
        fakes.did();
        let began = Instant::now();
        fakes.core.uninstall().await;
        let did = fakes.did();
        assert_eq!(stages(&did, ".uninstall"), 6, "{did:?}");
        assert!(
            fakes
                .core
                .env
                .diag
                .find("module_uninstall_timeout")
                .is_none(),
            "{did:?}"
        );
        assert!(began.elapsed() >= Duration::from_millis(50));
    });
}
