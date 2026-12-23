// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! What should run: the AYANEO 3's limits, saved settings and profiles made valid, and the target and CPU choices they
//! give for a game and a power source. Nothing here reads or writes hardware.

use dk::{Map, Value, json};

use crate::core::active_app::app_id;

pub type Object = Map<String, Value>;
/// SPL, SPPT and FPPT in milliwatts.
pub type Mw = [i64; 3];

pub const NAMES: [&str; 3] = ["spl", "sppt", "fppt"];
/// The plugin's floor; the SMU takes less.
pub const FLOOR: i64 = 5_000;
/// What the SMU keeps (SPL 30 W, SPPT 43 W; measured on the 8840U) and the owner's ceiling for FPPT. Nothing above is
/// ever written.
pub const CEILINGS: Mw = [30_000, 43_000, 45_000];
/// deliberate: on battery a higher SPPT or FPPT under load makes the battery cut out and the console turns off. Only
/// the write is lowered ([`hardware`]); the panel and the saved settings keep what the user chose.
pub const BATTERY_CEILINGS: Mw = [30_000, 35_000, 40_000];
pub const PRESETS: [(&str, Mw); 3] = [
    ("silent", [10_000, 15_000, 20_000]),
    ("balanced", BALANCED),
    ("performance", [30_000, 43_000, 45_000]),
];
/// Where a fresh install starts.
const BALANCED: Mw = [15_000, 25_000, 30_000];
/// 1.2.x had other names and values for them.
const OLD_PRESETS: [(&str, &str); 3] = [
    ("Low power", "silent"),
    ("Balanced", "balanced"),
    ("Performance", "performance"),
];

pub const MAX_PROFILES: usize = 512;
const MAX_LABEL: usize = 96;

pub const BOOST: &str = "cpu_boost_enabled";
pub const EPP: &str = "epp";
pub const CPU_FIELDS: [&str; 2] = [BOOST, EPP];
const EPP_NUMBERS: [(&str, u8); 4] = [
    ("performance", 0),
    ("balance_performance", 128),
    ("balance_power", 191),
    ("power", 255),
];

/// 5 W <= SPL <= SPPT <= FPPT, each at most its ceiling.
fn clamp([spl, sppt, fppt]: Mw, most: Mw) -> Mw {
    let spl = spl.min(most[0]).max(FLOOR);
    let fppt = fppt.min(most[2]).max(spl);
    let sppt = sppt.min(most[1]).min(fppt).max(spl);
    [spl, sppt, fppt]
}

/// What is written for a target.
pub fn hardware(target: Mw, ac: bool) -> Mw {
    let target = clamp(target, CEILINGS);
    match ac {
        true => target,
        false => clamp(target, BATTERY_CEILINGS),
    }
}

/// A saved number as Python's `int()` read it.
fn whole(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(on) => Some(i64::from(*on)),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Three saved values inside the range; a missing one is its `missing`, and one that is no number makes all three the
/// default.
fn saved(values: [Option<&Value>; 3], missing: Mw) -> Mw {
    let mut read = missing;
    for (place, value) in read.iter_mut().zip(values) {
        match value.map(whole) {
            Some(Some(value)) => *place = value,
            Some(None) => return BALANCED,
            None => {}
        }
    }
    clamp(read, CEILINGS)
}

fn fields<'a>(from: &'a Object, prefix: &str) -> [Option<&'a Value>; 3] {
    NAMES.map(|name| from.get(&format!("{prefix}{name}")))
}

/// The limits under `<prefix>spl`...; `None` without an SPL.
pub fn limits(from: &Object, prefix: &str) -> Option<Mw> {
    let [spl, sppt, fppt] = fields(from, prefix);
    let spl = spl.filter(|spl| !spl.is_null())?;
    Some(saved(
        [Some(spl), sppt.or(Some(spl)), fppt.or(Some(spl))],
        BALANCED,
    ))
}

/// Save limits under `<prefix>spl`...
pub fn put(into: &mut Object, prefix: &str, target: Mw) {
    for (name, value) in NAMES.iter().zip(target) {
        into.insert(format!("{prefix}{name}"), json!(value));
    }
}

/// Save the picked limits with their name under `label`. A preset leaves the user's own ones under `<prefix>custom_`, to
/// start from when Custom is picked again.
pub fn choose(into: &mut Object, prefix: &str, label: &str, values: Mw, name: &str) {
    if !is_custom(values, name)
        && let Some(own) = limits(into, prefix)
        && is_custom(own, text(into, label))
    {
        put(into, &format!("{prefix}custom_"), own);
    }
    put(into, prefix, values);
    into.insert(label.into(), json!(name));
}

pub fn flag(from: &Object, key: &str) -> bool {
    from.get(key) == Some(&Value::Bool(true))
}

pub fn text<'a>(from: &'a Object, key: &str) -> &'a str {
    from.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A preset's name from the panel or a file.
pub fn label(value: Option<&Value>) -> String {
    let text = value.and_then(Value::as_str).unwrap_or_default();
    text.chars().take(MAX_LABEL).collect()
}

/// EPP given as a number, `0` to `255`.
pub fn epp_number(value: &str) -> Option<u8> {
    let plain =
        value.bytes().all(|b| b.is_ascii_digit()) && (value == "0" || !value.starts_with('0'));
    value.parse().ok().filter(|_| plain)
}

/// The number the kernel gives a name.
pub fn epp_named(name: &str) -> Option<u8> {
    let found = EPP_NUMBERS.iter().find(|(known, _)| *known == name);
    found.map(|(_, number)| *number)
}

/// Whether this can be an EPP at all; the kernel's list says which it takes. "custom" is only its word for numbers.
pub fn epp_valid(value: &str) -> bool {
    let name = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-';
    let named = value.starts_with(|c: char| c.is_ascii_lowercase())
        && value.len() <= 64
        && value.bytes().all(name)
        && value != "custom";
    named || epp_number(value).is_some()
}

fn valid_cpu(from: &mut Object, prefix: &str) {
    if let Some(boost) = from.get_mut(&format!("{prefix}{BOOST}"))
        && !boost.is_boolean()
    {
        *boost = Value::Null;
    }
    if let Some(epp) = from.get_mut(&format!("{prefix}{EPP}"))
        && !epp.as_str().is_some_and(epp_valid)
    {
        *epp = Value::Null;
    }
}

/// Where a fresh install starts, off until it is turned on. A 1.5.0 that only saved game profiles was on.
pub fn defaults(fresh: bool) -> Object {
    let mut state = Object::new();
    put(&mut state, "", BALANCED);
    state.insert("enabled".into(), json!(!fresh));
    state.extend(CPU_FIELDS.map(|field| (field.to_owned(), Value::Null)));
    state
}

/// The settings with every field valid.
pub fn settings(mut state: Object) -> Object {
    for key in ["enabled", "advanced_tdp_control"] {
        if !state.get(key).is_some_and(Value::is_boolean) {
            state.insert(key.into(), json!(true));
        }
    }
    for field in CPU_FIELDS {
        state.entry(field).or_insert(Value::Null);
    }
    valid_cpu(&mut state, "");
    let base = saved(fields(&state, ""), BALANCED);
    let active = fields(&state, "active_");
    let active = (active.iter().any(Option::is_some)).then(|| saved(active, base));
    put(&mut state, "", base);
    if let Some(active) = active {
        put(&mut state, "active_", active);
    }
    let name = label(state.get("active_preset"));
    state.insert("active_preset".into(), json!(name));
    state
}

/// The valid profiles. [`MAX_PROFILES`] limits only new ones: a file above it keeps all of them.
pub fn profiles(raw: Object) -> Object {
    let valid = raw.into_iter().filter_map(|(id, profile)| {
        let Value::Object(mut profile) = profile else {
            return None;
        };
        let id = app_id(&Value::String(id))?;
        let separate = flag(&profile, "ac_separate");
        profile.insert("ac_separate".into(), json!(separate));
        for prefix in ["", "ac_"] {
            let key = format!("{prefix}preset");
            let name = label(profile.get(&key));
            profile.insert(key, json!(name));
            valid_cpu(&mut profile, prefix);
            if let Some(target) = limits(&profile, prefix) {
                put(&mut profile, prefix, target);
            }
        }
        Some((id, Value::Object(profile)))
    });
    valid.collect()
}

/// The profile of a game; `None` for no game too.
pub fn profile_of<'a>(profiles: &'a Object, game: &str) -> Option<&'a Object> {
    match game {
        "" => None,
        _ => profiles.get(game)?.as_object(),
    }
}

/// Whether the charger's half of the profile runs.
pub fn on_ac(profile: &Object, ac: bool) -> bool {
    ac && flag(profile, "ac_separate")
}

/// The limits of the settings or of a profile's battery half.
pub fn base(from: &Object) -> Mw {
    limits(from, "").unwrap_or(BALANCED)
}

pub fn is_custom(target: Mw, name: &str) -> bool {
    name == "custom" || !PRESETS.iter().any(|(_, values)| *values == target)
}

/// What a choice asks for. With one slider for Custom the boosts follow it.
pub fn target(state: &Object, values: Mw, name: &str) -> Mw {
    let one_slider = state.get("advanced_tdp_control") == Some(&Value::Bool(false));
    if !one_slider || !is_custom(values, name) {
        return clamp(values, CEILINGS);
    }
    let spl = clamp([values[0]; 3], CEILINGS)[0];
    clamp([spl, spl + 10_000, spl + 15_000], CEILINGS)
}

/// The values and preset name in use: the profile's (its charger half on the charger), else the global ones.
pub fn chosen<'a>(state: &'a Object, profile: Option<&'a Object>, ac: bool) -> (Mw, &'a str) {
    match profile {
        None => (base(state), text(state, "active_preset")),
        Some(profile) if on_ac(profile, ac) => {
            let values = limits(profile, "ac_").unwrap_or_else(|| base(profile));
            (values, text(profile, "ac_preset"))
        }
        Some(profile) => (base(profile), text(profile, "preset")),
    }
}

/// What should run for a game (its profile) or without one.
pub fn wanted(state: &Object, profile: Option<&Object>, ac: bool) -> Mw {
    let (values, name) = chosen(state, profile, ac);
    target(state, values, name)
}

/// What runs, for the panel: the last applied target in watts, on battery inside its ceilings, the preset it is, and
/// whether a game's profile runs.
pub fn running(state: &Object, profile: Option<&Object>, ac: bool) -> Value {
    let active = limits(state, "active_").unwrap_or_else(|| base(state));
    let (_, chosen) = chosen(state, profile, ac);
    let found = PRESETS.iter().find(|(_, values)| *values == active);
    let name = found.filter(|_| chosen != "custom");
    let [spl, sppt, fppt] =
        hardware(active, ac).map(|mw| (mw as f64 / 1000.0).round_ties_even() as i64);
    json!({
        "spl": spl,
        "sppt": sppt,
        "fppt": fppt,
        "preset": name.map_or("custom", |(name, _)| *name),
        "game": profile.is_some(),
    })
}

/// `{"spl": 15, "sppt": 25, "fppt": 30}`
pub fn watts([spl, sppt, fppt]: Mw) -> Value {
    json!({"spl": spl / 1000, "sppt": sppt / 1000, "fppt": fppt / 1000})
}

/// CPU Boost and EPP to apply; `None` is not managed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cpu {
    pub boost: Option<bool>,
    pub epp: Option<String>,
}

impl Cpu {
    /// Of a scope: the global choice, the profile's, and its charger half's.
    pub fn of(state: &Object, profile: Option<&Object>, ac_profile: bool) -> Self {
        let mut cpu = Self::default();
        cpu.take(state, "");
        if let Some(profile) = profile {
            cpu.take(profile, "");
            if ac_profile {
                cpu.take(profile, "ac_");
            }
        }
        cpu
    }

    fn take(&mut self, from: &Object, prefix: &str) {
        let get = |field| from.get(&format!("{prefix}{field}"));
        self.boost = get(BOOST).and_then(Value::as_bool).or(self.boost);
        let epp = get(EPP).and_then(Value::as_str).map(str::to_owned);
        self.epp = epp.or(self.epp.take());
    }

    pub fn get(&self, field: &str) -> Value {
        match field {
            BOOST => json!(self.boost),
            _ => json!(self.epp),
        }
    }
}

/// Why an edit for `app` ("": Global) no longer fits the game in front.
pub fn scope_refusal(
    app: &str,
    current: &str,
    expected: Option<&str>,
    stored: bool,
    profiles: &Object,
) -> Option<&'static str> {
    if expected.is_some_and(|expected| expected != current) {
        return Some("foreground game changed");
    }
    if !stored {
        return (!app.is_empty() && app != current).then_some("game is no longer active");
    }
    // a saved profile is edited without hardware writes, so never the running game's
    if app.is_empty() {
        Some("invalid profile request")
    } else if app == current {
        Some("game is running; change its settings as the running game")
    } else if !profiles.contains_key(app) {
        Some("this game has no profile in use")
    } else {
        None
    }
}

/// A target of 1.2.x, in watts there: a preset that still exists takes its new values, anything else is Custom.
fn old_target(from: &Value, name: Option<&Value>) -> Option<(Mw, &'static str)> {
    let from = from.as_object()?;
    let name = name.and_then(Value::as_str);
    let preset = OLD_PRESETS.iter().find(|(old, _)| name == Some(old));
    if let Some((_, name)) = preset {
        let (name, values) = PRESETS.iter().find(|(new, _)| new == name)?;
        return Some((*values, name));
    }
    let mut target = Mw::default();
    for (place, value) in target.iter_mut().zip(fields(from, "")) {
        *place = value.map_or(Some(0), whole)?.saturating_mul(1000);
    }
    Some((clamp(target, CEILINGS), "custom"))
}

/// Settings and game profiles from the keys 1.2.x kept in `settings.json`; `None`: there is nothing to carry over.
pub fn from_1_2(old: &Object) -> Option<(Object, Object)> {
    let global = old
        .get("tdp")
        .and_then(|tdp| old_target(tdp, old.get("tdp_preset")));
    let boost = old.get("cpu_boost").filter(|boost| boost.is_boolean());
    let games = old.get("game_profiles").and_then(Value::as_object);
    let games = games.into_iter().flatten().filter_map(|(id, profile)| {
        let id = app_id(&json!(id))?;
        let (target, name) = old_target(profile, profile.get("preset"))?;
        let mut profile = Object::new();
        put(&mut profile, "", target);
        profile.insert("preset".into(), json!(name));
        Some((id, Value::Object(profile)))
    });
    let games: Object = games.take(MAX_PROFILES).collect();
    if global.is_none() && boost.is_none() && games.is_empty() {
        return None;
    }
    let mut state = defaults(false);
    if let Some((target, name)) = global {
        put(&mut state, "", target);
        state.insert("active_preset".into(), json!(name));
    }
    if let Some(boost) = boost {
        state.insert(BOOST.into(), boost.clone());
    }
    Some((state, games))
}
