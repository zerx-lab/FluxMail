use std::time::{SystemTime, UNIX_EPOCH};

/// The engine's source of wall-clock time, so token expiry, outbox ages and
/// the like can be tested without waiting.
pub trait Clock: Send + Sync {
    /// Seconds since the Unix epoch, UTC.
    fn now(&self) -> i64;
}

/// The system's clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> i64 {
        unix_seconds()
    }
}

// A clock before the epoch is a broken machine; time then starts at zero.
#[expect(
    clippy::disallowed_methods,
    reason = "the system clock adapter is the one place the engine reads the real time"
)]
fn unix_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_secs()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::FakeClock;

    #[test]
    fn the_system_clock_is_past_2020() {
        assert!(SystemClock.now() > 1_577_836_800);
    }

    #[test]
    fn a_fake_clock_is_set_and_shared_by_its_clones() {
        let clock = FakeClock::at(100);
        let shared = clock.clone();
        assert_eq!(shared.now(), 100);
        clock.set(250);
        assert_eq!(shared.now(), 250);
    }
}
