// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! CPU Boost and EPP: every policy or none, what is saved, and what an uninstall gives back.

use super::super::cpu::{Boost, Epp};
use super::super::limits::{BOOST, EPP};
use super::*;

/// With these global CPU choices.
fn saved(boost: Value, epp: Value) -> Bench {
    let mut settings = global();
    settings["cpu_boost_enabled"] = boost;
    settings["epp"] = epp;
    Bench::new().saved(json!({"settings": settings}))
}

/// The arguments of a change of Global.
fn change(value: impl Into<Value>) -> Value {
    json!([value.into(), "", false, null, false])
}

impl Bench {
    fn epp(&self) -> Value {
        self.file()["settings"]["epp"].clone()
    }

    async fn status(&self) -> Value {
        let status = self.answer("get_cpu_power_controls", json!(["", false]));
        status.await.unwrap()
    }
}

#[test]
fn the_words_of_cpu_boost_are_those_of_1_5_0() {
    for case in vectors("tdp", "parse_boost_token") {
        let root = Scratch::ayaneo3();
        root.write(BOOST_FILE, case["in"][0].as_str().unwrap());
        let boost = Boost::read(&root.root(), &RealIo);
        assert_eq!(json!(boost.on), case["out"], "{case}");
    }
}

#[test]
fn the_controls_keep_their_shape_when_they_cannot_be_read() {
    run(async {
        let bench = saved(json!(false), json!("77")).ready().await;
        let status = bench.status().await;
        let expected = json!({
            "ok": true,
            "available": true,
            "cpu_boost": {"available": true, "enabled": false, "error": ""},
            "epp": {
                "available": true,
                "value": "77",
                "profiles": ["default", "performance", "balance_performance", "balance_power", "power"],
                "numeric_supported": true,
                "numeric_value": 77,
                "error": "",
                "min": 0,
                "max": 255,
            },
            "profile": {"app_id": "", "ac_profile": false, "active": true, "cpu_boost_enabled": false, "epp": "77"},
        });
        assert_eq!(status, expected);
        bench.state().broken = Some("energy_performance_preference");
        let broken = bench.status().await;
        assert_eq!(broken["error"], format!("EPP state unavailable: {BROKEN}"));
        assert_eq!(broken["ok"], false);
        assert_eq!(broken["cpu_boost"]["enabled"], false);
        assert_eq!(broken["epp"]["profiles"], json!([]));
        let keys = |value: &Value| Vec::from_iter(value.as_object().unwrap().keys().cloned());
        assert_eq!(keys(&broken["epp"]), keys(&status["epp"]));
        for args in [json!(["a b", false]), json!(["", true]), json!(["7", 1])] {
            let error = bench.refusal("get_cpu_power_controls", args).await;
            assert_eq!(error, "invalid CPU profile context");
        }
    });
}

#[test]
fn boost_is_found_in_all_three_places_and_answered_in_its_own_words() {
    let amd = "sys/devices/system/cpu/amd_pstate/cpb_boost";
    let policy = |n: u32| format!("{POLICY}{n}/boost");
    for (files, on, off) in [
        (vec![BOOST_FILE.to_owned(), amd.into()], "1", "0"),
        (
            vec![amd.into(), policy(0), policy(1)],
            "enabled",
            "disabled",
        ),
        (vec![policy(0), policy(1)], "1", "0"),
    ] {
        run(async {
            let bench = saved(json!(null), json!(null));
            std::fs::remove_file(bench.root.0.join(BOOST_FILE)).unwrap();
            for file in &files {
                bench.root.write(file, format!("{off}\n"));
            }
            bench.call("set_cpu_boost", change(true)).await;
            assert_eq!(bench.root.read(&files[0]), on);
            let others = if files.len() == 2 && files[1] != amd {
                on
            } else {
                off
            };
            assert_eq!(bench.root.read(&files[1]).trim(), others);
        });
    }
    run(async {
        let bench = saved(json!(null), json!(null));
        std::fs::remove_file(bench.root.0.join(BOOST_FILE)).unwrap();
        let error = bench.refusal("set_cpu_boost", change(true)).await;
        assert_eq!(error, "CPU control is unsupported");
        bench.root.write(&policy(1), "1");
        let error = bench.refusal("set_cpu_boost", change(true)).await;
        assert_eq!(error, "CPU Boost is missing from one or more CPU policies");
    });
}

#[test]
fn default_becomes_the_kernels_value_and_stays_the_saved_choice() {
    for (names, value) in [
        (NAMES.to_owned(), "balance_performance"),
        (format!("{NAMES} custom"), "128"),
    ] {
        run(async {
            let bench = saved(json!(false), json!("performance"));
            bench.hardware("0", "performance");
            bench.kernel_takes(&names);
            bench.state().default = value;
            let status = bench.call("set_epp", change("default")).await;
            assert_eq!(status["epp"]["value"], value);
            assert_eq!(status["profile"]["epp"], "default");
            assert_eq!(bench.epp(), "default");
            assert_eq!(bench.cpu(), format!("0 {value}"));
            bench.hardware("0", "performance");
            bench.pass_after(60).await;
            assert_eq!(bench.cpu(), format!("0 {value}"));
        });
    }
}

#[test]
fn a_policy_that_refuses_brings_the_others_back() {
    run(async {
        let bench = saved(json!(false), json!("performance"));
        bench.hardware("0", "performance");
        for value in ["default", "power"] {
            bench.state().refused = vec!["epp1=power", "epp1=default"];
            let error = bench.refusal("set_epp", change(value)).await;
            assert_eq!(
                error,
                format!("EPP write failed: {BROKEN}; previous state restored")
            );
            assert_eq!(bench.cpu(), "0 performance");
            assert_eq!(bench.epp(), "performance");
        }
        // one that is there already is no failure
        bench.state().refused.clear();
        bench
            .root
            .write(&format!("{POLICY}0/energy_performance_preference"), "power");
        bench.wrote();
        bench.call("set_epp", change("power")).await;
        assert_eq!(bench.wrote(), ["epp1=power"]);
        assert_eq!(bench.cpu(), "0 power");
        // and policies that differ are brought together
        bench.root.write(
            &format!("{POLICY}0/energy_performance_preference"),
            "performance",
        );
        assert_eq!(bench.status().await["ok"], false);
        bench.call("set_epp", change("balance_power")).await;
        assert_eq!(bench.cpu(), "0 balance_power");
    });
}

#[test]
fn an_ignored_write_is_no_success() {
    run(async {
        let bench = saved(json!(false), json!("77"));
        bench.state().ignored = vec!["boost"];
        let answer = bench.answer("set_cpu_boost", change(true)).await.unwrap();
        let error =
            "CPU Boost write failed: cpufreq/boost readback mismatch; previous state restored";
        assert_eq!(answer["error"], error);
        assert_eq!(answer["cpu_boost"]["enabled"], false, "what it is");
        assert_eq!(bench.file()["settings"]["cpu_boost_enabled"], false);
    });
}

#[test]
fn another_programs_value_is_not_undone() {
    run(async {
        let bench = saved(json!(false), json!("performance"));
        bench.hardware("0", "performance");
        let first = bench
            .root
            .0
            .join(format!("{POLICY}0/energy_performance_preference"));
        bench.state().hook = Some(Box::new(move |what| {
            if what == "epp1=balance_power" {
                std::fs::write(&first, "power").unwrap();
            }
        }));
        let error = bench.refusal("set_epp", change("balance_power")).await;
        assert!(
            error.contains("final readback mismatch; rollback incomplete: "),
            "{error}"
        );
        assert!(error.contains("changed externally"), "{error}");
        assert_eq!(bench.cpu(), "0 power/performance");
        assert_eq!(bench.epp(), "performance", "nothing of ours is left");
    });
}

/// The first choice for a game makes its profile; a refused one leaves none, and nothing else in its place.
#[test]
fn a_refused_first_choice_for_a_game_leaves_no_profile() {
    run(async {
        let bench = saved(json!(false), json!("77"));
        bench.play("7");
        let bench = bench.ready().await;
        bench.state().refused = vec!["epp1=power"];
        let args = json!(["power", "7", false, "7", false]);
        let error = bench.refusal("set_epp", args).await;
        assert!(error.ends_with("; previous state restored"), "{error}");
        assert_eq!(bench.file()["game_profiles"], json!({}));
    });
}

/// The saved choice is what makes an uninstall put the control back.
#[test]
fn the_choice_stays_when_the_hardware_may_still_have_it() {
    for (value, epp) in [("power", "power"), ("default", "default")] {
        run(async {
            let bench = saved(json!(null), json!(null));
            bench.state().breaks = Some(("epp0", "policy0/energy_performance_preference"));
            let error = bench.refusal("set_epp", change(value)).await;
            assert!(error.contains("rollback incomplete"), "{error}");
            assert_eq!(bench.epp(), epp);
            let state = &mut *bench.state();
            (state.breaks, state.broken) = (None, None);
        });
    }
    run(async {
        // a crash between the save and the end of the write
        let bench = saved(json!(null), json!(null));
        let file = bench.root.0.join(FILE);
        bench.state().hook = Some(Box::new(move |what| {
            if what == "epp0=power" {
                let text = std::fs::read_to_string(&file).unwrap();
                let saved: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(saved["settings"]["epp"], "power");
            }
        }));
        bench.call("set_epp", change("power")).await;
        let baseline = json!({"cpu_boost_enabled": false, "epp": "77"});
        assert!(bench.file()["baseline"].is_null(), "only a start marks it");
        let mut file = bench.file();
        file["baseline"] = baseline;
        let bench = Bench::over(std::mem::replace(&mut { bench }.root, Scratch::new())).saved(file);
        bench.uninstall().await.unwrap();
        assert_eq!(bench.cpu(), "0 77");
    });
}

#[test]
fn a_choice_that_cannot_be_saved_never_touches_the_hardware() {
    run(async {
        let bench = saved(json!(false), json!("77")).ready().await;
        bench.disk_full(true);
        for (rpc, value) in [("set_epp", json!("power")), ("set_cpu_boost", json!(true))] {
            let error = bench.refusal(rpc, change(value)).await;
            assert!(error.starts_with("settings persist failed: "), "{error}");
        }
        assert_eq!(bench.wrote(), [""; 0]);
        bench.disk_full(false);
        assert_eq!(bench.epp(), "77");
        // the disk fills up before the choice is taken back
        let (file, away) = (bench.root.0.join(FILE), bench.root.0.join("away"));
        bench.state().refused = vec!["epp1=power"];
        bench.state().hook = Some(Box::new(move |what| {
            if what == "epp0=power" {
                std::fs::rename(&file, &away).unwrap();
                std::fs::create_dir(&file).unwrap();
            }
        }));
        let error = bench.refusal("set_epp", change("power")).await;
        assert!(
            error.contains("previous state restored; settings revert failed: "),
            "{error}"
        );
        assert_eq!(bench.cpu(), "0 77");
    });
}

#[test]
fn an_older_kernel_gets_the_nearest_name_and_the_exact_value_stays() {
    run(async {
        let bench = Bench::new().with(json!({"7": game_with_ac()}));
        bench.kernel_takes(NAMES);
        bench.hardware("0", "balance_performance");
        bench.charger(false);
        let bench = bench.ready().await;
        let before = bench.file();
        assert_eq!(bench.cpu(), "0 balance_performance", "of 77");
        let status = bench.status().await;
        let note = status["epp"]["compatibility_note"].as_str().unwrap();
        let text = "This kernel supports EPP presets only. Saved EPP 77 uses balance performance when this profile is \
                    active. The exact saved value is retained for newer kernels.";
        assert_eq!(note, text);
        bench.play("7");
        bench.pass_after(5).await;
        assert_eq!(bench.cpu(), "1 balance_power", "of 204");
        bench.charger(true);
        bench.pass_after(5).await;
        assert_eq!(bench.cpu(), "0 performance", "of 26");
        assert_eq!(bench.file()["game_profiles"], before["game_profiles"]);
        assert_eq!(bench.epp(), "77");
        let error = bench.refusal("set_epp", change("77")).await;
        assert_eq!(error, "invalid or unsupported EPP value");
        bench.kernel_takes(&format!("{NAMES} custom"));
        bench.pass_after(60).await;
        assert_eq!(bench.cpu(), "0 26");
        bench.play("");
        bench.pass_after(5).await;
        assert_eq!(bench.cpu(), "0 77");
        assert!(
            bench.status().await["epp"]
                .get("compatibility_note")
                .is_none()
        );
    });
    let root = Scratch::ayaneo3();
    let policy = format!("{POLICY}0/energy_performance_");
    root.write(&format!("{policy}preference"), "default");
    root.write(&format!("{policy}available_preferences"), "default odd");
    let epp = Epp::read(&root.root(), &RealIo);
    assert!(epp.available && epp.nearest("77").is_none() && epp.nearest("256").is_none());
}

#[test]
fn both_controls_are_put_back_every_minute_and_never_beside_powerstation() {
    run(async {
        let bench = saved(json!(false), json!("77")).ready().await;
        bench.hardware("1", "128");
        bench.pass_after(30).await;
        assert_eq!(bench.cpu(), "1 128");
        bench.pass_after(30).await;
        assert_eq!(bench.cpu(), "0 77");
        for (services, ok) in [(Some((0, 0, "")), true), (None, false)] {
            bench.state().services = services;
            bench.hardware("1", "128");
            bench.pass_after(60).await;
            assert_eq!(bench.cpu(), "1 128");
            let restored = bench.env.diag.find("cpu_power_restore_failed").is_none();
            assert_eq!(restored, ok, "an unknown owner is reported");
        }
        // not asked when there is nothing to write
        let bench = saved(json!(null), json!(null)).ready().await;
        bench.state().asked = 0;
        bench.pass_after(60).await;
        assert_eq!(bench.state().asked, 0);
    });
}

#[test]
fn an_uninstall_gives_back_what_the_system_had_and_only_what_was_managed() {
    let given_back = async |file: Value, boot: &str| {
        let bench = Bench::new().saved(file);
        bench.root.write("proc/sys/kernel/random/boot_id", boot);
        bench.hardware("0", "77");
        let before = bench.file();
        let result = bench.uninstall().await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(bench.file()["settings"], before["settings"]);
        (bench.cpu(), bench.file()["baseline"].clone())
    };
    let baseline = json!({"cpu_boost_enabled": true, "epp": "balance_power"});
    let pending = json!({"pending": true, "after_boot": "boot-1"});
    let none = limits("", [15, 25, 30], json!({"enabled": false}));
    let ac = json!({"7": {"ac_epp": "26", "ac_cpu_boost_enabled": false}});
    run(async {
        let file = json!({"settings": global(), "baseline": baseline});
        assert_eq!(given_back(file, "boot-1").await.0, "1 balance_power");
        // never read in this boot: the hardware may have our values, so the kernel's usual ones
        let file = json!({"settings": global(), "baseline": pending});
        let (cpu, marker) = given_back(file.clone(), "boot-1").await;
        assert_eq!(
            (cpu.as_str(), marker),
            ("1 balance_performance", pending.clone())
        );
        // the next boot's own are read first
        let (cpu, marker) = given_back(file, "boot-2").await;
        let own = json!({"cpu_boost_enabled": false, "epp": "77"});
        assert_eq!((cpu.as_str(), marker), ("0 77", own));
        let file = json!({"settings": none, "baseline": baseline});
        assert_eq!(
            given_back(file, "boot-1").await.0,
            "0 77",
            "nothing managed"
        );
        let file = json!({"settings": none, "game_profiles": ac, "baseline": baseline});
        assert_eq!(
            given_back(file, "boot-1").await.0,
            "1 balance_power",
            "by a game"
        );
    });
    run(async {
        // one that fails is told, the other is still given back
        let bench = Bench::new().saved(json!({"settings": global(), "baseline": baseline}));
        bench.state().refused = vec!["boost"];
        let error = bench.uninstall().await.unwrap_err();
        assert!(
            error
                .message()
                .starts_with("CPU Boost: CPU Boost write failed: "),
            "{error}"
        );
        assert_eq!(bench.cpu(), "0 balance_power");
    });
}

#[test]
fn the_systems_own_values_are_read_before_the_first_write() {
    run(async {
        let bench = Bench::new().started().await;
        assert_eq!(bench.file()["baseline"], json!({"pending": true}));
        bench.after(1.0).await;
        assert_eq!(bench.limits().len(), 1);
        let own = json!({"cpu_boost_enabled": false, "epp": "77"});
        assert_eq!(bench.file()["baseline"], own);
        bench.hardware("1", "power");
        bench.call("set_epp", change("26")).await;
        assert_eq!(bench.file()["baseline"], own, "once");
        bench.unload().await;
    });
}

#[test]
fn a_value_that_could_not_be_read_at_first_is_read_later_and_given_back() {
    run(async {
        let bench = Bench::new().started().await;
        bench.state().broken = Some("cpufreq/boost");
        bench.after(1.0).await;
        assert_eq!(bench.limits().len(), 1);
        assert_eq!(bench.file()["baseline"], json!({"epp": "77"}));
        bench.state().broken = None;
        bench.hardware("0", "77");
        let on = bench.call("set_cpu_boost", change(true)).await;
        assert_eq!(
            (on["ok"].clone(), bench.cpu()),
            (json!(true), "1 77".into())
        );
        let own = json!({"cpu_boost_enabled": false, "epp": "77"});
        assert_eq!(bench.file()["baseline"], own);
        bench.uninstall().await.unwrap();
        assert_eq!(bench.cpu(), "0 77");
    });
}

/// It was never read, so it was never written either; the other one is still given back.
#[test]
fn an_uninstall_leaves_a_value_alone_that_it_cannot_read() {
    run(async {
        for (broken, given_back) in [
            ("cpufreq/boost", "1 77"),
            ("energy_performance_preference", "0 26"),
        ] {
            let own = match broken {
                "cpufreq/boost" => json!({"epp": "77"}),
                _ => json!({"cpu_boost_enabled": false}),
            };
            let bench = Bench::new().saved(json!({"settings": global(), "baseline": own}));
            bench.hardware("1", "26");
            bench.state().broken = Some(broken);
            bench.uninstall().await.unwrap();
            assert_eq!(bench.cpu(), given_back, "{broken}");
            assert_eq!(bench.file()["baseline"], own, "{broken}");
        }
    });
}

#[test]
fn a_write_without_the_control_names_the_one_that_is_missing() {
    let settings = json!({"settings": global(), "baseline": {"pending": true}});
    let bench = Bench::new().saved(settings);
    std::fs::remove_file(bench.root.0.join(BOOST_FILE)).unwrap();
    for policy in 0..2 {
        let path = format!("{POLICY}{policy}/energy_performance_preference");
        std::fs::remove_file(bench.root.0.join(path)).unwrap();
    }
    for (field, value, text) in [
        (BOOST, json!(true), "CPU Boost is unsupported"),
        (EPP, json!("77"), "EPP is unsupported"),
    ] {
        let written = bench.tdp.control.saved.write_cpu(&bench.op, field, &value);
        assert_eq!(written.unwrap().unwrap_err().error, text);
    }
    assert_eq!(bench.file()["baseline"], json!({"pending": true}));
}

/// The next read of the baseline would take the plugin's own value for the system's.
#[test]
fn a_value_that_could_not_be_read_just_before_the_write_is_not_overwritten() {
    run(async {
        let settings = limits("", [15, 25, 30], json!({"cpu_boost_enabled": false}));
        let file = json!({"settings": settings, "baseline": {"pending": true}});
        let bench = Bench::new().saved(file);
        bench.hardware("1", "128");
        // before the limits and before CPU Boost; the write itself would read it again
        (bench.state().broken, bench.state().heals) = (Some("cpufreq/boost"), Some(2));
        let bench = bench.ready().await;
        assert_eq!(bench.state().heals, Some(0));
        assert_eq!(
            bench.state().smu,
            [15.0, 25.0, 30.0],
            "the limits do not wait"
        );
        assert_eq!(bench.cpu(), "1 128");
        bench.pass_after(60).await;
        assert_eq!(bench.cpu(), "0 128");
        let own = json!({"cpu_boost_enabled": true, "epp": "128"});
        assert_eq!(bench.file()["baseline"], own);
        bench.uninstall().await.unwrap();
        assert_eq!(bench.cpu(), "1 128");
    });
}

/// A CPU that is offline keeps its policy folder, but its files cannot be read.
#[test]
fn an_offline_policy_is_left_out() {
    struct Offline(&'static str);
    impl Io for Offline {
        fn read(&self, path: &Path) -> io::Result<String> {
            match path.to_string_lossy().contains(self.0) {
                true => Err(io::Error::from_raw_os_error(16)),
                false => RealIo.read(path),
            }
        }
        fn write(&self, path: &Path, value: &str) -> io::Result<()> {
            assert!(!path.to_string_lossy().contains(self.0));
            RealIo.write(path, value)
        }
        fn archive<'a>(
            &'a self,
            _: &'a Path,
            _: Cancel,
        ) -> Pin<Box<dyn Future<Output = Result<File, Error>> + 'a>> {
            unreachable!()
        }
    }
    let bench = Bench::new();
    let offline = Offline("policy1");
    let epp = Epp::read(&bench.root.root(), &offline);
    assert_eq!((epp.value.as_deref(), epp.error.as_str()), (Some("77"), ""));
    Epp::write(&bench.op, &offline, "power").unwrap();
    assert_eq!(bench.cpu(), "0 power/77");
    let none = Epp::read(&bench.root.root(), &Offline("policy"));
    assert_eq!(none.error, "EPP state unavailable: no online CPU policies");
}

/// The real files, with the kernel failing a chosen read or write.
struct Faulty<R, W> {
    read: R,
    write: W,
}

impl<R, W> Io for Faulty<R, W>
where
    R: Fn(&Path) -> io::Result<String> + Send + Sync,
    W: Fn(&Path, &str) -> io::Result<()> + Send + Sync,
{
    fn read(&self, path: &Path) -> io::Result<String> {
        (self.read)(path)
    }

    fn write(&self, path: &Path, value: &str) -> io::Result<()> {
        (self.write)(path, value)
    }

    fn archive<'a>(
        &'a self,
        _: &'a Path,
        _: Cancel,
    ) -> Pin<Box<dyn Future<Output = Result<File, Error>> + 'a>> {
        unreachable!()
    }
}

#[test]
fn a_policy_that_goes_offline_at_the_final_readback_keeps_the_write() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    run(async {
        let bench = Bench::new();
        let reads = AtomicUsize::new(0);
        let faulty = Faulty {
            read: |path: &Path| {
                let name = path.to_string_lossy();
                if name.contains("policy1")
                    && name.ends_with("energy_performance_preference")
                    && reads.fetch_add(1, Ordering::SeqCst) == 2
                {
                    return Err(io::Error::from_raw_os_error(19));
                }
                RealIo.read(path)
            },
            write: |path: &Path, value: &str| RealIo.write(path, value),
        };
        Epp::write(&bench.op, &faulty, "power").unwrap();
        assert_eq!(bench.cpu(), "0 power");
        assert_eq!(reads.load(Ordering::SeqCst), 3);
    });
}

#[test]
fn a_final_readback_error_is_no_success_and_brings_the_policies_back() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    run(async {
        let bench = Bench::new();
        let reads = AtomicUsize::new(0);
        let faulty = Faulty {
            read: |path: &Path| {
                let name = path.to_string_lossy();
                if name.contains("policy1")
                    && name.ends_with("energy_performance_preference")
                    && reads.fetch_add(1, Ordering::SeqCst) == 2
                {
                    return Err(io::Error::from_raw_os_error(5));
                }
                RealIo.read(path)
            },
            write: |path: &Path, value: &str| RealIo.write(path, value),
        };
        let not = Epp::write(&bench.op, &faulty, "power").unwrap_err();
        assert_eq!(
            not.error,
            format!("EPP write failed: {BROKEN}; previous state restored")
        );
        assert!(not.restored);
        assert_eq!(bench.cpu(), "0 77");
    });
}

#[test]
fn a_policy_that_disappears_before_its_write_is_left_out() {
    run(async {
        let bench = Bench::new();
        let faulty = Faulty {
            read: |path: &Path| RealIo.read(path),
            write: |path: &Path, value: &str| {
                let name = path.to_string_lossy();
                if name.contains("policy1") && name.ends_with("energy_performance_preference") {
                    let _ = std::fs::remove_file(path);
                    return Err(io::Error::from_raw_os_error(2));
                }
                RealIo.write(path, value)
            },
        };
        Epp::write(&bench.op, &faulty, "power").unwrap();
        let policy0 = format!("{POLICY}0/energy_performance_preference");
        assert_eq!(bench.root.read(&policy0), "power");
        assert!(
            !bench
                .root
                .0
                .join(format!("{POLICY}1/energy_performance_preference"))
                .exists()
        );
    });
}

#[test]
fn a_busy_write_to_a_readable_policy_is_refused_and_reverted() {
    run(async {
        let bench = Bench::new();
        let faulty = Faulty {
            read: |path: &Path| RealIo.read(path),
            write: |path: &Path, value: &str| {
                let name = path.to_string_lossy();
                if name.contains("policy1") && name.ends_with("energy_performance_preference") {
                    return Err(io::Error::from_raw_os_error(16));
                }
                RealIo.write(path, value)
            },
        };
        let not = Epp::write(&bench.op, &faulty, "power").unwrap_err();
        assert!(not.error.starts_with("EPP write failed: "), "{}", not.error);
        assert!(not.restored, "{}", not.error);
        assert_eq!(bench.cpu(), "0 77");
    });
}

#[test]
fn a_readback_that_is_no_epp_at_all_is_no_mismatch_to_revert() {
    run(async {
        let bench = Bench::new();
        bench.hardware("0", "performance");
        let faulty = Faulty {
            read: |path: &Path| RealIo.read(path),
            write: |path: &Path, value: &str| {
                let name = path.to_string_lossy();
                if name.contains("policy0") && name.ends_with("energy_performance_preference") {
                    return RealIo.write(path, "BAD!");
                }
                RealIo.write(path, value)
            },
        };
        let not = Epp::write(&bench.op, &faulty, "power").unwrap_err();
        assert!(not.error.contains("invalid EPP readback"), "{}", not.error);
        assert!(not.error.contains("rollback incomplete"), "{}", not.error);
        assert!(!not.restored, "{}", not.error);
    });
}

#[test]
fn the_offered_epp_words_are_names_and_custom_only() {
    let bench = Bench::new();
    for token in ["BAD!", "77"] {
        for policy in 0..2 {
            let path = format!("{POLICY}{policy}/energy_performance_available_preferences");
            bench.root.write(&path, format!("{NAMES} custom {token}"));
        }
        let epp = Epp::read(&bench.root.root(), &RealIo);
        assert!(!epp.available, "{token}: {}", epp.error);
        assert!(
            epp.error.contains("invalid EPP preference"),
            "{token}: {}",
            epp.error
        );
    }
}

/// Custom alone is a numeric EPP on every policy, while lists with nothing in common are no choice at all.
#[test]
fn custom_only_offers_numbers_and_disjoint_names_offer_nothing() {
    let bench = Bench::new();
    for policy in 0..2 {
        let path = format!("{POLICY}{policy}/energy_performance_available_preferences");
        bench.root.write(&path, "custom");
    }
    let epp = Epp::read(&bench.root.root(), &RealIo);
    assert!(epp.available, "{}", epp.error);
    assert_eq!(epp.error, "");
    assert!(epp.names.is_empty());
    assert!(epp.numbers);
    assert_eq!((epp.value.as_deref(), epp.number), (Some("77"), Some(77)));
    Epp::write(&bench.op, &RealIo, "50").unwrap();
    assert_eq!(bench.cpu(), "0 50");

    let bench = Bench::new();
    for (policy, names) in [
        (0, "performance balance_performance"),
        (1, "power balance_power"),
    ] {
        let path = format!("{POLICY}{policy}/energy_performance_available_preferences");
        bench.root.write(&path, names);
    }
    let epp = Epp::read(&bench.root.root(), &RealIo);
    assert!(!epp.available);
    assert_eq!(
        epp.error,
        "no EPP preference is supported by every CPU policy"
    );
    let not = Epp::write(&bench.op, &RealIo, "77").unwrap_err();
    assert_eq!(
        not.error,
        "no EPP preference is supported by every CPU policy"
    );
    assert!(not.restored);
    assert_eq!(bench.cpu(), "0 77", "nothing was written");
}

#[test]
fn a_kernel_without_epp_files_is_unsupported_not_broken() {
    let bench = Bench::new();
    for policy in 0..2 {
        let path = format!("{POLICY}{policy}/energy_performance_preference");
        std::fs::remove_file(bench.root.0.join(path)).unwrap();
    }
    let epp = Epp::read(&bench.root.root(), &RealIo);
    assert!(!epp.available);
    assert_eq!(epp.error, "");
    let not = Epp::write(&bench.op, &RealIo, "power").unwrap_err();
    assert_eq!(not.error, "EPP is unsupported");
}

#[test]
fn a_rollback_the_kernel_ignores_is_not_reported_restored() {
    run(async {
        let bench = saved(json!(false), json!("performance"));
        bench.hardware("0", "performance");
        bench.state().ignored = vec!["epp0=performance"];
        bench.state().refused = vec!["epp1=balance_power"];
        let error = bench.refusal("set_epp", change("balance_power")).await;
        assert!(error.contains("rollback incomplete"), "{error}");
        assert!(
            error.contains("policy0/energy_performance_preference rollback readback mismatch"),
            "{error}"
        );
        assert_eq!(bench.cpu(), "0 balance_power/performance");
        assert_eq!(
            bench.epp(),
            json!("balance_power"),
            "the choice stays while something is left behind"
        );
    });
}

#[test]
fn a_default_that_becomes_a_word_the_kernel_does_not_take_is_refused() {
    run(async {
        let bench = saved(json!(false), json!("performance"));
        bench.hardware("0", "performance");
        bench.kernel_takes(NAMES);
        bench.state().default = "128";
        let error = bench.refusal("set_epp", change("default")).await;
        assert!(error.contains("invalid default EPP readback"), "{error}");
        assert_eq!(bench.cpu(), "0 128/performance");
    });
}
