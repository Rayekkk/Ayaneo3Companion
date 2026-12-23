// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What the panel reads and changes; the arguments are already checked.

use dk::{Error, Value, json};

use super::change::{Halt, answer, refuse};
use super::control::{Applied, Control, Now, Plan};
use super::cpu::{Boost, Epp, status};
use super::limits::{
    self, BATTERY_CEILINGS, BOOST, CEILINGS, CPU_FIELDS, Cpu, EPP, FLOOR, MAX_PROFILES, Mw, Object,
    PRESETS, flag, profile_of, put, scope_refusal, text,
};
use super::saved::{INACTIVE, PROFILES, SETTINGS};
use crate::core::Op;
use crate::diag::{Key, shown};

/// New limits for Global (`app` "") or a game.
pub struct NewLimits {
    pub target: Mw,
    pub app: String,
    /// The preset picked with them, "" when only a slider moved.
    pub preset: String,
    /// The game the panel showed; another one refuses the change.
    pub expected: Option<String>,
    /// For a saved profile that does not run.
    pub stored: bool,
}

/// Whose CPU Boost or EPP.
pub struct CpuScope {
    pub app: String,
    pub ac_profile: bool,
    pub expected: Option<String>,
    pub stored: bool,
    /// Whether the arguments fit together.
    pub valid: bool,
}

/// The picked preset's name, else the one before.
fn picked(new: &str, before: &str) -> String {
    match new {
        "" => before.to_owned(),
        new => new.to_owned(),
    }
}

fn cpu_errors(applied: &Applied) -> Value {
    json!({"cpu_power_errors": applied.cpu_errors})
}

impl Control {
    // ---- reads ----

    pub async fn get_settings(&self, op: &Op) -> Result<Value, Error> {
        let mut state = self.saved.settings()?;
        if let Some(own) = limits::limits(&state, "custom_") {
            put(&mut state, "custom_", own);
        }
        let profiles = self.saved.profiles(PROFILES)?;
        let game = self.now(op).await?.game;
        let ac = self.inner().ac == Some(true);
        let mut running = limits::running(&state, profile_of(&profiles, &game), ac);
        running["held"] = json!(self.held());
        state.insert("running".into(), running);
        Ok(Value::Object(state))
    }

    pub async fn get_caps(&self, op: &Op) -> Result<Value, Error> {
        let (owner, error) = self.availability(op).await?;
        let inner = self.inner();
        let presets = PRESETS.map(|(name, values)| (name.to_owned(), limits::watts(values)));
        Ok(json!({
            "min": FLOOR / 1000,
            "max": limits::watts(CEILINGS),
            "battery_max": limits::watts(BATTERY_CEILINGS),
            "tdp_available": error.is_empty(),
            "tdp_error": error,
            "owner": owner,
            "readback": inner.readback,
            "helper_retry_available": !inner.helper && op.require("TDP control").is_ok(),
            "presets": Object::from_iter(presets),
        }))
    }

    pub fn get_tdp_info(&self, op: &Op) -> Value {
        let inner = self.inner();
        if !inner.ready {
            return answer(Err("not ready"), json!({"values": {}}));
        }
        let now = op.env.clock.now();
        let age = inner.info_at.map(|at| now.saturating_sub(at).as_secs_f64());
        let values = match age {
            Some(age) if age <= 6.0 => inner.info.clone(),
            _ => Object::new(),
        };
        answer(Ok(()), json!({"values": values, "sample_age_seconds": age}))
    }

    pub fn get_game_profile(&self, app: &str) -> Result<Value, Error> {
        let profiles = self.saved.profiles(PROFILES)?;
        let inactive = self.saved.profiles(INACTIVE)?;
        let used = profile_of(&profiles, app);
        let Some(profile) = used.or_else(|| profile_of(&inactive, app)) else {
            return Ok(json!({
                "exists": false,
                "active": false,
                "profile": {},
                "ac_separate": false,
                "ac_profile": {},
            }));
        };
        let state = self.saved.settings()?;
        let base = limits::base(profile);
        let half = |target: Mw, label: &str, ac| {
            let mut half = Object::new();
            put(&mut half, "", target);
            let own = if ac { "ac_custom_" } else { "custom_" };
            if let Some(own) = limits::limits(profile, own) {
                put(&mut half, "custom_", own);
            }
            half.insert(label.into(), json!(text(profile, label)));
            let cpu = Cpu::of(&state, Some(profile), ac);
            half.extend(CPU_FIELDS.map(|field| (field.to_owned(), cpu.get(field))));
            half
        };
        let ac = limits::limits(profile, "ac_").unwrap_or(base);
        Ok(json!({
            "exists": true,
            "active": used.is_some(),
            "profile": half(base, "preset", false),
            "ac_separate": flag(profile, "ac_separate"),
            "ac_profile": half(ac, "ac_preset", true),
        }))
    }

    // ---- limits ----

    /// Apply again what is saved, as after a wake.
    pub async fn reapply(&self, op: &Op) -> Result<Value, Error> {
        let _one = self.changes.lock().await;
        op.check()?;
        let state = self.saved.settings()?;
        let on = flag(&state, "enabled");
        let now = self.now(op).await?;
        let plan = Plan::of(&state, &self.saved.profiles(PROFILES)?, &now);
        if !on {
            let errors = self.apply_cpu(op, &plan.cpu).await?;
            let fields = json!({"skipped": true, "cpu_power_errors": errors});
            return Ok(answer(Ok(()), fields));
        }
        let applied = self.apply_and_keep(op, state, &plan, &now, None).await?;
        let fields = json!({"skipped": false, "cpu_power_errors": applied.cpu_errors});
        Ok(match applied.success {
            true => answer(Ok(()), fields),
            false => answer(Err(&applied.error), fields),
        })
    }

    /// Turning it off writes no limits: the AYANEO's firmware has none to hand back to, and its own cannot be read, so
    /// the last ones stay until the charger changes or the console restarts. CPU Boost and EPP go back to Global's.
    pub async fn set_enabled(&self, op: &Op, on: bool) -> Result<Value, Error> {
        let edit = async |mut state: Object, now: &Now| {
            state.insert("enabled".into(), json!(on));
            let profiles = self.saved.profiles(PROFILES)?;
            let fields = match on {
                true => cpu_errors(&self.apply_edit(op, &mut state, &profiles, now).await?),
                false => {
                    let cpu = Plan::of(&state, &profiles, now).cpu;
                    json!({"cpu_power_errors": self.apply_cpu(op, &cpu).await?})
                }
            };
            self.save(op, vec![(SETTINGS, state)]).await?;
            Ok(fields)
        };
        self.change(op, edit).await
    }

    /// Whether Custom shows three sliders, or one that sets the boosts too.
    pub async fn set_advanced(&self, op: &Op, on: bool) -> Result<Value, Error> {
        let edit = async |mut state: Object, now: &Now| {
            state.insert("advanced_tdp_control".into(), json!(on));
            let profiles = self.saved.profiles(PROFILES)?;
            let (values, name) = limits::chosen(&state, profile_of(&profiles, &now.game), now.ac);
            if flag(&state, "enabled") && limits::is_custom(values, name) {
                self.apply_edit(op, &mut state, &profiles, now).await?;
            }
            self.save(op, vec![(SETTINGS, state)]).await?;
            Ok(Value::Null)
        };
        self.change(op, edit).await
    }

    pub async fn apply_tdp(&self, op: &Op, new: NewLimits) -> Result<Value, Error> {
        let edit = async |mut state: Object, now: &Now| {
            if !flag(&state, "enabled") {
                return refuse("plugin disabled");
            }
            let mut profiles = self.saved.profiles(PROFILES)?;
            let expected = new.expected.as_deref();
            let why = scope_refusal(&new.app, &now.game, expected, new.stored, &profiles);
            if let Some(why) = why {
                return refuse(why);
            }
            if new.stored {
                return self.save_stored(op, &state, profiles, &new).await;
            }
            if new.app.is_empty() && profile_of(&profiles, &now.game).is_some() {
                return self.save_global(op, state, &new).await;
            }
            if new.app.is_empty() {
                set_global(&mut state, &new);
            } else {
                let profile = self.profile_for(op, &mut state, &mut profiles, &new.app, None);
                let profile = profile.await?;
                set_battery_half(&state, profile, &new);
            }
            let applied = self.apply_edit(op, &mut state, &profiles, now).await?;
            match new.app.is_empty() {
                true => self.save(op, vec![(SETTINGS, state)]).await?,
                false => {
                    self.save(op, vec![(SETTINGS, state), (PROFILES, profiles)])
                        .await?;
                    saved_event(op, "confirmed");
                }
            }
            let mut fields = cpu_errors(&applied);
            fields["applied"] = json!(true);
            fields["saved_only"] = json!(false);
            Ok(fields)
        };
        self.change(op, edit).await
    }

    /// Change the profile of a game that does not run: nothing is applied.
    async fn save_stored(
        &self,
        op: &Op,
        state: &Object,
        mut profiles: Object,
        new: &NewLimits,
    ) -> Result<Value, Halt> {
        if let Some(profile) = profiles.get_mut(&new.app).and_then(Value::as_object_mut) {
            set_battery_half(state, profile, new);
        }
        self.save(op, vec![(PROFILES, profiles)]).await?;
        saved_event(op, "saved");
        Ok(json!({"applied": false, "saved_only": true, "stored": true}))
    }

    /// Change Global while a game's profile runs: what is applied stays.
    async fn save_global(
        &self,
        op: &Op,
        mut state: Object,
        new: &NewLimits,
    ) -> Result<Value, Halt> {
        set_global(&mut state, new);
        match self.save(op, vec![(SETTINGS, state)]).await {
            Ok(()) => Ok(json!({
                "applied": false,
                "saved_only": true,
                "message": "Global TDP settings saved. They will apply when no game profile is active.",
            })),
            Err(error) => {
                let text = format!("Could not save global TDP settings: {}", shown(&error));
                let fields = json!({"applied": false, "saved_only": false});
                Err(Halt::Refused(answer(Err(&text), fields)))
            }
        }
    }

    // ---- profiles ----

    /// The profile of a game, a new one made from Global. Before the first profile that manages a CPU control its
    /// current value becomes the global choice, else nothing could be put back when the game ends. `required`: the
    /// control this change is about; when it cannot be read the change is refused.
    async fn profile_for<'a>(
        &self,
        op: &Op,
        state: &mut Object,
        profiles: &'a mut Object,
        app: &str,
        required: Option<&str>,
    ) -> Result<&'a mut Object, Error> {
        let creating = profile_of(profiles, app).is_none();
        if creating {
            let inactive = self.saved.profiles(INACTIVE)?;
            if inactive.contains_key(app) {
                // a second, active copy would replace the tuned one when that is turned on again
                return Err(Error::refusal(
                    "this game's profile is turned off; turn it on to change its CPU settings",
                ));
            }
            if profiles.len() + inactive.len() >= MAX_PROFILES {
                return Err(Error::refusal("maximum number of game profiles reached"));
            }
        }
        for field in CPU_FIELDS {
            if creating || required == Some(field) {
                let existing = profile_of(profiles, app);
                let known = self.keep_global_cpu(op, state, existing, field).await?;
                if !known && required == Some(field) {
                    return Err(Error::refusal(
                        "cannot safely read the global CPU baseline; game setting was not saved",
                    ));
                }
            }
        }
        if creating {
            let name = text(state, "active_preset");
            let mut profile = Object::new();
            put(&mut profile, "", limits::wanted(state, None, false));
            profile.insert("preset".into(), json!(name));
            let cpu = Cpu::of(state, None, false);
            profile.extend(CPU_FIELDS.map(|field| (field.to_owned(), cpu.get(field))));
            profiles.insert(app.into(), Value::Object(profile));
        }
        let profile = profiles.get_mut(app).and_then(Value::as_object_mut);
        profile.ok_or_else(|| Error::refusal("invalid profile request"))
    }

    /// Make the hardware's value the global choice of a control nobody managed yet. `false`: it is not known.
    async fn keep_global_cpu(
        &self,
        op: &Op,
        state: &mut Object,
        profile: Option<&Object>,
        field: &'static str,
    ) -> Result<bool, Error> {
        if state.get(field).is_some_and(|value| !value.is_null()) {
            return Ok(true);
        }
        // what the hardware has while this game's own value runs is not the global one
        if !Cpu::of(&Object::new(), profile, true).get(field).is_null() {
            return Ok(false);
        }
        let saved = self.saved.clone();
        let now = op.blocking(move |op| Ok(saved.cpu_now(&op.env, field)));
        let now = now.await?;
        let known = !now.is_null();
        if known {
            state.insert(field.into(), now);
        }
        Ok(known)
    }

    /// The charger half of a game's profile, and whether it is used.
    pub async fn set_ac_profile(
        &self,
        op: &Op,
        new: NewLimits,
        separate: bool,
    ) -> Result<Value, Error> {
        let app = new.app.as_str();
        let edit = async |mut state: Object, now: &Now| {
            let mut profiles = self.saved.profiles(PROFILES)?;
            if let Some(why) = scope_refusal(app, &now.game, None, new.stored, &profiles) {
                return refuse(why);
            }
            if !flag(&state, "enabled") {
                return refuse("plugin disabled");
            }
            let was = profile_of(&profiles, app).is_some_and(|p| flag(p, "ac_separate"));
            let starts = separate && !was;
            self.profile_for(op, &mut state, &mut profiles, app, None)
                .await?;
            if starts {
                for field in CPU_FIELDS {
                    let profile = profile_of(&profiles, app);
                    self.keep_global_cpu(op, &mut state, profile, field).await?;
                }
            }
            let cpu = Cpu::of(&state, profile_of(&profiles, app), false);
            let Some(profile) = profiles.get_mut(app).and_then(Value::as_object_mut) else {
                return refuse("invalid profile request");
            };
            if starts {
                for field in CPU_FIELDS {
                    let own = profile.entry(format!("ac_{field}")).or_insert(Value::Null);
                    if own.is_null() {
                        *own = cpu.get(field);
                    }
                }
            }
            let name = picked(&new.preset, text(profile, "ac_preset"));
            let target = limits::target(&state, new.target, &name);
            limits::choose(profile, "ac_", "ac_preset", target, &name);
            profile.insert("ac_separate".into(), json!(separate));
            if !new.stored && now.ac {
                self.apply_edit(op, &mut state, &profiles, now).await?;
            }
            self.save(op, vec![(SETTINGS, state), (PROFILES, profiles)])
                .await?;
            op.event("ac_profile_saved")
                .with(Key::Scope, "game_ac")
                .with(Key::Enabled, separate)
                .log();
            Ok(Value::Null)
        };
        self.change(op, edit).await
    }

    pub async fn delete_profile(&self, op: &Op, app: &str) -> Result<Value, Error> {
        let edit = async |state: Object, now: &Now| {
            let mut profiles = self.saved.profiles(PROFILES)?;
            let mut inactive = self.saved.profiles(INACTIVE)?;
            profiles.shift_remove(app);
            inactive.shift_remove(app);
            self.follow(op, state, profiles, inactive, app, now).await
        };
        let result = self.change(op, edit).await;
        done_event(op, "profile_deleted", &result);
        result
    }

    /// Use a game's own profile, or keep it for later so that the game follows Global.
    pub async fn use_profile(&self, op: &Op, app: &str, on: bool) -> Result<Value, Error> {
        let edit = async |mut state: Object, now: &Now| {
            let mut profiles = self.saved.profiles(PROFILES)?;
            let mut inactive = self.saved.profiles(INACTIVE)?;
            if !on {
                if let Some(profile) = profiles.shift_remove(app) {
                    inactive.insert(app.into(), profile);
                }
            } else if let Some(profile) = inactive.shift_remove(app) {
                profiles.entry(app).or_insert(profile);
            } else {
                self.profile_for(op, &mut state, &mut profiles, app, None)
                    .await?;
            }
            self.follow(op, state, profiles, inactive, app, now).await
        };
        let result = self.change(op, edit).await;
        let event = match on {
            true => "profile_active",
            false => "profile_inactive",
        };
        done_event(op, event, &result);
        result
    }

    /// Apply what `app` runs after an edit of its profile when it is in front, then save everything.
    async fn follow(
        &self,
        op: &Op,
        mut state: Object,
        profiles: Object,
        inactive: Object,
        app: &str,
        now: &Now,
    ) -> Result<Value, Halt> {
        let runs = flag(&state, "enabled") && now.game == app;
        let limitless = runs && self.limitless(op).await?;
        if limitless {
            // a profile has CPU settings too; the limits follow once something sets them again
            let cpu = Plan::of(&state, &profiles, now).cpu;
            self.apply_cpu(op, &cpu).await?;
        } else if runs {
            self.apply_edit(op, &mut state, &profiles, now).await?;
        }
        self.save_all(op, state, profiles, inactive).await?;
        if limitless {
            self.inner().pending.get_or_insert("game");
        }
        Ok(Value::Null)
    }

    async fn save_all(
        &self,
        op: &Op,
        state: Object,
        profiles: Object,
        inactive: Object,
    ) -> Result<(), Error> {
        let values = vec![
            (SETTINGS, state),
            (PROFILES, profiles),
            (INACTIVE, inactive),
        ];
        self.save(op, values).await
    }

    // ---- CPU Boost and EPP ----

    /// Both controls, what the scope saved, and how the last change went (`None`: there was none).
    async fn cpu_status(
        &self,
        op: &Op,
        scope: &CpuScope,
        done: Option<Result<(), String>>,
    ) -> Result<Value, Error> {
        let now = self.now(op).await?;
        let io = self.saved.io.clone();
        let read = op.blocking(move |op| {
            let root = &op.env.root;
            Ok((Boost::read(root, &*io), Epp::read(root, &*io)))
        });
        let (boost, epp) = read.await?;
        let (state, profiles) = (self.saved.settings()?, self.saved.profiles(PROFILES)?);
        let cpu = Cpu::of(&state, profile_of(&profiles, &scope.app), scope.ac_profile);
        let mut status = status(&boost, &epp);
        status["profile"] = cpu_profile(scope, cpu_runs(&state, &profiles, scope, &now), &cpu);
        if let Some(saved) = &cpu.epp
            && let Some(used) = epp.nearest(saved).filter(|used| used != saved)
        {
            status["epp"]["compatibility_note"] = json!(format!(
                "This kernel supports EPP presets only. Saved EPP {saved} uses {} when this profile is active. The \
                 exact saved value is retained for newer kernels.",
                used.replace('_', " ")
            ));
        }
        let done = done.unwrap_or_else(|| {
            let errors = [boost.error, epp.error];
            let errors = errors.into_iter().filter(|error| !error.is_empty());
            let errors = Vec::from_iter(errors).join("; ");
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors)
            }
        });
        Ok(answer(
            done.as_ref().copied().map_err(String::as_str),
            status,
        ))
    }

    pub async fn get_cpu(&self, op: &Op, scope: &CpuScope) -> Value {
        let _one = self.changes.lock().await; // never the middle of a change
        let done = (!scope.valid).then(|| Err("invalid CPU profile context".to_owned()));
        let status = self.cpu_status(op, scope, done).await;
        status.unwrap_or_else(|error| {
            op.event("cpu_status_failed")
                .warning()
                .error(&error)
                .repeat()
                .log();
            no_cpu_status(scope, "CPU power controls unavailable")
        })
    }

    pub async fn set_cpu(
        &self,
        op: &Op,
        field: &'static str,
        value: &Value,
        scope: &CpuScope,
    ) -> Value {
        let _one = self.changes.lock().await;
        let done = match scope.valid {
            false => Err("invalid CPU profile context".to_owned()),
            true => {
                let changed = self.change_cpu(op, field, value, scope).await;
                changed.unwrap_or_else(|error| {
                    op.event("cpu_profile_failed")
                        .warning()
                        .error(&error)
                        .with(Key::Attribute, field)
                        .log();
                    Err(shown(&error))
                })
            }
        };
        let status = self.cpu_status(op, scope, Some(done)).await;
        status.unwrap_or_else(|_| no_cpu_status(scope, "CPU power operation failed"))
    }

    /// Save one CPU choice, then apply it when it is the one that runs. The inner `Err` is a refusal.
    async fn change_cpu(
        &self,
        op: &Op,
        field: &'static str,
        value: &Value,
        scope: &CpuScope,
    ) -> Result<Result<(), String>, Error> {
        op.check()?;
        let refused = |text: &str| Ok(Err(text.to_owned()));
        let app = scope.app.as_str();
        let now = self.now(op).await?;
        let (mut state, mut profiles) = (self.saved.settings()?, self.saved.profiles(PROFILES)?);
        let expected = scope.expected.as_deref();
        if let Some(why) = scope_refusal(app, &now.game, expected, scope.stored, &profiles) {
            return refused(why);
        }
        if !app.is_empty() && !flag(&state, "enabled") {
            return refused("plugin disabled");
        }
        let separate = profile_of(&profiles, app).is_some_and(|p| flag(p, "ac_separate"));
        if scope.ac_profile && !separate {
            return refused("separate AC profile is disabled");
        }
        let io = self.saved.io.clone();
        let wanted = value.clone();
        let usable = op.blocking(move |op| {
            let root = &op.env.root;
            let (available, error) = if field == BOOST {
                if !wanted.is_boolean() {
                    return Ok(Err("invalid CPU Boost value".into()));
                }
                let boost = Boost::read(root, &*io);
                (boost.available, boost.error)
            } else {
                let epp = Epp::read(root, &*io);
                if !wanted.as_str().is_some_and(|wanted| epp.takes(wanted)) {
                    return Ok(Err("invalid or unsupported EPP value".into()));
                }
                (epp.available, epp.error)
            };
            Ok(match (available, error.is_empty()) {
                (true, _) => Ok(()),
                (false, true) => Err("CPU control is unsupported".into()),
                (false, false) => Err(error),
            })
        });
        if let Err(why) = usable.await? {
            return Ok(Err(why));
        }
        if app.is_empty() {
            state.insert(field.into(), value.clone());
        } else {
            let profile = self.profile_for(op, &mut state, &mut profiles, app, Some(field));
            let profile = profile.await?;
            let ac_field = format!("ac_{field}");
            // a charger half without its own value follows the battery half: keep it where it is
            if !scope.ac_profile && separate && profile.get(&ac_field).is_none_or(Value::is_null) {
                let now = Cpu::of(&state, Some(profile), true).get(field);
                profile.insert(ac_field.clone(), now);
            }
            let key = match scope.ac_profile {
                true => ac_field,
                false => field.to_owned(),
            };
            profile.insert(key, value.clone());
        }
        let runs = !scope.stored && cpu_runs(&state, &profiles, scope, &now);
        let mut before = vec![(SETTINGS, self.saved.raw(SETTINGS)?)];
        let mut after = vec![(SETTINGS, state)];
        if !app.is_empty() {
            before.push((PROFILES, self.saved.raw(PROFILES)?));
            after.push((PROFILES, profiles));
        }
        // saved before the write: the choice is what makes an uninstall put the control back, so a crash between the
        // two leaves nothing changed for good
        if let Err(error) = self.save(op, after).await {
            return Ok(Err(format!("settings persist failed: {}", shown(&error))));
        }
        if runs {
            let (saved, value) = (self.saved.clone(), value.clone());
            let write = op.blocking(move |op| saved.write_cpu(op, field, &value));
            if let Err(not) = write.await? {
                // when not everything was put back the choice stays, and with it the way back
                if not.restored
                    && let Err(error) = self.save(op, before).await
                {
                    let error = shown(&error);
                    return Ok(Err(format!(
                        "{}; settings revert failed: {error}",
                        not.error
                    )));
                }
                return Ok(Err(not.error));
            }
        }
        let name = match scope.ac_profile {
            true => "game_ac",
            false if app.is_empty() => "global",
            false => "game",
        };
        op.event("cpu_profile_saved")
            .with(Key::Attribute, field)
            .with(Key::Scope, name)
            .with(Key::Outcome, if runs { "applied" } else { "saved" })
            .log();
        Ok(Ok(()))
    }
}

fn set_global(state: &mut Object, new: &NewLimits) {
    let name = picked(&new.preset, text(state, "active_preset"));
    let target = limits::target(state, new.target, &name);
    limits::choose(state, "", "active_preset", target, &name);
}

fn set_battery_half(state: &Object, profile: &mut Object, new: &NewLimits) {
    let name = picked(&new.preset, text(profile, "preset"));
    let target = limits::target(state, new.target, &name);
    limits::choose(profile, "", "preset", target, &name);
}

/// Whether the scope's CPU choice is the one that runs.
fn cpu_runs(state: &Object, profiles: &Object, scope: &CpuScope, now: &Now) -> bool {
    let on = flag(state, "enabled");
    if scope.app.is_empty() {
        return !on || profile_of(profiles, &now.game).is_none();
    }
    let profile = profile_of(profiles, &scope.app);
    let ac = profile.is_some_and(|profile| limits::on_ac(profile, now.ac));
    on && now.game == scope.app && scope.ac_profile == ac
}

fn saved_event(op: &Op, outcome: &str) {
    op.event("profile_saved")
        .with(Key::Scope, "game")
        .with(Key::Outcome, outcome)
        .log();
}

fn done_event(op: &Op, action: &str, result: &Result<Value, Error>) {
    let event = op.event(action).with(Key::Scope, "game");
    match result.as_ref().is_ok_and(|answer| answer["ok"] == true) {
        true => event.with(Key::Outcome, "confirmed").log(),
        false => event.warning().with(Key::Outcome, "failed").log(),
    }
}

fn cpu_profile(scope: &CpuScope, active: bool, cpu: &Cpu) -> Value {
    json!({
        "app_id": scope.app,
        "ac_profile": scope.ac_profile,
        "active": active,
        BOOST: cpu.get(BOOST),
        EPP: cpu.get(EPP),
    })
}

/// The same shape when nothing can be read.
fn no_cpu_status(scope: &CpuScope, error: &str) -> Value {
    let (mut boost, mut epp) = (Boost::default(), Epp::default());
    boost.error = error.into();
    epp.error = error.into();
    let mut status = status(&boost, &epp);
    status["profile"] = cpu_profile(scope, false, &Cpu::default());
    answer(Err(error), status)
}
