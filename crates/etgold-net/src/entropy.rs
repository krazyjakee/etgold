//! Dependency-free, non-cryptographic randomness for `net_qport`, `etkey` generation and the
//! simulated packet-loss hook (`Com_RandomBytes` stand-in).

use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Return 64 random bits mixed from the OS-seeded [`RandomState`] keys, wall-clock time and a
/// process-wide counter.
pub(crate) fn random_u64() -> u64 {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    hasher.write_u128(nanos);
    hasher.write_u32(std::process::id());
    hasher.finish()
}

/// Return 32 random bits.
pub(crate) fn random_u32() -> u32 {
    (random_u64() >> 16) as u32
}

/// Small deterministic xorshift64* generator (for reproducible simulations and tests).
#[derive(Debug, Clone)]
pub(crate) struct XorShift64(u64);

impl XorShift64 {
    pub(crate) fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            seed
        })
    }

    pub(crate) fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform value in `0.0..=1.0` (`rand() / RAND_MAX`).
    pub(crate) fn next_unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / ((1u64 << 53) - 1) as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_values_differ_between_calls() {
        let a = random_u64();
        let b = random_u64();
        assert_ne!(a, b);
    }

    #[test]
    fn xorshift_unit_range() {
        let mut rng = XorShift64::new(42);
        for _ in 0..1000 {
            let v = rng.next_unit();
            assert!((0.0..=1.0).contains(&v));
        }
    }
}
