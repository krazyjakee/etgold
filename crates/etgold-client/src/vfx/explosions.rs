//! Data-driven multi-layer explosion profiles and choreographed particle builders.
//!
//! Every land detonation composes up to six time-staged layers calibrated to WWII high-explosive
//! ordnance (compact blinding flash, small count of large back-to-front depth-sorted hero
//! fireball lobes with fast blackbody cooling, surface-normal-aligned dirt/rubble spears,
//! ground-hugging surface-tinted dust shockwave skirt, additive ballistic shrapnel/sparks, and a
//! rising dark charcoal smoke column).
//!
//! All alpha-blended volumetric layers (`ExplosionFire` 5x5, `FlameFire` 8x8, `Cloud01` 8x8,
//! `WispySmoke01` 8x8) route through [`crate::vfx::sorted_smoke`] for strict back-to-front camera
//! sorting, smooth inter-frame flipbook cross-fading, and `R16Float` scene-depth soft fading—
//! eliminating `bevy_hanabi`'s per-frame `atomicAdd` draw-order glittering and clipping.

use bevy::prelude::*;

use crate::vfx::particles::{ExplosionKind, ImpactSurface, VfxQuality};
use crate::vfx::sorted_smoke::{SmokeAtlas, StagedParticleCurve, StagedParticleSpec};

/// Declarative visual profile for one [`ExplosionKind`].
#[derive(Debug, Clone, Copy)]
pub struct ExplosionProfile {
    /// Additive HDR ignition flash scale (`0.0` disables).
    pub flash_scale: f32,
    /// Additive pressure-wave condensation ring scale (`0.0` disables).
    pub pressure_ring_scale: f32,
    /// Number of hero `Explosion02HD` (5x5) depth-sorted fireball lobes (typically 2–9).
    pub fireball_lobes: u8,
    /// Peak world diameter of the hero central fireball lobe (Quake units).
    pub fireball_diameter: f32,
    /// Hero fireball lifetime range `(min, max)` in seconds (compact & fast-cooling).
    pub fireball_life: (f32, f32),
    /// Stagger delay window (seconds) across secondary fireball lobes.
    pub fireball_stagger_sec: f32,
    /// Upward / normal velocity of rising fireball lobes (units/s).
    pub fireball_rise_speed: f32,
    /// Additional internal `FlameFire` (8x8) vertical flame tongues (cook-offs / heavy blasts).
    pub flame_tongues: u8,
    /// Initial delay before the whole blast triggers (used for staggered secondary cook-offs).
    pub base_delay_sec: f32,
    /// Vertical / normal-aligned stretched dirt/rubble spear count (`Wispy` atlas).
    pub dirt_spears: u8,
    /// Half-angle (radians) of the dirt/rubble spear cone around impact normal (`0.18` = tight
    /// mortar/landmine spear; `0.55` = wide artillery/airstrike fountain).
    pub dirt_cone_rad: f32,
    /// Launch speed range `(min, max)` of dirt/rubble spears along the cone (units/s).
    pub dirt_speed: (f32, f32),
    /// Base diameter of dirt/rubble spears (Quake units; stretched vertically by `1.7..2.6x`).
    pub dirt_size: f32,
    /// Ground-hugging radial dust shockwave skirt puff count (`Cloud` atlas).
    pub dust_ring_puffs: u8,
    /// Radial expansion speed `(min, max)` of the surface dust skirt (units/s).
    pub dust_ring_speed: (f32, f32),
    /// Start/end diameter of ground dust skirt puffs (Quake units).
    pub dust_ring_size: (f32, f32),
    /// Buoyant lingering dark charcoal smoke column puff count (`Cloud` + `Wispy`).
    pub smoke_puffs: u8,
    /// Lingering smoke lifetime `(min, max)` in seconds.
    pub smoke_life: (f32, f32),
    /// Start/end diameter of lingering dark smoke puffs (Quake units).
    pub smoke_size: (f32, f32),
    /// Buoyant upward acceleration of the dark smoke column (units/s²).
    pub smoke_buoyancy: f32,
    /// Base count of additive velocity-stretched shrapnel / glowing embers.
    pub embers_count: f32,
    /// Transform scale multiplier for the additive ember emitter.
    pub embers_scale: f32,
    /// Base count of fast dark ballistic soil/rubble clod specks (`BLAST_DIRT`).
    pub clods_count: f32,
    /// Number of 3D tumbling debris chunks (bounded by global cap).
    pub mesh_chunks: u8,
    /// Base explosion smoke alpha (soot density).
    pub smoke_alpha: f32,
}

/// Returns the calibrated data-driven [`ExplosionProfile`] for `kind`.
#[must_use]
pub const fn profile_for(kind: ExplosionKind) -> ExplosionProfile {
    match kind {
        ExplosionKind::SmokeMarkerPop => ExplosionProfile {
            flash_scale: 0.32,
            pressure_ring_scale: 0.0,
            fireball_lobes: 2,
            fireball_diameter: 38.0,
            fireball_life: (0.20, 0.28),
            fireball_stagger_sec: 0.02,
            fireball_rise_speed: 35.0,
            flame_tongues: 0,
            base_delay_sec: 0.0,
            dirt_spears: 2,
            dirt_cone_rad: 0.45,
            dirt_speed: (90.0, 160.0),
            dirt_size: 16.0,
            dust_ring_puffs: 4,
            dust_ring_speed: (95.0, 155.0),
            dust_ring_size: (14.0, 42.0),
            smoke_puffs: 5,
            smoke_life: (1.0, 1.6),
            smoke_size: (20.0, 62.0),
            smoke_buoyancy: 24.0,
            embers_count: 10.0,
            embers_scale: 0.55,
            clods_count: 6.0,
            mesh_chunks: 0,
            smoke_alpha: 0.52,
        },
        ExplosionKind::RifleGrenade => ExplosionProfile {
            flash_scale: 0.48,
            pressure_ring_scale: 0.0,
            fireball_lobes: 3,
            fireball_diameter: 56.0,
            fireball_life: (0.24, 0.34),
            fireball_stagger_sec: 0.025,
            fireball_rise_speed: 45.0,
            flame_tongues: 0,
            base_delay_sec: 0.0,
            dirt_spears: 5,
            dirt_cone_rad: 0.42,
            dirt_speed: (145.0, 265.0),
            dirt_size: 20.0,
            dust_ring_puffs: 6,
            dust_ring_speed: (140.0, 230.0),
            dust_ring_size: (18.0, 56.0),
            smoke_puffs: 6,
            smoke_life: (1.2, 2.0),
            smoke_size: (26.0, 82.0),
            smoke_buoyancy: 28.0,
            embers_count: 22.0,
            embers_scale: 0.72,
            clods_count: 14.0,
            mesh_chunks: 2,
            smoke_alpha: 0.62,
        },
        ExplosionKind::Grenade => ExplosionProfile {
            flash_scale: 0.66,
            pressure_ring_scale: 0.0,
            fireball_lobes: 3,
            fireball_diameter: 72.0,
            fireball_life: (0.28, 0.40),
            fireball_stagger_sec: 0.025,
            fireball_rise_speed: 55.0,
            flame_tongues: 0,
            base_delay_sec: 0.0,
            dirt_spears: 8,
            dirt_cone_rad: 0.46,
            dirt_speed: (320.0, 540.0),
            dirt_size: 20.0,
            dust_ring_puffs: 8,
            dust_ring_speed: (185.0, 295.0),
            dust_ring_size: (20.0, 68.0),
            smoke_puffs: 7,
            smoke_life: (1.5, 2.4),
            smoke_size: (32.0, 96.0),
            smoke_buoyancy: 32.0,
            embers_count: 34.0,
            embers_scale: 0.88,
            clods_count: 20.0,
            mesh_chunks: 3,
            smoke_alpha: 0.68,
        },
        ExplosionKind::Landmine => ExplosionProfile {
            flash_scale: 0.68,
            pressure_ring_scale: 0.0,
            fireball_lobes: 3,
            fireball_diameter: 66.0,
            fireball_life: (0.22, 0.32),
            fireball_stagger_sec: 0.02,
            fireball_rise_speed: 95.0,
            flame_tongues: 0,
            base_delay_sec: 0.0,
            // Buried mine: tight, violent vertical soil/shrapnel fountain shooting high above core.
            dirt_spears: 18,
            dirt_cone_rad: 0.20,
            dirt_speed: (560.0, 940.0),
            dirt_size: 28.0,
            dust_ring_puffs: 10,
            dust_ring_speed: (190.0, 315.0),
            dust_ring_size: (22.0, 76.0),
            smoke_puffs: 10,
            smoke_life: (1.8, 2.8),
            smoke_size: (34.0, 112.0),
            smoke_buoyancy: 38.0,
            embers_count: 42.0,
            embers_scale: 0.96,
            clods_count: 32.0,
            mesh_chunks: 4,
            smoke_alpha: 0.74,
        },
        ExplosionKind::Panzerfaust => ExplosionProfile {
            flash_scale: 0.90,
            pressure_ring_scale: 0.0,
            fireball_lobes: 4,
            fireball_diameter: 98.0,
            fireball_life: (0.35, 0.48),
            fireball_stagger_sec: 0.035,
            fireball_rise_speed: 85.0,
            flame_tongues: 1,
            base_delay_sec: 0.0,
            dirt_spears: 14,
            dirt_cone_rad: 0.36,
            dirt_speed: (440.0, 760.0),
            dirt_size: 28.0,
            dust_ring_puffs: 12,
            dust_ring_speed: (230.0, 370.0),
            dust_ring_size: (24.0, 88.0),
            smoke_puffs: 10,
            smoke_life: (2.0, 3.2),
            smoke_size: (38.0, 128.0),
            smoke_buoyancy: 36.0,
            embers_count: 64.0,
            embers_scale: 1.15,
            clods_count: 30.0,
            mesh_chunks: 4,
            smoke_alpha: 0.74,
        },
        ExplosionKind::Satchel => ExplosionProfile {
            flash_scale: 1.12,
            pressure_ring_scale: 0.72,
            fireball_lobes: 5,
            fireball_diameter: 128.0,
            fireball_life: (0.42, 0.58),
            fireball_stagger_sec: 0.05,
            fireball_rise_speed: 95.0,
            flame_tongues: 2,
            base_delay_sec: 0.0,
            dirt_spears: 16,
            dirt_cone_rad: 0.42,
            dirt_speed: (480.0, 820.0),
            dirt_size: 34.0,
            dust_ring_puffs: 14,
            dust_ring_speed: (290.0, 445.0),
            dust_ring_size: (30.0, 112.0),
            smoke_puffs: 14,
            smoke_life: (2.5, 4.0),
            smoke_size: (48.0, 158.0),
            smoke_buoyancy: 42.0,
            embers_count: 62.0,
            embers_scale: 1.22,
            clods_count: 36.0,
            mesh_chunks: 5,
            smoke_alpha: 0.78,
        },
        ExplosionKind::Dynamite => ExplosionProfile {
            flash_scale: 1.40,
            pressure_ring_scale: 0.92,
            fireball_lobes: 7,
            fireball_diameter: 168.0,
            fireball_life: (0.50, 0.70),
            fireball_stagger_sec: 0.08,
            fireball_rise_speed: 120.0,
            flame_tongues: 2,
            base_delay_sec: 0.0,
            dirt_spears: 20,
            dirt_cone_rad: 0.42,
            dirt_speed: (560.0, 960.0),
            dirt_size: 40.0,
            dust_ring_puffs: 18,
            dust_ring_speed: (340.0, 520.0),
            dust_ring_size: (38.0, 140.0),
            smoke_puffs: 18,
            smoke_life: (3.2, 5.0),
            smoke_size: (60.0, 205.0),
            smoke_buoyancy: 50.0,
            embers_count: 78.0,
            embers_scale: 1.38,
            clods_count: 46.0,
            mesh_chunks: 6,
            smoke_alpha: 0.84,
        },
        ExplosionKind::VehicleCookoff => ExplosionProfile {
            flash_scale: 1.18,
            pressure_ring_scale: 0.78,
            fireball_lobes: 6,
            fireball_diameter: 152.0,
            fireball_life: (0.50, 0.74),
            fireball_stagger_sec: 0.11,
            fireball_rise_speed: 165.0,
            flame_tongues: 4,
            // Staggered secondary ammo-rack cook-off after initial hull breach.
            base_delay_sec: 0.11,
            dirt_spears: 12,
            dirt_cone_rad: 0.30,
            dirt_speed: (460.0, 780.0),
            dirt_size: 36.0,
            dust_ring_puffs: 12,
            dust_ring_speed: (240.0, 380.0),
            dust_ring_size: (34.0, 120.0),
            smoke_puffs: 18,
            smoke_life: (3.6, 5.8),
            smoke_size: (56.0, 215.0),
            smoke_buoyancy: 58.0,
            embers_count: 88.0,
            embers_scale: 1.45,
            clods_count: 30.0,
            mesh_chunks: 6,
            smoke_alpha: 0.88,
        },
        ExplosionKind::Mortar => ExplosionProfile {
            flash_scale: 1.24,
            pressure_ring_scale: 0.80,
            fireball_lobes: 5,
            fireball_diameter: 124.0,
            fireball_life: (0.34, 0.48),
            fireball_stagger_sec: 0.045,
            fireball_rise_speed: 120.0,
            flame_tongues: 2,
            base_delay_sec: 0.0,
            // Signature WWII steep-arc mortar: towering narrow dark earth spear above compact fire.
            dirt_spears: 26,
            dirt_cone_rad: 0.21,
            dirt_speed: (680.0, 1180.0),
            dirt_size: 40.0,
            dust_ring_puffs: 16,
            dust_ring_speed: (330.0, 505.0),
            dust_ring_size: (36.0, 134.0),
            smoke_puffs: 16,
            smoke_life: (3.0, 4.6),
            smoke_size: (56.0, 192.0),
            smoke_buoyancy: 48.0,
            embers_count: 54.0,
            embers_scale: 1.28,
            clods_count: 48.0,
            mesh_chunks: 5,
            smoke_alpha: 0.82,
        },
        ExplosionKind::Artillery => ExplosionProfile {
            flash_scale: 1.56,
            pressure_ring_scale: 1.05,
            fireball_lobes: 7,
            fireball_diameter: 184.0,
            fireball_life: (0.46, 0.66),
            fireball_stagger_sec: 0.07,
            fireball_rise_speed: 130.0,
            flame_tongues: 3,
            base_delay_sec: 0.0,
            // Heavy 105mm/155mm shell: wide violent earth fountain & dark smoke column.
            dirt_spears: 26,
            dirt_cone_rad: 0.36,
            dirt_speed: (640.0, 1120.0),
            dirt_size: 46.0,
            dust_ring_puffs: 20,
            dust_ring_speed: (390.0, 595.0),
            dust_ring_size: (44.0, 165.0),
            smoke_puffs: 22,
            smoke_life: (3.6, 5.6),
            smoke_size: (68.0, 232.0),
            smoke_buoyancy: 54.0,
            embers_count: 74.0,
            embers_scale: 1.48,
            clods_count: 56.0,
            mesh_chunks: 6,
            smoke_alpha: 0.86,
        },
        ExplosionKind::Airstrike => ExplosionProfile {
            flash_scale: 1.92,
            pressure_ring_scale: 1.25,
            fireball_lobes: 9,
            fireball_diameter: 218.0,
            fireball_life: (0.52, 0.74),
            fireball_stagger_sec: 0.095,
            fireball_rise_speed: 142.0,
            flame_tongues: 3,
            base_delay_sec: 0.0,
            // 250-500lb aerial carpet bomb: towering earth geyser, massive dust skirt, thick soot.
            dirt_spears: 28,
            dirt_cone_rad: 0.40,
            dirt_speed: (660.0, 1180.0),
            dirt_size: 52.0,
            dust_ring_puffs: 24,
            dust_ring_speed: (440.0, 670.0),
            dust_ring_size: (50.0, 192.0),
            smoke_puffs: 26,
            smoke_life: (4.0, 6.2),
            smoke_size: (76.0, 268.0),
            smoke_buoyancy: 60.0,
            embers_count: 90.0,
            embers_scale: 1.65,
            clods_count: 62.0,
            mesh_chunks: 6,
            smoke_alpha: 0.88,
        },
    }
}

/// Surface-material linear RGB palette driving dirt spears, ground dust skirt, and spark boost.
#[derive(Debug, Clone, Copy)]
pub struct SurfacePalette {
    /// Deep opaque core tint for vertical dirt/masonry/snow ejecta spears.
    pub spear_rgb: [f32; 3],
    /// Lighter surface-hugging dust veil tint for the expanding ground skirt.
    pub dust_rgb: [f32; 3],
    /// Multiplier applied to shrapnel / spark counts on this material.
    pub spark_mult: f32,
}

/// Maps a struck BSP [`ImpactSurface`] to its realistic linear-RGB ejecta palette.
#[must_use]
pub const fn surface_palette(surface: ImpactSurface) -> SurfacePalette {
    match surface {
        ImpactSurface::Dirt => SurfacePalette {
            spear_rgb: [0.065, 0.050, 0.036],
            dust_rgb: [0.27, 0.215, 0.15],
            spark_mult: 0.90,
        },
        ImpactSurface::Stone | ImpactSurface::Carpet => SurfacePalette {
            spear_rgb: [0.125, 0.108, 0.088],
            dust_rgb: [0.34, 0.295, 0.235],
            spark_mult: 1.08,
        },
        ImpactSurface::Snow => SurfacePalette {
            spear_rgb: [0.64, 0.70, 0.78],
            dust_rgb: [0.80, 0.85, 0.92],
            spark_mult: 0.50,
        },
        ImpactSurface::Wood => SurfacePalette {
            spear_rgb: [0.24, 0.16, 0.095],
            dust_rgb: [0.38, 0.29, 0.19],
            spark_mult: 1.00,
        },
        ImpactSurface::Metal | ImpactSurface::Glass => SurfacePalette {
            spear_rgb: [0.13, 0.135, 0.145],
            dust_rgb: [0.30, 0.31, 0.34],
            spark_mult: 1.45,
        },
        ImpactSurface::Flesh => SurfacePalette {
            spear_rgb: [0.16, 0.12, 0.10],
            dust_rgb: [0.28, 0.24, 0.20],
            spark_mult: 0.85,
        },
    }
}

/// Deterministic lightweight SplitMix64 generator seeded per detonation.
struct BlastRng(u64);

impl BlastRng {
    fn from_detonation(pos: Vec3, kind: ExplosionKind, seq: u32) -> Self {
        let q = |v: f32| -> u64 {
            if v.is_finite() {
                ((v * 2.0).round() as i64) as u64
            } else {
                0
            }
        };
        let seed = q(pos.x).wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ q(pos.y).wrapping_mul(0xBF58_476D_1CE4_E5B9)
            ^ q(pos.z).wrapping_mul(0x94D0_49BB_1331_11EB)
            ^ ((kind as u64).wrapping_mul(0x517C_C1B7_2722_0A95))
            ^ (u64::from(seq).wrapping_mul(0x2545_F491_4F6C_DD1D));
        Self(seed ^ 0xA076_1D64_78BD_642F)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    fn f01(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    #[inline]
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f01()
    }
}

/// Builds an orthonormal basis `(up, tangent, bitangent)` aligned with impact `normal`.
#[must_use]
pub fn surface_basis(normal: Vec3) -> (Vec3, Vec3, Vec3) {
    let up = normal.normalize_or(Vec3::Y);
    let ref_axis = if up.y.abs() < 0.92 { Vec3::Y } else { Vec3::X };
    let tangent = up.cross(ref_axis).normalize_or(Vec3::X);
    let bitangent = up.cross(tangent).normalize_or(Vec3::Z);
    (up, tangent, bitangent)
}

#[inline]
fn scaled_count(base: u8, quality: VfxQuality, min_if_nonzero: u8) -> usize {
    if base == 0 {
        return 0;
    }
    let mult = match quality {
        VfxQuality::Ultra => 1.15,
        VfxQuality::Enhanced => 0.90,
        VfxQuality::Classic => 0.55,
    };
    ((f32::from(base) * mult).round() as usize).max(usize::from(min_if_nonzero))
}

/// Choreographs every back-to-front depth-sorted billboard particle (hero fireballs, internal
/// flame tongues, stretched vertical dirt/rubble spears, surface-hugging dust shockwave skirt,
/// and buoyant charcoal smoke column) for a land detonation.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_staged_explosion_particles(
    pos: Vec3,
    normal: Vec3,
    radius: f32,
    kind: ExplosionKind,
    surface: ImpactSurface,
    quality: VfxQuality,
    soft_depth: bool,
    seq: u32,
) -> (Vec<StagedParticleSpec>, f32) {
    let profile = profile_for(kind);
    let palette = surface_palette(surface);
    let mut rng = BlastRng::from_detonation(pos, kind, seq);
    let (up, tangent, bitangent) = surface_basis(normal);
    let radius_scale = (radius / 128.0).clamp(0.55, 2.2);
    let soft_fire = if soft_depth { 18.0 } else { 0.0 };
    let soft_dust = if soft_depth { 14.0 } else { 0.0 };
    let soft_smoke = if soft_depth { 24.0 } else { 0.0 };

    let fire_n = scaled_count(profile.fireball_lobes, quality, 2);
    let flame_n = scaled_count(profile.flame_tongues, quality, 0);
    let dirt_n = scaled_count(profile.dirt_spears, quality, 1);
    let dust_n = scaled_count(profile.dust_ring_puffs, quality, 2);
    let smoke_n = scaled_count(profile.smoke_puffs, quality, 2);

    let mut out = Vec::with_capacity(fire_n + flame_n + dirt_n + dust_n + smoke_n);
    let mut max_end_sec = 1.0_f32;

    // -------------------------------------------------------------------------
    // 1. Hero Fireball Core (`Explosion02HD` 5x5, non-looping, back-to-front sorted)
    //    Small count of bold, staggered lobes that bloom instantly in 0..120ms and cool
    //    rapidly from blinding white-gold into thick black carbon soot.
    // -------------------------------------------------------------------------
    let base_diam = profile.fireball_diameter * radius_scale;
    for i in 0..fire_n {
        let is_core = i == 0;
        let frac = if fire_n <= 1 {
            0.0
        } else {
            i as f32 / (fire_n - 1) as f32
        };
        let angle = (i as f32) * 2.399_963_2 + rng.range(-0.35, 0.35); // golden-angle spread
        let radial_dir = tangent * angle.cos() + bitangent * angle.sin();
        let (spawn_offset, vel, delay, size_mult, frame_start) = if is_core {
            (
                up * (base_diam * 0.24),
                up * (profile.fireball_rise_speed * 0.45) + Vec3::Y * 22.0,
                profile.base_delay_sec,
                1.14,
                2.0,
            )
        } else if i % 3 == 1 {
            // Rising upper cap lobes building a turbulent vertical crown.
            let ring_r = base_diam * rng.range(0.10, 0.26);
            let h = base_diam * rng.range(0.24, 0.56);
            (
                up * h + radial_dir * ring_r,
                up * (profile.fireball_rise_speed * rng.range(0.85, 1.35))
                    + radial_dir * rng.range(18.0, 58.0)
                    + Vec3::Y * 32.0,
                profile.base_delay_sec + frac * profile.fireball_stagger_sec,
                rng.range(0.76, 1.02),
                rng.range(1.2, 3.0),
            )
        } else {
            // Low lateral base-surge lobes anchoring the fireball to the impact surface.
            let ring_r = base_diam * rng.range(0.18, 0.36);
            let h = base_diam * rng.range(0.12, 0.28);
            (
                up * h + radial_dir * ring_r,
                up * (profile.fireball_rise_speed * rng.range(0.35, 0.70))
                    + radial_dir * rng.range(45.0, 110.0)
                    + Vec3::Y * 18.0,
                profile.base_delay_sec + frac * profile.fireball_stagger_sec * 0.75,
                rng.range(0.68, 0.92),
                rng.range(2.2, 4.2),
            )
        };
        let life = rng.range(profile.fireball_life.0, profile.fireball_life.1)
            * if is_core { 1.05 } else { 1.0 };
        let peak = base_diam * size_mult;
        let stretch = if is_core { 1.08 } else { rng.range(0.95, 1.18) };
        max_end_sec = max_end_sec.max(delay + life);
        out.push(StagedParticleSpec {
            atlas: SmokeAtlas::Explosion,
            delay_sec: delay,
            pos: pos + spawn_offset,
            vel,
            accel: Vec3::new(0.0, 42.0, 0.0),
            drag: 2.8,
            drag_first: true,
            lifetime: life,
            start_size: peak * 0.52,
            end_size: peak * 1.28,
            stretch,
            end_stretch: stretch,
            align_dir: Vec3::ZERO,
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.45, 0.45),
            soft_fade_dist: soft_fire,
            curve: StagedParticleCurve {
                mid_size: peak,
                mid_t: 0.26,
                frame_start,
                frame_end: 24.0,
                // Blinding HDR white-gold ignition -> sustained orange-amber fire core -> warm
                // ember-to-soot cooling so hillside blasts stay unmistakably fiery in day (#215).
                color_keys: [
                    (
                        0.00,
                        if is_core {
                            [4.6, 3.5, 1.95, 0.98]
                        } else {
                            [3.4, 2.55, 1.40, 0.96]
                        },
                    ),
                    (0.28, [2.35, 1.55, 0.72, 0.98]),
                    (0.62, [0.85, 0.62, 0.46, 0.82]),
                    (1.00, [0.46, 0.44, 0.44, 0.0]),
                ],
                lit_start_t: 0.48,
                lit_end_t: 0.82,
                lit_max: 0.75,
            },
        });
    }

    // -------------------------------------------------------------------------
    // 2. Internal Roaring Flame Tongues (`FireBall01` 8x8) for heavy ordnance & cook-offs
    // -------------------------------------------------------------------------
    for i in 0..flame_n {
        let angle = (i as f32) * 2.399_963_2 + rng.range(-0.4, 0.4);
        let radial_dir = tangent * angle.cos() + bitangent * angle.sin();
        let delay = profile.base_delay_sec + rng.range(0.01, 0.08);
        let life = rng.range(0.20, 0.38);
        let size = base_diam * rng.range(0.36, 0.58);
        let f_start = rng.range(0.0, 64.0);
        let flame_vel = up * (profile.fireball_rise_speed * rng.range(1.1, 1.8))
            + radial_dir * rng.range(15.0, 48.0);
        max_end_sec = max_end_sec.max(delay + life);
        out.push(StagedParticleSpec {
            atlas: SmokeAtlas::Flame,
            delay_sec: delay,
            pos: pos + up * (base_diam * rng.range(0.10, 0.24)) + radial_dir * (base_diam * 0.12),
            vel: flame_vel,
            accel: Vec3::new(0.0, 75.0, 0.0),
            drag: 2.2,
            drag_first: true,
            lifetime: life,
            start_size: size * 0.55,
            end_size: size * 1.15,
            stretch: rng.range(1.25, 1.65),
            end_stretch: 1.05,
            align_dir: flame_vel.normalize_or(up),
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.6, 0.6),
            soft_fade_dist: soft_fire,
            curve: StagedParticleCurve {
                mid_size: size,
                mid_t: 0.30,
                frame_start: f_start,
                frame_end: f_start + 32.0,
                color_keys: [
                    (0.00, [2.2, 1.45, 0.60, 0.62]),
                    (0.32, [1.5, 0.74, 0.18, 0.52]),
                    (0.70, [0.65, 0.22, 0.05, 0.26]),
                    (1.00, [0.18, 0.08, 0.04, 0.0]),
                ],
                lit_start_t: 2.0,
                lit_end_t: 2.0,
                lit_max: 0.0,
            },
        });
    }

    // -------------------------------------------------------------------------
    // 3. Surface-Matched Vertical Dirt / Masonry / Snow Spears (`Cloud` dark cores + `Wispy`
    //    stretched ejecta plumes erupting along the impact normal)
    //    The defining silhouette of WWII HE mortars, landmines, artillery, and airstrikes.
    //    Uses strong aerodynamic drag + gentle upward thermal drift so pulverized dust/smoke
    //    plumes brake and billow smoothly at peak height instead of plunging back down, and locks
    //    alignment to `launch_dir` while relaxing stretch toward `1.0` so puffs never whip 180°
    //    in mid-air (solid `BLAST_DIRT` clods and 3D `mesh_chunks` handle ballistic fallout).
    // -------------------------------------------------------------------------
    let [sr, sg, sb] = palette.spear_rgb;
    let [dr, dg, db] = palette.dust_rgb;
    for i in 0..dirt_n {
        let angle = (i as f32) * 2.399_963_2 + rng.range(-0.35, 0.35);
        let radial_dir = tangent * angle.cos() + bitangent * angle.sin();
        let cone_u = rng.f01().sqrt();
        let tilt = cone_u * profile.dirt_cone_rad;
        let launch_dir = (up * tilt.cos() + radial_dir * tilt.sin()).normalize_or(up);
        let speed = rng.range(profile.dirt_speed.0, profile.dirt_speed.1) * radius_scale.sqrt();
        // Central spears shoot highest and lean least; outer spears fan wider and brake sooner.
        let center_boost = 1.0 + (1.0 - cone_u) * 0.34;
        // ~40% dense opaque dark earth core plumes (`Cloud`), ~60% tall high-velocity `Wispy`
        // spears.
        let is_core_chunk = i % 5 < 2;
        let delay = profile.base_delay_sec + rng.range(0.0, 0.028);
        let life = if is_core_chunk {
            rng.range(0.52, 0.95)
        } else {
            rng.range(0.62, 1.12)
        };
        let size = profile.dirt_size
            * radius_scale
            * if is_core_chunk {
                rng.range(0.68, 1.04)
            } else {
                rng.range(0.80, 1.24)
            };
        let f_start = rng.range(0.0, 64.0);
        let shade = rng.range(0.76, 1.12);
        let alpha_peak = if is_core_chunk { 0.80 } else { 0.88 };
        max_end_sec = max_end_sec.max(delay + life);
        out.push(StagedParticleSpec {
            atlas: if is_core_chunk {
                SmokeAtlas::Cloud
            } else {
                SmokeAtlas::Wispy
            },
            delay_sec: delay,
            pos: pos + up * rng.range(8.0, 22.0) + radial_dir * (base_diam * rng.range(0.02, 0.14)),
            vel: launch_dir * (speed * center_boost * if is_core_chunk { 0.56 } else { 0.96 }),
            accel: Vec3::new(0.0, 2.0, 0.0),
            drag: if is_core_chunk { 3.8 } else { 3.0 },
            drag_first: true,
            lifetime: life,
            start_size: size * 0.42,
            end_size: size * if is_core_chunk { 1.35 } else { 1.55 },
            stretch: if is_core_chunk {
                rng.range(1.25, 1.65)
            } else {
                rng.range(2.20, 3.20)
            },
            end_stretch: 1.0,
            align_dir: launch_dir,
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.25, 0.25),
            soft_fade_dist: soft_dust,
            curve: StagedParticleCurve {
                mid_size: size * 1.02,
                mid_t: 0.30,
                frame_start: f_start,
                frame_end: f_start + 24.0,
                color_keys: [
                    (
                        0.00,
                        [sr * shade, sg * shade, sb * shade, alpha_peak * 0.55],
                    ),
                    (0.08, [sr * shade, sg * shade, sb * shade, alpha_peak]),
                    (0.45, [dr * 0.72, dg * 0.72, db * 0.72, alpha_peak * 0.50]),
                    (1.00, [dr, dg, db, 0.0]),
                ],
                lit_start_t: 0.0,
                lit_end_t: 0.0,
                lit_max: 0.58,
            },
        });
    }

    // -------------------------------------------------------------------------
    // 4. Ground-Hugging Dust Shockwave Skirt (`Cloud` atlas, tangent plane)
    //    Replaces the floating cotton-ball donut with a fast surface-skimming dust wave.
    // -------------------------------------------------------------------------
    for i in 0..dust_n {
        let angle =
            (i as f32 / dust_n.max(1) as f32) * std::f32::consts::TAU + rng.range(-0.18, 0.18);
        let radial_dir = tangent * angle.cos() + bitangent * angle.sin();
        let speed = rng.range(profile.dust_ring_speed.0, profile.dust_ring_speed.1) * radius_scale;
        let start_s = profile.dust_ring_size.0 * radius_scale * rng.range(0.8, 1.2);
        let end_s = profile.dust_ring_size.1 * radius_scale * rng.range(0.82, 1.22);
        let delay = profile.base_delay_sec + rng.range(0.005, 0.045);
        let life = rng.range(0.85, 1.55);
        let f_start = rng.range(0.0, 64.0);
        let shade = rng.range(0.84, 1.12);
        max_end_sec = max_end_sec.max(delay + life);
        out.push(StagedParticleSpec {
            atlas: SmokeAtlas::Cloud,
            delay_sec: delay,
            pos: pos + up * rng.range(5.0, 13.0) + radial_dir * (base_diam * rng.range(0.06, 0.16)),
            vel: radial_dir * speed + up * rng.range(10.0, 34.0),
            accel: up * 12.0,
            drag: 3.6,
            drag_first: true,
            lifetime: life,
            start_size: start_s,
            end_size: end_s,
            stretch: 1.0,
            end_stretch: 1.0,
            align_dir: Vec3::ZERO,
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.65, 0.65),
            soft_fade_dist: soft_dust,
            curve: StagedParticleCurve {
                mid_size: start_s + (end_s - start_s) * 0.58,
                mid_t: 0.30,
                frame_start: f_start,
                frame_end: f_start + 28.0,
                color_keys: [
                    (0.00, [dr * shade, dg * shade, db * shade, 0.0]),
                    (0.10, [dr * shade, dg * shade, db * shade, 0.62]),
                    (0.55, [dr * shade, dg * shade, db * shade, 0.38]),
                    (1.00, [dr * shade, dg * shade, db * shade, 0.0]),
                ],
                lit_start_t: 0.0,
                lit_end_t: 0.0,
                lit_max: 0.58,
            },
        });
    }

    // -------------------------------------------------------------------------
    // 5. Buoyant Dark Charcoal Smoke Column (`Cloud` core + `Wispy` outer wisps)
    //    Split into ~40% crater-anchored base stem puffs and ~60% rising column cap puffs so
    //    lingering smoke forms a grounded rising plume instead of a detached floating sphere.
    // -------------------------------------------------------------------------
    for i in 0..smoke_n {
        let angle = (i as f32) * 2.399_963_2 + rng.range(-0.4, 0.4);
        let radial_dir = tangent * angle.cos() + bitangent * angle.sin();
        let is_base_stem = i % 5 < 2;
        let is_wispy = !is_base_stem && i % 3 == 2;
        let frac = i as f32 / smoke_n.max(1) as f32;
        let delay = profile.base_delay_sec + 0.07 + frac * 0.24;
        let life = rng.range(profile.smoke_life.0, profile.smoke_life.1)
            * if is_base_stem { 0.88 } else { 1.05 };
        let start_s = profile.smoke_size.0 * radius_scale * rng.range(0.78, 1.22);
        let end_s = profile.smoke_size.1 * radius_scale * rng.range(0.85, 1.25);
        let f_start = rng.range(0.0, 64.0);
        // Dark carbonaceous soot core mixing slightly with surface dust as it cools & disperses.
        let soot = rng.range(0.05, 0.095);
        let mid_c = soot + 0.05;
        let dust_mix = if is_base_stem { 0.44 } else { 0.24 };
        let late_r = mid_c * (1.0 - dust_mix) + dr * dust_mix;
        let late_g = mid_c * (1.0 - dust_mix) + dg * dust_mix;
        let late_b = mid_c * (1.0 - dust_mix) + db * dust_mix;
        let alpha = profile.smoke_alpha
            * if is_base_stem {
                0.76
            } else if is_wispy {
                0.78
            } else {
                1.0
            };
        let (spawn_pos, vel, buoyancy) = if is_base_stem {
            (
                pos + up * (base_diam * rng.range(0.04, 0.16))
                    + radial_dir * (base_diam * rng.range(0.06, 0.30)),
                up * rng.range(10.0, 38.0)
                    + radial_dir * rng.range(36.0, 108.0)
                    + Vec3::new(rng.range(-10.0, 10.0), 8.0, rng.range(-10.0, 10.0)),
                profile.smoke_buoyancy * 0.22,
            )
        } else {
            // Keep rising column puffs cohesive and attached to the stem instead of detaching into
            // isolated grey dots against bright overcast skies (#215).
            (
                pos + up * (base_diam * rng.range(0.12, 0.34))
                    + radial_dir * (base_diam * rng.range(0.03, 0.20)),
                up * rng.range(28.0, 78.0)
                    + radial_dir * rng.range(16.0, 58.0)
                    + Vec3::new(rng.range(-10.0, 10.0), 16.0, rng.range(-10.0, 10.0)),
                profile.smoke_buoyancy * 0.68,
            )
        };
        let smoke_stretch = if is_wispy { rng.range(1.05, 1.35) } else { 1.0 };
        max_end_sec = max_end_sec.max(delay + life);
        out.push(StagedParticleSpec {
            atlas: if is_wispy {
                SmokeAtlas::Wispy
            } else {
                SmokeAtlas::Cloud
            },
            delay_sec: delay,
            pos: spawn_pos,
            vel,
            accel: Vec3::new(6.0, buoyancy, 3.5),
            drag: if is_base_stem { 1.55 } else { 1.35 },
            drag_first: true,
            lifetime: life,
            start_size: start_s,
            end_size: end_s,
            stretch: smoke_stretch,
            end_stretch: smoke_stretch,
            align_dir: Vec3::ZERO,
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.32, 0.32),
            soft_fade_dist: soft_smoke,
            curve: StagedParticleCurve {
                mid_size: start_s + (end_s - start_s) * 0.52,
                mid_t: 0.38,
                frame_start: f_start,
                frame_end: f_start + 36.0,
                color_keys: [
                    (0.00, [soot, soot * 0.96, soot * 0.92, 0.0]),
                    (0.14, [soot, soot * 0.98, soot * 0.96, alpha]),
                    (0.50, [late_r, late_g, late_b, alpha * 0.50]),
                    (1.00, [late_r * 1.15, late_g * 1.15, late_b * 1.15, 0.0]),
                ],
                lit_start_t: 0.0,
                lit_end_t: 0.0,
                // Keep charcoal soot dark even near the brief detonation dlight.
                lit_max: 0.55,
            },
        });
    }

    (out, max_end_sec + 0.25)
}

/// Choreographs the back-to-front depth-sorted quenched core cavity and frothy aqua cavitation
/// shockwave ring for an underwater detonation (eliminating unsorted Hanabi flicker underwater).
#[must_use]
pub fn build_underwater_blast_particles(
    pos: Vec3,
    scale: f32,
    submersion: f32,
    quality: VfxQuality,
    soft_depth: bool,
    seq: u32,
) -> (Vec<StagedParticleSpec>, f32) {
    let mut rng = BlastRng::from_detonation(pos, ExplosionKind::Artillery, seq ^ 0x55AA_1234);
    let soft = if soft_depth { 20.0 } else { 0.0 };
    let fire_n = scaled_count(4, quality, 2);
    let ring_n = scaled_count(16, quality, 6);
    let mut out = Vec::with_capacity(fire_n + ring_n);
    let mut max_end_sec = 0.8_f32;

    // Quenched brief amber-cyan cavity at the underwater detonation core.
    let core_diam = 88.0 * scale * (0.76 - 0.24 * submersion);
    for i in 0..fire_n {
        let angle = (i as f32) * 2.399_963_2 + rng.range(-0.3, 0.3);
        let dir = Vec3::new(angle.cos(), rng.range(0.1, 0.6), angle.sin()).normalize_or(Vec3::Y);
        let life = rng.range(0.22, 0.38);
        max_end_sec = max_end_sec.max(life);
        out.push(StagedParticleSpec {
            atlas: SmokeAtlas::Explosion,
            delay_sec: (i as f32) * 0.015,
            pos: pos + dir * (core_diam * 0.14),
            vel: dir * (45.0 * scale) + Vec3::Y * 32.0,
            accel: Vec3::new(0.0, 55.0, 0.0),
            drag: 3.4,
            drag_first: true,
            lifetime: life,
            start_size: core_diam * 0.45,
            end_size: core_diam * 1.10,
            stretch: 1.0,
            end_stretch: 1.0,
            align_dir: Vec3::ZERO,
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.4, 0.4),
            soft_fade_dist: soft,
            curve: StagedParticleCurve {
                mid_size: core_diam * 0.88,
                mid_t: 0.28,
                frame_start: 1.5,
                frame_end: 20.0,
                color_keys: [
                    (0.00, [1.8, 1.9, 1.6, 0.88]),
                    (0.25, [0.95, 1.15, 1.05, 0.72]),
                    (0.65, [0.50, 0.72, 0.78, 0.42]),
                    (1.00, [0.40, 0.65, 0.74, 0.0]),
                ],
                lit_start_t: 0.45,
                lit_end_t: 0.85,
                lit_max: 0.7,
            },
        });
    }

    // Frothy pale-aqua cavitation shockwave ring expanding radially underwater.
    for i in 0..ring_n {
        let angle =
            (i as f32 / ring_n.max(1) as f32) * std::f32::consts::TAU + rng.range(-0.15, 0.15);
        let dir = Vec3::new(angle.cos(), 0.0, angle.sin());
        let life = rng.range(0.40, 0.72);
        let start_s = 18.0 * scale * rng.range(0.8, 1.2);
        let end_s = 64.0 * scale * rng.range(0.85, 1.2);
        let f_start = rng.range(0.0, 64.0);
        max_end_sec = max_end_sec.max(life);
        out.push(StagedParticleSpec {
            atlas: SmokeAtlas::Cloud,
            delay_sec: rng.range(0.0, 0.03),
            pos: pos + dir * (10.0 * scale),
            vel: dir * rng.range(220.0, 360.0) * scale + Vec3::Y * rng.range(10.0, 35.0),
            accel: Vec3::new(0.0, 42.0, 0.0),
            drag: 4.4,
            drag_first: true,
            lifetime: life,
            start_size: start_s,
            end_size: end_s,
            stretch: 1.0,
            end_stretch: 1.0,
            align_dir: Vec3::ZERO,
            roll_phase: rng.range(0.0, std::f32::consts::TAU),
            spin_rate: rng.range(-0.5, 0.5),
            soft_fade_dist: soft,
            curve: StagedParticleCurve {
                mid_size: start_s + (end_s - start_s) * 0.55,
                mid_t: 0.35,
                frame_start: f_start,
                frame_end: f_start + 24.0,
                color_keys: [
                    (0.00, [0.80, 0.94, 0.98, 0.0]),
                    (0.14, [0.76, 0.92, 0.98, 0.52]),
                    (0.60, [0.64, 0.86, 0.94, 0.28]),
                    (1.00, [0.58, 0.82, 0.92, 0.0]),
                ],
                lit_start_t: 0.0,
                lit_end_t: 0.0,
                lit_max: 0.7,
            },
        });
    }

    (out, max_end_sec + 0.15)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_explosion_kind_produces_valid_staged_particles() {
        for kind in ExplosionKind::ALL {
            for surface in [
                ImpactSurface::Dirt,
                ImpactSurface::Stone,
                ImpactSurface::Snow,
                ImpactSurface::Metal,
            ] {
                let (particles, life) = build_staged_explosion_particles(
                    Vec3::new(100.0, 20.0, -50.0),
                    Vec3::Y,
                    128.0,
                    kind,
                    surface,
                    VfxQuality::Ultra,
                    true,
                    1,
                );
                assert!(!particles.is_empty(), "{kind:?}/{surface:?} empty");
                assert!(life.is_finite() && life > 0.5);
                let fire_count = particles
                    .iter()
                    .filter(|p| p.atlas == SmokeAtlas::Explosion)
                    .count();
                assert!(
                    (2..=14).contains(&fire_count),
                    "{kind:?}: expected compact hero fireball lobe count, got {fire_count}"
                );
                for p in &particles {
                    assert!(p.pos.is_finite() && p.vel.is_finite());
                    assert!(p.lifetime > 0.0 && p.start_size > 0.0 && p.end_size > 0.0);
                }
            }
        }
    }

    #[test]
    fn wall_impact_aligns_spears_outward_along_wall_normal() {
        let wall_normal = Vec3::NEG_X;
        let (particles, _) = build_staged_explosion_particles(
            Vec3::ZERO,
            wall_normal,
            128.0,
            ExplosionKind::Panzerfaust,
            ImpactSurface::Stone,
            VfxQuality::Ultra,
            true,
            7,
        );
        let spears: Vec<_> = particles
            .iter()
            .filter(|p| p.align_dir.length_squared() > 0.5)
            .collect();
        assert!(!spears.is_empty());
        for s in spears {
            assert!(
                s.vel.dot(wall_normal) > 0.0,
                "spear velocity {:?} did not erupt along wall normal",
                s.vel
            );
            assert!(
                s.align_dir.dot(wall_normal) > 0.0,
                "spear align_dir {:?} did not point along wall normal",
                s.align_dir
            );
            if s.atlas != SmokeAtlas::Flame {
                assert!(
                    (s.end_stretch - 1.0).abs() < 1e-4,
                    "dirt spear should relax to unstretched cloud, got {}",
                    s.end_stretch
                );
            }
        }
    }

    #[test]
    fn staged_smoke_and_dust_plumes_never_fall_back_down() {
        for kind in ExplosionKind::ALL {
            let (particles, _) = build_staged_explosion_particles(
                Vec3::ZERO,
                Vec3::Y,
                128.0,
                kind,
                ImpactSurface::Dirt,
                VfxQuality::Ultra,
                true,
                3,
            );
            for p in &particles {
                assert!(
                    p.accel.y >= 0.0,
                    "{kind:?} staged smoke/dust particle has downward gravity {:?}",
                    p.accel
                );
            }
        }
    }
}
