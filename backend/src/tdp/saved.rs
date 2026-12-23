// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! `tdp_settings.json` and what giving the CPU controls back needs: the system's own values, read once before the
//! first write to any of them. Format and keys are those of 1.5.0.

use std::sync::Arc;

use dk::{Error, Value, json};

use super::cpu::{Boost, Epp, NotWritten};
use super::io::Io;
use super::limits::{self, BOOST, CPU_FIELDS, Object, flag};
use crate::core::{Env, NOTHING_LOST, Op, Store};
use crate::diag::shown;

pub const SETTINGS: &str = "settings";
pub const PROFILES: &str = "game_profiles";
/// Profiles the user turned off: a key of their own, so that no lookup can apply them.
pub const INACTIVE: &str = "inactive_game_profiles";
/// `{"pending": true[, "after_boot": id]}` until it is read, then the system's own CPU Boost and EPP.
const BASELINE: &str = "baseline";
/// What 1.2.x kept in `settings.json`.
const OLD_KEYS: [&str; 4] = ["tdp", "tdp_preset", "cpu_boost", "game_profiles"];

/// The saved choices and the CPU controls they manage. Clones share them.
#[derive(Clone)]
pub struct Saved {
    store: Store,
    pub io: Arc<dyn Io>,
}

fn boot_id(env: &Env) -> String {
    let id = env.root.text("proc/sys/kernel/random/boot_id");
    id.unwrap_or_default()
}

impl Saved {
    pub fn new(env: &Env, io: Arc<dyn Io>) -> Self {
        Self {
            store: Store::new(&env.diag, &env.settings, "tdp_settings"),
            io,
        }
    }

    /// Lost settings are no first install: nothing is applied or saved over them.
    fn usable(&self) -> Result<&Store, Error> {
        match self.store.problem() {
            None => Ok(&self.store),
            Some(why) => Err(Error::refusal(format!(
                "TDP settings recovery failed; saved power controls were left untouched. {why}"
            ))),
        }
    }

    /// Every copy is lost; the user can give them up.
    pub fn lost(&self) -> bool {
        self.store.lost().is_some()
    }

    /// Begin anew after a loss (blocking). What the CPU controls hold may still be ours, so the system's own are read
    /// after the next boot only.
    pub fn reset(&self, env: &Env) -> Result<(), Error> {
        if !self.lost() {
            return Err(Error::refusal(NOTHING_LOST));
        }
        let marker = json!({"pending": true, "after_boot": boot_id(env)});
        self.store
            .replace(Object::from_iter([(BASELINE.to_owned(), marker)]))
    }

    /// A key as it is in the file, to put back.
    pub fn raw(&self, key: &str) -> Result<Object, Error> {
        let store = self.usable()?;
        let has = |key| Ok::<_, Error>(store.get(key)?.is_some_and(|value| !value.is_null()));
        Ok(match store.get(key)? {
            Some(Value::Object(value)) => value,
            _ if key == SETTINGS => {
                limits::defaults(!has(SETTINGS)? && !has(PROFILES)? && !has(INACTIVE)?)
            }
            _ => Object::new(),
        })
    }

    pub fn settings(&self) -> Result<Object, Error> {
        Ok(limits::settings(self.raw(SETTINGS)?))
    }

    /// [`PROFILES`] or [`INACTIVE`].
    pub fn profiles(&self, key: &str) -> Result<Object, Error> {
        Ok(limits::profiles(self.raw(key)?))
    }

    /// Save these keys at once (blocking).
    pub fn save(&self, values: &[(&str, &Object)]) -> Result<(), Error> {
        let values = values.iter();
        let values = values.map(|(key, value)| (*key, Some(Value::Object((*value).clone()))));
        self.usable()?.update(&Vec::from_iter(values))
    }

    /// Before anything else uses the settings (blocking): take over what 1.2.x saved, once, and note that the system's
    /// own CPU controls are still to be read.
    pub fn prepare(&self, op: &Op) -> Result<(), Error> {
        let store = self.usable()?;
        let has = |key| Ok::<_, Error>(store.get(key)?.is_some_and(|value| !value.is_null()));
        let mut fresh = !has(SETTINGS)? && !has(PROFILES)?;
        // settings.json that cannot be read now has defaults in its place: those are nobody's choice
        if fresh && op.env.saved.problem().is_none() {
            let old = op.env.saved.all()?;
            // 1.2.x set its limits also when nobody had changed them, so its other settings are enough. Later ones
            // always leave a baseline.
            let used = !old.is_empty() && !has(BASELINE)?;
            let untouched = used.then(|| (limits::defaults(false), Object::new()));
            if let Some((settings, profiles)) = limits::from_1_2(&old).or(untouched) {
                self.save(&[(SETTINGS, &settings), (PROFILES, &profiles)])?;
                fresh = false;
                if let Err(error) = op.env.saved.update(&OLD_KEYS.map(|key| (key, None))) {
                    op.event("old_settings_kept").warning().error(&error).log();
                }
            }
        }
        if !has(BASELINE)? {
            let marker = match fresh {
                true => json!({"pending": true}),
                // the hardware may hold our own values until a boot resets it
                false => json!({"pending": true, "after_boot": boot_id(&op.env)}),
            };
            store.update(&[(BASELINE, Some(marker))])?;
        }
        Ok(())
    }

    /// Read the system's own CPU Boost and EPP once, before the first write (blocking). An error stops that write:
    /// without them nothing could be given back. One that cannot be read now is returned with the reason and read later;
    /// until then it must not be written, or the next read would take our own value for the system's.
    pub fn capture_baseline(&self, env: &Env) -> Result<Vec<(&'static str, String)>, Error> {
        let mut marker = self.raw(BASELINE)?;
        let missing = CPU_FIELDS.map(|field| (field, !marker.contains_key(field)));
        let partly = missing[0].1 != missing[1].1;
        if !flag(&marker, "pending") && !partly {
            return Ok(vec![]);
        }
        if let Some(after) = marker.get("after_boot") {
            let (after, now) = (after.as_str().unwrap_or_default(), boot_id(env));
            if after.is_empty() || now.is_empty() || after == now {
                return Ok(vec![]);
            }
        }
        let (mut found, mut unread) = (vec![], vec![]);
        for (field, _) in missing.into_iter().filter(|(_, missing)| *missing) {
            match self.cpu_read(env, field) {
                Ok(now) => found.push((field, now)),
                Err(why) => unread.push((field, why)),
            }
        }
        if found.is_empty() {
            return Ok(unread);
        }
        marker.retain(|key, _| CPU_FIELDS.contains(&key.as_str()));
        marker.extend(found.into_iter().map(|(field, now)| (field.into(), now)));
        self.save(&[(BASELINE, &marker)])?;
        Ok(unread)
    }

    /// CPU Boost or EPP as the hardware has it, null when it cannot be changed or policies differ (blocking).
    pub fn cpu_now(&self, env: &Env, field: &str) -> Value {
        self.cpu_read(env, field).unwrap_or_default()
    }

    /// The same, or why it cannot be read ("" without such a control).
    fn cpu_read(&self, env: &Env, field: &str) -> Result<Value, String> {
        let (read, now, why) = match field {
            BOOST => {
                let boost = Boost::read(&env.root, &*self.io);
                (boost.available, json!(boost.on), boost.error)
            }
            _ => {
                let epp = Epp::read(&env.root, &*self.io);
                (epp.available, json!(epp.value), epp.error)
            }
        };
        if read { Ok(now) } else { Err(why) }
    }

    /// Write CPU Boost or EPP (blocking); `false`: it was so already.
    pub fn write_cpu(
        &self,
        op: &Op,
        field: &str,
        value: &Value,
    ) -> Result<Result<bool, NotWritten>, Error> {
        op.check()?;
        let mut unread = self.capture_baseline(&op.env)?.into_iter();
        if let Some((_, why)) = unread.find(|(unread, _)| *unread == field) {
            let otherwise = match field {
                BOOST => "CPU Boost is unsupported",
                _ => "EPP is unsupported",
            };
            return Ok(Err(NotWritten::because(why, otherwise)));
        }
        Ok(match field {
            BOOST => Boost::write(op, &*self.io, value.as_bool().unwrap_or(true)),
            _ => Epp::write(op, &*self.io, value.as_str().unwrap_or_default()),
        })
    }

    /// Give back the CPU controls any choice manages; the choices stay (blocking). Both are tried.
    pub fn release(&self, op: &Op) -> Result<(), Error> {
        let (settings, profiles) = (self.settings()?, self.profiles(PROFILES)?);
        // else the defaults below would replace the system's own values; what was never read was never written either
        let unread = self.capture_baseline(&op.env)?;
        let mut baseline = self.raw(BASELINE)?;
        if flag(&baseline, "pending") {
            baseline.clear();
        }
        let baseline = limits::Cpu::of(&baseline, None, false);
        let boost = baseline.boost.unwrap_or(true);
        let epp = baseline.epp.filter(|epp| limits::epp_valid(epp));
        let epp = epp.unwrap_or_else(|| "balance_performance".into());
        let mut errors = vec![];
        for (field, name, value) in [
            (BOOST, "CPU Boost", json!(boost)),
            (limits::EPP, "EPP", json!(epp)),
        ] {
            // a game may manage a control that has no global choice
            let choices = profiles.values().filter_map(Value::as_object);
            let managed = choices.chain([&settings]).any(|choice| {
                let set = |key: &str| choice.get(key).is_some_and(|value| !value.is_null());
                set(field) || set(&format!("ac_{field}"))
            });
            if !managed || unread.iter().any(|(unread, _)| *unread == field) {
                continue;
            }
            match self.write_cpu(op, field, &value) {
                Ok(Ok(_)) => {}
                Ok(Err(not)) => errors.push(format!("{name}: {}", not.error)),
                Err(error) => errors.push(format!("{name}: {}", shown(&error))),
            }
        }
        match errors.is_empty() {
            true => Ok(()),
            false => Err(Error::refusal(errors.join("; "))),
        }
    }
}
