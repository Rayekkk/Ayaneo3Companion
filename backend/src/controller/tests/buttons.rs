// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

use super::*;
use crate::core::Programs;
use crate::core::programs::ended;
use crate::core::testing::run;

const OLD: &str = "etc/inputplumber/capability_maps.d/ayaneo3-companion.yaml";
const OLD_DEVICE: &str = "etc/inputplumber/devices.d/01-ayaneo3-companion.yaml";
const QUEUED: &str = "/usr/bin/systemctl --no-block restart inputplumber";

fn asset(console: &Console) -> String {
    console
        .root
        .read("plugins/Ayaneo3Companion/assets/ayaneo3-companion.yaml")
}

/// The map of before there was a marker, with LC/RC and LC1/RC1 the other way round.
fn unmarked(console: &Console) -> String {
    let mut map = asset(console).replacen("# Managed by AYANEO 3 Companion\n", "", 1);
    for (key, old, new) in [
        ("KeyF21", "LeftPaddle2", "LeftTop"),
        ("KeyF22", "RightPaddle2", "RightTop"),
        ("KeyL", "LeftTop", "LeftPaddle2"),
        ("KeyR", "RightTop", "RightPaddle2"),
    ] {
        let of = |button: &str| {
            format!(
                "keyboard: {key}\n    target_event:\n      gamepad:\n        button: {button}\n"
            )
        };
        assert!(map.contains(&of(old)));
        map = map.replace(&of(old), &of(new));
    }
    map
}

async fn start(console: &Console) {
    let start = console.controller.start(console.op(Kind::Start));
    start.await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
}

async fn uninstall(console: &Console) -> Result<(), Error> {
    let end = console.op(Kind::Cleanup);
    console.controller.unload(end).await.unwrap();
    let end = console.op(Kind::Cleanup);
    console.controller.uninstall(end).await
}

#[test]
fn the_binding_is_on_in_the_controller_in_input_plumber_and_saved_or_not_at_all() {
    run(async {
        let console = Console::new();
        console.call("set_button_fix", json!(true)).await.unwrap();
        assert_eq!(console.sent(), ["check", "table", "reset", "look", "save"]);
        assert!(console.shows(&found()), "its own lights");
        assert_eq!(console.root.read(MAP), asset(&console));
        assert_eq!(console.env.programs.ran(), [RESTART]);
        assert_eq!(console.settings(), json!({"button_fix_enabled": true}));
        assert_eq!(console.state("button_fix_installed"), true);

        console.call("set_button_fix", json!(false)).await.unwrap();
        assert_eq!(
            console.sent(),
            ["check", "slot 12=00", "slot 13=00", "save"]
        );
        assert!(!console.path(MAP).exists());
        assert_eq!(console.env.programs.ran(), [RESTART]);
        assert_eq!(console.settings(), json!({"button_fix_enabled": false}));
        let error = console.call("set_button_fix", json!(1)).await.unwrap_err();
        assert_eq!(error.message(), "Expected a boolean value");
    });
}

#[test]
fn another_programs_map_is_refused_before_the_controller() {
    run(async {
        let console = Console::new();
        console.root.write(MAP, "name: External aya7 override\n");
        let error = console.call("set_button_fix", json!(true)).await;
        let text = "another aya7 InputPlumber override already exists";
        assert_eq!(error.unwrap_err().message(), text);
        assert_eq!(console.sent(), [""; 0]);
        // turned off it stays as well
        console.call("set_button_fix", json!(false)).await.unwrap();
        uninstall(&console).await.unwrap();
        let kept = console.root.read(MAP);
        assert_eq!(kept, "name: External aya7 override\n");
    });
}

#[cfg(unix)]
#[test]
fn a_link_is_refused_and_never_followed() {
    run(async {
        for name in [MAP, OLD] {
            let console = Console::new();
            console.root.write("elsewhere", asset(&console));
            std::fs::create_dir_all(console.path(name).parent().unwrap()).unwrap();
            let link = console.path(name);
            std::os::unix::fs::symlink(console.path("elsewhere"), &link).unwrap();
            for on in [true, false] {
                let error = console.call("set_button_fix", json!(on)).await;
                let text = "refusing a symlinked InputPlumber override";
                assert_eq!(error.unwrap_err().message(), text);
            }
            uninstall(&console).await.unwrap();
            assert!(link.is_symlink());
            assert_eq!(console.sent(), [""; 0]);
        }
    });
}

#[test]
fn a_failure_brings_back_the_controller_the_files_and_input_plumber() {
    run(async {
        let mut console = Console::new();
        let mut answers = vec![0, 1, 0, 1];
        console.env.programs = Programs::fake(move |_| ended(answers.pop().unwrap(), ""));
        let error = console.call("set_button_fix", json!(true)).await;
        assert_eq!(
            error.unwrap_err().message(),
            "InputPlumber could not be restarted; previous bindings restored"
        );
        assert!(!console.path(MAP).exists());
        assert_eq!(console.firmware.lock().table[&0x12], [0; 3]);
        assert_eq!(console.env.programs.ran(), [RESTART; 2]);
        assert_eq!(console.settings(), json!({}));
        assert_eq!(console.state("button_fix_installed"), false);

        // from on to off: exactly the older file again
        let old = unmarked(&console);
        console.root.write(MAP, &old);
        console.root.write(OLD, "old");
        let error = console.call("set_button_fix", json!(false)).await;
        assert!(error.is_err());
        assert_eq!(console.root.read(MAP), old);
        assert_eq!(console.root.read(OLD), "old");
        assert_eq!(console.firmware.lock().table[&0x12], [2, 0, 0x0F]);
    });
}

/// A stop while InputPlumber is being restarted must not leave the button table changed without the choice: the
/// await ends within the unload budget and the table and the map go back.
#[test]
fn a_stop_ends_a_hanging_input_plumber_restart_and_puts_the_button_table_back() {
    run(async {
        let mut console = Console::saved(json!({"button_fix_enabled": false}));
        let began = Arc::new(tokio::sync::Notify::new());
        console.env.programs = Programs::fake(|_| ended(0, ""));
        console.env.programs.hang("inputplumber", began.clone());
        let (op, stop) = op(&console.env, Name::Controller, Kind::Work);
        let call = console
            .controller
            .call(op, "set_button_fix", vec![json!(true)]);
        let stopped = async {
            let (answered, ()) = tokio::join!(call, async {
                began.notified().await;
                stop.request();
            });
            let error = answered.unwrap_err();
            assert_eq!(error.name(), crate::core::work::STOPPED);
            assert_eq!(console.settings(), json!({"button_fix_enabled": false}));
            assert!(!console.path(MAP).exists());
            assert_eq!(console.firmware.lock().table[&0x12], [0; 3]);
            assert_eq!(console.firmware.lock().table[&0x13], [0; 3]);
            uninstall(&console).await.unwrap();
        };
        let unloaded = tokio::time::timeout(crate::core::life::STOP_LIMIT, stopped).await;
        assert!(
            unloaded.is_ok(),
            "the stop waited for the hung InputPlumber restart"
        );
    });
}

#[test]
fn what_could_not_be_brought_back_is_named() {
    run(async {
        let mut console = Console::new();
        console.env.programs = Programs::fake(|_| ended(1, ""));
        console.firmware.lock().deaf = vec![0x07];
        let error = console.call("set_button_fix", json!(true)).await;
        assert_eq!(
            error.unwrap_err().message(),
            "controller accepted only 0/33 button-table entries; rollback failed: controller: controller \
             accepted only 0/2 button-table entries; InputPlumber: InputPlumber could not be restarted"
        );
    });
}

/// The programs since the last call, without the rule of TM Guard.
fn ran(console: &Console) -> Vec<String> {
    let ran = console.env.programs.ran().into_iter();
    ran.filter(|line| !line.contains("udevadm")).collect()
}

#[test]
fn a_start_brings_the_binding_to_what_was_chosen() {
    run(async {
        // a system update replaced /etc
        let console = Console::saved(json!({"button_fix_enabled": true}));
        start(&console).await;
        assert_eq!(console.root.read(MAP), asset(&console));
        assert_eq!(ran(&console), [RESTART]);
        assert!(console.sent().contains(&"table".to_owned()));
        // the next start finds all in place
        let next = Console::saved(json!({"button_fix_enabled": true}));
        next.root.write(MAP, asset(&next));
        start(&next).await;
        assert_eq!(ran(&next), [""; 0]);
        assert_eq!(next.sent(), ["check"]);
        assert_eq!(next.state("button_fix_installed"), true);

        // an older version left its files and no choice
        let console = Console::new();
        console.root.write(MAP, unmarked(&console));
        console.root.write(OLD, "old");
        console.root.write(OLD_DEVICE, "old");
        start(&console).await;
        assert_eq!(console.root.read(MAP), asset(&console));
        assert!(!console.path(OLD).exists() && !console.path(OLD_DEVICE).exists());
        assert_eq!(console.settings(), json!({"button_fix_enabled": true}));

        // turned off, but the file came back
        let console = Console::saved(json!({"button_fix_enabled": false}));
        console.root.write(MAP, asset(&console));
        start(&console).await;
        assert!(!console.path(MAP).exists());
        assert_eq!(ran(&console), [RESTART]);

        // never chosen, or another program's file
        for foreign in [false, true] {
            let console = Console::new();
            if foreign {
                console.root.write(MAP, "name: External\n");
            }
            start(&console).await;
            assert_eq!(console.path(MAP).exists(), foreign);
            assert_eq!(ran(&console), [""; 0]);
            assert_eq!(console.settings(), json!({}));
        }
    });
}

/// The map on disk can be right while InputPlumber still runs with the old one: a failed restart at start has to be
/// tried again, with a growing wait, until it works and no more.
#[test]
fn a_failed_input_plumber_restart_at_start_is_tried_again_until_it_works() {
    run(async {
        let mut console = Console::saved(json!({"button_fix_enabled": true}));
        let mut restarts = 0;
        console.env.programs = Programs::fake(move |argv| {
            if argv.join(" ") == RESTART {
                restarts += 1;
                ended(i32::from(restarts < 3), "")
            } else {
                ended(0, "")
            }
        });
        console
            .controller
            .start(console.op(Kind::Start))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(ran(&console), [RESTART], "the restart at start failed");
        assert!(
            console
                .env
                .diag
                .find("input_plumber_restart_failed")
                .is_some()
        );
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(ran(&console), [""; 0], "no retry before the backoff ends");
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(ran(&console), [RESTART], "the first retry failed too");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(ran(&console), [""; 0], "the wait grew");
        tokio::time::sleep(Duration::from_millis(1800)).await;
        assert_eq!(ran(&console), [RESTART], "the second retry worked");
        assert_eq!(console.root.read(MAP), asset(&console));
        assert_eq!(console.state("button_fix_installed"), true);
        assert_eq!(console.settings(), json!({"button_fix_enabled": true}));
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert_eq!(ran(&console), [""; 0], "nothing more to do");
    });
}

#[test]
fn a_start_goes_on_when_the_map_cannot_be_written() {
    run(async {
        let console = Console::saved(json!({"button_fix_enabled": true}));
        console.root.write(MAP, "name: External\n");
        start(&console).await;
        assert_eq!(console.root.read(MAP), "name: External\n");
        assert_eq!(console.state("button_fix_installed"), false);
        assert_eq!(console.state("controller"), found().json());
        let failed = console.env.diag.find("key_binding_not_restored");
        assert!(failed.is_some());
    });
}

/// 1.5.0 wrote to the controller's memory at every uninstall, so at every update, also when the binding was never on.
#[test]
fn an_uninstall_clears_lc1_and_rc1_only_where_the_plugin_set_them() {
    run(async {
        for settings in [json!({}), json!({"button_fix_enabled": false})] {
            let console = Console::saved(settings);
            uninstall(&console).await.unwrap();
            assert_eq!(console.sent(), [""; 0]);
            assert_eq!(console.env.programs.ran(), [""; 0]);
        }
        let cleared = ["check", "slot 12=00", "slot 13=00", "save"];
        // the choice alone: a system update took the map
        let console = Console::saved(json!({"button_fix_enabled": true}));
        uninstall(&console).await.unwrap();
        assert_eq!(console.sent(), cleared);
        assert_eq!(console.env.programs.ran(), [""; 0], "no map was removed");
        assert_eq!(console.settings(), json!({"button_fix_enabled": true}));
        // the map alone: the settings are lost
        let console = Console::new();
        console.root.write(MAP, asset(&console));
        uninstall(&console).await.unwrap();
        assert_eq!(console.sent(), cleared);
        assert!(!console.path(MAP).exists());
        assert_eq!(console.env.programs.ran(), [QUEUED]);
    });
}

#[test]
fn an_uninstall_does_every_step_whatever_fails_and_stores_once() {
    run(async {
        let settings = json!({"button_fix_enabled": true, "controller": {"color": "ff0000"},
            "controller_baseline": found().json()});
        let mut console = Console::saved(settings.clone());
        console.env.programs = Programs::fake(|_| ended(1, ""));
        console.root.write(MAP, asset(&console));
        console.tick();
        console.sent();
        assert!(uninstall(&console).await.is_err(), "it is logged");
        assert!(console.shows(&found()), "as before the plugin");
        assert!(!console.path(MAP).exists());
        assert_eq!(
            console.sent(),
            ["check", "slot 12=00", "slot 13=00", "look", "check", "save"]
        );
        assert_eq!(console.settings(), settings);

        // without a controller the files go all the same
        let console = Console::saved(settings);
        console.root.write(MAP, asset(&console));
        std::fs::remove_file(console.path(HIDRAW)).unwrap();
        assert!(uninstall(&console).await.is_err());
        assert!(!console.path(MAP).exists());
        assert_eq!(console.env.programs.ran(), [QUEUED]);
    });
}

#[cfg(unix)]
#[test]
fn the_installed_map_is_always_readable_0644() {
    use std::os::unix::fs::PermissionsExt;
    run(async {
        let console = Console::new();
        console.root.write(MAP, asset(&console));
        std::fs::set_permissions(console.path(MAP), PermissionsExt::from_mode(0o600)).unwrap();
        console.call("set_button_fix", json!(true)).await.unwrap();
        let mode = std::fs::metadata(console.path(MAP))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644, "{mode:o}");
    });
}

/// The capability map folder is read by InputPlumber; an old restrictive umask must not make it private.
#[cfg(unix)]
mod permissions {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn the_map_folder_created_under_a_restrictive_umask_is_still_0755() {
        let done = crate::core::testing::alone(
            "controller::tests::buttons::permissions::the_folder_alone",
        )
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
        run(async {
            let console = Console::new();
            console.call("set_button_fix", json!(true)).await.unwrap();
            let folder = console.path(MAP).parent().unwrap().to_path_buf();
            let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777;
            println!("folder mode: {mode:o}");
        });
    }
}

#[test]
fn putting_back_removes_what_was_added_since() {
    let console = Console::new();
    let op = console.op(Kind::Work);
    let old = format!("{}# earlier version\n", asset(&console));
    console.root.write(OLD, "old");
    console.root.write(MAP, &old);
    assert_eq!(super::super::buttons::owned(&op).len(), 2);
    let files = vec![(console.path(OLD), b"old".to_vec())];
    assert!(super::super::buttons::put_back(&op, &files).is_empty());
    assert!(
        !console.path(MAP).exists(),
        "the map added by the failed switch is removed"
    );
    assert_eq!(console.root.read(OLD), "old");
}

#[test]
fn a_failed_switch_puts_back_the_map_the_plugin_had_before() {
    run(async {
        let mut console = Console::new();
        let old = format!("{}# earlier version\n", asset(&console));
        console.root.write(MAP, &old);
        console.env.programs = Programs::fake(|_| ended(1, ""));
        let error = console.call("set_button_fix", json!(true)).await;
        assert!(error.is_err());
        assert_eq!(
            console.root.read(MAP),
            old,
            "the plugin's earlier map came back"
        );
        assert_eq!(console.settings(), json!({}));
    });
}

#[test]
fn a_long_map_with_the_marker_is_still_the_plugins_own() {
    run(async {
        let console = Console::new();
        let mut big = asset(&console);
        big.push_str(&"# padding\n".repeat(400));
        assert!(
            big.len() > 2048,
            "past the smallest limit a broken limit could be"
        );
        console.root.write(MAP, &big);
        let owned = super::super::buttons::owned(&console.op(Kind::Work));
        assert!(owned.iter().any(|(path, _)| *path == console.path(MAP)));
        console.call("set_button_fix", json!(true)).await.unwrap();
        assert_eq!(console.root.read(MAP), asset(&console));
    });
}

#[test]
fn a_map_with_windows_line_ends_is_still_the_plugins() {
    let console = Console::new();
    let op = console.op(Kind::Work);
    let lf = asset(&console);
    let crlf = lf.replace('\n', "\r\n");
    console.root.write(MAP, &crlf);
    let owned = super::super::buttons::owned(&op);
    assert!(
        owned.iter().any(|(path, _)| *path == console.path(MAP)),
        "a CRLF map is recognised by its marker"
    );
    // and the checkout's line ends of the asset do not change what is installed
    let asset_path = "plugins/Ayaneo3Companion/assets/ayaneo3-companion.yaml";
    console.root.write(asset_path, &crlf);
    console.root.write(MAP, &lf);
    assert!(
        super::super::buttons::installed(&op),
        "the CRLF asset equals the installed map"
    );
}

#[test]
fn a_foreign_map_of_any_length_is_never_taken_for_ours() {
    run(async {
        let console = Console::new();
        let foreign = "name: External aya7 override\n# long enough to have a window of 32 bytes\n";
        assert!(foreign.len() >= 32);
        console.root.write(MAP, foreign);
        let owned = super::super::buttons::owned(&console.op(Kind::Work));
        assert!(owned.is_empty());
        let error = console
            .call("set_button_fix", json!(true))
            .await
            .unwrap_err();
        assert_eq!(
            error.message(),
            "another aya7 InputPlumber override already exists"
        );
        assert_eq!(console.root.read(MAP), foreign);
        uninstall(&console).await.unwrap();
        assert_eq!(console.root.read(MAP), foreign);
    });
}

#[test]
fn a_lone_old_map_does_not_count_as_the_current_binding() {
    // the saved choice alone, with only an older version's file on disk
    let console = Console::saved(json!({"button_fix_enabled": true}));
    console.root.write(OLD, "old");
    let desk = console.controller.desk.clone();
    let op = console.op(Kind::Work);
    assert!(super::super::calls::migrate_buttons(&op, &desk).unwrap());
    assert_eq!(console.root.read(MAP), asset(&console));
    assert!(!console.path(OLD).exists(), "the older file is cleaned up");
    // the map plus an older file beside it is not current either
    let console = Console::saved(json!({"button_fix_enabled": true}));
    console.root.write(MAP, asset(&console));
    console.root.write(OLD, "old");
    let desk = console.controller.desk.clone();
    let op = console.op(Kind::Work);
    assert!(super::super::calls::migrate_buttons(&op, &desk).unwrap());
    assert_eq!(console.root.read(MAP), asset(&console));
    assert!(!console.path(OLD).exists());
}
