// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The control core: what survives a restart, what a pass may write, and the panel's sample.

use super::*;

impl Bench {
    /// Stops the module like `unload` and starts it again over the same files with fresh work signals.
    async fn restart(&mut self) {
        self.unload().await;
        self.wrote();
        let (op, stop) = crate::core::testing::op(&self.env, Name::Tdp, Kind::Work);
        self.op = op;
        self.stop = stop;
        self.tdp.start(self.op.clone()).await.unwrap();
    }
}

#[test]
fn a_restart_keeps_the_open_panel_lease() {
    run(async {
        let mut bench = Bench::new().with(json!({})).started().await;
        bench.after(1.0).await;
        bench.call("set_panel_active", json!([true])).await;
        bench.after(2.25).await;
        assert!(!bench.sent("tdp_info").is_empty(), "the panel is served");
        bench.restart().await;
        let before = bench.sent("tdp_info").len();
        bench.after(2.25).await;
        assert!(
            bench.sent("tdp_info").len() > before,
            "the panel lease survived the restart"
        );
        bench.unload().await;
    });
}

#[test]
fn a_restart_keeps_the_game_the_panel_reported() {
    run(async {
        let mut bench = Bench::new()
            .with(json!({"7": game(json!(true), json!("204"))}))
            .started()
            .await;
        bench.after(1.0).await;
        bench.wrote();
        bench.call("set_active_app", json!(["7"])).await;
        assert_eq!(bench.limits(), ["15/18/25"]);
        bench.restart().await;
        bench.after(1.0).await;
        assert_eq!(bench.limits(), ["15/18/25"]);
        assert_eq!(bench.state().smu, [15.0, 18.0, 25.0]);
        assert_eq!(bench.cpu(), "1 204");
        bench.unload().await;
    });
}

#[test]
fn a_hurry_is_used_once_and_idle_loops_do_not_pass() {
    run(async {
        let bench = Bench::new();
        let control = &bench.tdp.control;
        assert!(!control.take_hurry(), "nothing asked for an immediate pass");
        control.use_helper();
        assert!(control.take_hurry());
        assert!(!control.take_hurry(), "a hurry is one pass");
    });
    run(async {
        let bench = Bench::new().with(json!({})).started().await;
        bench.after(1.0).await;
        bench.state().infos = 0;
        let asked = bench.state().asked;
        bench.wrote();
        bench.after(3.5).await;
        assert_eq!(
            bench.state().infos,
            0,
            "no read while the five seconds last"
        );
        assert_eq!(bench.state().asked, asked);
        assert_eq!(bench.limits(), [""; 0]);
        bench.unload().await;
    });
}

#[test]
fn the_panel_lease_ends_at_ninety_seconds() {
    run(async {
        let bench = Bench::new().ready().await;
        bench.call("set_panel_active", json!([true])).await;
        let control = &bench.tdp.control;
        assert!(control.panel_open(&bench.env));
        bench.env.clock.advance(Duration::from_secs(89));
        assert!(control.panel_open(&bench.env));
        bench.env.clock.advance(Duration::from_secs(1));
        assert!(
            !control.panel_open(&bench.env),
            "the lease ends at ninety seconds"
        );
    });
}

#[test]
fn with_no_cpu_choice_an_unknown_owner_is_not_an_error() {
    run(async {
        let settings = limits("", [25, 28, 35], json!({"enabled": true}));
        let bench = Bench::new()
            .saved(json!({"settings": settings}))
            .ready()
            .await;
        bench.state().services = None;
        bench.wrote();
        let answer = bench.answer("reapply", json!([])).await.unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["cpu_power_errors"], json!([]));
        assert_eq!(bench.wrote(), [""; 0]);
    });
}

#[test]
fn a_limit_the_smu_does_not_keep_is_left_alone_for_the_same_target() {
    run(async {
        let bench = Bench::new()
            .saved(json!({
                "settings": limits("", [30, 43, 45], json!({"active_preset": "performance"}))
            }))
            .ready()
            .await;
        let machine = bench.machine.clone();
        let stuck = 40.0;
        bench.state().smu[1] = stuck;
        bench.state().hook = Some(Box::new(move |what| {
            if what.ends_with("--info") {
                machine.state().smu[1] = stuck;
            }
        }));
        for _ in 0..8 {
            bench.pass_after(5).await;
        }
        assert_eq!(bench.limits(), ["30/43/45"; 3]);
    });
}

#[test]
fn settle_does_nothing_when_disabled_or_without_a_helper() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        bench.call("set_plugin_enabled", json!([false])).await;
        bench.state().smu = [10.0, 12.0, 14.0];
        bench.wrote();
        bench.tdp.control.settle(&bench.op).await.unwrap();
        assert_eq!(
            bench.limits(),
            [""; 0],
            "a disabled plugin writes no limits"
        );
        assert!(bench.env.diag.find("limits_apply_failed").is_none());
    });
    run(async {
        let bench = Bench::new().without_helper().with(json!({}));
        bench.tdp.control.settle(&bench.op).await.unwrap();
        assert_eq!(
            bench.wrote(),
            [""; 0],
            "without a helper there is nothing to write"
        );
        assert!(bench.env.diag.find("limits_apply_failed").is_none());
    });
}

#[cfg(unix)]
#[test]
fn the_panels_draw_is_rounded_to_a_tenth_of_a_watt() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        let rapl = "sys/class/powercap/intel-rapl:0";
        bench.root.write(&format!("{rapl}/name"), "package-0\n");
        bench.root.write(&format!("{rapl}/energy_uj"), "5000000\n");
        let control = &bench.tdp.control;
        let first = control.refresh_info(&bench.op).await.unwrap();
        assert!(first.get("package_draw").is_none());
        bench.root.write(&format!("{rapl}/energy_uj"), "29680000\n");
        bench.env.clock.advance(Duration::from_secs(2));
        let second = control.refresh_info(&bench.op).await.unwrap();
        let draw = second["package_draw"]
            .as_f64()
            .expect("the second sample has a draw");
        assert!((draw - 12.3).abs() < 1e-9, "{draw}");
    });
}

#[test]
fn a_failed_game_edit_gives_back_the_cpu_control_the_game_did_not_manage() {
    run(async {
        let settings = limits(
            "",
            [25, 28, 35],
            json!({"enabled": true, "cpu_boost_enabled": false}),
        );
        let bench = Bench::new()
            .saved(json!({"settings": settings}))
            .ready()
            .await;
        bench.hardware("0", "77");
        bench.play("7");
        bench.disk_full(true);
        let error = bench
            .refusal("apply_tdp", new("7", [15, 18, 25], "custom"))
            .await;
        assert!(error.ends_with("; previous target restored"), "{error}");
        assert_eq!(bench.cpu(), "0 77", "the unmanaged EPP is back");
        bench.disk_full(false);
    });
}
