// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What every piece of a module's work carries ([`Op`]): the stop signal, the two hardware locks and the
//! count of running threads.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use dk::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use super::{Env, Name};
use crate::diag::{Diag, Event};

/// The class of work a stop ended early; it is no failure.
pub const STOPPED: &str = "StartStopped";
/// The longest wait for a hardware lock: far beyond the few seconds one slow firmware call takes.
pub(crate) const LOCK_LIMIT: Duration = Duration::from_secs(30);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A signal given once: the plugin stops, or a module's work has to end.
#[derive(Clone, Default)]
pub struct Stop(Arc<StopState>);

#[derive(Default)]
struct StopState {
    on: Mutex<bool>,
    changed: Condvar,
    notify: Notify,
}

impl Stop {
    /// Give it.
    pub fn request(&self) {
        *lock(&self.0.on) = true;
        self.0.changed.notify_all();
        self.0.notify.notify_waiters();
    }

    /// Whether it was given.
    pub fn requested(&self) -> bool {
        *lock(&self.0.on)
    }

    /// Until it is given.
    pub async fn wait(&self) {
        loop {
            let mut notified = std::pin::pin!(self.0.notify.notified());
            notified.as_mut().enable();
            if self.requested() {
                return;
            }
            notified.await;
        }
    }

    /// In a thread: sleep this long, or until it is given (then `true`).
    pub fn sleep(&self, time: Duration) -> bool {
        let wait = self
            .0
            .changed
            .wait_timeout_while(lock(&self.0.on), time, |on| !*on);
        *wait.unwrap_or_else(|e| e.into_inner()).0
    }
}

/// A lock for threads whose wait ends.
#[derive(Default)]
struct Gate {
    busy: Mutex<bool>,
    freed: Condvar,
}

/// A hardware lock held; dropping it frees it.
#[must_use]
pub struct Held<'a>(&'a Gate);

impl Gate {
    fn enter(&self, limit: Duration) -> Result<Held<'_>, Error> {
        let (mut busy, _) = self
            .freed
            .wait_timeout_while(lock(&self.busy), limit, |busy| *busy)
            .unwrap_or_else(|e| e.into_inner());
        if *busy {
            return Err(Error::new(
                "HardwareBusy",
                "The hardware did not answer in time. Try again.",
            )
            .into_refusal());
        }
        *busy = true;
        Ok(Held(self))
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        *lock(&self.0.busy) = false;
        self.0.freed.notify_one();
    }
}

/// How many threads work for a module.
#[derive(Default)]
struct Running {
    count: AtomicUsize,
    ended: Notify,
}

/// What all modules share; part of [`Env`].
#[derive(Default)]
pub struct Shared {
    firmware: Gate,
    controller: Gate,
    running: [Running; Name::ALL.len()],
    #[cfg(test)]
    pub trial: super::testing::trial::Trial,
}

impl Shared {
    /// The firmware lock for one read outside a module's operation (the device report, choosing the modules); refused
    /// after `limit`.
    pub fn firmware(&self, limit: Duration) -> Result<Held<'_>, Error> {
        self.firmware.enter(limit)
    }

    /// Until no thread works for the module.
    pub async fn drain(&self, module: Name) {
        let running = &self.running[module as usize];
        loop {
            let mut ended = std::pin::pin!(running.ended.notified());
            ended.as_mut().enable();
            if running.count.load(Ordering::SeqCst) == 0 {
                return;
            }
            ended.await;
        }
    }
}

/// One thread counted in [`Shared::running`] until it ends, also when nobody waits for it any more.
struct Counted(Arc<Shared>, Name);

impl Counted {
    fn new(shared: &Arc<Shared>, module: Name) -> Self {
        let running = &shared.running[module as usize];
        running.count.fetch_add(1, Ordering::SeqCst);
        Self(shared.clone(), module)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        let running = &self.0.running[self.1 as usize];
        running.count.fetch_sub(1, Ordering::SeqCst);
        running.ended.notify_waiters();
    }
}

/// Why a piece of work runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The module's start: after a stop it makes no further firmware call.
    Start,
    /// A call, a restored choice or a monitor: a stop ends it at its next [`Op::check`].
    Work,
    /// Giving the hardware back: a stop does not end it.
    Cleanup,
}

/// One piece of a module's work: pass it (or a clone) to everything that touches the hardware.
#[derive(Clone)]
pub struct Op {
    /// The module it works for.
    pub module: Name,
    /// Paths, clock, settings folder.
    pub env: Env,
    /// The log, with the RPC this belongs to.
    pub diag: Diag,
    kind: Kind,
    stop: Stop,
}

impl Op {
    pub(super) fn new(env: &Env, module: Name, kind: Kind, stop: &Stop) -> Self {
        Self {
            module,
            env: env.clone(),
            diag: env.diag.clone(),
            kind,
            stop: stop.clone(),
        }
    }

    pub(super) fn with_diag(self, diag: Diag) -> Self {
        Self { diag, ..self }
    }

    /// `Err` when a stop ends this work (never a cleanup). Call it between the steps of anything long.
    pub fn check(&self) -> Result<(), Error> {
        #[cfg(test)]
        self.env.shared.trial.point();
        match self.stopped() {
            true => Err(stopped()),
            false => Ok(()),
        }
    }

    /// Whether a stop ends this work.
    pub fn stopped(&self) -> bool {
        self.kind != Kind::Cleanup && self.stop.requested()
    }

    /// Whether the plugin is stopping, also for a cleanup.
    pub fn stopping(&self) -> bool {
        self.stop.requested()
    }

    /// Whether this is giving the hardware back: a stop does not end it.
    pub fn cleanup(&self) -> bool {
        self.kind == Kind::Cleanup
    }

    /// Ready when a stop ends this work, with the error it gives; never for a cleanup.
    pub async fn interrupted(&self) -> Error {
        if self.kind == Kind::Cleanup {
            return std::future::pending().await;
        }
        self.stop.wait().await;
        stopped()
    }

    /// For rolling back a half-finished hardware change: a stop does not refuse the restoration.
    pub fn rollback(&self) -> Self {
        Self {
            kind: Kind::Cleanup,
            ..self.clone()
        }
    }

    /// The lock around one exchange with the EC or the firmware (a read, write and confirmation of a register, an ACPI
    /// sysfs read). Innermost, in a thread ([`Op::blocking`]): never take another lock or wait for anything while it is
    /// held. A start that was stopped gets no further call: with the EC busy each can take seconds of the 5 s Decky
    /// gives a stop.
    pub fn firmware(&self) -> Result<Held<'_>, Error> {
        let held = self.env.shared.firmware(LOCK_LIMIT)?;
        #[cfg(test)]
        self.env.shared.trial.point();
        match self.kind == Kind::Start && self.stop.requested() {
            true => Err(stopped()),
            false => Ok(held),
        }
    }

    /// The lock around one change of the controller (its HID exchange, the power cycle around it, its button table):
    /// one command at a time, and no change between the steps of another. Innermost but for [`Op::firmware`], in a
    /// thread. An eject or a reset holds it for up to 20 s.
    pub fn controller(&self) -> Result<Held<'_>, Error> {
        self.env.shared.controller.enter(LOCK_LIMIT)
    }

    /// Run blocking work in a thread. It ends on its own also when the caller goes away, and the module is not
    /// unloaded before it has.
    pub async fn blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Op) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let op = self.clone();
        let counted = Counted::new(&self.env.shared, self.module);
        dk::blocking(move || {
            let _counted = counted;
            #[cfg(test)]
            op.env.shared.trial.thread();
            let result = work(&op);
            if let Err(error) = &result
                && error.name() != STOPPED
            {
                op.event("worker_failed")
                    .warning()
                    .error(error)
                    .repeat()
                    .log();
            }
            result
        })
        .await
    }

    /// In a thread: wait between two steps; `Err` as soon as a stop ends this work.
    pub fn pause(&self, time: Duration) -> Result<(), Error> {
        match self.kind == Kind::Cleanup || self.env.clock.is_fake() {
            true => self.env.clock.wait(time),
            false => drop(self.stop.sleep(time)),
        }
        self.check()
    }

    /// The same in async code.
    pub async fn sleep(&self, time: Duration) -> Result<(), Error> {
        let sleep = tokio::time::sleep(time);
        match self.kind {
            Kind::Cleanup => sleep.await,
            _ => {
                tokio::select! { _ = sleep => {}, _ = self.stop.wait() => {} }
            }
        }
        self.check()
    }

    /// A task that lives beside the calls (a drift check, a device watch). Keep the handle: [`Monitor::stop`] in
    /// `unload` ends it at its next await, and dropping it does too.
    pub fn monitor<F: Future<Output = Result<(), Error>> + 'static>(
        &self,
        task: impl FnOnce(Op) -> F,
    ) -> Monitor {
        let op = Self {
            kind: Kind::Work,
            diag: self.env.diag.clone(),
            ..self.clone()
        };
        let future = task(op.clone());
        let task = tokio::task::spawn_local(async move {
            if let Err(error) = future.await
                && error.name() != STOPPED
            {
                op.event("monitor_failed").failure().error(&error).log();
            }
        });
        Monitor(task)
    }

    /// An event of this module.
    pub fn event(&self, action: &str) -> Event {
        self.diag.event(self.module.as_str(), action)
    }

    /// A polled state of this module.
    pub fn transition(&self, action: &str, state: &str) -> Event {
        self.diag.transition(self.module.as_str(), action, state)
    }
}

pub(super) fn stopped() -> Error {
    Error::new(STOPPED, "Companion is stopping.").into_refusal()
}

/// A running [`Op::monitor`].
pub struct Monitor(JoinHandle<()>);

impl Monitor {
    /// Whether it has ended by itself.
    #[cfg(test)]
    pub fn ended(&self) -> bool {
        self.0.is_finished()
    }

    /// End it and wait until it has (a thread it waited for ends on its own).
    pub async fn stop(mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A task of the core that nobody waits for; a panic in it is logged.
pub(super) fn spawn(diag: &Diag, task: impl Future<Output = ()> + 'static) {
    let diag = diag.clone();
    let watched = tokio::task::spawn_local(task);
    tokio::task::spawn_local(async move {
        if watched.await.is_err() {
            diag.event("runtime", "background_task_failed")
                .failure()
                .error(&dk::panicked())
                .repeat()
                .log();
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::core::testing::{Scratch, env, op, run};

    #[test]
    fn hardware_calls_never_overlap_and_a_failed_one_frees_the_lock() {
        let env = env(&Scratch::new());
        let inside = Arc::new(AtomicUsize::new(0));
        let threads = [Name::Tdp, Name::Power, Name::Fan].map(|module| {
            let (op, inside) = (op(&env, module, Kind::Work).0, inside.clone());
            std::thread::spawn(move || {
                for _ in 0..50 {
                    let _held = op.firmware().unwrap();
                    assert_eq!(inside.fetch_add(1, Ordering::SeqCst), 0);
                    std::thread::yield_now();
                    inside.fetch_sub(1, Ordering::SeqCst);
                }
            })
        });
        for thread in threads {
            thread.join().unwrap();
        }
        let gate = Gate::default();
        let held = gate.enter(Duration::ZERO).unwrap();
        let busy = gate.enter(Duration::from_millis(5)).err().unwrap();
        assert!(busy.is_refusal() && busy.name() == "HardwareBusy");
        drop(held);
        assert!(gate.enter(Duration::ZERO).is_ok());
    }

    #[test]
    fn a_stop_ends_work_but_no_cleanup_and_a_stopped_start_gets_no_hardware() {
        let env = env(&Scratch::new());
        for (kind, goes_on, firmware) in [
            (Kind::Start, false, false),
            (Kind::Work, false, true),
            (Kind::Cleanup, true, true),
        ] {
            let (op, stop) = op(&env, Name::Tdp, kind);
            assert!(op.check().is_ok() && op.firmware().is_ok());
            stop.request();
            assert_eq!(op.check().is_ok(), goes_on, "{kind:?}");
            assert_eq!(op.pause(Duration::ZERO).is_ok(), goes_on, "{kind:?}");
            assert_eq!(op.firmware().is_ok(), firmware, "{kind:?}");
        }
    }

    #[test]
    fn a_stopped_monitor_has_ended_and_waits_end_with_the_stop() {
        struct Ends(Arc<AtomicUsize>);
        impl Drop for Ends {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        run(async {
            let env = env(&Scratch::new());
            let (work, stop) = op(&env, Name::Tdp, Kind::Work);
            let ended = Arc::new(AtomicUsize::new(0));
            let ends = Ends(ended.clone());
            let monitor = work.monitor(|op| async move {
                let _ends = ends;
                op.sleep(Duration::from_secs(3600)).await
            });
            tokio::task::yield_now().await;
            assert_eq!(ended.load(Ordering::SeqCst), 0);
            monitor.stop().await;
            assert_eq!(ended.load(Ordering::SeqCst), 1);

            let slept = std::time::Instant::now();
            assert!(!stop.sleep(Duration::from_millis(20)));
            assert!(slept.elapsed() >= Duration::from_millis(20));
            stop.request();
            assert!(stop.sleep(Duration::from_secs(60)));
            let began = tokio::time::Instant::now();
            let minute = Duration::from_secs(60);
            assert!(work.sleep(minute).await.is_err());
            assert_eq!(began.elapsed(), Duration::ZERO);
            // what gives the hardware back keeps its pauses
            let (cleanup, stop) = op(&env, Name::Tdp, Kind::Cleanup);
            stop.request();
            cleanup.sleep(minute).await.unwrap();
            assert!(began.elapsed() >= minute);
        });
    }

    #[test]
    fn a_thread_is_waited_for_also_when_its_caller_left() {
        run(async {
            let env = env(&Scratch::new());
            let (op, _) = op(&env, Name::Controller, Kind::Work);
            let ended = Arc::new(AtomicBool::new(false));
            let done = ended.clone();
            let mut work = Box::pin(op.blocking(move |_| {
                std::thread::sleep(Duration::from_millis(50));
                done.store(true, Ordering::SeqCst);
                Err::<(), _>(Error::new("ModeConflict", "Two modes."))
            }));
            tokio::select! { biased; _ = &mut work => panic!(), _ = std::future::ready(()) => {} }
            drop(work);
            env.shared.drain(Name::Controller).await;
            assert!(ended.load(Ordering::SeqCst));
            env.shared.drain(Name::Fan).await;
        });
    }

    #[test]
    fn a_monitor_ends_when_it_is_stopped_or_fails_with_an_event() {
        run(async {
            let env = env(&Scratch::new());
            let (op, stop) = op(&env, Name::Fan, Kind::Work);
            let ticks = std::rc::Rc::new(std::cell::Cell::new(0));
            let seen = ticks.clone();
            let monitor = op.monitor(|op| async move {
                loop {
                    op.sleep(Duration::from_secs(1)).await?;
                    seen.set(seen.get() + 1);
                }
            });
            tokio::time::sleep(Duration::from_millis(2500)).await;
            assert!(!monitor.ended());
            monitor.stop().await;
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!(ticks.get(), 2);
            let failing = op.monitor(|_| async { Err(Error::new("ModeConflict", "Two modes.")) });
            let stopped = op.monitor(|op| async move { op.sleep(Duration::from_secs(60)).await });
            stop.request();
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(failing.ended() && stopped.ended());
            assert_eq!(env.diag.records().len(), 1);
            let failed = env.diag.find("monitor_failed").unwrap();
            assert_eq!(failed["error"]["type"], "ModeConflict");
        });
    }

    #[test]
    fn a_stop_cuts_the_pause_of_work_but_not_of_a_cleanup() {
        let mut env = env(&Scratch::new());
        env.clock = crate::core::Clock::real();
        let pause = |kind, time| {
            let (op, stop) = op(&env, Name::Tdp, kind);
            stop.request();
            let began = std::time::Instant::now();
            let goes_on = op.pause(time).is_ok();
            (goes_on, began.elapsed())
        };
        let short = Duration::from_millis(20);
        let (goes_on, took) = pause(Kind::Cleanup, short);
        assert!(goes_on && took >= short);
        let long = Duration::from_secs(60);
        let (goes_on, took) = pause(Kind::Work, long);
        assert!(!goes_on && took < long);
    }

    #[test]
    fn a_monitor_ends_with_its_handle_and_logs_for_itself() {
        run(async {
            let env = env(&Scratch::new());
            let (work, _) = op(&env, Name::Fan, Kind::Work);
            let call = work.with_diag(env.diag.operation("decky", "fan_set_enabled"));
            call.event("asked").log();
            let monitor = call.monitor(|op| async move {
                loop {
                    op.event("tick").log();
                    op.sleep(Duration::from_secs(1)).await?;
                }
            });
            tokio::time::sleep(Duration::from_millis(1500)).await;
            drop(monitor);
            tokio::time::sleep(Duration::from_secs(5)).await;
            let records = env.diag.records();
            assert_eq!(records.len(), 3, "{records:?}");
            assert!(records[0]["operation_id"].is_string());
            // it outlives the call it began in
            assert!(records[1].get("operation_id").is_none());
        });
    }

    #[test]
    fn a_monitor_of_a_start_or_a_cleanup_is_plain_work() {
        use std::cell::Cell;
        use std::rc::Rc;
        run(async {
            let env = env(&Scratch::new());
            let (start, stop) = op(&env, Name::Tdp, Kind::Start);
            stop.request();
            let asked = Rc::new(Cell::new(None));
            let seen = asked.clone();
            let monitor = start.monitor(move |op| async move {
                seen.set(Some(op.firmware().is_ok()));
                Ok(())
            });
            tokio::task::yield_now().await;
            assert_eq!(
                asked.get(),
                Some(true),
                "a monitor started from a stopped start is not a start"
            );
            assert!(monitor.ended());
            monitor.stop().await;

            let (cleanup, stop) = op(&env, Name::Tdp, Kind::Cleanup);
            stop.request();
            let finished = Rc::new(Cell::new(false));
            let done = finished.clone();
            let monitor = cleanup.monitor(move |op| async move {
                op.sleep(Duration::from_secs(3600)).await?;
                done.set(true);
                Ok(())
            });
            tokio::task::yield_now().await;
            assert!(
                monitor.ended(),
                "a monitor does not keep the uninterrupted sleep of a cleanup"
            );
            assert!(!finished.get());
            monitor.stop().await;
        });
    }
}
