// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Curves, saved settings, the watchdog's reports and the sensors, with random data.

use dk::{Value, json};
use proptest::prelude::*;
use proptest::sample::{Index, subsequence};

use crate::core::testing::Scratch;
use crate::core::testing::random::{any_json, cases, with_other};
use crate::fan::hwmon::{Drive, Ec, Hwmon};
use crate::fan::legacy_units;
use crate::fan::policy::*;
use crate::fan::{READING_MAX_AGE_S, measured_readings};

/// Eight points that only rise, the last one at 100 °C and at this speed.
fn curve(last: std::ops::RangeInclusive<i64>) -> impl Strategy<Value = Curve> {
    let temperatures = subsequence(Vec::from_iter(0..100), 7);
    let speeds = prop::collection::vec(prop_oneof![Just(0), MIN_PCT..=MAX_PCT], 7);
    (temperatures, speeds, last).prop_map(|(mut temperatures, mut speeds, last)| {
        temperatures.push(100);
        speeds.iter_mut().for_each(|pct| *pct = last.min(*pct));
        speeds.sort_unstable();
        speeds.push(last);
        std::array::from_fn(|i| [temperatures[i], speeds[i]])
    })
}

fn valid_curve() -> impl Strategy<Value = Curve> {
    curve(LAST_MIN_PCT..=MAX_PCT)
}

fn settings() -> impl Strategy<Value = Settings> {
    let presets = subsequence(PRESETS.map(str::to_owned).to_vec(), 0..=PRESETS.len());
    let presets = presets.prop_flat_map(|names| {
        let count = names.len();
        (Just(names), prop::collection::vec(valid_curve(), count))
    });
    (any::<[bool; 2]>(), 0..=i64::MAX, valid_curve(), presets).prop_map(
        |([enabled, assign], revision, global, (names, curves))| Settings {
            enabled,
            revision,
            global,
            presets: names.into_iter().zip(curves).collect(),
            assign,
            stopped: if enabled { "" } else { "Fan stalled." }.into(),
        },
    )
}

fn temperature() -> impl Strategy<Value = f64> {
    prop_oneof![-50.0..200.0, Just(0.0), Just(10.0), Just(105.0)]
}

/// What a file of the device may hold.
fn value() -> impl Strategy<Value = String> {
    prop_oneof![
        (0..300i64).prop_map(|n| format!("{n}\n")),
        (0..4i64).prop_map(|n| format!("{n}\n")),
        any::<i64>().prop_map(|n| n.to_string()),
        ".{0,8}",
    ]
}

proptest! {
    #![proptest_config(cases(128))]

    #[test]
    fn a_curve_is_read_as_it_is_and_never_slower_when_hotter(
        curve in valid_curve(), one in -50.0..200.0, two in -50.0..200.0
    ) {
        prop_assert_eq!(validate_curve(&json!(curve)).unwrap(), curve);
        let cool = target_for(&curve, f64::min(one, two));
        let hot = target_for(&curve, f64::max(one, two));
        prop_assert!(cool <= hot && valid_pct(cool) && valid_pct(hot));
        prop_assert_eq!(target_for(&curve, 100.0), MAX_PCT);
    }

    #[test]
    fn one_wrong_point_refuses_the_curve(
        curve in valid_curve(), at in 0..8usize, pct in any::<i64>(), t in any::<i64>(), other in any_json()
    ) {
        let broken = |change: &dyn Fn(&mut Value)| {
            let mut broken = json!(curve);
            change(&mut broken);
            validate_curve(&broken).is_err()
        };
        prop_assert!(valid_pct(pct) || broken(&|curve| curve[at][1] = json!(pct)));
        let possible = (0..=100).contains(&t) && (at < 7 || t == 100);
        prop_assert!(possible || broken(&|curve| curve[at][0] = json!(t)));
        prop_assert!(broken(&|curve| curve[at][1] = json!(50.5)));
        let point = other.as_array().is_some_and(|point| point.len() == 2);
        prop_assert!(point || broken(&|curve| curve[at] = other.clone()), "no point of two numbers");
        prop_assert!(broken(&|curve| drop(curve.as_array_mut().unwrap().remove(at))));
    }

    #[test]
    fn settings_read_back_the_same(settings in settings()) {
        prop_assert_eq!(Settings::parse(&settings.to_json()).unwrap(), settings);
    }

    #[test]
    fn settings_with_one_wrong_value_never_run_the_fan(
        settings in settings(), which in any::<Index>(), other in prop::option::of(any_json())
    ) {
        let (key, saved) = with_other(settings.to_json(), &which, other);
        if let Ok(read) = Settings::parse(&saved) {
            let left_out = saved.get(&key).is_none() && key == "assign_tdp_presets";
            // a reason is only text to show, and only while the fan is off
            let rest = |mut settings: Value| {
                settings.as_object_mut().unwrap().shift_remove("stopped");
                settings
            };
            let same = rest(read.to_json()) == rest(saved.clone());
            prop_assert!(left_out || same, "{}", saved);
        }
        let mut unknown = settings.to_json();
        unknown["presets"]["turbo"] = json!(BALANCED);
        prop_assert!(Settings::parse(&unknown).is_err());
    }

    /// Whatever the files of the device say, a status makes sense or is an error.
    #[test]
    fn a_status_is_sane_or_an_error(
        mode in value(), pwm in value(), rpm in value()
    ) {
        let scratch = Scratch::new();
        scratch.write("ec.lock", "");
        scratch.write("sys/class/hwmon/hwmon5/name", "ayaneo_ec");
        for (name, value) in [("pwm1_enable", &mode), ("pwm1", &pwm), ("fan1_input", &rpm)] {
            scratch.write(&format!("sys/class/hwmon/hwmon5/{name}"), value);
        }
        let lock = std::fs::File::open(scratch.0.join("ec.lock")).unwrap();
        let mut fan = Ec::new(Box::new(Hwmon::find(&scratch.root()).unwrap()), lock);
        let number = |text: &str| text.trim().parse::<i64>().ok();
        let duty = number(&pwm).map_or(number(&mode) == Some(2), |n| (0..=255).contains(&n));
        let sane = number(&mode).is_some() && duty
            && number(&rpm).is_some_and(|n| (0..=10_000).contains(&n));
        let status = fan.transaction(Ec::status);
        prop_assert_eq!(status.is_ok(), sane);
        if let Ok(status) = status {
            prop_assert_eq!(status.drive.is(None), number(&mode) == Some(2));
            let Drive::Manual(pct) = status.drive else { return Ok(()) };
            prop_assert!((0..=100).contains(&pct));
        }
    }

    #[test]
    fn only_whole_names_of_units_are_taken(listed in "[a-z0-9 .\n*-]{0,80}", name in "[a-z.-]{0,9}") {
        let unit = format!("ayaneo3-companion-fan{name}");
        let listed = format!("{listed}\n{unit}");
        let units = legacy_units(&listed);
        prop_assert_eq!(units.last(), Some(&&*unit));
        prop_assert!(units.iter().all(|u| u.starts_with("ayaneo3-companion-fan") && !u.contains(' ')));
    }

    #[test]
    fn anything_else_is_no_settings(saved in any_json()) {
        prop_assert!(Settings::parse(&saved).is_err());
        prop_assert!(validate_curve(&saved).is_err());
    }

    #[test]
    fn a_reading_is_shown_only_fresh_and_sane(
        cpu in temperature(), gpu in temperature(), rpm in prop_oneof![0..=10_000i64, any::<i64>()],
        age in -1.0..2.0 * READING_MAX_AGE_S, which in any::<Index>(),
        other in prop::option::of(any_json())
    ) {
        let now = 1000.0;
        let at = now - age;
        let sample = json!({"sampled_at": at, "rpm": rpm, "override": null,
            "temperatures": {"k10temp": cpu, "amdgpu": gpu}});
        let read = |sample: &Value| measured_readings(sample.as_object().unwrap(), "guardian", now);
        let sane = [cpu, gpu].iter().all(|t| (10.0..=105.0).contains(t))
            && (0..=10_000).contains(&rpm)
            && (0.0..=READING_MAX_AGE_S).contains(&(now - at));
        let shown = read(&sample);
        prop_assert_eq!(shown["valid"].as_bool(), Some(sane));
        if sane {
            prop_assert_eq!(&shown["apu_temperature"], &json!(cpu.max(gpu)));
        }
        let (key, changed) = with_other(sample, &which, other);
        let shown = read(&changed);
        if shown["valid"] == true {
            prop_assert!((0..=10_000).contains(&changed["rpm"].as_i64().unwrap()));
            prop_assert!(key != "temperatures", "no random value has both sensors");
        }
    }
}

#[cfg(target_os = "linux")]
mod on_linux {
    use super::super::bench::Bench;
    use super::*;
    use crate::core::testing::random::damage;
    use crate::fan::client::{accepted, recovered};
    use crate::fan::system::{Sensors, last_session, runs_a_fan};

    proptest! {
        #![proptest_config(cases(128))]

        #[test]
        fn only_a_confirmed_end_is_believed(
            kind in prop::sample::select(vec!["ready", "configured", "telemetry", "closed"]),
            [active, automatic] in any::<[bool; 2]>(), own in prop::option::of(0..3i64), reads in 0..5i64,
            which in any::<Index>(), other in prop::option::of(any_json()),
        ) {
            let packet = json!({"kind": kind, "session": "session-a", "active": active,
                "automatic": automatic, "error": "", "override": own, "automatic_reads": reads});
            let released = !active && (!automatic || own.is_none() && reads == 3);
            let known = accepted("session-a", packet.clone());
            prop_assert_eq!(known.is_ok(), kind != "closed" || released);
            prop_assert!(accepted("session-b", packet.clone()).is_err());
            // what is believed is the packet itself, and it names its state
            let (_, changed) = with_other(packet, &which, other);
            if let Ok(known) = accepted("session-a", changed.clone()) {
                prop_assert_eq!(known["session"].as_str(), Some("session-a"));
                prop_assert!(known["active"].is_boolean() && known["automatic"].is_boolean());
                prop_assert!(known["error"].is_string());
                prop_assert_eq!(Value::Object(known), changed);
            }
        }

        #[test]
        fn a_receipt_with_one_wrong_value_proves_nothing(
            at in 0.0..20.0, which in any::<Index>(), other in prop::option::of(any_json()),
            packet in any_json()
        ) {
            let seen = json!({"session": "session-a", "error": "", "rpm": 1800});
            let receipt = json!({"session": "session-a", "monotonic": at, "automatic": true,
                "active": false, "state": {"override": null, "automatic_reads": 3}});
            let read = |receipt: &Value| {
                let receipt = receipt.as_object().unwrap().clone();
                recovered(seen.as_object().unwrap(), receipt, 9.0, 11.0)
            };
            prop_assert_eq!(read(&receipt).is_some(), (9.0..=11.0).contains(&at));
            let (key, changed) = with_other(receipt.clone(), &which, other);
            if let Some(known) = read(&changed) {
                prop_assert!(known["active"] == false && known["automatic"] == true);
                prop_assert!(key == "monotonic" || changed == receipt);
            }
            prop_assert!(accepted("", packet).is_err());
        }

        #[test]
        fn arguments_never_make_a_program_a_fan_controller(
            program in "/[a-g/]{1,12}", arguments in prop::collection::vec("[ -~]{0,16}", 0..4),
            junk in prop::collection::vec(any::<u8>(), 0..64)
        ) {
            let line = [vec![program], arguments, vec!["/usr/bin/hhd".into()]].concat().join("\0");
            prop_assert!(!runs_a_fan("a", line.as_bytes()));
            let controller = format!("/usr/bin/hhd\0{line}");
            prop_assert!(runs_a_fan("a", controller.as_bytes()));
            runs_a_fan(&String::from_utf8_lossy(&junk), &junk); // only has to come back
        }
    }

    proptest! {
        #![proptest_config(cases(32))]

        #[test]
        fn a_receipt_is_an_object_or_none(receipt in any_json(), damage in damage()) {
            let bench = Bench::new();
            let file = bench.run("last.json");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, receipt.to_string()).unwrap();
            let expected = receipt.as_object().cloned().unwrap_or_default();
            prop_assert_eq!(last_session(&bench.root()), expected);
            let cut = damage.of(br#"{"session": "session-a", "state": {"override": null}}"#);
            std::fs::write(&file, &cut).unwrap();
            let whole: Value = serde_json::from_slice(&cut).unwrap_or_default();
            let whole = whole.as_object().cloned().unwrap_or_default();
            prop_assert_eq!(last_session(&bench.root()), whole);
        }

        #[test]
        fn a_sensor_gives_a_sane_temperature_or_an_error(
            cpu in prop_oneof![
                any::<i64>().prop_map(|n| n.to_string()),
                (0..120_000u32).prop_map(|n| n.to_string()),
                ".{0,12}",
            ]
        ) {
            let bench = Bench::new();
            bench.heat(45, 44);
            let mut sensors = Sensors::open(&bench.root()).unwrap();
            bench.scratch.write("sys/class/hwmon/hwmon0/temp1_input", format!("{cpu}\n"));
            let sane = cpu.trim().parse::<i64>().ok();
            let sane = sane.filter(|n| (10_000..=105_000).contains(n));
            match sensors.read() {
                Ok(read) => {
                    prop_assert!(sane.is_some());
                    prop_assert_eq!(read.highest(), (sane.unwrap() as f64 / 1000.0).max(44.0));
                }
                Err(_) => prop_assert_eq!(sane, None),
            }
        }
    }
}
