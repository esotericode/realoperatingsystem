//! Monotonic time from a cycle counter such as the TSC. An `Instant`
//! counts nanoseconds from a base reading, and durations are
//! `core::time::Duration`. Conversion is exact for any 64-bit count.
//!
//! Calibration compares firmware data with measurements against a
//! reference timer. Each measurement is an interval that must contain the
//! true rate, given how long each reading could have taken.
use core::{
    fmt,
    ops::Add,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

const NANOS: u64 = 1_000_000_000;
const FEMTOS: u128 = 1_000_000_000_000_000;

/// Sanity bounds for TSC data on the supported PC class. Neither is a
/// fallback frequency. Without a rate, the clock remains unavailable.
pub const MIN_HZ: u64 = 100_000_000;
pub const MAX_HZ: u64 = 10_000_000_000;

/// The loosest measurement RealOS accepts, in parts per million either
/// side. Half a 100 Hz wake interval over a 5 s device wait. This bounds
/// sampling uncertainty alone. See docs/DESIGN.md#clock.
pub const LOOSEST_PPM: u64 = 1000;

/// Nanoseconds since the clock's base reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Instant(u64);

impl Instant {
    pub const fn from_nanos(nanos: u64) -> Self {
        Self(nanos)
    }
    pub const fn nanos(self) -> u64 {
        self.0
    }
    /// Time since the base reading.
    pub const fn elapsed(self) -> Duration {
        Duration::from_nanos(self.0)
    }
    pub const fn saturating_since(self, earlier: Instant) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

/// A deadline past the end of time saturates, which means never.
impl Add<Duration> for Instant {
    type Output = Instant;
    fn add(self, d: Duration) -> Instant {
        let nanos = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        Instant(self.0.saturating_add(nanos))
    }
}

/// A plausible counter rate in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Rate(u64);

impl Rate {
    pub const fn new(hz: u64) -> Option<Rate> {
        if MIN_HZ <= hz && hz <= MAX_HZ {
            Some(Rate(hz))
        } else {
            None
        }
    }
    pub const fn hz(self) -> u64 {
        self.0
    }

    /// Nanoseconds in `cycles`, rounded down. Whole seconds and the
    /// remainder are converted separately, so no product overflows.
    /// Saturates after 584 years.
    pub const fn nanos(self, cycles: u64) -> u64 {
        let seconds = cycles / self.0;
        let rest = cycles % self.0;
        // rest < 10^10, so rest × 10^9 < 2^64.
        seconds
            .saturating_mul(NANOS)
            .saturating_add(rest * NANOS / self.0)
    }
}

/// Three significant decimals in GHz or MHz: `2.592 GHz`, `999.999 MHz`.
impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let (unit, scale) = if self.0 >= NANOS {
            ("GHz", NANOS)
        } else {
            ("MHz", 1_000_000)
        };
        let thousandths = self.0 / (scale / 1000);
        write!(f, "{}.{:03} {unit}", thousandths / 1000, thousandths % 1000)
    }
}

/// Counter readings converted against a base reading and a rate.
#[derive(Clone, Copy, Debug)]
pub struct Counter {
    pub base: u64,
    pub rate: Rate,
}

impl Counter {
    /// A reading from before the base gives zero.
    pub const fn instant(&self, raw: u64) -> Instant {
        Instant(self.rate.nanos(raw.saturating_sub(self.base)))
    }

    /// The first reading at or after the base whose instant is at least
    /// `deadline`, for a timer that compares raw counts, such as the TSC
    /// deadline. `u64::MAX` means the counter never gets there.
    pub fn reading_at(&self, deadline: Instant) -> u64 {
        // instant() is floor(c × 10^9 / hz) for c counts past the base,
        // so the first c that reaches n nanoseconds is ceil(n × hz / 10^9).
        // n × hz < 2^64 × 2^34, well inside u128.
        let counts = (u128::from(deadline.0) * u128::from(self.rate.0)).div_ceil(NANOS as u128);
        u64::try_from(counts)
            .ok()
            .and_then(|c| self.base.checked_add(c))
            .unwrap_or(u64::MAX)
    }
}

/// The latest instant handed out. A reading behind it, from a stale or
/// unsynchronized counter, returns the latest instead, so time never runs
/// backwards for any caller.
pub struct Monotonic(AtomicU64);

impl Monotonic {
    pub const fn new() -> Self {
        Self(AtomicU64::new(0))
    }
    pub fn observe(&self, t: Instant) -> Instant {
        // Every read-modify-write of one atomic is totally ordered.
        let latest = self.0.fetch_max(t.0, Ordering::Relaxed);
        Instant(latest.max(t.0))
    }
}

impl Default for Monotonic {
    fn default() -> Self {
        Self::new()
    }
}

/// Poll `done` until it holds or `now` reaches `deadline`. `done` runs
/// once more at the deadline, so a condition met in time still counts.
pub fn wait_until(
    mut now: impl FnMut() -> Instant,
    deadline: Instant,
    mut done: impl FnMut() -> bool,
) -> Result<bool, &'static str> {
    // An independently bounded run of identical readings protects early
    // device waits if a previously working TSC freezes. This is a liveness
    // check, never an estimate of time. Any progress resets the guard.
    let mut previous = Instant::default();
    let mut stalled = 0u16;
    loop {
        if done() {
            return Ok(true);
        }
        let current = now();
        if current >= deadline {
            return Ok(done());
        }
        if current <= previous {
            stalled = stalled.checked_add(1).ok_or("monotonic clock stopped")?;
        } else {
            previous = current;
            stalled = 0;
        }
        core::hint::spin_loop();
    }
}

/// Bracket a low-to-high transition. A fixed read limit is independent
/// of both the reference and the counter being calibrated. A high first
/// reading cannot establish that an edge occurred during this trial.
pub fn poll_edge(
    cycles: impl Fn() -> u64,
    high: impl Fn() -> bool,
    polls: u32,
) -> Option<(u64, u64)> {
    let mut last_low = None;
    for _ in 0..polls {
        let before = cycles();
        if high() {
            return Some((last_low?, cycles()));
        }
        last_low = Some(before);
    }
    None
}

/// A rate range in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interval {
    low: u64,
    high: u64,
}

impl Interval {
    /// The rates from `low` to `high` hertz, such as a stored measurement.
    pub const fn new(low: u64, high: u64) -> Option<Interval> {
        if low <= high {
            Some(Interval { low, high })
        } else {
            None
        }
    }
    pub const fn low(self) -> u64 {
        self.low
    }
    pub const fn high(self) -> u64 {
        self.high
    }
    pub const fn contains(self, hz: u64) -> bool {
        self.low <= hz && hz <= self.high
    }
    pub const fn midpoint(self) -> u64 {
        self.low + (self.high - self.low) / 2
    }
    /// Half the width, in parts per million of the midpoint, rounded up.
    pub fn uncertainty_ppm(self) -> u64 {
        let half = u128::from(self.high - self.low).div_ceil(2) * 1_000_000;
        let mid = u128::from(self.midpoint().max(1));
        u64::try_from(half.div_ceil(mid)).unwrap_or(u64::MAX)
    }
    /// The measured rate, if plausible and within LOOSEST_PPM.
    pub fn rate(self) -> Result<Rate, &'static str> {
        if self.uncertainty_ppm() > LOOSEST_PPM {
            return Err("measurement too uncertain");
        }
        Rate::new(self.midpoint()).ok_or("measured rate implausible")
    }
}

/// Reference time in femtoseconds per `per` reference ticks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Period {
    femtos: u128,
    per: u128,
}

impl Period {
    /// The 8254 runs at 14.31818 MHz / 12, which is 315/264 MHz
    /// (Intel 8254 datasheet; 14.31818 MHz is 315/22 MHz). One tick lasts
    /// 264/315 µs.
    pub const PIT: Period = Period {
        femtos: 264_000_000_000,
        per: 315,
    };

    /// A counter with a whole number of femtoseconds per tick, such as the
    /// HPET's COUNTER_CLK_PERIOD.
    pub const fn femtoseconds(fs: u64) -> Period {
        Period {
            femtos: fs as u128,
            per: 1,
        }
    }

    /// The length of `ticks` ticks, rounded down and up.
    const fn span(self, ticks: u128) -> (u128, u128) {
        let total = ticks * self.femtos;
        (total / self.per, total.div_ceil(self.per))
    }
}

/// One measurement: the counter advanced by `cycles.0` to `cycles.1`
/// while the reference measured `femtos.0` to `femtos.1` femtoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trial {
    pub cycles: (u64, u64),
    pub femtos: (u128, u128),
}

impl Trial {
    /// The rates consistent with this trial, rounded outward.
    pub fn interval(self) -> Option<Interval> {
        let ((c0, c1), (f0, f1)) = (self.cycles, self.femtos);
        if c0 > c1 || f0 > f1 || f0 == 0 {
            return None;
        }
        // c × 10^15 < 2^64 × 2^50, well inside u128.
        let low = u128::from(c0) * FEMTOS / f1;
        let high = (u128::from(c1) * FEMTOS).div_ceil(f0);
        Some(Interval {
            low: u64::try_from(low).ok()?,
            high: u64::try_from(high).unwrap_or(u64::MAX),
        })
    }
}

/// A reference counter value read between two cycle-counter readings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub before: u64,
    pub value: u64,
    pub after: u64,
}

/// A trial from two reads of a free-running reference counter that wraps
/// at `mask`. Each read truncates to a whole tick, so the time between
/// the reads lies within one tick of the difference.
pub fn between(start: Sample, end: Sample, period: Period, mask: u64) -> Option<Trial> {
    let ticks = u128::from(end.value.wrapping_sub(start.value) & mask);
    if ticks < 2 || start.before > start.after || end.before > end.after {
        return None;
    }
    let cycles = (
        end.before.checked_sub(start.after)?,
        end.after.checked_sub(start.before)?,
    );
    Some(Trial {
        cycles,
        femtos: (period.span(ticks - 1).0, period.span(ticks + 1).1),
    })
}

/// A trial from an 8254 mode 0 countdown of `count` ticks. The count was
/// written between the readings in `written`. Counting starts on the next
/// clock edge, at most one tick later, and the output rises after
/// count + 1 edges. The rise came after `risen.0` and before `risen.1`.
pub fn countdown(
    written: (u64, u64),
    risen: (u64, u64),
    count: u64,
    period: Period,
) -> Option<Trial> {
    if count == 0 || written.0 > written.1 || risen.0 > risen.1 {
        return None;
    }
    let cycles = (
        risen.0.checked_sub(written.1)?,
        risen.1.checked_sub(written.0)?,
    );
    let count = u128::from(count);
    Some(Trial {
        cycles,
        femtos: (period.span(count).0, period.span(count + 1).1),
    })
}

/// The rates every trial allows. Each interval contains the true rate
/// unless the counter changed speed or a reference misbehaved, so an
/// empty intersection means the measurement cannot be trusted.
fn combine(trials: impl IntoIterator<Item = Trial>) -> Result<Interval, &'static str> {
    let mut all: Option<Interval> = None;
    for t in trials {
        let i = t.interval().ok_or("invalid measurement")?;
        let next = match all {
            None => i,
            Some(a) => Interval {
                low: a.low.max(i.low),
                high: a.high.min(i.high),
            },
        };
        if next.low > next.high {
            return Err("measurements disagree");
        }
        all = Some(next);
    }
    all.ok_or("no measurements")
}

/// Require repeatable precision as well as agreement. One delayed sample
/// may be wider, but a single precise trial cannot validate itself.
pub fn agreed(
    trials: [Trial; 3],
    precise: impl Fn(Interval) -> bool,
) -> Result<Interval, &'static str> {
    let bounds = combine(trials)?;
    let precise = trials
        .into_iter()
        .filter_map(Trial::interval)
        .filter(|&i| precise(i))
        .count();
    if precise < 2 {
        return Err("insufficient repeatable measurements");
    }
    Ok(bounds)
}

/// The TSC rates three trials allow, if plausible and precise enough.
pub fn measure(trials: [Trial; 3]) -> Result<Interval, &'static str> {
    let bounds = agreed(trials, |i| i.rate().is_ok())?;
    bounds.rate()?;
    Ok(bounds)
}

/// How the clock rate was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The firmware rate lies inside the measured interval.
    Confirmed,
    /// Nothing measured it. The firmware rate is used unchecked.
    Unconfirmed,
    /// Measured. The firmware gave no usable rate.
    Measured,
    /// Measured. The firmware rate in hertz lies outside the interval.
    Contradicted(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    pub rate: Rate,
    pub source: Source,
}

/// Prefer the nominal rate within the observed range. Outside it, use
/// the repeatable reference measurement. Neither source proves accuracy
/// against wall time. Preserve any disagreement for diagnostics.
pub fn choose(firmware: Option<Rate>, measured: Option<Interval>) -> Option<Choice> {
    let measured = measured.and_then(|m| m.rate().ok().map(|r| (m, r)));
    let (rate, source) = match (firmware, measured) {
        (Some(f), Some((m, _))) if m.contains(f.hz()) => (f, Source::Confirmed),
        (Some(f), Some((_, r))) => (r, Source::Contradicted(f.hz())),
        (Some(f), None) => (f, Source::Unconfirmed),
        (None, Some((_, r))) => (r, Source::Measured),
        (None, None) => return None,
    };
    Some(Choice { rate, source })
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{cell::Cell, format, vec::Vec};

    const YEAR: u64 = 365 * 24 * 3600;

    #[test]
    fn conversion_is_exact_across_rates_and_years() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for hz in [
            MIN_HZ,
            400_000_000,
            2_188_800_000,
            2_600_000_000,
            3_193_999_123,
            MAX_HZ,
        ] {
            let rate = Rate::new(hz).unwrap();
            let reference = |c: u64| u128::from(c) * u128::from(NANOS) / u128::from(hz);
            for cycles in [0, 1, hz - 1, hz, hz + 1, 10 * YEAR * hz, 50 * YEAR * hz] {
                assert_eq!(
                    u128::from(rate.nanos(cycles)),
                    reference(cycles),
                    "{hz} {cycles}"
                );
            }
            for _ in 0..10_000 {
                let c = next() % (20 * YEAR * hz);
                assert_eq!(u128::from(rate.nanos(c)), reference(c), "{hz} {c}");
            }
            // Ten years of uptime stays exact; u64 nanoseconds last 584 years.
            assert_eq!(rate.nanos(10 * YEAR * hz), 10 * YEAR * NANOS);
        }
        // Past 584 years the result saturates instead of wrapping.
        assert_eq!(Rate::new(MIN_HZ).unwrap().nanos(u64::MAX), u64::MAX);
        assert_eq!(
            Rate::new(MAX_HZ).unwrap().nanos(u64::MAX),
            u64::MAX / MAX_HZ * NANOS + (u64::MAX % MAX_HZ) * NANOS / MAX_HZ
        );
    }

    #[test]
    fn rates_outside_the_plausible_range_are_rejected() {
        assert_eq!(Rate::new(0), None);
        assert_eq!(Rate::new(MIN_HZ - 1), None);
        assert_eq!(Rate::new(MAX_HZ + 1), None);
        assert_eq!(Rate::new(u64::MAX), None);
        assert_eq!(Rate::new(MIN_HZ).map(Rate::hz), Some(MIN_HZ));
        let shown = |hz| format!("{}", Rate::new(hz).unwrap());
        assert_eq!(shown(2_592_001_999), "2.592 GHz");
        assert_eq!(shown(MAX_HZ), "10.000 GHz");
        assert_eq!(shown(999_999_999), "999.999 MHz");
        assert_eq!(shown(MIN_HZ), "100.000 MHz");
    }

    #[test]
    fn instants_saturate_and_never_run_backwards() {
        let c = Counter {
            base: 1000,
            rate: Rate::new(1_000_000_000).unwrap(),
        };
        assert_eq!(c.instant(1000), Instant::from_nanos(0));
        assert_eq!(c.instant(2500), Instant::from_nanos(1500));
        // A stale reading from before the base.
        assert_eq!(c.instant(10), Instant::from_nanos(0));

        let m = Monotonic::new();
        let seen: Vec<u64> = [5, 9, 7, 9, 3, 12]
            .into_iter()
            .map(|n| m.observe(Instant::from_nanos(n)).nanos())
            .collect();
        assert_eq!(seen, [5, 9, 9, 9, 9, 12]);

        let t = Instant::from_nanos(u64::MAX - 5);
        assert_eq!((t + Duration::from_nanos(10)).nanos(), u64::MAX);
        assert_eq!((t + Duration::MAX).nanos(), u64::MAX);
        assert_eq!(Instant::from_nanos(3).saturating_since(t), Duration::ZERO);
        assert_eq!(
            Instant::from_nanos(1_500_000_000).elapsed(),
            Duration::from_millis(1500)
        );
    }

    #[test]
    fn deadline_readings_are_the_first_to_reach_the_instant() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for hz in [MIN_HZ, 1_000_000_000, 2_687_952_705, 3_193_999_123, MAX_HZ] {
            let rate = Rate::new(hz).unwrap();
            for base in [0, 1, 123_456_789_012, u64::MAX / 2] {
                let c = Counter { base, rate };
                let check = |n: u64| {
                    let deadline = Instant::from_nanos(n);
                    let raw = c.reading_at(deadline);
                    if raw == u64::MAX {
                        // The last reading, or a deadline past the range.
                        assert!(c.instant(u64::MAX - 1) < deadline, "{hz} {base} {n}");
                        return;
                    }
                    assert!(raw >= base);
                    assert!(c.instant(raw) >= deadline, "{hz} {base} {n} late");
                    if raw > base {
                        assert!(c.instant(raw - 1) < deadline, "{hz} {base} {n} early");
                    }
                };
                for n in [0, 1, 2, 999_999_999, NANOS, 10 * YEAR * NANOS, u64::MAX] {
                    check(n);
                }
                for _ in 0..5_000 {
                    check(next() % (20 * YEAR * NANOS));
                }
            }
        }
        // Zero is the base itself.
        let c = Counter {
            base: 77,
            rate: Rate::new(MIN_HZ).unwrap(),
        };
        assert_eq!(c.reading_at(Instant::default()), 77);
        // 1 ns at 100 MHz needs a whole count of 10 ns.
        assert_eq!(c.reading_at(Instant::from_nanos(1)), 78);
        assert_eq!(c.reading_at(Instant::from_nanos(10)), 78);
        assert_eq!(c.reading_at(Instant::from_nanos(11)), 79);
    }

    #[test]
    fn waits_end_at_the_deadline_or_when_done() {
        // A fake clock that advances 10 ns per reading.
        let fake = |t: &Cell<u64>| {
            t.set(t.get() + 10);
            Instant::from_nanos(t.get())
        };
        let t = Cell::new(0);
        assert!(!wait_until(|| fake(&t), Instant::from_nanos(100), || false).unwrap());
        assert!((100..=110).contains(&t.get()));

        let (t, polls) = (Cell::new(0), Cell::new(0));
        let done = || {
            polls.set(polls.get() + 1);
            polls.get() == 3
        };
        assert!(wait_until(|| fake(&t), Instant::from_nanos(1000), done).unwrap());
        assert_eq!(polls.get(), 3);

        // A condition that holds only on the final poll still counts.
        let t = Cell::new(0);
        assert!(wait_until(|| fake(&t), Instant::from_nanos(50), || t.get() >= 50).unwrap());
        // A deadline already past polls once more and gives up.
        let polls = Cell::new(0);
        let t = Cell::new(0);
        assert!(
            !wait_until(
                || fake(&t),
                Instant::from_nanos(0),
                || {
                    polls.set(polls.get() + 1);
                    false
                }
            )
            .unwrap()
        );
        assert_eq!(polls.get(), 2);
    }

    #[test]
    fn waits_diagnose_stopped_clocks_without_limiting_long_waits() {
        let deadline = Instant::from_nanos(100_000);
        assert_eq!(
            wait_until(Instant::default, deadline, || false),
            Err("monotonic clock stopped")
        );
        let mut time = 0;
        assert_eq!(
            wait_until(
                || {
                    time += 1;
                    Instant::from_nanos(time)
                },
                deadline,
                || false
            ),
            Ok(false)
        );
    }

    // A 2.6 GHz counter against a 24 MHz HPET (41.666667 ns) over 10 ms.
    const HPET: Period = Period::femtoseconds(41_666_667);

    fn hpet_trial(hz: u64, start: u64, ticks: u64, slop: u64) -> Trial {
        let at = |tick: u64| (u128::from(tick) * 41_666_667 * u128::from(hz) / FEMTOS) as u64;
        let read = |tick: u64| Sample {
            before: start + at(tick),
            value: tick,
            after: start + at(tick) + 2 * slop,
        };
        between(read(1000), read(1000 + ticks), HPET, u64::from(u32::MAX)).unwrap()
    }

    #[test]
    fn trials_bound_the_true_rate() {
        for hz in [MIN_HZ, 2_600_000_000, MAX_HZ] {
            for slop in [0, 50, 5000] {
                let i = hpet_trial(hz, 77, 240_000, slop).interval().unwrap();
                assert!(i.contains(hz), "{hz} {slop} {i:?}");
            }
        }
        // 10 ms on a 24 MHz HPET with a 2 µs read: about ±250 ppm.
        let i = hpet_trial(2_600_000_000, 0, 240_000, 2600)
            .interval()
            .unwrap();
        assert!(
            (200..300).contains(&i.uncertainty_ppm()),
            "{}",
            i.uncertainty_ppm()
        );
        assert_eq!(
            i.rate()
                .map(Rate::hz)
                .map(|h| h.abs_diff(2_600_000_000) < 100_000),
            Ok(true)
        );

        // The reference wraps at 32 bits.
        let start = Sample {
            before: 10,
            value: u64::from(u32::MAX) - 5,
            after: 20,
        };
        let end = Sample {
            before: 1_000_010,
            value: 994,
            after: 1_000_020,
        };
        let t = between(start, end, HPET, u64::from(u32::MAX)).unwrap();
        assert_eq!(t.cycles, (999_990, 1_000_010));
        assert_eq!(t.femtos.0, 999 * 41_666_667);

        // Rejected: too few ticks, a reading taken out of order, an end
        // before the start.
        let s = |before, value, after| Sample {
            before,
            value,
            after,
        };
        let m = u64::from(u32::MAX);
        assert_eq!(between(s(0, 5, 1), s(9, 6, 10), HPET, m), None);
        assert_eq!(between(s(2, 5, 1), s(9, 9, 10), HPET, m), None);
        assert_eq!(between(s(0, 5, 1), s(9, 9, 8), HPET, m), None);
        assert_eq!(between(s(50, 5, 60), s(9, 9, 10), HPET, m), None);
    }

    #[test]
    fn pit_countdowns_bound_the_true_rate() {
        // 11,932 ticks, about 10 ms, polled every 1 µs at 2.6 GHz.
        let hz = 2_600_000_000u64;
        let tick =
            |n: u64| (u128::from(n) * 264_000_000_000 / 315 * u128::from(hz) / FEMTOS) as u64;
        // One tick is about 2,179 cycles. Counting starts on the next
        // edge, `phase` cycles after the write, and the output rises
        // 11,932 ticks after that.
        for phase in [1, 1000, tick(1)] {
            let write = 5000;
            let rise = write + phase + tick(11_932);
            let t = countdown(
                (write - 40, write),
                (rise - 2600, rise + 40),
                11_932,
                Period::PIT,
            )
            .unwrap();
            let i = t.interval().unwrap();
            assert!(i.contains(hz), "{phase} {i:?}");
            assert!(i.uncertainty_ppm() < 400, "{}", i.uncertainty_ppm());
        }
        assert_eq!(countdown((5, 4), (10, 20), 100, Period::PIT), None);
        assert_eq!(countdown((5, 10), (8, 20), 100, Period::PIT), None);
        assert_eq!(countdown((5, 10), (20, 10), 100, Period::PIT), None);
        assert_eq!(countdown((5, 10), (20, 30), 0, Period::PIT), None);
        // One PIT tick lasts 838.095238 ns.
        assert_eq!(Period::PIT.span(1), (838_095_238, 838_095_239));
        assert_eq!(Period::PIT.span(315), (264_000_000_000, 264_000_000_000));
    }

    #[test]
    fn combining_keeps_only_rates_every_trial_allows() {
        let t = |low: u64, high: u64| Trial {
            cycles: (low, high),
            femtos: (FEMTOS, FEMTOS),
        };
        let both = combine([t(100, 200), t(150, 250), t(120, 180)]).unwrap();
        assert_eq!(
            both,
            Interval {
                low: 150,
                high: 180
            }
        );
        assert_eq!(
            combine([t(100, 200), t(201, 300)]),
            Err("measurements disagree")
        );
        assert_eq!(combine([]), Err("no measurements"));
        let bad = Trial {
            cycles: (5, 4),
            femtos: (1, 1),
        };
        assert_eq!(combine([t(1, 2), bad]), Err("invalid measurement"));
        assert_eq!(
            Trial {
                cycles: (1, 2),
                femtos: (0, 1)
            }
            .interval(),
            None
        );
        assert_eq!(
            Trial {
                cycles: (1, 2),
                femtos: (2, 1)
            }
            .interval(),
            None
        );
        // A noisy reading widens its own interval instead of excluding the truth.
        let hz = 2_600_000_000;
        let trials = [10, 30_000, 900].map(|slop| hpet_trial(hz, 0, 240_000, slop));
        let i = combine(trials).unwrap();
        assert!(i.contains(hz));
        assert_eq!(i, combine([trials[0]]).unwrap());
        assert_eq!(measure(trials), Ok(i));
        assert_eq!(
            measure([trials[0], trials[1], trials[1]]),
            Err("insufficient repeatable measurements")
        );
        // A counter that changed speed between trials is caught.
        let slower = hpet_trial(hz - hz / 100, 0, 240_000, 10);
        assert_eq!(combine([trials[0], slower]), Err("measurements disagree"));
    }

    #[test]
    fn uncertainty_and_plausibility_limit_measurements() {
        let i = |low, high| Interval { low, high };
        assert_eq!(i(2_599_000_000, 2_601_000_000).uncertainty_ppm(), 385);
        assert_eq!(i(5, 5).uncertainty_ppm(), 0);
        assert_eq!(i(0, 0).uncertainty_ppm(), 0);
        let loose = i(2_590_000_000, 2_610_000_000);
        assert_eq!(loose.rate(), Err("measurement too uncertain"));
        assert_eq!(
            i(MAX_HZ, MAX_HZ + 2000).rate(),
            Err("measured rate implausible")
        );
        assert_eq!(i(2_000, 2_000).rate(), Err("measured rate implausible"));
        assert_eq!(i(3, 1_000_003).midpoint(), 500_003);
        assert_eq!(i(u64::MAX - 1, u64::MAX).midpoint(), u64::MAX - 1);
    }

    #[test]
    fn choice_prefers_confirmed_firmware_and_trusts_contradicting_measurements() {
        let rate = |hz| Rate::new(hz).unwrap();
        let tight = Interval {
            low: 2_599_990_000,
            high: 2_600_010_000,
        };
        let loose = Interval {
            low: 2_500_000_000,
            high: 2_700_000_000,
        };
        let choice = |f, m| choose(f, m).unwrap();
        assert_eq!(
            choice(Some(rate(2_600_000_000)), Some(tight)),
            Choice {
                rate: rate(2_600_000_000),
                source: Source::Confirmed
            }
        );
        assert_eq!(
            choice(Some(rate(1_000_000_000)), Some(tight)),
            Choice {
                rate: rate(2_600_000_000),
                source: Source::Contradicted(1_000_000_000)
            }
        );
        // A measurement too loose to check the firmware counts as none.
        assert_eq!(
            choice(Some(rate(1_000_000_000)), Some(loose)),
            Choice {
                rate: rate(1_000_000_000),
                source: Source::Unconfirmed
            }
        );
        assert_eq!(
            choice(None, Some(tight)),
            Choice {
                rate: rate(2_600_000_000),
                source: Source::Measured
            }
        );
        assert_eq!(choose(None, Some(loose)), None);
        assert_eq!(choose(None, None), None);
    }

    #[test]
    fn a_stalled_reference_or_cycle_counter_cannot_trap_calibration() {
        let polls = Cell::new(0);
        let stuck = || {
            polls.set(polls.get() + 1);
            false
        };
        assert_eq!(poll_edge(|| 100, stuck, 5), None);
        assert_eq!(polls.get(), 5);
        // Already high, so there was no observable transition.
        assert_eq!(poll_edge(|| 200, || true, 5), None);
        let t = Cell::new(0);
        let read = || {
            t.set(t.get() + 1);
            t.get()
        };
        assert_eq!(poll_edge(read, || t.get() >= 3, 5), Some((2, 4)));
    }
}
