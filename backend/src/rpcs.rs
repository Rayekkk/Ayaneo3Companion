// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! Every call of the panel: its name, arguments and defaults as 1.5.0 had them, the module it belongs to and whether it
//! waits for that module's changes. `tests/` compares the list with the panel's calls.

use std::pin::Pin;
use std::rc::Rc;

use dk::plugin::Plugin;
use dk::rpc::Boundary;
use dk::{Error, Value, json};

use crate::core::Name::{self, Audio, Controller, Display, Fan, Power, Tdp};
use crate::core::life::Core;

/// Who answers a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    /// The core: the state, the version, updates.
    Plugin,
    /// A module.
    Module(Name),
}

/// How a call runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runs {
    /// A change: one after another in its module, refused while the module does not run.
    InTurn,
    /// A read or a hint the panel repeats: at once, beside the module's changes and its start, and on any console (the
    /// module says what it knows). Logged only when its health changes.
    Beside,
}

use Runs::{Beside, InTurn};

type Answer = Pin<Box<dyn Future<Output = Result<Value, String>>>>;
type Handler = Rc<dyn Fn(Vec<Value>) -> Answer>;

/// The calls.
pub struct Table {
    core: Rc<Core>,
    owner: Owner,
    calls: Vec<(&'static str, Owner, Runs, Handler)>,
}

/// All of them.
#[rustfmt::skip] // a call a line
pub fn table(core: &Rc<Core>) -> Table {
    let rpc = Boundary::new(None); // the core waits for startup itself
    let app = || [("app_id", json!("")), ("ac_profile", json!(false))];
    let [app_id, ac_profile] = app();
    let scope = [app_id, ac_profile, ("expected_app_id", json!(null)), ("stored", json!(false))];
    let table = Table { core: core.clone(), owner: Owner::Plugin, calls: vec![] };
    table
        .rpc(&rpc, "get_state", &[], &[], Beside)
        .rpc(&rpc, "get_version", &[], &[], Beside)
        .rpc(&rpc, "reset_settings", &[], &[], InTurn)
        .rpc(&rpc, "reset_tdp_settings", &[], &[], InTurn)
        .rpc(&rpc, "check_for_updates", &[], &[], InTurn)
        .rpc(&rpc, "perform_update", &["expected_version"], &[], InTurn)
        .of(Power)
        .rpc(&rpc, "get_battery_status", &[], &[], Beside)
        .rpc(&rpc, "set_charge_bypass", &["enabled"], &[], InTurn)
        .of(Controller)
        .rpc(&rpc, "set_controller", &["raw"], &[], InTurn)
        .rpc(&rpc, "set_controller_with_vibration_feedback", &["raw"], &[], InTurn)
        .rpc(&rpc, "set_vibration_gain", &["percent"], &[], InTurn)
        .rpc(&rpc, "test_vibration", &[], &[("duration_ms", json!(500))], InTurn)
        .rpc(&rpc, "eject_modules", &["side"], &[], InTurn)
        .rpc(&rpc, "reset_modules", &[], &[], InTurn)
        .rpc(&rpc, "set_button_fix", &["enabled"], &[], InTurn)
        .rpc(&rpc, "set_tm_guard", &["enabled"], &[], InTurn)
        .of(Audio)
        .rpc(&rpc, "set_audio_fix", &["enabled"], &[], InTurn)
        .rpc(&rpc, "reapply_audio_fix", &[], &[], InTurn)
        .rpc(&rpc, "recalibrate_audio", &[], &[], InTurn)
        .of(Display)
        .rpc(&rpc, "set_screen_fix", &["enabled"], &[("replace_existing", json!(false))], InTurn)
        .rpc(&rpc, "restart_game_mode", &[], &[], InTurn)
        .of(Tdp)
        .rpc(&rpc, "is_ready", &[], &[], Beside)
        .rpc(&rpc, "get_settings", &[], &[], Beside)
        .rpc(&rpc, "get_caps", &[], &[], Beside)
        .rpc(&rpc, "get_power_source", &[], &[], Beside)
        .rpc(&rpc, "get_tdp_info", &[], &[], Beside)
        .rpc(&rpc, "get_game_profile", &["app_id"], &[], Beside)
        .rpc(&rpc, "get_cpu_power_controls", &[], &[("app_id", json!("")), ("ac_profile", json!(false))], Beside)
        .rpc(&rpc, "set_panel_active", &["active"], &[], Beside)
        .rpc(&rpc, "set_active_app", &["app_id"], &[], Beside)
        .rpc(&rpc, "set_cpu_boost", &["enabled"], &[scope[0].clone(), scope[1].clone(), scope[2].clone(), scope[3].clone()], InTurn)
        .rpc(&rpc, "set_epp", &["value"], &[scope[0].clone(), scope[1].clone(), scope[2].clone(), scope[3].clone()], InTurn)
        .rpc(&rpc, "retry_helper", &[], &[], InTurn)
        .rpc(&rpc, "set_advanced_tdp_control", &["enabled"], &[], InTurn)
        .rpc(&rpc, "set_game_ac_profile", &["app_id", "spl", "sppt", "fppt", "ac_separate"], &[("preset_name", json!("")), ("stored", json!(false))], InTurn)
        .rpc(&rpc, "delete_game_profile", &["app_id"], &[], InTurn)
        .rpc(&rpc, "set_game_profile_active", &["app_id", "active"], &[], InTurn)
        .rpc(&rpc, "set_plugin_enabled", &["enabled"], &[], InTurn)
        .rpc(&rpc, "reapply", &[], &[], InTurn)
        .rpc(&rpc, "apply_tdp", &["spl", "sppt", "fppt"], &[("app_id", json!("")), ("preset_name", json!("")), ("expected_app_id", json!(null)), ("stored", json!(false))], InTurn)
        .of(Fan)
        .rpc(&rpc, "fan_get_state", &[], &[], Beside)
        .rpc(&rpc, "fan_set_enabled", &["enabled"], &[], InTurn)
        .rpc(&rpc, "fan_save_curve", &["scope", "curve", "expected_revision"], &[], InTurn)
        .rpc(&rpc, "fan_save_assignment_mode", &["enabled", "expected_revision"], &[], InTurn)
}

impl Table {
    /// The calls that follow belong to this module.
    fn of(mut self, module: Name) -> Self {
        self.owner = Owner::Module(module);
        self
    }

    fn rpc(
        mut self,
        boundary: &Boundary,
        name: &'static str,
        required: &[&str],
        optional: &[(&str, Value)],
        runs: Runs,
    ) -> Self {
        let (core, owner) = (self.core.clone(), self.owner);
        let handler = handler(boundary, name, required, optional, move |args| {
            let core = core.clone();
            Box::pin(async move { core.call(owner, runs, name, args).await })
        });
        self.calls.push((name, owner, runs, handler));
        self
    }

    /// The plugin with every call.
    pub fn register(&self, plugin: Plugin) -> Plugin {
        let calls = self.calls.iter();
        calls.fold(plugin, |plugin, (name, _, _, handler)| {
            let handler = handler.clone();
            plugin.method(name, move |args| handler(args))
        })
    }
}

/// dk binds a fixed number of arguments at compile time; here it is only known from the lists.
fn handler(
    boundary: &Boundary,
    name: &str,
    required: &[&str],
    optional: &[(&str, Value)],
    call: impl Fn(Vec<Value>) -> Pin<Box<dyn Future<Output = Result<Value, Error>>>> + 'static,
) -> Handler {
    macro_rules! bound {
        ($($count:literal)*) => {
            match required.len() + optional.len() {
                $($count => Rc::new(boundary.wrap::<$count, _, _>(
                    name, required, optional, move |args| call(args.to_vec()),
                )),)*
                more => unreachable!("{name}: {more} arguments"),
            }
        };
    }
    bound!(0 1 2 3 4 5 6 7)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{Fakes, run};

    #[test]
    fn every_call_is_in_the_list_once_with_its_owner() {
        let fakes = Fakes::new();
        let table = table(&fakes.core);
        assert_eq!(table.calls.len(), 44); // the 42 of 1.5.0 and two resets
        let mut names: Vec<_> = table.calls.iter().map(|(name, ..)| name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 44);
        for (name, owner, runs, _) in &table.calls {
            let reads = name.contains("get_") || *name == "is_ready";
            let hint = ["set_panel_active", "set_active_app"].contains(name);
            assert_eq!(*runs == Beside, reads || hint, "{name}");
            let fan = *owner == Owner::Module(Fan);
            assert_eq!(name.starts_with("fan_"), fan, "{name}");
        }
    }

    /// With more arguments than any call takes, each is refused before the core is asked.
    #[test]
    fn the_plugin_answers_every_call_of_the_table() {
        let fakes = Fakes::new();
        let table = table(&fakes.core);
        let plugin = table.register(Plugin::new());
        for (name, ..) in &table.calls {
            let answer = plugin.call(name, vec![json!(null); 9]).unwrap();
            assert_eq!(answer["ok"], json!(false), "{name}: {answer}");
        }
        assert!(plugin.call("nothing", vec![]).is_err());
    }

    #[test]
    fn missing_arguments_get_the_defaults_of_1_5_0() {
        run(async {
            let fakes = Fakes::new();
            fakes.core.start().await;
            let table = table(&fakes.core);
            let find = |name| table.calls.iter().find(|c| c.0 == name).unwrap().3.clone();
            fakes.did();
            for (name, args, expected) in [
                ("apply_tdp", 3, "tdp.apply_tdp [1,1,1,\"\",\"\",null,false]"),
                ("set_epp", 1, "tdp.set_epp [1,\"\",false,null,false]"),
                (
                    "set_cpu_boost",
                    2,
                    "tdp.set_cpu_boost [1,1,false,null,false]",
                ),
                (
                    "set_game_ac_profile",
                    5,
                    "tdp.set_game_ac_profile [1,1,1,1,1,\"\",false]",
                ),
                (
                    "get_cpu_power_controls",
                    0,
                    "tdp.get_cpu_power_controls [\"\",false]",
                ),
                ("test_vibration", 0, "controller.test_vibration [500]"),
                ("set_screen_fix", 1, "display.set_screen_fix [1,false]"),
            ] {
                let answer = find(name)(vec![json!(1); args]).await.unwrap();
                assert_eq!(answer["ok"], json!(true), "{name}");
                assert_eq!(fakes.did(), [expected]);
            }
            let answer = find("set_epp")(vec![]).await.unwrap();
            let error = "Unexpected error (TypeError). Details are in the Decky log.";
            assert_eq!(answer["error"], error);
        });
    }
}
