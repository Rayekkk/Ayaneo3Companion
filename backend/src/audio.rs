// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The speakers: AYANEO's tuning for their two CS35L41 amplifiers ([`tuning`]), and measuring them again
//! ([`calibration`]).
//!
//! The tuning is on unless the user turns it off. At a start the sound card can come late and a game can already play, so
//! a monitor loads it: it tries again until the card is there and silent, and never stops sound (but for speakers that a
//! calibration left without protection). Only what the user asks for does, for a moment. One change of the amplifiers runs at a time ([`Speakers::turn`]), and none is cut off in the
//! middle by a stop.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use dk::{Error, Map, Value, json};
use tokio::sync::Mutex;

use crate::backups;
use crate::core::{Env, Fut, Module, Monitor, Op, boolean, not_implemented};
use crate::diag::{Key, shown};

mod calibration;
mod efi;
mod mixer;
mod tuning;

use mixer::{Amplifiers, Playback, Profile};

const ENABLED: &str = "audio_fix_enabled";
const LAST: &str = "audio_calibration_last";
/// Seconds before each try of the monitor; the last one repeats.
const BACKOFF: [u64; 6] = [1, 2, 4, 8, 30, 60];
const TUNED: &str = "AYANEO v0.65";
const GENERIC: &str = "Generic fallback";
const NOT_TUNED: &str = "both AYANEO speaker DSPs did not enter the tuned profile";
const NOT_READY: &str = "apply the AYANEO audio fix successfully before recalibrating";
const UNPROTECTED: &str =
    "The speakers still run their calibration firmware; loading the normal one is tried again";

/// The module.
pub struct Audio {
    speakers: Rc<Speakers>,
    monitor: Cell<Option<Monitor>>,
    /// Of the calibration coefficients; a test has its own.
    coefficients: &'static str,
}

/// What the calls and the monitor share.
struct Speakers {
    shown: RefCell<Shown>,
    /// Held by whoever changes the amplifiers.
    turn: Mutex<()>,
    /// A calibration left them with the firmware that does not protect the speakers.
    unprotected: Cell<bool>,
}

/// What the panel shows.
struct Shown {
    supported: bool,
    enabled: bool,
    installed: bool,
    profile: &'static str,
    /// Why the tuning is not loaded, or what did not work after a change that did.
    error: String,
    can_calibrate: bool,
    last: String,
}

impl Audio {
    /// Nothing is read yet.
    pub fn new(_env: &Env) -> Self {
        Self {
            speakers: Rc::new(Speakers {
                shown: RefCell::new(Shown {
                    supported: false,
                    enabled: true,
                    installed: false,
                    profile: "Pending",
                    error: String::new(),
                    can_calibrate: false,
                    last: String::new(),
                }),
                turn: Mutex::default(),
                unprotected: Cell::default(),
            }),
            monitor: Cell::default(),
            coefficients: calibration::SHA256,
        }
    }

    fn watch(&self, op: &Op) {
        let speakers = self.speakers.clone();
        let monitor = op.monitor(|op| async move { speakers.watch(&op).await });
        self.monitor.set(Some(monitor));
    }

    async fn recalibrate(&self, op: &Op) -> Result<(), Error> {
        let speakers = &self.speakers;
        let _turn = speakers.turn.lock().await;
        if !speakers.shown.borrow().can_calibrate || !tuning::ready(op).await? {
            return Err(Error::refusal(NOT_READY));
        }
        let time = calibration::local_time(op).await;
        let outcome = calibration::calibrate(op, &time, self.coefficients).await;
        let mut notes = outcome.warnings;
        if outcome.unprotected {
            speakers.unprotected.set(true);
            notes.insert(0, UNPROTECTED.to_owned());
            self.watch(op);
        }
        let result = match outcome.saved {
            Ok([left, right]) => {
                let ambient = efi::AMBIENT;
                let last =
                    format!("{time} · L {left} · R {right} · {ambient} °C · Restart required");
                op.event("calibration_saved").log();
                speakers.shown.borrow_mut().last = last.clone();
                let save = move |op: &Op| op.env.saved.update(&[(LAST, Some(json!(last)))]);
                // the speakers are calibrated, so this is no reason to measure them again
                if let Err(error) = op.blocking(save).await {
                    let why = shown(&error);
                    notes.push(format!("the calibration summary could not be saved: {why}"));
                }
                Ok(())
            }
            Err(error) => {
                notes.insert(0, shown(&error));
                Err(Error::refusal(notes.join("; ")))
            }
        };
        let ready = tuning::ready(op).await.unwrap_or_default();
        let mut shown = speakers.shown.borrow_mut();
        shown.error = notes.join("; ");
        shown.can_calibrate = ready;
        shown.profile = if ready {
            TUNED
        } else {
            "Installed, not active"
        };
        result
    }
}

impl Speakers {
    /// Until the saved choice is so, or cannot be.
    async fn watch(&self, op: &Op) -> Result<(), Error> {
        let last = BACKOFF[BACKOFF.len() - 1];
        for wait in BACKOFF.into_iter().chain(std::iter::repeat(last)) {
            op.sleep(Duration::from_secs(wait)).await?;
            match self.restore(op).await {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => {
                    op.check()?;
                    let mut text = shown(&error);
                    if self.unprotected.get() {
                        text = format!("{UNPROTECTED}; {text}");
                    }
                    let mut shown = self.shown.borrow_mut();
                    (shown.can_calibrate, shown.error) = (false, text);
                    op.transition("speaker_tuning", "waiting")
                        .warning()
                        .error(&error)
                        .log();
                }
            }
        }
        Ok(())
    }

    /// One try of the monitor; `false`: again later.
    async fn restore(&self, op: &Op) -> Result<bool, Error> {
        let _turn = self.turn.lock().await;
        op.check()?;
        if !self.shown.borrow().enabled {
            // only found out, so that it can be turned on
            let supported = tuning::supported(op).await?;
            let installed = op.blocking(|op| Ok(tuning::installed(&op.env.root)));
            let installed = installed.await?;
            let mut shown = self.shown.borrow_mut();
            (shown.supported, shown.installed) = (supported, installed);
            shown.can_calibrate = false;
            shown.profile = match installed {
                true => "Installed, not verified",
                false => GENERIC,
            };
            shown.error.clear();
            return Ok(supported);
        }
        if !tuning::ready(op).await? {
            let supported = tuning::supported(op).await?;
            self.shown.borrow_mut().supported = supported;
            if !supported {
                return Ok(false);
            }
            let calibration = mixer::calibration_loaded(op).await;
            if calibration == Some(true) {
                self.unprotected.set(true);
            }
            // sound on amplifiers that do not protect the speakers can damage them: then a short gap is better;
            // an unreadable profile may be the calibration firmware too
            let playback = match self.unprotected.get() || calibration != Some(false) {
                true => Playback::MayStop,
                false => Playback::Keeps,
            };
            tuning::apply(op, playback).await?;
            if !tuning::ready(op).await? {
                let error = Error::refusal(NOT_TUNED);
                if self.unprotected.get() {
                    return Err(error);
                }
                // it ran and did not take: loading the DSPs every minute would not help. "Apply" still tries
                op.event("speaker_tuning_gave_up").warning().log();
                let mut shown = self.shown.borrow_mut();
                (shown.can_calibrate, shown.error) = (false, NOT_TUNED.to_owned());
                return Ok(true);
            }
            op.event("speaker_tuning_loaded").log();
        }
        self.shown.borrow_mut().supported = true;
        self.tuned(true, None);
        Ok(true)
    }

    /// The tuning is loaded, or the system's own.
    fn tuned(&self, on: bool, warning: Option<String>) {
        self.unprotected.set(false);
        let mut shown = self.shown.borrow_mut();
        (shown.enabled, shown.installed, shown.can_calibrate) = (on, on, on);
        shown.profile = if on { TUNED } else { GENERIC };
        shown.error = warning.unwrap_or_default();
    }

    /// The user's choice: load, then save. After an error the amplifiers are as before.
    async fn set(&self, op: &Op, on: bool) -> Result<(), Error> {
        let _turn = self.turn.lock().await;
        let before = self.shown.borrow().enabled;
        let error = match self.change(op, on, before).await {
            Ok(warning) => {
                self.tuned(on, warning);
                op.event("speaker_tuning_set").with(Key::Enabled, on).log();
                return Ok(());
            }
            Err(error) => shown(&error),
        };
        let installed = op.blocking(|op| Ok(tuning::installed(&op.env.root)));
        let installed = installed.await.unwrap_or_default();
        let ready = tuning::ready(op).await.unwrap_or_default();
        let mut shown = self.shown.borrow_mut();
        shown.installed = installed;
        shown.can_calibrate = before && ready;
        shown.profile = match (ready, installed) {
            (true, _) => TUNED,
            (_, true) => "Installed, not active",
            _ => GENERIC,
        };
        shown.error = error.clone();
        Err(Error::refusal(error))
    }

    async fn change(&self, op: &Op, on: bool, before: bool) -> Result<Option<String>, Error> {
        let load = async |op: &Op, on: bool| match on {
            true => tuning::apply(op, Playback::MayStop).await,
            false => tuning::remove(op).await,
        };
        let warning = load(op, on).await?; // it undoes itself
        let saved = async {
            if on && !tuning::ready(op).await? {
                return Err(Error::refusal(NOT_TUNED));
            }
            op.blocking(move |op| op.env.saved.update(&[(ENABLED, Some(json!(on)))]))
                .await
        };
        let Err(error) = saved.await else {
            return Ok(warning);
        };
        let error = shown(&error);
        if on == before {
            return Err(Error::refusal(error));
        }
        Err(Error::refusal(match load(&op.rollback(), before).await {
            Ok(_) => format!("{error}; previous hardware settings restored"),
            Err(back) => format!("{error}; hardware rollback failed: {}", shown(&back)),
        }))
    }
}

impl Module for Audio {
    fn start(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let found = op.blocking(|op| {
                match backups::migrate(&op.env.root, &[efi::BACKUPS, "backups"]) {
                    Ok(0) => {}
                    Ok(copied) => op.event("backups_copied").with(Key::Count, copied).log(),
                    Err(error) => {
                        let event = op.event("backup_migration_failed");
                        event.warning().error(&error).log();
                    }
                }
                let saved = &op.env.saved;
                let installed = tuning::installed(&op.env.root);
                Ok((saved.get(ENABLED)?, saved.get(LAST)?, installed))
            });
            let (enabled, last, installed) = found.await?;
            {
                let mut shown = self.speakers.shown.borrow_mut();
                shown.enabled = enabled != Some(json!(false));
                shown.installed = installed;
                shown.profile = if shown.enabled { "Pending" } else { "Checking" };
                let last = last.as_ref().and_then(Value::as_str);
                shown.last = last.unwrap_or_default().to_owned();
            }
            self.watch(&op);
            Ok(())
        })
    }

    fn call(&self, op: Op, rpc: &'static str, args: Vec<Value>) -> Fut<'_, Value> {
        Box::pin(async move {
            match rpc {
                "set_audio_fix" => self.speakers.set(&op, boolean(&args)?).await?,
                "reapply_audio_fix" => {
                    if !self.speakers.shown.borrow().enabled {
                        let text = "enable the AYANEO audio tuning first";
                        return Err(Error::refusal(text));
                    }
                    self.speakers.set(&op, true).await?;
                }
                "recalibrate_audio" => self.recalibrate(&op).await?,
                _ => return Err(not_implemented(rpc)),
            }
            Ok(Value::Null)
        })
    }

    fn state(&self) -> Map<String, Value> {
        let shown = self.speakers.shown.borrow();
        let state = json!({
            "audio_fix_supported": shown.supported,
            "audio_fix_enabled": shown.enabled,
            "audio_fix_installed": shown.installed,
            "audio_calibration_available": shown.can_calibrate,
            "audio_calibration_last": shown.last,
            "audio_profile": shown.profile,
            "audio_fix_error": shown.error,
        });
        state.as_object().cloned().unwrap_or_default()
    }

    fn unload(&self, _op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            // the stop ends the monitor's change at its next step, where it puts the DSPs and the sound back
            let _turn = self.speakers.turn.lock().await;
            if let Some(monitor) = self.monitor.take() {
                monitor.stop().await;
            }
            Ok(())
        })
    }

    /// The kernel looks in its own folders again; nothing is loaded, so sound that plays goes on. But for speakers that a
    /// calibration left without protection: nothing would give it back once the plugin is gone.
    fn uninstall(&self, op: Op) -> Fut<'_, ()> {
        Box::pin(async move {
            let left = self.speakers.unprotected.get()
                || mixer::calibration_loaded(&op).await == Some(true);
            if left && let Err(error) = protect(&op).await {
                let event = op.event("calibration_firmware_left").failure();
                event.error(&error).log();
            }
            tuning::forget(&op).await
        })
    }
}

/// Load the firmware that protects the speakers, once: an uninstall has seconds.
async fn protect(op: &Op) -> Result<(), Error> {
    let card = mixer::known_card(op).await?;
    let amplifiers = Amplifiers::new(op, card, Playback::MayStop);
    let load = amplifiers.load(Profile::Protection);
    mixer::quietly(op, card, Playback::MayStop, load).await.0
}

#[cfg(test)]
mod tests;
