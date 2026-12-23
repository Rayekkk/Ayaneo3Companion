// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! RyzenAdj: how it is fetched, checked and read.

use dk::net::Redirects;

use super::super::helper::{BINARY_SHA256, parse};
use super::super::io::{ARCHIVE_SHA256, ARCHIVE_URL, archive_options};
use super::*;

impl Bench {
    /// What the helper's folder holds.
    fn helper_files(&self) -> Vec<String> {
        let entries = std::fs::read_dir(self.helper_folder());
        let entries = entries.into_iter().flatten().flatten();
        let names = entries.map(|entry| entry.file_name().into_string().unwrap());
        names.collect()
    }

    async fn retry_offered(&self) -> bool {
        self.call("get_caps", json!([])).await["helper_retry_available"] == true
    }
}

#[test]
fn the_pins_are_those_of_1_5_0() {
    assert_eq!(
        ARCHIVE_URL,
        "https://github.com/FlyGoat/RyzenAdj/releases/download/v0.19.0/ryzenadj-manylinux_2_28-x86_64.tar.gz"
    );
    let archive = "d04547f111c6af3e40d3f210468adb884561618ddade0b640d90e50c88d03444";
    let binary = "18a61170efec95d2366355b9dd5c75a961a9e8008d42e3471f4f414a6faec471";
    assert_eq!([ARCHIVE_SHA256, BINARY_SHA256], [archive, binary]);
    assert_eq!(FOLDER, "var/lib/ayaneo3companion-tdp");
    let options = archive_options(Cancel::new());
    let hosts = options.hosts.unwrap();
    assert_eq!(hosts[0], "github.com");
    assert!(
        hosts[1..]
            .iter()
            .all(|host| host.ends_with(".githubusercontent.com"))
    );
    assert!(matches!(options.redirects, Redirects::To(to) if to == hosts[1..]));
    assert_eq!((options.deadline.as_secs(), options.limit), (60, 32 << 20));
    assert!(options.cancel.is_some());
}

#[test]
fn without_a_network_the_start_is_over_and_the_monitor_tries_again() {
    run(async {
        let bench = Bench::new()
            .without_helper()
            .with(json!({}))
            .started()
            .await;
        assert_eq!(bench.state().downloads, 0);
        assert_eq!(bench.call("is_ready", json!([])).await["ready"], true);
        bench.after(1.0).await;
        assert_eq!(bench.state().downloads, 1);
        let caps = bench.call("get_caps", json!([])).await;
        let error = "The verified RyzenAdj helper is unavailable: RyzenAdj download failed: The server could not be \
                     reached. Companion tries again by itself.";
        assert_eq!(caps["tdp_error"], error);
        assert!(bench.retry_offered().await);
        assert_eq!(bench.cpu(), "0 77", "CPU choices do not need it");
        bench.state().archive = Archive::Bytes(archive_of("pkg/ryzenadj", b"other"));
        bench.after(90.0).await;
        assert_eq!(bench.state().downloads, 3);
        let caps = bench.call("get_caps", json!([])).await;
        let error = caps["tdp_error"].as_str().unwrap();
        assert!(error.contains("checksum mismatch"), "{error}");
        assert!(
            error.ends_with(&format!(
                "{}. Companion tries again by itself.",
                dk::fs::sha256(HELPER)
            )),
            "{error}"
        );
        bench.state().archive = Archive::Bytes(archive_of("pkg/ryzenadj", HELPER));
        bench.wrote();
        bench.after(300.0).await;
        assert_eq!(bench.state().downloads, 4);
        assert_eq!(bench.limits(), ["25/28/35"]);
        assert!(!bench.retry_offered().await);
        bench.after(3600.0).await;
        assert_eq!(bench.state().downloads, 4);
        bench.unload().await;
    });
}

#[test]
fn a_download_is_installed_only_when_the_binary_is_the_pinned_one() {
    let missing = "ryzenadj binary not found inside tarball";
    for (archive, text) in [
        (archive_of("pkg/readme", HELPER), missing),
        (archive_of("pkg/ryzenadj", b"other"), "checksum mismatch"),
        (vec![b'x'; 600], ""),
        (vec![], ""),
    ] {
        run(async {
            let bench = Bench::new().without_helper().started().await;
            bench.after(1.0).await;
            bench.state().archive = Archive::Bytes(archive);
            let error = bench.refusal("retry_helper", json!([])).await;
            assert!(error.contains(text) && !error.is_empty(), "{error}");
            assert_eq!(bench.helper_files(), [""; 0]);
            assert!(bench.retry_offered().await);
            // a later one installs it, over what a power cut left
            std::fs::write(bench.helper_folder().join(".ryzenadj-new"), "half").unwrap();
            bench.state().archive = Archive::Bytes(archive_of("pkg/ryzenadj", HELPER));
            assert_eq!(
                bench.call("retry_helper", json!([])).await,
                json!({"ok": true})
            );
            assert_eq!(bench.helper_files(), ["ryzenadj"]);
            bench.after(1.5).await;
            assert_eq!(bench.limits(), ["15/25/30"], "with the next look");
            let downloads = bench.state().downloads;
            bench.call("retry_helper", json!([])).await;
            assert_eq!(bench.state().downloads, downloads, "it is there");
            bench.unload().await;
        });
    }
}

#[test]
fn a_stop_ends_the_download_and_installs_nothing() {
    run(async {
        let bench = Bench::new().without_helper();
        bench.state().archive = Archive::Endless;
        let bench = bench.started().await;
        bench.after(5.0).await;
        assert_eq!(bench.state().downloads, 1);
        let caps = bench.call("get_caps", json!([])).await;
        let text = "Downloading RyzenAdj, which sets the limits. This is needed once.";
        assert_eq!(caps["tdp_error"], text);
        let began = tokio::time::Instant::now();
        bench.unload().await;
        assert!(began.elapsed() < Duration::from_secs(1));
        assert_eq!(bench.helper_files(), [""; 0]);
    });
    run(async {
        let bench = Bench::new().without_helper();
        let helper = bench.tdp.control.helper.clone();
        bench.root.write("var/lib/x", "");
        helper.prepare().unwrap();
        let cancel = Cancel::new();
        cancel.cancel();
        let archive = archive_of("pkg/ryzenadj", HELPER);
        assert!(helper.install(&bench.op, &archive[..], &cancel).is_err());
        assert_eq!(bench.helper_files(), [""; 0]);
    });
}

#[test]
fn a_changed_binary_never_runs_and_is_replaced() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        let binary = bench.helper_folder().join("ryzenadj");
        std::fs::write(&binary, "changed").unwrap();
        bench.state().infos = 0;
        let error = bench.refusal("reapply", json!([])).await;
        assert_eq!(error, "verified ryzenadj is unavailable");
        assert!(bench.retry_offered().await);
        let caps = bench.call("get_caps", json!([])).await;
        let error = "The verified RyzenAdj helper is unavailable: its file was changed or removed. Press Retry helper \
                     download below.";
        assert_eq!(caps["tdp_error"], error, "nothing fetches it by itself");
        bench.event("helper_verification_failed");
        assert_eq!((bench.limits().len(), bench.state().infos), (0, 0));
        bench.state().archive = Archive::Bytes(archive_of("pkg/ryzenadj", HELPER));
        bench.call("retry_helper", json!([])).await;
        assert_eq!(std::fs::read(binary).unwrap(), HELPER);
        bench.pass().await;
        assert_eq!(bench.limits(), ["25/28/35"]);
    });
}

/// A binary that cannot be removed is an error, never a reason to fetch the archive over it.
#[cfg(unix)]
#[test]
fn a_binary_that_cannot_be_removed_is_not_downloaded_over() {
    use std::os::unix::fs::PermissionsExt;
    run(async {
        let bench = Bench::new();
        let binary = bench.helper_folder().join("ryzenadj");
        std::fs::write(&binary, "changed").unwrap();
        let folder = bench.helper_folder();
        std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o500)).unwrap();
        let error = bench.refusal("retry_helper", json!([])).await;
        std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o700)).unwrap();
        assert!(error.contains("Permission denied"), "{error}");
        assert_eq!(bench.state().downloads, 0);
        assert_eq!(std::fs::read(&binary).unwrap(), b"changed");
    });
    run(async {
        let bench = Bench::new();
        let binary = bench.helper_folder().join("ryzenadj");
        std::fs::remove_file(&binary).unwrap();
        std::fs::create_dir(&binary).unwrap();
        let error = bench.refusal("retry_helper", json!([])).await;
        assert!(error.contains("directory"), "{error}");
        assert_eq!(bench.state().downloads, 0);
    });
}

#[cfg(unix)]
#[test]
fn a_binary_others_could_change_never_runs() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    for (path, mode) in [("", 0o770), ("", 0o702), ("/ryzenadj", 0o775)] {
        run(async {
            let bench = Bench::new();
            let path = format!("{}{path}", bench.helper_folder().display());
            std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
            let bench = bench.started().await;
            bench.after(2.0).await;
            assert_eq!((bench.limits().len(), bench.state().infos), (0, 0));
            bench.unload().await;
        });
    }
    run(async {
        let bench = Bench::new();
        let elsewhere = bench.root.0.join("elsewhere");
        std::fs::rename(bench.helper_folder(), &elsewhere).unwrap();
        symlink(&elsewhere, bench.helper_folder()).unwrap();
        let bench = bench.started().await;
        let error = bench.refusal("retry_helper", json!([])).await;
        let text = "unsafe RyzenAdj directory /var/lib/ayaneo3companion-tdp";
        assert_eq!(error, text);
        assert!(elsewhere.join("ryzenadj").exists(), "not through the link");
        assert_eq!(bench.state().downloads, 0);
        bench.unload().await;
    });
}

/// 1.5.0 took any row with "SLOW" and "LIMIT" in it and failed on a value like "1.2.3".
#[test]
fn the_table_is_read_by_the_exact_names_of_its_rows() {
    let text = "CPU Family: Hawk Point\nSMU BIOS Interface Version: 18\nVersion: v0.19.0\n\
        |        Name         |   Value   |     Parameter      |\n\
        |---------------------|-----------|--------------------|\n\
        | STAPM LIMIT         |    28.001 | stapm-limit        |\n\
        | STAPM VALUE         |     5.120 |                    |\n\
        | PPT LIMIT FAST      |    45.000 | fast-limit         |\n\
        | PPT VALUE FAST      |     6.000 |                    |\n\
        | PPT LIMIT SLOW      |    43.000 | slow-limit         |\n\
        | PPT VALUE SLOW      |     5.500 |                    |\n\
        | StapmTimeConst      |   200.000 | stapm-time         |\n\
        | SlowPPTTimeConst    |     5.000 | slow-time          |\n\
        | PPT LIMIT APU       |    70.000 | apu-slow-limit     |\n\
        | APU SLOW LIMIT      |    71.000 | apu-slow-limit     |\n\
        | PPT VALUE APU       |     1.000 |                    |\n";
    let expected = json!({"spl_limit": 28.001, "spl_value": 5.12, "fppt_limit": 45.0, "fppt_value": 6.0,
        "sppt_limit": 43.0, "sppt_value": 5.5});
    assert_eq!(Value::Object(parse(text)), expected);
    for odd in [".", "1.2.3", "", "nan", "inf", "-1", "x"] {
        let rows = format!("| STAPM LIMIT | {odd} | x |\n| PPT LIMIT SLOW | 43.0 | x |");
        assert_eq!(
            Value::Object(parse(&rows)),
            json!({"sppt_limit": 43.0}),
            "{odd}"
        );
    }
    assert!(parse(BLOCKED).is_empty());
}
