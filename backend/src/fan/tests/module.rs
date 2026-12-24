// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The user's choice and its sessions, over a guardian that does what the test says. Waits take no time.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use dk::{Error, Map, Value, json};

use crate::core::programs::ended;
use crate::core::testing::trial::every_trouble;
use crate::core::testing::{Scratch, env, op, run};
use crate::core::work::{Kind, Stop};
use crate::core::{Env, Module, Name, Op, Programs};
use crate::fan::hwmon::{TIMED_OUT, fault, pause, retry};
use crate::fan::policy::{BALANCED, Curve, SILENT, Settings};
use crate::fan::{Fan, Hardware, Watchdog};

const LOST: &str = "Fan watchdog connection lost; recovery is being checked.";

/// What the next sessions do, and what all of them did.
struct World {
    last: Value,
    seen: Value,
    starts: VecDeque<Result<(), Error>>,
    /// Taken by the next look at the guardian: its state from then on.
    ending: Option<Value>,
    configures: VecDeque<Result<(), Error>>,
    closes: VecDeque<Result<(), Error>>,
    timeout: Option<Error>,
    gone: bool,
    /// Sessions so far, and how many of them had both processes killed.
    sessions: usize,
    killed: usize,
    /// The duty of a killed one is still set.
    left: bool,
    /// So many looks and starts find the fan like this.
    trouble: (&'static str, u32),
    /// The next call of a guardian tells here that it runs and waits for an answer.
    held: Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>,
    log: Vec<String>,
}

#[derive(Clone)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn world(&self) -> std::sync::MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    fn log(&self, what: impl Into<String>) {
        self.world().log.push(what.into());
    }

    fn trouble(&self) -> Option<&'static str> {
        let trouble = &mut self.world().trouble;
        trouble.1 = trouble.1.checked_sub(1)?;
        Some(trouble.0)
    }
}

impl Hardware for Fake {
    fn now(&self) -> f64 {
        100.0
    }

    fn last_session(&self) -> Map<String, Value> {
        self.world().last.as_object().cloned().unwrap_or_default()
    }

    fn read_automatic(&self) -> Value {
        self.log("look");
        if let Some(state) = self.trouble() {
            return seen(state, true, "Some reason.");
        }
        let world = self.world();
        match world.left {
            true => seen("external_override", false, ""),
            false => world.seen.clone(),
        }
    }

    fn watchdog(&self) -> Arc<dyn Watchdog> {
        Arc::new(Session {
            world: self.clone(),
            number: AtomicUsize::new(0),
            state: Mutex::default(),
            withdrawn: AtomicBool::new(false),
        })
    }
}

struct Session {
    world: Fake,
    /// From 1 on, once it was started.
    number: AtomicUsize,
    state: Mutex<Map<String, Value>>,
    withdrawn: AtomicBool,
}

impl Session {
    fn set(&self, state: Value) {
        let state = state.as_object().unwrap().clone();
        self.state.lock().unwrap().extend(state);
    }

    fn killed(&self) -> bool {
        (1..=self.world.world().killed).contains(&self.number.load(Ordering::Relaxed))
    }

    fn check(&self) -> Result<(), Error> {
        if self.killed() {
            self.set(
                json!({"kind": "disconnected", "active": false, "automatic": false, "error": LOST}),
            );
        }
        let state = self.snapshot();
        match ["closed", "disconnected"].map(|kind| state.get("kind") == Some(&json!(kind))) {
            [false, false] => Ok(()),
            _ => Err(fault(state["error"].as_str().unwrap_or_default())),
        }
    }
}

impl Watchdog for Session {
    fn start(&self) -> Result<(), Error> {
        self.world.log("start");
        self.set(
            json!({"kind": "ready", "active": false, "automatic": true, "override": null,
            "error": ""}),
        );
        if self.world.trouble().is_some() {
            return Err(fault("Some reason."));
        }
        let mut world = self.world.world();
        world.sessions += 1;
        self.number.store(world.sessions, Ordering::Relaxed);
        world.starts.pop_front().unwrap_or(Ok(()))?;
        world.left = false;
        world.last["automatic"] = json!(true);
        Ok(())
    }

    fn pump(&self) -> Result<(), Error> {
        if let Some(ending) = self.world.world().ending.take() {
            self.set(ending);
        }
        self.check()
    }

    fn configure(&self, enabled: bool, curve: &Curve) -> Result<(), Error> {
        self.world
            .log(format!("configure {enabled} {}", curve[0][1]));
        let held = self.world.world().held.take();
        if let Some((runs, answer)) = held {
            runs.send(()).unwrap();
            let _ = answer.recv();
        }
        self.check()?;
        let result = self.world.world().configures.pop_front();
        result.unwrap_or(Ok(()))?;
        self.world.world().last["automatic"] = json!(!enabled);
        self.set(
            json!({"kind": "configured", "active": enabled, "automatic": !enabled,
            "override": enabled.then_some(curve[0][1]), "rpm": 1790, "sampled_at": 99.0,
            "temperatures": {"k10temp": 45.0, "amdgpu": 44.0}}),
        );
        Ok(())
    }

    fn snapshot(&self) -> Map<String, Value> {
        self.state.lock().unwrap().clone()
    }

    fn connected(&self) -> bool {
        self.check().is_ok()
    }

    fn timeout(&self) -> Option<Error> {
        self.world.world().timeout.take()
    }

    fn withdraw(&self) {
        if !self.withdrawn.swap(true, Ordering::Relaxed) {
            self.world.log("withdraw");
        }
    }

    fn close(&self) -> Result<(), Error> {
        self.world.log("close");
        if self.killed() {
            return Err(fault(LOST));
        }
        let result = self.world.world().closes.pop_front();
        result.unwrap_or(Ok(()))?;
        self.set(json!({"kind": "closed", "active": false, "automatic": true, "override": null}));
        Ok(())
    }

    fn gone(&self) -> bool {
        self.killed() || self.world.world().gone
    }

    fn returncode(&self) -> Option<i32> {
        None
    }
}

/// The module on a console at 45 °C, the firmware with its fan.
struct Test {
    scratch: Scratch,
    env: Env,
    fan: Fan,
    fake: Fake,
    stops: RefCell<Vec<Stop>>,
}

fn seen(state: &str, blocked: bool, reason: &str) -> Value {
    json!({"valid": true, "rpm": 1500, "apu_temperature": 45.0, "automatic": true, "error": "",
        "ownership": {"blocked": blocked, "state": state, "reason": reason}})
}

impl Test {
    fn new() -> Self {
        Self::over(Scratch::ayaneo3())
    }

    fn over(scratch: Scratch) -> Self {
        let env = env(&scratch);
        let fake = Fake(Arc::new(Mutex::new(World {
            last: json!({}),
            seen: seen("firmware_auto", false, ""),
            starts: VecDeque::new(),
            ending: None,
            configures: VecDeque::new(),
            closes: VecDeque::new(),
            timeout: None,
            gone: false,
            sessions: 0,
            killed: 0,
            left: false,
            trouble: ("", 0),
            held: None,
            log: vec![],
        })));
        Self {
            fan: Fan::with(Arc::new(fake.clone())),
            scratch,
            env,
            fake,
            stops: RefCell::default(),
        }
    }

    /// With this much different in the saved settings.
    fn saved_as(change: Value) -> Self {
        let mut state = Settings::default().to_json();
        let change = change.as_object().unwrap().clone();
        state.as_object_mut().unwrap().extend(change);
        let test = Self::new();
        let saved = json!({ "state": state }).to_string();
        test.scratch.write("settings/fan_settings.json", &saved);
        test
    }

    /// After a start with the fan on.
    async fn running() -> Self {
        let test = Self::saved_as(json!({"enabled": true}));
        test.start().await;
        test.wait(1.5).await;
        assert_eq!(test.did(), ["start", "configure true 31"]);
        test
    }

    fn op(&self, kind: Kind) -> Op {
        let (op, stop) = op(&self.env, Name::Fan, kind);
        self.stops.borrow_mut().push(stop);
        op
    }

    async fn start(&self) {
        self.fan.start(self.op(Kind::Start)).await.unwrap();
    }

    /// As the core stops a module.
    async fn close(&self) -> Result<(), Error> {
        self.fan.closing();
        self.stops.borrow().iter().for_each(Stop::request);
        self.fan.unload(self.op(Kind::Cleanup)).await
    }

    async fn unload(&self) {
        self.close().await.unwrap();
    }

    async fn call(&self, rpc: &'static str, args: Value) -> Result<Value, Error> {
        let args = args.as_array().unwrap().clone();
        self.fan.call(self.op(Kind::Work), rpc, args).await
    }

    async fn state(&self) -> Value {
        self.call("fan_get_state", json!([])).await.unwrap()
    }

    async fn enable(&self) -> Result<Value, Error> {
        self.call("fan_set_enabled", json!([true])).await
    }

    async fn disable(&self) -> Result<Value, Error> {
        self.call("fan_set_enabled", json!([false])).await
    }

    async fn wait(&self, seconds: f64) {
        tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
    }

    fn did(&self) -> Vec<String> {
        std::mem::take(&mut self.fake.world().log)
    }

    /// The session ends like this, as the guardian reports it.
    fn end(&self, outcome: &str, error: &str) {
        self.fake.world().ending = Some(
            json!({"kind": "closed", "active": false, "automatic": true, "outcome": outcome, "error": error}),
        );
    }

    /// Guardian and backup are both killed: nothing is proven.
    fn kill(&self) {
        self.fake.world().ending = Some(
            json!({"kind": "disconnected", "active": false, "automatic": false, "error": LOST}),
        );
        self.fake.world().closes.push_back(Err(fault(LOST)));
    }

    fn saved(&self) -> Value {
        let text = self.scratch.read("settings/fan_settings.json");
        serde_json::from_str::<Value>(&text).unwrap()["state"].clone()
    }

    /// Nothing can be saved any more.
    fn fill_disk(&self) {
        let folder = self.env.settings.clone();
        std::fs::rename(&folder, folder.with_extension("old")).unwrap();
        std::fs::write(&folder, "").unwrap();
    }

    fn use_preset(&self, name: Option<&str>) {
        *self.env.power_preset.lock().unwrap() = name.map(str::to_owned);
    }
}

#[track_caller]
fn refused(answer: Result<Value, Error>, text: &str) {
    let error = answer.unwrap_err();
    assert_eq!(error.message(), text);
    assert!(error.is_refusal(), "{error:?}");
}

fn curve(first: i64) -> Value {
    let mut curve = BALANCED;
    for point in &mut curve {
        point[1] = point[1].max(first);
    }
    curve[0][1] = first;
    json!(curve)
}

// ---- the choice and its settings

#[test]
fn a_first_install_is_off_and_shows_everything() {
    run(async {
        let test = Test::new();
        test.start().await;
        let state = test.state().await;
        let keys: Vec<_> = state.as_object().unwrap().keys().cloned().collect();
        let expected = [
            "supported",
            "settings",
            "readings",
            "ownership",
            "needs_curve_review",
            "error",
            "active_curve",
            "telemetry",
            "limits",
            "presets",
            "templates",
        ];
        assert_eq!(keys, expected);
        assert_eq!(state["supported"], true);
        assert_eq!(state["settings"]["enabled"], false);
        assert_eq!(state["settings"]["revision"], 0);
        assert_eq!(state["readings"]["rpm"], 1500);
        assert_eq!(state["ownership"]["state"], "firmware_auto");
        assert_eq!(state["telemetry"], Value::Null);
        assert_eq!(state["error"], "");
        assert_eq!(state["active_curve"], "global");
        let limits = json!({"min_pct": 10, "last_min_pct": 40, "max_pct": 100, "step": 1, "hard_max": 100.0,
            "rpm_at_min": 712.0, "rpm_per_pct": (5540.0 - 712.0) / 90.0});
        let presets = json!(["silent", "balanced", "performance", "custom"]);
        assert_eq!(state["presets"], presets);
        assert_eq!(state["templates"]["silent"], json!(SILENT));
        assert_eq!(state["needs_curve_review"], false);
        assert_eq!(state["limits"], limits);
        assert_eq!(test.did(), ["look", "look"]); // no guardian
    });
}

/// The core starts nothing there, but the panel asks.
#[test]
fn another_console_has_no_fan() {
    run(async {
        let test = Test::over(Scratch::of("AYANEO", "AYANEO 2S"));
        for started in [false, true] {
            if started {
                test.start().await;
            }
            let state = test.state().await;
            assert_eq!(state["supported"], false);
            assert_eq!(state["readings"]["valid"], false);
            let text = "Fan Control unavailable on this platform.";
            assert_eq!(state["readings"]["error"], text);
            assert_eq!(state["ownership"]["blocked"], true);
            assert_eq!(state["ownership"]["reason"], text);
            assert_eq!(state["telemetry"], Value::Null);
        }
        let text = "Fan Control is restricted to AYANEO 3";
        refused(test.enable().await, text);
        assert!(test.did().is_empty()); // the fan is never looked at
    });
}

/// A guardian is not even started when the machine is another one than at the start.
#[test]
fn every_session_asks_for_the_console_first() {
    run(async {
        let test = Test::new();
        test.start().await;
        test.did();
        let product = "sys/class/dmi/id/product_name";
        test.scratch.write(product, "AYANEO 2S");
        let text = "Fan Control is restricted to AYANEO 3";
        refused(test.enable().await, text);
        assert!(!test.did().contains(&"start".to_owned()));
    });
}

#[test]
fn saves_follow_the_revision_and_survive_a_restart() {
    run(async {
        let test = Test::new();
        test.start().await;
        let silent = json!(["silent", curve(40), 0]);
        test.call("fan_save_curve", silent).await.unwrap();
        test.call("fan_save_curve", json!(["global", curve(35), 1]))
            .await
            .unwrap();
        let stale = json!(["global", curve(50), 1]);
        refused(
            test.call("fan_save_curve", stale).await,
            "The curve changed elsewhere. Reload before saving.",
        );
        let text = "Fan settings changed elsewhere. Reload before changing assignments.";
        let stale = json!([true, 1]);
        refused(test.call("fan_save_assignment_mode", stale).await, text);
        let state = test.call("fan_save_assignment_mode", json!([true, 2]));
        let settings = state.await.unwrap()["settings"].clone();
        assert_eq!(settings["revision"], 3);
        assert_eq!(settings["global_curve"], curve(35));
        assert_eq!(settings["enabled"], false);
        assert_eq!(test.saved(), settings);
        assert!(!test.did().contains(&"start".to_owned()));
        let test = Test::over(test.scratch);
        assert_eq!(test.state().await["settings"], settings); // also before the module started
        // null takes a preset's own curve away again
        let state = test.call("fan_save_curve", json!(["silent", null, 3]));
        assert_ne!(
            state.await.unwrap()["settings"]["presets"],
            settings["presets"]
        );
    });
}

#[test]
fn senseless_calls_change_nothing() {
    run(async {
        let test = Test::new();
        test.start().await;
        let mut low = BALANCED;
        low[7][1] = 39;
        for (rpc, args, text) in [
            ("fan_set_enabled", json!([1]), "Enabled must be a boolean."),
            (
                "fan_save_curve",
                json!(["turbo", BALANCED, 0]),
                "Unknown curve scope.",
            ),
            (
                "fan_save_assignment_mode",
                json!([1, 0]),
                "TDP curve assignments must be a boolean.",
            ),
        ] {
            refused(test.call(rpc, args).await, text);
        }
        for bad in [json!(null), json!([]), json!(low)] {
            let answer = test.call("fan_save_curve", json!(["global", bad, 0]));
            assert!(answer.await.unwrap_err().is_refusal());
        }
        assert_eq!(test.state().await["settings"]["revision"], 0);
    });
}

#[test]
fn unreadable_settings_stay_until_a_curve_is_saved() {
    run(async {
        for broken in [r#"{"state": {"schema": 99}}"#, "{", r#"{"state": 5}"#] {
            let test = Test::new();
            test.scratch.write("settings/fan_settings.json", broken);
            test.start().await;
            let state = test.state().await;
            assert_eq!(state["needs_curve_review"], true, "{broken}");
            assert_eq!(state["settings"]["enabled"], false);
            assert_ne!(state["error"], "");
            let text = "Review and save a valid curve before enabling Fan Control.";
            refused(test.enable().await, text);
            test.disable().await.unwrap();
            assert!(!test.did().contains(&"start".to_owned()));
            let revision = test.state().await["settings"]["revision"].clone();
            let assign = test.call("fan_save_assignment_mode", json!([true, revision]));
            assert!(assign.await.is_err());
            if broken != "{" {
                let file = test.scratch.read("settings/fan_settings.json");
                assert_eq!(file, broken);
            }
            let state = test.call("fan_save_curve", json!(["global", curve(35), revision]));
            let state = state.await.unwrap();
            assert_eq!(state["needs_curve_review"], false);
            assert_eq!(state["error"], "");
            assert_eq!(test.saved()["global_curve"], curve(35));
            test.enable().await.unwrap();
        }
    });
}

// ---- a session and its end

#[test]
fn a_saved_choice_starts_again() {
    run(async {
        let test = Test::saved_as(json!({"enabled": true}));
        test.start().await;
        let state = test.state().await;
        assert_eq!(state["error"], "Resuming Fan Control after startup.");
        assert_eq!(state["settings"]["enabled"], true);
        assert!(test.did().is_empty());
        test.wait(1.5).await;
        assert_eq!(test.did(), ["start", "configure true 31"]);
        let state = test.state().await;
        assert_eq!(state["error"], "");
        assert_eq!(state["readings"]["rpm"], 1790);
        assert_eq!(state["readings"]["source"], "controller");
        assert_eq!(state["ownership"]["state"], "companion");
        test.unload().await;
        assert_eq!(test.did(), ["withdraw", "close"]);
        assert_eq!(test.saved()["enabled"], true);
    });
}

#[test]
fn a_fault_of_this_boot_counts_more_than_the_choice() {
    run(async {
        for (reason, shown) in [
            ("Invalid duty.", "Invalid duty."),
            ("", "Fan Control stopped after a fault."),
        ] {
            let test = Test::saved_as(json!({"enabled": true}));
            test.fake.world().last = json!({"outcome": "fault", "reason": reason});
            test.start().await;
            test.wait(30.0).await;
            assert_eq!(test.state().await["error"], shown);
            assert_eq!(test.saved()["enabled"], false);
            assert!(!test.did().contains(&"start".to_owned()));
        }
        let test = Test::saved_as(json!({"enabled": true}));
        test.fake.world().last = json!({"outcome": "retry", "reason": "Fan owner died"});
        test.start().await;
        test.wait(1.5).await;
        assert_eq!(test.did(), ["start", "configure true 31"]);
    });
}

#[test]
fn a_pause_starts_again_without_a_limit() {
    run(async {
        let test = Test::running().await;
        for _ in 0..10 {
            test.end("pause", "Suspend requested.");
            test.wait(0.6).await;
            let state = test.state().await;
            assert_eq!(
                state["error"],
                "Fan Control paused; resuming automatically. Suspend requested."
            );
            // the last readings of the ended session are no fresh ones
            let readings = &state["readings"];
            assert_eq!(readings["valid"], false);
            let text = "Waiting for fresh controller readings.";
            assert_eq!(readings["error"], text);
            test.wait(1.0).await;
            assert_eq!(test.did(), ["close", "close", "start", "configure true 31"]);
        }
        assert_eq!(test.state().await["error"], "");
        assert_eq!(test.saved()["enabled"], true);
    });
}

#[test]
fn three_retries_in_ten_minutes_and_then_off() {
    run(async {
        let test = Test::running().await;
        for _ in 0..3 {
            test.end("retry", "Fan owner died");
            test.wait(0.6).await;
            let text = "Fan controller restarted after an internal error. Fan owner died";
            assert_eq!(test.state().await["error"], text);
            test.wait(1.0).await;
            assert_eq!(test.did(), ["close", "close", "start", "configure true 31"]);
        }
        test.end("retry", "Fan owner died");
        test.wait(60.0).await;
        assert_eq!(test.did(), ["close"]);
        let text = "Fan Control kept failing and was turned off: Fan owner died";
        assert_eq!(test.state().await["error"], text);
        assert_eq!(test.saved()["enabled"], false);
        assert!(test.env.diag.find("control_fault").is_some());

        // the first one counts for ten minutes, not a moment longer
        for (apart, on) in [(595.5, false), (596.0, true)] {
            let test = Test::running().await;
            test.wait(0.25).await; // between two looks at the guardian
            for wait in [2.0, 2.0, apart, 1.0] {
                test.end("retry", "Fan owner died");
                test.wait(wait).await;
            }
            assert_eq!(test.saved()["enabled"], on, "{apart}");
        }

        // far enough apart they never add up
        let test = Test::running().await;
        for _ in 0..8 {
            test.end("retry", "Fan owner died");
            test.wait(250.0).await;
        }
        assert_eq!(test.saved()["enabled"], true);
        assert_eq!(test.state().await["error"], "");
    });
}

#[test]
fn a_fault_is_off_at_once() {
    run(async {
        for outcome in ["fault", ""] {
            let test = Test::running().await;
            test.end(outcome, "Fan override changed outside its owner.");
            test.wait(60.0).await;
            assert_eq!(test.did(), ["close"]);
            let state = test.state().await;
            assert_eq!(state["error"], "Fan override changed outside its owner.");
            assert_eq!(state["settings"]["enabled"], false);
            assert_eq!(test.saved()["enabled"], false);
            // and stays what the user sees, until it is turned on again
            test.disable().await.unwrap();
            let error = test.state().await["error"].clone();
            assert_eq!(error, "Fan override changed outside its owner.");
            test.enable().await.unwrap();
            assert_eq!(test.state().await["error"], "");
        }
    });
}

#[test]
fn why_the_fan_was_turned_off_is_still_known_after_a_restart() {
    run(async {
        let reason = "Fan override changed outside its owner.";
        let test = Test::running().await;
        test.end("fault", reason);
        test.wait(1.0).await;
        // a curve saved in the meantime does not take it away
        let save = json!(["global", curve(35), test.saved()["revision"]]);
        test.call("fan_save_curve", save).await.unwrap();
        let again = Test::saved_as(test.saved());
        again.start().await;
        let state = again.state().await;
        assert_eq!(state["error"], reason);
        assert_eq!(state["settings"]["enabled"], false);
        // the user turns it on: it is over, also when they turn it off later
        again.enable().await.unwrap();
        assert_eq!(again.state().await["error"], "");
        again.disable().await.unwrap();
        assert!(again.saved().get("stopped").is_none());
        let last = Test::saved_as(again.saved());
        last.start().await;
        assert_eq!(last.state().await["error"], "");

        // the same for a start the user asked for
        last.fake.world().starts = [Err(fault("Unknown fan override."))].into();
        last.enable().await.unwrap_err();
        let last = Test::saved_as(last.saved());
        last.start().await;
        assert_eq!(last.state().await["error"], "Unknown fan override.");
    });
}

#[test]
fn only_a_review_of_lost_settings_takes_an_error_away() {
    run(async {
        let test = Test::running().await;
        test.end("fault", "Fan override changed outside its owner.");
        test.wait(1.0).await;
        let save = json!(["global", curve(35), test.saved()["revision"]]);
        let state = test.call("fan_save_curve", save).await.unwrap();
        assert_eq!(state["error"], "Fan override changed outside its owner.");
    });
}

#[test]
fn what_a_running_session_complains_about_is_shown() {
    run(async {
        let test = Test::running().await;
        test.fake.world().ending = Some(json!({"error": "Fan busy"}));
        test.wait(0.6).await;
        assert_eq!(test.state().await["error"], "Fan busy");
    });
}

#[test]
fn our_own_timeout_is_a_retry() {
    run(async {
        let test = Test::running().await;
        let text = "Timed out waiting for fan EC readback.";
        {
            let mut world = test.fake.world();
            world.timeout = Some(Error::new(TIMED_OUT, text));
            // all the guardian saw was a lost connection
            world.ending = Some(json!({"kind": "closed", "outcome": "pause", "error": ""}));
        }
        test.wait(0.6).await;
        let text = format!("Fan controller restarted after an internal error. {text}");
        assert_eq!(test.state().await["error"], text);
        assert_eq!(test.saved()["enabled"], true);
    });
}

#[test]
fn a_start_that_fails_waits_longer_each_time() {
    run(async {
        let test = Test::saved_as(json!({"enabled": true}));
        let busy = || Err(pause("Sleep is preparing; fan control remains off."));
        test.fake.world().starts = (0..7).map(|_| busy()).collect();
        test.start().await;
        let mut waits = vec![];
        let mut began = tokio::time::Instant::now();
        while waits.len() < 8 {
            test.wait(0.1).await;
            if test.did().contains(&"start".to_owned()) {
                waits.push(began.elapsed().as_secs_f64().round() as u64);
                began = tokio::time::Instant::now();
            }
        }
        assert_eq!(waits, [1, 2, 5, 10, 30, 30, 30, 30]);
        assert_eq!(test.state().await["error"], "");
        // the budget of retries counts here too
        let test = Test::saved_as(json!({"enabled": true}));
        test.fake.world().starts = (0..9).map(|_| Err(retry("busy"))).collect();
        test.start().await;
        test.wait(300.0).await;
        let all = ["start", "start", "start", "start", "look"];
        assert_eq!(test.did(), all);
        assert_eq!(test.saved()["enabled"], false);
        // and a fault ends it at once
        let test = Test::saved_as(json!({"enabled": true}));
        test.fake.world().starts = [Err(fault("Unknown fan override."))].into();
        test.start().await;
        test.wait(300.0).await;
        assert_eq!(test.did(), ["start", "look"]);
        assert_eq!(test.state().await["error"], "Unknown fan override.");
    });
}

#[test]
fn an_unproven_release_is_done_again_and_then_off() {
    run(async {
        let test = Test::running().await;
        test.kill();
        test.wait(60.0).await;
        assert_eq!(test.did(), ["close", "start", "close"]);
        assert_eq!(
            test.state().await["error"],
            format!("{LOST} Firmware automatic restored by a release-only session.")
        );
        assert_eq!(test.saved()["enabled"], false);

        let test = Test::running().await;
        test.kill();
        test.fake.world().starts = (0..7).map(|_| Err(retry("busy"))).collect();
        test.fake.world().last = json!({"session": "session-killed", "automatic": false});
        test.fake.world().left = true;
        test.wait(0.6).await;
        let text = format!("{LOST} Leftover fan override release failed: busy");
        assert_eq!(test.state().await["error"], text);
        assert_eq!(test.saved()["enabled"], false);
        assert!(test.env.diag.find("orphan_release_failed").is_some());
        // it is tried five times more
        test.did();
        test.wait(300.0).await;
        assert_eq!(test.did(), ["look", "start"].repeat(5));
        assert_eq!(test.state().await["error"], text);
        // turning it off once more does so again
        test.did();
        test.fake.world().closes = [(); 3].map(|()| Err(fault(LOST))).into();
        refused(test.disable().await, &text);
        assert_eq!(test.did(), ["close", "close", "start", "close"]);
        test.wait(1.1).await;
        assert_eq!(test.did(), ["look", "start", "close"]);
        let text = format!("{LOST} Firmware automatic restored by a release-only session.");
        assert_eq!(test.state().await["error"], text);
    });
}

/// 2.5.0 asked the dead session for its proof before every start, so Enable failed until the plugin was restarted.
#[test]
fn a_dead_session_without_a_proof_never_blocks_the_next_one() {
    run(async {
        let test = Test::running().await;
        test.kill();
        {
            let mut world = test.fake.world();
            world.starts = [Err(retry("busy"))].into();
            world.closes = [(); 9].map(|()| Err(fault(LOST))).into();
        }
        test.wait(60.0).await;
        test.did();
        // while its process may still live, nothing starts beside it
        refused(test.enable().await, LOST);
        assert!(!test.did().contains(&"start".to_owned()));
        test.fake.world().gone = true;
        let state = test.enable().await.unwrap();
        assert_eq!(state["settings"]["enabled"], true);
        assert_eq!(state["ownership"]["state"], "companion");
        assert_eq!(state["error"], "");
        let did = test.did();
        assert_eq!(did[did.len() - 2..], ["start", "configure true 31"]);
        test.fake.world().closes.clear();
        test.disable().await.unwrap();
    });
}

/// Ours is what 1.2.x set, or what a session of this boot had when it was killed.
#[test]
fn what_we_left_is_released_once_at_the_start() {
    run(async {
        let killed = json!({"session": "session-killed", "active": true, "automatic": false});
        let released = json!({"session": "session-x", "active": false, "automatic": true});
        for (last, legacy, ours) in [
            (killed.clone(), false, true),
            (json!({}), true, true),
            // nothing says so: another fan tool keeps its duty
            (json!({}), false, false),
            (released.clone(), false, false),
        ] {
            let test = Test::new();
            test.fake.world().seen = seen("external_override", false, "");
            test.fake.world().last = last;
            if legacy {
                test.scratch.write("run/ayaneo3-companion/lease", "");
            }
            test.start().await;
            let did = test.did();
            match ours {
                true => assert_eq!(did, ["look", "start", "close"]),
                false => assert_eq!(did, ["look"]),
            }
            assert_eq!(test.state().await["error"], "");
            let left = test.env.diag.find("foreign_override_left");
            assert_eq!(left.is_some(), !ours);
            test.did();
            test.wait(120.0).await;
            assert!(test.did().is_empty(), "nothing is owed any more");
        }

        let test = Test::new();
        test.fake.world().seen = seen("external_override", false, "");
        test.fake.world().last = killed.clone();
        test.fake.world().starts = [Err(retry("busy"))].into();
        test.start().await;
        let text = "Leftover fan override release failed: busy";
        assert_eq!(test.state().await["error"], text);
        assert_eq!(test.did(), ["look", "start", "look"]);

        // the fan of another program, and one that cannot be read
        for (state, last, did) in [
            ("foreign_owner", &killed, &["look"][..]),
            ("unavailable", &json!({}), &["look"]),
            ("unavailable", &released, &["look"]),
            ("unavailable", &killed, &["look", "start", "close"]),
        ] {
            let test = Test::new();
            test.fake.world().seen = seen(state, true, "Some reason.");
            test.fake.world().last = last.clone();
            test.start().await;
            assert_eq!(test.did(), did, "{state} {last}");
            assert!(test.env.diag.find("foreign_override_left").is_none());
        }
    });
}

/// Both processes of a running curve are killed, and its last duty stays, also a stop. Whatever comes next, and
/// however the fan answers at first: the firmware gets it back, and nothing takes it from a session of the user.
#[test]
fn what_two_killed_processes_left_is_never_forgotten() {
    // "wait" is long enough to notice it, "full" a disk that takes nothing any more
    let orders = [
        "off",
        "on",
        "curve",
        "assign",
        "assign on",
        "off on",
        "off restart",
        "full off",
        "full assign",
        "wait",
        "wait off",
        "wait off on",
        "wait on",
        "restart",
        "restart off",
        "restart off on",
        "restart off restart",
        "restart curve off",
        "restart assign off",
        "restart full off",
        "restart wait off",
        "restart wait on",
    ];
    let troubles = [
        ("", 0),
        ("unavailable", 1),
        ("unavailable", 3),
        ("foreign_owner", 1),
        ("foreign_owner", 3),
    ];
    let mut failed = vec![];
    for order in orders {
        for (trouble, removed) in troubles.iter().flat_map(|t| [(*t, false), (*t, true)]) {
            let case = format!("{order}, {trouble:?}, removed: {removed}");
            let all = async {
                let mut test = Test::running().await;
                {
                    let mut world = test.fake.world();
                    world.killed = world.sessions;
                    world.left = true;
                    world.trouble = trouble;
                }
                let mut on = None;
                for step in order.split(' ') {
                    let revision = test.fan.0.now.borrow().settings.revision;
                    let answer = match step {
                        "off" => test.disable().await,
                        "on" => test.enable().await,
                        "curve" => {
                            let save = json!(["global", curve(45), revision]);
                            test.call("fan_save_curve", save).await
                        }
                        "assign" => {
                            // together with another curve, so that the session has to be told
                            test.fan.0.now.borrow_mut().settings.global[0][1] += 1;
                            let save = json!([true, revision]);
                            test.call("fan_save_assignment_mode", save).await
                        }
                        "restart" => {
                            let _ = test.close().await;
                            test.stops.borrow_mut().clear();
                            test.fan = Fan::with(Arc::new(test.fake.clone()));
                            test.start().await;
                            continue;
                        }
                        "full" => {
                            test.fill_disk();
                            continue;
                        }
                        _ => {
                            test.wait(1.5).await;
                            continue;
                        }
                    };
                    on = (step == "on").then_some(answer.is_ok());
                }
                if removed {
                    let _ = test.close().await;
                    let end = test.op(Kind::Cleanup);
                    let ended = test.fan.uninstall(end).await;
                    let world = test.fake.world();
                    // what cannot be done says so, but for another program, which keeps the fan
                    let foreign = trouble.0 == "foreign_owner";
                    assert!(!world.left || ended.is_err() || foreign, "{case}");
                    assert!(!world.left || trouble.1 > 0, "{case}");
                    return;
                }
                test.wait(120.0).await;
                assert!(!test.fake.world().left, "{case}: {:?}", test.did());
                let state = test.state().await;
                let enabled = state["settings"]["enabled"] == true;
                // at once after the kill, On still finds the old session on
                let started = on == Some(true) && order != "on";
                assert!(!started || enabled, "{case}: {state}");
                let owner = match enabled {
                    true => "companion",
                    false => "firmware_auto",
                };
                assert_eq!(state["ownership"]["state"], owner, "{case}: {state}");
                let error = state["error"].as_str().unwrap();
                assert!(!error.contains("release failed"), "{case}: {error}");
                test.did();
                test.wait(120.0).await;
                assert_eq!(test.did(), [""; 0], "{case}");
            };
            if catch_unwind(AssertUnwindSafe(|| run(all))).is_err() {
                failed.push(case.clone());
            }
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    // what 1.2.x left has no other sign than its folder
    run(async {
        let test = Test::saved_as(json!({"enabled": true}));
        test.scratch.write("run/ayaneo3-companion/lease", "");
        test.fake.world().left = true;
        test.start().await;
        test.disable().await.unwrap();
        assert!(!test.fake.world().left);
    });
}

/// With the fan off nothing else would free it any more.
#[test]
fn a_start_that_failed_for_good_leaves_no_duty_of_ours() {
    run(async {
        let pending = "Fan recovery is pending: Transient EC error";
        let again = "Firmware automatic restored by a release-only session.";
        for (state, second, error) in [
            ("external_override", Ok(()), pending.to_owned()),
            ("unavailable", Ok(()), pending.to_owned()),
            (
                "external_override",
                Err(fault("busy")),
                format!("{pending} {again}"),
            ),
        ] {
            let test = Test::saved_as(json!({"enabled": true}));
            {
                let mut world = test.fake.world();
                world.seen = seen(state, false, "");
                world.last = json!({"session": "session-killed", "automatic": false});
                world.starts = [Err(fault(pending)), second.clone()].into();
            }
            test.start().await;
            test.wait(60.0).await;
            let released = ["start", "look", "start", "close"];
            match second {
                Ok(()) => assert_eq!(test.did(), released),
                Err(_) => assert_eq!(test.did()[3..], released[1..]), // a second later
            }
            assert_eq!(test.saved()["enabled"], false);
            assert_eq!(test.state().await["error"], error);
        }
        // turned on by hand
        let test = Test::saved_as(json!({}));
        test.start().await;
        test.did();
        {
            let mut world = test.fake.world();
            world.seen = seen("external_override", false, "");
            world.last = json!({"session": "session-killed", "automatic": false});
            world.starts = [Err(fault(pending))].into();
        }
        let turned_on = test.call("fan_set_enabled", json!([true])).await;
        assert!(turned_on.is_err());
        assert_eq!(test.did(), ["look", "start", "look", "start", "close"]);
    });
}

/// Its timer would set automatic mode under a running curve.
#[test]
fn the_guard_of_1_2_x_is_stopped_before_anything_starts() {
    run(async {
        let mut test = Test::saved_as(json!({"enabled": true}));
        let listed = "ayaneo3-companion-fan.timer loaded active waiting x\n\
                      * ayaneo3-companion-fan-guard.service not-found inactive dead\n";
        test.env.programs = Programs::fake(move |argv| match argv[1].as_str() {
            "list-units" => ended(0, listed),
            _ => ended(0, ""),
        });
        test.scratch.write("run/ayaneo3-companion/lease", "");
        test.start().await;
        let ran = test.env.programs.ran();
        assert_eq!(
            ran,
            [
                "systemctl list-units --all --plain --no-legend ayaneo3-companion-fan*",
                "systemctl stop ayaneo3-companion-fan.timer ayaneo3-companion-fan-guard.service",
            ]
        );
        assert!(!test.scratch.0.join("run/ayaneo3-companion").exists());
        assert!(test.did().is_empty());

        // a system that cannot say so holds nothing up
        let mut test = Test::saved_as(json!({"enabled": true}));
        test.env.programs = Programs::fake(|_| Err(Error::new(dk::process::TIMED_OUT, "slow")));
        test.start().await;
        assert!(test.env.diag.find("legacy_guard_stop_failed").is_some());
        test.wait(1.5).await;
        assert_eq!(test.did(), ["start", "configure true 31"]);
    });
}

// ---- on and off

#[test]
fn on_and_off() {
    run(async {
        let test = Test::new();
        test.start().await;
        test.did();
        let state = test.enable().await.unwrap();
        assert_eq!(state["settings"]["enabled"], true);
        assert_eq!(test.did(), ["look", "start", "configure true 31"]);
        test.wait(5.0).await;
        assert!(test.did().is_empty()); // nothing changed, nothing is sent
        test.enable().await.unwrap();
        assert!(test.did().is_empty()); // already on
        let state = test.disable().await.unwrap();
        assert_eq!(test.did(), ["configure false 31", "close", "look"]);
        assert_eq!(state["settings"]["enabled"], false);
        assert_eq!(state["error"], "");
        assert_eq!(test.saved()["enabled"], false);
        test.disable().await.unwrap();
        test.wait(60.0).await;
        assert!(!test.did().contains(&"start".to_owned()));
    });
}

#[test]
fn someone_elses_fan_is_not_taken_without_asking() {
    run(async {
        let test = Test::new();
        test.start().await;
        test.did();
        let owner = "Another app is controlling the fan.";
        test.fake.world().seen = seen("unavailable", true, owner);
        refused(test.enable().await, owner);
        assert_eq!(test.did(), ["look"]);
        let revision = test.state().await["settings"]["revision"].clone();
        assert_eq!(revision, 0); // not even the choice was saved
        test.fake.world().seen = json!({"valid": false, "error": "Fan busy"});
        let text = "Fresh exclusive fan ownership is required.";
        refused(test.enable().await, text);
    });
}

/// Enabling saved the choice first; when the guardian then fails to start, that saved choice must be off again.
#[test]
fn an_enable_that_fails_is_saved_as_off() {
    run(async {
        let test = Test::new();
        test.start().await;
        test.did();
        let text = "Sleep is preparing; fan control remains off.";
        test.fake.world().starts = [Err(pause(text))].into();
        let error = test.enable().await.unwrap_err();
        assert_eq!(error.message(), text);
        let state = test.state().await;
        assert_eq!(state["settings"]["enabled"], false);
        assert_eq!(state["error"], text);
        let saved = test.saved();
        assert_eq!(saved["enabled"], false, "{saved}");
        assert_eq!(saved["revision"], 2);
        // a fresh module reads the saved choice as off and starts no guardian for it
        let test = Test::over(test.scratch);
        test.start().await;
        assert!(!test.did().contains(&"start".to_owned()));
        assert_eq!(test.state().await["settings"]["enabled"], false);
    });
}

#[test]
fn turning_it_on_while_a_start_is_pending_starts_at_once() {
    run(async {
        let test = Test::saved_as(json!({"enabled": true}));
        test.start().await;
        let state = test.enable().await.unwrap();
        assert_eq!(state["settings"]["enabled"], true);
        assert_eq!(test.did(), ["look", "start", "configure true 31"]);
        test.wait(60.0).await;
        assert!(test.did().is_empty()); // the pending one is gone
    });
}

#[test]
fn off_and_a_stop_end_a_pending_start() {
    run(async {
        let test = Test::running().await;
        test.end("pause", "Suspend requested.");
        test.wait(0.6).await;
        test.did();
        test.disable().await.unwrap();
        assert_eq!(test.did(), ["close", "look"]); // the fan is proven to be back already
        test.wait(60.0).await;
        assert!(!test.did().contains(&"start".to_owned()));
        assert_eq!(test.state().await["error"], "");

        let test = Test::running().await;
        let before = test.saved();
        test.end("pause", "Suspend requested.");
        test.wait(0.6).await;
        test.did();
        test.unload().await;
        test.wait(60.0).await;
        assert!(!test.did().contains(&"start".to_owned()));
        assert_eq!(test.saved(), before);
    });
}

#[test]
fn off_is_off_also_when_it_cannot_be_saved() {
    run(async {
        let test = Test::running().await;
        test.fill_disk();
        assert!(test.disable().await.is_err());
        let state = test.state().await;
        assert_eq!(state["settings"]["enabled"], false);
        assert_ne!(state["error"], "");
        let did = test.did();
        assert_eq!(did[..2], ["configure false 31", "close"]);
        test.wait(60.0).await;
        assert!(!test.did().contains(&"start".to_owned()));

        // and a fan that cannot be saved as on does not run
        let test = Test::new();
        test.start().await;
        let save = json!(["global", curve(31), 0]);
        test.call("fan_save_curve", save).await.unwrap();
        test.fill_disk();
        assert!(test.enable().await.is_err());
        assert_eq!(test.state().await["settings"]["enabled"], false);
        assert!(!test.did().contains(&"start".to_owned()));
    });
}

#[test]
fn off_is_proven_by_whatever_it_takes() {
    run(async {
        // a guardian that answers no more
        let test = Test::running().await;
        test.fake.world().configures = [Err(Error::new(TIMED_OUT, "too slow"))].into();
        let state = test.disable().await.unwrap();
        assert_eq!(state["settings"]["enabled"], false);
        assert_eq!(state["error"], "too slow");
        assert_eq!(test.did(), ["configure false 31", "close", "close", "look"]);
        // nobody left to answer
        let test = Test::running().await;
        {
            let mut world = test.fake.world();
            world.configures = [Err(fault(LOST))].into();
            world.closes = [Err(fault(LOST))].into();
        }
        test.disable().await.unwrap();
        let released = ["configure false 31", "close", "start", "close"];
        assert_eq!(test.did()[..4], released);
        // not even that: still off, also after a restart
        let test = Test::running().await;
        {
            let mut world = test.fake.world();
            world.configures = [Err(fault(LOST))].into();
            world.closes = [Err(fault(LOST))].into();
            world.starts = [Err(retry("busy"))].into();
        }
        let text = format!("{LOST} Leftover fan override release failed: busy");
        refused(test.disable().await, &text);
        assert_eq!(test.saved()["enabled"], false);
    });
}

// ---- curves

#[test]
fn a_power_preset_brings_its_own_curve() {
    run(async {
        let test = Test::saved_as(json!({"enabled": true, "assign_tdp_presets": true}));
        test.use_preset(Some("silent"));
        test.start().await;
        test.wait(1.5).await;
        assert_eq!(test.did(), ["start", "configure true 31"]);
        let save = json!(["silent", curve(40), 0]);
        let state = test.call("fan_save_curve", save).await.unwrap();
        assert_eq!(state["active_curve"], "silent");
        assert_eq!(test.did(), ["configure true 40"]);
        // followed while it runs
        test.use_preset(Some("custom")); // has no curve
        test.wait(0.6).await;
        assert_eq!(test.state().await["active_curve"], "global");
        test.use_preset(Some("silent"));
        test.wait(0.6).await;
        assert_eq!(test.state().await["active_curve"], "silent");
        test.use_preset(None); // TDP control is off
        test.wait(0.6).await;
        assert_eq!(test.state().await["active_curve"], "global");
        test.use_preset(Some("silent"));
        test.wait(0.6).await;
        test.did();
        // without the assignment it is the one curve for all
        let off = test.call("fan_save_assignment_mode", json!([false, 1]));
        assert_eq!(off.await.unwrap()["active_curve"], "global");
        assert_eq!(test.did(), ["configure true 31"]);
    });
}

#[test]
fn an_assignment_that_does_not_arrive_turns_the_fan_off() {
    run(async {
        let test = Test::saved_as(json!({"enabled": true, "assign_tdp_presets": true}));
        test.use_preset(Some("silent"));
        test.start().await;
        test.wait(1.5).await;
        let save = json!(["silent", curve(40), 0]);
        test.call("fan_save_curve", save).await.unwrap();
        test.did();
        test.fake.world().configures = [Err(fault("Fan refused"))].into();
        let off = test.call("fan_save_assignment_mode", json!([false, 1]));
        refused(off.await, "Fan refused");
        let state = test.state().await;
        assert_eq!(state["error"], "Fan refused");
        assert_eq!(state["settings"]["enabled"], false);
        assert_eq!(state["settings"]["assign_tdp_presets"], false);
        assert_eq!(test.saved()["enabled"], false);
        assert_eq!(test.saved()["stopped"], "Fan refused");
        assert_eq!(test.did()[..2], ["configure true 31", "close"]);
    });
}

#[test]
fn the_panel_does_not_wait_for_a_release() {
    run(async {
        let test = Test::running().await;
        let (runs, started) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        test.fake.world().held = Some((runs, answers));
        let (off, state) = tokio::join!(test.disable(), async {
            while started.try_recv().is_err() {
                tokio::task::yield_now().await;
            }
            let state = test.state().await;
            answer.send(()).unwrap();
            state
        });
        off.unwrap();
        let text = "Fan control is changing; waiting for fresh readings.";
        assert_eq!(state["readings"]["error"], text);
        assert_eq!(state["ownership"]["blocked"], true);
    });
}

// ---- the end of the plugin

#[test]
fn a_stop_releases_beside_a_running_call() {
    run(async {
        let test = Test::running().await;
        let (runs, started) = mpsc::channel();
        let (answer, answers) = mpsc::channel();
        test.fake.world().held = Some((runs, answers));
        let save = test.call("fan_save_curve", json!(["global", curve(45), 0]));
        let (_, ()) = tokio::join!(save, async {
            while started.try_recv().is_err() {
                tokio::task::yield_now().await;
            }
            test.did();
            test.fan.closing(); // returns at once
            assert_eq!(test.did(), ["withdraw"]);
            answer.send(()).unwrap();
        });
        test.unload().await;
        assert_eq!(test.did(), ["close"]);
        assert_eq!(test.saved()["enabled"], true);
        assert_eq!(test.saved()["global_curve"], curve(45));
        refused(test.enable().await, "Fan Control is shutting down.");
        assert!(!test.did().contains(&"start".to_owned()));
    });
}

/// The session ends by the withdrawal; the monitor does not take it for a failed one.
#[test]
fn a_closing_plugin_leaves_its_session_alone() {
    run(async {
        let test = Test::running().await;
        test.fan.closing();
        test.wait(5.0).await;
        assert_eq!(test.did(), ["withdraw"]);
        test.unload().await;
    });
}

/// What is left then is for the uninstall or the next start.
#[test]
fn a_closing_plugin_tries_no_more_releases() {
    run(async {
        // between two tries
        let test = Test::running().await;
        test.kill();
        test.fake.world().starts = [Err(fault("busy"))].into();
        while test.env.diag.find("control_fault").is_none() {
            test.wait(0.1).await;
        }
        test.fake.world().seen = seen("external_override", false, "");
        test.did();
        test.fan.closing();
        test.wait(120.0).await;
        assert!(test.did().iter().all(|did| did == "withdraw"));
        let _ = test.close().await;

        // in a call that still runs
        let test = Test::new();
        test.start().await;
        test.fake.world().seen = seen("external_override", false, "");
        test.fake.world().last = json!({"session": "session-killed", "automatic": false});
        test.did();
        test.fan.closing();
        test.disable().await.unwrap();
        assert_eq!(test.did(), ["look"], "only for the answer");
    });
}

#[test]
fn a_start_into_a_stop_looks_at_nothing() {
    run(async {
        let test = Test::new();
        let op = test.op(Kind::Start);
        test.stops.borrow().iter().for_each(Stop::request);
        let _ = test.fan.start(op).await;
        assert!(test.did().is_empty());
    });
}

#[test]
fn a_stop_without_a_proof_is_quick_and_changes_no_choice() {
    run(async {
        let test = Test::running().await;
        test.fake.world().closes = [Err(fault(LOST))].into();
        assert_eq!(test.close().await.unwrap_err().message(), LOST);
        assert_eq!(test.did(), ["withdraw", "close"]); // the next start releases what is left
        assert_eq!(test.saved()["enabled"], true);
    });
}

/// Nothing is left to give the fan back once the plugin is removed.
#[test]
fn an_uninstall_frees_what_two_killed_processes_left() {
    run(async {
        for (automatic, did) in [(false, &["look", "start", "close"][..]), (true, &["look"])] {
            let test = Test::running().await;
            test.unload().await;
            test.did();
            test.fake.world().seen = seen("external_override", false, "");
            test.fake.world().last = json!({"session": "session-x", "automatic": automatic});
            let end = test.op(Kind::Cleanup);
            test.fan.uninstall(end).await.unwrap();
            assert_eq!(test.did(), did);
            assert_eq!(test.saved()["enabled"], true);
        }
    });
}

/// The backup can be done only after everybody gave up. Once it was, whoever sets the fan next keeps it.
#[test]
fn a_late_proof_ends_what_is_owed() {
    run(async {
        // told by the session when the fan is turned off, with a /run that takes no receipt
        let test = Test::running().await;
        test.kill();
        test.fake.world().starts = [Err(fault("busy"))].into();
        while test.env.diag.find("control_fault").is_none() {
            test.wait(0.1).await;
        }
        let failed = "Leftover fan override release failed: busy";
        assert_eq!(test.state().await["error"], format!("{LOST} {failed}"));
        test.fake.world().last = json!({});
        test.disable().await.unwrap();
        let again = "Firmware automatic restored by a release-only session.";
        assert_eq!(test.state().await["error"], format!("{LOST} {again}"));
        test.fake.world().seen = seen("external_override", false, "");
        test.unload().await;
        test.did();
        test.fan.uninstall(test.op(Kind::Cleanup)).await.unwrap();
        assert_eq!(test.did(), ["look"]);

        // by its receipt alone, after the unload or between two tries; one from before proves nothing
        for (at, did) in [(101.0, &["look"][..]), (99.0, &["look", "start", "close"])] {
            let receipt = json!({"session": "session-x", "automatic": true, "monotonic": at});
            let test = Test::running().await;
            test.fake.world().closes = [Err(fault(LOST))].into();
            test.close().await.unwrap_err();
            test.did();
            test.fake.world().seen = seen("external_override", false, "");
            test.fake.world().last = receipt.clone();
            test.fan.uninstall(test.op(Kind::Cleanup)).await.unwrap();
            assert_eq!(test.did(), did, "{at}");

            let test = Test::running().await;
            test.kill();
            test.fake.world().starts = [Err(fault("busy"))].into();
            while test.env.diag.find("control_fault").is_none() {
                test.wait(0.1).await;
            }
            test.did();
            test.fake.world().seen = seen("external_override", false, "");
            test.fake.world().last = receipt;
            test.wait(120.0).await;
            assert_eq!(test.did(), did, "{at}");
            assert_eq!(test.state().await["error"], format!("{LOST} {again}"));
        }
    });
}

/// Nor does the dead session, which can prove nothing itself, make it owed again at the unload.
#[test]
fn a_dead_session_owes_nothing_after_a_proof() {
    run(async {
        for look in [true, false] {
            let test = Test::running().await;
            test.kill();
            test.fake.world().gone = true;
            test.fake.world().starts = [Err(fault("busy"))].into();
            while test.env.diag.find("control_fault").is_none() {
                test.wait(0.1).await;
            }
            if !look {
                test.fake.world().seen = seen("external_override", false, "");
                test.fake.world().last = json!({"automatic": true, "monotonic": 101.0});
            }
            test.did();
            test.wait(120.0).await;
            assert_eq!(test.did(), ["look"]);
            // all of that was long before
            test.fake.world().last = json!({"automatic": true, "monotonic": 50.0});
            test.fake.world().seen = seen("external_override", false, "");
            test.fake.world().closes = [Err(fault(LOST))].into();
            let _ = test.close().await;
            test.did();
            test.fan.uninstall(test.op(Kind::Cleanup)).await.unwrap();
            assert_eq!(test.did(), ["look"], "{look}");
        }
    });
}

/// The panel reads the settings while the start does: an older read never replaces what the start decided.
#[test]
fn a_look_during_the_start_changes_nothing() {
    run(async {
        let test = Test::saved_as(json!({"enabled": true, "revision": 8}));
        test.fake.world().last = json!({"outcome": "fault", "reason": "Invalid duty."});
        let (state, ()) = tokio::join!(test.state(), test.start());
        assert!(state["settings"]["revision"].as_i64() >= Some(8));
        let state = test.state().await;
        assert_eq!(state["settings"]["enabled"], false);
        assert_eq!(state["settings"]["revision"], 9);
        assert_eq!(state["error"], "Invalid duty.");
    });
}

// ---- the rest

#[test]
fn only_texts_for_the_user_are_shown() {
    run(async {
        for (error, shown) in [
            (fault("a"), true),
            (pause("b"), true),
            (retry("c"), true),
            (Error::new(dk::INVALID, "d"), true),
            (Error::new(TIMED_OUT, "e"), false),
            (Error::os(Some(5), "/sys/x"), false),
        ] {
            let test = Test::new();
            test.start().await;
            test.fake.world().starts = [Err(error.clone())].into();
            let ours = test.enable().await.unwrap_err();
            assert_eq!(ours.is_refusal(), shown, "{error:?}");
        }
    });
}

/// With a bug or a full disk at every step of every change (core/testing/trial.rs).
#[test]
fn a_change_that_went_wrong_works_when_made_again() {
    let changes = [
        ("fan_set_enabled", false, json!([true])),
        ("fan_set_enabled", true, json!([false])),
        ("fan_save_curve", true, json!(["global", curve(40), null])),
        ("fan_save_assignment_mode", true, json!([true, null])),
    ];
    for (rpc, on, args) in changes {
        let new = async || match on {
            true => Test::running().await,
            false => {
                let test = Test::saved_as(json!({}));
                test.start().await;
                test
            }
        };
        run(every_trouble(
            &format!("{rpc} {args}"),
            new,
            |test| &test.env,
            async |test| {
                let revision = test.saved()["revision"].clone();
                let mut args = args.clone();
                for arg in args.as_array_mut().unwrap() {
                    if arg.is_null() {
                        *arg = revision.clone();
                    }
                }
                test.call(rpc, args).await
            },
            async |test| {
                test.wait(30.0).await;
                let mut state = test.state().await;
                let mut saved = test.saved();
                // off counts at once, also when it cannot be saved (off_is_off_also_when_it_cannot_be_saved)
                let is_off = state["settings"]["enabled"] == false && state["error"] != "";
                assert!(state["settings"] == saved || is_off, "{state}\n{saved}");
                for settings in [&mut state["settings"], &mut saved] {
                    settings["revision"].take();
                }
                state["error"].take(); // the reason of a fault stays also when the fan is off
                json!([state, saved])
            },
        ));
    }
}
