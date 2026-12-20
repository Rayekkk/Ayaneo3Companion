// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The EDID copy gamescope publishes for games, whose HDR peak the console's firmware states wrongly: where that byte
//! is, and writing it.

use std::io::{Read, Seek, SeekFrom, Write};

use dk::Error;

/// What AYANEO gives as the console's peak.
pub const TARGET_NITS: i64 = 800;
/// The same as CTA-861 writes it: 50 * 2^(code / 32).
const TARGET_CODE: u8 = 128;
const BLOCK: usize = 128;
const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
/// Vendor `AYA`, product 0x0113.
const PANEL: [u8; 4] = [0x07, 0x21, 0x13, 0x01];
const MAX_BYTES: u64 = 32 * 1024;

/// Whether an EDID with an extension can have this many bytes.
pub fn plausible(bytes: u64) -> bool {
    (2 * BLOCK as u64..=MAX_BYTES).contains(&bytes) && bytes.is_multiple_of(BLOCK as u64)
}

/// Where the peak (MaxCLL) of the CTA HDR static metadata is; `None` without one or when the blocks do not add up.
fn peak_at(data: &[u8]) -> Option<usize> {
    let (blocks, rest) = data.as_chunks::<BLOCK>();
    if blocks.len() < 2 || !rest.is_empty() {
        return None;
    }
    for (index, block) in blocks.iter().enumerate().skip(1) {
        if block[0] != 0x02 {
            continue;
        }
        // 0: no detailed timings, so the data blocks may go on to the checksum
        let end = match block[2] {
            0 => BLOCK - 1,
            end => usize::from(end),
        };
        if !(4..BLOCK).contains(&end) {
            return None;
        }
        let mut at = 4;
        while at < end {
            let (tag, length) = (block[at] >> 5, usize::from(block[at] & 0x1F));
            let next = at + 1 + length;
            if next > end {
                return None;
            }
            if tag == 7 && length >= 4 && block[at + 1] == 6 {
                return Some(index * BLOCK + at + 4);
            }
            at = next;
        }
    }
    None
}

/// This panel's EDID with the peak set to [`TARGET_NITS`]; `None` for another display or one that states none.
pub fn patched(data: &[u8]) -> Option<Vec<u8>> {
    if !data.starts_with(&HEADER) || data.get(8..12) != Some(&PANEL) {
        return None;
    }
    let at = peak_at(data)?;
    let mut result = data.to_vec();
    result[at] = TARGET_CODE;
    let block = &mut result[at - at % BLOCK..][..BLOCK];
    let sum = block[..BLOCK - 1]
        .iter()
        .fold(0u8, |sum, b| sum.wrapping_add(*b));
    block[BLOCK - 1] = sum.wrapping_neg();
    Some(result)
}

/// The peak games read, 0 when none is stated.
pub fn nits(data: &[u8]) -> i64 {
    match peak_at(data).map(|at| data[at]) {
        None | Some(0) => 0,
        Some(code) => (50.0 * 2f64.powf(f64::from(code) / 32.0)).round() as i64,
    }
}

/// Write `after`, of the same length, over `before` and read it back; when that fails `before` returns.
///
/// In place, not by a new file over the old name: gamescope may publish the EDID of another display between our read
/// and our write, and a rename would put the old one over it. The open file is then one nobody reads any more. One
/// short write of the same length leaves a reader no half-written file to see, and as gamescope makes the file anew
/// in each session nothing has to last through a power cut.
pub fn rewrite(
    file: &mut (impl Read + Write + Seek),
    before: &[u8],
    after: &[u8],
) -> Result<(), Error> {
    let mut put = |data: &[u8]| -> std::io::Result<()> {
        file.seek(SeekFrom::Start(0))?;
        file.write_all(data)?;
        file.seek(SeekFrom::Start(0))?;
        let mut written = vec![0; data.len()];
        file.read_exact(&mut written)?;
        match written == data {
            true => Ok(()),
            false => Err(std::io::Error::other("the EDID did not take the change")),
        }
    };
    let Err(error) = put(after) else {
        return Ok(());
    };
    let error = Error::from(error);
    match put(before) {
        Ok(()) => Err(error),
        Err(back) => Err(Error::new(
            "EdidRecoveryFailed",
            format!(
                "{}; the EDID could not be put back: {}",
                crate::diag::shown(&error),
                crate::diag::shown(&back.into())
            ),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::LazyLock;

    use dk::Value;
    use proptest::prelude::*;

    use super::*;
    use crate::core::testing::random::{cases, damage};
    use crate::core::testing::vectors;

    fn bytes(hex: &Value) -> Vec<u8> {
        let hex = hex.as_str().unwrap();
        let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
        (0..hex.len()).step_by(2).map(byte).collect()
    }

    #[test]
    fn the_peak_is_found_and_set_as_in_1_5_0() {
        let (mut set, mut refused) = (0, 0);
        for case in vectors("display", "patch_ayaneo_edid") {
            let result = patched(&bytes(&case["in"][0]));
            match &result {
                Some(_) => set += 1,
                None => refused += 1,
            }
            let expected = (!case["out"].is_null()).then(|| bytes(&case["out"]));
            assert_eq!(result, expected, "{}", case["in"]);
        }
        assert!(set >= 5 && refused >= 8, "{set} {refused}");
        for case in vectors("display", "nits") {
            assert_eq!(nits(&bytes(&case["in"][0])), case["out"], "{}", case["in"]);
        }
    }

    #[test]
    fn only_whole_bounded_edids_are_plausible() {
        for (size, expected) in [
            (0, false),
            (128, false),
            (256, true),
            (257, false),
            (384, true),
            (32768, true),
            (32896, false),
        ] {
            assert_eq!(plausible(size), expected, "{size}");
        }
    }

    /// Takes `good` bytes of writes, then fails `failures` times.
    struct Faulty {
        file: Cursor<Vec<u8>>,
        good: usize,
        failures: usize,
    }

    impl Read for Faulty {
        fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
            self.file.read(data)
        }
    }
    impl Seek for Faulty {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.file.seek(to)
        }
    }
    impl Write for Faulty {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if self.failures == 0 {
                return self.file.write(data);
            }
            if self.good == 0 {
                self.failures -= 1;
                return Err(std::io::Error::other("interrupted write"));
            }
            let written = self.file.write(&data[..data.len().min(self.good)])?;
            self.good -= written;
            Ok(written)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_write_cut_short_is_taken_back() {
        let (before, after) = (vec![1; 256], vec![2; 256]);
        let mut file = Faulty {
            file: Cursor::new(before.clone()),
            good: 8,
            failures: 1,
        };
        let error = rewrite(&mut file, &before, &after).unwrap_err();
        assert_eq!(error.message(), "interrupted write");
        assert_eq!(*file.file.get_ref(), before);
        file.failures = 2;
        let error = rewrite(&mut file, &before, &after).unwrap_err();
        assert_eq!(error.name(), "EdidRecoveryFailed");
        rewrite(&mut file, &before, &after).unwrap();
        assert_eq!(*file.file.get_ref(), after);
    }

    static KNOWN: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
        let all = vectors("display", "patch_ayaneo_edid");
        all.iter().map(|case| bytes(&case["in"][0])).collect()
    });

    proptest! {
        #![proptest_config(cases(2000))]

        #[test]
        fn a_damaged_edid_changes_in_the_peak_and_the_checksum_at_most(
            which in any::<prop::sample::Index>(), damage in damage(),
        ) {
            let data = damage.of(which.get(&KNOWN));
            prop_assert!(nits(&data) >= 0);
            if let Some(result) = patched(&data) {
                prop_assert_eq!(nits(&result), TARGET_NITS);
                prop_assert_eq!(result.len(), data.len());
                let changed = result.iter().zip(&data).filter(|(a, b)| a != b).count();
                prop_assert!(changed <= 2);
                prop_assert_eq!(patched(&result), Some(result));
            }
        }

        #[test]
        fn any_bytes_are_read_without_a_panic(data in prop::collection::vec(any::<u8>(), 0..600)) {
            nits(&data);
            patched(&data);
        }
    }
}
