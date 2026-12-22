// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The changes the user makes. Each is one session: checked, sent, confirmed, saved, and undone when one of these fails.

use std::sync::Arc;
use std::time::Duration;

use dk::{Error, Map, Value, json};

use super::buttons::{self, Files};
use super::hid::{ANSWER, ATTEMPTS, MOTORS, Talk};
use super::modules::{Phase, Slot};
use super::protocol::{Action, CHECK, Config, Report, Side, number};
use super::session::{BUTTONS_DUE, Desk, Owned, PATIENCE, Session, mark_buttons, power_on, undone};
use crate::core::Op;
use crate::core::work::STOPPED;
use crate::diag::shown;
use crate::ec::{self, Switch};

/// The confirmation felt after a change of the strength.
const PULSE: u16 = 500;
/// The vendor node after the controller got its power back.
const APPEARS: Duration = Duration::from_secs(5);
const BUTTON_FIX: &str = "button_fix_enabled";

fn refusal(text: &str) -> Error {
    Error::refusal(text)
}

fn settings_undone(error: &Error, failures: &[String]) -> Error {
    let restored = "previous hardware settings restored";
    undone(error, failures, restored, "hardware rollback failed")
}

/// What is saved with the user's choice. The first one also keeps what the controller had, which an uninstall brings
/// back; its gain is the one the kernel gives every pad.
fn choices(owned: Owned, before: &Config, after: &Config) -> Vec<(&'static str, Option<Value>)> {
    let mut values = vec![("controller", Some(after.json()))];
    if owned != Owned::Everything {
        let found = before.with_gain(100);
        values.push(("controller_baseline", Some(found.json())));
    }
    values
}

/// `set_controller`: merge the given fields into the choices and apply them.
pub fn set_controller(
    op: &Op,
    desk: &Desk,
    fields: &Map<String, Value>,
    feedback: bool,
) -> Result<(), Error> {
    for key in ["ff_gain", "brightness"] {
        if let Some(value) = fields.get(key) {
            number(Some(value))?;
        }
    }
    let mut session = Session::enter(op, desk, "controller configuration")?;
    op.check()?;
    let mut talk = session.talk()?;
    let answer = talk.check()?;
    let answer = session.leave_tm_mode(&mut talk, answer, true)?;
    let old_look = session.wanted(&mut talk, answer)?;
    let (owned, chosen) = {
        let state = desk.state();
        (state.owned, state.config)
    };
    let before = match owned {
        Owned::Everything => chosen,
        _ => Config::read(&old_look, chosen.ff_gain),
    };
    let after = before.with(fields);
    let gain_changes = after.ff_gain != before.ff_gain;
    // only a confirmation for the hand: it never keeps a setting from being applied
    let pulse = |session: &mut Session, config: &Config| {
        if feedback && let Err(error) = session.pulse(config, PULSE) {
            let event = op.event("vibration_confirmation_skipped").warning();
            event.error(&error).log();
        }
    };
    let applied = dk::caught(|| {
        // once it is off the firmware ignores every effect, so the last one is felt before
        if after.rumble().is_none() && before.rumble().is_some() {
            pulse(&mut session, &before);
        }
        session.write(&mut talk, &after.look())?;
        if after.rumble().is_some() {
            pulse(&mut session, &after);
        }
        if gain_changes {
            session.set_gain(after.ff_gain)?;
        }
        op.env.saved.update(&choices(owned, &before, &after))
    });
    if let Err(error) = applied {
        // both devices, also when the first one fails
        let mut failures = vec![];
        if let Err(error) = session.write(&mut talk, &old_look) {
            failures.push(format!("firmware: {}", shown(&error)));
            if owned != Owned::Everything {
                keep_original(op, desk, before.with_gain(100));
            }
        }
        if gain_changes && let Err(error) = session.set_gain(before.ff_gain) {
            failures.push(format!("FF Gain: {}", shown(&error)));
        }
        return Err(settings_undone(&error, &failures));
    }
    session.publish(|state| {
        state.config = after;
        state.owned = Owned::Everything;
        state.known = true;
    });
    // last: it takes seconds, and what it stores is confirmed and saved already
    if !feedback {
        session.store(&mut talk);
    }
    Ok(())
}

/// The controller may show the refused change from now on: an uninstall and the next change need what it had before it.
/// Saved too, for a restart in between.
fn keep_original(op: &Op, desk: &Desk, original: Config) {
    desk.state().original = Some(original);
    let baseline = [("controller_baseline", Some(original.json()))];
    if let Err(error) = op.env.saved.update(&baseline) {
        let event = op.event("controller_baseline_not_saved").warning();
        event.error(&error).log();
    }
}

/// `set_vibration_gain`: the gain alone needs no command that changes the controller.
pub fn set_gain(op: &Op, desk: &Desk, percent: u8) -> Result<(), Error> {
    let mut session = Session::enter(op, desk, "vibration control")?;
    op.check()?;
    if !desk.state().known {
        // before the monitor's first look; a failure leaves it unknown
        let answer = session.talk().and_then(|mut talk| talk.check());
        if let Ok(answer) = answer {
            session.take_over(&Report(&answer));
        }
    }
    let (owned, known, before) = {
        let state = desk.state();
        (state.owned, state.known, state.config)
    };
    let after = before.with_gain(percent);
    // what could not be read is not made the user's choice
    let (owns, values) = match known {
        true => (Owned::Everything, choices(owned, &before, &after)),
        false => {
            let gain = json!({"ff_gain": percent});
            (Owned::Gain, vec![("controller", Some(gain))])
        }
    };
    let applied = session.set_gain(percent);
    if let Err(error) = applied.and_then(|()| op.env.saved.update(&values)) {
        let failure = session.set_gain(before.ff_gain).err();
        let failures: Vec<String> = failure.iter().map(shown).collect();
        return Err(settings_undone(&error, &failures));
    }
    session.publish(|state| {
        state.config = after;
        state.owned = owns;
    });
    Ok(())
}

/// `test_vibration`.
pub fn test_vibration(op: &Op, desk: &Desk, ms: i64) -> Result<(), Error> {
    let mut session = Session::enter(op, desk, "vibration control")?;
    let config = desk.state().config;
    session.pulse(&config, ms.clamp(100, 2000) as u16)
}

/// `eject_modules`: open the latches, wait until they have, then cut the controller's power.
pub fn eject(op: &Op, desk: &Desk, side: Side) -> Result<(), Error> {
    let mut session = Session::enter(op, desk, "module eject")?;
    if desk.state().phase != Phase::Ready {
        return Err(refusal("reinsert both modules before ejecting again"));
    }
    op.check()?;
    session.publish(|state| {
        let [left, right] = state.slots.unwrap_or([Slot::Detecting; 2]);
        let of = |out: bool, slot| if out { Slot::Ejecting } else { slot };
        state.phase = Phase::Ejecting;
        state.slots = Some([of(side != Side::Right, left), of(side != Side::Left, right)]);
    });
    // a bug too: nothing else ends this phase
    let result = dk::caught(|| open_latches(&mut session, side));
    session.doubt();
    let phase = match result {
        Ok(()) => Phase::Ejected,
        Err(_) => Phase::Ready,
    };
    session.publish(|state| state.phase = phase);
    match result {
        Ok(()) => op.event("modules_ejected").log(),
        Err(_) => session.see_modules(),
    }
    result
}

fn open_latches(session: &mut Session, side: Side) -> Result<(), Error> {
    let op = session.op;
    let mut talk = session.talk()?;
    let answer = talk.check()?;
    let answer = session.leave_tm_mode(&mut talk, answer, true)?;
    let look = session.wanted(&mut talk, answer)?;
    op.check()?;
    let began = session.now();
    talk.exchange(&look.frame(Action::Eject(side)), MOTORS, 1)?
        .ok_or_else(|| refusal("controller rejected the eject command"))?;
    let mut open = false;
    for _ in 0..20 {
        op.pause(Duration::from_millis(400))?;
        let answer = talk.exchange(&CHECK, ANSWER, ATTEMPTS)?;
        open = answer.is_some_and(|answer| !Report(&answer).ejecting());
        if open {
            break;
        }
    }
    if !open {
        let text = "Magic Module eject timed out; controller power was left on";
        return Err(refusal(text));
    }
    // the motors have three seconds at least before they lose their power
    let moved = session.now().saturating_sub(began);
    op.pause(Duration::from_secs(3).saturating_sub(moved))?;
    ec::write(op, Switch::ControllerPower, false)
}

/// `reset_modules`: both start anew, with their lights, vibration and buttons. Also the way back from an eject after
/// which the module was pushed straight in again: the embedded controller never saw it gone.
pub fn reset(op: &Op, desk: &Desk) -> Result<(), Error> {
    let mut session = Session::enter(op, desk, "module reset")?;
    if !ec::modules(op)?.both() {
        return Err(refusal("insert both Magic Modules before resetting"));
    }
    op.check()?;
    session.publish(|state| {
        state.phase = Phase::Resetting;
        state.slots = Some([Slot::Activating; 2]);
    });
    let result = dk::caught(|| restart(&mut session));
    session.memory.gain_on = None;
    match &result {
        Ok(ids) => {
            session.memory.were_in = Some(true);
            session.memory.restore = false;
            session.memory.identified = true;
            session.publish(|state| {
                state.phase = Phase::Ready;
                state.present = Some(ec::Modules {
                    left: true,
                    right: true,
                });
                state.slots = Some(ids.map(Slot::Known));
            });
            op.event("modules_reset").log();
        }
        Err(_) => {
            session.doubt();
            session.publish(|state| state.phase = Phase::Ready);
            session.see_modules();
        }
    }
    result.map(drop)
}

fn restart(session: &mut Session) -> Result<[u8; 2], Error> {
    let op = session.op;
    if !ec::read(op, Switch::ControllerPower)? {
        power_on(op)?;
        let now = session.now();
        session.memory.tm.powered(now);
        op.pause(Duration::from_millis(750))?;
    }
    let mut talk = session.talk_within(APPEARS)?;
    let answer = talk.check()?;
    let answer = session.leave_tm_mode(&mut talk, answer, true)?;
    let look = session.wanted(&mut talk, answer)?;
    op.check()?;
    session.restart_modules(
        &mut talk,
        &look,
        "controller rejected the Magic Module reset",
        "controller did not return after the Magic Module reset",
    )?;
    let (buttons, owned) = {
        let state = session.desk.state();
        (state.button_fix, state.owned)
    };
    if buttons {
        op.check()?;
        session.program_buttons(&mut talk, &look)?;
        session.buttons_done();
    }
    session.write(&mut talk, &look)?;
    if !buttons && owned == Owned::Everything {
        session.store(&mut talk); // the button table already did
    }
    for wait in [Duration::ZERO].into_iter().chain(PATIENCE) {
        op.pause(wait)?;
        if let Some(ids) = Report(&talk.check()?).modules() {
            return Ok(ids);
        }
    }
    Err(refusal(
        "controller has not identified both Magic Modules yet",
    ))
}

/// `set_button_fix`: the controller's button table and InputPlumber's map belong together.
pub async fn set_button_fix(op: &Op, desk: &Arc<Desk>, on: bool) -> Result<(), Error> {
    let shared = desk.clone();
    let switch = op.blocking(move |op| {
        let mut session = Session::enter(op, &shared, "rear button setup")?;
        buttons::admit(op, on)?;
        op.check()?;
        let before = buttons::owned(op);
        let switched = switch_buttons(&mut session, on).and_then(|()| match on {
            true => buttons::install(op),
            false => buttons::remove(op).map(drop),
        });
        Ok((before, switched))
    });
    let (before, mut result) = switch.await?;
    if result.is_ok() {
        result = buttons::restart_input_plumber(op, true).await;
    }
    if result.is_ok() {
        let shared = desk.clone();
        let save = op.blocking(move |op| {
            op.env.saved.update(&[(BUTTON_FIX, Some(json!(on)))])?;
            shared.state().button_fix = on;
            Ok(())
        });
        result = save.await;
    }
    let Err(error) = result else {
        return Ok(());
    };
    let shared = desk.clone();
    let undo = op.rollback();
    let undo = undo.blocking(move |op| Ok(undo_buttons(op, &shared, &before)));
    let mut failures = undo.await?;
    // A stop ends the rollback's restart too: the table and files are back, InputPlumber is not waited for then.
    if let Err(restart) = buttons::restart_input_plumber(op, true).await
        && !(error.name() == STOPPED && restart.name() == STOPPED)
    {
        failures.push(format!("InputPlumber: {}", shown(&restart)));
    }
    if error.name() == STOPPED && failures.is_empty() {
        return Err(error);
    }
    let restored = "previous bindings restored";
    Err(undone(&error, &failures, restored, "rollback failed"))
}

fn switch_buttons(session: &mut Session, on: bool) -> Result<(), Error> {
    let mut talk = session.talk()?;
    let answer = talk.check()?;
    let answer = session.leave_tm_mode(&mut talk, answer, true)?;
    match on {
        true => {
            let look = session.wanted(&mut talk, answer)?;
            session.program_buttons(&mut talk, &look)?;
        }
        false => session.clear_buttons(&mut talk)?,
    }
    session.buttons_done();
    Ok(())
}

fn undo_buttons(op: &Op, desk: &Desk, before: &Files) -> Vec<String> {
    let mut failures = vec![];
    let on = !before.is_empty();
    let session = Session::enter(op, desk, "rear button setup");
    if let Err(error) = session.and_then(|mut session| switch_buttons(&mut session, on)) {
        failures.push(format!("controller: {}", shown(&error)));
    }
    for error in buttons::put_back(op, before) {
        failures.push(format!("map: {}", shown(&error)));
    }
    failures
}

/// `set_tm_guard`. The monitor sees a TM mode at its next look and leaves it.
pub fn set_guard(op: &Op, desk: &Desk, on: bool) -> Result<(), Error> {
    op.env
        .saved
        .update(&[("tm_guard_enabled", Some(json!(on)))])?;
    let mut state = desk.state();
    state.guard = on;
    state.guard_status = if on { "Monitoring" } else { "Disabled" };
    state.check_now = true;
    Ok(())
}

/// Take over the key binding of an earlier version, or bring back what a system update removed; only files. `true`:
/// they changed, so InputPlumber has to read them.
pub fn migrate_buttons(op: &Op, desk: &Desk) -> Result<bool, Error> {
    let saved = op.env.saved.get(BUTTON_FIX)?.and_then(|on| on.as_bool());
    let existing = !buttons::owned(op).is_empty();
    let changes = match saved.unwrap_or(existing) {
        true if !buttons::current(op) => {
            // an uninstall cleared the controller's half with the map; noted first, so that a restart right after the
            // map is back does not forget it
            mark_buttons(op, true);
            buttons::install(op)?;
            true
        }
        true => false,
        false => buttons::remove(op)?,
    };
    if op.env.saved.get(BUTTONS_DUE)?.is_some() {
        Session::enter(op, desk, "rear button setup")?
            .memory
            .buttons_pending = true;
    }
    if saved.is_none() && existing {
        op.env.saved.update(&[(BUTTON_FIX, Some(json!(true)))])?;
    }
    Ok(changes)
}

/// The controller may not be left without power: nothing would give it back. Only a module that is out keeps it off.
pub fn give_power(op: &Op, desk: &Desk) -> Result<(), Error> {
    let _session = Session::enter(op, desk, "controller power")?;
    let Ok(powered) = ec::read(op, Switch::ControllerPower) else {
        return Ok(()); // a kernel without a way to it: the plugin cannot have cut it
    };
    if !powered && ec::modules(op)?.both() {
        power_on(op)?;
        op.event("controller_power_given_back").log();
    }
    Ok(())
}

/// The controller's half of an uninstall: the lights and vibration from before the first choice, and LC1/RC1 cleared
/// when this plugin had set them. Everything is sent before the one slow store, which the controller ends by itself.
pub fn give_back(op: &Op, desk: &Desk, buttons: bool) -> Result<(), Error> {
    let saved = |key| op.env.saved.get(key).ok().flatten();
    let baseline = saved("controller_baseline").filter(Value::is_object);
    let baseline = baseline.map(|found| Config::saved(&found));
    // chosen while the controller could not be read there is no baseline: then the one the kernel gives every pad
    let gain = match &baseline {
        Some(found) => Some(found.ff_gain),
        None => saved("controller").and_then(|chosen| chosen.get("ff_gain").map(|_| 100)),
    };
    if gain.is_none() && !buttons {
        return Ok(());
    }
    let mut session = Session::enter(op, desk, "controller configuration")?;
    let gain_back = |session: &mut Session| match gain {
        Some(percent) => session.set_gain(percent),
        None => Ok(()),
    };
    // before the controller answers, as it needs nothing of it, and again: the gamepad may be there only after that
    let mut given = gain_back(&mut session);
    let mut done = Ok(());
    if baseline.is_some() || buttons {
        let sent = send_back(&mut session, baseline.as_ref(), buttons);
        given = gain_back(&mut session);
        done = sent.and_then(|(mut talk, sent)| {
            session.store(&mut talk);
            sent
        });
    }
    if let Err(error) = given {
        op.event("gain_not_restored").warning().error(&error).log();
    }
    done?;
    // of a change that could not be taken back; now it is, and what the controller gets later is not ours to undo
    if baseline.is_some() && Owned::of(saved("controller").as_ref()) != Owned::Everything {
        op.env.saved.update(&[("controller_baseline", None)])?;
    }
    Ok(())
}

fn send_back(
    session: &mut Session,
    baseline: Option<&Config>,
    buttons: bool,
) -> Result<(Talk, Result<(), Error>), Error> {
    // the unload may have given it its power a moment ago
    let mut talk = session.talk_within(Duration::from_secs(2))?;
    let answer = talk.check()?;
    session.leave_tm_mode(&mut talk, answer, false)?;
    let cleared = match buttons {
        true => session.send_cleared_buttons(&mut talk),
        false => Ok(()),
    };
    let restored = match baseline {
        Some(found) => session.write(&mut talk, &found.look()),
        None => Ok(()),
    };
    Ok((talk, cleared.and(restored)))
}
