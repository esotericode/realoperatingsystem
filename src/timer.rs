//! A countdown timer, such as the local APIC timer in one-shot mode,
//! measured against the calibrated clock and loaded from its deadlines.
//! See docs/DESIGN.md#wake-timer.
//!
//! The rate is an interval, as for the TSC. A wait is converted with the
//! interval's upper bound, so a timer whose true rate lies inside the
//! interval never expires before the deadline. It can be late by the
//! interval's relative width plus up to two counts.
use crate::clock::{self, Interval, LOOSEST_PPM, Rate, Sample, Trial};
use core::time::Duration;

const NANOS: u128 = 1_000_000_000;
const FEMTOS: u128 = 1_000_000_000_000_000;

/// A trial for a counter that counts down at an unknown rate. It was read
/// twice, each time between readings of a cycle counter running at
/// `clock`. If the reads differ by k counts, the counter's period fits
/// between k - 1 and k + 1 times into the time between the reads. A
/// final reading of zero may mean the countdown stopped early.
pub fn trial(start: Sample, end: Sample, clock: Rate) -> Option<Trial> {
    let counts = start.value.checked_sub(end.value)?;
    if counts < 2 || end.value == 0 || start.before > start.after || end.before > end.after {
        return None;
    }
    let shortest = end.before.checked_sub(start.after)?;
    let longest = end.after.checked_sub(start.before)?;
    // cycles × 10^15 < 2^64 × 2^50, well inside u128.
    let femtos = |cycles: u64| u128::from(cycles) * FEMTOS;
    let hz = u128::from(clock.hz());
    Some(Trial {
        cycles: (counts - 1, counts + 1),
        femtos: (femtos(shortest) / hz, femtos(longest).div_ceil(hz)),
    })
}

/// Agree on a rate from three trials, with the precision the TSC needs.
pub fn measure(trials: [Trial; 3]) -> Result<Countdown, &'static str> {
    let precise = |i: Interval| i.uncertainty_ppm() <= LOOSEST_PPM;
    let bounds = clock::agreed(trials, precise)?;
    // These only reject nonsense. Precision over a short window already
    // requires a rate of at least about 100 kHz.
    if bounds.low() == 0 || bounds.high() > clock::MAX_HZ {
        return Err("measured rate implausible");
    }
    Ok(Countdown(bounds))
}

/// The three most recent trials. A run of disturbed trials, such as an
/// interrupted read or the first pass through new code in an emulator,
/// leaves the window after three more.
#[derive(Clone, Copy, Debug, Default)]
pub struct Latest {
    trials: [Trial; 3],
    seen: usize,
}

impl Latest {
    /// Add a trial and measure the window once it is full.
    pub fn push(&mut self, trial: Trial) -> Result<Countdown, &'static str> {
        self.trials.rotate_left(1);
        self.trials[2] = trial;
        self.seen += 1;
        if self.seen < 3 {
            return Err("too few trials");
        }
        measure(self.trials)
    }
}

/// A countdown timer's rate in counts per second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Countdown(Interval);

impl Countdown {
    /// A timer whose true rate lies in `rate`, such as a stored measurement.
    pub const fn new(rate: Interval) -> Self {
        Countdown(rate)
    }
    pub fn rate(self) -> Interval {
        self.0
    }

    /// The count to load so the timer expires no earlier than `wait`
    /// from the load, if its true rate lies in the measured interval.
    /// The first count can end up to one period after the load, so one
    /// extra count covers it. A wait beyond the register's reach gets
    /// the largest count, expires early, and the caller arms again.
    pub fn counts(self, wait: Duration) -> u32 {
        // nanoseconds × rate < 2^64 × 2^34, well inside u128.
        let counts = (wait.as_nanos() * u128::from(self.0.high())).div_ceil(NANOS);
        u32::try_from(counts.saturating_add(1)).unwrap_or(u32::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TSC: u64 = 2_687_952_705;

    /// Read a counter at `hz`, loaded with u32::MAX at cycle zero, with
    /// the given read delays in TSC cycles. A count value is the floor
    /// of the remaining counts.
    fn sample(hz: u64, at: u64, delay: u64) -> Sample {
        let elapsed = u128::from(at + delay / 2) * u128::from(hz) / u128::from(TSC);
        Sample {
            before: at,
            value: u64::from(u32::MAX) - elapsed as u64,
            after: at + delay,
        }
    }

    fn rate() -> Rate {
        Rate::new(TSC).unwrap()
    }

    #[test]
    fn trials_bound_the_true_rate_of_a_countdown() {
        // QEMU's 1 GHz bus divided by 16, a 38.4 MHz crystal divided by
        // 16 and a 100 MHz bus divided by 16.
        for hz in [62_500_000, 2_400_000, 6_250_000] {
            for (start, delay) in [(1000, 40), (7, 0), (123_456, 5000)] {
                let window = TSC / 100;
                let t = trial(
                    sample(hz, start, delay),
                    sample(hz, start + window, delay),
                    rate(),
                )
                .unwrap();
                let i = t.interval().unwrap();
                assert!(i.contains(hz), "{hz} {i:?}");
                assert!(i.uncertainty_ppm() <= LOOSEST_PPM, "{hz} {i:?}");
            }
        }
        // A stopped counter, a counter that moved one count and readings
        // out of order are not trials.
        let s = sample(62_500_000, 100, 10);
        assert_eq!(trial(s, s, rate()), None);
        let mut moved = s;
        moved.value -= 1;
        moved.before += 1000;
        moved.after += 1000;
        assert_eq!(trial(s, moved, rate()), None);
        let later = sample(62_500_000, 10_000_000, 10);
        assert_eq!(trial(later, s, rate()), None);
        let stopped = Sample { value: 0, ..later };
        assert_eq!(trial(s, stopped, rate()), None);
        let backwards = Sample {
            before: later.after,
            after: later.before,
            ..later
        };
        assert_eq!(trial(s, backwards, rate()), None);
    }

    #[test]
    fn measurements_need_agreement_and_precision() {
        let hz = 62_500_000;
        let window = TSC / 100;
        let t = |start: u64, delay: u64| {
            trial(
                sample(hz, start, delay),
                sample(hz, start + window, delay),
                rate(),
            )
            .unwrap()
        };
        let good = measure([t(0, 50), t(window * 2, 50), t(window * 4, 80)]).unwrap();
        assert!(good.rate().contains(hz));
        // One delayed trial is wider but still agrees.
        assert!(measure([t(0, 50), t(window * 2, TSC / 200), t(window * 4, 80)]).is_ok());
        // Two delayed trials leave only one precise one.
        assert_eq!(
            measure([t(0, 50), t(window * 2, TSC / 200), t(window * 4, TSC / 200)]),
            Err("insufficient repeatable measurements")
        );
        // A counter that changed speed between trials.
        let fast = trial(sample(hz * 2, 0, 50), sample(hz * 2, window, 50), rate()).unwrap();
        assert_eq!(
            measure([t(0, 50), fast, t(window * 4, 80)]),
            Err("measurements disagree")
        );
    }

    #[test]
    fn the_latest_window_outlives_disturbed_trials() {
        let hz = 62_500_000;
        let window = TSC / 100;
        let t = |n: u64, delay: u64| {
            trial(
                sample(hz, n * window * 2, delay),
                sample(hz, n * window * 2 + window, delay),
                rate(),
            )
            .unwrap()
        };
        let mut latest = Latest::default();
        assert_eq!(latest.push(t(0, 50)), Err("too few trials"));
        assert_eq!(latest.push(t(1, TSC / 200)), Err("too few trials"));
        // Two of three disturbed.
        assert!(latest.push(t(2, TSC / 200)).is_err());
        assert!(latest.push(t(3, 50)).is_err());
        // The second disturbed trial is now the oldest, and one may be wide.
        let measured = latest.push(t(4, 60)).unwrap();
        assert!(measured.rate().contains(hz));
        assert!(measured.rate().uncertainty_ppm() <= LOOSEST_PPM);
    }

    #[test]
    fn counts_never_expire_early_and_stay_in_the_register() {
        let hz = 62_500_000;
        let window = TSC / 100;
        let t = |start: u64| {
            trial(
                sample(hz, start, 60),
                sample(hz, start + window, 60),
                rate(),
            )
            .unwrap()
        };
        let timer = measure([t(0), t(window * 2), t(window * 4)]).unwrap();
        let (low, high) = (timer.rate().low(), timer.rate().high());
        for wait in [0, 1, 15, 16, 999, 20_000_000, 1_000_000_000, 60_000_000_000] {
            let wait = Duration::from_nanos(wait);
            let counts = u128::from(timer.counts(wait));
            for true_hz in [low, hz, high] {
                // The first count may end immediately after the load.
                let earliest = (counts - 1) * NANOS / u128::from(true_hz);
                assert!(earliest >= wait.as_nanos(), "{wait:?} {true_hz}");
            }
            // At most two counts late at the slowest allowed rate, plus
            // the relative width of the interval.
            let latest = counts * NANOS / u128::from(low);
            let allowed = wait.as_nanos() * u128::from(high) / u128::from(low)
                + 2 * NANOS / u128::from(low)
                + 1;
            assert!(latest <= allowed, "{wait:?} {latest} {allowed}");
        }
        // A zero wait still needs a nonzero count, and long waits saturate.
        assert_eq!(timer.counts(Duration::ZERO), 1);
        assert_eq!(timer.counts(Duration::from_secs(3600)), u32::MAX);
        assert_eq!(timer.counts(Duration::MAX), u32::MAX);
    }
}
