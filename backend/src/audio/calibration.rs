// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Measuring the speakers: the amplifiers run Cirrus' calibration firmware for a few seconds while silence plays, and
//! the resistances they find go into the EFI variable ([`super::efi`]).
//!
//! That firmware does not protect the speakers, so whatever happens the other one is loaded again.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dk::Error;
use dk::process::Options;
use tokio::time::Instant;

use super::efi::{self, AMBIENT};
use super::mixer::{Amplifiers, Playback, Profile, known_card, protected, quietly, run};
use super::tuning::{PROGRAM, alias, ours, put};
use crate::core::{Op, Root};

const URL: &str = "https://raw.githubusercontent.com/hhd-dev/hwfirm/master/cirrus/cs35l41-dsp1-spk-cali-1f660105-spkid1.bin";
/// The one file of that address that is used.
pub const SHA256: &str = "966262929355aeaf01e0a4c193d3be1e23443a59438b71e3d8daefe2fc6d4f59";
pub const NAME: &str = "cs35l41-dsp1-spk-cali-1f660105-spkid1";
const I2C: &str = "/usr/bin/i2ctransfer";
const APLAY: &str = "/usr/bin/aplay";
pub const DEVICES: &str = "sys/bus/i2c/devices";
pub const DEVICE: &str = "i2c-CSC3551:00-cs35l41-hda.";
/// Left and right on their I2C bus.
const ADDRESSES: [&str; 2] = ["0x40", "0x41"];

// registers of the calibration firmware
const RESISTANCE: u32 = 0x0280_0268;
const TEMPERATURE: u32 = 0x0280_026C;
const STATUS: u32 = 0x0280_0270;
const CHECKSUM: u32 = 0x0280_0274;

/// How a calibration ended.
pub struct Outcome {
    /// The resistances that are saved now.
    pub saved: Result<[u32; 2], Error>,
    /// What did not work after that.
    pub warnings: Vec<String>,
    /// The amplifiers are left with the firmware that does not protect the speakers.
    pub unprotected: bool,
}

/// Measure both speakers and save the result, with a copy of the old one. `time`: local, `2026-12-20 11:22:33`.
/// `sha256`: [`SHA256`].
pub async fn calibrate(op: &Op, time: &str, sha256: &'static str) -> Outcome {
    let mut warnings = vec![];
    let mut unprotected = false;
    let saved = async {
        let (variable, original) = prepare(op, time, sha256).await?;
        let card = known_card(op).await?;
        let work = async {
            let amplifiers = Amplifiers::new(op, card, Playback::Suspends);
            let (power, awake) = op.blocking(|op| Ok(keep_awake(op))).await?;
            let saved = async {
                awake?;
                amplifiers.load(Profile::Calibration).await?;
                let measured = measure(op, card).await?;
                let candidate = candidate(&original, measured)?;
                op.check()?;
                let warning = efi::write(op, &variable, candidate, original.clone()).await?;
                warnings.extend(warning);
                Ok(measured)
            };
            // a bug too: the speakers are not left without their protection
            let saved = dk::caught_async(saved).await;
            if amplifiers.touched.get()
                && let Err(error) = protect(&amplifiers).await
            {
                let event = op.event("calibration_firmware_left").failure();
                event.error(&error).log();
                unprotected = true;
            }
            restore_power(op, power).await;
            saved
        };
        let (saved, sound) = quietly(op, card, Playback::Suspends, work).await;
        warnings.extend(sound);
        saved
    };
    let saved = saved.await;
    Outcome {
        saved,
        warnings,
        unprotected,
    }
}

/// The variable with what was measured, when that can be these speakers.
fn candidate(original: &[u8], measured: [u32; 2]) -> Result<Vec<u8>, Error> {
    let before = efi::decode(original)?.map(|record| record.resistance);
    let mut pairs = measured.into_iter().zip(before);
    if !pairs.all(|(new, old)| efi::plausible(new, old)) {
        let text = "measured speaker resistance changed by an unsafe amount";
        return Err(Error::refusal(text));
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    efi::build(original, measured, efi::filetime(now.unwrap_or_default()))
}

/// Everything that can fail before the sound stops: where the variable is, and what it holds (kept in the backups).
async fn prepare(op: &Op, time: &str, sha256: &'static str) -> Result<(PathBuf, Vec<u8>), Error> {
    op.require("audio recalibration")?;
    let found = op.blocking(move |op| {
        let root = &op.env.root;
        if ![I2C, APLAY].iter().all(|tool| root.path(tool).is_file()) {
            let text = "SteamOS audio calibration tools are unavailable";
            return Err(Error::refusal(text));
        }
        bus(root)?;
        let none = "AYANEO speaker calibration EFI variable was not found";
        let variable = efi::variable(root).ok_or_else(|| Error::refusal(none))?;
        if !alias(root, NAME, PROGRAM)? {
            let text = "SteamOS AYANEO calibration firmware is missing";
            return Err(Error::refusal(text));
        }
        let data = std::fs::read(ours(root, &format!("{NAME}.bin")));
        let good = data.is_ok_and(|data| dk::fs::sha256(&data) == sha256);
        Ok((variable, good))
    });
    let (variable, good) = found.await?;
    if !good {
        let data = download(op, sha256).await?;
        op.blocking(move |op| put(&op.env.root, &format!("{NAME}.bin"), &data))
            .await?;
    }
    let time = time.to_owned();
    let kept = op.blocking(move |op| {
        let original = std::fs::read(&variable)?;
        efi::decode(&original)?;
        efi::back_up(op, &original, &time)?;
        Ok((variable, original))
    });
    kept.await
}

async fn download(op: &Op, sha256: &str) -> Result<Vec<u8>, Error> {
    let options = dk::net::Options {
        limit: 64 * 1024,
        deadline: Duration::from_secs(60),
        ..dk::net::Options::hosts(&["raw.githubusercontent.com"])
    };
    let got = tokio::select! {
        got = dk::net::get(URL, Some(sha256), &options) => got,
        Err(stopped) = op.sleep(Duration::from_secs(90)) => return Err(stopped),
    };
    got.map_err(|error| {
        Error::refusal(match error.kind {
            "TooLarge" => "audio calibration file is unexpectedly large".to_owned(),
            "Mismatch" => "audio calibration file checksum mismatch".to_owned(),
            _ => format!("audio calibration download failed: {error}"),
        })
    })
}

/// Back to the firmware that protects the speakers, confirmed; a few times, because without it they can be damaged.
async fn protect(amplifiers: &Amplifiers<'_>) -> Result<(), Error> {
    let mut tries = 3;
    loop {
        tries -= 1;
        let loaded = amplifiers.load(Profile::Protection).await;
        // also after an error: the driver refuses a load while sound plays, and they may never have lost it
        if protected(amplifiers.op, amplifiers.card).await {
            return Ok(());
        }
        let none = || Error::refusal("the audio DSPs did not take their firmware");
        let error = loaded.err().unwrap_or_else(none);
        if tries == 0 {
            return Err(error);
        }
        let _ = amplifiers.op.sleep(Duration::from_secs(1)).await;
    }
}

/// The amplifiers' devices.
fn devices(root: &Root) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(root.path(DEVICES)).into_iter().flatten();
    let ours = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with(DEVICE);
    let devices = entries.flatten().filter(|entry| ours(&entry.file_name()));
    devices.map(|entry| entry.path()).collect()
}

/// The amplifiers' I2C bus. Its number depends on the order drivers start in, and `i2ctransfer -f` goes past the driver,
/// so a guess could write into another device.
fn bus(root: &Root) -> Result<String, Error> {
    let parent = |device: PathBuf| {
        let device = std::fs::canonicalize(device).ok()?;
        Some(device.parent()?.file_name()?.to_string_lossy().into_owned())
    };
    let buses: BTreeSet<Option<String>> = devices(root).into_iter().map(parent).collect();
    let number = match Vec::from_iter(buses).as_slice() {
        [Some(bus)] => bus.strip_prefix("i2c-").map(str::to_owned),
        _ => None,
    };
    let digits = |bus: &String| !bus.is_empty() && bus.bytes().all(|b| b.is_ascii_digit());
    let none = "AYANEO speaker amplifiers not found on one I2C bus";
    number.filter(digits).ok_or_else(|| Error::refusal(none))
}

/// The power setting of each amplifier before it was changed.
type Power = Vec<(PathBuf, String)>;

/// Keep the amplifiers from sleeping while they are measured (in a thread): what to put back, and whether it worked.
fn keep_awake(op: &Op) -> (Power, Result<(), Error>) {
    let mut before = vec![];
    let controls = devices(&op.env.root).into_iter();
    let mut controls = controls.map(|device| device.join("power/control"));
    let result = controls.try_for_each(|control| {
        if control.exists() {
            op.require("audio recalibration")?;
            let was = std::fs::read_to_string(&control)?;
            before.push((control.clone(), was.trim().to_owned()));
            std::fs::write(control, "on")?;
        }
        Ok(())
    });
    (before, result)
}

async fn restore_power(op: &Op, before: Power) {
    let restore = op.blocking(|_| {
        let mut before = before.into_iter();
        Ok(before.try_for_each(|(control, was)| std::fs::write(control, was))?)
    });
    let _ = restore.await; // it is in the log, and only costs a little power
}

/// `0x02800268` as the four bytes of a transfer.
fn bytes(value: u32) -> [String; 4] {
    value.to_be_bytes().map(|byte| format!("0x{byte:02x}"))
}

/// The register in what `i2ctransfer ... r4` prints: exactly four bytes.
fn register(text: &str) -> Option<u32> {
    let hex = |word: &str| {
        let digits = word.strip_prefix("0x").or(word.strip_prefix("0X"))?;
        u32::from_str_radix(digits, 16).ok()
    };
    let values: Vec<u32> = text.split_whitespace().filter_map(hex).collect();
    let values: [u32; 4] = values.try_into().ok()?;
    let add = |sum: u32, byte: u32| Some(sum << 8 | u32::from(u8::try_from(byte).ok()?));
    values.into_iter().try_fold(0, add)
}

/// The amplifiers' registers.
struct Registers<'a> {
    op: &'a Op,
    bus: String,
}

impl Registers<'_> {
    async fn read(&self, address: &str, at: u32) -> Result<u32, Error> {
        let [a, b, c, d] = &bytes(at);
        let target = format!("w4@{address}");
        let argv = [I2C, "-f", "-y", &self.bus, &target, a, b, c, d, "r4"];
        let text = run(self.op, &argv, 5, "could not read a speaker amplifier").await?;
        register(&text).ok_or_else(|| Error::refusal("a speaker amplifier gave an invalid answer"))
    }

    async fn write(&self, address: &str, at: u32, value: u32) -> Result<(), Error> {
        self.op.require("audio recalibration")?;
        let target = format!("w8@{address}");
        let data = [bytes(at), bytes(value)].concat();
        let mut argv = vec![I2C, "-f", "-y", &self.bus, &target];
        argv.extend(data.iter().map(String::as_str));
        let written = run(self.op, &argv, 5, "could not write a speaker amplifier");
        written.await.map(drop)
    }

    /// The amplifier's resistance once it has found it.
    async fn result(&self, address: &str) -> Result<Option<u32>, Error> {
        let resistance = self.read(address, RESISTANCE).await?;
        let status = self.read(address, STATUS).await?;
        let checksum = self.read(address, CHECKSUM).await?;
        let found = resistance > 0 && status == 1 && resistance.checked_add(1) == Some(checksum);
        Ok(found.then_some(resistance))
    }
}

/// Play silence until both amplifiers have a result.
async fn measure(op: &Op, card: u32) -> Result<[u32; 2], Error> {
    let bus = op.blocking(|op| bus(&op.env.root)).await?;
    let registers = Registers { op, bus };
    for address in ADDRESSES {
        let ambient = AMBIENT.unsigned_abs().into();
        registers.write(address, RESISTANCE, 0).await?;
        registers.write(address, TEMPERATURE, ambient).await?;
        registers.write(address, STATUS, 0).await?;
        registers.write(address, CHECKSUM, 0).await?;
    }
    op.check()?;
    let device = format!("hw:{card},0");
    #[rustfmt::skip]
    let argv = [APLAY, "-q", "-D", &device, "-f", "S16_LE", "-c", "2", "-r", "48000", "/dev/zero"];
    let started = Instant::now();
    let player = op.env.programs.start(&argv);
    let mut player =
        player.map_err(|_| Error::refusal("audio calibration playback did not start"))?;
    let measured = async {
        while started.elapsed() < Duration::from_secs(4) {
            let left = registers.result(ADDRESSES[0]).await?;
            let right = registers.result(ADDRESSES[1]).await?;
            if let (Some(left), Some(right)) = (left, right) {
                // the firmware gets its whole measuring time
                let rest = Duration::from_millis(3200).saturating_sub(started.elapsed());
                op.sleep(rest).await?;
                return Ok([left, right]);
            }
            if player.ended() {
                let text = "audio calibration playback stopped unexpectedly";
                return Err(Error::refusal(text));
            }
            op.sleep(Duration::from_millis(100)).await?;
        }
        let text = "speaker calibration did not complete on both channels";
        Err(Error::refusal(text))
    };
    let measured = measured.await;
    player.stop().await;
    measured
}

/// The local time, `2026-12-20 11:22:33`; UTC when the system does not say.
pub async fn local_time(op: &Op) -> String {
    let argv = ["/usr/bin/date", "+%Y-%m-%d %H:%M:%S"];
    let limit = Duration::from_secs(5);
    let answer = op.env.programs.run(&argv, limit, Options::default()).await;
    let text = answer.map(|output| output.stdout_text().trim().to_owned());
    let good = |text: &String| {
        let like = |(c, like): (u8, u8)| match like {
            b'0' => c.is_ascii_digit(),
            _ => c == like,
        };
        text.len() == 19 && text.bytes().zip(*b"0000-00-00 00:00:00").all(like)
    };
    let utc = || dk::time::now_iso().replace('T', " ").replace('Z', "");
    text.ok().filter(good).unwrap_or_else(utc)
}

#[cfg(test)]
mod tests {
    use dk::json;
    use proptest::prelude::*;

    use super::*;
    use crate::core::testing::random::cases;
    use crate::core::testing::{vectors, vectors_of};

    #[test]
    fn a_register_is_read_and_addressed_as_in_1_5_0() {
        for case in vectors("audio", "register_value") {
            let read = register(case["in"][0].as_str().unwrap());
            assert_eq!(read.map(u64::from), case["out"].as_u64(), "{case}");
        }
        let known = vectors_of("audio", "registers");
        for (name, at) in [
            ("cal_r", RESISTANCE),
            ("ambient", TEMPERATURE),
            ("status", STATUS),
            ("checksum", CHECKSUM),
        ] {
            assert_eq!(json!(bytes(at)), known[name], "{name}");
        }
        assert_eq!(vectors_of("audio", "addresses"), json!(ADDRESSES));
        assert_eq!(vectors_of("audio", "coefficients"), json!([URL, SHA256]));
    }

    proptest! {
        #![proptest_config(cases(256))]

        #[test]
        fn any_answer_is_read_without_a_panic(text in ".{0,60}", value in any::<u32>()) {
            let _ = register(&text);
            prop_assert_eq!(register(&bytes(value).join(" ")), Some(value));
            prop_assert_eq!(register(&bytes(value)[..3].join(" ")), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_bus_is_the_one_both_amplifiers_are_on_and_never_a_guess() {
        use crate::core::testing::Scratch;
        let on = |buses: &[&str]| {
            let root = Scratch::new();
            std::fs::create_dir_all(root.0.join(DEVICES)).unwrap();
            for (n, bus) in buses.iter().enumerate() {
                let device = format!("sys/devices/platform/AMDI0010:01/{bus}/amp{n}");
                root.write(&format!("{device}/power/control"), "auto\n");
                let link = root.0.join(DEVICES).join(format!("{DEVICE}{n}"));
                std::os::unix::fs::symlink(root.0.join(device), link).unwrap();
            }
            bus(&root.root())
        };
        assert_eq!(on(&["i2c-1", "i2c-1"]).unwrap(), "1");
        assert_eq!(on(&["i2c-12", "i2c-12"]).unwrap(), "12");
        let wrong: [&[&str]; 5] = [&[], &["i2c-1", "i2c-3"], &["spi-1"], &["i2c-"], &["i2c-x"]];
        for wrong in wrong {
            let error = on(wrong).unwrap_err();
            let text = "AYANEO speaker amplifiers not found on one I2C bus";
            assert_eq!(error.message(), text, "{wrong:?}");
        }
    }
}
