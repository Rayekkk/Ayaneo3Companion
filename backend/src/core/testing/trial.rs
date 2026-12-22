// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! A bug (a panic) at every place of a call, and a disk that fills up under it: what the user reads, what is left, and
//! whether the same call works when it is made again.

use std::sync::{Mutex, MutexGuard, PoisonError};

use dk::fs::fault;
use dk::{Error, Value, json};

use crate::core::Env;

#[derive(Default)]
enum Armed {
    #[default]
    Nothing,
    /// The work panics at the point after so many others.
    Panic(usize),
    /// The disk is full from the start of the thread after so many others.
    DiskFull(usize),
    /// It happened.
    Hit,
}

/// Part of [`crate::core::work::Shared`]: the trouble that waits for the work of this plugin.
#[derive(Default)]
pub struct Trial(Mutex<Armed>);

impl Trial {
    fn armed(&self) -> MutexGuard<'_, Armed> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `Op` passes here between the steps of its work.
    pub fn point(&self) {
        let mut armed = self.armed();
        match &mut *armed {
            Armed::Panic(0) => {
                *armed = Armed::Hit;
                drop(armed);
                panic!("on trial");
            }
            Armed::Panic(left) => *left -= 1,
            _ => {}
        }
    }

    /// A thread of `Op` begins.
    pub fn thread(&self) {
        fault::clear();
        let mut armed = self.armed();
        match &mut *armed {
            Armed::DiskFull(0) => {
                *armed = Armed::Hit;
                fault::fail_after_bytes(0, fault::ENOSPC);
            }
            Armed::DiskFull(left) => *left -= 1,
            _ => {}
        }
        drop(armed);
        self.point();
    }
}

/// After trouble at any point the settings in memory are as they are on disk, an error that is answered is one the user
/// may read, and the same call made again leaves what it leaves when nothing went wrong. `left`: the module's state and
/// its hardware.
///
/// Not tested: a call that swallows the trouble and answers Ok without having done its work; it is only made again. And
/// besides the reads no table has `reset_settings`, `reset_tdp_settings`, `check_for_updates`, `perform_update`,
/// `restart_game_mode`, `retry_helper`, `set_active_app` and `set_panel_active`.
pub async fn every_trouble<C>(
    name: &str,
    new: impl AsyncFn() -> C,
    env: impl Fn(&C) -> &Env,
    call: impl AsyncFn(&C) -> Result<Value, Error>,
    left: impl AsyncFn(&C) -> Value,
) {
    let saved = |console: &C| {
        let saved = env(console).saved.all().unwrap();
        let file = std::fs::read(env(console).settings.join("settings.json"));
        let file = file.map_or(json!({}), |data| serde_json::from_slice(&data).unwrap());
        assert_eq!(json!(saved), file, "{name}: memory and disk");
        file
    };
    let good = new().await;
    let answer = call(&good).await.unwrap();
    assert_ne!(answer["ok"], false, "{name}: {answer}");
    let want = (left(&good).await, saved(&good));
    for what in ["panic", "full disk"] {
        for step in 0.. {
            let at = format!("{name}, {what} at {step}");
            let console = new().await;
            let trial = &env(&console).shared.trial;
            *trial.armed() = match what {
                "panic" => Armed::Panic(step),
                _ => Armed::DiskFull(step),
            };
            let answer = dk::caught_async(call(&console)).await;
            let armed = std::mem::take(&mut *trial.armed());
            if !matches!(armed, Armed::Hit) {
                assert!(step > 0, "{at}: never");
                break;
            }
            if let Err(error) = answer {
                let told = error.is_refusal() || error.errno() == Some(fault::ENOSPC);
                let bug = what == "panic" && error.message() == dk::panicked().message();
                assert!(told || bug, "{at}: {error:?}");
                let text = crate::diag::shown(&error);
                assert!(!text.contains("file and line"), "{at}: {text}");
            }
            // the panel and the monitor look before the user tries again
            if (left(&console).await, saved(&console)) == want {
                continue; // it did without that step
            }
            let again = call(&console).await;
            let again = again.unwrap_or_else(|error| panic!("{at}, again: {error:?}"));
            assert_ne!(again["ok"], false, "{at}, again: {again}");
            let now = (left(&console).await, saved(&console));
            assert_eq!(now, want, "{at}, again");
        }
    }
}
