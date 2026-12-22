// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use std::time::{Duration, SystemTime};

use super::*;
use crate::core::Name;
use crate::core::programs::{Programs, ended};
use crate::core::testing::trial::every_trouble;
use crate::core::testing::{Scratch, env, op, run, vectors, vectors_of};
use crate::core::work::Kind;

const SCRIPT: &str = "home/deck/.config/gamescope/scripts/ayaneo.ayaneo3.oled.lua";
const EDID: &str = "home/deck/.config/gamescope/edid.bin";
const OLD: &str = "etc/gamescope/scripts/00-gamescope/displays/ayaneo.ayaneo3.oled.lua";
const NATIVE: &str = "usr/share/gamescope/scripts/00-gamescope/displays/ayaneo.ayaneo3.oled.lua";
const BACKUPS: &str = "home/.ayaneo3companion-backups/display-definition";
const THEIRS: &str = "-- somebody else's\n";
const CONFIRM: &str =
    "display definition replacement requires confirmation; previous hardware settings restored";

/// What the helper process does; elsewhere than on unix only roughly.
fn helper(args: &[String], data: &[u8]) -> i32 {
    #[cfg(unix)]
    return io::run(args, data);
    #[cfg(not(unix))]
    {
        let folder = Path::new(&args[3]).join("gamescope/scripts");
        let file = folder.join(&args[4]);
        match args[0].as_str() {
            "write" => {
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(file, data).unwrap();
                0
            }
            _ if file.exists() => {
                std::fs::remove_file(file).unwrap();
                0
            }
            _ => 2,
        }
    }
}

struct Console {
    root: Scratch,
    env: Env,
    display: Display,
}

impl Console {
    fn over(root: Scratch) -> Self {
        let mut env = env(&root);
        env.programs = Programs::fake_with_input(|argv, data| match argv[1].as_str() {
            "display-io" => ended(helper(&argv[2..], data), ""),
            _ => ended(0, ""),
        });
        let display = Display::new(&env);
        Self { root, env, display }
    }

    fn new() -> Self {
        Self::over(Scratch::ayaneo3())
    }

    fn op(&self, kind: Kind) -> Op {
        op(&self.env, Name::Display, kind).0
    }

    async fn start(&self) {
        self.display.start(self.op(Kind::Start)).await.unwrap();
    }

    /// Unload as the core does: the monitor's thread may still be finishing its check when unload returns.
    async fn stop(&self) {
        self.display.unload(self.op(Kind::Cleanup)).await.unwrap();
        self.env.shared.drain(Name::Display).await;
    }

    /// Stop, take the hardware part away and start as the next version does.
    async fn update(&mut self) {
        self.stop().await;
        let op = self.op(Kind::Cleanup);
        self.display.uninstall(op).await.unwrap();
        self.display = Display::new(&self.env);
    }

    async fn set(&self, on: bool, replace: bool) -> Result<Value, Error> {
        let args = vec![json!(on), json!(replace)];
        let op = self.op(Kind::Work);
        self.display.call(op, "set_screen_fix", args).await
    }

    async fn refused(&self, on: bool, replace: bool) -> String {
        let error = self.set(on, replace).await.unwrap_err();
        assert!(error.is_refusal());
        error.message().to_owned()
    }

    async fn look(&self, field: &str) -> Value {
        self.display.look(self.op(Kind::Work)).await.unwrap();
        self.display.state()[field].clone()
    }

    fn script(&self) -> Option<String> {
        std::fs::read_to_string(self.root.0.join(SCRIPT)).ok()
    }

    fn saved(&self) -> Option<Value> {
        self.env.saved.get(SAVED).unwrap()
    }

    fn backups(&self) -> usize {
        std::fs::read_dir(self.root.0.join(BACKUPS)).map_or(0, Iterator::count)
    }

    /// gamescope runs since 500 s, or began `later`.
    fn gamescope(&self, pid: u32, later: u64) {
        let _ = std::fs::remove_dir_all(self.root.0.join("proc"));
        self.root.write("proc/uptime", "1000.25 5000.00\n");
        self.root.write("proc/7/comm", "steam\n");
        self.root
            .write(&format!("proc/{pid}/comm"), "gamescope-wl\n");
        let stat = format!(
            "{pid} (gamescope) wl) S{} {} 0 0\n",
            " 0".repeat(18),
            (500 + later) * 100
        );
        self.root.write(&format!("proc/{pid}/stat"), stat);
    }

    fn written(&self, path: &str, seconds_ago: u64) {
        let file = File::options().write(true).open(self.root.0.join(path));
        let time = SystemTime::now() - Duration::from_secs(seconds_ago);
        file.unwrap().set_modified(time).unwrap();
    }
}

fn ours() -> String {
    String::from_utf8(script::OURS.to_vec()).unwrap()
}

/// This panel's EDID as gamescope publishes it, and how it should be.
fn edid_pair() -> (Vec<u8>, Vec<u8>) {
    let case = &vectors("display", "patch_ayaneo_edid")[0];
    let hex = case["in"][0].as_str().unwrap();
    let byte = |at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap();
    let data: Vec<u8> = (0..hex.len()).step_by(2).map(byte).collect();
    let after = edid::patched(&data).unwrap();
    assert_ne!(data, after);
    (data, after)
}

#[test]
fn the_definition_is_that_of_1_5_0() {
    let script = vectors_of("display", "script");
    let hex: String = script::OURS.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(script["text"], hex);
    assert_eq!(script["name"], script::NAME);
    let found = |data: &str| {
        let root = Scratch::new();
        root.write("script", data);
        let found = Found::at(&root.0.join("script"), None);
        (found.owned(), found.current())
    };
    let ours = ours();
    assert_eq!(found(&ours), (true, true));
    assert_eq!(found(&ours.replace('\n', "\r\n")), (true, true));
    assert_eq!(found(&format!("{ours}-- more\n")), (true, false));
    // the first public version had no marker
    let first = ours.split_once('\n').unwrap().1;
    assert!(
        script["older"]
            .as_array()
            .unwrap()
            .contains(&json!(dk::fs::sha256(first.as_bytes())))
    );
    assert_eq!(found(first), (true, false));
    assert_eq!(found(THEIRS), (false, false));
    let large = format!("{ours}{}", " ".repeat(script::MAX_BYTES as usize));
    assert_eq!(found(&large), (false, false));
}

#[test]
fn the_switch_installs_saves_and_removes() {
    run(async {
        let console = Console::new();
        assert_eq!(console.display.state()["screen_installed"], false);
        console.start().await;
        assert_eq!(console.script(), None);
        assert_eq!(console.saved(), None);
        assert_eq!(console.set(true, false).await.unwrap(), Value::Null);
        assert_eq!(console.script().unwrap(), ours());
        assert_eq!(console.saved(), Some(json!(true)));
        let state = console.display.state();
        for (field, expected) in [
            ("screen_installed", json!(true)),
            ("screen_conflict", json!(false)),
            ("screen_restart_needed", json!(false)),
            ("screen_native", json!(false)),
            ("screen_fix_enabled", json!(true)),
            ("edid_patched", json!(false)),
            ("edid_game_nits", json!(0)),
        ] {
            assert_eq!(state[field], expected, "{field}");
        }
        console.set(false, false).await.unwrap();
        assert_eq!(console.script(), None);
        assert_eq!(console.saved(), Some(json!(false)));
        console.set(false, false).await.unwrap();
        for wrong in [
            vec![],
            vec![json!(1), json!(false)],
            vec![json!(true), json!("")],
        ] {
            let op = console.op(Kind::Work);
            let error = console.display.call(op, "set_screen_fix", wrong).await;
            assert_eq!(error.unwrap_err().message(), "Expected a boolean value");
        }
        assert_eq!(console.script(), None);
    });
}

#[test]
fn the_same_definition_is_not_written_again() {
    run(async {
        let console = Console::new();
        console.set(true, false).await.unwrap();
        console.env.programs.ran();
        console.set(true, false).await.unwrap();
        assert!(console.env.programs.ran().is_empty());
    });
}

#[test]
fn a_definition_of_others_needs_consent_and_comes_back() {
    run(async {
        let mut console = Console::new();
        console.root.write(SCRIPT, THEIRS);
        assert_eq!(console.look("screen_conflict").await, true);
        assert_eq!(console.refused(true, false).await, CONFIRM);
        assert_eq!(console.script().unwrap(), THEIRS);
        assert_eq!((console.backups(), console.saved()), (0, None));
        let text = console.refused(false, false).await;
        assert!(text.starts_with("another AYANEO 3 gamescope definition is installed"));

        console.set(true, true).await.unwrap();
        assert_eq!(console.script().unwrap(), ours());
        assert_eq!(console.backups(), 1);
        assert_eq!(console.look("screen_conflict").await, false);

        // every update uninstalls first; the consent still holds for that one definition
        console.update().await;
        assert_eq!(console.script().unwrap(), THEIRS);
        console.start().await;
        assert_eq!(console.script().unwrap(), ours());
        assert_eq!(console.backups(), 1);
        console.update().await;
        console.root.write(SCRIPT, "-- a new one\n");
        console.start().await;
        assert_eq!(console.script().unwrap(), "-- a new one\n");
        assert!(console.env.diag.find("restore_failed").is_some());
        assert_eq!(console.look("screen_conflict").await, true);
        assert_eq!(console.look("screen_fix_enabled").await, true);

        console.set(true, true).await.unwrap();
        assert_eq!(console.backups(), 2);
        console.set(false, false).await.unwrap();
        assert_eq!(console.script().unwrap(), "-- a new one\n");
        console.set(true, true).await.unwrap();
        assert_eq!(console.backups(), 2, "the same one is kept once");
    });
}

#[test]
fn a_profile_of_steamos_wins() {
    run(async {
        let mut console = Console::new();
        console.root.write(SCRIPT, THEIRS);
        console.set(true, true).await.unwrap();
        console.update().await;
        console.start().await;
        console.root.write(NATIVE, "-- shipped\n");
        let (before, after) = edid_pair();
        console.root.write(EDID, &before);
        console.display = Display::new(&console.env);
        console.start().await;
        assert_eq!(
            console.script(),
            None,
            "not even the one that was replaced comes back"
        );
        assert_eq!(console.look("screen_native").await, true);
        assert_eq!(console.look("screen_fix_enabled").await, true);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            std::fs::read(console.root.0.join(EDID)).unwrap(),
            after,
            "the peak is still set"
        );
        console.set(false, false).await.unwrap();
        tokio::time::sleep(Duration::from_secs(2)).await;
        console.root.write(EDID, &before);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(std::fs::read(console.root.0.join(EDID)).unwrap(), before);
    });
}

#[test]
fn a_start_follows_the_choice_or_what_older_releases_left() {
    run(async {
        // what is saved, what is in /etc, what the user has; then the user's, /etc gone, the choice saved and shown
        let old = format!("{}-- older\n", ours());
        let ours = ours();
        let (on, off) = (Some(true), Some(false));
        for (saved, etc, user, expected, etc_gone, choice) in [
            (None, None, None, None, true, None),
            (None, Some(&*ours), None, Some(&*ours), true, on),
            (None, None, Some(&*old), Some(&*ours), true, on),
            (None, Some(THEIRS), None, None, false, None),
            (on, None, None, Some(&*ours), true, on),
            (on, Some(THEIRS), None, Some(&*ours), false, on),
            (on, Some(&*ours), Some(&*ours), Some(&*ours), true, on),
            (on, None, Some(THEIRS), Some(THEIRS), true, on),
            (off, Some(&*ours), Some(&*ours), None, true, off),
            (off, None, Some(THEIRS), Some(THEIRS), true, off),
        ] {
            let console = Console::new();
            if let Some(saved) = saved {
                let saved = [(SAVED, Some(json!(saved)))];
                console.env.saved.update(&saved).unwrap();
            }
            for (path, text) in [(OLD, etc), (SCRIPT, user)] {
                if let Some(text) = text {
                    console.root.write(path, text);
                }
            }
            console.start().await;
            let case = format!("{saved:?} {etc:?} {user:?}");
            assert_eq!(console.script().as_deref(), expected, "{case}");
            assert_eq!(!console.root.0.join(OLD).exists(), etc_gone, "{case}");
            assert_eq!(console.saved(), choice.map(Value::from), "{case}");
            let shown = console.display.state()["screen_fix_enabled"].clone();
            assert_eq!(shown, choice.unwrap_or_default(), "{case}");
        }
    });
}

#[test]
fn copies_of_the_old_place_are_taken_over_before_they_are_needed() {
    run(async {
        let console = Console::new();
        let name = "ayaneo.ayaneo3.oled.lua-20261101-120000-0123456789ab.bak";
        let old = format!("var/lib/ayaneo3-companion/display-definition/{name}");
        console.root.write(&old, THEIRS);
        console.root.write(SCRIPT, THEIRS);
        let saved = [(SAVED, Some(json!(true)))];
        console.env.saved.update(&saved).unwrap();
        console.start().await;
        assert_eq!(console.script().unwrap(), ours());
        console.set(false, false).await.unwrap();
        assert_eq!(console.script().unwrap(), THEIRS);
    });
}

#[test]
fn the_newest_copy_of_others_comes_back() {
    let console = Console::new();
    let copy = |name: &str, text: &str, ago| {
        let path = format!("{BACKUPS}/ayaneo.ayaneo3.oled.lua-{name}.bak");
        console.root.write(&path, text);
        console.written(&path, ago);
    };
    let replaced = || script::replaced(&console.op(Kind::Work));
    assert_eq!(replaced(), None);
    // local time in the name of 1.5.0, UTC since
    copy("20261220-140000-a", "-- first\n", 60);
    copy("20261220-130000-b", "-- second\n", 30);
    copy("20261220-150000-c", &ours(), 10);
    console.root.write(&format!("{BACKUPS}/notes.txt"), "x");
    assert_eq!(replaced().unwrap(), b"-- second\n");
}

#[test]
fn what_cannot_be_saved_is_undone() {
    run(async {
        for before in [None, Some(THEIRS.to_owned()), Some(ours() + "-- older\n")] {
            let console = Console::new();
            if let Some(before) = &before {
                console.root.write(SCRIPT, before);
            }
            console.env.saved.load();
            std::fs::remove_dir_all(console.root.0.join("settings")).unwrap();
            console.root.write("settings", "not a folder");
            let text = console.refused(true, true).await;
            assert!(
                text.ends_with("; previous hardware settings restored"),
                "{text}"
            );
            assert!(!text.contains("ayaneo3-test"), "{text}");
            assert_eq!(console.script(), before);
            assert_eq!(console.display.state()["screen_fix_enabled"], false);
        }
    });
}

#[test]
fn a_failing_helper_is_told_without_paths_and_changes_nothing() {
    run(async {
        let mut console = Console::new();
        let mut failing = console.env.clone();
        // it fails, or says that it wrote and did not
        for code in [1, 0] {
            failing.programs = Programs::fake(move |_| ended(code, ""));
            std::mem::swap(&mut console.env, &mut failing);
            let text = console.refused(true, false).await;
            assert!(text.contains("the display definition; previous"), "{text}");
            assert!(!text.contains('/'), "{text}");
            assert_eq!(console.script(), None);
            std::mem::swap(&mut console.env, &mut failing);
        }
        console.set(true, false).await.unwrap();
        std::mem::swap(&mut console.env, &mut failing);
        console.env.programs =
            Programs::fake(|_| Err(Error::new(dk::process::TIMED_OUT, "/home/x")));
        let text = console.refused(false, false).await;
        assert_eq!(
            text,
            "could not remove the display definition; previous hardware settings restored"
        );
        assert_eq!(console.script().unwrap(), ours());
        assert_eq!(console.saved(), Some(json!(true)));
    });
}

#[test]
fn another_console_or_no_user_gets_nothing() {
    run(async {
        let mut console = Console::over(Scratch::of("AYANEO", "AYANEO 2"));
        let (before, _) = edid_pair();
        console.root.write(EDID, &before);
        console.root.write(SCRIPT, ours());
        console.root.write(OLD, ours());
        console.root.write("usr/bin/systemctl", "");
        let text = "display definition is restricted to AYANEO 3";
        assert_eq!(console.refused(false, false).await, text);
        let op = || console.op(Kind::Work);
        let error = console.display.call(op(), "restart_game_mode", vec![]);
        let error = error.await.unwrap_err();
        assert_eq!(
            error.message(),
            "Gaming Mode restart is restricted to AYANEO 3"
        );
        assert!(correct_edid(&op()).unwrap_err().is_refusal());
        assert!(script::remove_old(&op()).is_err());
        assert!(change_file(&op(), "unlink", vec![]).await.is_err());
        assert!(console.env.programs.ran().is_empty());
        assert_eq!(std::fs::read(console.root.0.join(EDID)).unwrap(), before);
        assert!(console.root.0.join(OLD).exists());

        console = Console::new();
        console.env.account = None;
        let op = console.op(Kind::Start);
        let error = console.display.start(op).await.unwrap_err();
        assert_eq!(error.message(), "the Gaming Mode user is unknown");
    });
}

#[test]
fn a_restart_is_asked_for_by_what_gamescope_loaded() {
    run(async {
        let console = Console::new();
        let needed = async || console.look("screen_restart_needed").await == true;
        console.set(true, false).await.unwrap();
        assert!(!needed().await, "nothing is known of gamescope");
        console.gamescope(42, 0);
        assert!(needed().await, "written after it began");
        console.written(SCRIPT, 600);
        assert!(!needed().await);
        console.set(false, false).await.unwrap();
        assert!(needed().await, "it still shows the removed one");
        console.gamescope(42, 100);
        assert!(!needed().await, "a new run never loaded it");
        console.set(true, false).await.unwrap();
        assert!(needed().await);
        console.written(SCRIPT, 450);
        console.gamescope(43, 100);
        assert!(!needed().await);
    });
}

/// An update takes the definition away and writes it anew; gamescope runs on with what it loaded.
#[test]
fn an_update_asks_for_a_restart_only_with_another_definition() {
    run(async {
        for (loaded, expected) in [(ours(), false), (ours() + "-- older\n", true)] {
            let mut console = Console::new();
            console.root.write("run/other", "");
            console.root.write(SCRIPT, loaded);
            console.written(SCRIPT, 600);
            console.gamescope(42, 0);
            for update in 0..3 {
                console.start().await;
                assert_eq!(console.script().unwrap(), ours());
                let needed = console.look("screen_restart_needed").await;
                assert_eq!(needed, expected, "after {update} updates");
                console.update().await;
                assert_eq!(console.script(), None);
            }
            // a note about another definition counts for nothing
            let note = "run/ayaneo3companion-display";
            if !expected {
                let of_another = console.root.read(note).replace("42 50000 ", "42 50000 0");
                console.root.write(note, of_another);
                console.start().await;
                assert_eq!(console.look("screen_restart_needed").await, true);
                console.update().await;
            }
            console.gamescope(42, 100);
            console.start().await;
            assert_eq!(console.look("screen_restart_needed").await, true);
        }
    });
}

#[test]
fn the_copy_in_etc_counts_as_loaded_when_it_moves() {
    run(async {
        let console = Console::new();
        console.root.write(OLD, ours());
        console.written(OLD, 600);
        console.gamescope(42, 0);
        console.start().await;
        assert!(!console.root.0.join(OLD).exists());
        assert_eq!(console.script().unwrap(), ours());
        assert_eq!(console.look("screen_restart_needed").await, false);
    });
}

#[test]
fn the_edid_of_every_session_is_corrected_while_the_fix_is_on() {
    run(async {
        let console = Console::new();
        let (before, after) = edid_pair();
        let edid = || std::fs::read(console.root.0.join(EDID)).unwrap();
        let pass = || tokio::time::sleep(Duration::from_secs(3));
        console.root.write(EDID, &before);
        console.start().await;
        pass().await;
        assert_eq!(edid(), before, "the fix is off");
        assert_eq!(console.look("edid_game_nits").await, 993);
        assert_eq!(console.look("edid_patched").await, false);
        console.set(true, false).await.unwrap();
        pass().await;
        assert_eq!(edid(), after);
        assert_eq!(console.look("edid_game_nits").await, 800);
        assert_eq!(console.look("edid_patched").await, true);
        std::fs::remove_file(console.root.0.join(EDID)).unwrap();
        pass().await;
        assert_eq!(console.look("edid_game_nits").await, 0);
        console.root.write(EDID, &before);
        pass().await;
        assert_eq!(edid(), after, "the next session");
        for odd in [&before[..255], &[], &vec![0; 64 * 1024]] {
            console.root.write(EDID, odd);
            pass().await;
            assert_eq!(edid(), odd);
            assert_eq!(console.look("edid_game_nits").await, 0);
        }
        console.stop().await;
        console.root.write(EDID, &before);
        pass().await;
        assert_eq!(edid(), before);
    });
}

#[cfg(unix)]
#[test]
fn an_edid_that_could_not_be_read_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    if nix::unistd::geteuid().is_root() {
        return; // it may read everything
    }
    run(async {
        let console = Console::new();
        let (before, after) = edid_pair();
        console.root.write(EDID, &before);
        let edid = console.root.0.join(EDID);
        let mode = |mode| std::fs::set_permissions(&edid, PermissionsExt::from_mode(mode)).unwrap();
        mode(0);
        console.set(true, false).await.unwrap();
        console.start().await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        mode(0o600); // its stat is as before
        assert_eq!(std::fs::read(&edid).unwrap(), before);
        let failed = console.env.diag.find("edid_check").unwrap();
        assert_eq!(failed["error"]["errno"], 13);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(std::fs::read(&edid).unwrap(), after);
        // none at all, or a link, is nothing to try again
        std::fs::remove_file(&edid).unwrap();
        std::os::unix::fs::symlink("elsewhere", &edid).unwrap();
        let logged = console.env.diag.records().len();
        tokio::time::sleep(Duration::from_secs(200)).await;
        assert_eq!(console.env.diag.records().len(), logged);
    });
}

#[test]
fn an_unchanged_stat_is_not_read_again() {
    let console = Console::new();
    let (before, after) = edid_pair();
    console.root.write(SCRIPT, ours());
    console.root.write(EDID, &before);
    let op = console.op(Kind::Work);
    let seen = check_edid(&op, None).unwrap();
    let path = console.root.0.join(EDID);
    assert_eq!(std::fs::read(&path).unwrap(), after);
    let time = std::fs::metadata(&path).unwrap().modified().unwrap();
    let put = |time| {
        std::fs::write(&path, &before).unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
    };
    put(time);
    let seen = Seen {
        edid: stat(&path),
        ..seen
    };
    let seen = check_edid(&op, Some(seen)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), before, "left alone");
    put(time + Duration::from_secs(5));
    check_edid(&op, Some(seen)).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), after);
}

#[test]
fn gaming_mode_restarts_as_the_user_and_failures_stay_in_the_log() {
    run(async {
        let mut console = Console::new();
        let uid = console.env.account.as_ref().unwrap().uid;
        let restart = async |console: &Console| {
            let op = console.op(Kind::Work);
            let done = console.display.call(op, "restart_game_mode", vec![]).await;
            (done, console.env.programs.ran())
        };
        let failed = "Gaming Mode could not be restarted. Restart the console instead.";
        let (done, ran) = restart(&console).await;
        assert_eq!(done.unwrap_err().message(), failed);
        assert!(ran.is_empty(), "neither program is there");
        for program in ["systemctl", "steamos-session-select"] {
            console.root.write(&format!("usr/bin/{program}"), "");
        }
        let (done, ran) = restart(&console).await;
        assert_eq!(done.unwrap(), Value::Null);
        assert_eq!(ran.len(), 1);
        assert!(ran[0].starts_with("/usr/bin/runuser -u deck -- /usr/bin/env HOME="));
        let end = format!(
            " USER=deck LOGNAME=deck XDG_RUNTIME_DIR=/run/user/{uid} \
             DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/{uid}/bus \
             /usr/bin/systemctl --user restart gamescope-session.target"
        );
        assert!(ran[0].ends_with(&end), "{}", ran[0]);

        console.env.programs = Programs::fake(|argv| {
            let mut output = ended(1, "").unwrap();
            output.stderr = b"Failed: /home/deck/secret\n".to_vec();
            match argv.last().unwrap().as_str() {
                "gamescope" => Err(Error::new(dk::process::TIMED_OUT, "/usr/bin/runuser")),
                _ => Ok(output),
            }
        });
        let (done, ran) = restart(&console).await;
        assert_eq!(done.unwrap_err().message(), failed);
        assert_eq!(ran.len(), 2);
        assert!(ran[1].ends_with(" /usr/bin/steamos-session-select gamescope"));
        let logged = console.env.diag.records();
        let logged = logged.iter().filter(|r| r["event"] == "restart_failed");
        assert_eq!(logged.count(), 4);

        console.env.programs = Programs::fake(|argv| {
            let code = i32::from(argv.last().unwrap() != "gamescope");
            ended(code, "")
        });
        assert!(restart(&console).await.0.is_ok(), "the second way");
    });
}

#[cfg(unix)]
#[test]
fn links_are_refused_and_never_followed() {
    use std::os::unix::fs::symlink;
    run(async {
        let console = Console::new();
        let path = |name: &str| console.root.0.join(name);
        let (before, _) = edid_pair();
        console.root.write("victim.bin", &before);
        console.root.write("victim.lua", ours());
        console.root.write(EDID, "");
        std::fs::remove_file(path(EDID)).unwrap();
        symlink(path("victim.bin"), path(EDID)).unwrap();
        console.root.write(SCRIPT, ours());
        correct_edid(&console.op(Kind::Work)).unwrap();
        assert_eq!(std::fs::read(path("victim.bin")).unwrap(), before);
        assert_eq!(console.look("edid_game_nits").await, 0);

        std::fs::remove_file(path(SCRIPT)).unwrap();
        symlink(path("victim.lua"), path(SCRIPT)).unwrap();
        assert_eq!(console.look("screen_conflict").await, true);
        assert_eq!(console.look("screen_installed").await, false);
        for on in [true, false] {
            let text = "refusing a symlinked gamescope definition";
            assert_eq!(console.refused(on, true).await, text);
        }
        let op = || console.op(Kind::Work);
        assert!(install(&op(), Agreed::Now).await.is_err());
        assert!(remove(&op()).await.is_err());
        assert!(put_back(&op(), None).await.is_err());
        assert!(path(SCRIPT).is_symlink());
        assert_eq!(console.root.read("victim.lua"), ours());
        assert!(console.env.programs.ran().is_empty());
    });
}

#[test]
fn a_helper_failure_is_refused_logged_and_rolled_back() {
    run(async {
        let failures = |console: &Console| {
            console
                .env
                .diag
                .records()
                .into_iter()
                .filter(|record| record["event"] == "script_change_failed")
                .collect::<Vec<_>>()
        };
        for (what, on, verb, codes) in [
            ("write", true, "write", &[1, 2][..]),
            ("unlink", false, "remove", &[1][..]),
        ] {
            for &code in codes {
                let mut console = Console::new();
                if !on {
                    console.set(true, false).await.unwrap();
                }
                console.env.programs = Programs::fake(move |_| ended(code, ""));
                let text = console.refused(on, false).await;
                let case = format!("{what} {code}");
                assert_eq!(
                    text,
                    format!(
                        "could not {verb} the display definition; previous hardware settings restored"
                    ),
                    "{case}"
                );
                let failures = failures(&console);
                assert_eq!(failures.len(), 1, "{case}");
                assert_eq!(failures[0]["context"]["stage"], what, "{case}");
                assert_eq!(failures[0]["context"]["returncode"], code, "{case}");
                assert_eq!(console.script().is_some(), !on, "{case}");
                assert_eq!(console.saved(), (!on).then_some(json!(true)), "{case}");
                assert_eq!(console.display.state()["screen_fix_enabled"], !on, "{case}");
            }
        }
    });
}

#[test]
fn a_definition_already_gone_is_removed_quietly() {
    run(async {
        let mut console = Console::new();
        console.set(true, false).await.unwrap();
        console.env.programs = Programs::fake(|_| ended(2, ""));
        console.set(false, false).await.unwrap();
        assert_eq!(console.saved(), Some(json!(false)));
        assert_eq!(console.display.state()["screen_fix_enabled"], false);
        assert_eq!(
            console.script().unwrap(),
            ours(),
            "the fake helper removed nothing"
        );
        assert!(
            console
                .env
                .diag
                .records()
                .iter()
                .all(|record| record["event"] != "script_change_failed")
        );
    });
}

#[test]
fn only_our_own_backup_names_can_be_restored() {
    let console = Console::new();
    let good = format!("{BACKUPS}/{}-20261220-140000-a.bak", script::NAME);
    console.root.write(&good, "-- proper\n");
    console.written(&good, 60);
    for (name, text, ago) in [
        ("notes.bak".to_owned(), "-- only .bak\n", 5),
        (format!("{}-decoy", script::NAME), "-- only the prefix\n", 1),
    ] {
        let path = format!("{BACKUPS}/{name}");
        console.root.write(&path, text);
        console.written(&path, ago);
    }
    let replaced = script::replaced(&console.op(Kind::Work));
    assert_eq!(replaced.unwrap(), b"-- proper\n");
}

#[cfg(unix)]
#[test]
fn a_backup_whose_folder_cannot_be_synced_is_not_a_saved_copy() {
    use dk::fs::fault::{self, Step};
    let console = Console::new();
    let op = console.op(Kind::Work);
    script::keep(&op, b"-- first\n").unwrap();
    fault::record();
    script::keep(&op, b"-- recorded\n").unwrap();
    let steps = fault::steps();
    let at = steps
        .iter()
        .position(|step| *step == Step::SyncFolder)
        .expect("a write syncs its folder");
    fault::fail_at_step(at, fault::EIO);
    let kept = script::keep(&op, b"-- only durable when synced\n");
    fault::clear();
    assert!(
        kept.is_err(),
        "a copy whose folder fsync failed is not a backup"
    );
}

#[cfg(unix)]
#[test]
fn the_display_io_process_writes_and_unlinks_the_definition() {
    let root = Scratch::ayaneo3();
    // As on a console: root gives the files to the user whose home it is.
    let account = env(&root).account.unwrap();
    let config = account.home.join(".config");
    let exe = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let uid = account.uid.to_string();
    let gid = account.gid.to_string();
    let argv = |what: &str| {
        [
            exe.clone(),
            "display-io".to_owned(),
            what.to_owned(),
            uid.clone(),
            gid.clone(),
            config.to_str().unwrap().to_owned(),
            script::NAME.to_owned(),
        ]
    };
    let data = b"-- written by display-io\n";
    assert_eq!(as_root(&argv("write"), data).unwrap().returncode, 0);
    let target = root.0.join(SCRIPT);
    assert_eq!(std::fs::read(&target).unwrap(), data);
    assert_eq!(as_root(&argv("unlink"), b"").unwrap().returncode, 0);
    assert!(!target.exists());
    assert_eq!(as_root(&argv("unlink"), b"").unwrap().returncode, 2);
}

#[cfg(unix)]
fn helper_with_timeout(args: &[String], data: &[u8], limit: Duration) -> Option<i32> {
    use std::io::Write;
    use std::process::Stdio;
    let mut test = std::process::Command::new(std::env::current_exe().unwrap());
    test.args([
        "--exact",
        "display::tests::the_helper_alone",
        "--ignored",
        "--nocapture",
    ]);
    test.env("DISPLAY_IO", args.join("\n"));
    let mut child = test
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status.code().unwrap_or(-1));
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[test]
fn a_fifo_in_place_of_the_scripts_folder_is_refused_without_waiting() {
    use nix::sys::stat::Mode;
    let root = Scratch::ayaneo3();
    let config = root.0.join("home/deck/.config");
    std::fs::create_dir_all(config.join("gamescope")).unwrap();
    nix::unistd::mkfifo(
        &config.join("gamescope/scripts"),
        Mode::from_bits_truncate(0o600),
    )
    .unwrap();
    let args = [
        "write".to_owned(),
        nix::unistd::geteuid().as_raw().to_string(),
        nix::unistd::getegid().as_raw().to_string(),
        config.to_str().unwrap().to_owned(),
        script::NAME.to_owned(),
    ];
    let code = helper_with_timeout(&args, b"lua", Duration::from_secs(5));
    assert_eq!(code, Some(1), "a FIFO is not the scripts folder");
}

/// A FIFO in the place of a file read for the user is refused at once, not opened blocking until somebody writes.
#[cfg(unix)]
#[test]
fn a_fifo_in_place_of_a_definition_is_refused_without_waiting() {
    use nix::sys::stat::Mode;
    let root = Scratch::ayaneo3();
    let path = root.0.join(SCRIPT);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    nix::unistd::mkfifo(&path, Mode::from_bits_truncate(0o600)).unwrap();
    let owner = nix::unistd::geteuid().as_raw();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(user_file(&path, Some(owner), false).unwrap().is_none());
    });
    let refused = receiver
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or(false);
    assert!(
        refused,
        "a FIFO in place of the definition blocked or was accepted"
    );
}

#[cfg(unix)]
#[test]
fn root_is_asked_to_check_files_belong_to_the_user() {
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe().unwrap();
    let args = [
        "display::tests::owners_root_changes_files_only_as_their_user",
        "--exact",
        "--ignored",
        "--nocapture",
    ];
    let status = if nix::unistd::geteuid().is_root() {
        Command::new(&exe).args(args).status().unwrap()
    } else {
        // The hosted CI runner allows sudo without a password; elsewhere do not prompt for one.
        let sudo = Command::new("sudo")
            .args(["-n", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !sudo.is_ok_and(|status| status.success()) {
            return;
        }
        Command::new("sudo")
            .arg("-n")
            .arg(&exe)
            .args(args)
            .status()
            .unwrap()
    };
    assert!(
        status.success(),
        "as root the helper must give files to the user and refuse uid 0"
    );
}

/// The helper in a process of its own, as root starts it.
#[cfg(unix)]
fn as_root(argv: &[String], data: &[u8]) -> Result<dk::process::Output, Error> {
    use std::io::Write;
    use std::process::Stdio;
    let mut test = std::process::Command::new(&argv[0]);
    let name = "display::tests::the_helper_alone";
    test.args(["--exact", name, "--ignored", "--nocapture"]);
    test.env("DISPLAY_IO", argv[2..].join("\n"));
    let mut child = test
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(data).unwrap();
    ended(child.wait().unwrap().code().unwrap(), "")
}

#[cfg(unix)]
#[test]
#[ignore = "started by the test below"]
fn the_helper_alone() {
    let args = std::env::var("DISPLAY_IO").unwrap();
    let args: Vec<String> = args.lines().map(String::from).collect();
    std::process::exit(io(&args));
}

#[cfg(unix)]
#[test]
#[ignore = "needs root, to give files away"]
fn owners_root_changes_files_only_as_their_user() {
    use std::os::unix::fs::{MetadataExt, chown, symlink};
    run(async {
        let mut console = Console::new();
        console.env.programs = Programs::fake_with_input(as_root);
        let path = |console: &Console, name: &str| console.root.0.join(name);
        console.set(true, false).await.unwrap();
        for made in [
            "home/deck/.config",
            "home/deck/.config/gamescope/scripts",
            SCRIPT,
        ] {
            let info = std::fs::metadata(path(&console, made)).unwrap();
            assert_eq!((info.uid(), info.gid()), (1000, 1000), "{made}");
        }
        // a file root left there is nobody's: neither read nor taken for ours
        let (before, after) = edid_pair();
        let edid = path(&console, EDID);
        console.root.write(EDID, &before);
        let op = console.op(Kind::Work);
        correct_edid(&op).unwrap();
        assert_eq!(std::fs::read(&edid).unwrap(), before);
        chown(&edid, Some(1000), Some(1000)).unwrap();
        correct_edid(&op).unwrap();
        assert_eq!(std::fs::read(&edid).unwrap(), after);
        assert_eq!(std::fs::metadata(&edid).unwrap().uid(), 1000);
        chown(path(&console, SCRIPT), Some(0), Some(0)).unwrap();
        assert_eq!(console.look("screen_conflict").await, true);
        chown(path(&console, SCRIPT), Some(1000), Some(1000)).unwrap();
        console.set(false, false).await.unwrap();
        assert_eq!(console.script(), None);

        // a folder only root may write to is out of the user's reach, whatever leads there
        let private = path(&console, "root");
        std::fs::create_dir_all(private.join("gamescope/scripts")).unwrap();
        std::fs::remove_dir_all(path(&console, "home/deck/.config")).unwrap();
        symlink(&private, path(&console, "home/deck/.config")).unwrap();
        assert!(console.set(true, false).await.is_err());
        let inside = std::fs::read_dir(private.join("gamescope/scripts"));
        assert_eq!(inside.unwrap().count(), 0);
        let args = ["write", "0", "0", "/tmp", "x"].map(String::from);
        assert_eq!(io::run(&args, &b""[..]), 1, "never for root");
    });
}

/// With a bug or a full disk at every step of every change (core/testing/trial.rs).
#[test]
fn a_change_that_went_wrong_works_when_made_again() {
    for (before, on) in [(None, true), (Some(THEIRS), true), (None, false)] {
        let new = async || {
            let console = Console::new();
            if let Some(theirs) = before {
                console.root.write(SCRIPT, theirs);
            }
            if !on {
                console.set(true, false).await.unwrap();
            }
            console
        };
        run(every_trouble(
            &format!("{before:?} {on}"),
            new,
            |console| &console.env,
            async |console| console.set(on, true).await,
            async |console| {
                console.look("screen_fix_enabled").await;
                json!([console.display.state(), console.script()])
            },
        ));
    }
}
