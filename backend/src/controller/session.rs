// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What the module knows ([`Desk`]), and the steps every change of the controller is made of ([`Session`]).
//!
//! A session is the controller lock held: the node is looked up and the saved choices are read inside it, so neither a
//! power cycle nor a newer choice can come between them and the write.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use dk::{Error, Map, Value, json};

use super::evdev::{Inputs, stale_pads, write_gain};
use super::hid::{self, ANSWER, ATTEMPTS, Devices, MOTORS, Node, Saved, Talk, Token};
use super::modules::{Phase, Slot, slots};
use super::protocol::{
    Action, CHECK, CUSTOM, Config, Frame, Look, Report, button_table, clear_rear_buttons,
};
use super::tm::Guard;
use crate::core::work::Held;
use crate::core::{Op, device};
use crate::diag::shown;
use crate::ec::{self, Switch};

/// Waits for a mode change or a module: longer each time.
pub const PATIENCE: [Duration; 4] = [
    Duration::from_millis(150),
    Duration::from_millis(350),
    Duration::from_millis(750),
    Duration::from_millis(1250),
];
const OFF: Duration = Duration::from_secs(2);
/// The gamepad is back about 1.5 s after its port was reset.
const PAD_RETURNS: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
/// In settings.json while the button table waits to be written.
pub const BUTTONS_DUE: &str = "button_table_pending";

/// What of the controller the user has chosen. Only that is ever written; the rest stays as the controller has it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owned {
    #[default]
    Nothing,
    /// The force feedback gain alone.
    Gain,
    Everything,
}

impl Owned {
    /// By `controller` in settings.json.
    pub fn of(saved: Option<&Value>) -> Self {
        let fields = saved.and_then(Value::as_object);
        let has = |key: &str| fields.is_some_and(|fields| fields.contains_key(key));
        let look = ["vibration", "rgb_mode", "color", "brightness"];
        match look.into_iter().any(has) {
            true => Self::Everything,
            false if has("ff_gain") => Self::Gain,
            false => Self::Nothing,
        }
    }
}

/// What the panel shows, and the choices in force.
#[derive(Default)]
pub struct State {
    pub config: Config,
    pub owned: Owned,
    /// `config` is what the controller reported (or the user's choice), not a default.
    pub known: bool,
    /// Nothing is chosen yet, and what the controller had before a change that could not be taken back: its report does
    /// not say it any more.
    pub original: Option<Config>,
    /// The vendor interface is there; `None`: nobody looked.
    pub supported: Option<bool>,
    pub error: String,
    /// It just got its power back, or gets it now: until it is there again, that is no failure.
    pub coming: bool,
    /// The embedded controller tells which modules are in.
    pub modules_readable: bool,
    pub phase: Phase,
    pub present: Option<ec::Modules>,
    pub slots: Option<[Slot; 2]>,
    pub button_fix: bool,
    pub guard: bool,
    pub guard_status: &'static str,
    pub recoveries: u32,
    /// The user changed TM Guard: look at the mode at once.
    pub check_now: bool,
    /// Counts what sessions found, so that a slow look from outside does not undo it.
    pub revision: u64,
}

impl State {
    /// The fields of `get_state`.
    pub fn fields(&self) -> Map<String, Value> {
        let connected = self.phase != Phase::Ejecting && self.present.is_none_or(ec::Modules::both);
        let found = self.supported != Some(false);
        // an ejected controller has no power and so no interface, and a reset is the way back
        let ejected = matches!(self.phase, Phase::Ejected | Phase::Detached);
        // no failure: the power is off on purpose or a module is out
        let absent = matches!(self.phase, Phase::Ejecting | Phase::Ejected)
            || !self.present.is_none_or(ec::Modules::both);
        let error = if absent || self.coming {
            ""
        } else {
            &self.error
        };
        let [left, right] = self.slots.unwrap_or([Slot::Detecting; 2]);
        let state = json!({
            "controller": self.config.json(),
            "controller_error": error,
            "button_fix_installed": self.button_fix,
            "module_eject_supported": self.modules_readable && found,
            "module_reset_supported": self.modules_readable && (found || ejected),
            "modules_reconnecting": self.phase != Phase::Ready,
            "modules_connected": connected,
            "module_left": left.json(true),
            "module_right": right.json(false),
            "tm_guard_enabled": self.guard,
            "tm_guard_status": self.guard_status,
            "tm_guard_recoveries": self.recoveries,
        });
        let mut fields = state.as_object().cloned().unwrap_or_default();
        if let Some(supported) = self.supported {
            fields.insert("controller_supported".into(), json!(supported));
        }
        fields
    }

    /// What of `config` goes to settings.json, and `controller_baseline` there.
    pub fn load(&mut self, saved: Option<&Value>, baseline: Option<&Value>) {
        self.owned = Owned::of(saved);
        self.known = self.owned == Owned::Everything;
        self.config = saved.map(Config::saved).unwrap_or_default();
        let baseline = baseline.filter(|found| found.is_object() && !self.known);
        self.original = baseline.map(Config::saved);
    }
}

/// What the sessions remember of the devices.
#[derive(Default)]
pub struct Memory {
    pub inputs: Inputs,
    pub node: Option<Node>,
    pub tm: Guard,
    /// Both modules were in when last seen.
    pub were_in: Option<bool>,
    /// The controller lost its power or a module: lights, vibration and modules start anew.
    pub restore: bool,
    /// Write the configuration also when the report already has it: after a sleep or a new node the LEDs may be dark.
    pub force: bool,
    pub identified: bool,
    /// TM mode can wipe the button table, so LC1 and RC1 send nothing until it is written again.
    pub buttons_pending: bool,
    /// The pad that has the gain.
    pub gain_on: Option<Token>,
    pub pad: Option<Token>,
    pub timing: super::watch::Timing,
}

/// Shared by the calls, the monitor and their threads.
pub struct Desk {
    pub devices: Box<dyn Devices>,
    state: Mutex<State>,
    memory: Mutex<Memory>,
    plumber: Mutex<super::hide::Plumber>,
    pending: Mutex<super::hide::Pending>,
    hide: super::hide::Hide,
}

impl Desk {
    pub fn new(devices: Box<dyn Devices>, state: State) -> Self {
        Self {
            devices,
            state: Mutex::new(state),
            memory: Mutex::default(),
            plumber: Mutex::default(),
            pending: Mutex::default(),
            hide: super::hide::Hide::default(),
        }
    }

    /// One change of the TM Guard rule at a time.
    pub fn hide(&self) -> &super::hide::Hide {
        &self.hide
    }

    /// Where InputPlumber runs.
    pub fn plumber(&self) -> MutexGuard<'_, super::hide::Plumber> {
        self.plumber.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The rule whose applying failed.
    pub fn pending(&self) -> MutexGuard<'_, super::hide::Pending> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Held for a moment only, never during an exchange.
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn refusal(text: impl Into<String>) -> Error {
    Error::refusal(text)
}

/// `error` after the old state was brought back, or with why it was not.
pub fn undone(error: &Error, failures: &[String], restored: &str, failed: &str) -> Error {
    refusal(match failures.is_empty() {
        true => format!("{}; {restored}", shown(error)),
        false => format!("{}; {failed}: {}", shown(error), failures.join("; ")),
    })
}

/// The controller, held.
pub struct Session<'a> {
    pub op: &'a Op,
    pub desk: &'a Desk,
    pub memory: MutexGuard<'a, Memory>,
    _held: Held<'a>,
}

impl<'a> Session<'a> {
    /// Wait for the controller (in a thread); refused on any other console, with a text that names the action.
    pub fn enter(op: &'a Op, desk: &'a Desk, action: &str) -> Result<Self, Error> {
        device::require(&op.env.root, action)?;
        let held = op.controller()?;
        Ok(Self {
            op,
            desk,
            memory: desk.memory.lock().unwrap_or_else(|e| e.into_inner()),
            _held: held,
        })
    }

    /// What the controller has now is not known: the monitor asks at its next look and writes the choices again.
    pub fn doubt(&mut self) {
        self.memory.force = true;
        self.memory.identified = false;
        self.memory.timing.ask_now();
    }

    /// The button table has to be written again. Saved too: a restart before that would leave LC1 and RC1 silent, because
    /// the files alone look right.
    pub fn buttons_due(&mut self) {
        self.memory.buttons_pending = true;
        if self.desk.state().button_fix {
            mark_buttons(self.op, true);
        }
    }

    /// It is written, or not wanted any more.
    pub fn buttons_done(&mut self) {
        self.memory.buttons_pending = false;
        mark_buttons(self.op, false);
    }

    /// Change what the panel shows.
    pub fn publish(&self, change: impl FnOnce(&mut State)) {
        let mut state = self.desk.state();
        state.revision += 1;
        change(&mut state);
    }

    pub fn now(&self) -> Duration {
        self.op.env.clock.now()
    }

    /// The vendor interface, opened.
    pub fn talk(&mut self) -> Result<Talk, Error> {
        if !self.memory.node.as_ref().is_some_and(Node::stands) {
            self.memory.node = None;
            self.memory.node = Some(hid::find(&self.op.env.root)?);
        }
        let node = self.memory.node.as_ref().expect("found above");
        Talk::open(self.op, &*self.desk.devices, node)
    }

    /// The same when the controller just got power: the interface takes a moment to appear.
    pub fn talk_within(&mut self, limit: Duration) -> Result<Talk, Error> {
        let deadline = self.now() + limit;
        loop {
            match self.talk() {
                Err(_) if self.now() < deadline => self.op.pause(POLL)?,
                result => return result,
            }
        }
    }

    /// Out of TM mode, confirmed by a report; the report then. `wait`: until the gamepad is back.
    /// deliberate: an arrow key held meanwhile stays in the controller's report until TM Guard, when it is on, cuts the
    /// power; with the guard off the plugin never does (docs/GUIDE.md, Troubleshooting).
    pub fn leave_tm_mode(
        &mut self,
        talk: &mut Talk,
        answer: Vec<u8>,
        wait: bool,
    ) -> Result<Vec<u8>, Error> {
        if !Report(&answer).in_tm_mode() {
            return Ok(answer);
        }
        talk.ask(&CUSTOM, "controller rejected custom mode")?;
        self.buttons_due();
        self.doubt();
        // a stop does not cut this: the gamepad would keep its TM identity
        let op = self.op.rollback();
        for delay in PATIENCE {
            op.pause(delay)?;
            let answer = talk.exchange(&CHECK, ANSWER, ATTEMPTS)?;
            if let Some(answer) = answer.filter(|answer| Report(answer).settled()) {
                self.memory.tm.switched();
                self.reset_stale_pad(wait)?;
                return Ok(answer);
            }
        }
        Err(refusal("controller did not enter custom mode"))
    }

    /// After a switch by command the gamepad keeps its TM identity, which works for no game, until its port is reset.
    pub fn reset_stale_pad(&mut self, wait: bool) -> Result<(), Error> {
        for pad in stale_pads(&self.op.env.root) {
            match self.desk.devices.reset_usb(&pad) {
                // gone between the look and the reset
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                // the reset worked: it came back as another device
                Err(error) if error.raw_os_error() != Some(19) => return Err(error.into()),
                _ => {}
            }
            self.op.event("gamepad_reset").log();
            // the button table is refused before the gamepad is back
            let deadline = self.now() + PAD_RETURNS;
            while wait && self.pad().is_none() && self.now() < deadline {
                self.op.pause(POLL)?;
            }
            break;
        }
        Ok(())
    }

    /// The internal gamepad now.
    pub fn pad(&mut self) -> Option<Node> {
        let desk = self.desk;
        let inputs = &mut self.memory.inputs;
        inputs.refresh(&self.op.env.root, &*desk.devices);
        inputs.pad().cloned()
    }

    /// Lights and vibration any frame has to carry: the user's, else exactly what the controller reports, or had before
    /// a change that could not be taken back. `answer` is its last report. Without any of them nothing may be sent.
    pub fn wanted(&self, talk: &mut Talk, mut answer: Vec<u8>) -> Result<Look, Error> {
        {
            let state = self.desk.state();
            if state.owned == Owned::Everything {
                return Ok(state.config.look());
            }
            if let Some(original) = state.original {
                return Ok(original.look());
            }
        }
        let mut waits = PATIENCE.into_iter();
        loop {
            let report = Report(&answer);
            if report.settled()
                && let Some(look) = report.look()
            {
                return Ok(look);
            }
            let wait = waits.next();
            self.op.pause(wait.ok_or_else(|| {
                refusal("the controller did not report its lighting and vibration; try again")
            })?)?;
            answer = talk.check()?;
        }
    }

    /// Show lights and vibration as reported while the user has not chosen any.
    pub fn take_over(&self, report: &Report) {
        if report.settled()
            && let Some(look) = report.look()
        {
            self.publish(|state| {
                if state.owned != Owned::Everything {
                    let look = state.original.map_or(look, |original| original.look());
                    state.config = Config::read(&look, state.config.ff_gain);
                    state.known = true;
                }
            });
        }
    }

    /// Set lights and vibration. An answer is not enough: the report has to show them, in custom mode.
    pub fn write(&self, talk: &mut Talk, look: &Look) -> Result<(), Error> {
        let frame = look.frame(Action::Apply);
        for _ in 0..2 {
            talk.ask(&frame, "controller rejected configuration")?;
            let answer = talk.exchange(&CHECK, ANSWER, ATTEMPTS)?;
            let confirmed = answer.is_some_and(|answer| {
                let report = Report(&answer);
                report.shows(look) && !report.in_tm_mode()
            });
            if confirmed {
                return Ok(());
            }
        }
        Err(refusal(
            "controller did not confirm the requested configuration",
        ))
    }

    /// Store in the controller what it was just sent. The plugin keeps every choice itself, so a failure is no error.
    pub fn store(&self, talk: &mut Talk) {
        if self.op.stopped() {
            return;
        }
        let saved = talk.save();
        if !matches!(saved, Ok(Saved::Yes | Saved::NotWaited)) {
            let event = self.op.event("controller_save_unanswered").warning();
            match saved {
                Err(error) => event.error(&error).log(),
                Ok(_) => event.log(),
            }
        }
    }

    /// The button table with LC1 and RC1, stored in the controller. It takes effect when the modules start anew.
    pub fn program_buttons(&self, talk: &mut Talk, look: &Look) -> Result<(), Error> {
        self.send_buttons(talk, &button_table())?;
        self.restart_modules(
            talk,
            look,
            "controller rejected button-table activation reset",
            "controller rejected configuration restore",
        )?;
        self.store_buttons(talk)
    }

    /// LC1 and RC1 send nothing, also after a loss of power.
    pub fn clear_buttons(&self, talk: &mut Talk) -> Result<(), Error> {
        self.send_cleared_buttons(talk)?;
        self.store_buttons(talk)
    }

    /// The same, not stored yet.
    pub fn send_cleared_buttons(&self, talk: &mut Talk) -> Result<(), Error> {
        self.send_buttons(talk, &clear_rear_buttons())
    }

    /// Until the first slot without an answer: a controller that is gone would cost a second for each.
    fn send_buttons(&self, talk: &mut Talk, frames: &[Frame]) -> Result<(), Error> {
        let count = frames.len();
        for (accepted, frame) in frames.iter().enumerate() {
            let text = format!("controller accepted only {accepted}/{count} button-table entries");
            talk.ask(frame, &text)?;
        }
        Ok(())
    }

    fn store_buttons(&self, talk: &mut Talk) -> Result<(), Error> {
        match talk.save()? {
            Saved::No => Err(refusal("controller did not save LC1/RC1 firmware bindings")),
            Saved::Yes | Saved::NotWaited => Ok(()),
        }
    }

    /// Both modules start anew and get their lights back; a stop does not come between the two.
    pub fn restart_modules(
        &self,
        talk: &mut Talk,
        look: &Look,
        rejected: &str,
        lost: &str,
    ) -> Result<(), Error> {
        let answer = talk.exchange(&look.frame(Action::Reset), MOTORS, 1)?;
        answer.ok_or_else(|| refusal(rejected))?;
        self.op.rollback().pause(Duration::from_millis(500))?;
        talk.ask(&look.frame(Action::Apply), lost).map(drop)
    }

    /// Cut the controller's power for two seconds. Whatever happens it gets it back.
    pub fn power_cycle(&mut self) -> Result<(), Error> {
        self.op.check()?;
        self.op.event("controller_power_cycle").log();
        self.memory.tm.cycling();
        self.buttons_due();
        self.memory.force = true;
        self.memory.node = None;
        // an error here means that it kept its power: no switch may count on a loss of it
        ec::write(self.op, Switch::ControllerPower, false)?;
        self.publish(|state| state.coming = true);
        let waited = self.op.pause(OFF);
        let on = power_on(&self.op.rollback());
        let now = self.now();
        self.memory.tm.powered(now);
        on.and(waited)
    }

    /// The gain of the internal gamepad, which must be there.
    pub fn set_gain(&mut self, percent: u8) -> Result<(), Error> {
        let pad = self.existing_pad()?;
        write_gain(&pad, percent)?;
        self.memory.gain_on = Some(pad.token);
        Ok(())
    }

    fn existing_pad(&mut self) -> Result<Node, Error> {
        let pad = self.pad();
        pad.ok_or_else(|| refusal("No rumble-capable input device found"))
    }

    /// One rumble as strong as `config` sets it.
    pub fn pulse(&mut self, config: &Config, ms: u16) -> Result<(), Error> {
        let strength = config
            .rumble()
            .ok_or_else(|| refusal("Vibration is Off - select a strength first"))?;
        let pad = self.existing_pad()?;
        let magnitude = (65535.0 * strength).round_ties_even() as u16;
        let op = self.op;
        let mut wait = || drop(op.pause(Duration::from_millis(ms.into())));
        let devices = &self.desk.devices;
        Ok(devices.rumble(&pad.path, ms, magnitude, &mut wait)?)
    }

    /// See which modules are in, after a failed eject or reset.
    pub fn see_modules(&self) {
        let present = ec::modules(self.op).ok();
        self.publish(|state| {
            state.present = Some(present.unwrap_or(ec::Modules {
                left: false,
                right: false,
            }));
            state.slots = Some(present.map_or([Slot::Unavailable; 2], slots));
        });
    }
}

/// Note in settings.json whether the button table has to be written. A failure is only logged: the table itself matters.
pub fn mark_buttons(op: &Op, due: bool) {
    let marked = op.env.saved.get(BUTTONS_DUE).ok().flatten().is_some();
    if marked != due {
        let value = due.then(|| json!(true));
        if let Err(error) = op.env.saved.update(&[(BUTTONS_DUE, value)]) {
            let event = op.event("button_table_not_marked").warning();
            event.error(&error).log();
        }
    }
}

/// The controller's power on, tried twice: without it the console has no buttons at all.
pub fn power_on(op: &Op) -> Result<(), Error> {
    ec::write(op, Switch::ControllerPower, true).or_else(|_| {
        op.pause(POLL)?;
        ec::write(op, Switch::ControllerPower, true)
    })
}
