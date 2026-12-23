// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Curves, saved settings and how fast the fan may change: decisions only, no hardware.
//!
//! The embedded controller takes a duty in percent, so curves are in percent. Measured on the console: 10 % turns at
//! about 712 RPM, 100 % at about 5540, and anything below 10 % stops the fan.

use std::collections::{BTreeMap, VecDeque};

use dk::{Error, Value, json};

/// The slowest speed that runs reliably; below it there is only a stop (0).
pub const MIN_PCT: i64 = 10;
pub const MAX_PCT: i64 = 100;
/// The 100 °C point never runs slower than this.
pub const LAST_MIN_PCT: i64 = 40;
/// Full speed at once from here, whatever the curve says.
pub const HARD_MAX_C: f64 = 100.0;
/// The most one sample may raise the speed.
const RISE_CAP: i64 = 40;
/// One step down, at most every two seconds.
const FALL_STEP: i64 = 5;
pub const RPM_AT_MIN: f64 = 712.0;
pub const RPM_PER_PCT: f64 = (5540.0 - RPM_AT_MIN) / 90.0;
pub const PRESETS: [&str; 4] = ["silent", "balanced", "performance", "custom"];
const SCHEMA: i64 = 1;
/// A fan restarted from a stop runs at least this long and stops only this far below the temperature it started at;
/// without it a console that idles around the curve's stop point starts and stops the fan every half a minute.
const STOP_MIN_RUN_S: f64 = 60.0;
const STOP_HYSTERESIS_C: f64 = 5.0;

/// Eight `[°C, %]` points.
pub type Curve = [[i64; 2]; 8];

/// Starting points for editing, not firmware profiles.
pub const SILENT: Curve = [
    [0, 0],
    [35, 0],
    [45, 31],
    [55, 38],
    [65, 50],
    [75, 69],
    [85, 88],
    [100, 100],
];
pub const BALANCED: Curve = [
    [0, 31],
    [35, 31],
    [45, 38],
    [55, 50],
    [65, 63],
    [75, 77],
    [85, 92],
    [100, 100],
];
pub const AGGRESSIVE: Curve = [
    [0, 42],
    [35, 48],
    [45, 58],
    [55, 71],
    [65, 83],
    [75, 94],
    [85, 100],
    [100, 100],
];

fn invalid(text: impl Into<String>) -> Error {
    Error::new(dk::INVALID, text)
}

pub fn valid_pct(pct: i64) -> bool {
    pct == 0 || (MIN_PCT..=MAX_PCT).contains(&pct)
}

/// What the tach of a healthy fan says at this speed.
pub fn expected_rpm(pct: i64) -> f64 {
    match pct > 0 {
        true => RPM_AT_MIN + (pct - MIN_PCT) as f64 * RPM_PER_PCT,
        false => 0.0,
    }
}

/// Whether a stop was asked for too long ago; a rotor coasting down from full speed can take more than 12 s.
pub fn stop_timed_out(rpm: i64, elapsed: f64, settle: f64) -> bool {
    elapsed > settle && rpm != 0
}

pub fn validate_curve(value: &Value) -> Result<Curve, Error> {
    let points = value.as_array().filter(|points| points.len() == 8);
    let points = points.ok_or_else(|| invalid("A curve must contain exactly eight points."))?;
    let mut curve = [[0; 2]; 8];
    let (mut last_t, mut last_pct) = (-1, 0);
    for (i, point) in points.iter().enumerate() {
        let Some([t, pct]) = point.as_array().map(Vec::as_slice) else {
            return Err(invalid("Invalid curve point."));
        };
        let (Some(t), Some(pct)) = (t.as_i64(), pct.as_i64()) else {
            return Err(invalid("Temperature and speed must be integers."));
        };
        if !(last_t < t && t <= 100) || !valid_pct(pct) || pct < last_pct {
            return Err(invalid(
                "Curve points must be ordered and inside the validated operating range.",
            ));
        }
        if i == 7 && (t != 100 || pct < LAST_MIN_PCT) {
            return Err(invalid(format!(
                "The last point must be at 100°C and run at least {LAST_MIN_PCT}%."
            )));
        }
        curve[i] = [t, pct];
        (last_t, last_pct) = (t, pct);
    }
    Ok(curve)
}

/// What the user chose, as saved under `state` in fan_settings.json.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    /// Grows with every change, so that a panel cannot overwrite what it has not seen.
    pub revision: i64,
    pub global: Curve,
    /// Curves for power presets, used when `assign` is on.
    pub presets: BTreeMap<String, Curve>,
    pub assign: bool,
    /// Why an error turned the fan off, until the user turns it on again.
    pub stopped: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            revision: 0,
            global: BALANCED,
            presets: BTreeMap::new(),
            assign: false,
            stopped: String::new(),
        }
    }
}

impl Settings {
    /// Its own schema only: anything else waits for the user. Unknown keys are dropped.
    pub fn parse(value: &Value) -> Result<Self, Error> {
        if value.get("schema").and_then(Value::as_i64) != Some(SCHEMA) {
            return Err(invalid(
                "Unsupported fan settings schema; review before enabling.",
            ));
        }
        let revision = value.get("revision").and_then(Value::as_i64);
        let (Some(enabled), Some(revision)) = (
            value.get("enabled").and_then(Value::as_bool),
            revision.filter(|r| *r >= 0),
        ) else {
            return Err(invalid("Invalid fan settings intent."));
        };
        let saved = value.get("presets").and_then(Value::as_object);
        let saved = saved.filter(|p| p.keys().all(|name| PRESETS.contains(&name.as_str())));
        let saved = saved.ok_or_else(|| invalid("Unknown Companion preset assignment."))?;
        let assign = match value.get("assign_tdp_presets") {
            None => Some(false),
            Some(assign) => assign.as_bool(),
        };
        let assign = assign.ok_or_else(|| invalid("TDP curve assignments must be a boolean."))?;
        let global = validate_curve(value.get("global_curve").unwrap_or(&Value::Null))?;
        let mut presets = BTreeMap::new();
        for (name, curve) in saved {
            presets.insert(name.clone(), validate_curve(curve)?);
        }
        Ok(Self {
            enabled,
            revision,
            global,
            presets,
            assign,
            stopped: match value.get("stopped").and_then(Value::as_str) {
                Some(reason) if !enabled => reason.into(),
                _ => String::new(),
            },
        })
    }

    pub fn to_json(&self) -> Value {
        let mut value = json!({"schema": SCHEMA, "enabled": self.enabled, "revision": self.revision,
            "global_curve": self.global, "presets": self.presets, "assign_tdp_presets": self.assign});
        if !self.stopped.is_empty() {
            value["stopped"] = json!(self.stopped);
        }
        value
    }
}

/// The speed a curve asks for at this temperature, rounded up: never slower than the line.
pub fn target_for(curve: &Curve, temperature: f64) -> i64 {
    if temperature >= HARD_MAX_C {
        return MAX_PCT;
    }
    if temperature <= curve[0][0] as f64 {
        return curve[0][1];
    }
    for pair in curve.windows(2) {
        let ([a, p1], [b, p2]) = (pair[0], pair[1]);
        if temperature <= b as f64 {
            let raw = p1 as f64 + (p2 - p1) as f64 * (temperature - a as f64) / (b - a) as f64;
            return match raw > 0.0 {
                true => MIN_PCT.max(raw.ceil() as i64),
                false => 0,
            };
        }
    }
    curve[7][1]
}

/// The commanded speed over time. It rises within three samples; it falls after 2 °C of cooling and 5 s, by 5 % every
/// 2 s. Zero is a real stop, and it ends at once when it gets warm. At 100 °C full speed skips every wait.
pub struct CurveControl {
    pub target: i64,
    started: f64,
    /// When and at which temperature a stop ended; `None`: there was none yet.
    restarted: Option<(f64, f64)>,
    peak: f64,
    cool_since: Option<f64>,
    last_down: f64,
    /// After a change of the curve it goes down without waiting for the temperature to fall.
    settling: bool,
    history: VecDeque<(f64, i64)>,
}

impl CurveControl {
    pub fn new(now: f64, temperature: f64, curve: &Curve) -> Self {
        let target = target_for(curve, temperature);
        Self {
            target,
            started: now,
            restarted: None,
            peak: temperature,
            cool_since: None,
            last_down: now,
            settling: false,
            history: VecDeque::from([(now, target)]),
        }
    }

    /// The curve changed.
    pub fn retarget(&mut self, temperature: f64, now: f64) {
        self.settling = true;
        self.peak = temperature;
        self.cool_since = Some(now);
        self.last_down = now;
    }

    fn remember(&mut self, now: f64) {
        if self.history.back().is_none_or(|last| last.1 != self.target) {
            self.history.push_back((now, self.target));
        }
        while self.history.len() > 1 && self.history[1].0 <= now - 12.0 {
            self.history.pop_front();
        }
    }

    fn spin_up(&mut self, now: f64, temperature: f64) {
        self.started = now;
        self.history.clear();
        self.restarted = Some((now, temperature));
    }

    /// Full speed now. A healthy rotor still gets its time to accelerate, and repeated hot samples do not renew it.
    pub fn force_max(&mut self, now: f64, temperature: f64) {
        if self.target == 0 {
            self.spin_up(now, temperature);
        }
        self.target = MAX_PCT;
        self.peak = temperature;
        self.cool_since = None;
        self.settling = false;
        self.remember(now);
    }

    /// Whether the fan may stop again; its first stop never waits.
    fn may_stop(&self, now: f64, temperature: f64) -> bool {
        self.restarted.is_none_or(|(since, started_at)| {
            now - since >= STOP_MIN_RUN_S
                && (self.settling || temperature <= started_at - STOP_HYSTERESIS_C)
        })
    }

    pub fn step(&mut self, curve: &Curve, temperature: f64, now: f64) -> i64 {
        let desired = target_for(curve, temperature);
        if temperature >= HARD_MAX_C {
            self.force_max(now, temperature);
            return self.target;
        }
        if self.target == 0 && desired > 0 {
            self.spin_up(now, temperature);
            self.target = desired;
            self.peak = temperature;
            self.settling = false;
        }
        if desired > self.target {
            self.target = desired.min(self.target + RISE_CAP);
            self.peak = temperature;
            self.cool_since = None;
            self.settling = false;
        } else if desired < self.target {
            if temperature > self.peak + 2.0 && desired > target_for(curve, self.peak) {
                self.settling = false;
            }
            if temperature <= self.peak - 2.0 || self.settling {
                let since = *self.cool_since.get_or_insert(now);
                if now - since >= 5.0 && now - self.last_down >= 2.0 {
                    let next = desired.max(self.target - FALL_STEP);
                    self.target = match (next < MIN_PCT, self.may_stop(now, temperature)) {
                        (false, _) => next,
                        (true, true) => 0,
                        (true, false) => MIN_PCT,
                    };
                    self.last_down = now;
                    if self.target == desired {
                        self.settling = false;
                        self.peak = temperature;
                    }
                }
            } else {
                self.cool_since = None;
                self.peak = self.peak.max(temperature);
            }
        } else {
            self.cool_since = None;
            self.peak = self.peak.max(temperature);
        }
        self.remember(now);
        self.target
    }

    /// Whether the fan turns far slower than the lowest speed asked of it within the last 12 s, so a rising target gets
    /// its time and repeated edits hide nothing.
    pub fn is_stalled(&self, rpm: i64, now: f64, grace: f64) -> bool {
        let lowest = self.history.iter().map(|(_, target)| *target).min();
        let required = expected_rpm(MIN_PCT.max(lowest.unwrap_or(MIN_PCT)));
        self.target > 0 && now - self.started > grace && (rpm as f64) < 0.6 * required
    }
}
