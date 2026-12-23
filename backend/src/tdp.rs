// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Power limits (SPL, SPPT, FPPT), CPU Boost and EPP, global and per game: the module's life, its loops and its calls.
//!
//! RyzenAdj is the only writer of the limits on this console. The SMU lowers SPL to 28 W on every charger change, so
//! the target is written again after each, and after a wake, several times over the next seconds. A start only looks at
//! the files: the download, the first write and every further try are the monitors', so no network holds the panel.

mod change;
mod control;
mod cpu;
mod draw;
mod edits;
mod helper;
mod io;
mod limits;
mod saved;
#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dk::net::Cancel;
use dk::rpc::ok;
use dk::{Error, Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::core::active_app::{DEFAULT_APP, app_id, app_id_or_none};
use crate::core::device::supported;
use crate::core::work::STOPPED;
use crate::core::{Env, Fut, Module, Monitor, Op, not_implemented};
use crate::diag::{Key, shown};
use change::answer;
use control::Control;
use cpu::UNSUPPORTED_MODEL;
use edits::{CpuScope, NewLimits};
use helper::{BINARY_SHA256, CANCELLED, Helper};
use io::{Io, RealIo};
use limits::{BOOST, EPP, label};
use saved::Saved;

/// The charger and a wake are looked for this often: until the battery's ceilings are written after an unplug, the
/// console can turn off under load.
const TICK: Duration = Duration::from_secs(1);
const PASS_EVERY: Duration = Duration::from_secs(5);
const INFO_EVERY: Duration = Duration::from_secs(2);
/// When the limits are looked at again after a charger change or a wake: the firmware's own come late.
const SETTLE_AT: [Duration; 4] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(11),
];
/// The waits between tries to fetch RyzenAdj; the last one repeats. At a start the Wi-Fi is often not there yet.
const FETCH_AGAIN: [Duration; 4] = [
    Duration::from_secs(15),
    Duration::from_secs(60),
    Duration::from_secs(5 * 60),
    Duration::from_secs(15 * 60),
];

/// The module.
pub struct Tdp {
    control: Rc<Control>,
    monitors: RefCell<Vec<Monitor>>,
    /// Ends a download when the module stops.
    cancel: RefCell<Cancel>,
    /// One download at a time.
    fetching: Rc<Mutex<()>>,
}

impl Tdp {
    /// Nothing is read yet.
    pub fn new(env: &Env) -> Self {
        Self::with(env, Arc::new(RealIo), BINARY_SHA256)
    }

    fn with(env: &Env, io: Arc<dyn Io>, helper_sha256: &str) -> Self {
        let helper = Helper::new(&env.root, helper_sha256);
        Self {
            control: Rc::new(Control::new(Saved::new(env, io), helper)),
            monitors: RefCell::default(),
            cancel: RefCell::default(),
            fetching: Rc::default(),
        }
    }
}

/// One pass; what goes wrong is logged once and tried again by the next.
async fn pass(op: &Op, control: &Control) -> Result<(), Error> {
    match control.pass(op).await {
        Ok(()) => op
            .transition("enforcement_loop", "running")
            .with(Key::Outcome, "cycle_complete")
            .baseline()
            .log(),
        Err(error) if error.name() == STOPPED => return Err(error),
        Err(error) => op
            .transition("enforcement_loop", "unavailable")
            .warning()
            .error(&error)
            .with(Key::Outcome, "unavailable")
            .log(),
    }
    Ok(())
}

/// Log what the next round of a loop tries again; a stop ends the loop.
fn go_on(op: &Op, result: Result<(), Error>, event: &str) -> Result<(), Error> {
    match result {
        Err(error) if error.name() == STOPPED => Err(error),
        Err(error) => {
            op.event(event).warning().error(&error).repeat().log();
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Keep what should run: a pass every five seconds and at once after a charger change or a wake, then the looks of
/// [`SETTLE_AT`].
async fn keep_loop(op: Op, control: Rc<Control>) -> Result<(), Error> {
    if control.inner().helper {
        go_on(&op, control.learn_readback(&op).await, "readback_unknown")?;
    }
    let mut pass_at = Instant::now();
    let mut looks: VecDeque<Instant> = VecDeque::new();
    loop {
        if Instant::now() < pass_at {
            let seen = control.now(&op).await.map(|now| control.note(&op, now.ac));
            go_on(&op, seen, "ac_poll_failed")?;
        }
        if control.take_hurry() || Instant::now() >= pass_at {
            pass(&op, &control).await?;
            pass_at = Instant::now() + PASS_EVERY;
        }
        if control.take_unsettled() {
            looks = SETTLE_AT.map(|after| Instant::now() + after).into();
        } else if looks.front().is_some_and(|at| *at <= Instant::now()) {
            looks.pop_front();
            go_on(&op, control.settle(&op).await, "ac_settle_failed")?;
        }
        let next = looks.front().copied().unwrap_or(pass_at).min(pass_at);
        let wait = next.saturating_duration_since(Instant::now());
        op.sleep(wait.min(TICK)).await?;
    }
}

/// Live values while the panel is open.
async fn info_loop(op: Op, control: Rc<Control>) -> Result<(), Error> {
    loop {
        op.sleep(INFO_EVERY).await?;
        if !control.panel_open(&op.env) {
            continue;
        }
        match control.refresh_info(&op).await {
            Ok(values) => {
                (op.env.emit)("tdp_info", json!({"ok": true, "values": values}));
                op.transition("info_stream", "available")
                    .with(Key::Outcome, "published")
                    .baseline()
                    .log();
            }
            Err(error) if error.name() == STOPPED => return Err(error),
            Err(error) => op
                .transition("info_stream", "unavailable")
                .warning()
                .error(&error)
                .with(Key::Outcome, "unavailable")
                .log(),
        }
    }
}

/// Have the verified RyzenAdj ready, downloaded if it must be.
async fn fetch(
    op: &Op,
    control: &Control,
    fetching: &Mutex<()>,
    cancel: &Cancel,
) -> Result<(), Error> {
    let _one = fetching.lock().await;
    if control.inner().helper {
        return Ok(()); // of the fetch this one waited for
    }
    match install(op, control, cancel).await {
        Ok(()) => {
            control.use_helper();
            op.transition("helper_ready", "True")
                .with(Key::Outcome, "verified")
                .log();
            Ok(())
        }
        Err(error) if cancel.is_cancelled() || error.name() == STOPPED => {
            op.event("helper_job")
                .with(Key::Outcome, "cancelled")
                .with(Key::Reason, "module_shutdown")
                .log();
            Err(Error::refusal(CANCELLED))
        }
        Err(error) => {
            control.inner().helper_error = shown(&error);
            op.transition("helper_ready", "False")
                .warning()
                .error(&error)
                .with(Key::Outcome, "deferred")
                .with(Key::Retryable, true)
                .log();
            Err(error)
        }
    }
}

async fn install(op: &Op, control: &Control, cancel: &Cancel) -> Result<(), Error> {
    let helper = control.helper.clone();
    let verified = op.blocking(move |op| {
        op.require("RyzenAdj")?;
        let verified = helper.verified();
        if !verified {
            helper.prepare()?;
        }
        Ok(verified)
    });
    if !verified.await? {
        let folder = control.helper.folder();
        let archive = control.saved.io.archive(folder, cancel.clone()).await;
        let archive = archive.map_err(|error| {
            Error::refusal(format!("RyzenAdj download failed: {}", shown(&error)))
        })?;
        let (helper, cancel) = (control.helper.clone(), cancel.clone());
        op.blocking(move |op| helper.install(op, archive, &cancel))
            .await?;
    }
    control.learn_readback(op).await
}

async fn fetch_loop(
    op: Op,
    control: Rc<Control>,
    fetching: Rc<Mutex<()>>,
    cancel: Cancel,
) -> Result<(), Error> {
    control.inner().fetching = true;
    let mut waits = FETCH_AGAIN.iter().peekable();
    while fetch(&op, &control, &fetching, &cancel).await.is_err() {
        op.check()?;
        let wait = waits.next_if(|wait| **wait != FETCH_AGAIN[3]);
        op.sleep(*wait.unwrap_or(&FETCH_AGAIN[3])).await?;
    }
    control.inner().fetching = false;
    Ok(())
}

/// A call's whole numbers; anything else is refused.
fn whole<const N: usize>(args: &[Value]) -> Option<[i64; N]> {
    let numbers: Option<Vec<i64>> = args.iter().take(N).map(Value::as_i64).collect();
    numbers?.try_into().ok()
}

/// The game the panel expects: `None` is one that is not valid, `Some(None)` no expectation.
fn expected_app(value: Option<&Value>) -> Option<Option<String>> {
    match value {
        None | Some(Value::Null) => Some(None),
        Some(value) => app_id_or_none(value).map(Some),
    }
}

/// `(app_id, ac_profile[, expected_app_id, stored])`
fn cpu_scope(args: &[Value]) -> CpuScope {
    let app = args.first().and_then(app_id_or_none);
    let ac_profile = args.get(1).and_then(Value::as_bool);
    let expected = expected_app(args.get(2));
    let stored = args.get(3).map_or(Some(false), Value::as_bool);
    let valid = app.is_some() && ac_profile.is_some() && expected.is_some() && stored.is_some();
    let global = app.as_deref().unwrap_or_default().is_empty();
    let for_game = ac_profile == Some(true) || stored == Some(true);
    CpuScope {
        app: app.unwrap_or_default(),
        ac_profile: ac_profile.unwrap_or_default(),
        expected: expected.flatten(),
        stored: stored.unwrap_or_default(),
        valid: valid && !(global && for_game),
    }
}

/// `(spl, sppt, fppt, app_id, preset_name, expected_app_id, stored)`
fn new_limits(args: &[Value]) -> Option<NewLimits> {
    let new = NewLimits {
        target: whole(args)?,
        app: app_id_or_none(args.get(3)?)?,
        preset: label(args.get(4)),
        expected: expected_app(args.get(5))?,
        stored: args.get(6)?.as_bool()?,
    };
    (!new.stored || !new.app.is_empty()).then_some(new)
}

/// `(app_id, spl, sppt, fppt, ac_separate, preset_name, stored)`
fn new_ac_profile(args: &[Value]) -> Option<(NewLimits, bool)> {
    let new = NewLimits {
        target: whole(args.get(1..)?)?,
        app: app_id(args.first()?)?,
        preset: label(args.get(5)),
        expected: None,
        stored: args.get(6)?.as_bool()?,
    };
    Some((new, args.get(4)?.as_bool()?))
}

impl Tdp {
    async fn answer(&self, op: &Op, rpc: &'static str, args: &[Value]) -> Result<Value, Error> {
        let control = &*self.control;
        let on = args.first().and_then(Value::as_bool);
        let app = args.first().and_then(app_id);
        let refused = |text: &str| Ok(answer(Err(text), Value::Null));
        match rpc {
            "is_ready" => {
                let known = op.blocking(|op| Ok(supported(&op.env.root))).await?;
                let inner = control.inner();
                let error = match known {
                    true => inner.setup_error.as_str(),
                    false => UNSUPPORTED_MODEL,
                };
                let lost = !inner.ready && control.saved.lost();
                Ok(json!({"ready": inner.ready, "error": error, "settings_lost": lost}))
            }
            "get_settings" => control.get_settings(op).await,
            "get_caps" => control.get_caps(op).await,
            "get_power_source" => Ok(json!({"ac": control.now(op).await?.ac})),
            "get_tdp_info" => Ok(control.get_tdp_info(op)),
            "get_game_profile" => match app {
                Some(app) => control.get_game_profile(&app),
                None => Ok(json!({
                    "exists": false,
                    "profile": {},
                    "ac_separate": false,
                    "ac_profile": {},
                    "error": "invalid app id",
                })),
            },
            "get_cpu_power_controls" => Ok(control.get_cpu(op, &cpu_scope(args)).await),
            "set_panel_active" => {
                let on = on.ok_or_else(|| Error::refusal("active must be a boolean"))?;
                control.inner().panel_at = on.then(|| op.env.clock.now());
                Ok(ok(None))
            }
            "set_active_app" => {
                let app = args.first().and_then(app_id_or_none);
                let app = app.ok_or_else(|| Error::refusal("invalid app id"))?;
                let follows = {
                    let mut inner = control.inner();
                    inner.reported_at = Some(op.env.clock.now());
                    inner.reported_app.clone_from(&app);
                    inner.game == if app == DEFAULT_APP { "" } else { &app }
                };
                // a game's target is applied with its start, not up to five seconds later
                if control.inner().ready && !follows {
                    pass(op, control).await?;
                }
                Ok(ok(None))
            }
            "set_cpu_boost" | "set_epp" => {
                let field = if rpc == "set_epp" { EPP } else { BOOST };
                let (value, scope) = args.split_first().unwrap_or((&Value::Null, &[]));
                Ok(control.set_cpu(op, field, value, &cpu_scope(scope)).await)
            }
            "retry_helper" => {
                let cancel = self.cancel.borrow().clone();
                match fetch(op, control, &self.fetching, &cancel).await {
                    Ok(()) => Ok(ok(None)),
                    Err(error) => refused(&shown(&error)),
                }
            }
            "set_advanced_tdp_control" => match on {
                Some(on) => control.set_advanced(op, on).await,
                None => refused("enabled must be a boolean"),
            },
            "set_plugin_enabled" => match on {
                Some(on) => control.set_enabled(op, on).await,
                None => refused("enabled must be a boolean"),
            },
            "set_game_ac_profile" => match new_ac_profile(args) {
                Some((new, separate)) => control.set_ac_profile(op, new, separate).await,
                None => refused("invalid profile request"),
            },
            "delete_game_profile" => match app {
                Some(app) => control.delete_profile(op, &app).await,
                None => refused("invalid app id"),
            },
            "set_game_profile_active" => match app.zip(args.get(1).and_then(Value::as_bool)) {
                Some((app, on)) => control.use_profile(op, &app, on).await,
                None => refused("invalid profile request"),
            },
            "reapply" => control.reapply(op).await,
            "apply_tdp" => match new_limits(args) {
                Some(new) => control.apply_tdp(op, new).await,
                None => refused("invalid TDP request"),
            },
            _ => Err(not_implemented(rpc)),
        }
    }
}

impl Module for Tdp {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let control = &self.control;
            let (saved, helper) = (control.saved.clone(), control.helper.clone());
            let prepared = op.blocking(move |op| {
                saved.prepare(op)?;
                Ok(helper.verified())
            });
            let verified = match prepared.await {
                Ok(verified) => verified,
                Err(error) => {
                    control.inner().setup_error = shown(&error);
                    return Err(error);
                }
            };
            op.check()?;
            let cancel = Cancel::new();
            self.cancel.replace(cancel.clone());
            control.begin(&op.env, verified);
            control.tell_preset(&op.env);
            let mut monitors = self.monitors.borrow_mut();
            let shared = control.clone();
            monitors.push(op.monitor(|op| keep_loop(op, shared)));
            let shared = control.clone();
            monitors.push(op.monitor(|op| info_loop(op, shared)));
            if !verified {
                let (shared, fetching) = (control.clone(), self.fetching.clone());
                monitors.push(op.monitor(|op| fetch_loop(op, shared, fetching, cancel)));
            }
            Ok(())
        })
    }

    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move { self.answer(&op, rpc, &args).await })
    }

    fn reset_settings(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let saved = self.control.saved.clone();
            op.blocking(move |op| saved.reset(&op.env)).await
        })
    }

    fn closing(&self) {
        self.cancel.borrow().cancel();
        self.control.inner().ready = false;
    }

    /// The limits stay as they are (deliberate: the firmware has none to hand back to).
    fn unload(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            self.closing();
            let _one = self.control.changes.lock().await; // never in the middle of a write
            for monitor in self.monitors.take() {
                monitor.stop().await;
            }
            self.control.tell_preset(&op.env);
            Ok(())
        })
    }

    /// The limits stay here too; CPU Boost and EPP go back to what the system had.
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let _one = self.control.changes.lock().await;
            let saved = self.control.saved.clone();
            op.blocking(move |op| saved.release(op)).await
        })
    }
}
