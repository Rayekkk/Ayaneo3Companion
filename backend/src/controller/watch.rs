// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The one monitor: every half second it brings the controller to what it should be, wherever it differs.
//!
//! A look reads the embedded controller (the power, which modules are in) and `stat`s the device nodes. The controller
//! itself is asked only when something points to a change: another vendor node or gamepad (the TM button and every loss
//! of power make new ones), an arrow held on its keyboard, a sleep, the user's switch; and every five seconds.

use std::sync::Arc;
use std::time::Duration;

use dk::Error;

use super::buttons::restart_input_plumber;
use super::evdev::stale_pads;
use super::hid::{self, Node, Talk, token};
use super::modules::{Phase, Slot, slots};
use super::protocol::Report;
use super::session::{Desk, Owned, Session, power_on};
use super::tm::{CYCLES, Step};
use crate::core::work::STOPPED;
use crate::core::{Op, ResumeWatch};
use crate::diag::{Key, shown};
use crate::ec::{self, Switch};

const TICK: Duration = Duration::from_millis(500);
/// Between two questions to a controller where nothing points to a change.
pub const CHECK: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(2);
const SECOND: Duration = Duration::from_secs(1);
/// How often InputPlumber is looked for.
const PLUMBER: Duration = Duration::from_secs(2);
/// After a TM press the gamepad shows up this long after the vendor node at most (0.6 s measured).
const ENUMERATES: Duration = Duration::from_millis(1500);
const LONGEST: Duration = Duration::from_secs(30);
/// Each try to write the button table moves the modules' motors and wears the controller's memory.
const BUTTONS_FIRST: Duration = Duration::from_secs(10);
const BUTTONS_LONGEST: Duration = Duration::from_secs(300);
const STUCK: &str = "Could not leave TM mode; press TM until the light is white";

/// When each part is due, in the clock's time, and how long it waited after its last failure.
#[derive(Default)]
pub struct Timing {
    check: Duration,
    node: Duration,
    /// When the vendor node in use was found.
    node_found: Duration,
    gain: Duration,
    buttons: Duration,
    firmware: Duration,
    check_wait: Duration,
    identify_wait: Duration,
    buttons_wait: Duration,
    firmware_wait: Duration,
}

impl Timing {
    /// The controller is asked at the next look.
    pub fn ask_now(&mut self) {
        self.check = Duration::ZERO;
    }
}

fn longer(wait: &mut Duration, first: Duration, longest: Duration) -> Duration {
    *wait = (*wait * 2).clamp(first, longest);
    *wait
}

/// What a look at the controller found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Found {
    /// No vendor interface, or it does not answer now.
    Nothing,
    /// It was not asked.
    Unchanged,
    /// The user's TM mode, with TM Guard off.
    TmMode,
    /// TM mode or a latched arrow that three losses of power did not end.
    Stuck,
    /// In TM mode, and its gamepad still enumerates: no command may come in between.
    Arriving,
    /// Its power was cut; it comes back in a moment.
    Cycled,
    /// TM Guard brought custom mode back.
    Switched,
    Custom,
}

impl Found {
    /// What TM Guard says of it; `None`: the same as before.
    fn status(self) -> Option<&'static str> {
        match self {
            Found::Unchanged => None,
            Found::Nothing => Some("Waiting for controller"),
            Found::Arriving | Found::Cycled => Some("Leaving TM mode"),
            Found::Stuck => Some(STUCK),
            Found::Switched => Some("Custom mode restored"),
            Found::TmMode | Found::Custom => Some("Monitoring"),
        }
    }
}

/// The monitor. `restart`: InputPlumber's map was just changed.
pub async fn watch(op: Op, desk: Arc<Desk>, restart: bool) -> Result<(), Error> {
    let mut apply_map = restart;
    let mut map_wait = Duration::ZERO;
    let mut map_due = tokio::time::Instant::now();
    let mut clock = ResumeWatch::new(&op.env.clock);
    let mut slept = false;
    let mut wait = TICK;
    let mut looked = tokio::time::Instant::now();
    loop {
        if apply_map && tokio::time::Instant::now() >= map_due {
            op.check()?;
            match restart_input_plumber(&op, true).await {
                Ok(()) => apply_map = false,
                Err(error) if error.name() == STOPPED => return Err(error),
                Err(error) => {
                    map_due = tokio::time::Instant::now() + longer(&mut map_wait, RETRY, LONGEST);
                    let event = op.event("input_plumber_restart_failed").warning();
                    event.error(&error).log();
                }
            }
        }
        op.sleep(wait).await?;
        // InputPlumber may stop or start meanwhile
        if looked.elapsed() >= PLUMBER {
            looked = tokio::time::Instant::now();
            super::hide::hide(&op, &desk).await;
        }
        slept |= clock.resumed();
        let (desk, woke) = (desk.clone(), slept);
        let tick = op.blocking(move |op| {
            let mut session = Session::enter(op, &desk, "controller monitoring")?;
            op.check()?;
            session.tick(woke)
        });
        match tick.await {
            Ok(next) => (wait, slept) = (next, false),
            Err(error) if error.name() == STOPPED => return Err(error),
            Err(_) => wait = TICK, // logged by the thread
        }
    }
}

impl Session<'_> {
    /// One look at everything; when the next is due. Only a stop is an error.
    pub fn tick(&mut self, slept: bool) -> Result<Duration, Error> {
        if slept {
            self.doubt();
            self.memory.gain_on = None;
        }
        if !self.follow_modules()? {
            self.memory.gain_on = None;
            self.guard_says(Some("Waiting for modules"));
            return Ok(TICK);
        }
        let found = match self.follow_controller() {
            Ok(found) => found,
            Err(error) if error.name() == STOPPED => return Err(error),
            Err(error) => {
                // after a loss of power it has to be switched before that is too long ago
                let recent = self.memory.tm.recent(self.now());
                let longest = if recent { RETRY } else { LONGEST };
                let wait = longer(&mut self.memory.timing.check_wait, SECOND, longest);
                self.memory.timing.check = self.now() + wait;
                self.memory.force = true;
                let event = self.op.transition("controller_check", "failed");
                event.warning().error(&error).log();
                Found::Nothing
            }
        };
        if !matches!(found, Found::Nothing | Found::Unchanged) {
            self.memory.timing.check_wait = Duration::ZERO;
            let event = self.op.transition("controller_check", "ok");
            event.baseline().log();
        }
        if found == Found::Stuck && self.desk.state().guard_status != STUCK {
            let event = self.op.event("tm_mode_stuck").warning();
            event.with(Key::Attempts, CYCLES).log();
        }
        if found == Found::Switched {
            self.publish(|state| state.recoveries += 1);
        }
        self.guard_says(found.status());
        if found == Found::Cycled {
            return Ok(RETRY); // it enumerates anew
        }
        self.follow_gain();
        Ok(TICK)
    }

    /// The switch may have been turned while this ran: "Disabled" comes before everything.
    fn guard_says(&self, status: Option<&'static str>) {
        self.publish(|state| match (state.guard, status) {
            (false, _) => state.guard_status = "Disabled",
            (true, Some(status)) => state.guard_status = status,
            (true, None) => {}
        });
    }

    /// The power and the modules, as the embedded controller has them. Whether the controller can be used.
    fn follow_modules(&mut self) -> Result<bool, Error> {
        if self.now() >= self.memory.timing.firmware {
            match self.modules_and_power() {
                Ok(()) => {
                    self.memory.timing.firmware_wait = Duration::ZERO;
                    self.op.transition("module_check", "ok").baseline().log();
                }
                Err(error) if error.name() == STOPPED => return Err(error),
                Err(error) => {
                    // the controller goes on as last seen: TM Guard needs no more than its interface
                    let wait = longer(&mut self.memory.timing.firmware_wait, SECOND, LONGEST);
                    self.memory.timing.firmware = self.now() + wait;
                    let event = self.op.transition("module_check", "failed");
                    event.warning().error(&error).log();
                }
            }
        }
        let state = self.desk.state();
        let both = state.present.is_none_or(ec::Modules::both);
        Ok(both && matches!(state.phase, Phase::Ready | Phase::Detached))
    }

    fn modules_and_power(&mut self) -> Result<(), Error> {
        let powered = ec::read(self.op, Switch::ControllerPower)?;
        let present = ec::modules(self.op)?;
        let phase = self.desk.state().phase;
        if !present.both() {
            self.publish(|state| {
                state.present = Some(present);
                state.slots = Some(slots(present));
                if phase == Phase::Ejected {
                    state.phase = Phase::Detached;
                }
            });
            self.memory.were_in = Some(false);
            self.memory.identified = false;
            return Ok(());
        }
        self.publish(|state| state.present = Some(present));
        if phase == Phase::Ejected {
            // The latches are open and the modules lie in their places: the power stays off.
            // deliberate: also after a sleep, in which they may have been swapped; what the EC says then is not measured.
            return Ok(());
        }
        if !powered {
            self.publish(|state| state.coming = true);
            power_on(self.op)?;
            let now = self.now();
            self.memory.tm.powered(now);
        }
        // a module pulled by hand loses its lights although the controller keeps its power
        let back = self.memory.were_in.replace(true) == Some(false);
        if back || !powered {
            self.memory.restore = true;
            self.doubt();
            self.memory.timing.node = Duration::ZERO;
            self.publish(|state| state.slots = Some([Slot::Activating; 2]));
        }
        Ok(())
    }

    /// Whether there is a vendor node; it is looked up again when it is another one.
    fn follow_node(&mut self) -> bool {
        if self.memory.node.as_ref().is_some_and(Node::stands) {
            return true;
        }
        self.memory.node = None;
        if self.now() < self.memory.timing.node {
            return false;
        }
        let found = hid::find(&self.op.env.root);
        match &found {
            Ok(node) => {
                // a new node is a controller that started anew
                self.memory.node = Some(node.clone());
                self.memory.force = true;
                self.memory.timing.node_found = self.now();
                self.memory.timing.ask_now();
                self.publish(|state| {
                    state.supported = Some(true);
                    state.error.clear();
                });
            }
            Err(error) => {
                let soon = self.memory.restore || self.memory.tm.recent(self.now());
                let wait = if soon { Duration::ZERO } else { RETRY };
                self.memory.timing.node = self.now() + wait;
                self.memory.identified = false;
                let coming = self.memory.tm.recent(self.now());
                self.publish(|state| {
                    state.supported = Some(false);
                    state.error = shown(error);
                    state.coming = coming;
                    state.slots = Some([Slot::Unavailable; 2]);
                });
            }
        }
        found.is_ok()
    }

    fn follow_controller(&mut self) -> Result<Found, Error> {
        let failing = !self.memory.timing.check_wait.is_zero();
        // also the gamepad of TM mode, which may show up after the switch
        let pad = self.pad().map(|pad| pad.token);
        let pad = pad.or_else(|| token(stale_pads(&self.op.env.root).first()?));
        if pad != self.memory.pad {
            self.memory.pad = pad;
            if !failing {
                self.memory.timing.ask_now();
            }
        }
        if !self.follow_node() {
            return Ok(Found::Nothing);
        }
        let (guard, asked) = {
            let mut state = self.desk.state();
            (state.guard, std::mem::take(&mut state.check_now))
        };
        // an arrow that no loss of power frees is no news every half second
        let can_cycle = self.memory.tm.latched() == Step::Cycle;
        let arrow = guard && can_cycle && !failing && self.arrow_held();
        if !asked && !arrow && self.now() < self.memory.timing.check {
            return Ok(match failing {
                true => Found::Nothing,
                false => Found::Unchanged,
            });
        }
        let mut talk = self.talk()?;
        let mut answer = talk.check()?;
        let mut switched = false;
        if guard && Report(&answer).in_tm_mode() {
            let (now, held) = (self.now(), self.arrow_held());
            let step = self.memory.tm.in_tm_mode(now, held);
            let seen = now.saturating_sub(self.memory.timing.node_found);
            if step == Step::Switch && seen < ENUMERATES && stale_pads(&self.op.env.root).is_empty()
            {
                self.memory.timing.check = now + TICK;
                return Ok(Found::Arriving);
            }
            if step == Step::Cycle {
                drop(talk);
                self.power_cycle()?;
                return Ok(Found::Cycled);
            }
            if step == Step::Switch {
                self.memory.tm.switching();
                answer = self.leave_tm_mode(&mut talk, answer, true)?;
                switched = true;
                self.op.event("custom_mode_restored").log();
            }
        }
        let report = Report(&answer);
        self.identify(&report);
        let next = match self.memory.identified {
            _ if switched => TICK,
            true => CHECK,
            false => longer(&mut self.memory.timing.identify_wait, SECOND, LONGEST),
        };
        self.memory.timing.check = self.now() + next;
        if report.in_tm_mode() {
            // what differs is brought back once the controller is in custom mode again, the button table too
            self.buttons_due();
            self.in_use();
            return Ok(if guard { Found::Stuck } else { Found::TmMode });
        }
        self.bring_back(&mut talk, &report)?;
        self.in_use();
        if switched {
            return Ok(Found::Switched);
        }
        if report.settled() && self.memory.inputs.pad().is_none() {
            self.reset_stale_pad(true)?; // a switch that was cut short left it
        }
        if guard && self.arrow_held() {
            if self.memory.tm.latched() != Step::Cycle {
                return Ok(Found::Stuck);
            }
            drop(talk);
            self.power_cycle()?;
            return Ok(Found::Cycled);
        }
        if report.settled() {
            self.memory.tm.settled();
            // power it got for a module is no power cycle for a TM press that comes later
            self.memory.tm.switched();
        }
        self.follow_buttons(&mut talk, answer)?;
        Ok(Found::Custom)
    }

    fn arrow_held(&self) -> bool {
        self.memory.inputs.arrow_held(&*self.desk.devices)
    }

    /// The user's lights and vibration where the controller has others; without a choice the controller's are shown.
    fn bring_back(&mut self, talk: &mut Talk, report: &Report) -> Result<(), Error> {
        let (owned, config) = {
            let state = self.desk.state();
            (state.owned, state.config)
        };
        if owned == Owned::Everything {
            let look = config.look();
            if self.memory.force || !report.shows(&look) {
                self.write(talk, &look)?;
                self.memory.gain_on = None; // what reset the lights may have reset it too
                self.op.event("controller_restored").log();
            }
        } else {
            self.take_over(report);
        }
        self.memory.force = false;
        Ok(())
    }

    fn identify(&mut self, report: &Report) {
        let ids = report.modules();
        let slots = ids.map_or([Slot::Unavailable; 2], |ids| ids.map(Slot::Known));
        if let Some([left, right]) = ids
            && self.desk.state().slots != Some(slots)
        {
            let modules = format!("0x{left:02X},0x{right:02X}");
            let event = self.op.event("modules_detected");
            event.with(Key::Modules, modules).log();
        }
        self.memory.identified = ids.is_some();
        if ids.is_some() {
            self.memory.timing.identify_wait = Duration::ZERO;
        }
        self.publish(|state| state.slots = Some(slots));
    }

    /// The modules are in use again.
    fn in_use(&mut self) {
        self.memory.restore = false;
        self.publish(|state| {
            state.coming = false;
            if state.phase == Phase::Detached {
                state.phase = Phase::Ready;
            }
        });
    }

    /// LC1 and RC1 again after TM mode or a reinstall.
    fn follow_buttons(&mut self, talk: &mut Talk, answer: Vec<u8>) -> Result<(), Error> {
        if !self.memory.buttons_pending {
            return Ok(());
        }
        if !self.desk.state().button_fix {
            self.buttons_done();
            return Ok(());
        }
        if self.now() >= self.memory.timing.buttons {
            self.op.check()?;
            let look = self.wanted(talk, answer);
            match look.and_then(|look| self.program_buttons(talk, &look)) {
                Ok(()) => {
                    self.buttons_done();
                    self.memory.timing.buttons_wait = Duration::ZERO;
                    self.op.event("button_table_restored").log();
                    return Ok(());
                }
                Err(error) if error.name() == STOPPED => return Err(error),
                Err(error) => {
                    let wait = &mut self.memory.timing.buttons_wait;
                    let wait = longer(wait, BUTTONS_FIRST, BUTTONS_LONGEST);
                    self.memory.timing.buttons = self.now() + wait;
                    self.memory.force = true; // the modules may have started anew without their lights
                    let event = self.op.event("button_table_not_restored").warning();
                    event.error(&error).log();
                }
            }
        }
        let due = self.memory.timing.buttons;
        self.memory.timing.check = self.memory.timing.check.min(due);
        Ok(())
    }

    /// The gain belongs to the gamepad's node: each new one starts with the kernel's. It needs no vendor interface.
    fn follow_gain(&mut self) {
        let (owned, gain) = {
            let state = self.desk.state();
            (state.owned, state.config.ff_gain)
        };
        if owned == Owned::Nothing || self.now() < self.memory.timing.gain {
            return;
        }
        let pad = self.memory.inputs.pad().map(|pad| pad.token);
        if pad.is_none() || pad == self.memory.gain_on {
            return;
        }
        match self.set_gain(gain) {
            Ok(()) => self.op.event("gain_restored").log(),
            Err(error) => {
                self.memory.timing.gain = self.now() + RETRY;
                let event = self.op.event("gain_not_restored").warning();
                event.error(&error).repeat().log();
            }
        }
    }
}
