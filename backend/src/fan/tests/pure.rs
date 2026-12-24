// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The decisions and the writes to the device; where 1.5.0 decided the same, against its answers (tests/vectors.py).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dk::{Error, Value, json};

use crate::core::testing::{Scratch, vectors};
use crate::fan::hwmon::*;
use crate::fan::legacy_units;
use crate::fan::measured_readings;
use crate::fan::policy::*;

fn arg(case: &Value, i: usize) -> f64 {
    case["in"][i].as_f64().unwrap()
}

#[test]
fn the_rules_of_a_curve_are_those_of_1_5_0() {
    for case in vectors("fan", "validate_curve") {
        match validate_curve(&case["in"][0]) {
            Ok(curve) => assert_eq!(case["out"], json!(curve)),
            Err(error) => {
                let error = format!("{}: {}", error.name(), error.message());
                assert_eq!(case["error"], error, "{case}");
            }
        }
    }
    for case in vectors("fan", "valid_pct") {
        let valid = case["in"][0].as_i64().is_some_and(valid_pct);
        assert_eq!(case["out"], valid, "{case}");
    }
    let ordered = "Curve points must be ordered and inside the validated operating range.";
    let last = "The last point must be at 100°C and run at least 40%.";
    let whole = "Temperature and speed must be integers.";
    for (at, point, text) in [
        (0, json!([-1, 31]), ordered),
        (0, json!([0, 9]), ordered),
        (5, json!([65, 77]), ordered),
        (6, json!([85, 76]), ordered),
        (7, json!([100, 101]), ordered),
        (7, json!([99, 100]), last),
        (2, json!([true, 38]), whole),
        (2, json!([45, 38.5]), whole),
        (0, json!([0, 31, 1]), "Invalid curve point."),
        (0, json!("ab"), "Invalid curve point."),
    ] {
        let mut curve = json!(BALANCED);
        curve[at] = point;
        let error = validate_curve(&curve).unwrap_err();
        assert_eq!((error.name(), error.message()), (dk::INVALID, text));
    }
    for (pct, valid) in [(39, false), (40, true)] {
        let mut curve = BALANCED.map(|[t, _]| [t, 0]);
        curve[7][1] = pct;
        assert_eq!(validate_curve(&json!(curve)).is_ok(), valid, "{pct}");
    }
}

#[test]
fn a_curve_asks_for_the_speeds_of_1_5_0() {
    for case in vectors("fan", "target_for") {
        let curve = validate_curve(&case["in"][0]).unwrap();
        assert_eq!(case["out"], target_for(&curve, arg(&case, 1)), "{case}");
    }
    for case in vectors("fan", "expected_rpm") {
        let rpm = expected_rpm(arg(&case, 0) as i64);
        assert_eq!(case["out"].as_f64(), Some(rpm), "{case}");
    }
    for case in vectors("fan", "stop_timed_out") {
        let late = stop_timed_out(arg(&case, 0) as i64, arg(&case, 1), 20.0);
        assert_eq!(case["out"], late, "{case}");
    }
}

#[test]
fn percent_and_duty_are_converted_as_in_1_5_0() {
    for case in vectors("fan", "pwm_for") {
        assert_eq!(case["out"], pwm_for(arg(&case, 0) as i64), "{case}");
    }
    for case in vectors("fan", "pct_for") {
        assert_eq!(case["out"], pct_for(arg(&case, 0) as i64), "{case}");
    }
    for case in vectors("fan", "same_target") {
        let drive = match &case["in"][0] {
            Value::Null => Drive::Automatic,
            Value::String(_) => Drive::Other(0),
            pct => Drive::Manual(pct.as_i64().unwrap()),
        };
        assert_eq!(drive.to_json(), case["in"][0]);
        assert_eq!(case["out"], drive.is(case["in"][1].as_i64()), "{case}");
    }
}

#[test]
fn settings_are_read_and_written_as_1_5_0_did() {
    let saved = json!({"schema": 1, "enabled": true, "revision": 7, "global_curve": SILENT,
        "presets": {"custom": AGGRESSIVE}, "assign_tdp_presets": true});
    let settings = Settings::parse(&saved).unwrap();
    assert_eq!(settings.to_json(), saved);
    let mut older = saved.clone();
    let keys = older.as_object_mut().unwrap();
    keys.shift_remove("assign_tdp_presets");
    older["display_unit"] = json!("rpm");
    let older = Settings::parse(&older).unwrap().to_json();
    assert_eq!(older["assign_tdp_presets"], false);
    assert!(older.get("display_unit").is_none());
    // why it was turned off counts only while it is off
    for (enabled, stopped) in [(true, ""), (false, "Fan stalled.")] {
        let mut saved = saved.clone();
        saved["enabled"] = json!(enabled);
        saved["stopped"] = json!("Fan stalled.");
        assert_eq!(Settings::parse(&saved).unwrap().stopped, stopped);
    }
    let mut other = saved.clone();
    for schema in [
        json!(0),
        json!(2),
        json!(true),
        json!(1.0),
        json!("1"),
        json!(null),
    ] {
        other["schema"] = schema;
        assert!(Settings::parse(&other).is_err(), "{other}");
    }
    let defaults = Settings::default().to_json();
    let expected = json!({"schema": 1, "enabled": false, "revision": 0, "global_curve": BALANCED, "presets": {},
        "assign_tdp_presets": false});
    assert_eq!(defaults, expected);
}

/// The last point may ask for as little as 40 %.
#[test]
fn a_hundred_degrees_is_full_speed_at_once() {
    let mut curve = BALANCED.map(|[t, _]| [t, 0]);
    curve[7][1] = LAST_MIN_PCT;
    for hot in [100.0, 105.0] {
        assert_eq!(target_for(&curve, hot), MAX_PCT);
        let mut control = CurveControl::new(0.0, 40.0, &curve);
        assert_eq!(control.target, 0);
        assert_eq!(control.step(&curve, hot, 0.25), MAX_PCT);
    }
    assert!(target_for(&curve, 99.9) <= LAST_MIN_PCT);
}

#[test]
fn it_rises_fast_and_falls_slowly() {
    let low = BALANCED.map(|[t, _]| [t, 10]);
    let high = BALANCED.map(|[t, _]| [t, 100]);
    let mut control = CurveControl::new(0.0, 50.0, &low);
    for quarter in 0..120 {
        assert_eq!(control.step(&low, 50.0, f64::from(quarter) / 4.0), 10);
    }
    let speeds = [30.0, 30.25, 30.5].map(|now| control.step(&high, 80.0, now));
    assert_eq!(speeds, [50, 90, 100]);
    for (temperature, now, speed) in [
        (79.0, 31.0, 100), // not 2 °C yet
        (77.0, 32.0, 100),
        (77.0, 36.0, 100), // not five seconds yet
        (77.0, 37.0, 95),
        (77.0, 38.0, 95), // not two seconds yet
        (77.0, 39.0, 90),
    ] {
        assert_eq!(control.step(&low, temperature, now), speed, "{now}");
    }
}

/// Without any cooling; a lower curve counts while it gets no more than 2 °C warmer.
#[test]
fn a_lower_curve_slows_the_fan() {
    for (warmer, slower) in [(0.0, true), (2.0, true), (2.125, false)] {
        let high = BALANCED.map(|[t, pct]| [t, pct.max(60)]);
        let mut control = CurveControl::new(0.0, 45.0, &high);
        assert_eq!(control.target, 60);
        control.retarget(45.0, 0.0);
        for quarter in 1..=20 {
            control.step(&BALANCED, 45.0 + warmer, f64::from(quarter) * 0.25);
        }
        assert_eq!(control.target < 60, slower, "{warmer}");
    }
}

/// A temperature that only meets the speed already running still becomes the peak the fall is measured from.
#[test]
fn a_temperature_at_the_target_still_marks_the_peak_for_the_fall() {
    let curve: Curve = [
        [0, 10],
        [30, 10],
        [40, 30],
        [55, 50],
        [60, 50],
        [70, 50],
        [85, 50],
        [100, 50],
    ];
    let mut control = CurveControl::new(0.0, 60.0, &curve);
    assert_eq!(control.target, 50);
    assert_eq!(control.step(&curve, 55.0, 1.0), 50);
    assert_eq!(control.step(&curve, 54.0, 7.0), 50);
    assert_eq!(control.step(&curve, 54.0, 12.0), 49);
}

/// After a retarget to a flat curve two degrees warmer than the old peak the fan still settles down to its speed.
#[test]
fn a_flat_curve_after_a_retarget_settles_all_the_way_down() {
    let stale = BALANCED.map(|[t, _]| [t, MAX_PCT]);
    let flat: Curve = [
        [0, 50],
        [20, 50],
        [35, 50],
        [50, 50],
        [65, 50],
        [80, 50],
        [95, 50],
        [100, 50],
    ];
    let mut control = CurveControl::new(0.0, 51.0, &stale);
    assert_eq!(control.target, 100);
    control.retarget(50.0, 0.0);
    let seen: Vec<i64> = (0..10)
        .map(|step| control.step(&flat, 52.25, 5.25 + 2.0 * f64::from(step)))
        .collect();
    assert_eq!(seen, [95, 90, 85, 80, 75, 70, 65, 60, 55, 50]);
}

#[test]
fn a_fan_that_turns_far_too_slowly_is_stalled() {
    let slowest = BALANCED.map(|[t, _]| [t, MIN_PCT]);
    let mut control = CurveControl::new(0.0, 45.0, &slowest);
    assert!(!control.is_stalled(0, 12.0, 12.0));
    assert!(control.is_stalled(0, 12.25, 12.0));
    assert!(control.is_stalled(427, 13.0, 12.0)); // six tenths of 712
    assert!(!control.is_stalled(428, 13.0, 12.0));
    // a higher speed gets its time, a fan that stands still does not
    let full = BALANCED.map(|[t, _]| [t, MAX_PCT]);
    for quarter in 80..=140 {
        let now = f64::from(quarter) / 4.0;
        control.step(&full, 50.0, now);
        assert!(control.is_stalled(0, now, 12.0));
        // twelve seconds after the first step up, which went to 50 %
        assert_eq!(control.is_stalled(712, now, 12.0), now >= 32.0, "{now}");
    }
    // full speed out of a stop is a start of its own, which more heat does not put off
    let mut control = CurveControl::new(0.0, 40.0, &BALANCED.map(|[t, _]| [t, 0]));
    assert!(!control.is_stalled(0, 60.0, 12.0));
    for quarter in 0..=49 {
        control.force_max(60.0 + f64::from(quarter) / 4.0, 100.0);
    }
    assert!(!control.is_stalled(0, 72.0, 12.0));
    assert!(control.is_stalled(0, 72.25, 12.0));
}

/// 1.5.0 started and stopped a fan for ever on a console that idles where the curve stops it. A start never waits; only
/// the next stop does: a minute, and 5 °C below where the fan started.
#[test]
fn a_restarted_fan_stops_late() {
    struct Idle(CurveControl, f64);
    impl Idle {
        fn hold(&mut self, temperature: f64, seconds: f64) -> Vec<i64> {
            let until = self.1 + seconds;
            let mut seen = vec![];
            while self.1 < until {
                self.1 += 0.25;
                seen.push(self.0.step(&SILENT, temperature, self.1));
            }
            seen
        }
    }
    let mut fan = Idle(CurveControl::new(0.0, 46.0, &SILENT), 0.0);
    // the first stop does not wait
    assert_eq!(fan.hold(34.0, 30.0).last(), Some(&0));
    assert_eq!(fan.hold(38.0, 0.25), [10], "at once");
    let cold = fan.hold(30.0, 59.0);
    assert!(cold.iter().all(|pct| *pct == 10), "{cold:?}");
    assert_eq!(fan.hold(30.0, 3.0).last(), Some(&0));
    // around the stop point it goes on, and stops once it is really cooler
    fan.hold(38.0, 0.25);
    let idle = fan.hold(34.0, 300.0);
    assert!(idle.iter().all(|pct| *pct == 10), "{idle:?}");
    assert_eq!(fan.hold(33.0, 10.0).last(), Some(&0));
    // a new curve that stops the fan is followed after the minute
    fan.hold(38.0, 0.25);
    fan.hold(36.0, 60.0);
    fan.0.retarget(35.0, fan.1);
    assert_eq!(fan.hold(35.0, 10.0).last(), Some(&0));
}

/// A curve that still asks for a stop must not restart the fan just because it asks for the same zero.
#[test]
fn a_stopped_fan_is_not_restarted_by_the_same_demand() {
    let low: Curve = [
        [0, 0],
        [35, 0],
        [50, 0],
        [60, 40],
        [70, 50],
        [80, 70],
        [90, 90],
        [100, 100],
    ];
    let high: Curve = [
        [0, 100],
        [15, 100],
        [30, 100],
        [45, 100],
        [60, 100],
        [75, 100],
        [90, 100],
        [100, 100],
    ];
    // 51 °C starts the fan; the high curve raises it to full speed and it stays there while warm.
    let mut control = CurveControl::new(0.0, 50.0, &low);
    assert_eq!(control.target, 0);
    assert_eq!(control.step(&low, 51.0, 1.0), MIN_PCT);
    assert_eq!(control.step(&high, 51.0, 1.25), 50);
    assert_eq!(control.step(&high, 51.0, 1.5), 90);
    assert_eq!(control.step(&high, 51.0, 1.75), 100);
    let mut now = 2.0;
    while now < 63.0 {
        assert_eq!(control.step(&high, 50.0, now), 100);
        now += 0.25;
    }
    // The curve is lowered while the air is still warm: the fan falls by 5 % every two seconds
    // until the already restarted fan may stop again.
    control.retarget(50.0, 63.0);
    now = 63.25;
    while now <= 104.0 {
        let target = control.step(&low, 50.0, now);
        assert!(target > 0 || now == 104.0, "{now}: {target}");
        now += 0.25;
    }
    assert_eq!(control.target, 0);
    // Two degrees cooler the curve still asks for 0 %: the stopped fan must stay stopped.
    for _ in 0..20 {
        assert_eq!(control.step(&low, 48.0, now), 0, "{now}");
        now += 0.25;
    }
}

#[test]
fn only_fresh_measurements_are_readings() {
    let sample = json!({"sampled_at": 98.0, "rpm": 1555, "override": 30,
        "temperatures": {"k10temp": 45.0, "amdgpu": 43.0}});
    let read =
        |sample: &Value, now| measured_readings(sample.as_object().unwrap(), "controller", now);
    let expected = json!({"valid": true, "rpm": 1555, "apu_temperature": 45.0,
        "temperatures": {"k10temp": 45.0, "amdgpu": 43.0}, "age_seconds": 2.0, "source": "controller",
        "automatic": false, "error": ""});
    assert_eq!(read(&sample, 100.0), expected);
    let stale = json!({"valid": false, "error": "Fan reading is stale or invalid."});
    for now in [97.0, 101.0] {
        assert_eq!(read(&sample, now), stale);
    }
    let mut automatic = sample.clone();
    automatic["override"] = Value::Null;
    assert_eq!(read(&automatic, 100.0)["automatic"], true);
    for (key, value) in [
        ("rpm", json!(true)),
        ("rpm", json!(10001)),
        ("temperatures", json!({"k10temp": 45.0})),
        ("temperatures", json!({"k10temp": 106.0, "amdgpu": 45.0})),
    ] {
        let mut other = sample.clone();
        other[key] = value;
        assert_eq!(read(&other, 100.0), stale, "{other}");
    }
}

#[test]
fn how_a_session_ended_decides_what_comes_next() {
    let system = |errno| Error::os(Some(errno), "");
    for (error, outcome) in [
        (pause(""), "pause"),
        (system(32), "pause"),
        (system(103), "pause"),
        (system(104), "pause"),
        (system(108), "pause"),
        (system(111), "pause"),
        (retry(""), "retry"),
        (Error::new(TIMED_OUT, ""), "retry"),
        (system(110), "retry"),
        (fault(""), "fault"),
        (Error::new(dk::INVALID, ""), "fault"),
        (system(5), "fault"),
        (system(13), "fault"),
        (Error::os(None, ""), "fault"),
    ] {
        assert_eq!(outcome_of(&error), outcome, "{error:?}");
    }
}

#[test]
fn only_the_units_of_1_2_x_are_stopped() {
    let listed = "ayaneo3-companion-fan.timer loaded active\n* ayaneo3-companion-fan-2.service x\nother.service\n";
    let units = [
        "ayaneo3-companion-fan.timer",
        "ayaneo3-companion-fan-2.service",
    ];
    assert_eq!(legacy_units(listed), units);
    assert!(legacy_units("").is_empty());
}

// ---- the device

/// The device in memory; it writes down every write.
#[derive(Clone, Default)]
struct Device(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    values: HashMap<String, String>,
    writes: Vec<String>,
    /// Writes of this file do nothing.
    deaf: &'static str,
    /// What the mode reads the next times, the last one first.
    modes: Vec<i64>,
}

impl Device {
    fn set(&self, name: &str, value: &str) {
        let mut state = self.0.lock().unwrap();
        state.values.insert(name.into(), value.into());
    }

    fn writes(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().unwrap().writes)
    }
}

impl Attributes for Device {
    fn read(&mut self, name: &str) -> Result<String, Error> {
        let mut state = self.0.lock().unwrap();
        if name == "pwm1_enable"
            && let Some(mode) = state.modes.pop()
        {
            return Ok(mode.to_string());
        }
        Ok(state.values[name].clone())
    }

    fn write(&mut self, name: &str, value: i64) -> Result<(), Error> {
        let mut state = self.0.lock().unwrap();
        state.writes.push(format!("{name}={value}"));
        let ignored = name == "pwm1" && state.values["pwm1_enable"] != "1" || name == state.deaf;
        if !ignored {
            state.values.insert(name.into(), value.to_string());
        }
        Ok(())
    }
}

/// With the firmware's own curve.
fn device() -> (Scratch, Device, Ec) {
    let scratch = Scratch::new();
    scratch.write("ec.lock", "");
    let device = Device::default();
    for (name, value) in [
        ("pwm1_enable", "2"),
        ("pwm1", "201"),
        ("fan1_input", "2100"),
    ] {
        device.set(name, value);
    }
    let fan = Ec::new(Box::new(device.clone()), lock(&scratch));
    (scratch, device, fan)
}

fn lock(scratch: &Scratch) -> std::fs::File {
    let mut options = std::fs::File::options();
    let options = options.read(true).write(true);
    options.open(scratch.0.join("ec.lock")).unwrap()
}

#[track_caller]
fn fails<T>(result: Result<T, Error>, name: &str, text: &str) {
    let error = result.err().expect(text);
    assert_eq!((error.name(), error.message()), (name, text));
}

/// The firmware ignores a duty while it drives the fan, and then the fan runs at the old one.
#[test]
fn manual_mode_comes_first_and_the_duty_at_once() {
    let (_scratch, device, mut fan) = device();
    fan.set_target(37, &|| false).unwrap();
    assert_eq!(device.writes(), ["pwm1_enable=1", "pwm1=95"]);
    fan.set_target(0, &|| false).unwrap();
    assert_eq!(device.writes(), ["pwm1=0"]);
    let status = fan.status().unwrap();
    assert_eq!(status.drive, Drive::Manual(0));
    let map = json!({"rpm": 2100, "override": 0, "mode": 1, "pwm": 0});
    assert_eq!(Value::Object(status.to_map()), map);
    fan.release().unwrap();
    assert_eq!(device.writes(), ["pwm1_enable=2"]);
    fan.release().unwrap();
    assert!(device.writes().is_empty());
}

#[test]
fn nothing_is_written_without_need_or_right() {
    let (_scratch, device, mut fan) = device();
    for pct in [-1, 1, 9, 101] {
        let text = "Use stop or a supported fan duty.";
        fails(fan.set_target(pct, &|| false), dk::INVALID, text);
    }
    let text = "Fan lease already withdrawn.";
    fails(fan.set_target(50, &|| true), "Fault", text);
    assert!(device.writes().is_empty());
}

#[test]
fn a_write_that_did_not_arrive_is_an_error() {
    let (_scratch, device, mut fan) = device();
    for deaf in ["pwm1", "pwm1_enable"] {
        device.set("pwm1_enable", "2");
        device.0.lock().unwrap().deaf = deaf;
        let text = "Fan target readback failed.";
        fails(fan.set_target(50, &|| false), "Fault", text);
    }
    device.0.lock().unwrap().modes = vec![1, 1];
    let text = "Firmware automatic release not confirmed.";
    fails(fan.release(), "Fault", text);
}

#[test]
fn a_reading_has_to_make_sense() {
    let (_scratch, device, mut fan) = device();
    for (mode, name, value) in [
        ("2", "fan1_input", "10001"),
        ("1", "fan1_input", "-1"),
        ("1", "pwm1", "256"),
    ] {
        device.set("pwm1_enable", mode);
        let good = device.0.lock().unwrap().values[name].clone();
        device.set(name, value);
        fails(fan.status(), "Fault", "Implausible fan telemetry.");
        device.set(name, "x");
        fails(fan.status(), "Retry", &format!("Fan {name} read failed."));
        device.set(name, &good);
    }
    device.set("pwm1_enable", "2");
    fan.plausible().unwrap();
    device.0.lock().unwrap().modes = vec![1, 2];
    let text = "Fan mode readings are unstable; Fan Control stays on automatic.";
    fails(fan.plausible(), "Fault", text);
    // even then the fan can be given back
    device.set("pwm1_enable", "x");
    fan.release().unwrap();
    assert_eq!(device.writes(), ["pwm1_enable=2"]);
}

/// The kernel refuses `pwm1` with EIO while the firmware drives a warm fan.
#[test]
fn an_unreadable_duty_matters_only_when_the_firmware_does_not_drive_the_fan() {
    let (_scratch, device, mut fan) = device();
    let unreadable = "Fan pwm1 read failed.";
    device.set("pwm1", "x");
    let status = fan.plausible().unwrap();
    let map = json!({"rpm": 2100, "override": null, "mode": 2, "pwm": null});
    assert_eq!(Value::Object(status.to_map()), map);
    for mode in ["0", "1"] {
        device.set("pwm1_enable", mode);
        fails(fan.status(), "Retry", unreadable);
    }
    device.set("pwm1_enable", "2");
    device.0.lock().unwrap().modes = vec![1, 2]; // somebody takes the fan between two readings
    fails(fan.plausible(), "Retry", unreadable);
    // a write counts only once it reads back
    device.0.lock().unwrap().deaf = "pwm1_enable";
    let text = "Fan target readback failed.";
    fails(fan.set_target(50, &|| false), "Fault", text);
    device.0.lock().unwrap().deaf = "pwm1";
    fails(fan.set_target(50, &|| false), "Retry", unreadable);
    device.0.lock().unwrap().deaf = "";
    fan.set_target(50, &|| false).unwrap();
}

#[test]
fn one_at_a_time_and_not_for_ever() {
    let (scratch, _device, mut fan) = device();
    let other = lock(&scratch);
    other.lock().unwrap();
    let text = "Fan transaction ownership timeout.";
    let began = std::time::Instant::now();
    fails(fan.transaction(Ec::status), TIMED_OUT, text);
    assert!(began.elapsed() >= std::time::Duration::from_millis(300));
    other.unlock().unwrap();
    // an error inside frees it too
    let failed = fan.transaction(|_| Err::<(), _>(fault("x")));
    assert!(failed.is_err());
    other.try_lock().unwrap();
}

/// A lock held for less than the wait budget is waited for, not refused.
#[test]
fn a_briefly_held_lock_is_waited_for() {
    let (scratch, device, mut fan) = device();
    let other = lock(&scratch);
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || {
        other.lock().unwrap();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
        other.unlock().unwrap();
    });
    locked_rx.recv().unwrap(); // the other holder has the lock before asking
    release_tx.send(()).unwrap();
    let result = fan.transaction(|ec| ec.set_target(37, &|| false));
    holder.join().unwrap();
    result.unwrap();
    assert_eq!(device.writes(), ["pwm1_enable=1", "pwm1=95"]);
}

#[test]
fn there_is_exactly_one_fan() {
    let scratch = Scratch::new();
    let missing = "The ayaneo_ec fan interface is not available.";
    fails(Hwmon::find(&scratch.root()), "Retry", missing);
    scratch.write("sys/class/hwmon/hwmon4/name", "k10temp\n");
    std::fs::create_dir(scratch.0.join("sys/class/hwmon/hwmon6")).unwrap(); // just unplugged
    fails(Hwmon::find(&scratch.root()), "Retry", missing);
    scratch.write("sys/class/hwmon/hwmon5/name", "ayaneo_ec\n");
    scratch.write("sys/class/hwmon/hwmon5/pwm1", "201\n");
    let mut found = Hwmon::find(&scratch.root()).unwrap();
    assert_eq!(found.read("pwm1").unwrap(), "201");
    found.write("pwm1", 26).unwrap();
    assert_eq!(scratch.read("sys/class/hwmon/hwmon5/pwm1"), "26");
    assert!(found.write("pwm2", 1).is_err(), "nothing is created");
    scratch.write("sys/class/hwmon/hwmon9/name", "ayaneo_ec\n");
    let two = "Ambiguous ayaneo_ec fan interfaces.";
    fails(Hwmon::find(&scratch.root()), "Retry", two);
}

/// A fan interface that cannot be read is not one that was just unplugged.
#[test]
fn an_unreadable_fan_interface_is_not_an_unplugged_one() {
    let scratch = Scratch::new();
    scratch.write("sys/class/hwmon/hwmon5/name", "ayaneo_ec\n");
    std::fs::create_dir_all(scratch.0.join("sys/class/hwmon/hwmon6/name")).unwrap();
    let text = "The fan interfaces could not be listed.";
    fails(Hwmon::find(&scratch.root()), "Retry", text);
}

#[test]
fn only_the_ayaneo_3_passes() {
    platform_check(&Scratch::ayaneo3().root()).unwrap();
    for (vendor, product) in [("AYANEO", "AYANEO 2S"), ("LENOVO", "AYANEO 3")] {
        let text = "Fan Control supports only the AYANEO 3.";
        let refused = platform_check(&Scratch::of(vendor, product).root());
        fails(refused, "Fault", text);
    }
}
