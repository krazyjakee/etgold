//! `CG_PyroSmokeTrail` smoke helpers for Field Ops airstrike canisters, artillery spotter
//! plumes, spotter round trails (`WP_SMOKETRAIL`), falling artillery shells, and triggered
//! landmine puffs (rendered by [`crate::vfx::sorted_smoke`]).

use bevy::prelude::*;

/// Stock puff rate (one every 30 ms).
pub const PYRO_BASE_RATE: f32 = 33.0;
/// Highest puff rate of a fast-moving emitter.
pub const PYRO_MAX_RATE: f32 = 240.0;
/// Extra puffs per second per unit/second of emitter speed (one puff every ~12 units).
pub const PYRO_RATE_PER_SPEED: f32 = 1.0 / 12.0;
/// Longest streak honoured (units): anything longer is a teleport / respawn, not motion.
pub const PYRO_MAX_STREAK: f32 = 512.0;

/// Puffs per second for an emitter moving at `speed` units/second.
#[must_use]
pub fn pyro_rate_for_speed(speed: f32) -> f32 {
    if !speed.is_finite() || speed <= 0.0 {
        return PYRO_BASE_RATE;
    }
    (PYRO_BASE_RATE + speed * PYRO_RATE_PER_SPEED).min(PYRO_MAX_RATE)
}

/// Streak property for an emitter that moved from `prev` to `cur` (Bevy space): the vector
/// back along the path, or zero for a jump.
#[must_use]
pub fn pyro_streak(prev: Vec3, cur: Vec3) -> Vec3 {
    let back = prev - cur;
    if back.is_finite() && back.length() <= PYRO_MAX_STREAK {
        back
    } else {
        Vec3::ZERO
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_scales_with_speed_and_caps() {
        assert_eq!(pyro_rate_for_speed(0.0), PYRO_BASE_RATE);
        assert_eq!(pyro_rate_for_speed(f32::NAN), PYRO_BASE_RATE);
        assert!((pyro_rate_for_speed(1200.0) - (PYRO_BASE_RATE + 100.0)).abs() < 1e-3);
        assert_eq!(pyro_rate_for_speed(100_000.0), PYRO_MAX_RATE);
    }

    #[test]
    fn streak_points_back_and_ignores_jumps() {
        let s = pyro_streak(Vec3::new(0.0, 10.0, 0.0), Vec3::ZERO);
        assert_eq!(s, Vec3::new(0.0, 10.0, 0.0));
        assert_eq!(pyro_streak(Vec3::ZERO, Vec3::X * 5000.0), Vec3::ZERO);
    }
}
