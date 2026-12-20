// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The speaker calibration the amplifiers' driver reads at boot: the EFI variable `CirrusSmartAmpCalibrationData`.
//!
//! Layout (little-endian): the attributes efivarfs puts first (u32), the size of the rest (u32), the number of
//! amplifiers (u32), then for each its id (u64), a FILETIME (u64), the room's temperature (i8), a status (u8) and the
//! measured resistance (u16).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dk::Error;

use super::mixer::run;
use crate::backups;
use crate::core::{Op, Root};
use crate::diag::shown;

const VARIABLE: &str =
    "sys/firmware/efi/efivars/CirrusSmartAmpCalibrationData-02f9af02-7734-4233-b43d-93fe5aa35db3";
/// The kind of backup the old value is kept as.
pub const BACKUPS: &str = "audio-calibration";
const ATTRIBUTES: u32 = 7;
const HEADER: usize = 4 + 8;
const RECORD: usize = 20;
const SIZE: usize = HEADER + 2 * RECORD;
/// The resistances that can be a speaker of this console.
const SAFE: std::ops::RangeInclusive<u32> = 4096..=32767;
/// °C: what the measurement is told and the variable says.
pub const AMBIENT: i8 = 23;
/// From 1601, where a FILETIME starts, to 1970, in its units of 100 ns.
const FILETIME_1970: u64 = 116_444_736_000_000_000;
const MISMATCH: &str = "the EFI readback does not match";

/// What the variable says of one amplifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// Which amplifier.
    pub target: u64,
    /// When it was measured.
    pub time: u64,
    /// At which temperature.
    pub ambient: i8,
    /// Its resistance.
    pub resistance: u16,
}

/// The records, left and right; anything unexpected is refused, so nothing unknown is ever rewritten.
pub fn decode(blob: &[u8]) -> Result<[Record; 2], Error> {
    if blob.len() != SIZE {
        let size = blob.len();
        return Err(Error::refusal(format!(
            "unexpected audio calibration EFI size: {size}"
        )));
    }
    let word = |at: usize| u32::from_le_bytes(blob[at..at + 4].try_into().expect("4 bytes"));
    if (word(0), word(4), word(8)) != (ATTRIBUTES, (SIZE - 4) as u32, 2) {
        return Err(Error::refusal("unexpected audio calibration EFI header"));
    }
    let record = |index: usize| {
        let at = &blob[HEADER + index * RECORD..][..RECORD];
        let long = |at: &[u8]| u64::from_le_bytes(at.try_into().expect("8 bytes"));
        let record = Record {
            target: long(&at[..8]),
            time: long(&at[8..16]),
            ambient: at[16] as i8,
            resistance: u16::from_le_bytes([at[18], at[19]]),
        };
        match record.target != 0 && record.time != 0 && at[17] == 1 && record.resistance != 0 {
            true => Ok(record),
            false => Err(Error::refusal(format!(
                "invalid audio calibration EFI record {index}"
            ))),
        }
    };
    Ok([record(0)?, record(1)?])
}

/// `original` with the new resistances, measured at `time` (a FILETIME) and [`AMBIENT`]. Nothing else changes.
pub fn build(original: &[u8], resistances: [u32; 2], time: u64) -> Result<Vec<u8>, Error> {
    let before = decode(original)?;
    if resistances.iter().any(|value| !SAFE.contains(value)) {
        return Err(Error::refusal(
            "measured speaker resistance is outside the safe range",
        ));
    }
    let mut blob = original.to_vec();
    for (index, resistance) in resistances.into_iter().enumerate() {
        let record = &mut blob[HEADER + index * RECORD..][..RECORD];
        record[8..16].copy_from_slice(&time.to_le_bytes());
        record[16] = AMBIENT as u8;
        record[18..].copy_from_slice(&(resistance as u16).to_le_bytes()); // fits: checked above
    }
    match decode(&blob)?.map(|record| record.target) == before.map(|record| record.target) {
        true => Ok(blob),
        false => Err(Error::refusal(
            "audio calibration target IDs changed unexpectedly",
        )),
    }
}

/// Whether a speaker can have changed this much since it was last measured.
pub fn plausible(new: u32, old: u16) -> bool {
    let quarter = (f64::from(old) * 0.25).round_ties_even() as u32;
    new.abs_diff(old.into()) <= quarter.max(2048)
}

/// A moment as a FILETIME.
pub fn filetime(since_1970: Duration) -> u64 {
    (since_1970.as_nanos() / 100) as u64 + FILETIME_1970
}

/// Where the variable is, when there is one.
pub fn variable(root: &Root) -> Option<PathBuf> {
    Some(root.path(VARIABLE)).filter(|path| path.is_file())
}

/// Keep `original` in the plugin's backups (in a thread). `time`: `2026-12-20 11:22:33`.
pub fn back_up(op: &Op, original: &[u8], time: &str) -> Result<(), Error> {
    let time = time.replace(['-', ':'], "").replace(' ', "-");
    let digest = &dk::fs::sha256(original)[..12];
    let name = format!("CirrusSmartAmpCalibrationData-{time}-{digest}.bin");
    let path = backups::folder(&op.env.root, BACKUPS)?.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path)?;
    file.write_all(original)?;
    file.sync_all()?;
    match std::fs::read(&path)? == original {
        true => Ok(()),
        false => Err(Error::refusal(
            "audio calibration backup verification failed",
        )),
    }
}

/// Write the variable. `Ok(Some(_))`: it is written, but could not be protected again.
pub async fn write(
    op: &Op,
    path: &Path,
    candidate: Vec<u8>,
    original: Vec<u8>,
) -> Result<Option<String>, Error> {
    op.require("audio recalibration")?;
    let name = path.to_string_lossy();
    let lock = async || {
        let argv = ["/usr/bin/chattr", "+i", &*name];
        run(op, &argv, 10, "could not relock audio calibration EFI").await
    };
    let argv = ["/usr/bin/chattr", "-i", &*name];
    if let Err(error) = run(op, &argv, 10, "could not unlock audio calibration EFI").await {
        let _ = lock().await; // one that took too long may have unlocked it
        return Err(error);
    }
    let file = path.to_owned();
    let stored = op.blocking(move |_| {
        let write = |blob: &[u8]| {
            // efivarfs takes each write(2) as the whole variable and has no fsync
            let mut variable = std::fs::OpenOptions::new().write(true).open(&file)?;
            match variable.write(blob)? == blob.len() {
                true => Ok(()),
                false => Err(Error::refusal("the EFI write was cut short")),
            }
        };
        store(write, || Ok(std::fs::read(&file)?), &candidate, &original)
    });
    let stored = stored.await;
    match (stored, lock().await) {
        (Ok(()), Ok(_)) => Ok(None),
        (Ok(()), Err(error)) => Ok(Some(shown(&error))),
        (Err(error), Ok(_)) => Err(error),
        (Err(error), Err(lock)) => {
            let text = format!("{}; {}", shown(&error), shown(&lock));
            Err(Error::refusal(text))
        }
    }
}

/// Write and confirm `candidate`; after an error `original` is back, or the text says that it is not.
fn store(
    write: impl Fn(&[u8]) -> Result<(), Error>,
    read: impl Fn() -> Result<Vec<u8>, Error>,
    candidate: &[u8],
    original: &[u8],
) -> Result<(), Error> {
    let set = |blob: &[u8]| {
        write(blob)?;
        match read()? == blob {
            true => Ok(()),
            false => Err(Error::refusal(MISMATCH)),
        }
    };
    let Err(error) = set(candidate) else {
        return Ok(());
    };
    let mut text = format!("could not save audio calibration: {}", shown(&error));
    if !read().is_ok_and(|now| now == original)
        && let Err(back) = set(original)
    {
        let back = shown(&back);
        text += &format!(
            "; audio calibration recovery failed: {back}. The previous calibration is in the plugin's backups"
        );
    }
    Err(Error::refusal(text))
}

#[cfg(test)]
pub mod tests {
    use std::cell::{Cell, RefCell};

    use dk::{Value, json};
    use proptest::prelude::*;

    use super::*;
    use crate::core::testing::random::{cases, damage};
    use crate::core::testing::{vectors, vectors_of};

    fn bytes(hex: &Value) -> Vec<u8> {
        let hex = hex.as_str().unwrap();
        let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
        (0..hex.len()).step_by(2).map(byte).collect()
    }

    /// A good variable: 11952 and 11531.
    pub fn sample() -> Vec<u8> {
        bytes(&vectors_of("audio", "sample"))
    }

    /// As 1.5.0 raised it.
    fn raised(error: &Error) -> String {
        format!("RuntimeError: {}", error.message())
    }

    #[test]
    fn the_variable_is_read_as_in_1_5_0() {
        for case in vectors("audio", "decode") {
            match decode(&bytes(&case["in"][0])) {
                Ok(records) => {
                    let plain = |r: Record| json!([r.target, r.time, r.ambient, 1, r.resistance]);
                    assert_eq!(json!(records.map(plain)), case["out"], "{case}");
                }
                Err(error) => assert_eq!(raised(&error), case["error"], "{case}"),
            }
        }
    }

    #[test]
    fn the_variable_is_built_byte_for_byte_as_in_1_5_0() {
        let time = vectors_of("audio", "time_ns").as_u64().unwrap();
        let time = filetime(Duration::from_nanos(time));
        for case in vectors("audio", "build") {
            let value = |at: usize| case["in"][1][at].as_u64().unwrap() as u32;
            match build(&bytes(&case["in"][0]), [value(0), value(1)], time) {
                Ok(blob) => assert_eq!(dk::fs::hex(&blob), case["out"], "{case}"),
                Err(error) => assert_eq!(raised(&error), case["error"], "{case}"),
            }
        }
    }

    #[test]
    fn an_implausible_change_is_the_one_of_1_5_0() {
        for case in vectors("audio", "plausible") {
            let value = |at: usize| case["in"][at].as_u64().unwrap();
            let plausible = plausible(value(0) as u32, value(1) as u16);
            assert_eq!(plausible, case["out"], "{case}");
        }
    }

    proptest! {
        #![proptest_config(cases(256))]

        #[test]
        fn a_damaged_variable_never_panics_and_what_is_built_is_good(
            damage in damage(), left in any::<u32>(), right in 4000..33000u32, time in 1..u64::MAX
        ) {
            let blob = damage.of(&sample());
            let Ok(before) = decode(&blob) else {
                prop_assert!(build(&blob, [right, right], time).is_err());
                return Ok(());
            };
            for values in [[left, right], [right, 10000]] {
                let Ok(built) = build(&blob, values, time) else { continue };
                let after = decode(&built).unwrap();
                for at in 0..2 {
                    prop_assert_eq!(after[at].target, before[at].target);
                    prop_assert_eq!(u32::from(after[at].resistance), values[at]);
                    prop_assert!(SAFE.contains(&values[at]));
                }
            }
        }
    }

    /// What `store` says, the variable and the number of writes when the writes with these numbers fail; `spoils`:
    /// without saying so, and the variable is damaged.
    fn stored(failing: &[usize], spoils: bool) -> (String, Vec<u8>, usize) {
        let (now, count) = (RefCell::new(b"old".to_vec()), Cell::new(0));
        let write = |blob: &[u8]| {
            count.set(count.get() + 1);
            match (failing.contains(&count.get()), spoils) {
                (true, false) => return Err(Error::os(Some(5), "/sys/firmware/efi")),
                (true, true) => now.borrow_mut().clear(),
                (false, _) => *now.borrow_mut() = blob.to_vec(),
            }
            Ok(())
        };
        let result = store(write, || Ok(now.borrow().clone()), b"new", b"old");
        let text = result.err().map(|error| error.message().to_owned());
        (text.unwrap_or_default(), now.take(), count.get())
    }

    #[test]
    fn a_failed_write_puts_the_old_variable_back_or_says_that_it_could_not() {
        assert_eq!(stored(&[], false), (String::new(), b"new".to_vec(), 1));
        let text = "could not save audio calibration: Input/output error";
        assert_eq!(stored(&[1], false), (text.into(), b"old".to_vec(), 1));
        let text = format!("could not save audio calibration: {MISMATCH}");
        assert_eq!(stored(&[1], true), (text, b"old".to_vec(), 2));
        let (text, ..) = stored(&[1, 2], true);
        assert!(text.contains("recovery failed"), "{text}");
        assert!(text.contains("in the plugin's backups"), "{text}");
    }
}
