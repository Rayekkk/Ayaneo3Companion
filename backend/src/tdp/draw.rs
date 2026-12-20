// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! The processor package's energy counter, for "drawing 12.3 W" in the panel.

use std::time::Duration;

use crate::core::Root;

/// A sample older than this (the panel was closed) says nothing about now: the counter may have wrapped more than once.
const MAX_AGE: Duration = Duration::from_secs(10);

/// The package's counter in microjoules, and where it starts again from 0 (blocking).
pub fn energy(root: &Root) -> Option<(u64, Option<u64>)> {
    let entries = std::fs::read_dir(root.path("sys/class/powercap")).ok()?;
    let names = entries.flatten().map(|entry| entry.file_name());
    let mut names: Vec<String> = names.filter_map(|name| name.into_string().ok()).collect();
    names.sort();
    let found = names.into_iter().find(|name| {
        let label = root.text(&format!("sys/class/powercap/{name}/name"));
        name.starts_with("intel-rapl:") && label.is_ok_and(|label| label.starts_with("package"))
    })?;
    let number = |leaf: &str| {
        let text = root.text(&format!("sys/class/powercap/{found}/{leaf}"));
        text.ok()?.parse().ok()
    };
    Some((number("energy_uj")?, number("max_energy_range_uj")))
}

/// Turns counter values into watts.
#[derive(Default)]
pub struct Rapl(Option<(u64, Duration)>);

impl Rapl {
    /// The average draw in watts since the sample before.
    pub fn sample(&mut self, energy: u64, wraps: Option<u64>, now: Duration) -> Option<f64> {
        let (before, at) = self.0.replace((energy, now))?;
        let time = now.checked_sub(at)?;
        if time.is_zero() || time > MAX_AGE {
            return None;
        }
        let used = match energy.checked_sub(before) {
            Some(used) => used,
            None => wraps?.checked_sub(before)?.checked_add(energy)?,
        };
        Some(used as f64 / 1e6 / time.as_secs_f64())
    }
}
