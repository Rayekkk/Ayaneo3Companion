// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Fan curves: how fast the fan turns at which temperature.
//!
//! The plugin itself never sets a speed. `fan-guardian` drives the fan and gives it back to the firmware when the plugin
//! goes away; `fan-backup` watches the guardian (guardian.rs, backup.rs). This file keeps the user's choice and one
//! session at a time that carries it out. How a session ended decides what comes next: after a "pause" (sleep, a
//! stopping plugin) it starts again by itself, after a "retry" a few times, after a "fault" the fan stays off.

#[cfg(target_os = "linux")]
mod backup;
#[cfg(target_os = "linux")]
mod client;
#[cfg(target_os = "linux")]
mod guardian;
mod hwmon;
mod policy;
#[cfg(target_os = "linux")]
mod sleep;
#[cfg(target_os = "linux")]
mod system;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use dk::process::Options;
use dk::{Error, Map, Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use self::hwmon::{TIMED_OUT, fault, for_user, outcome_of};
use self::policy::{Curve, PRESETS, Settings, validate_curve};
use crate::core::{Env, Fut, Module, Monitor, Op, Store, not_implemented};
use crate::diag::{Key, shown};

/// Failures of one session after another that still start it again, within this time.
const RETRY_LIMIT: usize = 3;
const RETRY_WINDOW: Duration = Duration::from_secs(600);
const BACKOFF_S: [u64; 5] = [1, 2, 5, 10, 30];
const FAN_CONTROL: &str = "Fan Control";
const LEFTOVER_FAILED: &str = "Leftover fan override release failed:";
const RELEASED: &str = "Firmware automatic restored by a release-only session.";
const POLL: Duration = Duration::from_millis(500);
const READING_MAX_AGE_S: f64 = 2.5;
/// The manual fan mode of 1.2.x: its guard, a transient unit, and that guard's folder.
const LEGACY_UNITS: &str = "ayaneo3-companion-fan";
const LEGACY_FOLDER: &str = "run/ayaneo3-companion";

/// The process that drives the fan (`fan-guardian <fd>`): its own session, so it survives the plugin and gives the fan
/// back to the firmware when the plugin is gone.
pub fn guardian(args: &[String]) -> i32 {
    #[cfg(target_os = "linux")]
    return guardian::run(&system::Console, args);
    #[cfg(not(target_os = "linux"))]
    no_console(args)
}

/// The process that watches the guardian (`fan-backup <fd...>`).
pub fn backup(args: &[String]) -> i32 {
    #[cfg(target_os = "linux")]
    return backup::run(&system::Console, args);
    #[cfg(not(target_os = "linux"))]
    no_console(args)
}

#[cfg(not(target_os = "linux"))]
fn no_console(_args: &[String]) -> i32 {
    eprintln!("Fan Control runs on Linux only");
    1
}

/// The fan as the plugin sees it; a test brings its own. Everything blocks.
trait Hardware: Send + Sync {
    /// CLOCK_MONOTONIC, which the guardian's times are in.
    fn now(&self) -> f64;
    /// What the latest session of this boot left behind.
    fn last_session(&self) -> Map<String, Value>;
    /// One look at the fan without a session: readings and who owns it.
    fn read_automatic(&self) -> Value;
    /// A guardian that is not started yet.
    fn watchdog(&self) -> Arc<dyn Watchdog>;
}

/// One session of the guardian.
trait Watchdog: Send + Sync {
    /// Returns when it is ready; one that did not get ready set no speed, but may have left an old one in place.
    fn start(&self) -> Result<(), Error>;
    /// Take what it reported.
    fn pump(&self) -> Result<(), Error>;
    /// Turn the curve on or off; returns when the fan's readback confirmed it.
    fn configure(&self, enabled: bool, curve: &Curve) -> Result<(), Error>;
    /// Its latest report.
    fn snapshot(&self) -> Map<String, Value>;
    fn connected(&self) -> bool;
    /// The timeout of our own that ended the connection.
    fn timeout(&self) -> Option<Error>;
    /// Release the fan now; returns at once, also beside a running call.
    fn withdraw(&self);
    /// End it; `Ok` only when the fan is proven to be back with the firmware.
    fn close(&self) -> Result<(), Error>;
    /// Whether its process has surely ended.
    fn gone(&self) -> bool;
    fn returncode(&self) -> Option<i32>;
}

#[cfg(target_os = "linux")]
use self::client::console;

#[cfg(not(target_os = "linux"))]
fn console() -> Arc<dyn Hardware> {
    struct Nothing;
    impl Hardware for Nothing {
        fn now(&self) -> f64 {
            0.0
        }
        fn last_session(&self) -> Map<String, Value> {
            Map::new()
        }
        fn read_automatic(&self) -> Value {
            json!({"valid": false, "error": "Fresh fan reading unavailable."})
        }
        fn watchdog(&self) -> Arc<dyn Watchdog> {
            unreachable!("no such console")
        }
    }
    Arc::new(Nothing)
}

/// The readings for the panel: only what the tach and the sensors said, and only fresh.
fn measured_readings(sample: &Map<String, Value>, source: &str, now: f64) -> Value {
    let read = || {
        let age = now - sample.get("sampled_at")?.as_f64()?;
        let rpm = sample.get("rpm")?.as_i64()?;
        let temperatures = sample.get("temperatures")?.as_object()?;
        let values =
            ["k10temp", "amdgpu"].map(|name| temperatures.get(name).and_then(Value::as_f64));
        let [Some(cpu), Some(gpu)] = values else {
            return None;
        };
        let sane = (0.0..=READING_MAX_AGE_S).contains(&age)
            && (0..=10000).contains(&rpm)
            && temperatures.len() == 2
            && [cpu, gpu].iter().all(|t| (10.0..=105.0).contains(t));
        sane.then(|| {
            json!({"valid": true, "rpm": rpm, "apu_temperature": cpu.max(gpu), "temperatures": temperatures,
                "age_seconds": age, "source": source,
                "automatic": sample.get("override").is_none_or(Value::is_null), "error": ""})
        })
    };
    read().unwrap_or_else(|| json!({"valid": false, "error": "Fan reading is stale or invalid."}))
}

/// Whether a session has ended with the fan proven to be back with the firmware.
fn freed(state: &Map<String, Value>) -> bool {
    state.get("kind") == Some(&json!("closed")) && state.get("automatic") == Some(&json!(true))
}

fn invalid(text: &str) -> Error {
    Error::new(dk::INVALID, text)
}

/// Fan control, as a module.
pub struct Fan(Rc<Control>);

impl Fan {
    /// The module.
    pub fn new(_env: &Env) -> Self {
        Self::with(console())
    }

    fn with(hardware: Arc<dyn Hardware>) -> Self {
        Self(Rc::new(Control {
            hardware,
            changing: Mutex::new(()),
            closing: Cell::new(false),
            client: RefCell::default(),
            monitor: RefCell::default(),
            monitoring: Cell::new(false),
            owed: Cell::new(None),
            store: RefCell::default(),
            now: RefCell::default(),
        }))
    }
}

struct Control {
    hardware: Arc<dyn Hardware>,
    /// Held while the settings or the session change.
    changing: Mutex<()>,
    closing: Cell<bool>,
    client: RefCell<Option<Arc<dyn Watchdog>>>,
    monitor: RefCell<Option<Monitor>>,
    /// False once the monitor gave up (or never ran).
    monitoring: Cell<bool>,
    /// Since when an old duty of ours may still be set; `None` once its release is proven.
    owed: Cell<Option<f64>>,
    store: RefCell<Option<Store>>,
    now: RefCell<Now>,
}

#[derive(Default)]
struct Now {
    settings: Settings,
    loaded: bool,
    /// The saved settings cannot be read: the fan stays off until the user saves a curve.
    unreadable: bool,
    supported: bool,
    error: String,
    /// What the session was told last.
    applied: Option<(bool, Curve)>,
    /// The power preset whose own curve is in use.
    preset: Option<String>,
}

impl Control {
    fn client(&self) -> Option<Arc<dyn Watchdog>> {
        self.client.borrow().clone()
    }

    fn snapshot(&self) -> Option<Map<String, Value>> {
        self.client().map(|client| client.snapshot())
    }

    fn enabled(&self) -> bool {
        self.now.borrow().settings.enabled
    }

    fn set_error(&self, error: impl Into<String>) {
        self.now.borrow_mut().error = error.into();
    }

    fn forget_applied(&self) {
        self.now.borrow_mut().applied = None;
    }

    /// The settings with the next revision.
    fn revised(&self, change: impl FnOnce(&mut Settings)) -> Settings {
        let mut settings = self.now.borrow().settings.clone();
        settings.revision = settings.revision.saturating_add(1);
        change(&mut settings);
        settings
    }

    /// The settings with the fan turned off by an error, which the next start still shows.
    fn stopped(&self, reason: &str) -> Settings {
        self.revised(|settings| {
            settings.enabled = false;
            settings.stopped = reason.into();
        })
    }

    async fn load(&self, op: &Op) {
        let known = self.store.borrow().clone();
        let read = op.blocking(move |op| {
            let store =
                known.unwrap_or_else(|| Store::open(&op.diag, &op.env.settings, "fan_settings"));
            let settings = match store.lost() {
                Some(lost) => Err(invalid(&lost)),
                None => store.get("state").and_then(|state| match state {
                    None | Some(Value::Null) => Ok(Settings::default()),
                    Some(state) => Settings::parse(&state),
                }),
            };
            Ok((store, settings))
        });
        let settings = match read.await {
            Ok((store, settings)) => {
                *self.store.borrow_mut() = Some(store);
                settings
            }
            Err(error) => Err(error),
        };
        let mut now = self.now.borrow_mut();
        now.loaded = true;
        now.unreadable = settings.is_err();
        match settings {
            Ok(settings) => {
                now.settings = settings;
                settings_ready(op);
            }
            Err(error) => {
                now.settings = Settings::default();
                now.error = shown(&error);
                op.transition("settings", "unavailable")
                    .warning()
                    .error(&error)
                    .with(Key::Store, "fan_settings")
                    .with(Key::Pending, true)
                    .log();
            }
        }
    }

    async fn ensure_loaded(&self, op: &Op) {
        if !self.now.borrow().loaded {
            self.load(op).await;
        }
    }

    async fn persist(&self, op: &Op, settings: Settings) -> Result<(), Error> {
        let store = self.store.borrow().clone();
        let store = store.ok_or_else(|| fault("Fan settings are not available."))?;
        let value = settings.to_json();
        op.blocking(move |_| {
            store.set("state", value)?;
            store.commit()
        })
        .await?;
        let mut now = self.now.borrow_mut();
        now.settings = settings;
        now.unreadable = false;
        now.loaded = true;
        settings_ready(op);
        Ok(())
    }

    /// The curve to run, and the power preset it belongs to.
    fn selected(&self, env: &Env) -> (Curve, Option<String>) {
        let settings = &self.now.borrow().settings;
        let preset = env.power_preset.lock();
        let preset = preset.unwrap_or_else(PoisonError::into_inner).clone();
        let preset = preset.filter(|_| settings.assign);
        let assigned = preset.and_then(|name| Some((*settings.presets.get(&name)?, Some(name))));
        assigned.unwrap_or((settings.global, None))
    }

    fn check_open(&self) -> Result<(), Error> {
        match self.closing.get() {
            true => Err(fault("Fan Control is shutting down.")),
            false => Ok(()),
        }
    }

    /// Tell the session when the choice or the curve is another one now.
    async fn apply(&self, op: &Op) -> Result<(), Error> {
        self.check_open()?;
        let Some(client) = self.client() else {
            let error = self.now.borrow().error.clone();
            return Err(fault(match error.as_str() {
                "" => "Fan Control is unavailable.",
                error => error,
            }));
        };
        let (curve, preset) = self.selected(&op.env);
        let wanted = (self.enabled(), curve);
        if self.now.borrow().applied != Some(wanted) {
            op.blocking(move |_| client.configure(wanted.0, &curve))
                .await?;
            self.now.borrow_mut().applied = Some(wanted);
        }
        self.now.borrow_mut().preset = preset;
        Ok(())
    }

    /// Keep the saved choice going. `pending`: there is no session yet. Every start goes through all the checks of a
    /// first one.
    async fn watch(self: Rc<Self>, op: Op, mut pending: bool) -> Result<(), Error> {
        let mut retries: Vec<Instant> = vec![];
        let mut attempt = 0;
        loop {
            let wait = match pending {
                true => Duration::from_secs(BACKOFF_S[attempt.min(BACKOFF_S.len() - 1)]),
                false => POLL,
            };
            op.sleep(wait).await?;
            let _changing = self.changing.lock().await;
            if self.closing.get() || !self.enabled() {
                self.monitoring.set(false);
                return Ok(());
            }
            let step = match pending {
                true => self.start_session(&op).await,
                false => self.follow(&op).await,
            };
            let error = match step {
                Ok(()) => {
                    if pending {
                        (pending, attempt) = (false, 0);
                        self.set_error("");
                        op.event("control_resumed").with(Key::Stage, "rearm").log();
                    }
                    continue;
                }
                Err(error) => error,
            };
            let unstarted = self.client().is_none();
            let (outcome, reason) = self.end_session(&op, error).await;
            if self.closing.get() {
                return Ok(()); // a stop never changes the saved choice
            }
            if outcome == "retry" {
                retries.retain(|at| at.elapsed() < RETRY_WINDOW);
                retries.push(Instant::now());
            }
            let event = op.event("session_ended");
            let event = match outcome.as_str() {
                "pause" => event,
                _ => event.warning(),
            };
            event
                .with(Key::Outcome, &*outcome)
                .with(Key::Reason, &*reason)
                .with(Key::Count, retries.len())
                .log();
            if outcome == "fault" || retries.len() > RETRY_LIMIT {
                self.monitoring.set(false);
                let reason = match outcome.as_str() {
                    "fault" => reason,
                    _ => format!("Fan Control kept failing and was turned off: {reason}"),
                };
                self.save_off(&op, reason).await;
                if unstarted {
                    self.release_and_tell(&op, "start_failed").await;
                }
                drop(_changing);
                return match self.owed.get().is_some() {
                    true => self.keep_releasing(op).await,
                    false => Ok(()),
                };
            }
            let note = match outcome.as_str() {
                "pause" => "Fan Control paused; resuming automatically.",
                _ => "Fan controller restarted after an internal error.",
            };
            self.set_error(format!("{note} {reason}"));
            if pending {
                attempt += 1;
            }
            pending = true;
        }
    }

    async fn follow(&self, op: &Op) -> Result<(), Error> {
        if let Some(client) = self.client() {
            op.blocking(move |_| client.pump()).await?;
        }
        self.apply(op).await
    }

    fn begin_monitor(self: &Rc<Self>, op: &Op, pending: bool) {
        let me = self.clone();
        self.monitoring.set(true);
        let monitor = op.monitor(move |op| me.watch(op, pending));
        *self.monitor.borrow_mut() = Some(monitor);
    }

    /// End the session and prove that the firmware has the fan. Without that proof (the guardian and its backup both
    /// killed) the override may still be set, also over a warm reboot: a session that only releases frees it. `Some`:
    /// it had to, with the note about it.
    async fn close_client(&self, op: &Op) -> Result<Option<String>, Error> {
        let Err(error) = self.end_client(op).await else {
            return Ok(None);
        };
        if self.closing.get() {
            return Err(error); // a stop is quick; the next start of the plugin releases what is left
        }
        let error = shown(&error);
        if let Err(failed) = self.release_orphan(op, "session_end").await {
            return Err(fault(format!(
                "{error} {LEFTOVER_FAILED} {}",
                shown(&failed)
            )));
        }
        Ok(Some(format!("{error} {RELEASED}")))
    }

    /// `Ok`: there is no session, or it ended with the fan proven to be back.
    async fn end_client(&self, op: &Op) -> Result<(), Error> {
        let Some(client) = self.client() else {
            return Ok(());
        };
        let (since, closed) = (self.hardware.now(), client.clone());
        let ended = op.blocking(move |_| closed.close()).await;
        // `Ok` alone is no proof: one that never started has nothing to end
        if freed(&client.snapshot()) {
            self.owed.set(None);
            self.tell_released();
        } else if ended.is_err() {
            self.owe(since);
        }
        ended
    }

    fn owe(&self, since: f64) {
        self.owed.set(self.owed.get().or(Some(since)));
    }

    /// The firmware has the fan: nothing is owed, and a dead session is not asked for its proof again.
    fn proven(&self) {
        self.owed.set(None);
        self.client.borrow_mut().take_if(|client| client.gone());
    }

    /// A session that only releases: its start takes the override back, its end proves it.
    async fn release_orphan(&self, op: &Op, stage: &str) -> Result<(), Error> {
        let (since, client) = (self.hardware.now(), self.hardware.watchdog());
        let released = op
            .blocking(move |op| {
                op.require(FAN_CONTROL)?;
                let started = client.start();
                match started {
                    // its start releases first: what failed after that takes nothing away from the proof
                    Err(error) if !freed(&client.snapshot()) => Err(error),
                    _ => client.close(),
                }
            })
            .await;
        match &released {
            Ok(()) => {
                self.owed.set(None);
                *self.client.borrow_mut() = None; // one without a proof needs none any more
            }
            Err(error) => {
                self.owe(since);
                op.event("orphan_release_failed")
                    .failure()
                    .error(error)
                    .with(Key::Stage, stage)
                    .log();
            }
        }
        released
    }

    /// How a session that failed with `error` counts, and why; by then the firmware has the fan, or it is a fault. Not
    /// so after a start that failed: an old duty may still be set.
    async fn end_session(&self, op: &Op, error: Error) -> (String, String) {
        let Some(client) = self.client() else {
            // a start that failed: there is no session to end
            return (outcome_of(&error).into(), shown(&error));
        };
        let text = |state: &Map<String, Value>, key: &str| {
            let text = state.get(key).and_then(Value::as_str);
            text.filter(|text| !text.is_empty()).map(str::to_owned)
        };
        let state = client.snapshot();
        // the guardian saw only a lost connection, whatever made us give it up
        let error = client.timeout().unwrap_or(error);
        let over = ["closed", "disconnected"].map(str::to_owned).map(Some);
        let ours = error.name() == TIMED_OUT || !over.contains(&text(&state, "kind"));
        let reason = text(&state, "error").unwrap_or_else(|| shown(&error));
        let unproven = match self.close_client(op).await {
            Ok(None) => None,
            Ok(Some(note)) => Some(note),
            Err(failed) => Some(shown(&failed)),
        };
        if let Some(note) = unproven {
            let reason = match note.starts_with(&reason) {
                true => note,
                false => format!("{reason} {note}"),
            };
            return ("fault".into(), reason);
        }
        if ours {
            return (outcome_of(&error).into(), shown(&error));
        }
        let state = client.snapshot();
        (
            text(&state, "outcome").unwrap_or_else(|| "fault".into()),
            text(&state, "error").unwrap_or(reason),
        )
    }

    /// The fan stays off from now on, also when that cannot be saved.
    async fn save_off(&self, op: &Op, mut reason: String) {
        let off = self.stopped(&reason);
        self.forget_applied();
        if let Err(error) = self.persist(op, off.clone()).await {
            self.now.borrow_mut().settings = off;
            reason = format!("{reason} {}", shown(&error));
        }
        self.set_error(&*reason);
        op.event("control_fault")
            .failure()
            .with(Key::Stage, "monitor")
            .with(Key::Enabled, false)
            .with(Key::Reason, reason)
            .log();
    }

    async fn start_session(&self, op: &Op) -> Result<(), Error> {
        self.check_open()?;
        self.end_client(op).await?;
        self.check_open()?;
        let client = self.hardware.watchdog();
        *self.client.borrow_mut() = Some(client.clone());
        self.forget_applied();
        let starting = client.clone();
        if let Err(error) = op
            .blocking(move |op| op.require(FAN_CONTROL).and_then(|()| starting.start()))
            .await
        {
            op.event("watchdog_start_failed")
                .failure()
                .error(&error)
                .with(Key::Stage, "readiness")
                .with(Key::Outcome, outcome_of(&error))
                .with(Key::Returncode, client.returncode())
                .log();
            *self.client.borrow_mut() = None;
            return Err(error);
        }
        self.owed.set(None); // its start releases what was left
        op.event("watchdog_ready")
            .with(Key::Stage, "readiness")
            .log();
        self.apply(op).await
    }

    fn live(&self) -> bool {
        let kind = self.snapshot().and_then(|state| state.get("kind").cloned());
        let live = ["ready", "configured", "telemetry"].map(|kind| Some(json!(kind)));
        self.monitoring.get() && live.contains(&kind)
    }

    async fn stop_monitor(&self) {
        self.monitoring.set(false);
        let monitor = self.monitor.borrow_mut().take();
        if let Some(monitor) = monitor {
            monitor.stop().await;
        }
    }

    /// No monitor and no session any more, the firmware proven to have the fan. The caller holds `changing`.
    async fn shutdown(&self, op: &Op) -> Result<(), Error> {
        self.stop_monitor().await;
        self.forget_applied();
        self.end_client(op).await
    }

    async fn begin(self: &Rc<Self>, op: &Op) {
        self.closing.set(op.stopped());
        {
            // the panel may ask, and so read them, at the same time
            let _changing = self.changing.lock().await;
            self.set_error("");
            self.load(op).await;
            let mut now = self.now.borrow_mut();
            if now.error.is_empty() {
                now.error = now.settings.stopped.clone();
            }
        }
        if let Err(error) = op.require(FAN_CONTROL) {
            return self.set_error(shown(&error)); // the core starts nothing on another console
        }
        let legacy = retire_legacy_guard(op).await;
        self.now.borrow_mut().supported = true;
        op.transition("availability", "supported")
            .with(Key::Supported, true)
            .log();
        if let Err(error) = self.resume_choice(op, legacy).await {
            self.set_error(shown(&error));
            op.event("startup_failed").failure().error(&error).log();
        }
    }

    async fn resume_choice(self: &Rc<Self>, op: &Op, legacy: bool) -> Result<(), Error> {
        if legacy {
            self.owe(self.hardware.now());
        }
        // what cannot be read stays as it is, and the fan off, until the user saves a curve
        if !self.now.borrow().unreadable && self.enabled() {
            let last = self.last_session(op).await?;
            if last.get("outcome") == Some(&json!("fault")) {
                // what went wrong in this boot counts more than the saved choice
                let reason = last.get("reason").and_then(Value::as_str);
                let reason = reason.filter(|reason| !reason.is_empty());
                let reason = reason.unwrap_or("Fan Control stopped after a fault.");
                self.save_off(op, reason.into()).await;
            } else {
                self.set_error("Resuming Fan Control after startup.");
                self.begin_monitor(op, true);
                return Ok(()); // its start releases what is left
            }
        }
        let _changing = self.changing.lock().await;
        if self.closing.get() || self.enabled() {
            return Ok(());
        }
        self.free_leftover(op, "startup").await;
        Ok(())
    }

    /// The fan is off, so no session will free it from what a killed one left: do it now, if need be with a few more
    /// tries.
    async fn free_leftover(self: &Rc<Self>, op: &Op, stage: &str) {
        self.release_and_tell(op, stage).await;
        self.release_later(op);
    }

    async fn release_and_tell(&self, op: &Op, stage: &str) {
        if self.closing.get() {
            return; // a stop is quick; the uninstall or the next start releases what is left
        }
        match self.release_leftover(op, stage).await {
            Ok(()) => self.tell_released(),
            Err(error) => {
                let before = self.now.borrow().error.clone();
                let before = before.split(LEFTOVER_FAILED).next().unwrap_or_default();
                let text = format!("{} {LEFTOVER_FAILED} {}", before.trim_end(), shown(&error));
                self.set_error(text.trim_start());
            }
        }
    }

    /// Once nothing is owed, the text no longer says that a release failed.
    fn tell_released(&self) {
        let error = self.now.borrow().error.clone();
        if self.owed.get().is_none()
            && let Some((before, _)) = error.split_once(LEFTOVER_FAILED)
        {
            self.set_error(match before {
                "" => String::new(),
                before => format!("{before}{RELEASED}"),
            });
        }
    }

    fn release_later(self: &Rc<Self>, op: &Op) {
        if self.owed.get().is_some() && !self.closing.get() {
            let me = self.clone();
            *self.monitor.borrow_mut() = Some(op.monitor(move |op| me.keep_releasing(op)));
        }
    }

    /// The fan is off and may still run at an old speed: a few more tries.
    /// shortcut: five within a minute, then only the next change, start or uninstall; more once one is seen to fail longer.
    async fn keep_releasing(self: Rc<Self>, op: Op) -> Result<(), Error> {
        for seconds in BACKOFF_S {
            op.sleep(Duration::from_secs(seconds)).await?;
            let _changing = self.changing.lock().await;
            if self.closing.get() || self.enabled() {
                return Ok(());
            }
            let _ = self.release_leftover(&op, "retry").await; // logged there
            if self.owed.get().is_none() {
                self.tell_released();
                return Ok(());
            }
        }
        Ok(())
    }

    /// After a change that failed and left the fan off.
    async fn free_after_failure(self: &Rc<Self>, op: &Op) {
        match self.client() {
            None => self.free_leftover(op, "start_failed").await,
            Some(_) => self.release_later(op), // its end was just tried
        }
    }

    async fn last_session(&self, op: &Op) -> Result<Map<String, Value>, Error> {
        let hardware = self.hardware.clone();
        op.blocking(move |_| Ok(hardware.last_session())).await
    }

    /// Give the fan back when a duty is set that nobody holds and that is surely ours, or when one that is ours may
    /// still be set because the fan cannot be read. Another fan tool (such as a plugin, which the look at the processes
    /// cannot tell) must not lose its own. What could not be released stays owed.
    async fn release_leftover(&self, op: &Op, stage: &str) -> Result<(), Error> {
        let last = self.last_session(op).await?;
        let released = last.get("automatic") == Some(&json!(true));
        let at = last.get("monotonic").and_then(Value::as_f64);
        if released && at >= self.owed.get() {
            self.proven(); // so what is set now is somebody else's
        } else if !released && !last.is_empty() {
            self.owe(self.hardware.now());
        }
        let ours = self.owed.get().is_some();
        let seen = self.read_automatic(op).await?;
        match seen.pointer("/ownership/state").and_then(Value::as_str) {
            Some("firmware_auto") => self.proven(),
            Some("foreign_owner") => {} // nothing is written beside another program
            _ if ours => return self.release_orphan(op, stage).await,
            Some("external_override") => op
                .event("foreign_override_left")
                .with(Key::Stage, stage)
                .log(),
            _ => {}
        }
        Ok(())
    }

    async fn read_automatic(&self, op: &Op) -> Result<Value, Error> {
        let hardware = self.hardware.clone();
        op.blocking(move |_| Ok(hardware.read_automatic())).await
    }

    async fn unload(&self, op: &Op) -> Result<(), Error> {
        self.withdraw_lease();
        self.stop_monitor().await;
        let _changing = self.changing.lock().await;
        self.end_client(op).await
    }

    /// The guardian releases the fan when the connection ends, whatever else the plugin still waits for.
    fn withdraw_lease(&self) {
        self.closing.set(true);
        if let Some(client) = self.client() {
            client.withdraw();
        }
    }

    async fn state(&self, op: &Op) -> Result<Value, Error> {
        if !self.now.borrow().loaded {
            let _changing = self.changing.lock().await;
            self.ensure_loaded(op).await;
        }
        let mut telemetry = self.snapshot();
        let unreadable = |error: &str| json!({"valid": false, "error": error});
        let active = |telemetry: &Option<Map<String, Value>>| {
            let telemetry = telemetry.as_ref();
            telemetry.is_some_and(|t| t.get("active") == Some(&json!(true)))
        };
        let readings = if !self.now.borrow().supported {
            unreadable("Fan Control unavailable on this platform.")
        } else if self.enabled() {
            match &telemetry {
                Some(sample) if active(&telemetry) => {
                    measured_readings(sample, "controller", self.hardware.now())
                }
                _ => unreadable("Waiting for fresh controller readings."),
            }
        } else if let Ok(_changing) = self.changing.try_lock() {
            let readings = self.read_automatic(op).await?;
            telemetry = self.snapshot();
            // the state only: its reason can name another program
            let state = readings.pointer("/ownership/state").and_then(Value::as_str);
            let state = state.unwrap_or("unavailable");
            let event = op.transition("ownership", state).baseline();
            match state {
                "firmware_auto" => event.log(),
                _ => event.warning().log(),
            }
            readings
        } else {
            // a release can take seconds; the panel does not wait for it
            unreadable("Fan control is changing; waiting for fresh readings.")
        };
        let ownership = match readings.get("ownership") {
            _ if readings["valid"] == true && active(&telemetry) => {
                json!({"blocked": false, "state": "companion", "reason": ""})
            }
            Some(ownership) => ownership.clone(),
            None => {
                let reason = readings.get("error").cloned();
                let reason = reason.unwrap_or_else(|| json!("Ownership has not been verified."));
                json!({"blocked": true, "state": "unavailable", "reason": reason})
            }
        };
        let now = self.now.borrow();
        let error = match (now.error.as_str(), &telemetry) {
            // once the fan is off, the error of a closed session is history; a fault keeps its own
            ("", Some(telemetry)) if now.settings.enabled => {
                telemetry.get("error").cloned().unwrap_or_default()
            }
            (error, _) => json!(error),
        };
        Ok(json!({
            "supported": now.supported, "settings": now.settings.to_json(),
            "readings": readings, "ownership": ownership, "needs_curve_review": now.unreadable, "error": error,
            "active_curve": now.preset.as_deref().unwrap_or("global"), "telemetry": telemetry,
            "limits": {"min_pct": policy::MIN_PCT, "last_min_pct": policy::LAST_MIN_PCT, "max_pct": policy::MAX_PCT,
                "step": 1, "hard_max": policy::HARD_MAX_C, "rpm_at_min": policy::RPM_AT_MIN,
                "rpm_per_pct": policy::RPM_PER_PCT},
            "presets": PRESETS,
            "templates": {"silent": policy::SILENT, "balanced": policy::BALANCED, "aggressive": policy::AGGRESSIVE},
        }))
    }

    async fn set_enabled(self: &Rc<Self>, op: &Op, enabled: bool) -> Result<(), Error> {
        let _changing = self.changing.lock().await;
        self.ensure_loaded(op).await;
        if enabled {
            self.may_enable(op).await?;
        }
        let wanted = self.revised(|settings| {
            settings.enabled = enabled;
            if enabled {
                settings.stopped.clear();
            }
        });
        let unstarted = self.client().is_none();
        if !enabled {
            // already now, so that the monitor starts nothing again even when the disk is full
            let mut now = self.now.borrow_mut();
            if now.settings.enabled {
                // notes about resuming belong to a fan that is on; a fault, which turned it off, keeps its reason
                now.error.clear();
            }
            now.settings = wanted.clone();
            now.applied = None;
        }
        let switched = match enabled {
            true => self.turn_on(op, wanted).await,
            false => self.turn_off(op, wanted).await,
        };
        let Err(error) = switched else {
            if !enabled && unstarted {
                self.free_leftover(op, "switched_off").await; // no session has done it
            }
            return Ok(());
        };
        self.set_error(shown(&error));
        if enabled {
            self.now.borrow_mut().settings.enabled = false;
            self.forget_applied();
            let off = self.stopped(&shown(&error));
            if !self.closing.get()
                && let Err(unsaved) = self.persist(op, off).await
            {
                let text = format!(" {}", shown(&unsaved));
                self.now.borrow_mut().error.push_str(&text);
            }
            let ended = self.shutdown(op).await;
            self.free_after_failure(op).await;
            ended?;
        } else {
            if let Err(open) = self.shutdown(op).await {
                let text = format!(" {}", shown(&open));
                self.now.borrow_mut().error.push_str(&text);
            }
            self.free_after_failure(op).await;
        }
        Err(error)
    }

    async fn may_enable(&self, op: &Op) -> Result<(), Error> {
        self.check_open()?;
        let error = self.now.borrow().error.clone();
        if !self.now.borrow().supported {
            return Err(fault(match error.as_str() {
                "" => "Unsupported fan platform.",
                error => error,
            }));
        }
        if self.now.borrow().unreadable {
            return Err(fault(
                "Review and save a valid curve before enabling Fan Control.",
            ));
        }
        let active = self
            .snapshot()
            .and_then(|state| state.get("active").cloned());
        if active == Some(json!(true)) {
            return Ok(());
        }
        let seen = self.read_automatic(op).await?;
        if seen.pointer("/ownership/blocked") == Some(&json!(false)) {
            return Ok(());
        }
        let reason = seen.pointer("/ownership/reason").and_then(Value::as_str);
        let reason = reason.filter(|reason| !reason.is_empty());
        Err(fault(
            reason.unwrap_or("Fresh exclusive fan ownership is required."),
        ))
    }

    async fn turn_on(self: &Rc<Self>, op: &Op, wanted: Settings) -> Result<(), Error> {
        self.persist(op, wanted).await?;
        if self.live() {
            self.apply(op).await?;
        } else {
            // in place of a start that is still pending, with a new budget of retries
            self.set_error("");
            if let Err(error) = self.shutdown(op).await {
                // A session that died without a proof of its release must not block every later one. The new guardian
                // gets the fan only when no backup holds it any more, and its own start releases what is left.
                if !self.client().is_some_and(|client| client.gone()) {
                    return Err(error);
                }
                *self.client.borrow_mut() = None;
            }
            self.start_session(op).await?;
            self.begin_monitor(op, false);
        }
        self.set_error("");
        Ok(())
    }

    async fn turn_off(&self, op: &Op, wanted: Settings) -> Result<(), Error> {
        let readable = !self.now.borrow().unreadable;
        if let Some(client) = self.client() {
            let (asked, curve) = (client.clone(), wanted.global);
            let released = op.blocking(move |_| match asked.connected() {
                true => asked.configure(false, &curve),
                false if asked.snapshot().get("automatic") == Some(&json!(true)) => Ok(()),
                false => asked.close(),
            });
            if let Err(error) = released.await {
                // a guardian that does not answer: release and prove it some other way
                let note = match self.close_client(op).await {
                    Ok(note) => note,
                    Err(unproven) => {
                        if readable {
                            self.persist(op, wanted).await?; // off also after the next start
                        }
                        return Err(unproven);
                    }
                };
                let state = client.snapshot();
                let reason = state.get("error").and_then(Value::as_str);
                let reason = reason.filter(|reason| !reason.is_empty());
                let reason = reason.map_or_else(|| shown(&error), str::to_owned);
                self.set_error(note.unwrap_or(reason));
            }
        }
        if readable {
            self.persist(op, wanted).await?;
        }
        // nothing owns the fan, reads sensors or waits while the fan is off
        self.shutdown(op).await
    }

    fn check_revision(&self, expected: &Value, text: &str) -> Result<(), Error> {
        match expected.as_i64() == Some(self.now.borrow().settings.revision) {
            true => Ok(()),
            false => Err(invalid(text)),
        }
    }

    async fn save_curve(
        &self,
        op: &Op,
        scope: &Value,
        curve: &Value,
        expected: &Value,
    ) -> Result<(), Error> {
        let scope = scope.as_str().unwrap_or_default();
        if scope != "global" && !PRESETS.contains(&scope) {
            return Err(invalid("Unknown curve scope."));
        }
        let curve = match curve.is_null() && scope != "global" {
            true => None,
            false => Some(validate_curve(curve)?),
        };
        let _changing = self.changing.lock().await;
        self.ensure_loaded(op).await;
        let text = "The curve changed elsewhere. Reload before saving.";
        self.check_revision(expected, text)?;
        let wanted = self.revised(|settings| match curve {
            Some(curve) if scope == "global" => settings.global = curve,
            Some(curve) => drop(settings.presets.insert(scope.into(), curve)),
            None => drop(settings.presets.remove(scope)),
        });
        let reviewed = self.now.borrow().unreadable;
        self.persist(op, wanted).await?;
        if reviewed && self.now.borrow().supported {
            self.set_error("");
        }
        match self.live() {
            true => self.apply(op).await,
            false => Ok(()),
        }
    }

    async fn save_assignment(
        self: &Rc<Self>,
        op: &Op,
        assign: &Value,
        expected: &Value,
    ) -> Result<(), Error> {
        let assign = assign.as_bool();
        let assign = assign.ok_or_else(|| invalid("TDP curve assignments must be a boolean."))?;
        let _changing = self.changing.lock().await;
        self.ensure_loaded(op).await;
        let text = "Fan settings changed elsewhere. Reload before changing assignments.";
        self.check_revision(expected, text)?;
        if self.now.borrow().unreadable {
            return Err(invalid(text));
        }
        let wanted = self.revised(|settings| settings.assign = assign);
        self.persist(op, wanted).await?;
        if !self.live() {
            self.now.borrow_mut().preset = None;
            return Ok(());
        }
        let Err(error) = self.apply(op).await else {
            return Ok(());
        };
        // the fan must not go on with the curve the user just left
        self.set_error(shown(&error));
        self.forget_applied();
        let off = self.stopped(&shown(&error));
        self.now.borrow_mut().settings = off.clone();
        let saved = self.persist(op, off).await;
        let ended = self.shutdown(op).await;
        self.free_after_failure(op).await;
        ended.and(saved)?;
        Err(error)
    }

    async fn call(self: &Rc<Self>, op: &Op, rpc: &str, args: Vec<Value>) -> Result<Value, Error> {
        let arg = |i: usize| args.get(i).unwrap_or(&Value::Null);
        match rpc {
            "fan_get_state" => {}
            "fan_set_enabled" => {
                let enabled = arg(0).as_bool();
                let enabled = enabled.ok_or_else(|| invalid("Enabled must be a boolean."))?;
                self.set_enabled(op, enabled).await?;
            }
            "fan_save_curve" => self.save_curve(op, arg(0), arg(1), arg(2)).await?,
            "fan_save_assignment_mode" => self.save_assignment(op, arg(0), arg(1)).await?,
            _ => return Err(not_implemented(rpc)),
        }
        self.state(op).await
    }
}

fn settings_ready(op: &Op) {
    op.transition("settings", "ready")
        .with(Key::Store, "fan_settings")
        .with(Key::Pending, false)
        .log();
}

/// 1.2.x guarded its manual mode with a timer that would set automatic mode under a running curve: stop it. Whether
/// there was one, or its folder: then a manual duty may be its own.
async fn retire_legacy_guard(op: &Op) -> bool {
    let folder = op.env.root.path(LEGACY_FOLDER);
    let mut found = folder.exists();
    let pattern = format!("{LEGACY_UNITS}*");
    let list = [
        "systemctl",
        "list-units",
        "--all",
        "--plain",
        "--no-legend",
        &pattern,
    ];
    let (programs, options) = (&op.env.programs, Options::default);
    let stopped = async {
        let listed = programs.run(&list, Duration::from_secs(5), options());
        let listed = listed.await?.stdout_text();
        let units = legacy_units(&listed);
        if !units.is_empty() {
            found = true;
            let stop = [&["systemctl", "stop"], &units[..]].concat();
            let limit = Duration::from_secs(10);
            programs.run(&stop, limit, options()).await?;
        }
        Ok::<_, Error>(())
    };
    if let Err(error) = stopped.await {
        op.event("legacy_guard_stop_failed")
            .warning()
            .error(&error)
            .log();
    }
    let _ = op
        .blocking(move |_| Ok(std::fs::remove_dir_all(folder).is_ok()))
        .await;
    found
}

/// The units of 1.2.x in a list of `systemctl`, which can begin a line with a mark.
fn legacy_units(listed: &str) -> Vec<&str> {
    let words = listed.split_whitespace();
    words.filter(|w| w.starts_with(LEGACY_UNITS)).collect()
}

impl Module for Fan {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            self.0.begin(&op).await;
            Ok(())
        })
    }

    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move {
            let answer = self.0.call(&op, rpc, args).await;
            answer.map_err(|error| match for_user(&error) {
                true => error.into_refusal(),
                false => error,
            })
        })
    }

    fn closing(&self) {
        self.0.withdraw_lease();
    }

    fn unload(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move { self.0.unload(&op).await })
    }

    /// `unload` gave the fan back, unless both processes had been killed: then nothing else would any more. The choice
    /// stays saved.
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move { self.0.release_leftover(&op, "uninstall").await })
    }
}
