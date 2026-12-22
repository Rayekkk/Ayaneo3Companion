// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The controller: lights, vibration, TM Guard, Magic Modules and the buttons LC, RC, LC1 and RC1.
//!
//! - [`protocol`]: the frames and the state report, as plain data; [`hid`] sends and reads them, [`evdev`] finds the
//!   input nodes.
//! - [`session`]: the controller held, and the steps every change is made of; [`calls`] are the user's changes.
//! - [`watch`]: the one monitor, which brings back what a TM press, a sleep, a module swap or the firmware changed.
//! - [`modules`], [`tm`]: what is known of the modules and of TM mode; [`buttons`]: InputPlumber's map;
//!   `hide`: the gamepad of TM mode, kept from Steam.
//!
//! Without a saved choice the plugin writes no lights and no vibration: it shows the controller's own, and a command
//! that has to carry them (an eject, a reset, the button table) carries exactly what the controller reports.

mod buttons;
mod calls;
mod evdev;
mod hid;
mod hide;
mod modules;
mod protocol;
mod session;
mod tm;
mod watch;

#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::sync::Arc;

use dk::rpc::{fail, ok};
use dk::{Error, Map, Value};

use self::hid::{Devices, System};
use self::hide::hide;
use self::modules::{Phase, Slot, slots};
use self::protocol::{Side, number};
use self::session::{Desk, State};
use crate::core::{Env, Fut, Module, Monitor, Op, boolean, device, not_implemented};
use crate::diag::shown;
use crate::ec::{self, Switch};

/// The module.
pub struct Controller {
    desk: Arc<Desk>,
    monitor: Cell<Option<Monitor>>,
}

impl Controller {
    /// Nothing is read from the controller yet.
    pub fn new(env: &Env) -> Self {
        Self::over(env, Box::new(System))
    }

    fn over(env: &Env, devices: Box<dyn Devices>) -> Self {
        let mut state = State {
            guard: true,
            guard_status: "Monitoring",
            ..State::default()
        };
        if !device::supported(&env.root) {
            state.supported = Some(false);
            state.error = "This device is not an AYANEO 3".to_owned();
        }
        Self {
            desk: Arc::new(Desk::new(devices, state)),
            monitor: Cell::default(),
        }
    }

    /// Run a change in a thread.
    async fn change<T: Send + 'static>(
        &self,
        op: &Op,
        change: impl FnOnce(&Op, &Desk) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let desk = self.desk.clone();
        op.blocking(move |op| change(op, &desk)).await
    }
}

/// The controller's power and the modules are told by the embedded controller; a kernel without a driver of its own
/// gets the signed one.
async fn prepare(op: &Op) {
    if let Err(error) = ec::prepare(op, Switch::ControllerPower).await {
        let event = op.event("ec_driver_unavailable").warning();
        event.error(&error).log();
    }
}

fn load(op: &Op, desk: &Desk) -> Result<(), Error> {
    let controller = op.env.saved.get("controller")?;
    let baseline = op.env.saved.get("controller_baseline")?;
    let guard = op.env.saved.get("tm_guard_enabled")?;
    let mut state = desk.state();
    state.load(controller.as_ref(), baseline.as_ref());
    state.guard = guard.and_then(|on| on.as_bool()) != Some(false);
    state.guard_status = if state.guard {
        "Monitoring"
    } else {
        "Disabled"
    };
    Ok(())
}

/// What can be seen without asking the controller anything.
fn look(op: &Op, desk: &Desk) -> Result<(), Error> {
    let before = desk.state().revision;
    let found = hid::find(&op.env.root);
    let present = ec::modules(op).ok();
    let button_fix = buttons::installed(op);
    let mut state = desk.state();
    if matches!(state.phase, Phase::Ejecting | Phase::Resetting) || state.revision != before {
        return Ok(()); // a session knows better
    }
    state.button_fix = button_fix;
    state.supported = Some(found.is_ok());
    state.error = found.as_ref().err().map(shown).unwrap_or_default();
    if found.is_err() {
        state.slots = Some([Slot::Unavailable; 2]);
    }
    state.modules_readable = present.is_some();
    if let Some(present) = present {
        state.present = Some(present);
        if !present.both() {
            state.slots = Some(slots(present));
        }
    }
    Ok(())
}

/// The panel sends the fields it changed.
fn fields(args: Vec<Value>) -> Result<Map<String, Value>, Error> {
    match args.into_iter().next() {
        Some(Value::Object(fields)) => Ok(fields),
        _ => Err(Error::refusal("Expected controller settings")),
    }
}

impl Module for Controller {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            self.change(&op, load).await?;
            let migrated = self.change(&op, calls::migrate_buttons).await;
            let restart = migrated.unwrap_or_else(|error| {
                let event = op.event("key_binding_not_restored").warning();
                event.error(&error).log();
                false
            });
            prepare(&op).await;
            hide(&op, &self.desk).await;
            self.look(op.clone()).await?;
            op.check()?;
            let desk = self.desk.clone();
            let monitor = op.monitor(|op| watch::watch(op, desk, restart));
            self.monitor.set(Some(monitor));
            Ok(())
        })
    }

    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move {
            let op = &op;
            match rpc {
                "set_controller" | "set_controller_with_vibration_feedback" => {
                    let fields = fields(args)?;
                    let feedback = rpc != "set_controller";
                    let change = move |op: &Op, desk: &Desk| {
                        calls::set_controller(op, desk, &fields, feedback)
                    };
                    self.change(op, change).await?;
                }
                "set_vibration_gain" => {
                    let percent = number(args.first())?.clamp(0, 100) as u8;
                    let change = move |op: &Op, desk: &Desk| calls::set_gain(op, desk, percent);
                    self.change(op, change).await?;
                }
                "test_vibration" => {
                    let ms = number(args.first())?;
                    let test = move |op: &Op, desk: &Desk| calls::test_vibration(op, desk, ms);
                    return Ok(match self.change(op, test).await {
                        Ok(()) => ok(None),
                        Err(error) => fail(shown(&error), None),
                    });
                }
                "eject_modules" => {
                    let side = Side::parse(args.first())?;
                    prepare(op).await;
                    let eject = move |op: &Op, desk: &Desk| calls::eject(op, desk, side);
                    self.change(op, eject).await?;
                }
                "reset_modules" => {
                    prepare(op).await;
                    self.change(op, calls::reset).await?;
                }
                "set_button_fix" => {
                    calls::set_button_fix(op, &self.desk, boolean(&args)?).await?;
                }
                "set_tm_guard" => {
                    let on = boolean(&args)?;
                    let change = move |op: &Op, desk: &Desk| calls::set_guard(op, desk, on);
                    self.change(op, change).await?;
                    hide(op, &self.desk).await;
                }
                _ => return Err(not_implemented(rpc)),
            }
            Ok(Value::Null)
        })
    }

    fn state(&self) -> Map<String, Value> {
        self.desk.state().fields()
    }

    fn look(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move { self.change(&op, look).await })
    }

    fn unload(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            self.desk.hide().close();
            if let Some(monitor) = self.monitor.take() {
                monitor.stop().await;
            }
            match device::supported(&op.env.root) {
                true => {
                    let powered = self.change(&op, calls::give_power).await;
                    hide(&op, &self.desk).await;
                    powered
                }
                false => Ok(()),
            }
        })
    }

    /// Also before every update. The key binding is undone only where this plugin set it: its files tell, or the saved
    /// choice when a system update replaced /etc.
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let files = self.change(&op, |op, _| {
                let chosen = op.env.saved.get("button_fix_enabled").ok().flatten();
                let chosen = chosen.and_then(|on| on.as_bool()) == Some(true);
                let owned = !buttons::owned(op).is_empty();
                Ok((chosen || owned, buttons::remove(op)))
            });
            let (set, removed) = files.await?;
            let restart = async {
                match removed {
                    // queued: what is left of the time is the controller's
                    Ok(true) => buttons::restart_input_plumber(&op, false).await,
                    removed => removed.map(drop),
                }
            };
            let give_back = self.change(&op, move |op, desk| calls::give_back(op, desk, set));
            let (restarted, given) = tokio::join!(restart, give_back);
            given.and(restarted)
        })
    }
}
