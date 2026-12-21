// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The embedded controller: charge bypass, the controller's power, which Magic Modules are in.
//!
//! Every write to the EC of this plugin is here. The kernel's own interface (`charge_behaviour`, `ayaneo-ec`) comes
//! first; the EC's registers, through the signed `ec_sys` module, serve older kernels. [`Switch`] is the whole list of
//! what can be written: two registers with two values each, so no other address can be reached by mistake. A write is
//! gated to the AYANEO 3, reads the value before, confirms the one after, and puts the old one back when it did not hold.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::Duration;

use dk::Error;
use dk::process::Options;

use crate::core::{Op, Root};
use crate::diag::shown;

const CONTROLLER: &str = "sys/devices/platform/ayaneo-ec";
const WRITE_SUPPORT: &str = "sys/module/ec_sys/parameters/write_support";
/// Read only: a set bit is a module that is missing.
const MODULES: u8 = 0x2F;
const LEFT_MISSING: u8 = 0x01;
const RIGHT_MISSING: u8 = 0x02;

/// What can be switched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// On: the battery is not charged.
    ChargeBypass,
    /// The controller has power.
    ControllerPower,
}

impl Switch {
    /// Its register and the values for off and on.
    const fn register(self) -> (u8, [u8; 2]) {
        match self {
            Switch::ChargeBypass => (0x1E, [0xAA, 0x55]),
            Switch::ControllerPower => (0x2D, [0xFE, 0xFF]),
        }
    }

    /// What a user reads of it.
    fn name(self) -> &'static str {
        match self {
            Switch::ChargeBypass => "charge bypass",
            Switch::ControllerPower => "controller power",
        }
    }
}

/// Which Magic Modules are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modules {
    /// The left one.
    pub left: bool,
    /// The right one.
    pub right: bool,
}

impl Modules {
    /// Both are.
    pub fn both(self) -> bool {
        self.left && self.right
    }
}

/// How a switch is reached.
enum Way {
    /// A kernel attribute with its words for off and on.
    Kernel(PathBuf, [&'static str; 2]),
    /// The EC's registers.
    Registers(PathBuf),
}

fn refusal(text: impl Into<String>) -> Error {
    Error::refusal(text)
}

/// The battery's `charge_behaviour`, where the kernel has one.
fn charge_behaviour(root: &Root) -> Option<PathBuf> {
    let folder = std::fs::read_dir(root.path("sys/class/power_supply")).ok()?;
    let mut supplies: Vec<PathBuf> = folder.flatten().map(|entry| entry.path()).collect();
    supplies.sort();
    supplies.into_iter().find_map(|supply| {
        let kind = std::fs::read_to_string(supply.join("type")).ok()?;
        let path = supply.join("charge_behaviour");
        (kind.trim() == "Battery" && path.exists()).then_some(path)
    })
}

fn registers(root: &Root) -> Option<PathBuf> {
    let folder = std::fs::read_dir(root.path("sys/kernel/debug/ec")).ok()?;
    let mut found: Vec<PathBuf> = folder
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("ec"))
        .map(|entry| entry.path().join("io"))
        .filter(|path| path.exists())
        .collect();
    found.sort();
    found.into_iter().next()
}

fn writable(root: &Root) -> bool {
    let flag = root.text(WRITE_SUPPORT).unwrap_or_default();
    ["y", "1"].contains(&flag.to_ascii_lowercase().as_str())
}

fn way(root: &Root, switch: Switch) -> Result<Way, Error> {
    let kernel = match switch {
        Switch::ChargeBypass => {
            charge_behaviour(root).map(|path| (path, ["auto", "inhibit-charge"]))
        }
        Switch::ControllerPower => {
            let folder = root.path(CONTROLLER);
            folder
                .exists()
                .then(|| (folder.join("controller_power"), ["0", "1"]))
        }
    };
    match (kernel, registers(root)) {
        (Some((path, words)), _) => Ok(Way::Kernel(path, words)),
        (None, Some(path)) => Ok(Way::Registers(path)),
        (None, None) => Err(refusal("AYANEO EC access is unavailable")),
    }
}

/// `auto [inhibit-charge] force-discharge`, or the one word.
fn chosen(text: &str) -> &str {
    let inside = text
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'));
    inside.map_or(text, |(word, _)| word).trim()
}

fn read_register(file: &mut File, register: u8) -> Result<u8, Error> {
    let mut value = [0];
    file.seek(SeekFrom::Start(register.into()))?;
    let read = file.read_exact(&mut value);
    read.map_err(|_| {
        refusal(format!(
            "could not read AYANEO EC register 0x{register:02x}"
        ))
    })?;
    Ok(value[0])
}

fn write_register(file: &mut File, register: u8, value: u8) -> Result<(), Error> {
    file.seek(SeekFrom::Start(register.into()))?;
    let written = file.write(&[value])?;
    match written == 1 && read_register(file, register)? == value {
        true => Ok(()),
        false => Err(refusal(format!(
            "AYANEO EC register 0x{register:02x} did not retain the setting"
        ))),
    }
}

fn read_attribute(path: &PathBuf, words: [&str; 2], switch: Switch) -> Result<bool, Error> {
    let text = std::fs::read_to_string(path)?;
    let word = chosen(&text);
    let at = words.iter().position(|known| *known == word);
    at.map(|at| at == 1)
        .ok_or_else(|| refusal(format!("unexpected {} state: {word:?}", switch.name())))
}

/// Whether it is on now (in a thread).
pub fn read(op: &Op, switch: Switch) -> Result<bool, Error> {
    let _held = op.firmware()?;
    match way(&op.env.root, switch)? {
        Way::Kernel(path, words) => read_attribute(&path, words, switch),
        // any other value than the one for bypass (0x00 is the firmware's default) is ordinary charging
        Way::Registers(path) => {
            let (register, [_, on]) = switch.register();
            Ok(read_register(&mut File::open(path)?, register)? == on)
        }
    }
}

/// Switch it and confirm it (in a thread). After an error the old state is back, or the text says that it is not.
pub fn write(op: &Op, switch: Switch, on: bool) -> Result<(), Error> {
    op.require(switch.name())?;
    let _held = op.firmware()?;
    let recovered = |error: Error, recovery: Result<(), Error>| match recovery {
        Ok(()) => error,
        Err(recovery) => refusal(format!(
            "{}; {} recovery failed: {}",
            shown(&error),
            switch.name(),
            shown(&recovery)
        )),
    };
    match way(&op.env.root, switch)? {
        Way::Kernel(path, words) => {
            let before = read_attribute(&path, words, switch)?;
            let set = |on: bool| {
                std::fs::write(&path, format!("{}\n", words[usize::from(on)]))?;
                match read_attribute(&path, words, switch)? == on {
                    true => Ok(()),
                    false => Err(refusal(format!(
                        "kernel {} did not retain the setting",
                        switch.name()
                    ))),
                }
            };
            set(on).map_err(|error| recovered(error, set(before)))
        }
        Way::Registers(path) => {
            if !writable(&op.env.root) {
                return Err(refusal("AYANEO EC write access is unavailable"));
            }
            let (register, values) = switch.register();
            let mut file = OpenOptions::new().read(true).write(true).open(path)?;
            let before = read_register(&mut file, register)?;
            write_register(&mut file, register, values[usize::from(on)])
                .map_err(|error| recovered(error, write_register(&mut file, register, before)))
        }
    }
}

/// Which modules are in (in a thread).
pub fn modules(op: &Op) -> Result<Modules, Error> {
    let _held = op.firmware()?;
    let folder = op.env.root.path(CONTROLLER);
    if folder.exists() {
        let text = std::fs::read_to_string(folder.join("controller_modules"))?;
        let (left, right) = match text.trim() {
            "both" => (true, true),
            "left" => (true, false),
            "right" => (false, true),
            "none" => (false, false),
            other => {
                return Err(refusal(format!(
                    "unexpected controller module state: {other:?}"
                )));
            }
        };
        return Ok(Modules { left, right });
    }
    let path = registers(&op.env.root).ok_or_else(|| refusal("AYANEO EC access is unavailable"))?;
    let missing = read_register(&mut File::open(path)?, MODULES)?;
    Ok(Modules {
        left: missing & LEFT_MISSING == 0,
        right: missing & RIGHT_MISSING == 0,
    })
}

/// Make the switch reachable: without the kernel's own interface the signed `ec_sys` module is loaded with writes.
/// `false`: this kernel gives no way. Call it before the first [`read`] and again when one fails.
pub async fn prepare(op: &Op, switch: Switch) -> Result<bool, Error> {
    op.require(switch.name())?;
    let ready = move |op: &Op| {
        Ok(match way(&op.env.root, switch) {
            Ok(Way::Kernel(..)) => true,
            Ok(Way::Registers(_)) => writable(&op.env.root),
            Err(_) => false,
        })
    };
    if op.blocking(ready).await? {
        return Ok(true);
    }
    let argv = ["modprobe", "ec_sys", "write_support=1"];
    let limit = Duration::from_secs(10);
    let loaded = op
        .env
        .programs
        .run(&argv, limit, Options::default())
        .await?;
    if loaded.returncode != 0 {
        let event = op.event("ec_driver_unavailable").warning();
        event
            .with(crate::diag::Key::Returncode, loaded.returncode)
            .repeat()
            .log();
        return Ok(false);
    }
    op.blocking(ready).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::Name;
    use crate::core::programs::{Programs, ended};
    use crate::core::testing::{Scratch, env, op, run, vectors_of};
    use crate::core::work::Kind;

    const IO: &str = "sys/kernel/debug/ec/ec0/io";

    /// An older kernel: the registers, writable.
    pub fn registers_console(charge: u8, power: u8, modules: u8) -> Scratch {
        let root = Scratch::ayaneo3();
        let mut registers = [0x77; 256];
        registers[0x1E] = charge;
        registers[0x2D] = power;
        registers[0x2F] = modules;
        root.write(IO, registers);
        root.write(WRITE_SUPPORT, "Y\n");
        root
    }

    fn work(root: &Scratch) -> Op {
        op(&env(root), Name::Power, Kind::Work).0
    }

    #[test]
    fn the_registers_and_values_are_those_of_1_5_0() {
        let known = vectors_of("ec", "registers");
        let value = |name: &str| known[name].as_u64().unwrap() as u8;
        let charge = (
            value("EC_CHARGE_REGISTER"),
            [value("EC_CHARGE_AUTO"), value("EC_CHARGE_INHIBIT")],
        );
        assert_eq!(Switch::ChargeBypass.register(), charge);
        let power = [
            value("EC_CONTROLLER_POWER_OFF"),
            value("EC_CONTROLLER_POWER_ON"),
        ];
        let power = (value("EC_CONTROLLER_POWER_REGISTER"), power);
        assert_eq!(Switch::ControllerPower.register(), power);
        assert_eq!(MODULES, value("EC_MODULE_REGISTER"));
        assert_eq!(LEFT_MISSING, value("EC_MODULE_LEFT"));
        assert_eq!(RIGHT_MISSING, value("EC_MODULE_RIGHT"));
    }

    #[test]
    fn a_register_write_changes_that_byte_only() {
        let root = registers_console(0x00, 0xFF, 0x00);
        let op = work(&root);
        assert!(!read(&op, Switch::ChargeBypass).unwrap());
        assert!(read(&op, Switch::ControllerPower).unwrap());
        write(&op, Switch::ChargeBypass, true).unwrap();
        write(&op, Switch::ControllerPower, false).unwrap();
        assert!(read(&op, Switch::ChargeBypass).unwrap());
        assert!(!read(&op, Switch::ControllerPower).unwrap());
        let mut expected = [0x77; 256];
        (expected[0x1E], expected[0x2D], expected[0x2F]) = (0x55, 0xFE, 0x00);
        assert_eq!(std::fs::read(root.0.join(IO)).unwrap(), expected);
        write(&op, Switch::ChargeBypass, false).unwrap();
        assert_eq!(std::fs::read(root.0.join(IO)).unwrap()[0x1E], 0xAA);
    }

    #[test]
    fn missing_modules_are_told_by_their_bits_or_the_kernels_word() {
        for (bits, word, left, right) in [
            (0x00, "both", true, true),
            (0x01, "right", false, true),
            (0x02, "left", true, false),
            (0xF3, "none", false, false),
        ] {
            let expected = Modules { left, right };
            let root = registers_console(0, 0xFF, bits);
            assert_eq!(modules(&work(&root)).unwrap(), expected);
            let path = format!("{CONTROLLER}/controller_modules");
            root.write(&path, format!("{word}\n"));
            assert_eq!(modules(&work(&root)).unwrap(), expected);
            root.write(&path, "odd\n");
            assert!(modules(&work(&root)).is_err());
        }
    }

    #[test]
    fn the_kernels_interface_comes_first_and_the_registers_stay_untouched() {
        let root = registers_console(0xAA, 0xFF, 0x00);
        root.write("sys/class/power_supply/ACAD/type", "Mains\n");
        root.write("sys/class/power_supply/BAT0/type", "Battery\n");
        let charge = "sys/class/power_supply/BAT0/charge_behaviour";
        root.write(charge, "[auto] inhibit-charge\n");
        let power = format!("{CONTROLLER}/controller_power");
        root.write(&power, "1\n");
        let op = work(&root);
        write(&op, Switch::ChargeBypass, true).unwrap();
        assert_eq!(root.read(charge), "inhibit-charge\n");
        write(&op, Switch::ControllerPower, false).unwrap();
        assert_eq!(root.read(&power), "0\n");
        let registers = std::fs::read(root.0.join(IO)).unwrap();
        assert_eq!((registers[0x1E], registers[0x2D]), (0xAA, 0xFF));
        root.write(charge, "force-discharge\n");
        assert!(read(&op, Switch::ChargeBypass).is_err());
        assert!(write(&op, Switch::ChargeBypass, true).is_err());
        assert_eq!(
            root.read(charge),
            "force-discharge\n",
            "an unknown state is not changed"
        );
    }

    #[test]
    fn another_console_and_a_driver_without_writes_are_refused_before_the_ec() {
        let root = registers_console(0xAA, 0xFF, 0x00);
        root.write("sys/class/dmi/id/product_name", "AYANEO 2S\n");
        let error = write(&work(&root), Switch::ChargeBypass, true).unwrap_err();
        assert_eq!(error.message(), "charge bypass is restricted to AYANEO 3");
        root.write("sys/class/dmi/id/product_name", "AYANEO 3\n");
        root.write(WRITE_SUPPORT, "N\n");
        let error = write(&work(&root), Switch::ChargeBypass, true).unwrap_err();
        assert_eq!(error.message(), "AYANEO EC write access is unavailable");
        assert_eq!(std::fs::read(root.0.join(IO)).unwrap()[0x1E], 0xAA);
        let nothing = Scratch::ayaneo3();
        assert!(read(&work(&nothing), Switch::ChargeBypass).is_err());
        assert!(modules(&work(&nothing)).is_err());
    }

    /// A short register file cannot be read at the address: nothing is written to it.
    #[test]
    fn an_unreadable_register_is_never_written() {
        let root = registers_console(0xAA, 0xFF, 0x00);
        root.write(IO, [1, 2, 3]);
        let error = write(&work(&root), Switch::ControllerPower, false).unwrap_err();
        assert_eq!(error.message(), "could not read AYANEO EC register 0x2d");
        assert_eq!(std::fs::read(root.0.join(IO)).unwrap(), [1, 2, 3]);
    }

    /// A register that forgets: /dev/full takes no byte, as an EC that ignores the write.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_write_that_does_not_hold_is_an_error_that_names_the_failed_recovery() {
        let root = registers_console(0xAA, 0xFF, 0x00);
        std::fs::remove_file(root.0.join(IO)).unwrap();
        std::os::unix::fs::symlink("/dev/full", root.0.join(IO)).unwrap();
        let error = write(&work(&root), Switch::ChargeBypass, true).unwrap_err();
        assert!(
            error.message().contains("charge bypass recovery failed: "),
            "{error}"
        );
        assert!(!error.message().contains("/dev"), "{error}");
    }

    #[test]
    fn the_driver_is_loaded_once_and_only_when_it_is_needed() {
        run(async {
            let root = registers_console(0xAA, 0xFF, 0x00);
            let env = env(&root);
            let (op, _) = op(&env, Name::Power, Kind::Work);
            assert!(prepare(&op, Switch::ChargeBypass).await.unwrap());
            assert_eq!(env.programs.ran(), [""; 0]);
            root.write(WRITE_SUPPORT, "N\n");
            assert!(!prepare(&op, Switch::ChargeBypass).await.unwrap());
            assert_eq!(env.programs.ran(), ["modprobe ec_sys write_support=1"]);
        });
        run(async {
            let root = registers_console(0xAA, 0xFF, 0x00);
            std::fs::remove_file(root.0.join(WRITE_SUPPORT)).unwrap();
            let flag = root.0.join(WRITE_SUPPORT);
            let mut env = env(&root);
            env.programs = Programs::fake(move |_| {
                std::fs::write(&flag, "Y\n").unwrap();
                ended(0, "")
            });
            let (op, _) = op(&env, Name::Power, Kind::Work);
            assert!(prepare(&op, Switch::ChargeBypass).await.unwrap());
            env.programs = Programs::fake(|_| ended(1, ""));
            std::fs::remove_file(root.0.join(WRITE_SUPPORT)).unwrap();
            let op = super::super::core::testing::op(&env, Name::Power, Kind::Work).0;
            assert!(!prepare(&op, Switch::ChargeBypass).await.unwrap());
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_write_that_returns_one_byte_without_holding_the_value_is_refused() {
        let root = registers_console(0xAA, 0xFF, 0x00);
        std::fs::remove_file(root.0.join(IO)).unwrap();
        std::os::unix::fs::symlink("/dev/zero", root.0.join(IO)).unwrap();
        let error = write(&work(&root), Switch::ChargeBypass, true).unwrap_err();
        assert_eq!(
            error.message(),
            "AYANEO EC register 0x1e did not retain the setting"
        );
    }

    #[test]
    fn a_battery_without_its_kernel_attribute_keeps_to_the_registers() {
        let root = registers_console(0xAA, 0xFF, 0x00);
        root.write("sys/class/power_supply/BAT0/type", "Battery\n");
        let op = work(&root);
        write(&op, Switch::ChargeBypass, true).unwrap();
        assert_eq!(std::fs::read(root.0.join(IO)).unwrap()[0x1E], 0x55);
        assert!(read(&op, Switch::ChargeBypass).unwrap());

        let root = registers_console(0xAA, 0xFF, 0x00);
        let attribute = "sys/class/power_supply/ACAD/charge_behaviour";
        root.write("sys/class/power_supply/ACAD/type", "Mains\n");
        root.write(attribute, "[auto] inhibit-charge\n");
        root.write("sys/class/power_supply/BAT0/type", "Battery\n");
        let op = work(&root);
        write(&op, Switch::ChargeBypass, true).unwrap();
        assert_eq!(std::fs::read(root.0.join(IO)).unwrap()[0x1E], 0x55);
        assert_eq!(
            root.read(attribute),
            "[auto] inhibit-charge\n",
            "another supply's attribute was not written"
        );
    }
}
