// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The transaction around every change of the user.

use dk::rpc::{fail, ok, with};
use dk::{Error, Map, Value, json};

use super::control::{Applied, Control, Now, Plan};
use super::limits::{CPU_FIELDS, Cpu, Object, flag, put};
use super::saved::PROFILES;
use crate::core::Op;
use crate::core::work::STOPPED;
use crate::diag::{Key, shown};

/// Why a change of the user ends early.
pub enum Halt {
    /// It does not fit, and nothing was written; the answer says why.
    Refused(Value),
    /// The limits were not applied.
    Hardware(Applied),
    Failed(Error),
}

impl From<Error> for Halt {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

pub fn refuse<T>(text: &str) -> Result<T, Halt> {
    Err(Halt::Refused(fail(text, None)))
}

/// TDP's answers are flat, as the panel has always got them: fields beside `ok`, and `error` for a failure.
pub fn answer(result: Result<(), &str>, fields: Value) -> Value {
    let answer = match result {
        Ok(()) => ok(None),
        Err(text) => fail(text, None),
    };
    with(answer, fields.as_object().unwrap_or(&Map::new()))
}

impl Control {
    /// One change of the user. What it did to the hardware is undone when the hardware refuses the rest or it cannot be
    /// saved; when it did nothing there is nothing to undo, and the answer is only the reason. `edit` gets the settings
    /// as they are and gives the answer's fields.
    pub async fn change(
        &self,
        op: &Op,
        edit: impl AsyncFnOnce(Object, &Now) -> Result<Value, Halt>,
    ) -> Result<Value, Error> {
        let _one = self.changes.lock().await;
        op.check()?;
        let now = self.now(op).await?;
        let state = self.saved.settings()?;
        let mut before = Plan::of(&state, &self.saved.profiles(PROFILES)?, &now);
        // what nobody manages may change too: a game's first profile brings its own
        if before.cpu.boost.is_none() || before.cpu.epp.is_none() {
            let saved = self.saved.clone();
            let found = op.blocking(move |op| {
                let now = |field: &str| (field.to_owned(), saved.cpu_now(&op.env, field));
                Ok(Cpu::of(
                    &Object::from_iter(CPU_FIELDS.map(now)),
                    None,
                    false,
                ))
            });
            let found = found.await?;
            before.cpu.boost = before.cpu.boost.or(found.boost);
            before.cpu.epp = before.cpu.epp.take().or(found.epp);
        }
        let writes = self.inner().writes;
        // without RyzenAdj no limits are written, so only the CPU controls are to undo
        let on = flag(&state, "enabled") && self.inner().helper;
        let result = match edit(state, &now).await {
            Ok(fields) => Ok(answer(Ok(()), fields)),
            Err(Halt::Refused(answer)) => Ok(answer),
            Err(halt) => {
                let wrote = self.inner().writes != writes;
                let undone = match wrote {
                    false => "",
                    true if self.undo(&op.rollback(), &before, on, now.ac).await => {
                        "; previous target restored"
                    }
                    true => "; hardware rollback failed; check limits",
                };
                halted(halt, undone)
            }
        };
        self.tell_preset(&op.env);
        result
    }

    async fn undo(&self, op: &Op, before: &Plan, on: bool, ac: bool) -> bool {
        let restored = async {
            if !on {
                return Ok(self.apply_cpu(op, &before.cpu).await?.is_empty());
            }
            let applied = self.apply(op, before, ac, false, Some("rollback")).await?;
            Ok::<_, Error>(applied.success && applied.cpu_errors.is_empty())
        };
        let restored = restored.await.unwrap_or_else(|error| {
            op.event("rollback")
                .failure()
                .error(&error)
                .with(Key::Restored, false)
                .with(Key::Stage, "hardware")
                .repeat()
                .log();
            false
        });
        if !restored {
            self.inner().pending = Some("rollback"); // the passes go on trying
        }
        restored
    }

    /// Apply what should run after an edit that is not saved yet, and note it in `state` as running.
    pub async fn apply_edit(
        &self,
        op: &Op,
        state: &mut Object,
        profiles: &Object,
        now: &Now,
    ) -> Result<Applied, Halt> {
        let plan = Plan::of(state, profiles, now);
        let applied = self.apply(op, &plan, now.ac, true, None).await?;
        if !applied.success {
            return Err(Halt::Hardware(applied));
        }
        put(state, "active_", plan.target);
        Ok(applied)
    }
}

/// The answer of a change that ended early, and what became of its traces in the hardware.
fn halted(halt: Halt, undone: &str) -> Result<Value, Error> {
    match halt {
        Halt::Refused(answer) => Ok(answer),
        Halt::Hardware(applied) => {
            let text = match applied.error.as_str() {
                "" => "TDP apply failed",
                text => text,
            };
            let fields = json!({"returncode": applied.code});
            Ok(answer(Err(&format!("{text}{undone}")), fields))
        }
        Halt::Failed(error) if error.name() == STOPPED => Err(error),
        Halt::Failed(error) => Err(Error::refusal(format!(
            "TDP operation failed: {}{undone}",
            shown(&error)
        ))),
    }
}
