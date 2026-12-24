// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The fan through the kernel's `ayaneo_ec` hwmon device, and nothing else: never a port or a register of the EC.
//!
//! `pwm1_enable` 2 is the firmware's own curve, 1 a manual duty in `pwm1`. Measured on the console: a `pwm1` write is
//! ignored while the firmware drives the fan, so manual mode comes first and the duty at once after it; the EC keeps
//! whole percent, so `pwm1` reads back up to a few counts lower than it was written.

use std::fs::{File, TryLockError};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use dk::{Error, Map, Value, json};

use super::policy::valid_pct;
use crate::core::root::read_text;
use crate::core::{Root, device};

const ENABLE: &str = "pwm1_enable";
const DUTY: &str = "pwm1";
const TACH: &str = "fan1_input";
const MANUAL: i64 = 1;
const AUTOMATIC: i64 = 2;
/// How far a duty may read back from what was asked, in percent.
const TOLERANCE: i64 = 2;

// the errnos of Linux, also where the tests run on Windows
const EPIPE: i32 = 32;
const ECONNABORTED: i32 = 103;
const ECONNRESET: i32 = 104;
const ESHUTDOWN: i32 = 108;
const ETIMEDOUT: i32 = 110;
const ECONNREFUSED: i32 = 111;

const PAUSE: &str = "Pause";
const RETRY: &str = "Retry";
const FAULT: &str = "Fault";
/// The fan or its guardian did not answer in time.
pub const TIMED_OUT: &str = "FanTimeout";

/// Power or process lifecycle: release, keep the saved choice, go on later.
pub fn pause(text: impl Into<String>) -> Error {
    Error::new(PAUSE, text)
}

/// A passing software or timing failure: release, try again a few times.
pub fn retry(text: impl Into<String>) -> Error {
    Error::new(RETRY, text)
}

/// Anything else: release and stay off.
pub fn fault(text: impl Into<String>) -> Error {
    Error::new(FAULT, text)
}

/// Whether the text was written for the user.
pub fn for_user(error: &Error) -> bool {
    [PAUSE, RETRY, FAULT, dk::INVALID].contains(&error.name())
}

/// The class of a session's end: "pause", "retry" or "fault".
pub fn outcome_of(error: &Error) -> &'static str {
    match (error.name(), error.errno()) {
        (PAUSE, _) => "pause",
        (RETRY | TIMED_OUT, _) => "retry",
        // a dead or stopping plugin breaks the socket
        (_, Some(EPIPE | ESHUTDOWN | ECONNABORTED | ECONNRESET | ECONNREFUSED)) => "pause",
        (_, Some(ETIMEDOUT)) => "retry",
        _ => "fault",
    }
}

/// Only the AYANEO 3: asked by every process before it opens the fan.
pub fn platform_check(root: &Root) -> Result<(), Error> {
    match device::supported(root) {
        true => Ok(()),
        false => Err(fault("Fan Control supports only the AYANEO 3.")),
    }
}

/// The device's files, by name.
pub trait Attributes {
    fn read(&mut self, name: &str) -> Result<String, Error>;
    fn write(&mut self, name: &str, value: i64) -> Result<(), Error>;
}

/// The folder of the one `ayaneo_ec` device.
pub struct Hwmon(PathBuf);

impl Hwmon {
    pub fn find(root: &Root) -> Result<Self, Error> {
        let mut found = vec![];
        for entry in std::fs::read_dir(root.path("sys/class/hwmon"))
            .into_iter()
            .flatten()
        {
            let folder = entry?.path();
            match read_text(&folder.join("name"), 64) {
                Ok(name) if name == "ayaneo_ec" => found.push(folder),
                Ok(_) => {}
                Err(error) if error.errno() == Some(dk::ENOENT) => {} // another device, just unplugged
                Err(_) => return Err(retry("The fan interfaces could not be listed.")),
            }
        }
        match (found.pop(), found.is_empty()) {
            (Some(folder), true) => Ok(Self(folder)),
            (None, _) => Err(retry("The ayaneo_ec fan interface is not available.")),
            _ => Err(retry("Ambiguous ayaneo_ec fan interfaces.")),
        }
    }
}

impl Attributes for Hwmon {
    fn read(&mut self, name: &str) -> Result<String, Error> {
        read_text(&self.0.join(name), 64)
    }

    fn write(&mut self, name: &str, value: i64) -> Result<(), Error> {
        let mut options = File::options();
        let mut file = options.write(true).truncate(true).open(self.0.join(name))?;
        Ok(file.write_all(value.to_string().as_bytes())?) // one write: sysfs takes each as a value
    }
}

/// The duty for a speed, never less than asked.
pub fn pwm_for(pct: i64) -> i64 {
    (pct * 255 + 99) / 100
}

pub fn pct_for(pwm: i64) -> i64 {
    (pwm as f64 * 100.0 / 255.0).round_ties_even() as i64
}

/// Who sets the speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drive {
    /// The firmware's own curve.
    Automatic,
    /// A duty in percent.
    Manual(i64),
    /// A mode nobody here uses (0 is full speed): it never is what was asked for.
    Other(i64),
}

impl Drive {
    /// Whether this is what was asked for; `None`: the firmware's own curve.
    pub fn is(self, expected: Option<i64>) -> bool {
        match (self, expected) {
            (Drive::Automatic, None) => true,
            (Drive::Manual(pct), Some(expected)) => (pct - expected).abs() <= TOLERANCE,
            _ => false,
        }
    }

    /// `override` of the plugin's state.
    pub fn to_json(self) -> Value {
        match self {
            Drive::Automatic => Value::Null,
            Drive::Manual(pct) => json!(pct),
            Drive::Other(mode) => json!(format!("mode {mode}")),
        }
    }
}

/// One reading of the fan.
#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub rpm: i64,
    pub drive: Drive,
    mode: i64,
    /// `None`: the firmware drives the fan and the kernel does not tell its duty.
    pwm: Option<i64>,
    /// Set when three readings in a row said that the firmware drives the fan.
    pub automatic_reads: Option<i64>,
}

impl Status {
    pub fn to_map(&self) -> Map<String, Value> {
        let mut map = Map::new();
        for (key, value) in [
            ("rpm", json!(self.rpm)),
            ("override", self.drive.to_json()),
            ("mode", json!(self.mode)),
            ("pwm", json!(self.pwm)),
        ] {
            map.insert(key.into(), value);
        }
        if let Some(reads) = self.automatic_reads {
            map.insert("automatic_reads".into(), json!(reads));
        }
        map
    }
}

/// The fan of one process. Everything that reads or writes it holds one lock file, whichever process it is.
pub struct Ec {
    attributes: Box<dyn Attributes>,
    lock: File,
}

impl Ec {
    pub fn new(attributes: Box<dyn Attributes>, lock: File) -> Self {
        Self { attributes, lock }
    }

    /// Alone with the fan (0.3 s to get there).
    pub fn transaction<T>(
        &mut self,
        work: impl FnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let began = Instant::now();
        loop {
            match self.lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::Error(error)) => return Err(error.into()),
                Err(TryLockError::WouldBlock) if began.elapsed() >= Duration::from_millis(300) => {
                    let text = "Fan transaction ownership timeout.";
                    return Err(Error::new(TIMED_OUT, text));
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(2)),
            }
        }
        let result = work(self);
        self.lock.unlock()?;
        result
    }

    fn read(&mut self, name: &str) -> Result<i64, Error> {
        let value = self.attributes.read(name).ok();
        let value = value.and_then(|text| text.parse().ok());
        value.ok_or_else(|| retry(format!("Fan {name} read failed.")))
    }

    pub fn status(&mut self) -> Result<Status, Error> {
        let (mode, pwm) = (self.read(ENABLE)?, self.read(DUTY));
        // measured on the console: once it is warm, `pwm1` fails with EIO while the firmware drives the fan
        let pwm = match mode {
            AUTOMATIC => pwm.ok(),
            _ => Some(pwm?),
        };
        let rpm = self.read(TACH)?;
        if !(0..=10000).contains(&rpm) || pwm.is_some_and(|pwm| !(0..=255).contains(&pwm)) {
            return Err(fault("Implausible fan telemetry."));
        }
        let drive = match (mode, pwm) {
            (AUTOMATIC, _) => Drive::Automatic,
            (MANUAL, Some(pwm)) => Drive::Manual(pct_for(pwm)),
            _ => Drive::Other(mode),
        };
        Ok(Status {
            rpm,
            drive,
            mode,
            pwm,
            automatic_reads: None,
        })
    }

    /// Before the first write: two readings have to agree on who drives the fan.
    pub fn plausible(&mut self) -> Result<Status, Error> {
        let (first, second) = (self.status()?, self.status()?);
        match first.mode == second.mode {
            true => Ok(second),
            false => Err(fault(
                "Fan mode readings are unstable; Fan Control stays on automatic.",
            )),
        }
    }

    /// Set a speed (0: a real stop). `stopped` is asked right before the first write.
    pub fn set_target(&mut self, pct: i64, stopped: &dyn Fn() -> bool) -> Result<(), Error> {
        if !valid_pct(pct) {
            let text = "Use stop or a supported fan duty.";
            return Err(Error::new(dk::INVALID, text));
        }
        let manual = self.read(ENABLE)? == MANUAL;
        if stopped() {
            return Err(fault("Fan lease already withdrawn."));
        }
        if !manual {
            self.attributes.write(ENABLE, MANUAL)?;
        }
        self.attributes.write(DUTY, pwm_for(pct))?;
        match self.status()?.drive.is(Some(pct)) {
            true => Ok(()),
            false => Err(fault("Fan target readback failed.")),
        }
    }

    /// Give the fan back to the firmware, whoever set it.
    pub fn release(&mut self) -> Result<(), Error> {
        // a mode that cannot be read is written too
        if self.read(ENABLE) != Ok(AUTOMATIC) {
            self.attributes.write(ENABLE, AUTOMATIC)?;
        }
        match self.read(ENABLE)? {
            AUTOMATIC => Ok(()),
            _ => Err(fault("Firmware automatic release not confirmed.")),
        }
    }
}
