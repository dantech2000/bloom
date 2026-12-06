// SPDX-License-Identifier: AGPL-3.0-or-later
//! The sleep timer of the player: playback pauses after a time the user
//! chose, or the player closes at the end of the item that plays instead
//! of starting the next one. The timer is of the player, not of an item:
//! thirty minutes run on over the episodes of a queue. The app asks
//! `due` when its own clock says the time is up, and `ends_with_item` at
//! the end of a file; this module holds the rule and reads no clock.

use std::time::{Duration, Instant};

/// The minutes the menus offer.
pub const MINUTES: [u32; 5] = [15, 30, 45, 60, 90];

/// What the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Off,
    /// Pause after this many minutes.
    Minutes(u32),
    /// Close the player at the end of the item that plays.
    EndOfItem,
}

/// The timer of one player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timer {
    until: Option<Instant>,
    minutes: u32,
    end_of_item: bool,
}

impl Timer {
    /// Takes a choice; a timer that ran is replaced.
    pub fn set(&mut self, choice: Choice, now: Instant) {
        *self = Self::default();
        match choice {
            Choice::Off => {}
            Choice::Minutes(minutes) => {
                self.until = Some(now + Duration::from_secs(u64::from(minutes) * 60));
                self.minutes = minutes;
            }
            Choice::EndOfItem => self.end_of_item = true,
        }
    }

    /// A timer of any length (a test's few seconds). It shows as no
    /// choice of the menu.
    pub fn set_after(&mut self, wait: Duration, now: Instant) {
        *self = Self { until: Some(now + wait), ..Self::default() };
    }

    /// The choice that runs, for the menu.
    pub fn choice(&self) -> Choice {
        match (self.end_of_item, self.until) {
            (true, _) => Choice::EndOfItem,
            (false, Some(_)) => Choice::Minutes(self.minutes),
            (false, None) => Choice::Off,
        }
    }

    /// How long until the pause; none without a timed choice.
    pub fn remaining(&self, now: Instant) -> Option<Duration> {
        self.until.map(|until| until.saturating_duration_since(now))
    }

    /// True once, when the time is up: the caller pauses. The timer is
    /// off after it.
    pub fn due(&mut self, now: Instant) -> bool {
        let due = self.until.is_some_and(|until| now >= until);
        if due {
            *self = Self::default();
        }
        due
    }

    /// The end of a file: true once, when the player must close instead
    /// of starting the next item. The timer is off after it.
    pub fn ends_with_item(&mut self) -> bool {
        std::mem::take(&mut self.end_of_item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timed_choice_is_due_once_when_its_minutes_are_over() {
        let start = Instant::now();
        let mut timer = Timer::default();
        timer.set(Choice::Minutes(30), start);
        assert_eq!(timer.choice(), Choice::Minutes(30));
        assert_eq!(timer.remaining(start + Duration::from_secs(600)), Some(Duration::from_secs(1200)));
        assert!(!timer.due(start + Duration::from_secs(1799)));
        assert!(!timer.ends_with_item(), "a timed choice does not close the player at the end of an item");
        assert!(timer.due(start + Duration::from_secs(1800)));
        assert_eq!(timer.choice(), Choice::Off);
        assert!(!timer.due(start + Duration::from_secs(4000)), "the timer fired twice");
    }

    #[test]
    fn the_end_of_the_item_closes_the_player_once() {
        let mut timer = Timer::default();
        timer.set(Choice::EndOfItem, Instant::now());
        assert_eq!(timer.choice(), Choice::EndOfItem);
        assert_eq!(timer.remaining(Instant::now()), None);
        assert!(!timer.due(Instant::now() + Duration::from_secs(100_000)));
        assert!(timer.ends_with_item());
        assert!(!timer.ends_with_item(), "the next item was stopped too");
    }

    #[test]
    fn a_new_choice_replaces_the_one_that_ran() {
        let start = Instant::now();
        let mut timer = Timer::default();
        timer.set(Choice::EndOfItem, start);
        timer.set(Choice::Minutes(15), start);
        assert!(!timer.ends_with_item());
        timer.set(Choice::Off, start);
        assert_eq!(timer.choice(), Choice::Off);
        assert!(!timer.due(start + Duration::from_secs(100_000)));
        timer.set_after(Duration::from_secs(3), start);
        assert!(timer.due(start + Duration::from_secs(3)));
    }
}
