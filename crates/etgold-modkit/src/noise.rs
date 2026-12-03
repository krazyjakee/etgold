//! Small deterministic noise / random toolkit for procedural world generation.
//!
//! Integer-hashed 2D gradient (Perlin) noise, fBm, ridged multifractal and a SplitMix64 RNG.
//! Everything is a pure function of its inputs and seed (no global state, no external crates),
//! so generated worlds are byte-identical across runs on the same platform.

/// `lowbias32` integer finaliser (good avalanche, cheap).
#[inline]
#[must_use]
pub fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}

/// Hash of a 2D lattice point and seed.
#[inline]
#[must_use]
pub fn hash2(ix: i32, iy: i32, seed: u32) -> u32 {
    hash_u32(
        (ix as u32).wrapping_mul(0x8da6_b343)
            ^ hash_u32((iy as u32).wrapping_mul(0xd816_3841) ^ seed.wrapping_mul(0xcb1a_b31f)),
    )
}

/// Uniform `[0, 1)` value hashed from a lattice point and seed.
#[inline]
#[must_use]
pub fn hash2_unit(ix: i32, iy: i32, seed: u32) -> f32 {
    (hash2(ix, iy, seed) >> 8) as f32 / (1u32 << 24) as f32
}

const GRAD: [(f32, f32); 8] = [
    (1.0, 0.0),
    (-1.0, 0.0),
    (0.0, 1.0),
    (0.0, -1.0),
    (
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    ),
    (
        -std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    ),
    (
        std::f32::consts::FRAC_1_SQRT_2,
        -std::f32::consts::FRAC_1_SQRT_2,
    ),
    (
        -std::f32::consts::FRAC_1_SQRT_2,
        -std::f32::consts::FRAC_1_SQRT_2,
    ),
];

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// 2D gradient noise in roughly `[-1, 1]`; lattice coordinates wrap every `period` cells when
/// `period > 0` (seamlessly tileable over `period` units).
#[must_use]
pub fn perlin2_periodic(x: f32, y: f32, period: i32, seed: u32) -> f32 {
    let x0 = x.floor();
    let y0 = y.floor();
    let ix = x0 as i32;
    let iy = y0 as i32;
    let fx = x - x0;
    let fy = y - y0;
    let wrap = |v: i32| if period > 0 { v.rem_euclid(period) } else { v };
    let grad = |cx: i32, cy: i32, dx: f32, dy: f32| {
        let (gx, gy) = GRAD[(hash2(wrap(cx), wrap(cy), seed) & 7) as usize];
        gx * dx + gy * dy
    };
    let n00 = grad(ix, iy, fx, fy);
    let n10 = grad(ix + 1, iy, fx - 1.0, fy);
    let n01 = grad(ix, iy + 1, fx, fy - 1.0);
    let n11 = grad(ix + 1, iy + 1, fx - 1.0, fy - 1.0);
    let u = fade(fx);
    let v = fade(fy);
    (lerp(lerp(n00, n10, u), lerp(n01, n11, u), v) * std::f32::consts::SQRT_2).clamp(-1.0, 1.0)
}

/// Non-periodic 2D gradient noise in roughly `[-1, 1]`.
#[inline]
#[must_use]
pub fn perlin2(x: f32, y: f32, seed: u32) -> f32 {
    perlin2_periodic(x, y, 0, seed)
}

/// Fractal Brownian motion of [`perlin2_periodic`]: `octaves` layers, lacunarity `2`, gain
/// `gain`, normalised to roughly `[-1, 1]`. `period` (in base-octave cells, `0` = none) doubles
/// per octave so the sum stays tileable.
#[must_use]
pub fn fbm_periodic(x: f32, y: f32, octaves: u32, gain: f32, period: i32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 1.0;
    let mut norm = 0.0;
    let mut freq = 1.0;
    let mut per = period;
    for o in 0..octaves.max(1) {
        sum += amp * perlin2_periodic(x * freq, y * freq, per, seed.wrapping_add(o * 0x9e37));
        norm += amp;
        amp *= gain;
        freq *= 2.0;
        per = per.saturating_mul(2);
    }
    sum / norm
}

/// Non-periodic fBm (see [`fbm_periodic`]).
#[inline]
#[must_use]
pub fn fbm(x: f32, y: f32, octaves: u32, gain: f32, seed: u32) -> f32 {
    fbm_periodic(x, y, octaves, gain, 0, seed)
}

/// Ridged multifractal noise in `[0, 1]` (sharp crests where the base noise crosses zero).
#[must_use]
pub fn ridged(x: f32, y: f32, octaves: u32, seed: u32) -> f32 {
    let mut sum = 0.0;
    let mut amp = 0.5;
    let mut norm = 0.0;
    let mut freq = 1.0;
    let mut weight = 1.0f32;
    for o in 0..octaves.max(1) {
        let n = 1.0 - perlin2(x * freq, y * freq, seed.wrapping_add(o * 0x51ed)).abs();
        let n = n * n * weight;
        weight = (n * 2.0).clamp(0.0, 1.0);
        sum += n * amp;
        norm += amp;
        amp *= 0.5;
        freq *= 2.1;
    }
    (sum / norm).clamp(0.0, 1.0)
}

/// Cubic Hermite smoothstep of `x` clamped to `[0, 1]`.
#[inline]
#[must_use]
pub fn smoothstep01(x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Smoothstep between `edge0` and `edge1`.
#[inline]
#[must_use]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() <= f32::EPSILON {
        return if x < edge0 { 0.0 } else { 1.0 };
    }
    smoothstep01((x - edge0) / (edge1 - edge0))
}

/// SplitMix64 pseudo-random generator.
#[derive(Debug, Clone)]
pub struct SplitMix64(u64);

impl SplitMix64 {
    /// Seeded generator.
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// Next raw 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform `[0, 1)`.
    pub fn next_f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }

    /// Uniform `[lo, hi)`.
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.next_f32()
    }

    /// Uniform index in `0..n` (`0` when `n == 0`).
    pub fn index(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() % n as u64) as usize
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_is_deterministic_bounded_and_tileable() {
        for i in 0..200 {
            let x = i as f32 * 0.37 - 20.0;
            let y = i as f32 * 0.11 + 3.0;
            let a = perlin2(x, y, 7);
            assert_eq!(a, perlin2(x, y, 7));
            assert!((-1.0..=1.0).contains(&a));
            let r = ridged(x, y, 4, 3);
            assert!((0.0..=1.0).contains(&r));
            // Periodic noise matches across one period.
            let p0 = fbm_periodic(x, y, 3, 0.5, 8, 11);
            let p1 = fbm_periodic(x + 8.0, y - 8.0, 3, 0.5, 8, 11);
            assert!((p0 - p1).abs() < 1e-4);
        }
        let mut a = SplitMix64::new(5);
        let mut b = SplitMix64::new(5);
        for _ in 0..16 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
    }
}
