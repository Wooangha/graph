//! Random extra wait before a retry, so clients that lost the same backend don't all come back
//! at the same moment.

use std::time::Duration;

/// `wait` plus up to a quarter of it: `roll` (0 to 1) says how much.
pub fn with_jitter(wait: Duration, roll: f64) -> Duration {
    wait + wait.mul_f64(roll.clamp(0.0, 1.0) / 4.0)
}

/// A random number from 0 to 1 for [`with_jitter`]; always 0 in tests.
pub fn roll() -> f64 {
    use std::hash::{BuildHasher, Hasher};
    if cfg!(test) {
        return 0.0;
    }
    let bits = std::collections::hash_map::RandomState::new().build_hasher().finish();
    bits as f64 / u64::MAX as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jitter_only_adds_and_at_most_a_quarter() {
        let wait = Duration::from_secs(8);
        assert_eq!(with_jitter(wait, 0.0), wait);
        assert_eq!(with_jitter(wait, 0.5), Duration::from_secs(9));
        assert_eq!(with_jitter(wait, 1.0), Duration::from_secs(10));
        assert_eq!(with_jitter(wait, 7.0), Duration::from_secs(10));
    }
}
