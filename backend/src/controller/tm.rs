// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! TM Guard's memory: when the controller may be switched back to custom mode and when it has to lose power first.
//!
//! Measured on the console: leaving TM mode with a command alone can leave a key latched in the firmware's keyboard
//! report (an arrow that is never released). Only a loss of power frees it; the controller comes back still in TM mode
//! and is then switched without that leftover. The order cannot be turned round: TM mode survives the loss of power, a
//! custom mode set by command does not.

use std::time::Duration;

/// A power cycle counts for a switch this long.
const WINDOW: Duration = Duration::from_secs(30);
/// A firmware that will not leave TM mode must not lose power for ever.
pub const CYCLES: u32 = 3;

/// What TM mode (or a latched arrow) calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Cut the power.
    Cycle,
    /// It just lost power: select custom mode.
    Switch,
    /// Three cycles did not help.
    GiveUp,
}

/// See the top of this file.
#[derive(Debug, Default)]
pub struct Guard {
    powered_at: Option<Duration>,
    cycles: u32,
}

impl Guard {
    /// The controller is in TM mode.
    pub fn in_tm_mode(&self, now: Duration) -> Step {
        match self.recent(now) {
            true => Step::Switch,
            false => self.latched(),
        }
    }

    /// It is in custom mode with an arrow held.
    pub fn latched(&self) -> Step {
        match self.cycles < CYCLES {
            true => Step::Cycle,
            false => Step::GiveUp,
        }
    }

    /// Its power is cut on purpose.
    pub fn cycling(&mut self) {
        self.cycles += 1;
    }

    /// It got power after it had none.
    pub fn powered(&mut self, now: Duration) {
        self.powered_at = Some(now);
    }

    /// Whether it is still coming back from that.
    pub fn recent(&self, now: Duration) -> bool {
        let window = |at: Duration| now.saturating_sub(at) < WINDOW;
        self.powered_at.is_some_and(window)
    }

    /// Custom mode is confirmed: the next TM press gets a power cycle of its own.
    pub fn switched(&mut self) {
        self.powered_at = None;
    }

    /// Custom mode with no key held: the next TM press has all its tries.
    pub fn settled(&mut self) {
        self.cycles = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_switch_needs_a_power_cycle_of_its_own() {
        let at = Duration::from_secs;
        let mut guard = Guard::default();
        assert_eq!(guard.in_tm_mode(at(100)), Step::Cycle);
        guard.cycling();
        guard.powered(at(102));
        assert_eq!(guard.in_tm_mode(at(107)), Step::Switch);
        assert_eq!(guard.in_tm_mode(at(132)), Step::Cycle, "too late");
        guard.powered(at(140));
        guard.switched();
        assert_eq!(guard.in_tm_mode(at(141)), Step::Cycle, "pressed again");
    }

    #[test]
    fn three_cycles_that_did_not_help_are_the_last_until_it_settles() {
        let mut guard = Guard::default();
        for _ in 0..CYCLES {
            assert_eq!(guard.latched(), Step::Cycle);
            guard.cycling();
        }
        assert_eq!(guard.latched(), Step::GiveUp);
        assert_eq!(guard.in_tm_mode(Duration::from_secs(9)), Step::GiveUp);
        guard.settled();
        assert_eq!(guard.latched(), Step::Cycle);
    }
}
