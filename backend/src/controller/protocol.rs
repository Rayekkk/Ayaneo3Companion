// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The controller's vendor protocol as plain data: the frames sent, the state report read, the user's choices.
//!
//! A frame is 65 bytes with the report id 0 first. hidraw strips that byte from an answer, so every field of the report
//! is one byte earlier than in the frame that set it. The bytes are those of 1.5.0 (testdata/vectors.json).

use dk::{Error, Map, Value, json};

/// What is sent.
pub type Frame = [u8; 65];

const VIBRATION: [(&str, u8); 4] = [("off", 4), ("low", 1), ("medium", 2), ("high", 3)];
const RGB_MODES: [(&str, u8); 4] = [("off", 0xFF), ("solid", 1), ("pulse", 2), ("rainbow", 3)];
/// The LED stores colours this far from what was sent.
const COLOR_TOLERANCE: u8 = 1;
/// The controller's mode in the report: 2 is the custom mode this plugin uses. The TM button selects 3; an HX 370 was
/// seen to report 1 for the other firmware mode. It is 0 for a moment while it changes; nothing else is known.
const MODE: usize = 18;
/// The firmware turns hues by this much; it is added when sending and taken off when reading.
const HUE_SHIFT: f64 = 10.0 / 360.0;

const fn plain(bytes: &[(usize, u8)]) -> Frame {
    let mut frame = [0; 65];
    let mut i = 0;
    while i < bytes.len() {
        frame[bytes[i].0] = bytes[i].1;
        i += 1;
    }
    frame
}

/// Asks for the state report.
pub const CHECK: Frame = plain(&[(4, 0x08)]);
/// Selects the custom mode.
pub const CUSTOM: Frame = plain(&[(4, 0x0A), (5, 0x02)]);
/// Stores the configuration in the controller; it can take over four seconds.
pub const SAVE: Frame = plain(&[(4, 0x05)]);

fn checksum(mut frame: Frame) -> Frame {
    let sum: u16 = frame[7..].iter().map(|b| u16::from(*b)).sum();
    frame[1..3].copy_from_slice(&sum.to_le_bytes());
    frame
}

/// The slots of the rear buttons LC1 and RC1.
const REAR: [u8; 2] = [0x12, 0x13];

/// What a button sends: its kind, the modifier and the usage id of a USB keyboard.
fn binding(slot: u8) -> [u8; 3] {
    match slot {
        0x0C => [0, 0, 0x68], // F13
        0x0D => [0, 0, 0x69], // F14
        0x10 => [0, 0, 0x70], // F21, LC
        0x11 => [0, 0, 0x71], // F22, RC
        0x12 => [2, 0, 0x0F], // L, LC1
        0x13 => [2, 0, 0x15], // R, RC1
        0x16 => [0, 0, 0x72], // F23, Guide
        0x17 => [0, 0, 0x73], // F24, QAM: InputPlumber never opened it on HHD's Meta+D
        0x18 => [0, 0, 0x6B], // F16
        _ => [0; 3],
    }
}

fn button(slot: u8, [kind, modifier, usage]: [u8; 3]) -> Frame {
    checksum(plain(&[
        (3, 0x0B),
        (4, 0x07),
        (5, slot),
        (7, kind),
        (10, modifier),
        (12, usage),
    ]))
}

/// The whole button table: single slots send nothing before all were set once.
pub fn button_table() -> Vec<Frame> {
    (0..0x21).map(|slot| button(slot, binding(slot))).collect()
}

/// LC1 and RC1 send nothing.
pub fn clear_rear_buttons() -> Vec<Frame> {
    REAR.map(|slot| button(slot, [0; 3])).to_vec()
}

/// Which Magic Modules to release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Both,
}

impl Side {
    /// As the panel names it.
    pub fn parse(value: Option<&Value>) -> Result<Self, Error> {
        let name = value.and_then(Value::as_str).unwrap_or_default();
        match name.to_lowercase().as_str() {
            "left" => Ok(Side::Left),
            "right" => Ok(Side::Right),
            "both" => Ok(Side::Both),
            _ => Err(Error::refusal("invalid controller module selection")),
        }
    }
}

/// What a configuration frame does beside setting lights and vibration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Nothing.
    Apply,
    /// The latch motors release modules.
    Eject(Side),
    /// Both modules start anew.
    Reset,
}

/// Lights and vibration as the controller has them: what a frame sets and the report echoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// Mode, red, green, blue; for each half.
    leds: [[u8; 4]; 2],
    /// The strength in the upper four bits.
    vibration: u8,
}

impl Look {
    /// The frame that sets it.
    pub fn frame(&self, action: Action) -> Frame {
        let mut frame = plain(&[
            (3, 0x21),
            (4, 0x09),
            (22, 0x33),
            (23, 0x22),
            (24, self.vibration),
            (32, 1),
            (37, 0x64),
            (38, 0x64),
        ]);
        frame[8..12].copy_from_slice(&self.leds[0]);
        frame[12..16].copy_from_slice(&self.leds[1]);
        frame[20] = match action {
            Action::Apply => 0x00,
            Action::Eject(Side::Left) => 0x07,
            Action::Eject(Side::Right) => 0x70,
            Action::Eject(Side::Both) => 0x77,
            Action::Reset => 0x88,
        };
        checksum(frame)
    }
}

/// The controller's answer to [`CHECK`]; a short one has none of the fields it lacks.
#[derive(Clone, Copy, Debug)]
pub struct Report<'a>(pub &'a [u8]);

impl Report<'_> {
    fn at(&self, index: usize) -> Option<u8> {
        self.0.get(index).copied()
    }

    /// A mode selected with the TM button. An unknown one is never switched blindly.
    pub fn in_tm_mode(&self) -> bool {
        matches!(self.at(MODE), Some(1 | 3))
    }

    /// The controller is neither in TM mode nor between two modes, so lights and vibration are its own.
    pub fn settled(&self) -> bool {
        self.at(MODE).is_some_and(|mode| mode != 0) && !self.in_tm_mode()
    }

    /// Lights and vibration, byte for byte.
    pub fn look(&self) -> Option<Look> {
        Some(Look {
            leds: [
                self.0.get(7..11)?.try_into().ok()?,
                self.0.get(11..15)?.try_into().ok()?,
            ],
            vibration: self.at(23)?,
        })
    }

    /// Whether the controller has `wanted` (the colours only in a mode that shows them).
    pub fn shows(&self, wanted: &Look) -> bool {
        let Some(look) = self.look() else {
            return false;
        };
        let header = self.at(3) == Some(CHECK[4]) && self.0.get(21..23) == Some(&[0x33, 0x22]);
        let mut halves = look.leds.iter().zip(&wanted.leds);
        header
            && look.vibration == wanted.vibration
            && halves.all(|(has, wants)| {
                let mut colors = has[1..].iter().zip(&wants[1..]);
                has[0] == wants[0]
                    && (!matches!(wants[0], 1 | 2)
                        || colors.all(|(a, b)| a.abs_diff(*b) <= COLOR_TOLERANCE))
            })
    }

    /// The latches still move after an eject.
    pub fn ejecting(&self) -> bool {
        self.at(19).is_none_or(|status| status & !0x11 != 0)
    }

    /// The ids of the left and right module once both are known.
    pub fn modules(&self) -> Option<[u8; 2]> {
        let ids = [self.at(32)?, self.at(33)?];
        (!ids.contains(&0)).then_some(ids)
    }
}

/// Lights and vibration as the user chooses them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    vibration: (&'static str, u8),
    /// Percent of `FF_GAIN`, which belongs to the gamepad's input node.
    pub ff_gain: u8,
    rgb_mode: (&'static str, u8),
    color: [u8; 3],
    brightness: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            vibration: VIBRATION[3],
            ff_gain: 100,
            rgb_mode: RGB_MODES[1],
            color: [0x66, 0x00, 0xFF],
            brightness: 100,
        }
    }
}

/// A whole number as the panel or an older settings file has it: also 7.9 and "7".
pub fn whole(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(on) => Some(i64::from(*on)),
        Value::String(text) => text.trim().parse().ok(),
        _ => value.as_i64().or_else(|| value.as_f64().map(|n| n as i64)),
    }
}

/// [`whole`] for a value the user sent.
pub fn number(value: Option<&Value>) -> Result<i64, Error> {
    value
        .and_then(whole)
        .ok_or_else(|| Error::refusal("Expected a number"))
}

fn named(names: &[(&'static str, u8)], value: &Value) -> Option<(&'static str, u8)> {
    let value = value.as_str()?.to_lowercase();
    names.iter().find(|(name, _)| *name == value).copied()
}

fn hex(value: &Value) -> Option<[u8; 3]> {
    let text = match value {
        Value::Number(number) => number.to_string(),
        _ => value.as_str()?.to_owned(),
    };
    let text = text.trim().trim_start_matches('#');
    if text.len() != 6 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, color @ ..] = u32::from_str_radix(text, 16).ok()?.to_be_bytes();
    Some(color)
}

impl Config {
    /// Saved settings: what is missing or damaged has its default.
    pub fn saved(value: &Value) -> Self {
        let empty = Map::new();
        Self::default().with(value.as_object().unwrap_or(&empty))
    }

    /// With the given fields changed; a value that is none becomes the default, as in 1.5.0.
    pub fn with(self, fields: &Map<String, Value>) -> Self {
        let default = Self::default();
        let percent = |key: &str, now: u8, default: u8| match fields.get(key) {
            None => now,
            Some(value) => whole(value).map_or(default, |n| n.clamp(0, 100) as u8),
        };
        let pick = |key: &str, names, now, default| match fields.get(key) {
            None => now,
            Some(value) => named(names, value).unwrap_or(default),
        };
        Self {
            vibration: pick("vibration", &VIBRATION, self.vibration, default.vibration),
            ff_gain: percent("ff_gain", self.ff_gain, default.ff_gain),
            rgb_mode: pick("rgb_mode", &RGB_MODES, self.rgb_mode, default.rgb_mode),
            color: match fields.get("color") {
                None => self.color,
                Some(value) => hex(value).unwrap_or(default.color),
            },
            brightness: percent("brightness", self.brightness, default.brightness),
        }
    }

    /// With another gain only.
    pub fn with_gain(self, ff_gain: u8) -> Self {
        Self { ff_gain, ..self }
    }

    /// What the controller has, with this gain. What it reports in an unknown way is shown as the default.
    pub fn read(look: &Look, ff_gain: u8) -> Self {
        let find = |names: &[(&'static str, u8)], value, default| {
            let mut names = names.iter();
            names.find(|(_, v)| *v == value).copied().unwrap_or(default)
        };
        let [mode, r, g, b] = look.leds[0];
        let (h, s, v) = rgb_to_hsv([r, g, b].map(|c| f64::from(c) / 255.0));
        let color = hsv_to_rgb((h - HUE_SHIFT).rem_euclid(1.0), s, v);
        Self {
            vibration: find(&VIBRATION, look.vibration >> 4, VIBRATION[3]),
            ff_gain,
            rgb_mode: find(&RGB_MODES, mode, RGB_MODES[1]),
            color: color.map(byte),
            brightness: 100,
        }
    }

    /// As the panel and settings.json have it.
    pub fn json(&self) -> Value {
        let [r, g, b] = self.color;
        json!({
            "vibration": self.vibration.0,
            "ff_gain": self.ff_gain,
            "rgb_mode": self.rgb_mode.0,
            "color": format!("{r:02x}{g:02x}{b:02x}"),
            "brightness": self.brightness,
        })
    }

    /// How the controller has it.
    pub fn look(&self) -> Look {
        let [r, g, b] = match self.rgb_mode.0 {
            "off" => [0; 3],
            _ => {
                let (h, s, v) = rgb_to_hsv(self.color.map(|c| f64::from(c) / 255.0));
                let v = v.min(f64::from(self.brightness) / 100.0);
                hsv_to_rgb((h + HUE_SHIFT).rem_euclid(1.0), s, v).map(byte)
            }
        };
        Look {
            leds: [[self.rgb_mode.1, r, g, b]; 2],
            vibration: self.vibration.1 << 4,
        }
    }

    /// How strong a test rumble is, 0 to 1. Small motors are far from linear, so even steps would feel alike.
    pub fn rumble(&self) -> Option<f64> {
        match self.vibration.0 {
            "low" => Some(0.20),
            "medium" => Some(0.55),
            "high" => Some(1.0),
            _ => None,
        }
    }
}

fn byte(part: f64) -> u8 {
    (part * 255.0).round_ties_even() as u8
}

/// RGB (each channel 0..1) to hue, saturation and value (0..1).
fn rgb_to_hsv([r, g, b]: [f64; 3]) -> (f64, f64, f64) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    if max == min {
        return (0.0, 0.0, max);
    }
    let range = max - min;
    let [rc, gc, bc] = [r, g, b].map(|c| (max - c) / range);
    let h = match max {
        _ if r == max => bc - gc,
        _ if g == max => 2.0 + rc - bc,
        _ => 4.0 + gc - rc,
    };
    ((h / 6.0).rem_euclid(1.0), range / max, max)
}

/// Hue (0..1), saturation (0..1) and value (0..1) to RGB (each channel 0..1).
fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [f64; 3] {
    if s == 0.0 {
        return [v; 3];
    }
    let sector = (h * 6.0).trunc();
    let f = h * 6.0 - sector;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    match sector as i64 % 6 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::core::testing::random::{any_json, cases};
    use crate::core::testing::{vectors, vectors_of};

    fn bytes(hex: &Value) -> Vec<u8> {
        let hex = hex.as_str().unwrap();
        (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect()
    }

    fn frames(hex: &Value) -> Vec<Vec<u8>> {
        hex.as_array().unwrap().iter().map(bytes).collect()
    }

    #[test]
    fn every_frame_is_byte_for_byte_that_of_1_5_0() {
        let plain = vectors_of("controller", "aya_check_custom_save");
        for (name, frame) in [("check", CHECK), ("custom", CUSTOM), ("save", SAVE)] {
            assert_eq!(bytes(&plain[name]), frame, "{name}");
        }
        let cases = vectors("controller", "controller_command");
        assert!(cases.len() > 50);
        for case in cases {
            let [config, eject, reset] = [0, 1, 2].map(|at| &case["in"][at]);
            let action = match (reset.as_bool().unwrap(), Side::parse(Some(eject))) {
                (true, _) => Action::Reset,
                (false, Ok(side)) => Action::Eject(side),
                (false, Err(_)) => Action::Apply,
            };
            let frame = Config::saved(config).look().frame(action);
            assert_eq!(bytes(&case["out"]), frame, "{case}");
        }
        let table = vectors_of("controller", "button_table_commands");
        assert_eq!(frames(&table["out"]), button_table());
        let rear = vectors("controller", "rear_button_command");
        let cleared = REAR.map(|slot| {
            let case = rear.iter().find(|c| c["in"] == json!([slot, null]));
            bytes(&case.unwrap()["out"])
        });
        assert_eq!(cleared.to_vec(), clear_rear_buttons());
    }

    #[test]
    fn settings_are_read_as_in_1_5_0() {
        for case in vectors("controller", "normalize_controller") {
            assert_eq!(Config::saved(&case["in"][0]).json(), case["out"], "{case}");
        }
        for (color, expected) in [
            (json!("##AABBCC"), "aabbcc"),
            (json!(" 00ff00 "), "00ff00"),
            (json!(123456), "123456"),
            (json!("+12345"), "6600ff"),
            (json!(null), "6600ff"),
        ] {
            assert_eq!(
                Config::saved(&json!({"color": color})).json()["color"],
                expected
            );
        }
    }

    #[test]
    fn a_boolean_is_a_whole_number_as_an_older_settings_file_has_it() {
        assert_eq!(whole(&json!(true)), Some(1));
        assert_eq!(whole(&json!(false)), Some(0));
        assert_eq!(number(Some(&json!(true))).unwrap(), 1);
        let on = Config::saved(&json!({"ff_gain": true, "brightness": true}));
        assert_eq!((on.ff_gain, on.brightness), (1, 1));
        let off = Config::saved(&json!({"ff_gain": false, "brightness": false}));
        assert_eq!((off.ff_gain, off.brightness), (0, 0));
    }

    #[test]
    fn lights_off_send_a_black_frame_instead_of_the_chosen_colour() {
        let config = Config::saved(&json!({"rgb_mode": "off", "color": "6600ff"}));
        let frame = config.look().frame(Action::Apply);
        assert_eq!(&frame[8..16], &[0xff, 0, 0, 0, 0xff, 0, 0, 0]);
    }

    #[test]
    fn a_solid_colour_is_shifted_brightened_and_read_back_as_the_chosen_bytes() {
        let look = |color: &str| {
            let config =
                Config::saved(&json!({"color": color, "rgb_mode": "solid", "brightness": 100}));
            (config, config.look())
        };
        let (config, chosen) = look("804020");
        let frame = chosen.frame(Action::Apply);
        assert_eq!(&frame[8..16], &[1, 128, 80, 32, 1, 128, 80, 32]);
        assert_eq!(
            Config::read(&chosen, config.ff_gain).json()["color"],
            "804020"
        );
    }

    #[test]
    fn tm_mode_is_told_by_byte_18_and_an_unknown_mode_is_left_alone() {
        for case in vectors("controller", "controller_requires_custom") {
            let data = bytes(&case["in"][0]);
            assert_eq!(json!(Report(&data).in_tm_mode()), case["out"], "{case}");
        }
        for case in vectors("controller", "decode_module_layout") {
            assert_eq!(Report(&bytes(&case["in"][0])).modules(), None, "{case}");
        }
        // taken from a retail HX 370 console in its other firmware mode
        let data = bytes(&json!(
            "0000000800000c019100ff019100ff000000010000332230000000000000000144\
             5000006464000000000000000000000000000000000000000000000000000000"
        ));
        let report = Report(&data);
        assert!(report.in_tm_mode() && !report.settled());
        assert_eq!(report.modules(), Some([0x44, 0x50]));
        assert!(report.shows(&Config::default().look()));
        let mut data = data.clone();
        for (mode, tm, settled) in [
            (0, false, false),
            (1, true, false),
            (2, false, true),
            (3, true, false),
            (4, false, true),
            (0xFF, false, true),
        ] {
            data[MODE] = mode;
            let report = Report(&data);
            assert_eq!((report.in_tm_mode(), report.settled()), (tm, settled));
        }
    }

    /// The controller's answer once `look` was set.
    pub fn report_of(look: &Look) -> [u8; 64] {
        let frame = look.frame(Action::Apply);
        let mut report = [0; 64];
        report[3] = CHECK[4];
        report[7..15].copy_from_slice(&frame[8..16]);
        report[21..24].copy_from_slice(&frame[22..25]);
        report
    }

    #[test]
    fn drift_is_any_other_light_or_vibration_but_not_a_rounded_colour() {
        let solid = Config::default().look();
        let good = report_of(&solid);
        assert!(Report(&good).shows(&solid));
        for (at, change, same) in [
            (3, 1, false),
            (7, 1, false),
            (8, 1, true),
            (8, 2, false),
            (11, 1, false),
            (14, 2, false),
            (21, 1, false),
            (22, 1, false),
            (23, 0x10, false),
            (18, 2, true),
        ] {
            let mut report = good;
            report[at] ^= change;
            assert_eq!(Report(&report).shows(&solid), same, "byte {at}");
        }
        assert!(!Report(&good[..23]).shows(&solid));
        // rainbow chooses its own colours
        let rainbow = Config::saved(&json!({"rgb_mode": "rainbow"})).look();
        let mut report = report_of(&rainbow);
        report[8] ^= 0xFF;
        assert!(Report(&report).shows(&rainbow));
    }

    proptest! {
        #![proptest_config(cases(256))]

        #[test]
        fn what_the_controller_shows_survives_reading_and_sending_it_again(
            color in any::<[u8; 3]>(), mode in 0..3usize, vibration in 0..4usize
        ) {
            let [r, g, b] = color;
            let config = Config::saved(&json!({
                "color": format!("{r:02x}{g:02x}{b:02x}"),
                "rgb_mode": RGB_MODES[mode + 1].0,
                "vibration": VIBRATION[vibration].0,
            }));
            let again = Config::read(&config.look(), config.ff_gain);
            prop_assert!(Report(&report_of(&config.look())).shows(&again.look()));
            prop_assert_eq!(again.vibration, config.vibration);
            prop_assert_eq!(again.rgb_mode, config.rgb_mode);
        }

        #[test]
        fn any_answer_is_read_without_a_guess(data in prop::collection::vec(any::<u8>(), 0..70)) {
            let report = Report(&data);
            prop_assert!(!(report.in_tm_mode() && report.settled()));
            prop_assert_eq!(report.look().is_some(), data.len() > 23);
            if let Some(look) = report.look() {
                let frame = look.frame(Action::Apply);
                prop_assert_eq!(&frame[8..16], &data[7..15]);
                prop_assert_eq!(frame[24], data[23]);
                let config = Config::read(&look, 100).json();
                prop_assert_eq!(Config::saved(&config).json(), config);
            }
            if let Some(ids) = report.modules() {
                prop_assert_eq!(ids.as_slice(), &data[32..34]);
            }
        }

        #[test]
        fn any_saved_settings_give_a_valid_configuration(value in any_json(), key in "[a-z_]{0,10}") {
            for value in [value.clone(), json!({"color": value, "rgb_mode": value}), json!({"brightness": value,
                "ff_gain": value, "vibration": value, key: value})] {
                let config = Config::saved(&value);
                prop_assert!(config.ff_gain <= 100 && config.brightness <= 100);
                prop_assert_eq!(Config::saved(&config.json()), config);
            }
        }
    }
}
