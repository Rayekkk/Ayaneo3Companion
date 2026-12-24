// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The whole module against a console of files and answered programs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex as Lock};

use dk::process::Output;

use super::*;
use crate::core::programs::{Programs, ended};
use crate::core::testing::trial::every_trouble;
use crate::core::testing::{Scratch, env, op, run};
use crate::core::work::{Kind, Stop};
use crate::core::{Name, Root};

const STATUS: &str = "proc/asound/card1/pcm0p/sub0/status";
const OFF_L: &str = "name=L0 DSP1 Firmware Load off";
const OFF_R: &str = "name=R0 DSP1 Firmware Load off";
const START: &str = "--user start pipewire.socket";
const BUSY: &str = "audio is playing; close the game or stop the playback, then try again";
const CONTROLS: &str = "name='L0 DSP1 Firmware Load'\nname='R0 DSP1 Firmware Load'\n";
const COEFFICIENTS: [&str; 3] = [".bin.zst", ".bin.xz", ".bin"];

/// What happens when a command line has a text in it.
enum Does {
    Fails,
    /// A game starts to play (and the command works).
    Plays,
}

/// The sound card, the session and the amplifiers' registers.
struct Sim {
    status: PathBuf,
    /// Of L0 and R0: loaded, and which type.
    dsps: [(bool, u8); 2],
    /// Suspending the outputs does not close the card.
    stubborn: bool,
    /// The driver refuses to load or unload a DSP while the card plays, as the real one does.
    strict: bool,
    /// What happens, and how often.
    rules: Vec<(&'static str, usize, Does)>,
    measured: [u32; 2],
    /// Whether the silence of the measurement plays.
    aplay: bool,
    /// What `amixer -c N controls` answers for these cards; any other card fails.
    controls: Vec<(u32, i32, &'static str)>,
    /// How long after a suspended sink closes the card its status says closed; `None`: at once.
    close_after_suspend: Option<Duration>,
    /// The same after SIGKILL.
    close_after_kill: Option<Duration>,
}

impl Sim {
    fn play(&self, on: bool) {
        let status = if on { "state: RUNNING\n" } else { "closed\n" };
        std::fs::write(&self.status, status).unwrap();
    }

    fn answer(&mut self, argv: &[String]) -> Result<Output, Error> {
        let line = argv.join(" ");
        let rule = self.rules.iter_mut();
        let rule = { rule }.find(|(text, times, _)| *times > 0 && line.contains(text));
        if let Some((_, times, does)) = rule {
            *times -= 1;
            match does {
                Does::Fails => {
                    return Ok(Output {
                        returncode: 1,
                        stdout: vec![],
                        stderr: b"raw words of /usr/bin/program".into(),
                    });
                }
                Does::Plays => self.play(true),
            }
        }
        let dsp = usize::from(line.contains("name=R0"));
        let last = argv.last().unwrap().as_str();
        match &argv[0][..] {
            "amixer" if last == "controls" => {
                let card = argv
                    .iter()
                    .position(|arg| arg == "-c")
                    .and_then(|at| argv.get(at + 1))
                    .and_then(|card| card.parse::<u32>().ok());
                match card.and_then(|card| self.controls.iter().find(|(c, _, _)| *c == card)) {
                    Some((_, code, text)) => ended(*code, text),
                    None => ended(1, ""),
                }
            }
            "amixer" if line.contains("cset") => {
                let playing = || std::fs::read_to_string(&self.status).unwrap() != "closed\n";
                if self.strict
                    && line.contains("Firmware Load")
                    && self.dsps[dsp].0 != (last == "on")
                    && playing()
                {
                    return Ok(Output {
                        returncode: 1,
                        stdout: vec![],
                        stderr:
                            b"amixer: Control hw:1 element write error: Device or resource busy"
                                .into(),
                    });
                }
                match line.contains("Firmware Load") {
                    true => self.dsps[dsp].0 = last == "on",
                    false => {
                        assert!(
                            !self.dsps[dsp].0,
                            "the type changes only while it is stopped"
                        );
                        self.dsps[dsp].1 = last.parse().unwrap();
                    }
                }
                ended(0, "")
            }
            "amixer" => {
                let (loaded, kind) = self.dsps[dsp];
                let load = if loaded { "on" } else { "off" };
                let value = if last.ends_with("Load") {
                    load.into()
                } else {
                    kind.to_string()
                };
                ended(0, &format!("  ; values=1\n  : values={value}\n"))
            }
            "/usr/bin/runuser" => {
                assert!(line.contains("-u deck -- /usr/bin/env XDG_RUNTIME_DIR=/run/user/"));
                let closes = line.contains("suspend-sink speakers 1") && !self.stubborn;
                if closes || line.contains("SIGKILL") {
                    let delay = match line.contains("SIGKILL") {
                        true => self.close_after_kill,
                        false => self.close_after_suspend,
                    };
                    match delay {
                        Some(delay) => {
                            let status = self.status.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(delay).await;
                                std::fs::write(status, "closed\n").unwrap();
                            });
                        }
                        None => self.play(false),
                    }
                }
                let sinks = "55\tspeakers\tPipeWire\ts32le\tRUNNING\n";
                ended(
                    0,
                    if line.ends_with("short sinks") {
                        sinks
                    } else {
                        ""
                    },
                )
            }
            "/usr/bin/aplay" => {
                self.aplay = true;
                ended(0, "")
            }
            "/usr/bin/i2ctransfer" if last == "r4" => {
                assert!(line.contains("-f -y 7 w4@0x4"), "{line}");
                let measures = self.aplay && self.dsps == [(true, 1); 2];
                let resistance = self.measured[usize::from(line.contains("@0x41"))];
                let value = match &argv[8][..] {
                    _ if !measures => 0,
                    "0x68" => resistance,
                    "0x70" => 1,
                    "0x74" => resistance + 1,
                    other => panic!("register {other}"),
                };
                let bytes = value.to_be_bytes().map(|byte| format!("0x{byte:02x}"));
                ended(0, &bytes.join(" "))
            }
            "/usr/bin/date" => ended(0, "2026-12-20 11:22:33\n"),
            _ => ended(0, ""),
        }
    }
}

struct Console {
    root: Scratch,
    env: Env,
    audio: Audio,
    sim: Arc<Lock<Sim>>,
}

impl Console {
    fn new() -> Self {
        let root = Scratch::ayaneo3();
        root.write(tuning::KERNEL_PATH, "\n");
        root.write(&format!("{}.bin.zst", tuning::SYSTEM), "tuning");
        root.write(&format!("{}.wmfw.zst", tuning::SYSTEM), "program");
        root.write(STATUS, "closed\n");
        let sim = Arc::new(Lock::new(Sim {
            status: root.0.join(STATUS),
            dsps: [(true, 0); 2],
            stubborn: true,
            strict: false,
            rules: vec![],
            measured: [11956, 11477],
            aplay: false,
            controls: vec![(1, 0, CONTROLS)],
            close_after_suspend: None,
            close_after_kill: None,
        }));
        let mut env = env(&root);
        let answers = sim.clone();
        env.programs = Programs::fake(move |argv| answers.lock().unwrap().answer(argv));
        Self {
            audio: Audio::new(&env),
            root,
            env,
            sim,
        }
    }

    fn op(&self, kind: Kind) -> (Op, Stop) {
        op(&self.env, Name::Audio, kind)
    }

    fn rule(&self, text: &'static str, times: usize, does: Does) {
        self.sim.lock().unwrap().rules.push((text, times, does));
    }

    fn play(&self, on: bool) {
        self.sim.lock().unwrap().play(on);
    }

    fn dsps(&self) -> [(bool, u8); 2] {
        self.sim.lock().unwrap().dsps
    }

    fn at(&self) -> Root {
        self.root.root()
    }

    fn kernel(&self) -> String {
        self.root.read(tuning::KERNEL_PATH)
    }

    /// The commands that changed something since the last look.
    fn changes(&self) -> Vec<String> {
        let reads = ["controls", "cget", " r4", "short sinks", "/usr/bin/date"];
        let mut ran = self.env.programs.ran();
        ran.retain(|line| !reads.iter().any(|read| line.contains(read)));
        ran
    }

    async fn call(&self, rpc: &'static str, args: &[Value]) -> Result<Value, Error> {
        let result = self.audio.call(self.op(Kind::Work).0, rpc, args.to_vec());
        let result = result.await;
        // whatever happens the user never reads a path, a command or another program's words
        let state = self.audio.state();
        let error = result
            .as_ref()
            .err()
            .map(Error::message)
            .unwrap_or_default();
        for text in [error, state["audio_fix_error"].as_str().unwrap()] {
            assert!(
                !text.contains(['/', '[', '\\']) && !text.contains("raw words"),
                "{text}"
            );
        }
        assert!(result.as_ref().err().is_none_or(Error::is_refusal));
        result
    }

    async fn start(&self) -> Stop {
        let (op, stop) = self.op(Kind::Start);
        self.audio.start(op).await.unwrap();
        stop
    }

    async fn after(&self, seconds: u64) -> Map<String, Value> {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        self.audio.state()
    }
}

#[test]
fn a_new_installation_loads_the_tuning_soon_after_a_short_start() {
    run(async {
        let console = Console::new();
        console.start().await;
        assert!(
            console.env.programs.ran().is_empty(),
            "the start waits for nothing"
        );
        let expected = json!({"audio_fix_supported": false, "audio_fix_enabled": true, "audio_fix_installed": false,
            "audio_calibration_available": false, "audio_calibration_last": "", "audio_profile": "Pending",
            "audio_fix_error": ""});
        assert_eq!(json!(console.audio.state()), expected);
        let state = json!(console.after(5).await);
        let expected = json!({"audio_fix_supported": true, "audio_fix_enabled": true, "audio_fix_installed": true,
            "audio_calibration_available": true, "audio_calibration_last": "", "audio_profile": "AYANEO v0.65",
            "audio_fix_error": ""});
        assert_eq!(state, expected);
        assert_eq!(console.kernel(), "/var/lib/ayaneo3-companion/firmware\n");
        for alias in tuning::ALIASES {
            let copy = std::fs::read(tuning::ours(&console.at(), &format!("{alias}.bin.zst")));
            assert_eq!(copy.unwrap(), b"tuning");
        }
        console.changes();
        console.after(300).await;
        assert!(console.changes().is_empty(), "once is enough");
    });
}

#[test]
fn a_saved_calibration_no_longer_asks_for_the_restart() {
    run(async {
        for saved in ["2026 · 23 °C · Restart required", "2026 · 23 °C"] {
            let console = Console::new();
            let value = [(LAST, Some(json!(saved)))];
            console.env.saved.update(&value).unwrap();
            console.start().await;
            assert_eq!(console.audio.state()[LAST], "2026 · 23 °C");
        }
    });
}

#[test]
fn the_monitor_waits_for_silence_and_never_stops_sound() {
    run(async {
        let console = Console::new();
        console.play(true);
        console.start().await;
        let state = console.after(200).await;
        let text = "audio is playing; speaker tuning waits until it stops";
        assert_eq!(state["audio_fix_error"], text);
        assert_eq!(state["audio_fix_supported"], true, "it can be turned off");
        assert!(console.changes().is_empty());
        assert_eq!(console.kernel(), "\n");
        console.play(false);
        assert_eq!(console.after(60).await["audio_profile"], TUNED);
    });
}

/// 1.5.0 looked once, before all of it, and then killed PipeWire.
#[test]
fn a_game_that_starts_while_the_monitor_works_keeps_its_sound() {
    run(async {
        let console = Console::new();
        console.rule(OFF_L, 1, Does::Plays);
        console.start().await;
        let state = console.after(2).await;
        let text = state["audio_fix_error"].as_str().unwrap();
        assert_eq!(
            text,
            "audio is playing; speaker tuning waits until it stops"
        );
        assert!(!text.contains("recovery failed"), "{text}");
        let changes = console.changes();
        assert!(
            changes.iter().any(|line| line.contains(OFF_L)),
            "{changes:?}"
        );
        for stops in ["runuser", OFF_R] {
            assert!(
                !changes.iter().any(|line| line.contains(stops)),
                "{changes:?}"
            );
        }
        assert_eq!(console.dsps(), [(true, 0); 2], "both are loaded");
        assert_eq!(console.kernel(), "\n");
        console.play(false);
        assert_eq!(console.after(10).await["audio_profile"], TUNED);
    });
}

/// When sound starts again during the rollback, the speakers must really be protected before the failed reload is
/// forgiven; a DSP left without its firmware is still reported as a failed recovery.
#[test]
fn a_recovery_that_leaves_a_dsp_unloaded_is_still_reported() {
    run(async {
        let console = Console::new();
        console.rule(OFF_L, 1, Does::Plays);
        console.rule("name=L0 DSP1 Firmware Load on", 1, Does::Fails);
        console.start().await;
        let state = console.after(2).await;
        let text = state["audio_fix_error"].as_str().unwrap();
        assert!(text.contains("audio recovery failed"), "{text}");
        assert_eq!(console.dsps(), [(false, 0), (true, 0)]);
        assert_eq!(console.kernel(), "\n");
    });
}

#[test]
fn the_monitor_gives_up_once_the_tuning_did_not_take() {
    run(async {
        let console = Console::new();
        console.rule("cget iface=CARD,name=R0", 1000, Does::Fails);
        console.start().await;
        let state = console.after(5).await;
        assert_eq!(state["audio_fix_error"], NOT_TUNED);
        assert_eq!(state["audio_profile"], "Installed, not active");
        assert_eq!(state["audio_fix_installed"], true);
        assert!(!console.changes().is_empty());
        console.after(300).await;
        assert!(console.changes().is_empty(), "no reload every minute");
    });
}

#[test]
fn a_tuning_turned_off_is_only_looked_at_also_when_the_card_comes_late() {
    run(async {
        let console = Console::new();
        let saved = [(ENABLED, Some(json!(false)))];
        console.env.saved.update(&saved).unwrap();
        console.rule("controls", 16, Does::Fails);
        console.start().await;
        assert_eq!(console.audio.state()["audio_profile"], "Checking");
        assert_eq!(console.after(4).await["audio_fix_supported"], false);
        let state = console.after(10).await;
        assert_eq!(state["audio_fix_supported"], true);
        assert_eq!(state["audio_profile"], GENERIC);
        assert_eq!(state["audio_calibration_available"], false);
        assert!(console.changes().is_empty());
        let error = console.call("reapply_audio_fix", &[]).await.unwrap_err();
        assert_eq!(error.message(), "enable the AYANEO audio tuning first");
    });
}

/// PipeWire stopped under a game crashed the Steam client, and the gamepad went with it.
#[test]
fn a_change_of_the_tuning_is_refused_while_something_plays() {
    run(async {
        for (rpc, on) in [
            ("set_audio_fix", Some(false)),
            ("reapply_audio_fix", None),
            ("set_audio_fix", Some(true)),
        ] {
            let console = Console::new();
            let first = on != Some(true); // what the tuning is before
            console
                .call("set_audio_fix", &[json!(first)])
                .await
                .unwrap();
            let look = || {
                let state = json!(console.audio.state());
                let shown =
                    ["enabled", "installed"].map(|key| state[format!("audio_fix_{key}")].clone());
                let more = (
                    state["audio_profile"].clone(),
                    state["audio_calibration_available"].clone(),
                );
                let saved = console.env.saved.get(ENABLED).unwrap();
                (shown, more, saved, console.kernel(), console.dsps())
            };
            let before = look();
            console.changes();
            console.play(true);
            let args = Vec::from_iter(on.map(|on| json!(on)));
            let error = console.call(rpc, &args).await.unwrap_err();
            assert_eq!(error.message(), BUSY);
            assert_eq!(console.audio.state()["audio_fix_error"], BUSY);
            assert_eq!(look(), before, "{rpc} {on:?}");
            only_suspended(&console.changes());
            // the same in silence
            console.play(false);
            console.call(rpc, &args).await.unwrap();
            assert_eq!(
                console.audio.state()["audio_fix_enabled"],
                on.unwrap_or(true)
            );
            assert_eq!(console.audio.state()["audio_fix_error"], "");
            let changes = console.changes();
            assert!(
                changes.iter().any(|line| line.contains(OFF_L)),
                "{changes:#?}"
            );
            assert!(
                !changes.iter().any(|line| line.contains("runuser")),
                "{changes:#?}"
            );
        }
    });
}

/// The outputs were suspended and resumed, and nothing else.
fn only_suspended(changes: &[String]) {
    let ends = ["suspend-sink speakers 1", "suspend-sink speakers 0"];
    let as_expected = changes
        .iter()
        .zip(ends)
        .all(|(line, end)| line.ends_with(end));
    assert!(changes.len() == 2 && as_expected, "{changes:#?}");
}

/// An output that closes when it is suspended is enough.
#[test]
fn an_open_but_idle_output_is_suspended_for_a_change() {
    run(async {
        let console = Console::new();
        console.sim.lock().unwrap().stubborn = false;
        for on in [true, false] {
            console.play(true);
            console.call("set_audio_fix", &[json!(on)]).await.unwrap();
            let changes = console.changes();
            assert!(!changes.iter().any(|line| line.contains("systemctl")));
            assert!(changes.last().unwrap().ends_with("suspend-sink speakers 0"));
            assert_eq!(console.env.saved.get(ENABLED).unwrap(), Some(json!(on)));
        }
        assert_eq!(console.kernel(), "\n");
        assert!(!console.at().path(tuning::FOLDER).exists());
        assert_eq!(console.audio.state()["audio_profile"], GENERIC);
        for wrong in [json!(1), json!(null)] {
            let error = console.call("set_audio_fix", &[wrong]).await.unwrap_err();
            assert_eq!(error.message(), "Expected a boolean value");
        }
    });
}

/// Sound on speakers without protection can damage them, so there a change still stops it.
#[test]
fn a_change_stops_sound_on_speakers_that_may_be_unprotected() {
    run(async {
        for (on, readable) in [(true, true), (false, true), (true, false), (false, false)] {
            let console = Console::new();
            console.call("set_audio_fix", &[json!(true)]).await.unwrap();
            console.sim.lock().unwrap().dsps = [(true, 1); 2];
            console.changes();
            if !readable {
                console.rule("cget iface=CARD,name=L0 DSP1 Firmware Type", 1, Does::Fails);
                console.rule("cget iface=CARD,name=R0 DSP1 Firmware Type", 1, Does::Fails);
            }
            console.rule(START, 1, Does::Fails);
            console.play(true);
            console.call("set_audio_fix", &[json!(on)]).await.unwrap();
            assert_eq!(console.dsps(), [(true, 0); 2], "{on} {readable}");
            let text = "could not start PipeWire; restart the console if there is no sound";
            assert_eq!(console.audio.state()["audio_fix_error"], text);
            let changes = console.changes();
            let at = |text: &str| {
                let at = changes.iter().position(|line| line.contains(text));
                at.unwrap_or_else(|| panic!("{text}: {changes:#?}"))
            };
            let order = [
                "suspend-sink speakers 1",
                "stop --no-block pipewire-pulse.socket",
                "kill --signal=SIGKILL",
                "stop --no-block pipewire-pulse.service",
                OFF_L,
                OFF_R,
                "name=R0 DSP1 Firmware Load on",
                START,
                "suspend-sink speakers 0",
            ];
            assert!(order.map(at).is_sorted(), "{changes:#?}");
        }
    });
}

#[test]
fn another_programs_firmware_folder_is_never_replaced() {
    run(async {
        let console = Console::new();
        console.root.write(tuning::KERNEL_PATH, "/opt/other\n");
        let error = console.call("set_audio_fix", &[json!(true)]).await;
        let text = "another custom firmware path is active";
        assert_eq!(error.unwrap_err().message(), text);
        console
            .call("set_audio_fix", &[json!(false)])
            .await
            .unwrap();
        let (op, _) = console.op(Kind::Cleanup);
        console.audio.uninstall(op).await.unwrap();
        assert_eq!(console.kernel(), "/opt/other\n");
        assert!(console.changes().is_empty());
        let mine = console
            .env
            .account
            .as_ref()
            .unwrap()
            .home
            .join("ayaneo3-audio-fix");
        console
            .root
            .write(tuning::KERNEL_PATH, mine.to_str().unwrap());
        console.call("set_audio_fix", &[json!(true)]).await.unwrap();
        assert_eq!(console.kernel().trim(), tuning::FOLDER);
    });
}

#[test]
fn a_tuning_that_fails_is_undone_and_says_why() {
    run(async {
        let console = Console::new();
        console.rule("name=R0 DSP1 Firmware Type 0", 1, Does::Fails);
        let error = console.call("set_audio_fix", &[json!(true)]).await;
        let text = "could not select firmware for R0 audio DSP";
        assert_eq!(error.unwrap_err().message(), text);
        assert_eq!(console.kernel(), "\n");
        assert_eq!(console.dsps(), [(true, 0); 2]);
        assert_eq!(console.audio.state()["audio_fix_error"], text);
        assert_eq!(console.audio.state()["audio_profile"], GENERIC);
        console.rule("Firmware Load on", 1000, Does::Fails);
        let error = console.call("set_audio_fix", &[json!(true)]).await;
        let text =
            "could not reload L0 audio DSP; audio recovery failed: could not reload L0 audio DSP";
        assert_eq!(error.unwrap_err().message(), text);
    });
}

/// With a bug or a full disk at every step of every change (core/testing/trial.rs).
#[test]
fn a_change_that_went_wrong_works_when_made_again() {
    let changes = [
        ("set_audio_fix", vec![json!(true)]),
        ("set_audio_fix", vec![json!(false)]),
        ("reapply_audio_fix", vec![]),
    ];
    for (rpc, args) in changes {
        let new = async || {
            let console = Console::new();
            if args != [json!(true)] {
                console.call("set_audio_fix", &[json!(true)]).await.unwrap();
            }
            console
        };
        run(every_trouble(
            &format!("{rpc} {args:?}"),
            new,
            |console| &console.env,
            async |console| {
                let op = console.op(Kind::Work).0;
                console.audio.call(op, rpc, args.clone()).await
            },
            async |console| {
                let look = console.op(Kind::Work).0;
                console.audio.look(look).await.unwrap();
                json!([console.audio.state(), console.dsps(), console.kernel()])
            },
        ));
    }
}

#[test]
fn an_audio_choice_that_cannot_be_saved_is_undone() {
    run(async {
        let console = Console::new();
        console
            .env
            .saved
            .update(&[(ENABLED, Some(json!(false)))])
            .unwrap();
        console.start().await;
        std::fs::remove_dir_all(console.root.0.join("settings")).unwrap();
        console.root.write("settings", "not a folder");
        let error = console
            .call("set_audio_fix", &[json!(true)])
            .await
            .unwrap_err();
        let text = error.message();
        assert!(
            text.ends_with("; previous hardware settings restored"),
            "{text}"
        );
        assert_eq!(console.kernel(), "\n");
        assert_eq!(console.audio.state()["audio_fix_enabled"], false);
    });
}

#[test]
fn a_copy_of_an_older_systems_audio_tuning_goes() {
    run(async {
        let console = Console::new();
        console.call("set_audio_fix", &[json!(true)]).await.unwrap();
        let system = |ending: &str| console.at().path(&format!("{}{ending}", tuning::SYSTEM));
        std::fs::rename(system(".bin.zst"), system(".bin.xz")).unwrap();
        assert!(!tuning::installed(&console.at()));
        console.call("reapply_audio_fix", &[]).await.unwrap();
        let cirrus = console.at().path(tuning::FOLDER).join("cirrus");
        let names = std::fs::read_dir(cirrus).unwrap().flatten();
        let mut names: Vec<_> = names
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            tuning::ALIASES.map(|alias| format!("{alias}.bin.xz"))
        );
    });
}

#[test]
fn an_uninstall_takes_only_the_audio_path_away_and_sound_goes_on() {
    run(async {
        let console = Console::new();
        console.call("set_audio_fix", &[json!(true)]).await.unwrap();
        console.changes();
        console.play(true);
        for _ in 0..2 {
            let (op, _) = console.op(Kind::Cleanup);
            console.audio.uninstall(op).await.unwrap();
        }
        assert_eq!(console.kernel(), "\n");
        assert!(!console.at().path(tuning::FOLDER).exists());
        assert!(console.changes().is_empty());
        assert_eq!(console.env.saved.get(ENABLED).unwrap(), Some(json!(true)));
    });
}

/// A calibration left its firmware loaded, and a new process did not know, so with sound playing the speakers stayed
/// without protection.
#[test]
fn a_restart_protects_speakers_left_on_calibration_firmware() {
    run(async {
        for (uninstall, playing) in [(false, true), (true, true), (true, false)] {
            let mut console = Console::new();
            console.call("set_audio_fix", &[json!(true)]).await.unwrap();
            // what a failed protect leaves: both amplifiers run the calibration firmware
            console.sim.lock().unwrap().dsps = [(true, 1); 2];
            console.changes();
            if uninstall {
                let (op, _) = console.op(Kind::Cleanup);
                console.audio.uninstall(op).await.unwrap();
                assert_eq!(console.kernel(), "\n");
                assert!(!console.at().path(tuning::FOLDER).exists());
                assert!(console.changes().is_empty());
            }
            // a new process has none of the old one's memory, but the same settings and hardware
            console.audio = Audio::new(&console.env);
            console.play(playing);
            console.start().await;
            let state = console.after(10).await;
            assert_eq!(console.dsps(), [(true, 0); 2], "{uninstall} {playing}");
            assert_eq!(state["audio_profile"], TUNED, "{uninstall} {playing}");
            assert_eq!(state["audio_fix_error"], "", "{uninstall} {playing}");
            assert_eq!(state["audio_calibration_available"], true);
            assert_eq!(console.kernel(), "/var/lib/ayaneo3-companion/firmware\n");
        }
    });
}

/// After an update the kernel does not look in our folder any more, but the amplifiers keep their firmware.
#[test]
fn turning_the_tuning_off_also_takes_the_calibration_firmware_away() {
    run(async {
        let mut console = Console::new();
        console.call("set_audio_fix", &[json!(true)]).await.unwrap();
        console.sim.lock().unwrap().dsps = [(true, 1); 2];
        let (op, _) = console.op(Kind::Cleanup);
        console.audio.uninstall(op).await.unwrap();
        console.audio = Audio::new(&console.env);
        console.rule(OFF_L, 2, Does::Fails); // the load and its undo
        console.start().await;
        let state = console.after(3).await;
        let text = state["audio_fix_error"].as_str().unwrap();
        assert!(text.starts_with(UNPROTECTED), "{text}");
        console
            .call("set_audio_fix", &[json!(false)])
            .await
            .unwrap();
        assert_eq!(console.dsps(), [(true, 0); 2]);
        assert_eq!(console.kernel(), "\n");
        assert_eq!(console.audio.state()["audio_profile"], GENERIC);
    });
}

/// It is known that nothing protects the speakers, so a profile that cannot be read then does not count as protection.
#[test]
fn turning_the_tuning_off_trusts_the_known_calibration_firmware_over_a_failed_read() {
    for works in [true, false] {
        run(async {
            let mut console = Console::new();
            console.call("set_audio_fix", &[json!(true)]).await.unwrap();
            console.sim.lock().unwrap().dsps = [(true, 1); 2];
            let (op, _) = console.op(Kind::Cleanup);
            console.audio.uninstall(op).await.unwrap();
            console.audio = Audio::new(&console.env);
            console.rule(OFF_L, 2, Does::Fails); // the load and its undo
            console.start().await;
            console.after(3).await;
            for read in [
                "cget iface=CARD,name=L0 DSP1 Firmware Type",
                "cget iface=CARD,name=R0 DSP1 Firmware Type",
            ] {
                console.rule(read, 1, Does::Fails);
            }
            if !works {
                console.rule(OFF_L, 2, Does::Fails);
            }
            let off = console.call("set_audio_fix", &[json!(false)]).await;
            let state = console.audio.state();
            assert_eq!(off.is_ok(), works, "{off:?}");
            if works {
                assert_eq!(console.dsps(), [(true, 0); 2]);
                assert_eq!(state["audio_fix_error"], "");
            } else {
                let text = state["audio_fix_error"].as_str().unwrap();
                assert!(text.starts_with(UNPROTECTED), "{text}");
                assert_eq!(state["audio_fix_enabled"], true);
            }
        });
    }
}

/// An unreadable DSP profile could hide the calibration firmware, so it must not let the monitor keep sound playing
/// instead of loading protection.
#[test]
fn an_unreadable_dsp_profile_still_tries_to_restore_protection() {
    run(async {
        let mut console = Console::new();
        console.call("set_audio_fix", &[json!(true)]).await.unwrap();
        console.sim.lock().unwrap().dsps = [(true, 1); 2];
        console.changes();
        console.audio = Audio::new(&console.env);
        console.rule("cget iface=CARD,name=", 1000, Does::Fails);
        console.play(true);
        console.start().await;
        let state = console.after(10).await;
        assert_eq!(console.dsps(), [(true, 0); 2]);
        assert_eq!(state["audio_fix_error"], NOT_TUNED);
        let changes = console.changes();
        assert!(
            changes
                .iter()
                .any(|line| line.contains("suspend-sink speakers 1")),
            "{changes:?}"
        );
    });
}

#[test]
fn audio_on_another_console_changes_nothing() {
    run(async {
        let console = Console::new();
        console
            .root
            .write("sys/class/dmi/id/product_name", "AYANEO 2S\n");
        for on in [true, false] {
            let error = console.call("set_audio_fix", &[json!(on)]).await;
            let text = "audio tuning is restricted to AYANEO 3";
            assert_eq!(error.unwrap_err().message(), text);
        }
        let (op, _) = console.op(Kind::Cleanup);
        assert!(console.audio.uninstall(op).await.is_err());
        let (op, _) = console.op(Kind::Work);
        let outcome = calibration::calibrate(&op, "", calibration::SHA256).await;
        let text = "audio recalibration is restricted to AYANEO 3";
        assert_eq!(outcome.saved.unwrap_err().message(), text);
        let amplifiers = mixer::Amplifiers::new(&op, 1, Playback::MayStop);
        assert!(amplifiers.load(mixer::Profile::Calibration).await.is_err());
        assert!(console.changes().is_empty());
        assert_eq!(console.kernel(), "\n");
    });
}

/// 1.5.0 let a calibration run beside a change of the tuning.
#[test]
fn one_change_of_the_amplifiers_runs_at_a_time_and_a_stop_waits_for_it() {
    run(async {
        let console = Console::new();
        let stop = console.start().await;
        let turn = console.audio.speakers.turn.lock().await;
        let set = console.call("reapply_audio_fix", &[]);
        let measure = console.call("recalibrate_audio", &[]);
        let wait = Duration::from_secs(100);
        let both = async { tokio::join!(set, measure) };
        assert!(tokio::time::timeout(wait, both).await.is_err());
        assert!(console.env.programs.ran().is_empty());
        drop(turn);
        // the monitor is between its first and its last step
        let mut waited = 0;
        while console.dsps()[0].0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            waited += 1;
            assert!(waited < 2000);
        }
        stop.request();
        let (op, _) = console.op(Kind::Cleanup);
        console.audio.unload(op).await.unwrap();
        assert_eq!(console.dsps(), [(true, 0); 2]);
        console.changes();
        console.after(300).await;
        assert!(console.changes().is_empty());
    });
}

/// The tuning that failed is not loaded, so measuring the speakers is not offered either.
#[test]
fn a_tuning_that_fails_does_not_offer_calibration() {
    run(async {
        let console = Console::new();
        console.rule("name=R0 DSP1 Firmware Type 0", 1, Does::Fails);
        let error = console
            .call("set_audio_fix", &[json!(true)])
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "could not select firmware for R0 audio DSP"
        );
        assert_eq!(console.audio.state()["audio_calibration_available"], false);
        console.rule("name=R0 DSP1 Firmware Type 0", 1, Does::Fails);
        let error = console.call("reapply_audio_fix", &[]).await.unwrap_err();
        assert_eq!(
            error.message(),
            "could not select firmware for R0 audio DSP"
        );
        assert_eq!(console.audio.state()["audio_calibration_available"], false);
    });
}

#[test]
fn only_the_card_with_both_amplifier_controls_is_used() {
    run(async {
        let console = Console::new();
        let (op, _stop) = console.op(Kind::Work);
        let foreign = "name='Master'\nname='PCM'\n";
        {
            let mut sim = console.sim.lock().unwrap();
            sim.controls = vec![(0, 0, foreign), (1, 0, CONTROLS)];
        }
        assert_eq!(
            mixer::card(&op).await,
            Some(1),
            "a card without both controls"
        );
        {
            let mut sim = console.sim.lock().unwrap();
            sim.controls = vec![(0, 1, CONTROLS), (1, 0, CONTROLS)];
        }
        assert_eq!(
            mixer::card(&op).await,
            Some(1),
            "a failed command names no card"
        );
        {
            let mut sim = console.sim.lock().unwrap();
            sim.controls = vec![(2, 0, CONTROLS)];
        }
        assert_eq!(mixer::card(&op).await, Some(2));
        assert_eq!(mixer::known_card(&op).await.unwrap(), 2);
        console.changes();
        tuning::apply(&op, Playback::MayStop).await.unwrap();
        let changes = console.changes();
        assert!(
            changes.iter().any(|line| line.contains("-c 2 cset")),
            "{changes:?}"
        );
        assert!(
            changes.iter().all(|line| !line.contains("-c 1 cset")),
            "{changes:?}"
        );
        {
            let mut sim = console.sim.lock().unwrap();
            sim.controls = vec![(0, 0, foreign)];
        }
        assert_eq!(mixer::card(&op).await, None);
        let error = mixer::known_card(&op).await.unwrap_err();
        assert_eq!(
            error.message(),
            "AYANEO CS35L41 audio controls were not found"
        );
    });
}

/// A recording stream is not playback: it must not stop the background tuning.
#[test]
fn only_a_playback_stream_makes_the_tuning_wait() {
    run(async {
        let console = Console::new();
        console
            .root
            .write("proc/asound/card1/pcm0c/sub0/status", "state: RUNNING\n");
        let (op, _stop) = console.op(Kind::Work);
        let warning = tuning::apply(&op, Playback::Keeps).await.unwrap();
        assert!(warning.is_none());
        assert_eq!(console.kernel().trim(), tuning::FOLDER);
        assert_eq!(console.dsps(), [(true, 0); 2]);
    });
}

/// After R0 could not be loaded on, the retry has to load R0 again, not L0.
#[test]
fn a_failed_load_on_is_retried_on_the_same_amplifier() {
    run(async {
        let console = Console::new();
        console.rule("name=R0 DSP1 Firmware Load on", 1, Does::Fails);
        let (op, _stop) = console.op(Kind::Work);
        let amplifiers = mixer::Amplifiers::new(&op, 1, Playback::Keeps);
        let error = amplifiers
            .load(mixer::Profile::Protection)
            .await
            .unwrap_err();
        assert_eq!(error.message(), "could not reload R0 audio DSP");
        assert_eq!(console.dsps(), [(true, 0); 2]);
    });
}

/// A sink that closes shortly after it is suspended must be noticed before the change is refused.
#[test]
fn a_close_after_suspending_the_sinks_gets_its_short_pause() {
    run(async {
        let console = Console::new();
        console.play(true);
        {
            let mut sim = console.sim.lock().unwrap();
            sim.stubborn = false;
            sim.close_after_suspend = Some(Duration::from_millis(200));
        }
        let (op, _stop) = console.op(Kind::Work);
        let warning = tuning::apply(&op, Playback::Suspends).await.unwrap();
        assert!(warning.is_none());
        let changes = console.changes();
        assert!(
            changes
                .iter()
                .any(|line| line.contains("suspend-sink speakers 1")),
            "{changes:?}"
        );
        assert!(
            changes
                .iter()
                .any(|line| line.contains("suspend-sink speakers 0")),
            "{changes:?}"
        );
        for service in ["systemctl", "SIGKILL"] {
            assert!(
                !changes.iter().any(|line| line.contains(service)),
                "{changes:?}"
            );
        }
        assert_eq!(console.dsps(), [(true, 0); 2]);
    });
}

/// A card that closes a moment after SIGKILL is waited for, not reported busy at once.
#[test]
fn the_card_may_still_show_running_for_a_moment_after_it_was_stopped() {
    run(async {
        let console = Console::new();
        console.play(true);
        console.sim.lock().unwrap().close_after_kill = Some(Duration::from_millis(500));
        let (op, _stop) = console.op(Kind::Work);
        let started = tokio::time::Instant::now();
        let warning = tuning::apply(&op, Playback::MayStop).await.unwrap();
        assert!(warning.is_none());
        assert!(
            started.elapsed() >= Duration::from_millis(500),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(console.root.read(STATUS).trim(), "closed");
        assert_eq!(console.dsps(), [(true, 0); 2]);
    });
}

/// A card that stays RUNNING is given the full two seconds, then refused.
#[test]
fn a_card_that_never_closes_gives_up_after_two_seconds() {
    run(async {
        let console = Console::new();
        console.play(true);
        console.sim.lock().unwrap().close_after_kill = Some(Duration::from_secs(30));
        let (op, _stop) = console.op(Kind::Work);
        let started = tokio::time::Instant::now();
        let error = tuning::apply(&op, Playback::MayStop).await.unwrap_err();
        assert_eq!(error.message(), BUSY);
        assert!(
            started.elapsed() >= Duration::from_secs(2),
            "gave up after {:?}",
            started.elapsed()
        );
    });
}

/// The tuning needs both SteamOS' files and the kernel's extra folder.
#[test]
fn the_tuning_needs_both_the_system_files_and_the_kernel_path() {
    run(async {
        for missing in ["firmware", "kernel path"] {
            let console = Console::new();
            match missing {
                "firmware" => {
                    for ending in COEFFICIENTS {
                        let path = format!("{}{ending}", tuning::SYSTEM);
                        let _ = std::fs::remove_file(console.at().path(&path));
                    }
                }
                _ => std::fs::remove_file(console.at().path(tuning::KERNEL_PATH)).unwrap(),
            }
            let stop = console.start().await;
            let state = console.after(2).await;
            assert_eq!(state["audio_fix_supported"], false, "{missing}");
            assert_eq!(state["audio_fix_error"], "", "{missing}");
            let changes = console.changes();
            assert!(changes.is_empty(), "{missing}: {changes:?}");
            stop.request();
        }
    });
}

/// A copy that differs from SteamOS' file is replaced with the current one.
#[test]
fn a_copy_of_the_system_firmware_is_replaced_when_it_differs() {
    let scratch = Scratch::new();
    let root = scratch.root();
    let name = tuning::ALIASES[0];
    let target = format!("{name}.bin.zst");
    scratch.write(&format!("{}{}", tuning::SYSTEM, ".bin.zst"), "new");
    tuning::put(&root, &target, b"old").unwrap();
    assert_eq!(std::fs::read(tuning::ours(&root, &target)).unwrap(), b"old");
    assert!(tuning::alias(&root, name, COEFFICIENTS).unwrap());
    assert_eq!(std::fs::read(tuning::ours(&root, &target)).unwrap(), b"new");
}

/// An old copy that cannot be removed is an error, not a cleanup that silently succeeded.
#[test]
fn an_old_firmware_copy_that_cannot_be_removed_is_an_error() {
    let scratch = Scratch::new();
    let root = scratch.root();
    let name = tuning::ALIASES[0];
    scratch.write(&format!("{}{}", tuning::SYSTEM, ".bin.zst"), "new");
    tuning::put(&root, &format!("{name}.bin.zst"), b"new").unwrap();
    let blocked = tuning::ours(&root, &format!("{name}.bin.xz"));
    std::fs::create_dir_all(blocked.join("keep")).unwrap();
    let result = tuning::alias(&root, name, COEFFICIENTS);
    assert!(
        result.is_err(),
        "an old copy that could not be removed was reported as removed"
    );
    assert!(blocked.is_dir());
}

/// `/usr/bin/date` answers something that is not a date: the local time falls back to UTC.
#[test]
fn a_date_that_is_not_a_date_falls_back_to_utc() {
    run(async {
        let mut console = Console::new();
        console.env.programs = Programs::fake(|_| ended(0, "garbage-date-output\n"));
        let (op, _stop) = console.op(Kind::Work);
        let time = calibration::local_time(&op).await;
        let like = |(c, like): (u8, u8)| match like {
            b'0' => c.is_ascii_digit(),
            _ => c == like,
        };
        assert_eq!(time.len(), 19, "{time}");
        assert!(
            time.bytes().zip(*b"0000-00-00 00:00:00").all(like),
            "{time}"
        );
        assert_ne!(time, "garbage-date-output");
    });
}

/// The kernel and other programs read the firmware files; an old restrictive mode must not survive our write.
#[cfg(unix)]
mod permissions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_firmware_copy_is_readable_and_its_new_folder_is_0755() {
        let scratch = Scratch::new();
        let root = scratch.root();
        let name = "permissions.bin";
        tuning::put(&root, name, b"old").unwrap();
        let path = tuning::ours(&root, name);
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
        tuning::put(&root, name, b"new").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644, "{mode:o}");
    }

    #[test]
    fn a_firmware_folder_created_under_a_restrictive_umask_is_still_0755() {
        let done = crate::core::testing::alone("audio::tests::permissions::the_folder_alone")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&done.stdout);
        let errors = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{text}: {errors}");
        assert!(text.contains("folder mode: 755"), "{text}");
    }

    #[test]
    #[ignore = "started by the test above"]
    fn the_folder_alone() {
        nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o077));
        let scratch = Scratch::new();
        let root = scratch.root();
        tuning::put(&root, "x.bin", b"data").unwrap();
        let folder = tuning::ours(&root, "x.bin").parent().unwrap().to_path_buf();
        let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
        println!("folder mode: {mode:o}");
    }
}

// the amplifiers' devices have a colon in their names, which Windows does not allow
#[cfg(unix)]
mod recalibration {
    use super::*;

    const VARIABLE: &str = "sys/firmware/efi/efivars/CirrusSmartAmpCalibrationData-02f9af02-7734-4233-b43d-93fe5aa35db3";
    const POWER: &str = "sys/devices/i2c-7/amp0/power/control";
    const SUMMARY: &str = "2026-12-20 11:22:33 · L 11956 · R 11477 · 23 °C · Restart required";
    const TYPE_0: &str = "name=L0 DSP1 Firmware Type 0";

    /// A console with the tuning loaded that can measure its speakers.
    async fn console() -> Console {
        let mut console = Console::new();
        let root = &console.root;
        root.write(VARIABLE, efi::tests::sample());
        root.write("usr/bin/i2ctransfer", "");
        root.write("usr/bin/aplay", "");
        std::fs::create_dir_all(root.0.join(calibration::DEVICES)).unwrap();
        for n in 0..2 {
            let device = format!("sys/devices/i2c-7/amp{n}");
            root.write(&format!("{device}/power/control"), "auto\n");
            let link = format!("{}/{}{n}", calibration::DEVICES, calibration::DEVICE);
            std::os::unix::fs::symlink(root.0.join(device), root.0.join(link)).unwrap();
        }
        console.call("set_audio_fix", &[json!(true)]).await.unwrap();
        let data = b"coefficients";
        tuning::put(&console.at(), &format!("{}.bin", calibration::NAME), data).unwrap();
        console.audio.coefficients = dk::fs::sha256(data).leak();
        console.changes();
        console
    }

    impl Console {
        fn variable(&self) -> Vec<u8> {
            std::fs::read(self.root.0.join(VARIABLE)).unwrap()
        }

        fn resistances(&self) -> [u16; 2] {
            let records = efi::decode(&self.variable()).unwrap();
            records.map(|record| record.resistance)
        }

        async fn recalibrate(&self) -> Result<Value, Error> {
            self.call("recalibrate_audio", &[]).await
        }
    }

    #[test]
    fn both_speakers_are_measured_and_saved_with_a_backup() {
        run(async {
            let console = console().await;
            console.sim.lock().unwrap().stubborn = false;
            console.play(true);
            let before = console.variable();
            assert_eq!(console.recalibrate().await.unwrap(), Value::Null);
            assert_eq!(console.resistances(), [11956, 11477]);
            let state = console.audio.state();
            assert_eq!(state[LAST], SUMMARY);
            assert_eq!(state["audio_fix_error"], "");
            assert_eq!(state["audio_calibration_available"], true);
            let saved = SUMMARY.strip_suffix(" · Restart required").unwrap();
            assert_eq!(console.env.saved.get(LAST).unwrap(), Some(json!(saved)));
            assert_eq!(console.dsps(), [(true, 0); 2]);
            assert_eq!(console.root.read(POWER), "auto");
            let digest = &dk::fs::sha256(&before)[..12];
            let copy = format!("CirrusSmartAmpCalibrationData-20261220-112233-{digest}.bin");
            let folder = console.root.0.join(backups::FOLDER).join(efi::BACKUPS);
            assert_eq!(std::fs::read(folder.join(copy)).unwrap(), before);
            let changes = console.changes();
            let aplay = "/usr/bin/aplay -q -D hw:1,0 -f S16_LE -c 2 -r 48000 /dev/zero";
            let i2c = "/usr/bin/i2ctransfer -f -y 7";
            let order = [
                "suspend-sink speakers 1".to_owned(),
                "name=R0 DSP1 Firmware Type 1".to_owned(),
                format!("{i2c} w8@0x40 0x02 0x80 0x02 0x68 0x00 0x00 0x00 0x00"),
                format!("{i2c} w8@0x41 0x02 0x80 0x02 0x6c 0x00 0x00 0x00 0x17"),
                aplay.to_owned(),
                "(stopped)".to_owned(),
                "/usr/bin/chattr -i".to_owned(),
                "/usr/bin/chattr +i".to_owned(),
                TYPE_0.to_owned(),
                "suspend-sink speakers 0".to_owned(),
            ];
            assert!(!changes.iter().any(|line| line.contains("systemctl")));
            let at = order.map(|text| changes.iter().position(|line| line.contains(&text)));
            assert!(
                at.iter().all(Option::is_some) && at.is_sorted(),
                "{at:?} {changes:#?}"
            );
        });
    }

    #[test]
    fn a_calibration_is_refused_while_something_plays() {
        run(async {
            let console = console().await;
            console.play(true);
            let before = (console.variable(), console.kernel());
            let error = console.recalibrate().await.unwrap_err();
            assert_eq!(error.message(), BUSY);
            only_suspended(&console.changes());
            assert_eq!((console.variable(), console.kernel()), before);
            assert_eq!(console.dsps(), [(true, 0); 2]);
            assert_eq!(console.env.saved.get(LAST).unwrap(), None);
            let state = console.audio.state();
            assert_eq!(state["audio_fix_error"], BUSY);
            assert_eq!(state["audio_profile"], TUNED);
            assert_eq!(state["audio_calibration_available"], true);
        });
    }

    /// The driver then refuses the protecting firmware, so the sound is stopped for it.
    #[test]
    fn sound_that_starts_during_a_calibration_does_not_keep_its_firmware() {
        run(async {
            let console = console().await;
            console.sim.lock().unwrap().strict = true;
            console.rule("/usr/bin/aplay", 1, Does::Plays);
            console.recalibrate().await.unwrap();
            assert_eq!(console.dsps(), [(true, 1); 2]);
            assert_eq!(console.audio.state()["audio_fix_error"], UNPROTECTED);
            let state = console.after(5).await;
            assert_eq!(console.dsps(), [(true, 0); 2]);
            assert_eq!(state["audio_fix_error"], "");
            assert_eq!(state["audio_calibration_available"], true);
            let changes = console.changes();
            assert!(
                changes.iter().any(|line| line.contains(START)),
                "{changes:#?}"
            );
        });
    }

    /// The driver refused the first step, so the speakers never lost their protection.
    #[test]
    fn sound_that_starts_before_the_first_load_is_only_a_refusal() {
        run(async {
            let console = console().await;
            console.sim.lock().unwrap().strict = true;
            console.rule(OFF_L, 1, Does::Plays);
            let error = console.recalibrate().await.unwrap_err();
            assert_eq!(error.message(), BUSY);
            assert_eq!(console.audio.state()["audio_fix_error"], BUSY);
            assert_eq!(console.dsps(), [(true, 0); 2]);
            console.after(60).await;
            let changes = console.changes();
            assert!(
                !changes.iter().any(|line| line.contains("systemctl")),
                "{changes:#?}"
            );
        });
    }

    /// The speakers are never left on the firmware that measures them, which does not protect them.
    #[test]
    fn a_calibration_that_went_wrong_protects_the_speakers_and_works_when_made_again() {
        run(every_trouble(
            "recalibrate_audio",
            console,
            |console| &console.env,
            async |console| {
                // the tests' clock stands still, and a copy is named by its second
                let copies = console.root.0.join(backups::FOLDER);
                let _ = std::fs::remove_dir_all(copies);
                if console.audio.state()["audio_calibration_available"] == false {
                    // the last look at the amplifiers failed; what the refusal asks for
                    console.call("reapply_audio_fix", &[]).await.unwrap();
                }
                console.sim.lock().unwrap().stubborn = false;
                console.play(true);
                let op = console.op(Kind::Work).0;
                console.audio.call(op, "recalibrate_audio", vec![]).await
            },
            async |console| {
                assert_eq!(console.dsps(), [(true, 0); 2]);
                let ran = console.changes();
                let last = |text: &str| ran.iter().rposition(|line| line.contains(text));
                let [off, on] = ["speakers 1", "speakers 0"].map(last);
                assert!(off <= on, "no sound: {ran:#?}");
                assert_eq!(last("systemctl"), None, "{ran:#?}");
                let look = console.op(Kind::Work).0;
                console.audio.look(look).await.unwrap();
                json!([console.audio.state(), console.resistances()])
            },
        ));
    }

    #[test]
    fn an_unsafe_measurement_is_never_saved() {
        run(async {
            for (measured, text) in [
                (
                    [11956, 20000],
                    "measured speaker resistance changed by an unsafe amount",
                ),
                (
                    [0, 11477],
                    "speaker calibration did not complete on both channels",
                ),
            ] {
                let console = console().await;
                console.sim.lock().unwrap().measured = measured;
                let before = console.variable();
                let error = console.recalibrate().await.unwrap_err();
                assert_eq!(error.message(), text);
                assert_eq!(console.variable(), before);
                assert!(!console.changes().iter().any(|line| line.contains("chattr")));
                assert_eq!(console.dsps(), [(true, 0); 2]);
                assert_eq!(console.audio.state()["audio_calibration_available"], true);
                assert_eq!(console.audio.state()["audio_fix_error"], text);
            }
        });
    }

    #[test]
    fn a_playback_that_ends_and_a_locked_variable_are_failures() {
        run(async {
            for (rule, text) in [
                (
                    "/usr/bin/aplay",
                    "audio calibration playback stopped unexpectedly",
                ),
                ("chattr -i", "could not unlock audio calibration EFI"),
                ("w8@0x41", "could not write a speaker amplifier"),
            ] {
                let console = console().await;
                if rule.ends_with("aplay") {
                    console.sim.lock().unwrap().measured = [0, 0];
                }
                console.rule(rule, 1, Does::Fails);
                let before = console.variable();
                let error = console.recalibrate().await.unwrap_err();
                assert_eq!(error.message(), text);
                assert_eq!(console.variable(), before);
                assert_eq!(console.dsps(), [(true, 0); 2]);
            }
        });
    }

    /// 1.5.0 said that the calibration failed, so it was done again for nothing.
    #[test]
    fn what_fails_after_the_calibration_was_saved_is_only_a_warning() {
        run(async {
            let console = console().await;
            console.rule("chattr +i", 1, Does::Fails);
            assert_eq!(console.recalibrate().await.unwrap(), Value::Null);
            assert_eq!(console.resistances(), [11956, 11477]);
            let state = console.audio.state();
            let text = "could not relock audio calibration EFI";
            assert_eq!(state["audio_fix_error"], text);
            assert_eq!(state[LAST], SUMMARY);
            assert_eq!(state["audio_calibration_available"], true);
            let console = self::console().await;
            std::fs::remove_dir_all(console.root.0.join("settings")).unwrap();
            console.root.write("settings", "not a folder");
            assert_eq!(console.recalibrate().await.unwrap(), Value::Null);
            let state = console.audio.state();
            let text = state["audio_fix_error"].as_str().unwrap();
            assert!(text.starts_with("the calibration summary could not be saved: "));
            assert_eq!(state[LAST], SUMMARY);
        });
    }

    /// 1.5.0 tried once and then left the speakers without protection.
    #[test]
    fn the_protecting_firmware_is_loaded_again_until_it_is_there() {
        run(async {
            let console = console().await;
            console.rule(TYPE_0, 2, Does::Fails);
            console.recalibrate().await.unwrap();
            assert_eq!(console.dsps(), [(true, 0); 2]);
            assert_eq!(console.audio.state()["audio_fix_error"], "");

            console.rule(TYPE_0, 5, Does::Fails);
            // the clock of the test stands still, and no backup is ever replaced
            std::fs::remove_dir_all(console.root.0.join(backups::FOLDER)).unwrap();
            console.recalibrate().await.unwrap();
            assert_eq!(console.dsps()[0].1, 1);
            let state = console.audio.state();
            assert_eq!(state["audio_fix_error"], UNPROTECTED);
            assert_eq!(state["audio_calibration_available"], false);
            assert_eq!(state["audio_profile"], "Installed, not active");
            console.play(true);
            // also while a game plays: the gap in its sound is better than damaged speakers
            let state = console.after(120).await;
            assert_eq!(console.dsps(), [(true, 0); 2]);
            assert_eq!(state["audio_fix_error"], "");
            assert_eq!(state["audio_calibration_available"], true);
        });
    }

    #[test]
    fn a_stop_ends_a_calibration_before_anything_is_saved() {
        run(async {
            let console = console().await;
            let (op, stop) = console.op(Kind::Work);
            let before = console.variable();
            let call = console.audio.call(op, "recalibrate_audio", vec![]);
            let stops = async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                stop.request();
                tokio::time::Instant::now()
            };
            let (result, stopped) = tokio::join!(call, stops);
            assert_eq!(result.unwrap_err().message(), "Companion is stopping.");
            assert!(stopped.elapsed() < Duration::from_secs(2));
            assert_eq!(console.variable(), before);
            assert_eq!(console.dsps(), [(true, 0); 2]);
            assert!(console.changes().contains(&"(stopped)".to_owned()));
        });
    }

    #[test]
    fn a_calibration_needs_the_tuning_and_its_tools() {
        run(async {
            let console = console().await;
            std::fs::remove_file(console.root.0.join("usr/bin/aplay")).unwrap();
            let error = console.recalibrate().await.unwrap_err();
            let text = "SteamOS audio calibration tools are unavailable";
            assert_eq!(error.message(), text);
            console.sim.lock().unwrap().dsps[1].0 = false;
            let error = console.recalibrate().await.unwrap_err();
            assert_eq!(error.message(), NOT_READY);
            assert!(console.changes().is_empty());
        });
    }

    /// A load that "succeeded" while the DSP still reports another type is not protection.
    #[test]
    fn the_protecting_firmware_is_checked_and_tries_three_times() {
        run(async {
            let console = console().await;
            console.sim.lock().unwrap().measured = [0, 11477];
            console.rule(
                "cget iface=CARD,name=R0 DSP1 Firmware Type",
                1000,
                Does::Fails,
            );
            let (op, _stop) = console.op(Kind::Work);
            let time = "2026-12-20 11:22:33";
            let outcome = calibration::calibrate(&op, time, console.audio.coefficients).await;
            assert!(
                outcome.unprotected,
                "protection that could not be confirmed was reported as active"
            );
            assert_eq!(
                outcome.saved.unwrap_err().message(),
                "speaker calibration did not complete on both channels"
            );
            let changes = console.changes();
            let tries = changes
                .iter()
                .filter(|line| line.contains("name=R0 DSP1 Firmware Type 0"))
                .count();
            assert_eq!(tries, 3, "{changes:?}");
            assert_eq!(console.dsps(), [(true, 0); 2]);
        });
    }

    /// The download is unverified when it did not come from the checked hash; such bytes must not be kept.
    #[test]
    fn coefficients_that_cannot_be_verified_are_never_stored() {
        run(async {
            let console = console().await;
            let file = tuning::ours(&console.at(), &format!("{}.bin", calibration::NAME));
            std::fs::remove_file(&file).unwrap();
            let expected = console.audio.coefficients;
            let (op, _stop) = console.op(Kind::Work);
            let time = "2026-12-20 11:22:33";
            let _ = calibration::calibrate(&op, time, expected).await;
            if let Ok(stored) = std::fs::read(&file) {
                assert_eq!(
                    dk::fs::sha256(&stored),
                    expected,
                    "unverified calibration coefficients were stored"
                );
            }
        });
    }
}
