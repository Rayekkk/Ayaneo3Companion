// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The core: what starts, stops and admits the modules, and what they are built on.
//!
//! # How to write a module
//!
//! A module is one file or folder of `src/` with a type that implements [`Module`] and `pub fn new(env: &Env) -> Self`.
//! The core alone decides when it runs.
//!
//! **Interface.** Everything runs on one thread, so a module keeps its state in `Cell`/`RefCell` (never borrowed across
//! an `.await`) and what its threads need in `Arc<Mutex<_>>`. The core never runs two of a module's `start`, `call` of a
//! change, `unload` and `uninstall` at once; its reads ([`crate::rpcs::Runs::Beside`]) and monitors run beside them. A
//! `call` gets its arguments with the defaults filled in, unchecked: check them. It answers a D2 answer
//! (`dk::rpc::ok`/`fail`, also with fields of its own), a plain value, which becomes the state, or `Value::Null`: the
//! whole state of the plugin ([`Core::state`]), as the panel expects of every change outside TDP and the fan. An error
//! made with [`dk::Error::refusal`] shows its text to the user; any other is "Unexpected error (...)", so use the first
//! for what the user can act on. `unload` may come after a failed start, without one, and twice.
//!
//! **Start.** Short (the panel shows "starting" meanwhile): what may wait for hardware, a download or silence goes into
//! a monitor that tries again. A module of `settings.json` ([`Name::shares_settings`]) is not started while those
//! settings are lost, until the user resets them.
//!
//! **Work and locks.** Each call carries an [`Op`]. Files and devices: `op.blocking(|op| ...)`, a thread that always
//! runs to its end, so half a change is never left because a caller went away. In it, hold `op.controller()?` around one
//! change of the controller and `op.firmware()?` around one exchange with the EC (`controller` first when both are
//! needed); never take another lock or wait while holding `firmware`. [`crate::ec`] takes `firmware` itself. Programs:
//! `op.env.programs`, with a time limit, from async code. Every write to hardware asks [`Op::require`] first.
//!
//! **Stop.** The core calls `closing` on every module, then has 4 s for all of them: each waits for its own running
//! change only, then `unload`s. So call `op.check()?` between the steps of anything that takes longer than a second and
//! wait with `op.sleep()`/`op.pause()`: they end at once. Keep the handles of `op.monitor(...)` and stop them in
//! `unload`.
//!
//! **Uninstall** also runs before every update, after `unload`, also for a module that never started: put the hardware
//! back as the system has it, keep the user's choices, and touch only what this plugin owns.
//!
//! **Settings.** `env.saved` is `settings.json`, shared: change it with [`Store::update`] and only to what the hardware
//! confirmed. TDP and the fan have stores of their own. Names and formats stay those of 1.5.0.
//!
//! **Log.** `op.event(...)`, `op.transition(...)`: see [`crate::diag`].
//!
//! **Tests.** Never the real `/sys` or `/dev`: take every path from `op.env.root`, which a test points at a
//! [`testing::Scratch`] folder, time from `op.env.clock`, which it moves, and programs from `op.env.programs`, which it
//! answers. Keep decisions in plain functions and put hardware that is no plain file behind a small trait the test
//! replaces. [`testing::run`] runs async tests, [`testing::env`] makes an [`Env`], [`testing::op`] an [`Op`].

pub mod active_app;
pub mod clock;
pub mod device;
pub mod life;
pub mod programs;
pub mod root;
pub mod store;
pub mod work;

#[cfg(test)]
pub mod testing;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use dk::{Error, Map, Value};

pub use clock::{Clock, ResumeWatch};
pub use life::Core;
pub use programs::Programs;
pub use root::Root;
pub use store::Store;
pub use work::{Monitor, Op};

use crate::diag::Diag;

/// The modules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Name {
    /// The battery and charge bypass.
    Power,
    /// Lighting, vibration, TM Guard, Magic Modules and key binding: all of the one controller.
    Controller,
    /// The speaker amplifiers' tuning.
    Audio,
    /// The OLED definition and the HDR brightness games read.
    Display,
    /// Power limits and CPU.
    Tdp,
    /// Fan curves.
    Fan,
}

impl Name {
    /// All of them.
    pub const ALL: [Name; 6] = [
        Name::Power,
        Name::Controller,
        Name::Audio,
        Name::Display,
        Name::Tdp,
        Name::Fan,
    ];

    /// Its name in the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Name::Power => "power",
            Name::Controller => "controller",
            Name::Audio => "audio",
            Name::Display => "display",
            Name::Tdp => "tdp",
            Name::Fan => "fan",
        }
    }

    /// Whether its choices are in `settings.json`; TDP and the fan have files of their own.
    pub fn shares_settings(self) -> bool {
        !matches!(self, Name::Tdp | Name::Fan)
    }
}

/// The console's (Decky's) user, never root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    /// Login name.
    pub name: String,
    /// Home folder.
    pub home: PathBuf,
    /// User id.
    pub uid: u32,
    /// Group id.
    pub gid: u32,
}

/// Sends an event to the panel.
pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// What the program gives every module. Clones share it.
#[derive(Clone)]
pub struct Env {
    /// Where `/sys`, `/proc` and the others are.
    pub root: Root,
    /// Monotonic time and suspend.
    pub clock: Clock,
    /// Other programs.
    pub programs: Programs,
    /// The event log.
    pub diag: Diag,
    /// Decky's folder for the plugin's settings.
    pub settings: PathBuf,
    /// `settings.json`, read by the core before a module starts.
    pub saved: Store,
    /// The installed plugin.
    pub plugin: PathBuf,
    /// Its version.
    pub version: String,
    /// The desktop user; `None` when Decky does not say who it is.
    pub account: Option<Account>,
    /// `(env.emit)("tdp_info", json!({...}))`: an event for the panel.
    pub emit: Emit,
    /// The power preset now in effect ("silent", "balanced"...), kept by TDP for the fan's assigned curves; `None`
    /// while TDP does not control the power.
    pub power_preset: Arc<Mutex<Option<String>>>,
    /// The hardware locks.
    pub(crate) shared: Arc<work::Shared>,
}

/// The future of a module's method: `Box::pin(async move { ... })`.
pub type Fut<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + 'a>>;

/// A part of the plugin. See the top of this file.
pub trait Module {
    /// Read the settings, take back what an earlier run left, apply the user's choices, begin monitors.
    fn start(&self, op: Op) -> Fut<'_, ()>;

    /// One of its calls, by name.
    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value>;

    /// Its fields of the plugin's state, from memory. Also before its start: then the defaults.
    fn state(&self) -> Map<String, Value> {
        Map::new()
    }

    /// The panel asks for the state: look at what may have changed outside the plugin (reads only, no command to a
    /// device). An error is logged, the last state answered.
    fn look(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async { Ok(()) })
    }

    /// The user gives up settings of its own file that are lost, so that it can start; refused when they are not.
    fn reset_settings(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async { Err(Error::refusal(NOTHING_LOST)) })
    }

    /// A stop was announced: what must not wait for the running call (the fan's lease, a download). Returns at once.
    fn closing(&self) {}

    /// End monitors and put back what may not outlive the plugin.
    fn unload(&self, op: Op) -> Fut<'_, ()>;

    /// Give the hardware back for good (also before every update). The user's choices stay saved.
    fn uninstall(&self, op: Op) -> Fut<'_, ()>;
}

/// Why settings are not reset.
pub const NOTHING_LOST: &str = "The settings are in order; there is nothing to reset.";

/// A name in the list of calls that its module does not answer.
pub fn not_implemented(what: &str) -> Error {
    Error::refusal(format!("{what} is not available in this build yet."))
}

/// The one argument of a switch, refused as in 1.5.0.
pub fn boolean(args: &[Value]) -> Result<bool, Error> {
    let value = args.first().and_then(Value::as_bool);
    value.ok_or_else(|| Error::new("ValueError", "Expected a boolean value").into_refusal())
}
