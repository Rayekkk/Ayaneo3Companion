// SPDX-License-Identifier: GPL-3.0-or-later
// Additional terms under GPL section 7: see ADDITIONAL-TERMS.md

//! TM Guard's memory: when the controller may be switched back to custom mode and when it has to lose power first.
//!
//! Measured on the console: leaving TM mode with a command alone while the D-pad is held leaves an arrow latched in the
//! firmware's keyboard report, never to be released. Only a loss of power frees it; the controller comes back still in
//! TM mode and is then switched without that leftover. The order cannot be turned round: TM mode survives the loss of
//! power, a custom mode set by command does not. It costs six seconds, so a press without the D-pad gets the command
//! alone, once; an arrow held before or after it, or a command that did not work, gets the loss of power.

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
    /// Select custom mode by command.
    Switch,
    /// Three cycles did not help.
    GiveUp,
}

/// See the top of this file.
#[derive(Debug, Default)]
pub struct Guard {
    powered_at: Option<Duration>,
    cycles: u32,
    /// The command alone was tried since custom mode was last seen with no key held.
    tried: bool,
}

impl Guard {
    /// The controller is in TM mode; `arrow`: one is held on its keyboard.
    pub fn in_tm_mode(&self, now: Duration, arrow: bool) -> Step {
        match self.recent(now) || !arrow && !self.tried {
            true => Step::Switch,
            false => self.latched(),
        }
    }

    /// The command is about to be sent.
    pub fn switching(&mut self) {
        self.tried = true;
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
        self.tried = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_alone_is_tried_once_and_never_with_an_arrow_held() {
        let now = Duration::from_secs(100);
        let mut guard = Guard::default();
        assert_eq!(guard.in_tm_mode(now, true), Step::Cycle);
        assert_eq!(guard.in_tm_mode(now, false), Step::Switch);
        guard.switching();
        assert_eq!(guard.in_tm_mode(now, false), Step::Cycle, "it failed");
        guard.switched();
        assert_eq!(guard.in_tm_mode(now, false), Step::Cycle, "not settled");
        guard.settled();
        assert_eq!(guard.in_tm_mode(now, false), Step::Switch);
    }

    #[test]
    fn a_loss_of_power_counts_for_one_switch_soon_after_it() {
        let at = Duration::from_secs;
        let mut guard = Guard::default();
        guard.cycling();
        guard.powered(at(102));
        assert_eq!(guard.in_tm_mode(at(107), true), Step::Switch);
        assert_eq!(guard.in_tm_mode(at(132), true), Step::Cycle, "too late");
        guard.powered(at(140));
        guard.switched();
        assert_eq!(
            guard.in_tm_mode(at(141), true),
            Step::Cycle,
            "pressed again"
        );
    }

    #[test]
    fn three_cycles_that_did_not_help_are_the_last_until_it_settles() {
        let mut guard = Guard::default();
        for _ in 0..CYCLES {
            assert_eq!(guard.latched(), Step::Cycle);
            guard.cycling();
        }
        assert_eq!(guard.latched(), Step::GiveUp);
        assert_eq!(guard.in_tm_mode(Duration::from_secs(9), true), Step::GiveUp);
        guard.settled();
        assert_eq!(guard.latched(), Step::Cycle);
    }
}
