// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Every call of the panel: its name, arguments and defaults, as `main.py` of 1.5.0 had them (42 calls). A call whose
//! module is not ported yet refuses with `NOT_PORTED`; porting a module replaces its lines, never the list. tests/
//! compares this list with the panel's calls.

use std::future::Ready;

use dk::plugin::Plugin;
use dk::rpc::{Boundary, Methods};
use dk::{Error, Value, json};

/// What a call of a module not ported yet says.
pub const NOT_PORTED: &str = "This function is not available in this build yet.";

fn not_ported<const N: usize>() -> impl Fn([Value; N]) -> Ready<Result<Value, Error>> {
    |_| std::future::ready(Err(Error::refusal(NOT_PORTED)))
}

/// All calls.
pub fn register(plugin: Plugin, rpc: &Boundary) -> Plugin {
    plugin
        .rpc(rpc, "get_state", &[], &[], not_ported::<0>())
        .rpc(rpc, "is_ready", &[], &[], not_ported::<0>())
        .rpc(rpc, "get_settings", &[], &[], not_ported::<0>())
        .rpc(
            rpc,
            "get_cpu_power_controls",
            &[],
            &[("app_id", json!("")), ("ac_profile", json!(false))],
            not_ported::<2>(),
        )
        .rpc(
            rpc,
            "set_cpu_boost",
            &["enabled"],
            &[
                ("app_id", json!("")),
                ("ac_profile", json!(false)),
                ("expected_app_id", json!(null)),
                ("stored", json!(false)),
            ],
            not_ported::<5>(),
        )
        .rpc(
            rpc,
            "set_epp",
            &["value"],
            &[
                ("app_id", json!("")),
                ("ac_profile", json!(false)),
                ("expected_app_id", json!(null)),
                ("stored", json!(false)),
            ],
            not_ported::<5>(),
        )
        .rpc(rpc, "get_power_source", &[], &[], not_ported::<0>())
        .rpc(rpc, "retry_helper", &[], &[], not_ported::<0>())
        .rpc(
            rpc,
            "set_advanced_tdp_control",
            &["enabled"],
            &[],
            not_ported::<1>(),
        )
        .rpc(rpc, "get_game_profile", &["app_id"], &[], not_ported::<1>())
        .rpc(
            rpc,
            "set_game_ac_profile",
            &["app_id", "spl", "sppt", "fppt", "ac_separate"],
            &[("preset_name", json!("")), ("stored", json!(false))],
            not_ported::<7>(),
        )
        .rpc(
            rpc,
            "delete_game_profile",
            &["app_id"],
            &[],
            not_ported::<1>(),
        )
        .rpc(
            rpc,
            "set_game_profile_active",
            &["app_id", "active"],
            &[],
            not_ported::<2>(),
        )
        .rpc(
            rpc,
            "set_plugin_enabled",
            &["enabled"],
            &[],
            not_ported::<1>(),
        )
        .rpc(rpc, "get_caps", &[], &[], not_ported::<0>())
        .rpc(rpc, "set_panel_active", &["active"], &[], not_ported::<1>())
        .rpc(rpc, "reapply", &[], &[], not_ported::<0>())
        .rpc(rpc, "set_active_app", &["app_id"], &[], not_ported::<1>())
        .rpc(rpc, "get_tdp_info", &[], &[], not_ported::<0>())
        .rpc(
            rpc,
            "apply_tdp",
            &["spl", "sppt", "fppt"],
            &[
                ("app_id", json!("")),
                ("preset_name", json!("")),
                ("expected_app_id", json!(null)),
                ("stored", json!(false)),
            ],
            not_ported::<7>(),
        )
        .rpc(rpc, "fan_get_state", &[], &[], not_ported::<0>())
        .rpc(rpc, "fan_set_enabled", &["enabled"], &[], not_ported::<1>())
        .rpc(
            rpc,
            "fan_save_curve",
            &["scope", "curve", "expected_revision"],
            &[],
            not_ported::<3>(),
        )
        .rpc(
            rpc,
            "fan_save_assignment_mode",
            &["enabled", "expected_revision"],
            &[],
            not_ported::<2>(),
        )
        .rpc(rpc, "get_battery_status", &[], &[], not_ported::<0>())
        .rpc(rpc, "get_version", &[], &[], not_ported::<0>())
        .rpc(rpc, "check_for_updates", &[], &[], not_ported::<0>())
        .rpc(
            rpc,
            "perform_update",
            &["expected_version"],
            &[],
            not_ported::<1>(),
        )
        .rpc(rpc, "set_controller", &["raw"], &[], not_ported::<1>())
        .rpc(
            rpc,
            "set_controller_with_vibration_feedback",
            &["raw"],
            &[],
            not_ported::<1>(),
        )
        .rpc(
            rpc,
            "set_vibration_gain",
            &["percent"],
            &[],
            not_ported::<1>(),
        )
        .rpc(
            rpc,
            "test_vibration",
            &[],
            &[("duration_ms", json!(500))],
            not_ported::<1>(),
        )
        .rpc(
            rpc,
            "set_charge_bypass",
            &["enabled"],
            &[],
            not_ported::<1>(),
        )
        .rpc(rpc, "set_audio_fix", &["enabled"], &[], not_ported::<1>())
        .rpc(rpc, "reapply_audio_fix", &[], &[], not_ported::<0>())
        .rpc(rpc, "recalibrate_audio", &[], &[], not_ported::<0>())
        .rpc(rpc, "eject_modules", &["side"], &[], not_ported::<1>())
        .rpc(rpc, "reset_modules", &[], &[], not_ported::<0>())
        .rpc(
            rpc,
            "set_screen_fix",
            &["enabled"],
            &[("replace_existing", json!(false))],
            not_ported::<2>(),
        )
        .rpc(rpc, "restart_game_mode", &[], &[], not_ported::<0>())
        .rpc(rpc, "set_button_fix", &["enabled"], &[], not_ported::<1>())
        .rpc(rpc, "set_tm_guard", &["enabled"], &[], not_ported::<1>())
}
