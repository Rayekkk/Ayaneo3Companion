// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The Magic Modules: what each id is, and where the two are between an eject and being used again.

use dk::{Value, json};

use crate::ec;

/// Id, name and layout of the left modules. Bit 6 is the turned arrangement.
const LEFT: [(u8, &str, &str); 8] = [
    (
        0x02,
        "Cross Film / Joystick",
        "Top: Cross Film · Bottom: Joystick",
    ),
    (0x04, "Cross / Joystick", "Top: Cross · Bottom: Joystick"),
    (0x06, "Cross / Touchpad", "Top: Cross · Bottom: Touchpad"),
    (
        0x08,
        "Direction / Joystick",
        "Top: Direction · Bottom: Joystick",
    ),
    (
        0x42,
        "Joystick / Cross Film",
        "Top: Joystick · Bottom: Cross Film",
    ),
    (0x44, "Joystick / Cross", "Top: Joystick · Bottom: Cross"),
    (0x46, "Touchpad / Cross", "Top: Touchpad · Bottom: Cross"),
    (
        0x48,
        "Joystick / Direction",
        "Top: Joystick · Bottom: Direction",
    ),
];
/// The right ones. Names and layouts have opposite orders, as measured.
const RIGHT: [(u8, &str, &str); 8] = [
    (0x10, "ABXY / Joystick", "Top: Joystick · Bottom: ABXY"),
    (0x12, "ABXY / Touchpad", "Top: Touchpad · Bottom: ABXY"),
    (0x14, "ABXYCZ Fighting", "Six-button fighting layout"),
    (
        0x16,
        "ABXY Film / Joystick",
        "Top: Joystick · Bottom: ABXY Film",
    ),
    (0x50, "Joystick / ABXY", "Top: ABXY · Bottom: Joystick"),
    (0x52, "Touchpad / ABXY", "Top: ABXY · Bottom: Touchpad"),
    (
        0x54,
        "ABXYCZ Fighting [R]",
        "Six-button fighting layout · R variant",
    ),
    (
        0x56,
        "Joystick / ABXY Film",
        "Top: ABXY Film · Bottom: Joystick",
    ),
];

/// What the plugin does with the modules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Nothing: the controller is used (or a module was pulled out by hand).
    #[default]
    Ready,
    /// The latches open.
    Ejecting,
    /// Both start anew.
    Resetting,
    /// Ejected, the controller's power is off on purpose, and no module was lifted out yet.
    Ejected,
    /// A module was lifted out: once both are in again the controller gets its power and settings back.
    Detached,
}

/// One module as the panel shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Detecting,
    Activating,
    Ejecting,
    /// It is in, but the other one is not, so the controller is off.
    Unpowered,
    Disconnected,
    Unavailable,
    /// The controller named it.
    Known(u8),
}

impl Slot {
    /// For the panel; `left`: which of the two it is.
    pub fn json(self, left: bool) -> Value {
        let (status, label) = match self {
            Slot::Detecting => ("detecting", "Detecting..."),
            Slot::Activating => ("activating", "Activating..."),
            Slot::Ejecting => ("ejecting", "Ejecting..."),
            Slot::Unpowered => ("unpowered", "Connected, unpowered"),
            Slot::Disconnected => ("disconnected", "Disconnected"),
            Slot::Unavailable => ("unavailable", "Unavailable"),
            Slot::Known(_) => ("connected", ""),
        };
        let (code, label, layout) = match self {
            Slot::Known(code) => {
                let mut known = if left { LEFT.iter() } else { RIGHT.iter() };
                let (label, layout) = match known.find(|(id, ..)| *id == code) {
                    Some((_, label, layout)) => ((*label).to_owned(), *layout),
                    None => (
                        format!("Unknown module (0x{code:02X})"),
                        "Layout not yet documented",
                    ),
                };
                (Some(code), label, layout)
            }
            _ => (None, label.to_owned(), ""),
        };
        let connected = ["connected", "detecting", "activating", "unpowered"].contains(&status);
        json!({"code": code, "label": label, "layout": layout, "status": status, "connected": connected})
    }
}

/// Both as the embedded controller sees them.
pub fn slots(present: ec::Modules) -> [Slot; 2] {
    let slot = |is_in, other| match (is_in, other) {
        (true, true) => Slot::Detecting,
        (true, false) => Slot::Unpowered,
        (false, _) => Slot::Disconnected,
    };
    [
        slot(present.left, present.right),
        slot(present.right, present.left),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_module_is_named_by_its_id_and_side() {
        let left = Slot::Known(0x44).json(true);
        let expected = json!({"code": 0x44, "label": "Joystick / Cross", "layout": "Top: Joystick · Bottom: Cross",
            "status": "connected", "connected": true});
        assert_eq!(left, expected);
        let right = Slot::Known(0x50).json(false);
        assert_eq!(right["label"], "Joystick / ABXY");
        assert_eq!(right["layout"], "Top: ABXY · Bottom: Joystick");
        let unknown = Slot::Known(0x0A).json(false);
        assert_eq!(unknown["label"], "Unknown module (0x0A)");
        assert_eq!(unknown["layout"], "Layout not yet documented");
        let gone = Slot::Disconnected.json(true);
        let expected = json!({"code": null, "label": "Disconnected", "layout": "", "status": "disconnected",
            "connected": false});
        assert_eq!(gone, expected);
    }

    #[test]
    fn one_missing_module_leaves_the_other_without_power() {
        let of = |left, right| slots(ec::Modules { left, right });
        assert_eq!(of(true, true), [Slot::Detecting, Slot::Detecting]);
        assert_eq!(of(true, false), [Slot::Unpowered, Slot::Disconnected]);
        assert_eq!(of(false, true), [Slot::Disconnected, Slot::Unpowered]);
        assert_eq!(of(false, false), [Slot::Disconnected, Slot::Disconnected]);
    }
}
