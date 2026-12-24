// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! AYANEO's tuning for the amplifiers. SteamOS ships it under a name the driver does not ask for on this console, so
//! copies under the names it does ask for are put in a folder of ours, and the kernel is told to look there first.

use std::path::PathBuf;

use dk::Error;
use dk::fs::{Content, WriteOptions};

use super::mixer::{
    Amplifiers, Playback, Profile, calibration_loaded, card, known_card, protected, quietly,
};
use crate::core::{Op, Root};
use crate::diag::shown;

/// The kernel's one extra firmware folder.
pub const KERNEL_PATH: &str = "sys/module/firmware_class/parameters/path";
/// Ours.
pub const FOLDER: &str = "/var/lib/ayaneo3-companion/firmware";
pub const SYSTEM: &str = "usr/lib/firmware/cirrus/cs35l41-dsp1-spk-prot-1f660105";
pub const ALIASES: [&str; 2] = [
    "cs35l41-dsp1-spk-prot-1f660105-spkid1-l0",
    "cs35l41-dsp1-spk-prot-1f660105-spkid1-r0",
];
/// Folders of tests by hand in the desktop user's home: taken over, not refused as another program's.
const OLD_TESTS: [&str; 2] = ["ayaneo3-audio-cal-test", "ayaneo3-audio-fix"];

/// The endings of a coefficient file, as SteamOS may compress it.
const COEFFICIENTS: [&str; 3] = [".bin.zst", ".bin.xz", ".bin"];
/// The same of a DSP program.
pub const PROGRAM: [&str; 3] = [".wmfw.zst", ".wmfw.xz", ".wmfw"];

/// The system's file and its ending.
fn system_file(root: &Root, endings: [&'static str; 3]) -> Option<(PathBuf, &'static str)> {
    let files = endings.map(|ending| (root.path(&format!("{SYSTEM}{ending}")), ending));
    files.into_iter().find(|(path, _)| path.is_file())
}

/// A file of our folder.
pub fn ours(root: &Root, name: &str) -> PathBuf {
    root.path(FOLDER).join("cirrus").join(name)
}

/// Write a file of our folder.
pub fn put(root: &Root, name: &str, data: &[u8]) -> Result<(), Error> {
    let options = WriteOptions {
        mode: Some(0o644),
        folder_mode: Some(0o755),
        ..WriteOptions::default()
    };
    dk::fs::write_atomic(&ours(root, name), Content::Bytes(data), &options)?;
    Ok(())
}

/// Copy the system's file into our folder under this name; `false`: the system has none. A copy with another ending
/// goes, because the kernel could prefer what an older SteamOS had.
pub fn alias(root: &Root, name: &str, endings: [&'static str; 3]) -> Result<bool, Error> {
    let Some((source, ending)) = system_file(root, endings) else {
        return Ok(false);
    };
    let data = std::fs::read(source)?;
    let target = format!("{name}{ending}");
    if !std::fs::read(ours(root, &target)).is_ok_and(|now| now == data) {
        put(root, &target, &data)?;
    }
    for other in endings.into_iter().filter(|other| *other != ending) {
        let gone = std::fs::remove_file(ours(root, &format!("{name}{other}")));
        gone.or_else(when_missing)?;
    }
    Ok(true)
}

fn when_missing(error: std::io::Error) -> Result<(), std::io::Error> {
    match error.kind() {
        std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(error),
    }
}

fn kernel_path(root: &Root) -> Result<String, Error> {
    let text = std::fs::read_to_string(root.path(KERNEL_PATH))?;
    Ok(text.trim().to_owned())
}

/// Whether the kernel looks in our folder and the tuning there is the system's (in a thread).
pub fn installed(root: &Root) -> bool {
    let Some((source, ending)) = system_file(root, COEFFICIENTS) else {
        return false;
    };
    let same = |name: &str| {
        let copy = std::fs::read(ours(root, &format!("{name}{ending}")));
        matches!((std::fs::read(&source), copy), (Ok(a), Ok(b)) if a == b)
    };
    kernel_path(root).is_ok_and(|path| path == FOLDER) && ALIASES.into_iter().all(same)
}

/// Whether the console has what the tuning needs.
pub async fn supported(op: &Op) -> Result<bool, Error> {
    let files = op.blocking(|op| {
        let root = &op.env.root;
        Ok(system_file(root, COEFFICIENTS).is_some() && root.path(KERNEL_PATH).exists())
    });
    Ok(files.await? && card(op).await.is_some())
}

/// Whether both amplifiers run with the tuning.
pub async fn ready(op: &Op) -> Result<bool, Error> {
    if !op.blocking(|op| Ok(installed(&op.env.root))).await? {
        return Ok(false);
    }
    Ok(match card(op).await {
        Some(card) => protected(op, card).await,
        None => false,
    })
}

/// Tell the kernel where to look and confirm it.
async fn point_kernel(op: &Op, path: &str) -> Result<(), Error> {
    let path = path.to_owned();
    let set = op.blocking(move |op| {
        op.require("audio tuning")?;
        // always with a line end: the kernel does not notice a write of nothing
        std::fs::write(op.env.root.path(KERNEL_PATH), format!("{path}\n"))?;
        match kernel_path(&op.env.root)? == path {
            true => Ok(()),
            false => Err(Error::refusal(
                "kernel did not retain the audio firmware path",
            )),
        }
    });
    set.await
}

/// Make the kernel look in `to` and load both DSPs from there; after an error it is as it was, or the text says that it
/// is not. The answer is a warning.
async fn switch(
    op: &Op,
    card: u32,
    playback: Playback,
    from: &str,
    to: &str,
) -> Result<Option<String>, Error> {
    let amplifiers = Amplifiers::new(op, card, playback);
    let work = async {
        let there = async {
            point_kernel(op, to).await?;
            amplifiers.load(Profile::Protection).await
        };
        let Err(error) = there.await else {
            return Ok(());
        };
        let back = async {
            point_kernel(op, from).await?;
            match amplifiers.touched.get() {
                true => amplifiers.load(Profile::Protection).await,
                false => Ok(()),
            }
        };
        let Err(back) = back.await else {
            return Err(error);
        };
        // A game that starts during the load makes it stop before the type changes; the load has already loaded the
        // stopped DSPs again, so the rollback's reload is refused, but the speakers still have the protecting firmware.
        if back.name() == "AudioBusy" && protected(op, card).await {
            return Err(error);
        }
        let (error, back) = (shown(&error), shown(&back));
        let text = format!("{error}; audio recovery failed: {back}");
        Err(Error::refusal(text))
    };
    match quietly(op, card, playback, work).await {
        (Ok(()), warning) => Ok(warning),
        (Err(error), None) => Err(error),
        (Err(error), Some(sound)) => Err(Error::refusal(format!("{}; {sound}", shown(&error)))),
    }
}

/// Load the tuning. The answer is a warning: it is loaded, but the sound did not come back.
pub async fn apply(op: &Op, playback: Playback) -> Result<Option<String>, Error> {
    op.require("audio tuning")?;
    let before = op.blocking(|op| {
        let root = &op.env.root;
        let before = kernel_path(root).map_err(|error| {
            let why = shown(&error);
            Error::refusal(format!("kernel firmware path is unavailable: {why}"))
        })?;
        let home = op.env.account.as_ref().map(|account| &account.home);
        let of_a_test = |home: &PathBuf| OLD_TESTS.iter().any(|test| home.join(test) == *before);
        if !["", FOLDER].contains(&before.as_str()) && !home.is_some_and(of_a_test) {
            return Err(Error::refusal("another custom firmware path is active"));
        }
        for name in ALIASES {
            if !alias(root, name, COEFFICIENTS)? {
                let text = "SteamOS AYANEO 3 audio firmware is missing";
                return Err(Error::refusal(text));
            }
        }
        Ok(before)
    });
    let before = before.await?;
    let card = known_card(op).await?;
    switch(op, card, playback, &before, FOLDER).await
}

/// Give the kernel its default back when it looks in our folder, load what SteamOS uses, and delete the folder. It is
/// loaded too where a calibration left the firmware that does not protect the speakers; `unprotected`: it is known to
/// have, which counts when the amplifiers cannot be read.
pub async fn remove(op: &Op, unprotected: bool) -> Result<Option<String>, Error> {
    op.require("audio tuning")?;
    let path = kernel_looks_in(op).await?;
    let calibration = calibration_loaded(op).await;
    let warning = if path == FOLDER {
        let card = known_card(op).await?;
        switch(op, card, Playback::asked(calibration), FOLDER, "").await?
    } else if calibration.unwrap_or(unprotected) {
        let card = known_card(op).await?;
        switch(op, card, Playback::MayStop, &path, &path).await?
    } else {
        None
    };
    op.blocking(|op| delete(&op.env.root)).await?;
    Ok(warning)
}

/// The same without a reload, so sound goes on: the DSPs keep what they have until something loads them again.
pub async fn forget(op: &Op) -> Result<(), Error> {
    op.require("audio tuning")?;
    if kernel_looks_in(op).await? == FOLDER {
        point_kernel(op, "").await?;
    }
    op.blocking(|op| delete(&op.env.root)).await
}

async fn kernel_looks_in(op: &Op) -> Result<String, Error> {
    let path = op.blocking(|op| kernel_path(&op.env.root)).await;
    path.map_err(|_| Error::refusal("cannot safely read the kernel audio firmware path"))
}

fn delete(root: &Root) -> Result<(), Error> {
    Ok(std::fs::remove_dir_all(root.path(FOLDER)).or_else(when_missing)?)
}
