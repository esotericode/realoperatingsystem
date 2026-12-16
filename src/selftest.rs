//! Which conclusions the interactive hardware check can draw from a
//! particular boot. A missing observation must never count as a pass.
use crate::rtc::{DateTime, days_in_month};
use core::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pass,
    Fail,
    Skip,
}

impl Status {
    pub fn checked(ok: bool) -> Self {
        if ok { Self::Pass } else { Self::Fail }
    }
}

/// The explicitly selected PIC diagnostic boots one CPU by design.
/// An automatic fallback in the normal shell needs investigation.
pub fn processors(
    enabled: Option<usize>,
    started: Option<usize>,
    online: usize,
    idle: usize,
    legacy: bool,
    apic: bool,
) -> Status {
    if legacy && !apic && online == 1 {
        return Status::Skip;
    }
    Status::checked(
        apic && enabled == Some(online)
            && started == Some(online)
            && online > 0
            && idle == online - 1,
    )
}

/// An APIC wait without a deadline should have no timer interrupts.
/// In the legacy shell we expect the PIT to continue ticking.
pub fn idle(halted: bool, local: u64, pit: u64, apic: bool) -> Status {
    if !halted {
        Status::Skip
    } else if apic {
        Status::checked(local == 0 && pit == 0)
    } else if local > 0 {
        Status::Fail
    } else {
        // One keystroke can arrive before the next periodic tick.
        Status::Skip
    }
}

/// Count whole seconds between two decoded RTC samples, including midnight.
/// The absolute date, epoch and time zone don't matter.
pub fn calendar_delta(first: DateTime, last: DateTime) -> Option<u64> {
    fn seconds(t: DateTime) -> u64 {
        let years = u64::from(t.year).saturating_sub(1);
        let days = years * 365 + years / 4 - years / 100
            + years / 400
            + (1..t.month)
                .map(|m| u64::from(days_in_month(t.year, m)))
                .sum::<u64>()
            + u64::from(t.day);
        days * 86400 + u64::from(t.hour) * 3600 + u64::from(t.minute) * 60 + u64::from(t.second)
    }
    seconds(last).checked_sub(seconds(first))
}

/// The RTC rounds each sample to a whole second. Bracket both reads
/// with uptime samples so slow port reads don't look like lost time.
pub fn compare_clocks(inner: Duration, outer: Duration, seconds: u64) -> Status {
    if inner < Duration::from_secs(1) && seconds < 2 {
        return Status::Skip;
    }
    Status::checked(
        inner.as_secs() <= seconds
            && u128::from(seconds) <= outer.as_nanos().div_ceil(1_000_000_000),
    )
}

#[derive(Default)]
pub struct Totals {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl Totals {
    pub fn record(&mut self, result: Status) {
        match result {
            Status::Pass => self.passed += 1,
            Status::Fail => self.failed += 1,
            Status::Skip => self.skipped += 1,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Status::*, *};
    #[test]
    fn distinguish_incomplete_startup_from_explicit_legacy_boot() {
        assert_eq!(processors(Some(4), Some(4), 4, 3, false, true), Pass);
        assert_eq!(processors(Some(4), Some(4), 2, 1, false, true), Fail);
        assert_eq!(processors(Some(4), Some(2), 2, 1, false, true), Fail);
        assert_eq!(processors(Some(4), Some(4), 4, 2, false, true), Fail);
        assert_eq!(processors(Some(4), Some(4), 1, 0, true, false), Skip);
        assert_eq!(processors(Some(1), Some(1), 1, 0, false, true), Pass);
        assert_eq!(processors(Some(1), Some(1), 1, 0, false, false), Fail);
        assert_eq!(processors(None, None, 1, 0, false, true), Fail);
    }

    #[test]
    fn only_a_halted_wait_without_ticks_proves_tickless_idle() {
        assert_eq!(idle(true, 0, 0, true), Pass);
        assert_eq!(idle(true, 1, 0, true), Fail);
        assert_eq!(idle(true, 0, 1, true), Fail);
        assert_eq!(idle(false, 0, 0, true), Skip);
        assert_eq!(idle(true, 0, 523, false), Skip);
        assert_eq!(idle(true, 1, 523, false), Fail);
    }

    #[test]
    fn clock_check_allows_whole_seconds_and_time_spent_reading_the_rtc() {
        let inside = Duration::from_millis(4900);
        let outside = Duration::from_millis(5010);
        assert_eq!(compare_clocks(inside, outside, 4), Pass);
        assert_eq!(compare_clocks(inside, outside, 6), Pass);
        assert_eq!(compare_clocks(inside, outside, 7), Fail);
        assert_eq!(compare_clocks(inside, outside, 0), Fail);
        assert_eq!(compare_clocks(Duration::ZERO, Duration::ZERO, 5), Fail);
        assert_eq!(compare_clocks(Duration::ZERO, Duration::ZERO, 0), Skip);
    }

    #[test]
    fn idle_across_midnight_and_clock_reversal() {
        let start = DateTime {
            year: 2024,
            month: 2,
            day: 29,
            hour: 23,
            minute: 59,
            second: 58,
        };
        let end = DateTime {
            month: 3,
            day: 1,
            hour: 0,
            minute: 0,
            second: 3,
            ..start
        };
        assert_eq!(calendar_delta(start, end), Some(5));
        assert_eq!(calendar_delta(end, start), None);
        let start = DateTime {
            month: 12,
            day: 31,
            ..start
        };
        let end = DateTime {
            year: 2025,
            month: 1,
            ..end
        };
        assert_eq!(calendar_delta(start, end), Some(5));
    }

    #[test]
    fn skipped_checks_and_later_success_never_hide_a_failure() {
        let mut totals = Totals::default();
        for s in [Pass, Fail, Skip, Pass] {
            totals.record(s);
        }
        assert_eq!((totals.passed, totals.failed, totals.skipped), (2, 1, 1));
    }
}
