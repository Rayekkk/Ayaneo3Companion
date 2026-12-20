// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The controller's input nodes: its gamepad, which rumbles, and its keyboard, which can be left with an arrow held.
//!
//! Vendor and product tell what a device is, not whose: an external Xbox pad has the ids of the internal one and a USB
//! keyboard those of the controller's. Only the internal USB port decides, so no other device is ever touched.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::SystemTime;

use dk::Error;

use super::hid::{Devices, Node, PORTS, names, token};
use crate::core::Root;

/// The internal gamepad on the 8840U and on the HX 370 (InputPlumber's device definitions name the same).
const PADS: [&str; 2] = ["usb-0000:c4:00.3-2/input0", "usb-0000:c7:00.0-2/input0"];
/// KEY_UP, KEY_LEFT, KEY_RIGHT, KEY_DOWN.
const ARROWS: [usize; 4] = [103, 105, 106, 108];

const EV_FF: u16 = 0x15;
const FF_GAIN: u16 = 0x60;

/// What an input node is.
struct Known {
    node: Node,
    ids: [String; 2],
    port: String,
    rumble: bool,
}

/// The input nodes seen, so that each is read once: a look at them costs a `stat` of each.
#[derive(Default)]
pub struct Inputs(BTreeMap<u32, Known>);

impl Inputs {
    /// See what came and went.
    pub fn refresh(&mut self, root: &Root, devices: &dyn Devices) {
        let folder = root.path("dev/input");
        let names = names(&folder);
        let numbers = names.iter().filter_map(|n| n.strip_prefix("event"));
        let numbers: Vec<u32> = numbers.filter_map(|n| n.parse().ok()).collect();
        self.0
            .retain(|number, known| numbers.contains(number) && known.node.stands());
        for number in numbers {
            if self.0.contains_key(&number) {
                continue;
            }
            let path = folder.join(format!("event{number}"));
            let Some(token) = token(&path) else {
                continue;
            };
            let read = |name: &str| {
                let text = root.text(&format!("sys/class/input/event{number}/device/{name}"));
                text.unwrap_or_default().to_ascii_lowercase()
            };
            let ids = [read("id/vendor"), read("id/product")];
            if ids[0].is_empty() {
                continue; // still being made
            }
            let known = Known {
                node: Node { path, token },
                ids,
                port: read("phys"),
                rumble: false,
            };
            self.0.insert(number, known);
        }
        for known in self.0.values_mut().filter(|known| known.is_pad()) {
            known.rumble = known.rumble || devices.has_rumble(&known.node.path);
        }
    }

    /// The internal gamepad; never InputPlumber's virtual one, whose gain would not scale the motors.
    pub fn pad(&self) -> Option<&Node> {
        let mut pads = self.0.values().filter(|known| known.rumble);
        pads.next().map(|known| &known.node)
    }

    /// Whether the controller's own keyboard holds an arrow. In custom mode it never sends one: a D-pad held while TM
    /// mode was left stays latched in the firmware, and only a loss of power frees it.
    pub fn arrow_held(&self, devices: &dyn Devices) -> bool {
        let mut keyboards = self.0.values().filter(|known| known.is_keyboard());
        keyboards.any(|known| {
            let held =
                |keys: [u8; 96]| ARROWS.iter().any(|key| keys[key / 8] >> (key % 8) & 1 == 1);
            devices.keys(&known.node.path).is_ok_and(held)
        })
    }
}

impl Known {
    fn is_pad(&self) -> bool {
        let [vendor, product] = &self.ids;
        (vendor == "045e" && product == "028e" || vendor == "1c4f")
            && PADS.contains(&self.port.as_str())
    }

    fn is_keyboard(&self) -> bool {
        self.ids == ["1c4f", "0002"] && PORTS.iter().any(|port| self.port.starts_with(port))
    }
}

/// A `struct input_event` of force feedback.
pub fn ff_event(code: u16, value: i32) -> [u8; 24] {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    let now = now.unwrap_or_default();
    let mut event = [0; 24];
    event[..8].copy_from_slice(&now.as_secs().to_le_bytes());
    event[8..16].copy_from_slice(&u64::from(now.subsec_micros()).to_le_bytes());
    event[16..18].copy_from_slice(&EV_FF.to_le_bytes());
    event[18..20].copy_from_slice(&code.to_le_bytes());
    event[20..].copy_from_slice(&value.to_le_bytes());
    event
}

/// Scale what the pad's motors do; the kernel forgets it with the node.
pub fn write_gain(pad: &Node, percent: u8) -> Result<(), Error> {
    let gain = (65535.0 * f64::from(percent.min(100)) / 100.0).round_ties_even() as i32;
    let mut node = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pad.path)?;
    Ok(node.write_all(&ff_event(FF_GAIN, gain))?)
}

/// The gamepad as TM mode enumerates it.
const TM_PAD: [&str; 2] = ["4001", "0428"];

/// Whether a USB device is on the internal gamepad's own port: [`PADS`] names it as `usb-<controller>-<port>/input0`,
/// the root hub's serial is the controller and the device's devpath is its port on it.
fn on_internal_pad_port(root: &Root, device: &str, bus: u16) -> bool {
    let read = |path: String| root.text(&path).ok();
    let (Some(port), Some(controller)) = (
        read(format!("sys/bus/usb/devices/{device}/devpath")),
        read(format!("sys/bus/usb/devices/usb{bus}/serial")),
    ) else {
        return false;
    };
    let at = format!("{controller}-{port}");
    PADS.iter().any(|pad| {
        pad.strip_prefix("usb-")
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(port, _)| port == at)
    })
}

/// `/dev/bus/usb/...` of a gamepad on the internal port that still has its TM mode identity.
pub fn stale_pads(root: &Root) -> Vec<PathBuf> {
    let devices = names(&root.path("sys/bus/usb/devices"));
    let found = devices.iter().filter_map(|device| {
        let read = |name: &str| root.text(&format!("sys/bus/usb/devices/{device}/{name}"));
        let ids = [read("idVendor").ok()?, read("idProduct").ok()?];
        let number = |name: &str| read(name).ok()?.parse::<u16>().ok();
        let (bus, devnum) = (number("busnum")?, number("devnum")?);
        (ids == TM_PAD && on_internal_pad_port(root, device, bus))
            .then(|| root.path(&format!("dev/bus/usb/{bus:03}/{devnum:03}")))
    });
    found.collect()
}
