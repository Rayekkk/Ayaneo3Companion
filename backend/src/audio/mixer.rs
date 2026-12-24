// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The speaker amplifiers through their ALSA controls, and the silence a reload of their DSPs needs.

use std::cell::Cell;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use dk::Error;
use dk::process::Options;
use tokio::time::{Instant, sleep};

use crate::core::{Op, Root};
use crate::diag::{Key, shown};

/// The amplifiers as their controls name them.
const AMPLIFIERS: [&str; 2] = ["L0", "R0"];
const BUSY: &str = "audio is playing; close the game or stop the playback, then try again";
/// Why background work does not go on.
const WAITS: &str = "audio is playing; speaker tuning waits until it stops";

/// Which firmware the amplifiers run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    /// The one that plays and protects the speakers.
    Protection,
    /// The one that measures them, without protection.
    Calibration,
}

/// What may happen to sound that plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Playback {
    /// The speakers may run without protection: PipeWire is stopped when nothing less closes the card.
    MayStop,
    /// The user asked: the outputs are suspended, and the work fails when that does not close the card. PipeWire is
    /// never stopped: the Steam client can crash with it, and the gamepad goes too.
    Suspends,
    /// Work in the background: it is never interrupted, the work fails instead.
    Keeps,
}

impl Playback {
    /// For what the user asks for, by the answer of [`calibration_loaded`].
    pub fn asked(calibration: Option<bool>) -> Self {
        match calibration {
            Some(false) => Self::Suspends,
            _ => Self::MayStop,
        }
    }
}

fn busy(text: &str) -> Error {
    Error::new("AudioBusy", text).into_refusal()
}

/// Run a program to its end and return its output; `failed` is all the user reads of a failure.
pub async fn run(op: &Op, argv: &[&str], seconds: u64, failed: &str) -> Result<String, Error> {
    let limit = Duration::from_secs(seconds);
    let answer = op.env.programs.run(argv, limit, Options::default()).await;
    let event = op.event("program_failed").warning().repeat();
    let event = event.with(Key::Operation, failed);
    match answer {
        Ok(output) if output.returncode == 0 => return Ok(output.stdout_text()),
        Ok(output) => {
            let text = output.stderr_text().to_lowercase();
            if argv[0] == "amixer" && text.contains("resource busy") {
                return Err(busy(BUSY));
            }
            event.with(Key::Returncode, output.returncode).log();
        }
        Err(error) => event.error(&error).log(),
    }
    Err(Error::refusal(failed))
}

/// The sound card that has the amplifiers.
pub async fn card(op: &Op) -> Option<u32> {
    for card in 0..8 {
        let argv = ["amixer", "-c", &card.to_string(), "controls"];
        let limit = Duration::from_secs(5);
        // most numbers are no card, and one that hangs must not hide the next
        let answer = op.env.programs.run(&argv, limit, Options::default()).await;
        let Ok(output) = answer else { continue };
        let text = output.stdout_text();
        let has = |amp: &str| text.contains(&format!("{amp} DSP1 Firmware Load"));
        if output.returncode == 0 && AMPLIFIERS.into_iter().all(has) {
            return Some(card);
        }
    }
    None
}

/// [`card`], or a refusal.
pub async fn known_card(op: &Op) -> Result<u32, Error> {
    let none = || Error::refusal("AYANEO CS35L41 audio controls were not found");
    card(op).await.ok_or_else(none)
}

/// The value in what `amixer cget` prints: the last `values=`, the first ones tell how many there are.
fn value(text: &str) -> Option<&str> {
    let mut values = text.lines().rev();
    values.find_map(|line| Some(line.split_once("values=")?.1.trim()))
}

fn control(amplifier: &str, what: &str) -> String {
    format!("iface=CARD,name={amplifier} DSP1 Firmware {what}")
}

/// Whether both amplifiers run the firmware that protects the speakers.
pub async fn protected(op: &Op, card: u32) -> bool {
    for (what, wanted) in [("Load", "on"), ("Type", "0")] {
        for amplifier in AMPLIFIERS {
            let name = control(amplifier, what);
            let argv = ["amixer", "-c", &card.to_string(), "cget", &name];
            let text = run(op, &argv, 10, "could not read the audio DSPs").await;
            if text.ok().as_deref().and_then(value) != Some(wanted) {
                return false;
            }
        }
    }
    true
}

/// Whether either amplifier runs the calibration firmware, which does not protect the speakers. The amplifiers keep
/// their firmware across a restart of the plugin, so the hardware is asked instead of trusting an earlier process.
/// `None`: the profile could not be read, so it may be the calibration firmware.
pub async fn calibration_loaded(op: &Op) -> Option<bool> {
    let card = card(op).await?;
    let mut unknown = false;
    for amplifier in AMPLIFIERS {
        let name = control(amplifier, "Type");
        let argv = ["amixer", "-c", &card.to_string(), "cget", &name];
        let text = run(op, &argv, 10, "could not read the audio DSPs").await;
        match text.ok().as_deref().and_then(value) {
            Some(kind) if kind != "0" => return Some(true),
            Some(_) => {}
            None => unknown = true,
        }
    }
    if unknown { None } else { Some(false) }
}

/// Whether something has the card open for playback.
fn playing(root: &Root, card: u32) -> bool {
    let inside = |folder: PathBuf, prefix: &'static str, suffix: &'static str| {
        let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
        entries.filter_map(move |entry| {
            let name = entry.file_name().into_string().ok()?;
            (name.starts_with(prefix) && name.ends_with(suffix)).then(|| entry.path())
        })
    };
    let devices = inside(root.path(&format!("proc/asound/card{card}")), "pcm", "p");
    let mut streams = devices.flat_map(|device| inside(device, "sub", ""));
    streams.any(|stream| {
        let status = std::fs::read_to_string(stream.join("status"));
        is_open(&status.unwrap_or_default())
    })
}

/// `closed`, or `state: RUNNING` and more.
fn is_open(status: &str) -> bool {
    let state = status.lines().next().and_then(|line| line.split_once(':'));
    state.is_some_and(|(_, state)| !["", "CLOSED"].contains(&state.trim()))
}

async fn is_playing(op: &Op, card: u32) -> Result<bool, Error> {
    op.blocking(move |op| Ok(playing(&op.env.root, card))).await
}

/// The amplifiers of one card while their firmware is changed.
pub struct Amplifiers<'a> {
    pub op: &'a Op,
    pub card: u32,
    pub playback: Playback,
    /// Whether a DSP was stopped, so it may run something else than before.
    pub touched: Cell<bool>,
}

impl<'a> Amplifiers<'a> {
    pub fn new(op: &'a Op, card: u32, playback: Playback) -> Self {
        Self {
            op,
            card,
            playback,
            touched: Cell::new(false),
        }
    }

    async fn set(&self, amplifier: &str, what: &str, value: &str) -> Result<(), Error> {
        self.op.require("audio tuning")?;
        let (card, name) = (self.card.to_string(), control(amplifier, what));
        let argv = ["amixer", "-q", "-c", &card, "cset", &name, value];
        let failed = match what {
            "Type" => format!("could not select firmware for {amplifier} audio DSP"),
            _ => format!("could not reload {amplifier} audio DSP"),
        };
        run(self.op, &argv, 15, &failed).await.map(drop)
    }

    /// Load this firmware into both. It is not stopped halfway, and after an error each DSP is at least loaded again.
    pub async fn load(&self, profile: Profile) -> Result<(), Error> {
        let (kind, settle) = match profile {
            Profile::Protection => ("0", 250),
            Profile::Calibration => ("1", 1000),
        };
        let mut stopped = vec![];
        let loading = async {
            for amplifier in AMPLIFIERS {
                // a game can have started since the last look
                if self.playback == Playback::Keeps && is_playing(self.op, self.card).await? {
                    return Err(busy(WAITS));
                }
                self.touched.set(true);
                stopped.push(amplifier); // before: a command that took too long may have stopped it
                self.set(amplifier, "Load", "off").await?;
            }
            sleep(Duration::from_millis(300)).await;
            for amplifier in AMPLIFIERS {
                self.set(amplifier, "Type", kind).await?;
            }
            for amplifier in AMPLIFIERS {
                self.set(amplifier, "Load", "on").await?;
                stopped.retain(|other| *other != amplifier);
                sleep(Duration::from_millis(250)).await;
            }
            Ok(())
        };
        let loaded = loading.await;
        for amplifier in stopped {
            if let Err(error) = self.set(amplifier, "Load", "on").await {
                let event = self.op.event("dsp_not_recovered").failure();
                event.with(Key::Attribute, amplifier).error(&error).log();
            }
        }
        // the driver goes on loading by itself; when the plugin stops nothing needs to wait for it
        let _ = self.op.sleep(Duration::from_millis(settle)).await;
        loaded
    }
}

/// What [`quietly`] gives back.
#[derive(Default)]
struct Silenced {
    sinks: Vec<String>,
    services: bool,
}

/// Do `work` while nothing has the card open, then bring the sound back whatever happened. The text is a warning: the
/// sound did not come back.
pub async fn quietly<T>(
    op: &Op,
    card: u32,
    playback: Playback,
    work: impl Future<Output = Result<T, Error>>,
) -> (Result<T, Error>, Option<String>) {
    let mut silenced = Silenced::default();
    let result = dk::caught_async(async {
        silence(op, card, playback, &mut silenced).await?;
        work.await
    });
    let result = result.await;
    let warning = match silenced.services {
        true => start_services(op).await.err().map(|error| shown(&error)),
        false => None,
    };
    for sink in &silenced.sinks {
        let _ = suspend(op, sink, "0").await; // it is in the log; there is nothing more to do
    }
    (result, warning)
}

async fn silence(
    op: &Op,
    card: u32,
    playback: Playback,
    silenced: &mut Silenced,
) -> Result<(), Error> {
    op.check()?;
    if !is_playing(op, card).await? {
        return Ok(());
    }
    if playback == Playback::Keeps {
        return Err(busy(WAITS));
    }
    silenced.sinks = suspend_sinks(op).await;
    if is_playing(op, card).await? {
        if playback == Playback::Suspends {
            return Err(busy(BUSY));
        }
        op.check()?;
        silenced.services = true;
        stop_services(op).await?;
    }
    let until = Instant::now() + Duration::from_secs(2);
    while is_playing(op, card).await? {
        if Instant::now() >= until {
            return Err(busy(BUSY));
        }
        op.sleep(Duration::from_millis(250)).await?;
    }
    Ok(())
}

/// Run a program in the desktop user's session, where PipeWire is.
async fn in_session(op: &Op, argv: &[&str], seconds: u64, failed: &str) -> Result<String, Error> {
    let Some(user) = &op.env.account else {
        let text = "the Decky user account is unavailable for audio control";
        return Err(Error::refusal(text));
    };
    let folder = format!("/run/user/{}", user.uid);
    let runtime = format!("XDG_RUNTIME_DIR={folder}");
    let bus = format!("DBUS_SESSION_BUS_ADDRESS=unix:path={folder}/bus");
    let mut line = vec!["/usr/bin/runuser", "-u", &user.name, "--", "/usr/bin/env"];
    line.extend([runtime.as_str(), &bus]);
    line.extend(argv);
    run(op, &line, seconds, failed).await
}

async fn suspend(op: &Op, sink: &str, on: &str) -> Result<String, Error> {
    let argv = ["/usr/bin/pactl", "suspend-sink", sink, on];
    in_session(op, &argv, 8, "could not suspend or resume a sound output").await
}

/// Suspend every output; returns the ones that were.
async fn suspend_sinks(op: &Op) -> Vec<String> {
    let argv = ["/usr/bin/pactl", "list", "short", "sinks"];
    let list = in_session(op, &argv, 8, "could not list the sound outputs").await;
    let mut suspended = vec![];
    for line in list.unwrap_or_default().lines() {
        if let Some(sink) = line.split_whitespace().nth(1)
            && suspend(op, sink, "1").await.is_ok()
        {
            suspended.push(sink.to_owned());
        }
    }
    if !suspended.is_empty() {
        sleep(Duration::from_millis(350)).await;
    }
    suspended
}

const SYSTEMCTL: [&str; 2] = ["/usr/bin/systemctl", "--user"];

/// A client can keep `pipewire-pulse` stopping for its whole time limit. So the sockets go first, or they would start
/// it again, then the services are killed, and their stop is only asked for.
async fn stop_services(op: &Op) -> Result<(), Error> {
    let services = [
        "pipewire-pulse.service",
        "wireplumber.service",
        "pipewire.service",
    ];
    let sockets = ["pipewire-pulse.socket", "pipewire.socket"];
    for (how, units) in [
        (["stop", "--no-block"], &sockets[..]),
        (["kill", "--signal=SIGKILL"], &services),
        (["stop", "--no-block"], &services),
    ] {
        let argv = [&SYSTEMCTL, &how, units].concat();
        in_session(op, &argv, 5, "could not release PipeWire audio").await?;
    }
    sleep(Duration::from_millis(350)).await;
    Ok(())
}

async fn start_services(op: &Op) -> Result<(), Error> {
    let units = [
        "pipewire.socket",
        "pipewire.service",
        "wireplumber.service",
        "pipewire-pulse.socket",
        "pipewire-pulse.service",
    ];
    let argv = [&SYSTEMCTL[..], &["start"], &units].concat();
    let failed = "could not start PipeWire; restart the console if there is no sound";
    in_session(op, &argv, 20, failed).await?;
    let _ = op.sleep(Duration::from_millis(600)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::core::testing::random::cases;

    #[test]
    fn a_control_and_a_stream_are_read_as_alsa_prints_them() {
        let text = "numid=9,iface=CARD,name='L0 DSP1 Firmware Load'\n  ; type=BOOLEAN,access=rw------,values=1\n  : values=on\n";
        assert_eq!(value(text), Some("on"));
        let text = "  ; type=ENUMERATED,access=rw------,values=1,items=4\n  : values=0\n";
        assert_eq!(value(text), Some("0"));
        assert_eq!(value("amixer: Cannot find the given element\n"), None);
        for (status, expected) in [
            ("state: RUNNING\nowner_pid   : 1\n", true),
            ("state: PREPARED\n", true),
            ("state: CLOSED\n", false),
            ("closed\n", false),
            ("", false),
        ] {
            assert_eq!(is_open(status), expected, "{status}");
        }
    }

    proptest! {
        #![proptest_config(cases(256))]

        #[test]
        fn any_output_is_read_without_a_panic(text in "(?s).{0,80}", word in "[a-z0-9]{1,5}") {
            let _ = (value(&text), is_open(&text));
            let last = format!("{text}\n  : values={word}\n");
            prop_assert_eq!(value(&last), Some(word.as_str()));
        }
    }
}
