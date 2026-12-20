// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md
//! AYANEO 3 Companion's backend. `main.rs` only registers the calls (`rpcs.rs`); the modules (`device.rs` so far) hold
//! the logic and take their paths from outside, so they are tested without Decky.

#[allow(dead_code)] // unused until the modules call it
mod device;
mod rpcs;

use dk::plugin::Plugin;
use dk::rpc::{Boundary, Ready};

fn plugin(ready: Ready) -> Plugin {
    let rpc = Boundary::new(Some(ready.clone()));
    rpcs::register(Plugin::new(), &rpc).on_main(move || async move {
        // the settings are read here once the modules exist; calls answer either way
        ready.set();
    })
}

fn main() {
    plugin(Ready::new()).run()
}

#[cfg(test)]
mod tests {
    use super::*;
    use dk::json;

    fn started() -> Plugin {
        let ready = Ready::new();
        ready.set();
        plugin(ready)
    }

    #[test]
    fn a_call_of_a_module_not_ported_yet_is_refused_with_a_text_for_the_user() {
        let answer = started().call("get_battery_status", vec![]).unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["error"], rpcs::NOT_PORTED);
    }

    #[test]
    fn the_defaults_of_1_5_0_are_filled_in_and_a_wrong_count_is_a_type_error() {
        let plugin = started();
        assert_eq!(
            plugin.call("get_cpu_power_controls", vec![]).unwrap()["error"],
            rpcs::NOT_PORTED
        );
        assert_eq!(
            plugin.call("test_vibration", vec![json!(300)]).unwrap()["error"],
            rpcs::NOT_PORTED
        );
        let wrong = plugin.call("set_epp", vec![]).unwrap();
        assert!(
            wrong["error"]
                .as_str()
                .unwrap()
                .contains("Unexpected error (TypeError)")
        );
    }
}
