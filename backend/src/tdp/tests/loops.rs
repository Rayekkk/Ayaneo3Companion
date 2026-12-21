// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The module's loops and calls: what a stop ends, what a failure only skips, and how often a download is tried.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// A stop ends the loop without a failure; another error only skips one round and the next one runs.
#[test]
fn a_stop_ends_pass_silently_and_another_failure_only_skips_a_round() {
    run(async {
        let bench = Bench::new().with(json!({})).ready().await;
        let control = &bench.tdp.control;
        bench.stop.request();
        let stopped = super::super::pass(&bench.op, control).await.unwrap_err();
        assert_eq!(stopped.name(), crate::core::work::STOPPED);
        assert!(
            bench.env.diag.find("enforcement_loop").is_none(),
            "a stop is not a failure"
        );
    });
    run(async {
        let mut bench = Bench::new().with(json!({})).ready().await;
        let control = &bench.tdp.control;
        let programs = bench.op.env.programs.clone();
        bench.op.env.programs =
            Programs::fake(|_| Err(Error::new("ModeConflict", "another program is reading")));
        assert!(control.pass(&bench.op).await.is_err());
        super::super::pass(&bench.op, control).await.unwrap();
        let event = bench.event("enforcement_loop");
        assert_eq!(event["level"], "warning");
        assert_eq!(event["context"]["status"], "unavailable");
        bench.op.env.programs = programs;
        super::super::pass(&bench.op, control).await.unwrap();
        assert!(bench.env.diag.find("monitor_failed").is_none());
    });
}

#[test]
fn go_on_stops_only_on_a_stop_and_logs_the_rest() {
    run(async {
        let bench = Bench::new().ready().await;
        let (work, stop) = crate::core::testing::op(&bench.env, Name::Tdp, Kind::Work);
        stop.request();
        let error = work.check().unwrap_err();
        let stopped = super::super::go_on(&bench.op, Err(error), "readback_unknown");
        assert_eq!(stopped.unwrap_err().name(), crate::core::work::STOPPED);
        assert!(bench.env.diag.find("readback_unknown").is_none());

        let other = Error::new("ModeConflict", "another program is writing");
        assert!(super::super::go_on(&bench.op, Err(other), "ac_settle_failed").is_ok());
        let event = bench.event("ac_settle_failed");
        assert_eq!(event["level"], "warning");
        assert_eq!(event["error"]["type"], "ModeConflict");
        assert!(super::super::go_on(&bench.op, Ok(()), "ac_poll_failed").is_ok());
        assert!(bench.env.diag.find("ac_poll_failed").is_none());
    });
}

#[test]
fn a_stop_during_the_info_read_ends_the_monitor_without_a_failure() {
    run(async {
        let bench = Bench::new().with(json!({})).started().await;
        bench.after(1.0).await;
        let began = Arc::new(tokio::sync::Notify::new());
        bench.env.programs.hang("--info", began);
        bench.call("set_panel_active", json!([true])).await;
        bench.env.programs.ran();
        bench.after(3.5).await;
        assert!(
            bench
                .env
                .programs
                .ran()
                .iter()
                .any(|line| line.ends_with("--info")),
            "the info read is in flight"
        );
        bench.stop.request();
        bench.after(0.25).await;
        assert!(
            bench.env.diag.find("info_stream").is_none(),
            "a stop ends the loop without an unavailable event"
        );
        assert!(bench.env.diag.find("monitor_failed").is_none());
    });
}

#[test]
fn a_failed_info_read_is_logged_and_the_monitor_publishes_again() {
    run(async {
        let mut bench = Bench::new().with(json!({}));
        let machine = bench.machine.clone();
        let failing = Arc::new(AtomicBool::new(false));
        let fail = failing.clone();
        let programs = Programs::fake(move |argv| {
            if argv.get(1).is_some_and(|arg| arg.as_str() == "--info")
                && fail.load(Ordering::SeqCst)
            {
                return Err(Error::new("ModeConflict", "another program is reading"));
            }
            machine.run(argv)
        });
        bench.env.programs = programs.clone();
        bench.op.env.programs = programs;
        let bench = bench.started().await;
        bench.after(1.0).await;
        bench.call("set_panel_active", json!([true])).await;
        failing.store(true, Ordering::SeqCst);
        bench.after(4.5).await;
        let warning = bench.event("info_stream");
        assert_eq!(warning["level"], "warning");
        assert_eq!(warning["context"]["status"], "unavailable");
        assert_eq!(warning["error"]["type"], "ModeConflict");
        assert!(bench.env.diag.find("monitor_failed").is_none());
        let published = bench.sent("tdp_info").len();
        failing.store(false, Ordering::SeqCst);
        bench.after(4.0).await;
        assert!(
            bench.sent("tdp_info").len() > published,
            "the monitor publishes again after a transient failure"
        );
        bench.unload().await;
    });
}

#[test]
fn a_cancelled_download_is_a_cancelled_job_not_a_helper_error() {
    run(async {
        let bench = Bench::new().without_helper();
        bench.state().archive = Archive::Endless;
        let cancel = Cancel::new();
        let stop = async {
            tokio::time::sleep(Duration::from_millis(150)).await;
            cancel.cancel();
        };
        let (result, ()) = tokio::join!(
            super::super::fetch(&bench.op, &bench.tdp.control, &bench.tdp.fetching, &cancel),
            stop
        );
        let error = result.unwrap_err();
        assert!(error.is_refusal(), "{error:?}");
        assert_eq!(error.message(), super::super::helper::CANCELLED);
        let event = bench.event("helper_job");
        assert_eq!(event["context"]["outcome"], "cancelled");
        assert_eq!(event["context"]["reason"], "module_shutdown");
        assert!(bench.env.diag.find("helper_ready").is_none());
        assert_eq!(bench.tdp.control.inner().helper_error, "");
        assert_eq!(bench.state().downloads, 1);
    });
}

#[test]
fn a_stop_while_fetching_is_a_cancelled_job_not_a_helper_error() {
    run(async {
        let bench = Bench::new();
        bench.stop.request();
        let cancel = Cancel::new();
        let result =
            super::super::fetch(&bench.op, &bench.tdp.control, &bench.tdp.fetching, &cancel).await;
        let error = result.unwrap_err();
        assert!(error.is_refusal(), "{error:?}");
        assert_eq!(error.message(), super::super::helper::CANCELLED);
        let event = bench.event("helper_job");
        assert_eq!(event["context"]["outcome"], "cancelled");
        assert_eq!(event["context"]["reason"], "module_shutdown");
        assert!(bench.env.diag.find("helper_ready").is_none());
        assert_eq!(bench.tdp.control.inner().helper_error, "");
    });
}

#[test]
fn the_wait_between_fetch_tries_grows_to_fifteen_minutes() {
    run(async {
        let bench = Bench::new()
            .without_helper()
            .with(json!({}))
            .started()
            .await;
        bench.after(200.0).await;
        assert_eq!(bench.state().downloads, 3, "the third wait is five minutes");
        bench.unload().await;
    });
    run(async {
        let bench = Bench::new()
            .without_helper()
            .with(json!({}))
            .started()
            .await;
        bench.after(500.0).await;
        assert_eq!(
            bench.state().downloads,
            4,
            "the fourth wait is fifteen minutes"
        );
        bench.unload().await;
    });
}

#[test]
fn reporting_a_game_applies_it_only_once_ready_and_only_when_it_changes() {
    run(async {
        let bench = Bench::new().with(json!({"7": game(json!(true), json!("204"))}));
        assert_eq!(
            bench.call("set_active_app", json!(["7"])).await,
            json!({"ok": true})
        );
        assert_eq!(bench.wrote(), [""; 0], "before the start it writes nothing");
        assert_eq!(bench.state().asked, 0);
    });
    run(async {
        let bench = Bench::new()
            .with(json!({"7": game(json!(true), json!("204"))}))
            .ready()
            .await;
        bench.wrote();
        assert_eq!(
            bench.call("set_active_app", json!(["7"])).await,
            json!({"ok": true})
        );
        assert_eq!(bench.limits(), ["15/18/25"]);
        assert_eq!(bench.cpu(), "1 204");
        let (asked, infos, writes) = {
            let state = bench.state();
            (state.asked, state.infos, bench.tdp.control.inner().writes)
        };
        bench.wrote();
        assert_eq!(
            bench.call("set_active_app", json!(["7"])).await,
            json!({"ok": true})
        );
        assert_eq!(bench.state().asked, asked, "no pass on a heartbeat");
        assert_eq!(bench.state().infos, infos, "no read on a heartbeat");
        assert_eq!(bench.tdp.control.inner().writes, writes);
        assert_eq!(bench.wrote(), [""; 0]);
    });
}
