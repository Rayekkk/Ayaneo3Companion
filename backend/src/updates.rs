// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The plugin's own updates, only when the user asks; the answers are the updater's own, flat, as in 1.5.0.

use std::path::Path;

use dk::args::bind;
use dk::rpc::fail;
use dk::update::{Channel, Config};
use dk::{Error, Map, Value};

use crate::core::{Env, not_implemented};
use crate::diag::{Diag, Key};

/// Checks and downloads of new versions.
pub struct Updates {
    updater: dk::update::Updates,
    /// Where a download goes is known.
    home: bool,
}

impl Updates {
    /// Nothing is asked of the network before the first call.
    pub fn new(env: &Env) -> Self {
        let home = env.account.as_ref().map(|a| a.home.as_path());
        let mut config = Config::new(
            "Rayekkk/Ayaneo3Companion",
            "Ayaneo3Companion",
            "AYANEO 3 Companion",
            &env.version,
            home.unwrap_or(Path::new("")),
        );
        config.package_name = Some("ayaneo3companion".into());
        config.flags = Some(vec!["root".into()]);
        config.uid = env.account.as_ref().map(|a| a.uid);
        let diag = env.diag.clone();
        Self {
            updater: dk::update::Updates::new(config)
                .on_event(move |name, fields| log(&diag, name, &fields)),
            home: home.is_some(),
        }
    }

    /// `check_for_updates(channel)` and `perform_update(expected_version, channel)`.
    pub async fn call(&self, rpc: &str, args: &[Value]) -> Result<Value, Error> {
        match rpc {
            "check_for_updates" => {
                let (channel,): (Channel,) = bind(args.to_vec(), &["channel"], &[])?;
                Ok(self.updater.check_in(channel, true).await)
            }
            "perform_update" if !self.home => Ok(fail(
                "The desktop user is unavailable; the file cannot be saved safely.",
                None,
            )),
            "perform_update" => {
                let (version, channel): (Value, Channel) =
                    bind(args.to_vec(), &["expected_version", "channel"], &[])?;
                let version = version.as_str().unwrap_or_default();
                Ok(self.updater.download_from(channel, version).await)
            }
            _ => Err(not_implemented(rpc)),
        }
    }

    /// The plugin stops: running requests end and nothing is saved afterwards.
    pub async fn close(&self) {
        self.updater.close();
    }
}

/// No path and no error text.
fn log(diag: &Diag, name: &str, fields: &Map<String, Value>) {
    let text = |key: &str| fields.get(key).and_then(Value::as_str);
    let outcome = text("outcome").unwrap_or_default();
    let failed = outcome == "failed";
    let action = match (name, failed) {
        ("check", false) => "release_check_finished",
        ("check", true) => "release_check_failed",
        (_, false) => "download_finished",
        (_, true) => "download_failed",
    };
    let event = diag
        .event("updates", action)
        .with(Key::Outcome, outcome)
        .with(
            Key::DurationMs,
            fields.get("duration_ms").and_then(Value::as_f64),
        )
        .with(Key::Version, text("latest").or_else(|| text("version")))
        .with(Key::Stage, text("stage"))
        .repeat();
    if failed { event.warning() } else { event }.log();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::testing::{Scratch, env, run};
    use dk::json;

    #[test]
    fn a_download_needs_the_desktop_user() {
        run(async {
            let mut env = env(&Scratch::new());
            env.account = None;
            let updates = Updates::new(&env);
            let answer = updates.call("perform_update", &[json!("2.0.1")]).await;
            assert_eq!(
                answer.unwrap()["error"],
                "The desktop user is unavailable; the file cannot be saved safely."
            );
        });
    }

    /// Nothing is asked of the network any more.
    #[test]
    fn after_a_stop_every_call_says_so() {
        run(async {
            let updates = Updates::new(&env(&Scratch::new()));
            updates.close().await;
            let check = updates.call("check_for_updates", &[json!("beta")]).await;
            assert_eq!(check.unwrap()["error"], dk::update::CANCELLED);
            let args = [json!("2.0.1"), json!("beta")];
            let download = updates.call("perform_update", &args).await;
            assert_eq!(download.unwrap()["error"], dk::update::CANCELLED);
        });
    }

    #[test]
    fn a_failed_check_is_a_warning_with_its_stage() {
        let env = env(&Scratch::new());
        let fields = json!({"duration_ms": 12.5, "outcome": "failed", "stage": "network"});
        log(&env.diag, "check", fields.as_object().unwrap());
        let record = env.diag.find("release_check_failed").unwrap();
        assert_eq!(record["level"], "warning");
        assert_eq!(record["context"]["stage"], "network");
        assert_eq!(record["context"]["duration_ms"], 12.5);
        let fields = json!({"duration_ms": 1.0, "outcome": "ok", "latest": "2.0.1"});
        log(&env.diag, "check", fields.as_object().unwrap());
        let record = env.diag.find("release_check_finished").unwrap();
        assert_eq!(record["context"]["version"], "2.0.1");
    }
}
