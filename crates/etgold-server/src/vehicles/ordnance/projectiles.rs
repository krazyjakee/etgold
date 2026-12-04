use etgold_net::{EntityState, Trajectory, TrajectoryType};
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_DYNAMITE, WP_GPG40, WP_GRENADE_LAUNCHER, WP_GRENADE_PINEAPPLE, WP_LANDMINE,
    WP_M7, WP_MORTAR_SET, WP_MORTAR2_SET, WP_PANZERFAUST, WP_SATCHEL, WP_SMOKE_BOMB,
    WP_SMOKE_MARKER,
};
use etgold_physics::{
    CONTENTS_MISSILECLIP, CollisionWorld, ENTITYNUM_NONE, ENTITYNUM_WORLD, MASK_SHOT,
    SURF_NOIMPACT, angle_vectors, snap_vector,
};
use glam::Vec3;

use crate::interest::EntityTeam;

pub(in crate::vehicles) const ET_MISSILE: i32 = 3;

/// `EV_GRENADE_BOUNCE` (`eventParm` = footstep surface).
pub(in crate::vehicles) const EV_GRENADE_BOUNCE: i32 = 49;
/// `EV_MISSILE_MISS` (`eventParm` = `DirToByte` normal).
pub(in crate::vehicles) const EV_MISSILE_MISS: i32 = 59;
/// `EV_OBITUARY` (`otherEntityNum` victim, `otherEntityNum2` attacker, `eventParm` MOD).
pub(in crate::vehicles) const EV_OBITUARY: i32 = 68;
/// `EV_MISSILE_MISS_SMALL` (light impact burst, e.g. artillery spotter flare).
pub(in crate::vehicles) const EV_MISSILE_MISS_SMALL: i32 = 87;
/// `EV_MISSILE_MISS_LARGE` (`VERYBIGEXPLOSION` burst for artillery shells and airstrike bombs).
pub(in crate::vehicles) const EV_MISSILE_MISS_LARGE: i32 = 88;

/// `PW_INVULNERABLE` (`ps.powerups[]` index / `es.powerups` bit).
pub(in crate::vehicles) const PW_INVULNERABLE: usize = 1;

/// ET:Legacy `meansOfDeath_t` values used by the Native host.
pub(in crate::vehicles) mod means_of_death {
    pub(in crate::vehicles) const MOD_UNKNOWN: i32 = 0;
    pub(in crate::vehicles) const MOD_MACHINEGUN: i32 = 1;
    pub(in crate::vehicles) const MOD_KNIFE: i32 = 5;
    pub(in crate::vehicles) const MOD_LUGER: i32 = 6;
    pub(in crate::vehicles) const MOD_COLT: i32 = 7;
    pub(in crate::vehicles) const MOD_MP40: i32 = 8;
    pub(in crate::vehicles) const MOD_THOMPSON: i32 = 9;
    pub(in crate::vehicles) const MOD_STEN: i32 = 10;
    pub(in crate::vehicles) const MOD_GARAND: i32 = 11;
    pub(in crate::vehicles) const MOD_SILENCER: i32 = 12;
    pub(in crate::vehicles) const MOD_FG42: i32 = 13;
    pub(in crate::vehicles) const MOD_FG42SCOPE: i32 = 14;
    pub(in crate::vehicles) const MOD_PANZERFAUST: i32 = 15;
    pub(in crate::vehicles) const MOD_GRENADE_LAUNCHER: i32 = 16;
    pub(in crate::vehicles) const MOD_GRENADE_PINEAPPLE: i32 = 18;
    pub(in crate::vehicles) const MOD_DYNAMITE: i32 = 22;
    pub(in crate::vehicles) const MOD_AIRSTRIKE: i32 = 23;
    pub(in crate::vehicles) const MOD_ARTY: i32 = 26;
    pub(in crate::vehicles) const MOD_CRUSH: i32 = 30;
    pub(in crate::vehicles) const MOD_EXPLOSIVE: i32 = 36;
    pub(in crate::vehicles) const MOD_CARBINE: i32 = 37;
    pub(in crate::vehicles) const MOD_KAR98: i32 = 38;
    pub(in crate::vehicles) const MOD_GPG40: i32 = 39;
    pub(in crate::vehicles) const MOD_M7: i32 = 40;
    pub(in crate::vehicles) const MOD_LANDMINE: i32 = 41;
    pub(in crate::vehicles) const MOD_SATCHEL: i32 = 42;
    pub(in crate::vehicles) const MOD_SMOKEBOMB: i32 = 43;
    pub(in crate::vehicles) const MOD_MOBILE_MG42: i32 = 44;
    pub(in crate::vehicles) const MOD_SILENCED_COLT: i32 = 45;
    pub(in crate::vehicles) const MOD_GARAND_SCOPE: i32 = 46;
    pub(in crate::vehicles) const MOD_K43: i32 = 50;
    pub(in crate::vehicles) const MOD_K43_SCOPE: i32 = 51;
    pub(in crate::vehicles) const MOD_MORTAR: i32 = 52;
    pub(in crate::vehicles) const MOD_AKIMBO_COLT: i32 = 53;
    pub(in crate::vehicles) const MOD_AKIMBO_LUGER: i32 = 54;
    pub(in crate::vehicles) const MOD_AKIMBO_SILENCEDCOLT: i32 = 55;
    pub(in crate::vehicles) const MOD_AKIMBO_SILENCEDLUGER: i32 = 56;
    /// Airstrike marker canister going off ("stood on X's airstrike marker").
    pub(in crate::vehicles) const MOD_SMOKEGRENADE: i32 = 57;
    pub(in crate::vehicles) const MOD_KNIFE_KABAR: i32 = 61;
    pub(in crate::vehicles) const MOD_MOBILE_BROWNING: i32 = 62;
    pub(in crate::vehicles) const MOD_MORTAR2: i32 = 63;
    pub(in crate::vehicles) const MOD_BAZOOKA: i32 = 64;
    pub(in crate::vehicles) const MOD_MP34: i32 = 66;
}

use means_of_death::{
    MOD_BAZOOKA, MOD_DYNAMITE, MOD_GPG40, MOD_GRENADE_LAUNCHER, MOD_GRENADE_PINEAPPLE,
    MOD_LANDMINE, MOD_M7, MOD_MORTAR, MOD_MORTAR2, MOD_PANZERFAUST, MOD_SATCHEL, MOD_SMOKEBOMB,
    MOD_SMOKEGRENADE,
};

pub(in crate::vehicles) const MASK_MISSILESHOT: u32 = MASK_SHOT | CONTENTS_MISSILECLIP;

/// `DEFAULT_GRAVITY` used by `BG_EvaluateTrajectory` for `TR_GRAVITY` (independent of `g_gravity`,
/// matching cgame evaluation).
pub(in crate::vehicles) const DEFAULT_GRAVITY: f32 = 800.0;

/// Missiles start this far along their path on the first frame (`MISSILE_PRESTEP_TIME`).
pub(in crate::vehicles) const MISSILE_PRESTEP_TIME_MS: i32 = 50;

/// Missiles / charges one client may have alive at once.
pub(in crate::vehicles) const MAX_ORDNANCE_PER_CLIENT: usize = 12;
/// `team_maxLandmines`.
pub(in crate::vehicles) const MAX_LANDMINES_PER_TEAM: usize = 10;

/// Hand-grenade (and smoke / charge) collision box (`fire_grenade`).
pub(in crate::vehicles) const GRENADE_MINS: Vec3 = Vec3::new(-4.0, -4.0, 0.0);
pub(in crate::vehicles) const GRENADE_MAXS: Vec3 = Vec3::new(4.0, 4.0, 6.0);

const WORLD_FLOOR_Z: f32 = -65_536.0;

/// Re-base flying bodies periodically so the interest grid follows long mortar / rocket flights.
pub(super) const REBASE_INTERVAL_MS: i32 = 500;

/// Reflected normal speed below which a body on a walkable plane settles instead of micro-hopping.
const MIN_BOUNCE_NORMAL_SPEED: f32 = 45.0;

/// Surface restitution, tangential friction, and settling threshold for a bouncing body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct BounceProfile {
    pub restitution: f32,
    pub friction: f32,
    pub stop_speed: f32,
}

/// How a piece of ordnance moves, arms and detonates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum OrdnanceKind {
    Grenade,
    RifleGrenade,
    Rocket,
    MortarShell,
    Dynamite,
    Satchel,
    Landmine,
    SmokeMarker,
    SmokeBomb,
    Spotter,
    SpotterShell,
    ArtilleryShell,
    /// Tank main cannon high-velocity ballistic shell (`TR_GRAVITY`, explodes on impact).
    TankShell,
}

/// Muzzle speed (Quake units/sec) of a Native Tank main cannon projectile (`~200 m/s`).
///
/// Twice the original `3200` so the `TR_GRAVITY` arc drops a quarter as much
/// (`0.5 * DEFAULT_GRAVITY * (range / speed)^2`): ~10u at 1000u, ~39u at 2000u, ~156u at 4000u.
pub(in crate::vehicles) const TANK_SHELL_SPEED: f32 = 6_400.0;

impl OrdnanceKind {
    /// `EF_BOUNCE | EF_BOUNCE_HALF` in the weapFireTable (`G_BounceMissile`): grenades, rifle
    /// grenades, charges and canisters bounce; everything else explodes on impact.
    pub(in crate::vehicles) const fn bounces(self) -> bool {
        match self {
            Self::Grenade
            | Self::RifleGrenade
            | Self::Dynamite
            | Self::Satchel
            | Self::Landmine
            | Self::SmokeMarker
            | Self::SmokeBomb => true,
            Self::Rocket
            | Self::MortarShell
            | Self::Spotter
            | Self::SpotterShell
            | Self::ArtilleryShell
            | Self::TankShell => false,
        }
    }

    /// `WEAPON_FIRING_MODE_THROWABLE` (`MissileGroundCheck`, "ignore body" once stopped).
    pub(in crate::vehicles) const fn throwable(self) -> bool {
        matches!(
            self,
            Self::Grenade
                | Self::Dynamite
                | Self::Satchel
                | Self::Landmine
                | Self::SmokeMarker
                | Self::SmokeBomb
        )
    }

    /// `CONTENTS_CORPSE` charges (dynamite, satchel, landmine) never fly through the sky.
    pub(in crate::vehicles) const fn corpse_contents(self) -> bool {
        matches!(self, Self::Dynamite | Self::Satchel | Self::Landmine)
    }

    pub(in crate::vehicles) const fn bounds(self) -> (Vec3, Vec3) {
        match self {
            Self::Rocket
            | Self::RifleGrenade
            | Self::MortarShell
            | Self::Spotter
            | Self::SpotterShell
            | Self::ArtilleryShell
            | Self::TankShell => (Vec3::ZERO, Vec3::ZERO),
            _ => (GRENADE_MINS, GRENADE_MAXS),
        }
    }
}

/// Static ET:Legacy parameters of an explosive weapon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct OrdnanceSpec {
    pub kind: OrdnanceKind,
    pub weapon: i32,
    pub splash_damage: i32,
    pub splash_radius: f32,
    pub means_of_death: i32,
}

pub(super) const fn spec(
    kind: OrdnanceKind,
    weapon: i32,
    splash_damage: i32,
    splash_radius: f32,
    means_of_death: i32,
) -> OrdnanceSpec {
    OrdnanceSpec {
        kind,
        weapon,
        splash_damage,
        splash_radius,
        means_of_death,
    }
}

/// [`OrdnanceSpec`] of an explosive / thrown weapon (`G_GetWeaponDamage`), `None` for bullets and tools.
pub(in crate::vehicles) const fn ordnance_spec(weapon: i32) -> Option<OrdnanceSpec> {
    use OrdnanceKind::{
        Dynamite, Grenade, Landmine, MortarShell, RifleGrenade, Rocket, Satchel, SmokeBomb,
        SmokeMarker,
    };
    Some(match weapon {
        WP_GRENADE_LAUNCHER => spec(Grenade, weapon, 250, 250.0, MOD_GRENADE_LAUNCHER),
        WP_GRENADE_PINEAPPLE => spec(Grenade, weapon, 250, 250.0, MOD_GRENADE_PINEAPPLE),
        WP_GPG40 => spec(RifleGrenade, weapon, 250, 250.0, MOD_GPG40),
        WP_M7 => spec(RifleGrenade, weapon, 250, 250.0, MOD_M7),
        WP_PANZERFAUST => spec(Rocket, weapon, 400, 300.0, MOD_PANZERFAUST),
        WP_BAZOOKA => spec(Rocket, weapon, 400, 300.0, MOD_BAZOOKA),
        WP_MORTAR_SET => spec(MortarShell, weapon, 400, 400.0, MOD_MORTAR),
        WP_MORTAR2_SET => spec(MortarShell, weapon, 400, 400.0, MOD_MORTAR2),
        WP_DYNAMITE => spec(Dynamite, weapon, 400, 400.0, MOD_DYNAMITE),
        WP_SATCHEL => spec(Satchel, weapon, 250, 250.0, MOD_SATCHEL),
        // bg_misc.c weaponTable WP_LANDMINE: splashDamage 250, splashRadius 250.
        WP_LANDMINE => spec(Landmine, weapon, 250, 250.0, MOD_LANDMINE),
        // weaponTable WP_SMOKE_MARKER: the canister itself goes off with 140 / 140 once the
        // airstrike has been called (`G_ExplodeMissile`, MOD_SMOKEGRENADE).
        WP_SMOKE_MARKER => spec(SmokeMarker, weapon, 140, 140.0, MOD_SMOKEGRENADE),
        WP_SMOKE_BOMB => spec(SmokeBomb, weapon, 0, 0.0, MOD_SMOKEBOMB),
        _ => return None,
    })
}

/// Armoured hulls (the tank) take half damage from infantry explosive splash; soft trucks take full.
pub(in crate::vehicles) const ARMORED_HULL_EXPLOSIVE_SCALE: f32 = 0.5;

/// Networked motion of a body (`trajectory_t`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct Path {
    pub tr_type: TrajectoryType,
    pub time: i32,
    pub base: Vec3,
    pub delta: Vec3,
}

impl Path {
    pub(in crate::vehicles) const fn stationary(at: Vec3, time: i32) -> Self {
        Self {
            tr_type: TrajectoryType::Stationary,
            time,
            base: at,
            delta: Vec3::ZERO,
        }
    }

    pub(in crate::vehicles) const fn linear(base: Vec3, delta: Vec3, time: i32) -> Self {
        Self {
            tr_type: TrajectoryType::Linear,
            time,
            base,
            delta,
        }
    }

    pub(in crate::vehicles) const fn gravity(base: Vec3, delta: Vec3, time: i32) -> Self {
        Self {
            tr_type: TrajectoryType::Gravity,
            time,
            base,
            delta,
        }
    }

    pub(in crate::vehicles) fn is_moving(&self) -> bool {
        self.tr_type != TrajectoryType::Stationary
    }

    pub(in crate::vehicles) fn position(&self, at_ms: i32) -> Vec3 {
        let dt = at_ms.saturating_sub(self.time) as f32 * 0.001;
        match self.tr_type {
            TrajectoryType::Linear => self.base + self.delta * dt,
            TrajectoryType::Gravity => {
                let mut p = self.base + self.delta * dt;
                p.z -= 0.5 * DEFAULT_GRAVITY * dt * dt;
                p
            }
            _ => self.base,
        }
    }

    pub(in crate::vehicles) fn velocity(&self, at_ms: i32) -> Vec3 {
        let dt = at_ms.saturating_sub(self.time) as f32 * 0.001;
        match self.tr_type {
            TrajectoryType::Linear => self.delta,
            TrajectoryType::Gravity => self.delta - Vec3::new(0.0, 0.0, DEFAULT_GRAVITY * dt),
            _ => Vec3::ZERO,
        }
    }

    pub(in crate::vehicles) fn to_wire(self) -> Trajectory {
        Trajectory {
            tr_type: self.tr_type,
            tr_type_raw: self.tr_type.as_i32(),
            tr_time: self.time,
            tr_duration: 0,
            tr_base: self.base,
            tr_delta: self.delta,
        }
    }
}

/// `bytedirs[NUMVERTEXNORMALS]` (`q_math.c`): the 162 unit normals shared by `DirToByte` and
/// cgame `ByteToDir`.
const BYTEDIRS: [[f32; 3]; 162] = [
    [-0.525731, 0.000000, 0.850651],
    [-0.442863, 0.238856, 0.864188],
    [-0.295242, 0.000000, 0.955423],
    [-0.309017, 0.500000, 0.809017],
    [-0.162460, 0.262866, 0.951056],
    [0.000000, 0.000000, 1.000000],
    [0.000000, 0.850651, 0.525731],
    [-0.147621, 0.716567, 0.681718],
    [0.147621, 0.716567, 0.681718],
    [0.000000, 0.525731, 0.850651],
    [0.309017, 0.500000, 0.809017],
    [0.525731, 0.000000, 0.850651],
    [0.295242, 0.000000, 0.955423],
    [0.442863, 0.238856, 0.864188],
    [0.162460, 0.262866, 0.951056],
    [-0.681718, 0.147621, 0.716567],
    [-0.809017, 0.309017, 0.500000],
    [-0.587785, 0.425325, 0.688191],
    [-0.850651, 0.525731, 0.000000],
    [-0.864188, 0.442863, 0.238856],
    [-0.716567, 0.681718, 0.147621],
    [-0.688191, 0.587785, 0.425325],
    [-0.500000, 0.809017, 0.309017],
    [-0.238856, 0.864188, 0.442863],
    [-0.425325, 0.688191, 0.587785],
    [-0.716567, 0.681718, -0.147621],
    [-0.500000, 0.809017, -0.309017],
    [-0.525731, 0.850651, 0.000000],
    [0.000000, 0.850651, -0.525731],
    [-0.238856, 0.864188, -0.442863],
    [0.000000, 0.955423, -0.295242],
    [-0.262866, 0.951056, -0.162460],
    [0.000000, 1.000000, 0.000000],
    [0.000000, 0.955423, 0.295242],
    [-0.262866, 0.951056, 0.162460],
    [0.238856, 0.864188, 0.442863],
    [0.262866, 0.951056, 0.162460],
    [0.500000, 0.809017, 0.309017],
    [0.238856, 0.864188, -0.442863],
    [0.262866, 0.951056, -0.162460],
    [0.500000, 0.809017, -0.309017],
    [0.850651, 0.525731, 0.000000],
    [0.716567, 0.681718, 0.147621],
    [0.716567, 0.681718, -0.147621],
    [0.525731, 0.850651, 0.000000],
    [0.425325, 0.688191, 0.587785],
    [0.864188, 0.442863, 0.238856],
    [0.688191, 0.587785, 0.425325],
    [0.809017, 0.309017, 0.500000],
    [0.681718, 0.147621, 0.716567],
    [0.587785, 0.425325, 0.688191],
    [0.955423, 0.295242, 0.000000],
    [1.000000, 0.000000, 0.000000],
    [0.951056, 0.162460, 0.262866],
    [0.850651, -0.525731, 0.000000],
    [0.955423, -0.295242, 0.000000],
    [0.864188, -0.442863, 0.238856],
    [0.951056, -0.162460, 0.262866],
    [0.809017, -0.309017, 0.500000],
    [0.681718, -0.147621, 0.716567],
    [0.850651, 0.000000, 0.525731],
    [0.864188, 0.442863, -0.238856],
    [0.809017, 0.309017, -0.500000],
    [0.951056, 0.162460, -0.262866],
    [0.525731, 0.000000, -0.850651],
    [0.681718, 0.147621, -0.716567],
    [0.681718, -0.147621, -0.716567],
    [0.850651, 0.000000, -0.525731],
    [0.809017, -0.309017, -0.500000],
    [0.864188, -0.442863, -0.238856],
    [0.951056, -0.162460, -0.262866],
    [0.147621, 0.716567, -0.681718],
    [0.309017, 0.500000, -0.809017],
    [0.425325, 0.688191, -0.587785],
    [0.442863, 0.238856, -0.864188],
    [0.587785, 0.425325, -0.688191],
    [0.688191, 0.587785, -0.425325],
    [-0.147621, 0.716567, -0.681718],
    [-0.309017, 0.500000, -0.809017],
    [0.000000, 0.525731, -0.850651],
    [-0.525731, 0.000000, -0.850651],
    [-0.442863, 0.238856, -0.864188],
    [-0.295242, 0.000000, -0.955423],
    [-0.162460, 0.262866, -0.951056],
    [0.000000, 0.000000, -1.000000],
    [0.295242, 0.000000, -0.955423],
    [0.162460, 0.262866, -0.951056],
    [-0.442863, -0.238856, -0.864188],
    [-0.309017, -0.500000, -0.809017],
    [-0.162460, -0.262866, -0.951056],
    [0.000000, -0.850651, -0.525731],
    [-0.147621, -0.716567, -0.681718],
    [0.147621, -0.716567, -0.681718],
    [0.000000, -0.525731, -0.850651],
    [0.309017, -0.500000, -0.809017],
    [0.442863, -0.238856, -0.864188],
    [0.162460, -0.262866, -0.951056],
    [0.238856, -0.864188, -0.442863],
    [0.500000, -0.809017, -0.309017],
    [0.425325, -0.688191, -0.587785],
    [0.716567, -0.681718, -0.147621],
    [0.688191, -0.587785, -0.425325],
    [0.587785, -0.425325, -0.688191],
    [0.000000, -0.955423, -0.295242],
    [0.000000, -1.000000, 0.000000],
    [0.262866, -0.951056, -0.162460],
    [0.000000, -0.850651, 0.525731],
    [0.000000, -0.955423, 0.295242],
    [0.238856, -0.864188, 0.442863],
    [0.262866, -0.951056, 0.162460],
    [0.500000, -0.809017, 0.309017],
    [0.716567, -0.681718, 0.147621],
    [0.525731, -0.850651, 0.000000],
    [-0.238856, -0.864188, -0.442863],
    [-0.500000, -0.809017, -0.309017],
    [-0.262866, -0.951056, -0.162460],
    [-0.850651, -0.525731, 0.000000],
    [-0.716567, -0.681718, -0.147621],
    [-0.716567, -0.681718, 0.147621],
    [-0.525731, -0.850651, 0.000000],
    [-0.500000, -0.809017, 0.309017],
    [-0.238856, -0.864188, 0.442863],
    [-0.262866, -0.951056, 0.162460],
    [-0.864188, -0.442863, 0.238856],
    [-0.809017, -0.309017, 0.500000],
    [-0.688191, -0.587785, 0.425325],
    [-0.681718, -0.147621, 0.716567],
    [-0.442863, -0.238856, 0.864188],
    [-0.587785, -0.425325, 0.688191],
    [-0.309017, -0.500000, 0.809017],
    [-0.147621, -0.716567, 0.681718],
    [-0.425325, -0.688191, 0.587785],
    [-0.162460, -0.262866, 0.951056],
    [0.442863, -0.238856, 0.864188],
    [0.162460, -0.262866, 0.951056],
    [0.309017, -0.500000, 0.809017],
    [0.147621, -0.716567, 0.681718],
    [0.000000, -0.525731, 0.850651],
    [0.425325, -0.688191, 0.587785],
    [0.587785, -0.425325, 0.688191],
    [0.688191, -0.587785, 0.425325],
    [-0.955423, 0.295242, 0.000000],
    [-0.951056, 0.162460, 0.262866],
    [-1.000000, 0.000000, 0.000000],
    [-0.850651, 0.000000, 0.525731],
    [-0.955423, -0.295242, 0.000000],
    [-0.951056, -0.162460, 0.262866],
    [-0.864188, 0.442863, -0.238856],
    [-0.951056, 0.162460, -0.262866],
    [-0.809017, 0.309017, -0.500000],
    [-0.864188, -0.442863, -0.238856],
    [-0.951056, -0.162460, -0.262866],
    [-0.809017, -0.309017, -0.500000],
    [-0.681718, 0.147621, -0.716567],
    [-0.681718, -0.147621, -0.716567],
    [-0.850651, 0.000000, -0.525731],
    [-0.688191, 0.587785, -0.425325],
    [-0.587785, 0.425325, -0.688191],
    [-0.425325, 0.688191, -0.587785],
    [-0.425325, -0.688191, -0.587785],
    [-0.587785, -0.425325, -0.688191],
    [-0.688191, -0.587785, -0.425325],
];

/// `DirToByte` (`q_math.c`): nearest `bytedirs` index for `dir` (`+Z` = 5 for degenerate input).
pub(in crate::vehicles) fn dir_to_byte(dir: Vec3) -> i32 {
    if !dir.is_finite() || dir.length_squared() <= 1e-12 {
        return 5;
    }
    let mut best = 5usize;
    let mut best_dot = f32::NEG_INFINITY;
    for (i, d) in BYTEDIRS.iter().enumerate() {
        let dot = dir.x * d[0] + dir.y * d[1] + dir.z * d[2];
        if dot > best_dot {
            best_dot = dot;
            best = i;
        }
    }
    best as i32
}

fn normalize180(angle: f32) -> f32 {
    let a = angle.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

/// Launch of a thrown or fired body: collision-checked start and prestepped trajectory.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct Launch {
    pub start: Vec3,
    pub path: Path,
}

fn clear_launch_spot(
    world: &dyn CollisionWorld,
    from: Vec3,
    wanted: Vec3,
    mins: Vec3,
    maxs: Vec3,
) -> Vec3 {
    let tr = world.trace_world_and_entities(
        from,
        wanted,
        mins,
        maxs,
        ENTITYNUM_NONE,
        MASK_MISSILESHOT,
        false,
    );
    if tr.start_solid || tr.all_solid {
        from
    } else if tr.fraction < 1.0 {
        // Back off one unit so the first sweep does not start embedded in the surface.
        let back = (from - tr.end_pos).normalize_or_zero();
        tr.end_pos + back
    } else {
        wanted
    }
}

/// Launch `kind` from `eye` along `view_angles` at `now`; returns `None` for non-finite inputs.
pub(in crate::vehicles) fn launch(
    kind: OrdnanceKind,
    eye: Vec3,
    view_angles: Vec3,
    now: i32,
    world: &dyn CollisionWorld,
) -> Option<Launch> {
    if !eye.is_finite() || !view_angles.is_finite() {
        return None;
    }
    let (mins, maxs) = kind.bounds();
    let t0 = now.saturating_sub(MISSILE_PRESTEP_TIME_MS);
    let launch = match kind {
        OrdnanceKind::Rocket => {
            let (forward, _, _) = angle_vectors(view_angles);
            let forward = forward.normalize_or_zero();
            let start = clear_launch_spot(world, eye, eye + forward * 16.0, mins, maxs);
            let mut delta = forward * 2500.0;
            snap_vector(&mut delta);
            Launch {
                start,
                path: Path::linear(start, delta, t0),
            }
        }
        OrdnanceKind::RifleGrenade => {
            let (forward, _, _) = angle_vectors(view_angles);
            let forward = forward.normalize_or_zero();
            let start = clear_launch_spot(world, eye, eye + forward * 32.0, mins, maxs);
            let mut delta = forward * 2000.0;
            snap_vector(&mut delta);
            Launch {
                start,
                path: Path::gravity(start, delta, t0),
            }
        }
        OrdnanceKind::MortarShell => {
            let mut angles = view_angles;
            angles.x = normalize180(angles.x) - 60.0;
            let (forward, _, _) = angle_vectors(angles);
            let start = clear_launch_spot(world, eye, eye + forward * 32.0, mins, maxs);
            let mut delta = Vec3::new(
                forward.x * 3000.0 * 1.1,
                forward.y * 3000.0 * 1.1,
                forward.z * 1500.0 * 1.1,
            );
            snap_vector(&mut delta);
            Launch {
                start,
                path: Path::gravity(start, delta, t0),
            }
        }
        OrdnanceKind::Spotter | OrdnanceKind::SpotterShell | OrdnanceKind::ArtilleryShell => {
            Launch {
                start: eye,
                path: Path::stationary(eye, now),
            }
        }
        _ => {
            // Underhand / overhand toss matching `weapon_grenadelauncher_fire`.
            let pitch_deg = normalize180(view_angles.x);
            let (mut forward, _, _) = angle_vectors(view_angles);
            let pitch_mult = if pitch_deg >= 0.0 {
                forward.z += 0.5;
                1.3
            } else {
                let p = 1.0 - (-pitch_deg).min(30.0) / 30.0;
                forward.z += p * 0.5;
                p * 0.3 + 1.0
            };
            let forward = forward.normalize_or_zero();
            let mut up = ((-pitch_deg).clamp(-50.0, 50.0) / 100.0 + 0.5).max(0.1);
            up *= match kind {
                OrdnanceKind::Grenade | OrdnanceKind::SmokeMarker | OrdnanceKind::SmokeBomb => {
                    900.0
                }
                _ => 400.0,
            };
            up *= pitch_mult;
            let mut wanted = eye + forward * 16.0;
            wanted.z -= 8.0;
            snap_vector(&mut wanted);
            let start = clear_launch_spot(world, eye, wanted, mins, maxs);
            let mut delta = forward * up;
            snap_vector(&mut delta);
            Launch {
                start,
                path: Path::gravity(start, delta, t0),
            }
        }
    };
    launch.start.is_finite().then_some(launch)
}

/// A live missile, charge or canister.
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct LiveOrdnance {
    pub entity_num: i32,
    pub spec: OrdnanceSpec,
    pub owner: i32,
    pub team: EntityTeam,
    pub pass_entity: i32,
    pub path: Path,
    pub origin: Vec3,
    pub last_step_ms: i32,
    pub spawned_ms: i32,
    pub fuse_at_ms: Option<i32>,
    pub expire_at_ms: i32,
    pub armed: bool,
    pub armed_at_ms: i32,
    pub progress: i32,
    pub triggered: bool,
    /// Landmine: level time of `LandMineTrigger` (`s.time` while triggered).
    pub triggered_at_ms: i32,
    /// Landmine: revealed to the enemy by covert ops binoculars (`s.modelindex2`).
    pub spotted: bool,
    /// Landmine: covert ops spotting progress, +50 per spotting pass up to 250 (`count2`).
    pub spot_progress: i32,
    /// Landmine: covert ops currently spotting it and the level time of that pass
    /// (`s.density - 1`, `missionLevel`).
    pub spotter: Option<(i32, i32)>,
    pub strike_called: bool,
    pub thrower_origin: Vec3,
    pub smoke_since_ms: Option<i32>,
    pub spotter_expire_at_ms: i32,
    pub last_bounce_event_ms: i32,
    /// G_RunMissile `count`: went through a sky surface and flies above the skybox.
    pub in_sky: bool,
    /// `s.groundEntityNum` for G_BounceMissile (`ENTITYNUM_WORLD` after a world floor bounce).
    pub ground_entity: i32,
    /// "ignore body": a stopped throwable no longer collides with players.
    pub bodies_ignored: bool,
    /// G_RunMissile `count2` for mortar shells: `0` not yet descending under a high sky, `1`
    /// descending (whistle armed), `2` `EV_MISSILE_FALLING` sent.
    pub fall_stage: u8,
    pub event_sequence: i32,
    pub events: [i32; 4],
    pub event_parms: [i32; 4],
}

impl LiveOrdnance {
    pub(in crate::vehicles) fn new(
        entity_num: i32,
        spec: OrdnanceSpec,
        owner: i32,
        team: EntityTeam,
        launch: Launch,
        now: i32,
    ) -> Self {
        Self {
            entity_num,
            spec,
            owner,
            team,
            pass_entity: ENTITYNUM_NONE,
            path: launch.path,
            origin: launch.start,
            last_step_ms: now,
            spawned_ms: now,
            fuse_at_ms: None,
            expire_at_ms: now.saturating_add(10_000),
            armed: false,
            armed_at_ms: 0,
            progress: 0,
            triggered: false,
            triggered_at_ms: 0,
            spotted: false,
            spot_progress: 0,
            spotter: None,
            strike_called: false,
            thrower_origin: launch.start,
            smoke_since_ms: None,
            spotter_expire_at_ms: 0,
            last_bounce_event_ms: i32::MIN / 2,
            in_sky: false,
            ground_entity: ENTITYNUM_NONE,
            bodies_ignored: false,
            fall_stage: 0,
            event_sequence: 0,
            events: [0; 4],
            event_parms: [0; 4],
        }
    }

    pub(in crate::vehicles) fn push_event(&mut self, event: i32, parm: i32) {
        let slot = (self.event_sequence as usize) & 3;
        self.events[slot] = event;
        self.event_parms[slot] = parm;
        self.event_sequence = (self.event_sequence + 1) & 0xff;
    }

    /// Current smoke radius of a smoking canister (`effect1Time`), `0` when not smoking.
    pub(in crate::vehicles) fn smoke_radius(&self, now: i32) -> i32 {
        let Some(since) = self.smoke_since_ms else {
            return 0;
        };
        let age = now.saturating_sub(since).max(0) as f32;
        // Grows 16 -> 640 over 2 s, holds, then thins out over the last 4 s of its life.
        let grow = (16.0 + age / 2_000.0 * 624.0).min(640.0);
        let left = self.expire_at_ms.saturating_sub(now).max(0) as f32;
        let fade = (left / 4_000.0).min(1.0);
        ((grow * fade) as i32).max(if fade > 0.0 { 17 } else { 0 })
    }

    /// `s.density - 1`: the covert ops spotting this landmine, until `G_LandmineThink` (200 ms) or
    /// `LandminePostThink` (5 s, triggered mines) times it out.
    pub(in crate::vehicles) fn landmine_spotter(&self, now: i32) -> Option<i32> {
        let (client, at_ms) = self.spotter?;
        let window = if self.triggered { 5_000 } else { 200 };
        (now.saturating_sub(at_ms) <= window).then_some(client)
    }

    /// `G_LandmineSnapshotCallback`: an armed, untriggered and unspotted landmine is hidden from
    /// the enemy team (triggered and spotted mines drop the callback and go to everyone).
    pub(in crate::vehicles) fn landmine_hidden_from_enemies(&self) -> bool {
        self.spec.kind == OrdnanceKind::Landmine && self.armed && !self.triggered && !self.spotted
    }

    pub(in crate::vehicles) fn entity_state(&self, team_wire: i32, now: i32) -> EntityState {
        let mut es = EntityState {
            number: self.entity_num,
            e_type: ET_MISSILE,
            weapon: self.spec.weapon,
            client_num: self.owner,
            team_num: team_wire,
            ground_entity_num: if self.path.is_moving() {
                ENTITYNUM_NONE
            } else {
                ENTITYNUM_WORLD
            },
            event_sequence: self.event_sequence,
            events: self.events,
            event_parms: self.event_parms,
            ..Default::default()
        };
        es.pos = self.path.to_wire();
        es.origin = self.origin;
        if matches!(
            self.spec.kind,
            OrdnanceKind::Rocket | OrdnanceKind::TankShell
        ) {
            let d = self.path.velocity(now);
            if d.length_squared() > 1e-4 {
                let yaw = d.y.atan2(d.x).to_degrees();
                let pitch = -d.z.atan2(d.x.hypot(d.y)).to_degrees();
                es.apos.tr_base = Vec3::new(pitch, yaw, 0.0);
            }
        }
        es.time = self.spawned_ms;
        match self.spec.kind {
            OrdnanceKind::Dynamite => {
                // Unarmed charges carry `teamNum + 4` in ET's wire encoding.
                if self.armed {
                    es.effect1_time = self.armed_at_ms.max(1);
                } else {
                    es.team_num = team_wire + 4;
                }
            }
            OrdnanceKind::Landmine => {
                es.effect1_time = if self.triggered {
                    2
                } else {
                    i32::from(self.armed)
                };
                // `LandMineTrigger`: "communicate trigger time to client".
                if self.triggered {
                    es.time = self.triggered_at_ms;
                }
                es.modelindex2 = i32::from(self.spotted);
                es.density = self.landmine_spotter(now).map_or(0, |client| client + 1);
                if !self.armed {
                    es.team_num = team_wire + 4;
                }
            }
            OrdnanceKind::SmokeBomb => es.effect1_time = self.smoke_radius(now),
            _ => {}
        }
        es
    }
}

/// Player hit volume for impact-fused projectiles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct PlayerBody {
    pub client: i32,
    pub mins: Vec3,
    pub maxs: Vec3,
}

/// Result of advancing a body for one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) enum Motion {
    Moving,
    Bounced {
        surface_flags: u32,
        impact_speed: f32,
    },
    Stopped {
        surface_flags: u32,
        impact_speed: f32,
    },
    Impact {
        pos: Vec3,
        normal: Vec3,
        hit_entity: i32,
    },
    Lost,
}

/// `G_RunMissile` / `G_RunItem` sweep from `*origin` to `path.position(now)`.
#[allow(clippy::too_many_arguments)]
pub(in crate::vehicles) fn step_body(
    path: &mut Path,
    origin: &mut Vec3,
    last_ms: &mut i32,
    now: i32,
    (mins, maxs): (Vec3, Vec3),
    bounce: Option<BounceProfile>,
    world: &dyn CollisionWorld,
    bodies: &[PlayerBody],
    ignore_client: i32,
    pass_entity: i32,
) -> Motion {
    let prev_ms = *last_ms;
    *last_ms = now;
    if !path.is_moving() || now <= prev_ms {
        return Motion::Moving;
    }
    let target = path.position(now);
    if !target.is_finite() || !origin.is_finite() || target.z < WORLD_FLOOR_Z {
        return Motion::Lost;
    }
    let tr = world.trace_world_and_entities(
        *origin,
        target,
        mins,
        maxs,
        pass_entity,
        MASK_MISSILESHOT,
        false,
    );
    let seg = target - *origin;
    let seg_len = seg.length();
    let dir = if seg_len > 1e-4 {
        seg / seg_len
    } else {
        Vec3::NEG_Z
    };

    if bounce.is_none() && seg_len > 1e-4 {
        let max_t = if tr.start_solid {
            0.0
        } else {
            seg_len * tr.fraction
        };
        let mut best: Option<(f32, i32)> = None;
        for body in bodies {
            if body.client == ignore_client {
                continue;
            }
            if let Some(t) = crate::vehicles::ray_aabb_distance(
                *origin,
                dir,
                body.mins - maxs,
                body.maxs - mins,
                max_t,
            ) && best.is_none_or(|(b, _)| t < b)
            {
                best = Some((t, body.client));
            }
        }
        if let Some((t, client)) = best {
            let pos = *origin + dir * t;
            *origin = pos;
            return Motion::Impact {
                pos,
                normal: -dir,
                hit_entity: client,
            };
        }
    }

    if tr.start_solid || tr.all_solid {
        if bounce.is_none() {
            return Motion::Impact {
                pos: *origin,
                normal: -dir,
                hit_entity: tr.entity_num,
            };
        }
        *path = Path::stationary(*origin, now);
        return Motion::Stopped {
            surface_flags: tr.surface_flags,
            impact_speed: 0.0,
        };
    }
    if tr.fraction >= 1.0 {
        *origin = target;
        if now.saturating_sub(path.time) >= REBASE_INTERVAL_MS {
            *path = Path {
                base: target,
                delta: path.velocity(now),
                time: now,
                ..*path
            };
        }
        return Motion::Moving;
    }
    if tr.surface_flags & SURF_NOIMPACT != 0 {
        return Motion::Lost;
    }
    let Some(profile) = bounce else {
        *origin = tr.end_pos;
        return Motion::Impact {
            pos: tr.end_pos,
            normal: tr.plane_normal,
            hit_entity: tr.entity_num,
        };
    };

    // Decompose velocity at hit time so restitution and friction damp independently without
    // teleporting `+n` off the plane (which would inject gravity energy and micro-bounce).
    let hit_ms = prev_ms + ((now - prev_ms) as f32 * tr.fraction) as i32;
    let n = if tr.plane_normal.is_finite() && tr.plane_normal.length_squared() > 1e-6 {
        tr.plane_normal.normalize()
    } else {
        Vec3::Z
    };
    let vel = path.velocity(hit_ms);
    let vn = vel.dot(n);
    let impact_speed = (-vn).max(0.0);
    let vt = vel - n * vn;
    let mut out_n = impact_speed * profile.restitution;
    let mut out_t = vt * profile.friction;

    if n.z > 0.2 && out_n < MIN_BOUNCE_NORMAL_SPEED {
        out_n = 0.0;
        out_t *= 0.6;
        let rest_threshold = if n.z > 0.5 {
            profile.stop_speed * 1.4
        } else {
            profile.stop_speed
        };
        if out_t.length_squared() < rest_threshold * rest_threshold {
            *origin = tr.end_pos;
            *path = Path::stationary(tr.end_pos, now);
            return Motion::Stopped {
                surface_flags: tr.surface_flags,
                impact_speed,
            };
        }
    }

    let reflected = out_t + n * out_n;
    if !reflected.is_finite() {
        return Motion::Lost;
    }
    let base = tr.end_pos;
    *origin = base;
    let mut delta = reflected;
    snap_vector(&mut delta);
    *path = Path::gravity(base, delta, now);
    if out_n <= 0.0 {
        Motion::Moving
    } else {
        Motion::Bounced {
            surface_flags: tr.surface_flags,
            impact_speed,
        }
    }
}

/// `true` when nothing solid supports a resting body at `origin`.
pub(in crate::vehicles) fn unsupported(
    world: &dyn CollisionWorld,
    origin: Vec3,
    (mins, maxs): (Vec3, Vec3),
) -> bool {
    let tr = world.trace_world_and_entities(
        origin,
        origin - Vec3::new(0.0, 0.0, 2.0),
        mins,
        maxs,
        ENTITYNUM_NONE,
        MASK_MISSILESHOT,
        false,
    );
    !tr.start_solid && tr.fraction >= 1.0
}
