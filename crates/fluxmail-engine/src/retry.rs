//! How long an account waits before it tries a failed sync (or a failed
//! listener connection) again: exponential, jittered, never shorter than
//! what the server asked for.

use std::time::Duration;

use fluxmail_proto::AccountId;

use crate::{EngineOptions, Error};

/// The longest wait a server's own request is honored for. A server asking
/// for more would otherwise silence the account for good.
const LONGEST_REQUESTED_WAIT: Duration = Duration::from_secs(24 * 60 * 60);

/// The wait before the retry that follows the `failures`th failure in a row
/// (1 for the first): the base doubled per earlier failure up to the cap,
/// cut by up to half so accounts failing together do not retry together,
/// and at least `requested`, the wait the server asked for.
///
/// `seed` sets the cut: it makes the result differ between accounts and
/// moments but not between runs, so tests can tell what they get.
pub(crate) fn delay(
    options: &EngineOptions,
    failures: u32,
    requested: Option<Duration>,
    seed: u64,
) -> Duration {
    let doublings = failures.saturating_sub(1);
    let factor = 1_u32.checked_shl(doublings).unwrap_or(u32::MAX);
    let ceiling = options
        .retry_base
        .saturating_mul(factor)
        .min(options.retry_cap);
    let half = ceiling / 2;
    // `seed`'s top 32 bits as a fraction of one, in integer arithmetic.
    let cut = half.as_nanos().saturating_mul(u128::from(mix(seed) >> 32)) >> 32;
    let wait = ceiling.saturating_sub(Duration::from_nanos(u64::try_from(cut).unwrap_or(0)));
    wait.max(requested.map_or(Duration::ZERO, honored))
}

/// The part of the wait `asked` of a server that is kept to.
pub(crate) fn honored(asked: Duration) -> Duration {
    asked.min(LONGEST_REQUESTED_WAIT)
}

/// What a failed call asks the client to wait, when it is a server's answer.
pub(crate) fn requested_by(error: &Error) -> Option<Duration> {
    match error {
        Error::Remote(remote) => remote.retry_after,
        _ => None,
    }
}

/// The seed of one account's `failures`th failure at `now`.
pub(crate) fn seed(account: AccountId, failures: u32, now: i64) -> u64 {
    let mut seed = u64::from_ne_bytes(account.get().to_ne_bytes());
    seed = seed.rotate_left(21) ^ u64::from_ne_bytes(now.to_ne_bytes());
    seed.rotate_left(21) ^ u64::from(failures)
}

/// SplitMix64's finalizer: spreads the seed's bits.
fn mix(seed: u64) -> u64 {
    let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RemoteError;
    use crate::RemoteErrorKind;

    fn options() -> EngineOptions {
        EngineOptions {
            retry_base: Duration::from_secs(30),
            retry_cap: Duration::from_secs(30 * 60),
            ..EngineOptions::default()
        }
    }

    fn within(wait: Duration, ceiling: Duration) -> bool {
        wait <= ceiling && wait >= ceiling / 2
    }

    #[test]
    fn each_failure_in_a_row_doubles_the_wait_ceiling() {
        let options = options();
        for (failures, ceiling) in [(1, 30), (2, 60), (3, 120), (4, 240), (7, 1_800)] {
            for seed in 0..64 {
                let wait = delay(&options, failures, None, seed);
                assert!(
                    within(wait, Duration::from_secs(ceiling)),
                    "failure {failures} seed {seed}: {wait:?}"
                );
            }
        }
    }

    #[test]
    fn the_wait_stops_growing_at_the_cap() {
        let options = options();
        for failures in [8, 20, 40, 1_000, u32::MAX] {
            for seed in 0..64 {
                let wait = delay(&options, failures, None, seed);
                assert!(
                    within(wait, options.retry_cap),
                    "failure {failures} seed {seed}: {wait:?}"
                );
            }
        }
    }

    #[test]
    fn the_jitter_spreads_waits_without_leaving_the_range() {
        let options = options();
        let waits: std::collections::BTreeSet<_> =
            (0..64).map(|seed| delay(&options, 3, None, seed)).collect();
        assert!(waits.len() > 32, "waits barely differ: {waits:?}");
        assert_eq!(delay(&options, 3, None, 5), delay(&options, 3, None, 5));
    }

    #[test]
    fn a_server_request_is_a_floor_even_above_the_cap() {
        let options = options();
        let hour = Duration::from_secs(3_600);
        for seed in 0..16 {
            assert!(delay(&options, 1, Some(hour), seed) >= hour);
            assert!(delay(&options, 9, Some(hour), seed) >= hour);
        }
        let small = Duration::from_secs(1);
        assert!(within(
            delay(&options, 1, Some(small), 3),
            Duration::from_secs(30)
        ));
    }

    #[test]
    fn a_server_request_beyond_a_day_is_cut_to_a_day() {
        let year = Duration::from_secs(365 * 24 * 60 * 60);
        assert_eq!(
            delay(&options(), 1, Some(year), 0),
            Duration::from_secs(24 * 60 * 60)
        );
    }

    #[test]
    fn seeds_differ_by_account_failure_and_moment() {
        let a = AccountId::new(1);
        let b = AccountId::new(2);
        let base = seed(a, 1, 1_000);
        assert_ne!(base, seed(b, 1, 1_000));
        assert_ne!(base, seed(a, 2, 1_000));
        assert_ne!(base, seed(a, 1, 1_001));
    }

    #[test]
    fn only_a_servers_answer_carries_a_requested_wait() {
        let asked = RemoteError::new(RemoteErrorKind::Unreachable, "slow down")
            .with_retry_after(Duration::from_secs(7));
        assert_eq!(
            requested_by(&Error::Remote(asked)),
            Some(Duration::from_secs(7))
        );
        assert_eq!(requested_by(&Error::SyncStopped), None);
        let plain = RemoteError::new(RemoteErrorKind::Unreachable, "down");
        assert_eq!(requested_by(&Error::Remote(plain)), None);
    }
}
