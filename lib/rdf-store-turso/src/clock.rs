// This is free and unencumbered software released into the public domain.

//! The hybrid logical clock that stamps a store's revisions.
//!
//! A timestamp is one integer: the milliseconds since the store's epoch in
//! its high bits, and a 16-bit counter in its low bits. A new timestamp is
//! the current time, or one more than the latest that the clock has given
//! or seen, whichever is greater. So timestamps never repeat and never go
//! back, whatever the wall clock does, and they stay close to it.

use core::{
    cmp,
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// The number of low bits of a timestamp that hold its counter.
const COUNTER_BITS: u32 = 16;

/// A store's hybrid logical clock, which stamps its revisions.
#[derive(Debug)]
pub(crate) struct Clock {
    /// The store's epoch.
    epoch: SystemTime,
    /// The latest timestamp that the clock has given or seen.
    latest: AtomicI64,
}

impl Clock {
    /// A clock that counts from an epoch, in seconds since the Unix epoch,
    /// and has given or seen timestamps up to `latest`.
    pub(crate) fn new(epoch: u64, latest: i64) -> Self {
        Self {
            epoch: UNIX_EPOCH + Duration::from_secs(epoch),
            latest: AtomicI64::new(latest),
        }
    }

    /// Gives a new timestamp.
    pub(crate) fn tick(&self) -> i64 {
        self.tick_at(SystemTime::now())
    }

    fn tick_at(&self, now: SystemTime) -> i64 {
        let now = self.timestamp_at(now);
        let mut latest = self.latest.load(Ordering::SeqCst);
        loop {
            // At the very end of time the clock stops.
            let next = cmp::max(now, latest.saturating_add(1));
            match self.latest.compare_exchange_weak(
                latest,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return next,
                Err(seen) => latest = seen,
            }
        }
    }

    /// The timestamp of a wall-clock time, with the counter at zero. A time
    /// before the epoch is taken for the epoch.
    fn timestamp_at(&self, time: SystemTime) -> i64 {
        let since = time.duration_since(self.epoch).unwrap_or(Duration::ZERO);
        let millis = i64::try_from(since.as_millis()).unwrap_or(i64::MAX);
        millis.saturating_mul(1 << COUNTER_BITS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPOCH: u64 = 1_767_225_600; // 2026-01-01T00:00:00Z

    fn time(millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(EPOCH) + Duration::from_millis(millis)
    }

    fn timestamp(millis: i64, counter: i64) -> i64 {
        (millis << COUNTER_BITS) | counter
    }

    #[test]
    fn ticks_with_the_wall_clock() {
        let clock = Clock::new(EPOCH, 0);
        assert_eq!(clock.tick_at(time(1_000)), timestamp(1_000, 0));
        assert_eq!(clock.tick_at(time(2_000)), timestamp(2_000, 0));
        // A time before the epoch is taken for the epoch.
        assert_eq!(clock.timestamp_at(UNIX_EPOCH), 0);
    }

    #[test]
    fn counts_within_a_millisecond_and_never_goes_back() {
        let clock = Clock::new(EPOCH, 0);
        assert_eq!(clock.tick_at(time(5_000)), timestamp(5_000, 0));
        assert_eq!(clock.tick_at(time(5_000)), timestamp(5_000, 1));
        assert_eq!(clock.tick_at(time(1_000)), timestamp(5_000, 2));
        // Once the wall clock is ahead again, the clock follows it.
        assert_eq!(clock.tick_at(time(6_000)), timestamp(6_000, 0));
    }

    #[test]
    fn stays_ahead_of_what_it_has_seen() {
        let clock = Clock::new(EPOCH, timestamp(9_000, 3));
        assert_eq!(clock.tick_at(time(1_000)), timestamp(9_000, 4));
        let clock = Clock::new(EPOCH, i64::MAX);
        assert_eq!(clock.tick_at(time(1_000)), i64::MAX);
    }
}
