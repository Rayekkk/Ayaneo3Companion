// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The plugin's life: starting the modules, admitting calls, the state the panel gets, stopping.
//!
//! - All modules start at once: one that takes long (or fails) holds back only its own changes. What the hardware does
//!   one at a time is kept apart by the locks of [`super::Op`].
//! - `initializing` is said until every module of the shared settings had its turn.
//! - Lost settings start no module that uses them and refuse their changes until the user resets them
//!   (`reset_settings`); TDP and the fan have files of their own and go on.
//! - Stopping: Decky kills the plugin 5 s after it asked. Every module hears of the stop first, then all unload at once,
//!   each after its own running change only. What is not done within [`STOP_LIMIT`] is logged and left.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use dk::rpc::ok;
use dk::{Error, Map, Value, json};
use tokio::sync::{Mutex as Queue, Notify};
use tokio::time::{Instant, timeout_at};

use super::device;
use super::work::{Kind, Op, STOPPED, Stop, spawn};
use super::{Env, Module, NOTHING_LOST, Name, not_implemented};
use crate::diag::{Diag, Event, Key, shown};
use crate::rpcs::{Owner, Runs};
use crate::updates::Updates;

/// For everything; the rest of Decky's 5 s is for the uninstall step and the log.
pub const STOP_LIMIT: Duration = Duration::from_secs(4);
/// What the uninstall step gets even when the stop took all of that.
const UNINSTALL_LIMIT: Duration = Duration::from_millis(500);
/// The class of a call refused because the plugin is not open for it.
const CLOSED: &str = "AdmissionClosed";
/// Why a module is closed when its start failed for a reason the user cannot act on.
const NOT_STARTED: &str = "This part of the plugin could not start. Restart Decky to try again.";

/// A module and where it is in its life.
struct Slot {
    name: Name,
    module: Rc<dyn Module>,
    /// It starts: its changes are refused.
    starting: Cell<bool>,
    /// Its start worked.
    running: Cell<bool>,
    /// Why its start failed.
    failure: RefCell<Option<String>>,
    /// Held by whatever changes something in the module.
    queue: Queue<()>,
    /// The stop signal of its work.
    stop: Stop,
    /// Its unload ended.
    unloaded: Stop,
}

/// The plugin.
pub struct Core {
    /// What every module gets.
    pub env: Env,
    slots: Vec<Slot>,
    updates: Updates,
    /// `None` until the console is known.
    supported: Cell<Option<bool>>,
    /// What the machine calls itself.
    model: RefCell<String>,
    /// Why settings.json cannot be used, "" when it can.
    settings_error: RefCell<String>,
    /// The console and the settings are known: calls go on.
    known: Stop,
    closing: Stop,
    stop_by: Cell<Option<Instant>>,
    looking: Queue<()>,
    jobs: Cell<usize>,
    job_ended: Notify,
}

impl Core {
    /// The plugin with these modules, one for each [`Name`] in its order. Nothing runs before [`Core::start`].
    pub fn new(env: Env, modules: Vec<Rc<dyn Module>>) -> Rc<Self> {
        let slots = Name::ALL.into_iter().zip(modules);
        let slots = slots.map(|(name, module)| Slot {
            name,
            module,
            starting: Cell::new(true),
            running: Cell::default(),
            failure: RefCell::default(),
            queue: Queue::default(),
            stop: Stop::default(),
            unloaded: Stop::default(),
        });
        Rc::new(Self {
            slots: slots.collect(),
            updates: Updates::new(&env),
            supported: Cell::default(),
            model: RefCell::default(),
            settings_error: RefCell::default(),
            known: Stop::default(),
            closing: Stop::default(),
            stop_by: Cell::default(),
            looking: Queue::default(),
            jobs: Cell::default(),
            job_ended: Notify::default(),
            env,
        })
    }

    fn slot(&self, name: Name) -> &Slot {
        &self.slots[name as usize]
    }

    fn op(&self, name: Name, kind: Kind) -> Op {
        Op::new(&self.env, name, kind, &self.slot(name).stop)
    }

    /// An event of the plugin itself.
    fn event(&self, action: &str) -> Event {
        self.env.diag.event("plugin", action)
    }

    /// `_main`: find the console, read the settings, start the modules. It returns once all had their turn.
    pub async fn start(self: &Rc<Self>) {
        let env = self.env.clone();
        let found = dk::blocking(move || {
            env.diag.open();
            log_startup(&env);
            env.saved.load();
            Ok((
                device::supported(&env.root),
                device::model(&env.root),
                env.saved.problem().unwrap_or_default(),
            ))
        })
        .await;
        let (supported, model, problem) = found.unwrap_or_else(|error| {
            self.event("startup_failed").failure().error(&error).log();
            (false, String::new(), shown(&error)) // a bug: nothing is started
        });
        self.supported.set(Some(supported));
        *self.model.borrow_mut() = model;
        *self.settings_error.borrow_mut() = problem;
        let lost = !self.settings_error.borrow().is_empty();
        let ready = |slot: &&Slot| supported && !(lost && slot.name.shares_settings());
        let names: Vec<Name> = self.slots.iter().filter(ready).map(|s| s.name).collect();
        for slot in &self.slots {
            slot.starting.set(names.contains(&slot.name));
        }
        self.known.request();
        self.start_modules(&names).await;
        let list = |pick: fn(&Slot) -> bool| {
            let names = self.slots.iter().filter(|s| pick(s));
            let names: Vec<&str> = names.map(|s| s.name.as_str()).collect();
            Some(names.join(",")).filter(|names| !names.is_empty())
        };
        self.event("startup_complete")
            .with(Key::Supported, supported)
            .with(Key::Ready, list(|s| s.running.get()))
            .with(Key::Failed, list(|s| s.failure.borrow().is_some()))
            .log();
    }

    async fn start_modules(self: &Rc<Self>, names: &[Name]) {
        let started = names.iter().map(|name| {
            let (me, name) = (self.clone(), *name);
            aside(async move { me.start_module(name).await })
        });
        for done in started.collect::<Vec<_>>() {
            done.wait().await;
        }
    }

    async fn start_module(&self, name: Name) {
        let slot = self.slot(name);
        let _one = slot.queue.lock().await;
        if self.closing.requested() {
            return slot.starting.set(false);
        }
        let result = no_panic(slot.module.start(self.op(name, Kind::Start))).await;
        match &result {
            Ok(()) => slot.running.set(true),
            Err(error) if error.name() == STOPPED => {}
            Err(error) => {
                let text = match error.is_refusal() {
                    true => shown(error),
                    false => NOT_STARTED.to_owned(), // the log has the reason
                };
                *slot.failure.borrow_mut() = Some(text);
                let event = self.env.diag.event(name.as_str(), "module_start_failed");
                event.failure().error(error).log();
            }
        }
        slot.starting.set(false);
    }

    /// Whether a module of the shared settings still starts, or the console is not known yet.
    fn initializing(&self) -> bool {
        let mut slots = self.slots.iter();
        self.supported.get().is_none()
            || slots.any(|s| s.name.shares_settings() && s.starting.get())
    }

    /// What the panel shows outside TDP and the fan (`get_state`, and the answer of every change there).
    pub fn state(&self) -> Value {
        let mut state = json!({
            "supported": self.supported.get().unwrap_or_default(),
            "initializing": self.initializing(),
            "settings_error": *self.settings_error.borrow(),
            // one module that failed says so itself and leaves the others usable
            "startup_error": "",
            "device": *self.model.borrow(),
            "version": self.env.version,
        });
        let fields = state.as_object_mut().expect("an object");
        for slot in &self.slots {
            fields.extend(slot.module.state());
        }
        state
    }

    /// Answer a call in D2. The arguments are complete; `rpcs.rs` fills in the defaults. Once let in it runs to its end,
    /// also when the caller went away.
    pub async fn call(
        self: &Rc<Self>,
        owner: Owner,
        runs: Runs,
        rpc: &'static str,
        args: Vec<Value>,
    ) -> Result<Value, Error> {
        let log = CallLog::new(&self.env.diag, owner, runs, rpc);
        let (me, diag) = (self.clone(), log.diag.clone());
        let work = async move {
            me.known.wait().await;
            let _job = Job::new(&me);
            match owner {
                Owner::Plugin => me.own_call(rpc, &args).await,
                Owner::Module(name) => me.module_call(name, runs, rpc, args, diag).await,
            }
        };
        let done = tokio::task::spawn_local(work).await;
        let result = done.unwrap_or_else(|_| Err(Error::new("PanicException", "")));
        log.finished(&result);
        Ok(match result? {
            Value::Null => ok(Some(self.state())),
            answer if answer.get("ok").is_some_and(Value::is_boolean) => answer,
            state => ok(Some(state)),
        })
    }

    async fn module_call(
        &self,
        name: Name,
        runs: Runs,
        rpc: &'static str,
        args: Vec<Value>,
        diag: Diag,
    ) -> Result<Value, Error> {
        let slot = self.slot(name);
        let op = self.op(name, Kind::Work).with_diag(diag);
        if runs == Runs::Beside {
            self.admit_open()?;
            return no_panic(slot.module.call(op, rpc, args)).await;
        }
        self.admit(name)?;
        let _one = slot.queue.lock().await;
        self.admit(name)?; // it may have waited long
        no_panic(slot.module.call(op, rpc, args)).await
    }

    async fn own_call(self: &Rc<Self>, rpc: &'static str, args: &[Value]) -> Result<Value, Error> {
        match rpc {
            "get_version" => {
                let home = self.env.account.as_ref().map(|a| a.home.to_string_lossy());
                // saved files (the update) are shown as ~/… below it
                let home = home.unwrap_or_default();
                Ok(json!({"ok": true, "version": self.env.version, "home": home}))
            }
            "get_state" => {
                self.look().await;
                Ok(Value::Null)
            }
            "reset_settings" => self.reset_settings().await,
            "reset_tdp_settings" => self.reset_own_settings(Name::Tdp).await,
            "check_for_updates" | "perform_update" => {
                self.admit_open()?;
                self.updates.call(rpc, args).await
            }
            _ => Err(not_implemented(rpc)),
        }
    }

    /// Every running module looks at its hardware, all at once; a look that still runs is shared.
    async fn look(self: &Rc<Self>) {
        let Ok(_one) = self.looking.try_lock() else {
            drop(self.looking.lock().await);
            return;
        };
        if self.closing.requested() {
            return;
        }
        let looks = self.slots.iter().filter(|slot| slot.running.get());
        let looks = looks.map(|slot| {
            let (me, name) = (self.clone(), slot.name);
            aside(async move {
                let op = me.op(name, Kind::Work);
                if let Err(error) = no_panic(me.slot(name).module.look(op)).await
                    && error.name() != STOPPED
                {
                    let event = me.env.diag.event(name.as_str(), "look_failed");
                    event.warning().error(&error).repeat().log();
                }
            })
        });
        for done in looks.collect::<Vec<_>>() {
            done.wait().await;
        }
    }

    /// The user gives the lost settings up: the file begins anew (its damaged bytes stay beside it) and the modules that
    /// waited for it start.
    async fn reset_settings(self: &Rc<Self>) -> Result<Value, Error> {
        self.admit_open()?;
        if self.settings_error.borrow().is_empty() {
            return Err(Error::refusal(NOTHING_LOST));
        }
        let saved = self.env.saved.clone();
        // a disk that failed for a moment can be read again by now: then nothing is given up
        dk::blocking(move || match saved.problem() {
            Some(_) => saved.replace(Map::new()),
            None => Ok(()),
        })
        .await?;
        if self.settings_error.take().is_empty() {
            return Ok(Value::Null); // a second call at the same time already did it
        }
        self.event("settings_reset").warning().log();
        if self.supported.get() == Some(true) {
            let waiting = self.slots.iter().filter(|s| s.name.shares_settings());
            let waiting: Vec<Name> = waiting.map(|s| s.name).collect();
            for name in &waiting {
                self.slot(*name).starting.set(true);
            }
            let me = self.clone();
            spawn(
                &self.env.diag,
                async move { me.start_modules(&waiting).await },
            );
        }
        Ok(Value::Null)
    }

    /// The same for a module with a file of its own; it has started (or failed to) when this answers.
    async fn reset_own_settings(&self, name: Name) -> Result<Value, Error> {
        self.admit_open()?;
        if self.supported.get() != Some(true) {
            return Err(closed("This device is not an AYANEO 3"));
        }
        let slot = self.slot(name);
        {
            let _one = slot.queue.lock().await;
            self.admit_open()?;
            no_panic(slot.module.reset_settings(self.op(name, Kind::Work))).await?;
            slot.failure.take();
            slot.starting.set(true);
        }
        self.event("settings_reset").warning().log();
        self.start_module(name).await;
        match slot.failure.borrow().as_deref() {
            None => Ok(json!({"ok": true})),
            Some(failure) => Err(Error::refusal(failure)),
        }
    }

    fn admit_open(&self) -> Result<(), Error> {
        match self.closing.requested() {
            true => Err(closed("Plugin is shutting down")),
            false => Ok(()),
        }
    }

    /// Whether a change of the module may run now.
    fn admit(&self, name: Name) -> Result<(), Error> {
        self.admit_open()?;
        let slot = self.slot(name);
        let problem = self.settings_error.borrow();
        if name.shares_settings() && !problem.is_empty() {
            return Err(closed(&format!("Settings need recovery: {problem}")));
        }
        if self.supported.get() != Some(true) {
            return Err(closed("This device is not an AYANEO 3"));
        }
        if slot.starting.get() {
            return Err(closed("Plugin is still starting; try again shortly"));
        }
        match &*slot.failure.borrow() {
            None => Ok(()),
            Some(failure) => Err(closed(failure)),
        }
    }

    async fn wait_for_jobs(&self) {
        loop {
            let mut ended = std::pin::pin!(self.job_ended.notified());
            ended.as_mut().enable();
            if self.jobs.get() == 0 {
                return;
            }
            ended.await;
        }
    }

    /// `_unload`.
    pub async fn unload(self: &Rc<Self>) {
        self.event("shutdown_started").log();
        let deadline = Instant::now() + STOP_LIMIT;
        self.stop_by.set(Some(deadline));
        self.closing.request();
        for slot in &self.slots {
            slot.stop.request();
            slot.module.closing();
        }
        self.updates.close().await;
        let slots = self.slots.iter().map(|slot| {
            let (me, name) = (self.clone(), slot.name);
            spawn(&self.env.diag, async move {
                let slot = me.slot(name);
                let _one = slot.queue.lock().await;
                let result = no_panic(slot.module.unload(me.op(name, Kind::Cleanup))).await;
                me.env.shared.drain(name).await;
                slot.running.set(false);
                me.finish_stage(name, "_unload", result);
                slot.unloaded.request();
            });
            (name, slot.unloaded.clone())
        });
        let slots = slots.collect();
        self.wait_all(slots, deadline, "module_stop_timeout").await;
        let deadline = deadline.max(Instant::now() + Duration::from_millis(100));
        if timeout_at(deadline, self.wait_for_jobs()).await.is_err() {
            self.event("shutdown_calls_timeout").warning().log();
        }
        dk::plugin::info!("[ayaneo3companion] unloaded");
        self.event("shutdown_completed").log();
        // the file is written and closed, but a slow disk does not cost the uninstall step its time
        let diag = self.env.diag.clone();
        let close = dk::blocking(move || {
            diag.close();
            Ok(())
        });
        let _ = tokio::time::timeout(UNINSTALL_LIMIT, close).await;
    }

    /// `_uninstall`, also before every update: the hardware goes back to the system, the choices stay.
    pub async fn uninstall(self: &Rc<Self>) {
        if !self.closing.requested() {
            self.unload().await;
        }
        self.env.diag.reopen();
        self.event("uninstall_started").log();
        if self.supported.get() == Some(true) {
            let now = Instant::now();
            let deadline = self.stop_by.get().unwrap_or(now).max(now + UNINSTALL_LIMIT);
            let waits = self.slots.iter().map(|slot| {
                let (me, name) = (self.clone(), slot.name);
                let done = aside(async move {
                    let slot = me.slot(name);
                    slot.unloaded.wait().await; // never beside an unload that takes long
                    let _one = slot.queue.lock().await;
                    let op = me.op(name, Kind::Cleanup);
                    let result = no_panic(slot.module.uninstall(op)).await;
                    me.env.shared.drain(name).await;
                    me.finish_stage(name, "_uninstall", result);
                });
                (name, done)
            });
            let waits = waits.collect();
            self.wait_all(waits, deadline, "module_uninstall_timeout")
                .await;
        }
        self.event("uninstall_completed").log();
        dk::plugin::info!("[ayaneo3companion] uninstalled");
        self.env.diag.close();
    }

    fn finish_stage(&self, name: Name, stage: &str, result: Result<(), Error>) {
        if let Err(error) = result {
            let event = self.env.diag.event(name.as_str(), "module_stage_failed");
            event.failure().with(Key::Stage, stage).error(&error).log();
        }
    }

    /// Those of `waits` that did not end until `deadline`, with an event that names them.
    async fn wait_all(&self, waits: Vec<(Name, Stop)>, deadline: Instant, event: &str) {
        let mut late = vec![];
        for (name, done) in waits {
            if timeout_at(deadline, done.wait()).await.is_err() {
                late.push(name.as_str());
            }
        }
        if !late.is_empty() {
            let event = self.event(event).warning();
            event.with(Key::Modules, late.join(",")).log();
        }
    }
}

fn closed(text: &str) -> Error {
    Error::new(CLOSED, text).into_refusal()
}

/// A call, counted so that a stop can wait for it.
struct Job(Rc<Core>);

impl Job {
    fn new(core: &Rc<Core>) -> Self {
        core.jobs.set(core.jobs.get() + 1);
        Self(core.clone())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.0.jobs.set(self.0.jobs.get() - 1);
        self.0.job_ended.notify_waiters();
    }
}

/// Run a task beside this one; the signal says it ended, also by a panic.
fn aside(task: impl Future<Output = ()> + 'static) -> Stop {
    struct End(Stop);
    impl Drop for End {
        fn drop(&mut self) {
            self.0.request();
        }
    }
    let done = Stop::default();
    let ended = End(done.clone());
    tokio::task::spawn_local(async move {
        let _ended = ended;
        task.await;
    });
    done
}

/// A panic of a module's method is its error, so the core goes on.
async fn no_panic<T>(work: impl Future<Output = Result<T, Error>>) -> Result<T, Error> {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(move |cx| {
        let poll = std::panic::AssertUnwindSafe(|| work.as_mut().poll(cx));
        std::panic::catch_unwind(poll)
            .unwrap_or_else(|_| std::task::Poll::Ready(Err(Error::new("PanicException", ""))))
    })
    .await
}

/// What is logged about one call: a change when it starts and ends, a read only when it begins to fail or works again.
struct CallLog {
    diag: Diag,
    component: &'static str,
    quiet: bool,
    began: Instant,
}

impl CallLog {
    fn new(diag: &Diag, owner: Owner, runs: Runs, rpc: &str) -> Self {
        let component = match owner {
            Owner::Module(name) => name.as_str(),
            Owner::Plugin => "plugin",
        };
        let log = Self {
            diag: diag.operation("decky", rpc),
            component,
            quiet: runs == Runs::Beside,
            began: Instant::now(),
        };
        if !log.quiet {
            log.diag.event(component, "rpc_started").log();
        }
        log
    }

    fn event(&self, action: &str, outcome: &str) -> Event {
        let ms = (self.began.elapsed().as_secs_f64() * 10_000.0).round() / 10.0;
        self.diag
            .event(self.component, action)
            .with(Key::Outcome, outcome)
            .with(Key::DurationMs, ms)
    }

    fn finished(&self, result: &Result<Value, Error>) {
        let state = |state: &str| self.diag.transition(self.component, "rpc_health", state);
        let reason = "backend_reported_failure";
        let refused = |answer: &Value| answer.get("ok") == Some(&json!(false));
        match result {
            Err(error) if [CLOSED, STOPPED].contains(&error.name()) => {
                if !self.quiet {
                    let event = self.event("rpc_completed", "refused");
                    event.with(Key::Reason, "admission_closed").log();
                }
            }
            Err(error) if self.quiet => state("failed").warning().error(error).log(),
            Err(error) => {
                let event = self.event("rpc_failed", "not_confirmed");
                event.warning().error(error).log();
            }
            Ok(answer) if refused(answer) && self.quiet => {
                state("failed").warning().with(Key::Reason, reason).log()
            }
            Ok(answer) if refused(answer) => {
                let event = self.event("rpc_failed", "not_confirmed");
                event.warning().with(Key::Reason, reason).log();
            }
            Ok(_) if self.quiet => state("ok").baseline().log(),
            Ok(_) => self.event("rpc_completed", "succeeded").log(),
        }
    }
}

/// What a bug report needs first. The firmware versions come from the DMI, never from the EC.
fn log_startup(env: &Env) {
    let log_folder = dk::plugin::log_dir();
    let current = std::env::var_os("DECKY_PLUGIN_LOG");
    if let Some(folder) = log_folder
        && let Err(error) =
            crate::diag::rotate_decky_logs(&folder, current.as_deref().map(Path::new), 10)
    {
        let event = env.diag.event("plugin", "rotate_logs_failed");
        event.failure().error(&error).log();
    }
    dk::plugin::info!("[ayaneo3companion] startup v{}", env.version);
    env.diag
        .event("plugin", "startup")
        .with(Key::Version, env.version.as_str())
        .log();
    let text = |path: &str| env.root.text(path).ok().filter(|t| !t.is_empty());
    let release = std::fs::read_to_string(env.root.path("etc/os-release")).unwrap_or_default();
    let release = |key: &str| {
        release.lines().find_map(|line| {
            let value = line.strip_prefix(key)?.strip_prefix('=')?;
            Some(value.trim().trim_matches('"').to_owned()).filter(|v| !v.is_empty())
        })
    };
    let decky = std::env::var("DECKY_VERSION").ok();
    env.diag
        .event("plugin", "runtime")
        .with(Key::Kernel, text("proc/sys/kernel/osrelease"))
        .with(Key::Architecture, std::env::consts::ARCH)
        .with(Key::Model, text("sys/class/dmi/id/product_name"))
        .with(Key::Bios, text("sys/class/dmi/id/bios_version"))
        .with(Key::Ec, text("sys/class/dmi/id/ec_firmware_release"))
        .with(Key::Steamos, release("VERSION_ID"))
        .with(Key::SteamosBuild, release("BUILD_ID"))
        .with(Key::Decky, decky.filter(|v| !v.is_empty()))
        .log();
}

#[cfg(test)]
mod tests;
