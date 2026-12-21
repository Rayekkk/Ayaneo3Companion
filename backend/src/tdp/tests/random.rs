// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The settings, RyzenAdj's table and archive, and the kernel's files, with random data.

use dk::Map;
use proptest::prelude::*;
use proptest::sample::Index;

use super::super::cpu::{Boost, Epp};
use super::super::draw::{Rapl, energy};
use super::super::helper::{Helper, parse};
use super::super::limits::{self, CEILINGS, FLOOR, Mw, Object};
use super::*;
use crate::core::testing::random::{any_json, cases, damage, with_other};

const ROWS: [(&str, &str); 6] = [
    ("STAPM LIMIT", "spl_limit"),
    ("STAPM VALUE", "spl_value"),
    ("PPT LIMIT FAST", "fppt_limit"),
    ("PPT VALUE FAST", "fppt_value"),
    ("PPT LIMIT SLOW", "sppt_limit"),
    ("PPT VALUE SLOW", "sppt_value"),
];

fn name() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{0,12}".prop_filter("the word for numbers", |name| name != "custom")
}

fn object(value: Value) -> Object {
    value.as_object().unwrap().clone()
}

fn good([spl, sppt, fppt]: Mw) -> bool {
    FLOOR <= spl
        && spl <= sppt
        && sppt <= fppt
        && spl <= CEILINGS[0]
        && sppt <= CEILINGS[1]
        && fppt <= CEILINGS[2]
}

proptest! {
    #![proptest_config(cases(128))]

    /// The rows in any order, between rows of no interest and broken ones.
    #[test]
    fn the_table_is_read_whatever_stands_around_its_rows(
        values in prop::array::uniform6(0..200_000u32), turn in any::<Index>(), junk in "[ -{}~]{0,30}", damage in damage()
    ) {
        let values = values.map(|v| f64::from(v) / 1000.0);
        let mut rows = Vec::from_iter(ROWS.iter().zip(values).map(|((name, _), v)| format!("| {name} | {v:9.3} | x |")));
        rows.push("| PPT LIMIT APU | 1.000 | x |".into());
        rows.push("| STAPM LIMIT | 1.2.3 | x |".into());
        rows.push(junk);
        rows.rotate_left(turn.index(9));
        let found = parse(&rows.join("\n"));
        prop_assert_eq!(found.len(), 6);
        for ((_, key), value) in ROWS.iter().zip(values) {
            prop_assert_eq!(&found[*key], &json!(value), "{}", key);
        }
        for (key, value) in parse(&damage.text(&rows.join("\r\n"))) {
            prop_assert!(value.as_f64().is_some_and(|v| v >= 0.0) && ROWS.iter().any(|(_, known)| *known == key));
        }
    }

    #[test]
    fn an_energy_preference_is_a_name_or_a_byte(name in name(), number in any::<u16>(), other in ".{0,70}") {
        prop_assert!(limits::epp_valid(&name));
        let text = number.to_string();
        prop_assert_eq!(limits::epp_valid(&text), number <= 255);
        prop_assert_eq!(limits::epp_number(&text).map(u16::from), (number <= 255).then_some(number));
        for wrong in [format!("0{text}"), format!("-{text}"), format!("+{text}"), format!("{name} {text}"), format!("{name}\n"), format!("{name:a<65}")] {
            prop_assert!(!limits::epp_valid(&wrong), "{}", wrong);
        }
        prop_assert!(!limits::epp_valid(&other) || other.bytes().all(|b| b.is_ascii_graphic()));
    }

    /// One wrong field never changes another, what is saved again reads the same, and nothing is outside the range.
    #[test]
    fn damaged_settings_keep_their_good_fields(which in any::<Index>(), other in prop::option::of(any_json()), any in any_json()) {
        let whole = object(limits("", [20, 25, 30], json!({
            "enabled": false, "advanced_tdp_control": false, "cpu_boost_enabled": true, "epp": "power",
            "active_preset": "custom", "mine": 1,
        })));
        prop_assert_eq!(limits::settings(whole.clone()), whole.clone());
        let (key, damaged) = with_other(Value::Object(whole.clone()), &which, other);
        let read = limits::settings(object(damaged));
        let three = |key: &str| ["spl", "sppt", "fppt"].contains(&key);
        for (name, value) in &whole {
            let same = *name == key || (three(&key) && three(name));
            prop_assert!(same || read[name] == *value, "{} with another {}", name, key);
        }
        for settings in [read, limits::settings(any.as_object().cloned().unwrap_or_default())] {
            prop_assert!(good(limits::base(&settings)) && good(limits::wanted(&settings, None, true)));
            prop_assert!(settings["enabled"].is_boolean() && settings["advanced_tdp_control"].is_boolean());
            prop_assert_eq!(limits::settings(settings.clone()), settings);
        }
    }

    #[test]
    fn a_broken_profile_goes_and_the_others_stay(
        ids in prop::collection::btree_set("[1-9][0-9]{0,9}", 1..5), bad in any_json(), which in any::<Index>(),
        other in prop::option::of(any_json()), ac in any::<bool>()
    ) {
        let more = json!({"ac_separate": true, "preset": "custom", "epp": "power", "ac_preset": "silent", "ac_cpu_boost_enabled": false});
        let whole = limits("ac_", [8, 15, 20], limits("", [20, 25, 30], more));
        let expected = Object::from_iter(ids.iter().map(|id| (id.clone(), whole.clone())));
        let mut raw = expected.clone();
        raw.insert("not an id".into(), whole.clone());
        raw.insert("77777777777".into(), if bad.is_object() { Value::Null } else { bad });
        prop_assert_eq!(limits::profiles(raw), expected);
        let (_, damaged) = with_other(whole, &which, other);
        let read = limits::profiles(Map::from_iter([("1".to_owned(), damaged)]));
        let state = limits::settings(Object::new());
        prop_assert!(good(limits::wanted(&state, read["1"].as_object(), ac)));
        prop_assert_eq!(limits::profiles(read.clone()), read);
    }

    #[test]
    fn whatever_1_2_left_gives_a_good_target_or_none(any in any_json(), preset in any_json(), boost in any_json(), games in any_json()) {
        let old = json!({"tdp": any, "tdp_preset": preset, "cpu_boost": boost, "game_profiles": games});
        if let Some((settings, profiles)) = limits::from_1_2(&object(old)) {
            prop_assert_eq!(limits::base(&settings), limits::base(&limits::settings(settings.clone())));
            prop_assert!(good(limits::base(&settings)));
            for profile in profiles.values() {
                prop_assert!(good(limits::base(profile.as_object().unwrap())));
            }
        }
    }

    #[test]
    fn the_draw_is_the_energy_over_the_time(start in 0..1u64 << 40, used in 0..1u64 << 32, ms in 1..10_000u64, wraps in any::<bool>()) {
        let mut rapl = Rapl::default();
        let range = start + used / 2 + 1;
        let end = if wraps && start + used > range && used < range { start + used - range } else { start + used };
        let at = Duration::from_secs(5);
        prop_assert!(rapl.sample(start, Some(range), at).is_none());
        let watts = rapl.sample(end, Some(range), at + Duration::from_millis(ms)).unwrap();
        let expected = used as f64 / 1000.0 / ms as f64;
        prop_assert!((watts - expected).abs() <= expected * 1e-9, "{} {}", watts, expected);
        prop_assert!(rapl.sample(end, None, at).is_none(), "time ran back");
        prop_assert!(rapl.sample(0, None, at + Duration::from_secs(11)).is_none(), "too old");
    }
}

#[test]
fn the_draw_accepts_a_sample_ten_seconds_old_and_no_older() {
    let at = Duration::from_secs(5);
    let mut rapl = Rapl::default();
    assert!(rapl.sample(1_000_000, None, at).is_none());
    let watts = rapl
        .sample(11_000_000, None, at + Duration::from_secs(10))
        .unwrap();
    assert!((watts - 1.0).abs() < 1e-12, "{watts}");
    let mut rapl = Rapl::default();
    assert!(rapl.sample(1_000_000, None, at).is_none());
    assert_eq!(
        rapl.sample(11_000_000, None, at + Duration::from_secs(11)),
        None
    );
}

#[test]
fn the_draw_needs_time_to_have_passed() {
    let at = Duration::from_secs(5);
    let mut rapl = Rapl::default();
    assert!(rapl.sample(1_000_000, None, at).is_none());
    assert_eq!(rapl.sample(11_000_000, None, at), None);
}

#[test]
fn a_zone_that_is_no_package_counter_is_left_alone() {
    let root = Scratch::new();
    root.write("sys/class/powercap/psys/name", "package-0\n");
    root.write("sys/class/powercap/psys/energy_uj", "1234\n");
    assert_eq!(energy(&root.root()), None);
}

#[cfg(unix)]
#[test]
fn a_psys_zone_is_not_the_package_counter() {
    let root = Scratch::new();
    let zone = "sys/class/powercap/intel-rapl:1";
    root.write(&format!("{zone}/name"), "psys\n");
    root.write(&format!("{zone}/energy_uj"), "1234\n");
    assert_eq!(energy(&root.root()), None);
}

proptest! {
    #![proptest_config(cases(32))]

    /// CPU Boost and EPP count only when every policy says something known.
    #[test]
    fn the_policies_are_read_whole_or_not_at_all(
        states in prop::collection::vec(any::<bool>(), 1..4), names in prop::collection::btree_set(name(), 1..4),
        bad in "[ -~]{0,8}", at in any::<Index>()
    ) {
        let root = Scratch::ayaneo3();
        let names = Vec::from_iter(names);
        for (number, on) in states.iter().enumerate() {
            root.write(&format!("{POLICY}{number}/boost"), if *on { "1\n" } else { "0\n" });
            root.write(&format!("{POLICY}{number}/energy_performance_preference"), format!("{}\n", names[number % names.len()]));
            let offered = format!("{} custom\n", names.join(" "));
            root.write(&format!("{POLICY}{number}/energy_performance_available_preferences"), offered);
        }
        let boost = || Boost::read(&root.root(), &RealIo);
        let same = states.iter().all(|on| *on == states[0]);
        prop_assert!(boost().available);
        prop_assert_eq!(boost().on, same.then_some(states[0]));
        let epp = || Epp::read(&root.root(), &RealIo);
        prop_assert!(epp().available && epp().numbers, "{}", epp().error);
        let number = at.index(states.len());
        root.write(&format!("{POLICY}{number}/boost"), &bad);
        let known = ["1", "0", "enabled", "disabled"].contains(&bad.trim());
        prop_assert_eq!(boost().available, known, "{:?}", boost().error);
        root.write(&format!("{POLICY}{number}/energy_performance_preference"), &bad);
        prop_assert_eq!(epp().available, limits::epp_valid(bad.trim()));
    }

    #[test]
    fn the_energy_counter_is_a_number_or_missing(counter in any::<(u64, u64)>(), bad in "[ -~]{0,8}") {
        // Windows has no such names
        if cfg!(unix) {
            let root = Scratch::new();
            prop_assert!(energy(&root.root()).is_none());
            let rapl = "sys/class/powercap/intel-rapl:0";
            root.write(&format!("{rapl}/name"), "package-0\n");
            root.write(&format!("{rapl}/energy_uj"), format!("{}\n", counter.0));
            root.write(&format!("{rapl}/max_energy_range_uj"), format!("{}\n", counter.1));
            prop_assert_eq!(energy(&root.root()), Some((counter.0, Some(counter.1))));
            root.write(&format!("{rapl}/max_energy_range_uj"), format!("{bad}x"));
            prop_assert_eq!(energy(&root.root()), Some((counter.0, None)));
            root.write(&format!("{rapl}/energy_uj"), format!("{bad}x"));
            prop_assert_eq!(energy(&root.root()), None);
        }
    }

    /// The archive comes from the network: only the pinned binary is ever put in place, and nothing stays otherwise.
    #[test]
    fn a_damaged_archive_installs_nothing(name in "[a-z]{1,8}/ryzenadj", content in prop::collection::vec(any::<u8>(), 1..600), damage in damage()) {
        let root = Scratch::new();
        root.write("var/lib/x", "");
        let env = env(&root);
        let (op, _stop) = op(&env, Name::Tdp, Kind::Work);
        let helper = Helper::new(&env.root, &dk::fs::sha256(&content));
        let good = archive_of(&name, &content);
        let binary = root.0.join(FOLDER).join("ryzenadj");
        helper.prepare().unwrap();
        match helper.install(&op, damage.of(&good).as_slice(), &Cancel::new()) {
            Ok(()) => prop_assert!(helper.verified() && std::fs::read(&binary).unwrap() == content),
            Err(_) => prop_assert_eq!(std::fs::read_dir(root.0.join(FOLDER)).unwrap().count(), 0),
        }
        helper.prepare().unwrap();
        prop_assert!(!binary.exists());
        prop_assert!(helper.install(&op, [&good[..], b"junk"].concat().as_slice(), &Cancel::new()).is_ok());
        prop_assert!(helper.verified());
    }
}
