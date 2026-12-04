//! Server-side ordnance for the Native host (#137): ET:Legacy explosive projectiles and placed
//! charges, medic / field ops packs, delayed fire-support strikes and the transient event
//! entities that carry explosions, obituaries and revives to clients.
//!
//! Everything here is plain data plus deterministic motion (`BG_EvaluateTrajectory` with
//! `DEFAULT_GRAVITY`, `G_RunMissile` / `G_BounceMissile` / `G_RunItem` sweeps) in id Tech 3 Z-up
//! units. Entities are networked with the ET:Legacy numbering the ETGold cgame uses for an
//! `etgold_profile native` server (`ET_MISSILE` / `ET_ITEM` / `ET_EVENTS + event`), so the stock
//! missile models, trails, explosions, item models, kill feed and revive sound all apply.
//!
//! Untrusted inputs (view angles, positions) are finite-checked; slot allocation never panics
//! and simply refuses when the entity range is exhausted.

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

/// `ET_ITEM`.
pub(super) const ET_ITEM: i32 = 2;
/// `ET_MISSILE`.
pub(super) const ET_MISSILE: i32 = 3;
/// ET:Legacy `ET_AIRSTRIKE_PLANE` (bomber flying over an airstrike run).
pub(super) const ET_AIRSTRIKE_PLANE: i32 = 61;
/// ET:Legacy `ET_EVENTS` (temp entities are `ET_EVENTS + event`).
pub(super) const ET_EVENTS: i32 = 62;

/// `EV_ITEM_PICKUP` (`eventParm` = `bg_itemlist` index).
pub(super) const EV_ITEM_PICKUP: i32 = 28;
/// `EV_GRENADE_BOUNCE` (`eventParm` = footstep surface).
pub(super) const EV_GRENADE_BOUNCE: i32 = 49;
/// `EV_GENERAL_SOUND` (`eventParm` = ET:Legacy cached game-sound index).
pub(super) const EV_GENERAL_SOUND: i32 = 50;
/// `EV_MISSILE_MISS` (`eventParm` = `DirToByte` normal).
pub(super) const EV_MISSILE_MISS: i32 = 59;
/// `EV_OBITUARY` (`otherEntityNum` victim, `otherEntityNum2` attacker, `eventParm` MOD).
pub(super) const EV_OBITUARY: i32 = 68;
/// `EV_MISSILE_MISS_SMALL` (light impact burst, e.g. artillery spotter flare).
pub(super) const EV_MISSILE_MISS_SMALL: i32 = 87;
/// `EV_ARTYMESSAGE` (`density`: 0 denied, 1 abort, 2 firing; `SVF_SINGLECLIENT`).
pub(super) const EV_ARTYMESSAGE: i32 = 125;
/// `EV_AIRSTRIKEMESSAGE` (`density`: 0 denied, 1 abort, 2 firing; `SVF_SINGLECLIENT`).
pub(super) const EV_AIRSTRIKEMESSAGE: i32 = 126;
/// `EV_MISSILE_FALLING` (incoming artillery / mortar shell whistle).
pub(super) const EV_MISSILE_FALLING: i32 = 131;
/// `EV_PLAYER_REVIVE` (`clientNum` = reviver).
pub(super) const EV_PLAYER_REVIVE: i32 = 133;

/// ET:Legacy `GAMESOUND_WPN_AIRSTRIKE_PLANE` (`sound/weapons/airstrike/airstrike_plane.wav`).
pub(super) const GAMESOUND_WPN_AIRSTRIKE_PLANE: i32 = 4;

/// `ITEM_HEALTH` (`item_health`, the medic pack) in the ET:Legacy `bg_itemlist`.
pub(super) const ITEM_HEALTH: i32 = 2;
/// `ITEM_WEAPON_MAGICAMMO` (`weapon_magicammo`, the field ops pack).
pub(super) const ITEM_WEAPON_MAGICAMMO: i32 = 36;

/// `WP_ARTY` (artillery shells).
pub(super) const WP_ARTY: i32 = 13;

/// `PW_INVULNERABLE` (`ps.powerups[]` index / `es.powerups` bit).
pub(super) const PW_INVULNERABLE: usize = 1;

/// ET:Legacy `meansOfDeath_t` values used by the Native host.
pub(super) mod means_of_death {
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
    pub(in crate::vehicles) const MOD_KNIFE_KABAR: i32 = 61;
    pub(in crate::vehicles) const MOD_MOBILE_BROWNING: i32 = 62;
    pub(in crate::vehicles) const MOD_MORTAR2: i32 = 63;
    pub(in crate::vehicles) const MOD_BAZOOKA: i32 = 64;
    pub(in crate::vehicles) const MOD_MP34: i32 = 66;
}

use means_of_death::{
    MOD_AIRSTRIKE, MOD_ARTY, MOD_BAZOOKA, MOD_DYNAMITE, MOD_GPG40, MOD_GRENADE_LAUNCHER,
    MOD_GRENADE_PINEAPPLE, MOD_LANDMINE, MOD_M7, MOD_MORTAR, MOD_MORTAR2, MOD_PANZERFAUST,
    MOD_SATCHEL, MOD_SMOKEBOMB,
};

/// `MASK_MISSILESHOT` (`MASK_SHOT | CONTENTS_MISSILECLIP`).
pub(super) const MASK_MISSILESHOT: u32 = MASK_SHOT | CONTENTS_MISSILECLIP;

/// `DEFAULT_GRAVITY` used by `BG_EvaluateTrajectory` for `TR_GRAVITY` (independent of `g_gravity`,
/// exactly like the cgame's evaluation).
pub(super) const DEFAULT_GRAVITY: f32 = 800.0;

/// `MISSILE_PRESTEP_TIME`: missiles start this far along their path on the first frame.
pub(super) const MISSILE_PRESTEP_TIME_MS: i32 = 50;

/// `EVENT_VALID_MSEC`-style lifetime of an explosion / obituary temp entity. Slightly longer than
/// ET's 300 ms so a client that misses a 20 Hz snapshot still receives it.
pub(super) const TEMP_EVENT_LIFETIME_MS: i32 = 400;

/// A freed slot is not reused for this long (`G_Spawn`'s `freetime + 1000`), so clients never
/// mistake a new entity (or temp event) for the previous occupant of the slot.
pub(super) const SLOT_REUSE_DELAY_MS: i32 = 1_000;

/// First slot the ordnance pool may use (vehicles occupy `VEHICLE_ENTITY_BASE..`; the pool
/// starts after them and never below this).
pub(super) const ORDNANCE_ENTITY_MIN: i32 = 640;

/// One past the last usable slot (`ENTITYNUM_MAX_NORMAL`).
pub(super) const ORDNANCE_ENTITY_END: i32 = ENTITYNUM_WORLD;

/// Missiles / charges one client may have alive at once.
pub(super) const MAX_ORDNANCE_PER_CLIENT: usize = 12;
/// Health / ammo packs one client may have lying around (the oldest is removed beyond this).
pub(super) const MAX_PACKS_PER_CLIENT: usize = 6;
/// `team_maxLandmines`.
pub(super) const MAX_LANDMINES_PER_TEAM: usize = 10;
/// Queued airstrike bombs / artillery shells, server-wide.
pub(super) const MAX_PENDING_STRIKES: usize = 96;

/// Hand-grenade (and smoke / charge) collision box (`fire_grenade`).
pub(super) const GRENADE_MINS: Vec3 = Vec3::new(-4.0, -4.0, 0.0);
/// See [`GRENADE_MINS`].
pub(super) const GRENADE_MAXS: Vec3 = Vec3::new(4.0, 4.0, 6.0);
/// `ITEM_RADIUS` box of a dropped pack.
pub(super) const ITEM_MINS: Vec3 = Vec3::new(-10.0, -10.0, 0.0);
/// See [`ITEM_MINS`].
pub(super) const ITEM_MAXS: Vec3 = Vec3::new(10.0, 10.0, 20.0);

/// Bodies falling below this are lost (fell out of the world).
const WORLD_FLOOR_Z: f32 = -65_536.0;

/// A flying body re-bases its networked trajectory this often so the interest grid (which
/// buckets entities by `pos.trBase`) follows long mortar / rocket flights.
const REBASE_INTERVAL_MS: i32 = 500;

/// Reflected normal speed below which a body on a walkable plane stops bouncing vertically and
/// rolls / settles instead of micro-hopping.
const MIN_BOUNCE_NORMAL_SPEED: f32 = 45.0;

/// Surface restitution, tangential friction, and settling threshold for a bouncing body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BounceProfile {
    /// Normal velocity fraction preserved on impact (`0..1`).
    pub restitution: f32,
    /// Tangential velocity fraction preserved on impact (`0..1`).
    pub friction: f32,
    /// Tangential speed below which a body with zero vertical bounce comes cleanly to rest.
    pub stop_speed: f32,
}

/// How a piece of ordnance moves, arms and detonates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OrdnanceKind {
    /// Hand grenade: thrown, bounces naturally, explodes on its (cooked) fuse.
    Grenade,
    /// GPG40 / M7 rifle grenade: launched on an arc, explodes on contact.
    RifleGrenade,
    /// Panzerfaust / Bazooka rocket: straight `TR_LINEAR`, explodes on contact.
    Rocket,
    /// Mortar shell: high `TR_GRAVITY` arc, explodes on contact.
    MortarShell,
    /// Engineer dynamite: thrown, armed with pliers, explodes 30 s later (defusable).
    Dynamite,
    /// Covert ops satchel: thrown, detonated remotely with the detonator.
    Satchel,
    /// Engineer landmine: thrown, armed with pliers, triggered by enemies.
    Landmine,
    /// Field ops smoke marker: calls an airstrike where it comes to rest.
    SmokeMarker,
    /// Covert ops smoke grenade: harmless smoke screen.
    SmokeBomb,
    /// Artillery spotter smoke at a fire-mission target (harmless, stationary).
    Spotter,
    /// Incoming falling artillery spotter round (`WP_ARTY`, spawns [`Self::Spotter`] on impact).
    SpotterShell,
    /// Incoming falling artillery barrage shell (`WP_ARTY`, explodes on impact).
    ArtilleryShell,
    /// Tank main cannon high-velocity flat-trajectory shell (`TR_LINEAR`, explodes on impact) so
    /// it lands where the gunner's crosshair points.
    TankShell,
}

/// Muzzle speed (Quake units/sec) of a Native Tank main cannon projectile (`~190 m/s`).
pub(super) const TANK_SHELL_SPEED: f32 = 6_000.0;

impl OrdnanceKind {
    /// Bounce / settling profile for bouncing bodies, `None` for impact-fused projectiles.
    pub(super) const fn bounce(self) -> Option<BounceProfile> {
        match self {
            // Natural diminishing grenade bounces, then brief roll to rest.
            Self::Grenade => Some(BounceProfile {
                restitution: 0.45,
                friction: 0.65,
                stop_speed: 48.0,
            }),
            // Heavy charges and smoke canisters: one low thud and settle right where thrown.
            Self::Dynamite
            | Self::Satchel
            | Self::Landmine
            | Self::SmokeMarker
            | Self::SmokeBomb => Some(BounceProfile {
                restitution: 0.22,
                friction: 0.38,
                stop_speed: 55.0,
            }),
            Self::RifleGrenade
            | Self::Rocket
            | Self::MortarShell
            | Self::Spotter
            | Self::SpotterShell
            | Self::ArtilleryShell
            | Self::TankShell => None,
        }
    }

    /// Collision box of the body.
    pub(super) const fn bounds(self) -> (Vec3, Vec3) {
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
pub(super) struct OrdnanceSpec {
    /// Motion / fuse behaviour.
    pub kind: OrdnanceKind,
    /// `weapon_t` networked in `es.weapon` (model, trail, explosion effect, kill-feed icon).
    pub weapon: i32,
    /// `splashDamage` at the blast centre (linear falloff to the radius, `G_RadiusDamage`).
    pub splash_damage: i32,
    /// `splashRadius`.
    pub splash_radius: f32,
    /// `meansOfDeath_t` for the kill feed.
    pub means_of_death: i32,
}

const fn spec(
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

/// [`OrdnanceSpec`] of an explosive / thrown weapon, `None` for bullets and tools.
///
/// Damage and radius follow ET:Legacy's weapon table (`G_GetWeaponDamage`, `fire_grenade`,
/// `fire_rocket`, `fire_mortar`).
pub(super) const fn ordnance_spec(weapon: i32) -> Option<OrdnanceSpec> {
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
        WP_LANDMINE => spec(Landmine, weapon, 250, 225.0, MOD_LANDMINE),
        WP_SMOKE_MARKER => spec(SmokeMarker, weapon, 0, 0.0, MOD_AIRSTRIKE),
        WP_SMOKE_BOMB => spec(SmokeBomb, weapon, 0, 0.0, MOD_SMOKEBOMB),
        _ => return None,
    })
}

/// One airstrike bomb (`G_AirStrikeExplode`): 400 splash over 400 units.
pub(super) const AIRSTRIKE_BOMB: OrdnanceSpec = spec(
    OrdnanceKind::Spotter,
    WP_SMOKE_MARKER,
    400,
    400.0,
    MOD_AIRSTRIKE,
);

/// One artillery shell (`artillerySpotterThink` shells): 400 splash over 400 units.
pub(super) const ARTILLERY_SHELL: OrdnanceSpec =
    spec(OrdnanceKind::ArtilleryShell, WP_ARTY, 400, 400.0, MOD_ARTY);

/// Incoming artillery spotter round (`artillerySpotterThink` first flare): non-lethal, spawns the
/// stationary team-colored spotter smoke marker on impact.
pub(super) const ARTILLERY_SPOTTER_SHELL: OrdnanceSpec =
    spec(OrdnanceKind::SpotterShell, WP_ARTY, 0, 0.0, MOD_ARTY);

/// Armoured hulls (the tank) take this share of infantry explosive splash; soft-skinned trucks
/// take it in full.
pub(super) const ARMORED_HULL_EXPLOSIVE_SCALE: f32 = 0.5;

/// Networked motion of a body (`trajectory_t` with the three types the host uses).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Path {
    /// `TR_STATIONARY`, `TR_LINEAR` or `TR_GRAVITY`.
    pub tr_type: TrajectoryType,
    /// `trTime`.
    pub time: i32,
    /// `trBase`.
    pub base: Vec3,
    /// `trDelta`.
    pub delta: Vec3,
}

impl Path {
    /// Resting at `at`.
    pub(super) const fn stationary(at: Vec3, time: i32) -> Self {
        Self {
            tr_type: TrajectoryType::Stationary,
            time,
            base: at,
            delta: Vec3::ZERO,
        }
    }

    /// Constant velocity from `base` at `time`.
    pub(super) const fn linear(base: Vec3, delta: Vec3, time: i32) -> Self {
        Self {
            tr_type: TrajectoryType::Linear,
            time,
            base,
            delta,
        }
    }

    /// Ballistic flight from `base` at `time`.
    pub(super) const fn gravity(base: Vec3, delta: Vec3, time: i32) -> Self {
        Self {
            tr_type: TrajectoryType::Gravity,
            time,
            base,
            delta,
        }
    }

    /// `true` while the body moves.
    pub(super) fn is_moving(&self) -> bool {
        self.tr_type != TrajectoryType::Stationary
    }

    /// `BG_EvaluateTrajectory` at `at_ms`.
    pub(super) fn position(&self, at_ms: i32) -> Vec3 {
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

    /// `BG_EvaluateTrajectoryDelta` at `at_ms`.
    pub(super) fn velocity(&self, at_ms: i32) -> Vec3 {
        let dt = at_ms.saturating_sub(self.time) as f32 * 0.001;
        match self.tr_type {
            TrajectoryType::Linear => self.delta,
            TrajectoryType::Gravity => self.delta - Vec3::new(0.0, 0.0, DEFAULT_GRAVITY * dt),
            _ => Vec3::ZERO,
        }
    }

    /// The wire `trajectory_t`.
    pub(super) fn to_wire(self) -> Trajectory {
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

/// `DirToByte`, quantized to the nearest axial `bytedirs` entry (`+Z` = 5, `-Z` = 84, `+X` = 52,
/// `-X` = 143, `+Y` = 32, `-Y` = 104). Explosion decals only need the dominant axis.
pub(super) fn dir_to_byte(dir: Vec3) -> i32 {
    if !dir.is_finite() || dir == Vec3::ZERO {
        return 5;
    }
    let a = dir.abs();
    if a.z >= a.x && a.z >= a.y {
        if dir.z >= 0.0 { 5 } else { 84 }
    } else if a.x >= a.y {
        if dir.x >= 0.0 { 52 } else { 143 }
    } else if dir.y >= 0.0 {
        32
    } else {
        104
    }
}

/// `AngleNormalize180`.
fn normalize180(angle: f32) -> f32 {
    let a = angle.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

/// Launch of a thrown or fired body: where it starts and how it moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Launch {
    /// Collision-checked start point.
    pub start: Vec3,
    /// Networked trajectory (with `MISSILE_PRESTEP_TIME` applied).
    pub path: Path,
}

/// Pull `wanted` back toward `from` when the sweep between them is blocked
/// (`SnapVectorTowards` on a bad launch spot).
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
        // Back off a unit so the first sweep does not start embedded in the surface.
        let back = (from - tr.end_pos).normalize_or_zero();
        tr.end_pos + back
    } else {
        wanted
    }
}

/// `weapon_grenadelauncher_fire` / `weapon_gpg40_fire` / `fire_rocket` / `weapon_mortar_fire`:
/// the launch of `kind` from a player's `eye` looking along `view_angles` at `now`.
///
/// Returns `None` for non-finite input.
pub(super) fn launch(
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
            // `angles[PITCH] -= 60`, then a flattened 3300 / 1650 ups launch.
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
            // Underhand / overhand toss (`weapon_grenadelauncher_fire`).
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
pub(super) struct LiveOrdnance {
    /// Networked slot.
    pub entity_num: i32,
    /// Weapon parameters.
    pub spec: OrdnanceSpec,
    /// Client slot that fired / threw it.
    pub owner: i32,
    /// Owner's team at launch.
    pub team: EntityTeam,
    /// Optional linked entity ignored during flight traces (e.g., the firing tank hull).
    pub pass_entity: i32,
    /// Networked motion.
    pub path: Path,
    /// Simulated position at [`Self::last_step_ms`].
    pub origin: Vec3,
    /// Last simulation time.
    pub last_step_ms: i32,
    /// Level time it was launched.
    pub spawned_ms: i32,
    /// Explodes (or, for markers, triggers) at this time.
    pub fuse_at_ms: Option<i32>,
    /// Hard removal time.
    pub expire_at_ms: i32,
    /// Engineer charges: armed with pliers (satchels are always armed).
    pub armed: bool,
    /// Level time it was armed.
    pub armed_at_ms: i32,
    /// Pliers arming / defusing progress (ET's charge `health`).
    pub progress: i32,
    /// Landmine stepped on (explodes at [`Self::fuse_at_ms`]).
    pub triggered: bool,
    /// Smoke marker: its airstrike was already called (or aborted).
    pub strike_called: bool,
    /// Where the thrower stood (smoke marker airstrike axis).
    pub thrower_origin: Vec3,
    /// Smoke bomb: when it started smoking.
    pub smoke_since_ms: Option<i32>,
    /// Spotter shell: expiration timestamp for the stationary smoke marker spawned on impact.
    pub spotter_expire_at_ms: i32,
    /// Last time a bounce event was raised (throttles `EV_GRENADE_BOUNCE`).
    pub last_bounce_event_ms: i32,
    /// Entity event ring (`events[]` / `eventParms[]` / 8-bit `eventSequence`).
    pub event_sequence: i32,
    /// See [`Self::event_sequence`].
    pub events: [i32; 4],
    /// See [`Self::event_sequence`].
    pub event_parms: [i32; 4],
}

impl LiveOrdnance {
    /// A freshly launched body.
    pub(super) fn new(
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
            strike_called: false,
            thrower_origin: launch.start,
            smoke_since_ms: None,
            spotter_expire_at_ms: 0,
            last_bounce_event_ms: i32::MIN / 2,
            event_sequence: 0,
            events: [0; 4],
            event_parms: [0; 4],
        }
    }

    /// Append an entity event.
    pub(super) fn push_event(&mut self, event: i32, parm: i32) {
        let slot = (self.event_sequence as usize) & 3;
        self.events[slot] = event;
        self.event_parms[slot] = parm;
        self.event_sequence = (self.event_sequence + 1) & 0xff;
    }

    /// Current smoke radius of a smoking canister (`effect1Time`), `0` when not smoking.
    pub(super) fn smoke_radius(&self, now: i32) -> i32 {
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

    /// Networked `ET_MISSILE` state.
    pub(super) fn entity_state(&self, team_wire: i32, now: i32) -> EntityState {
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
            // `fire_rocket`: the model faces along its current flight velocity.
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
                // Armed dynamite pulses (`effect1Time` = arm time); unarmed charges carry
                // `teamNum + 4` like ET.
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
                es.density = self.owner + 1;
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

/// What a health / ammo pack restores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PackKind {
    /// Medic `item_health` (+20 health).
    Health,
    /// Field ops `weapon_magicammo` (one clip for every weapon, one grenade).
    Ammo,
}

impl PackKind {
    /// `bg_itemlist` index.
    pub(super) const fn item_index(self) -> i32 {
        match self {
            Self::Health => ITEM_HEALTH,
            Self::Ammo => ITEM_WEAPON_MAGICAMMO,
        }
    }
}

/// A dropped health / ammo pack (`LaunchItem`).
#[derive(Debug, Clone)]
pub(super) struct DroppedPack {
    /// Networked slot.
    pub entity_num: i32,
    /// Medic / field ops who threw it.
    pub owner: i32,
    /// Health or ammo.
    pub kind: PackKind,
    /// Networked motion.
    pub path: Path,
    /// Simulated position at [`Self::last_step_ms`].
    pub origin: Vec3,
    /// Last simulation time.
    pub last_step_ms: i32,
    /// Level time it was thrown.
    pub spawned_ms: i32,
    /// `MagicSink` removal time.
    pub expire_at_ms: i32,
}

impl DroppedPack {
    /// Networked `ET_ITEM` state.
    pub(super) fn entity_state(&self) -> EntityState {
        let mut es = EntityState {
            number: self.entity_num,
            e_type: ET_ITEM,
            modelindex: self.kind.item_index(),
            client_num: self.owner,
            // `otherEntityNum2 = 1`: dropped item.
            other_entity_num2: 1,
            ground_entity_num: if self.path.is_moving() {
                ENTITYNUM_NONE
            } else {
                ENTITYNUM_WORLD
            },
            ..Default::default()
        };
        es.pos = self.path.to_wire();
        es.origin = self.origin;
        es
    }
}

/// A transient event entity (`G_TempEntity`).
#[derive(Debug, Clone)]
pub(super) struct TempEvent {
    /// Networked state (`eType = ET_EVENTS + event`).
    pub state: EntityState,
    /// Freed after this time.
    pub expire_at_ms: i32,
    /// Optional `SVF_SINGLECLIENT` recipient (`EV_AIRSTRIKEMESSAGE` / `EV_ARTYMESSAGE`).
    pub single_client: Option<i32>,
}

/// An active airstrike bomber (`ET_AIRSTRIKE_PLANE`, `TR_LINEAR` bombing run).
#[derive(Debug, Clone)]
pub(super) struct AirstrikePlane {
    /// Networked slot.
    pub entity_num: i32,
    /// Calling field ops.
    pub owner: i32,
    /// Team (`Axis` Ju-88 / `Allies` B-25).
    pub team: EntityTeam,
    /// Constant-velocity flight trajectory.
    pub path: Path,
    /// Heading yaw in degrees.
    pub yaw_deg: f32,
    /// First time the plane is replicated (pre-roll before the first bomb).
    pub spawn_ms: i32,
    /// Time the first bomb drops (`es.time` transitions from `-1` pre-roll to `>= 0`).
    pub first_bomb_ms: i32,
    /// Freed after this time (client fly-out continues the climb away).
    pub expire_at_ms: i32,
}

impl AirstrikePlane {
    /// Networked `ET_AIRSTRIKE_PLANE` state at `now`.
    pub(super) fn entity_state(&self, team_wire: i32, now: i32) -> EntityState {
        let mut es = EntityState {
            number: self.entity_num,
            e_type: ET_AIRSTRIKE_PLANE,
            client_num: self.owner,
            team_num: team_wire,
            time: if now < self.first_bomb_ms {
                -1
            } else {
                now.saturating_sub(self.first_bomb_ms)
            },
            ..Default::default()
        };
        es.pos = self.path.to_wire();
        es.origin = self.path.position(now);
        es.apos.tr_base = Vec3::new(0.0, self.yaw_deg, 0.0);
        es
    }
}

/// `G_TempEntity` state for `event` at `origin` in slot `number`.
pub(super) fn temp_event_state(number: i32, origin: Vec3, event: i32, parm: i32) -> EntityState {
    let mut es = EntityState {
        number,
        e_type: ET_EVENTS + event,
        event_parm: parm,
        origin,
        ..Default::default()
    };
    es.pos = Path::stationary(origin, 0).to_wire();
    es
}

/// What happens when a [`PendingStrike`] becomes due.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StrikeKind {
    /// Airstrike bomb detonating beneath the passing bomber at `at_ms`.
    AirstrikeBomb,
    /// Artillery spotter round launching from the sky at `at_ms` (spawns smoke marker on impact).
    ArtillerySpotter {
        /// Expiration timestamp for the ground spotter smoke marker.
        spotter_expire_at_ms: i32,
    },
    /// Artillery barrage shell launching from the sky at `at_ms` (`WP_ARTY` falling missile).
    ArtilleryShell,
}

/// A queued airstrike bomb detonation or artillery shell launch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PendingStrike {
    /// Trigger time (detonation time for airstrike bombs; sky-launch time for artillery shells).
    pub at_ms: i32,
    /// Ground target / impact point.
    pub origin: Vec3,
    /// Field ops who called it.
    pub owner: i32,
    /// Caller's team.
    pub team: EntityTeam,
    /// Blast parameters.
    pub spec: OrdnanceSpec,
    /// How this pending strike executes.
    pub kind: StrikeKind,
}

/// A player hit volume for impact-fused projectiles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct PlayerBody {
    /// Client slot.
    pub client: i32,
    /// World-space box.
    pub mins: Vec3,
    /// World-space box.
    pub maxs: Vec3,
}

/// Result of advancing a body for one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Motion {
    /// Still flying (or rolling / resting smoothly).
    Moving,
    /// Bounced off a surface (`surface_flags` and normal `impact_speed` for bounce sound gating).
    Bounced {
        /// `surfaceFlags` of the bounce surface.
        surface_flags: u32,
        /// Normal impact speed into the surface (Quake units/sec).
        impact_speed: f32,
    },
    /// Came to rest (carrying the landing impact speed in case it stopped on a hard drop).
    Stopped {
        /// `surfaceFlags` of the resting surface.
        surface_flags: u32,
        /// Normal impact speed into the surface (`0.0` when already settled).
        impact_speed: f32,
    },
    /// An impact-fused projectile hit something.
    Impact {
        /// Impact point.
        pos: Vec3,
        /// Surface normal at the impact.
        normal: Vec3,
        /// Directly struck entity (`ENTITYNUM_WORLD` for world geometry).
        hit_entity: i32,
    },
    /// Left the world or hit the sky: removed without exploding.
    Lost,
}

/// `G_RunMissile` / `G_RunItem` for one body from `*last_ms` to `now`: sweep from `*origin` to
/// the trajectory's position at `now`, then bounce (`bounce = Some(profile)`, coming cleanly to
/// rest on floors without energy-injecting micro-hops) or report an impact (`bounce = None`, also
/// against `bodies` except `ignore_client`).
#[allow(clippy::too_many_arguments)]
pub(super) fn step_body(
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
            if let Some(t) =
                super::ray_aabb_distance(*origin, dir, body.mins - maxs, body.maxs - mins, max_t)
                && best.is_none_or(|(b, _)| t < b)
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
    // Never explode or bounce on sky.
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

    // Decompose velocity at hit time into normal and tangential components so restitution and
    // surface friction damp independently, and never teleport `+n` off the surface (which would
    // inject gravity energy on every tick and cause endless micro-bouncing).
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
        // Rolling / sliding along the ground without bouncing: stay silent.
        Motion::Moving
    } else {
        Motion::Bounced {
            surface_flags: tr.surface_flags,
            impact_speed,
        }
    }
}

/// `true` when nothing solid supports a resting body at `origin` (it starts falling again).
pub(super) fn unsupported(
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

/// `true` when `point` sees open sky straight up (airstrikes and artillery need it).
pub(super) fn open_sky_above(world: &dyn CollisionWorld, point: Vec3) -> bool {
    if !point.is_finite() {
        return false;
    }
    let start = point + Vec3::new(0.0, 0.0, 8.0);
    let tr = world.trace_world_and_entities(
        start,
        start + Vec3::new(0.0, 0.0, 8192.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    !tr.start_solid && (tr.fraction >= 1.0 || tr.surface_flags & SURF_NOIMPACT != 0)
}

/// Safe sky altitude above `point` for falling artillery shells and bombing-run aircraft.
/// Returns `point.z + default_height` under open sky (such as `.egw` terrain worlds), or just
/// underneath the sky brush when enclosed.
pub(super) fn sky_altitude_above(
    world: &dyn CollisionWorld,
    point: Vec3,
    default_height: f32,
) -> f32 {
    if !point.is_finite() {
        return default_height;
    }
    let start = point + Vec3::new(0.0, 0.0, 8.0);
    let tr = world.trace_world_and_entities(
        start,
        start + Vec3::new(0.0, 0.0, 4096.0),
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    if tr.start_solid || tr.fraction >= 1.0 {
        point.z + default_height
    } else {
        (tr.end_pos.z - 32.0).max(point.z + 256.0)
    }
}

/// Where a bomb / shell dropped over `(x, y)` near height `z` lands, if anywhere.
pub(super) fn drop_point(world: &dyn CollisionWorld, x: f32, y: f32, z: f32) -> Option<Vec3> {
    let start = Vec3::new(x, y, z + 512.0);
    let end = Vec3::new(x, y, z - 2048.0);
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    let tr = world.trace_world_and_entities(
        start,
        end,
        Vec3::ZERO,
        Vec3::ZERO,
        ENTITYNUM_NONE,
        MASK_SHOT,
        false,
    );
    if tr.start_solid || tr.all_solid || tr.fraction >= 1.0 {
        return None;
    }
    Some(tr.end_pos + tr.plane_normal * 2.0)
}

/// Slot allocator for ordnance, packs and temp events (`G_Spawn` / `G_FreeEntity`).
#[derive(Debug, Clone, Default)]
pub(super) struct EntityPool {
    base: i32,
    /// `None` while in use, else the level time the slot was freed.
    freed_at: Vec<Option<i32>>,
    cursor: usize,
}

impl EntityPool {
    /// Slots `base..end` (empty when `base >= end`).
    pub(super) fn new(base: i32, end: i32) -> Self {
        let count = usize::try_from(end.saturating_sub(base)).unwrap_or(0);
        Self {
            base,
            freed_at: vec![Some(i32::MIN / 2); count],
            cursor: 0,
        }
    }

    /// A free slot not reused within [`SLOT_REUSE_DELAY_MS`], or `None` when exhausted.
    pub(super) fn alloc(&mut self, now: i32) -> Option<i32> {
        let count = self.freed_at.len();
        for step in 0..count {
            let idx = (self.cursor + step) % count;
            if let Some(since) = self.freed_at[idx]
                && now.saturating_sub(since) >= SLOT_REUSE_DELAY_MS
            {
                self.freed_at[idx] = None;
                self.cursor = (idx + 1) % count;
                return i32::try_from(idx).ok().map(|i| self.base + i);
            }
        }
        None
    }

    /// Release `entity_num` at `now` (ignores slots outside the pool or already free).
    pub(super) fn free(&mut self, entity_num: i32, now: i32) {
        let Some(idx) = entity_num
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
        else {
            return;
        };
        if let Some(slot) = self.freed_at.get_mut(idx)
            && slot.is_none()
        {
            *slot = Some(now);
        }
    }

    /// Slots currently in use.
    #[cfg(test)]
    pub(super) fn in_use(&self) -> usize {
        self.freed_at.iter().filter(|s| s.is_none()).count()
    }
}

/// All live ordnance, packs, planes, temp events and queued strikes of the Native host.
#[derive(Debug, Clone, Default)]
pub(super) struct OrdnanceState {
    /// Slot allocator.
    pub pool: EntityPool,
    /// Missiles, charges and canisters.
    pub live: Vec<LiveOrdnance>,
    /// Health / ammo packs.
    pub packs: Vec<DroppedPack>,
    /// Active airstrike bombers (`ET_AIRSTRIKE_PLANE`).
    pub planes: Vec<AirstrikePlane>,
    /// Explosion / obituary / revive / fire-support event entities.
    pub temp_events: Vec<TempEvent>,
    /// Queued airstrike bombs and artillery shells.
    pub strikes: Vec<PendingStrike>,
    /// Server commands (`cp` / `cpm` prints) waiting for an engine flush.
    pub server_commands: Vec<(i32, String)>,
}

impl OrdnanceState {
    /// Empty state whose pool starts after `vehicle_count` vehicle slots.
    pub(super) fn new(first_vehicle_slot: i32, vehicle_count: usize) -> Self {
        let after_vehicles =
            first_vehicle_slot.saturating_add(i32::try_from(vehicle_count).unwrap_or(i32::MAX));
        Self {
            pool: EntityPool::new(after_vehicles.max(ORDNANCE_ENTITY_MIN), ORDNANCE_ENTITY_END),
            ..Self::default()
        }
    }

    /// Queue a print for `client` (`-1` = everyone), bounded.
    pub(super) fn notify(&mut self, client: i32, text: String) {
        if self.server_commands.len() < 256 {
            self.server_commands.push((client, text));
        }
    }

    /// Spawn a temp event entity, returning its slot.
    pub(super) fn spawn_temp_event(&mut self, mut state: EntityState, now: i32) -> Option<i32> {
        let number = self.pool.alloc(now)?;
        state.number = number;
        self.temp_events.push(TempEvent {
            state,
            expire_at_ms: now.saturating_add(TEMP_EVENT_LIFETIME_MS),
            single_client: None,
        });
        Some(number)
    }

    /// Spawn a `SVF_SINGLECLIENT` temp event delivered only to `recipient`.
    pub(super) fn spawn_single_client_event(
        &mut self,
        mut state: EntityState,
        recipient: i32,
        now: i32,
    ) -> Option<i32> {
        let number = self.pool.alloc(now)?;
        state.number = number;
        self.temp_events.push(TempEvent {
            state,
            expire_at_ms: now.saturating_add(TEMP_EVENT_LIFETIME_MS),
            single_client: Some(recipient),
        });
        Some(number)
    }

    /// Live ordnance owned by `client`.
    pub(super) fn owned_ordnance(&self, client: i32) -> usize {
        self.live.iter().filter(|o| o.owner == client).count()
    }

    /// Drop everything `client` owns (disconnect / team change).
    pub(super) fn remove_owned(&mut self, client: i32, now: i32) {
        let pool = &mut self.pool;
        self.live.retain(|o| {
            let keep = o.owner != client;
            if !keep {
                pool.free(o.entity_num, now);
            }
            keep
        });
        self.packs.retain(|p| {
            let keep = p.owner != client;
            if !keep {
                pool.free(p.entity_num, now);
            }
            keep
        });
        self.planes.retain(|p| {
            let keep = p.owner != client;
            if !keep {
                pool.free(p.entity_num, now);
            }
            keep
        });
        self.strikes.retain(|s| s.owner != client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trajectories_match_bg_evaluate_trajectory() {
        let p = Path::gravity(
            Vec3::new(0.0, 0.0, 100.0),
            Vec3::new(100.0, 0.0, 400.0),
            1_000,
        );
        assert_eq!(p.position(1_000), Vec3::new(0.0, 0.0, 100.0));
        let at = p.position(1_500);
        assert!((at.x - 50.0).abs() < 1e-3);
        // 100 + 400 * 0.5 - 0.5 * 800 * 0.25 = 200.
        assert!((at.z - 200.0).abs() < 1e-3);
        assert!((p.velocity(1_500).z - 0.0).abs() < 1e-3);
        let l = Path::linear(Vec3::ZERO, Vec3::new(2500.0, 0.0, 0.0), 0);
        assert!(l.position(100).distance(Vec3::new(250.0, 0.0, 0.0)) < 1e-3);
        assert_eq!(Path::stationary(Vec3::ONE, 5).position(999), Vec3::ONE);
        let wire = p.to_wire();
        assert_eq!(wire.tr_type_raw, TrajectoryType::Gravity.as_i32());
        assert_eq!(wire.tr_time, 1_000);
    }

    #[test]
    fn specs_cover_explosives_and_not_bullets_or_tools() {
        for w in [
            WP_GRENADE_LAUNCHER,
            WP_GRENADE_PINEAPPLE,
            WP_PANZERFAUST,
            WP_BAZOOKA,
            WP_GPG40,
            WP_M7,
            WP_MORTAR_SET,
            WP_MORTAR2_SET,
            WP_DYNAMITE,
            WP_SATCHEL,
            WP_LANDMINE,
            WP_SMOKE_MARKER,
            WP_SMOKE_BOMB,
        ] {
            let s = ordnance_spec(w).expect("explosive");
            assert_eq!(s.weapon, w);
        }
        assert_eq!(
            ordnance_spec(WP_PANZERFAUST).map(|s| (s.splash_damage, s.kind)),
            Some((400, OrdnanceKind::Rocket))
        );
        for w in [0, 1, 3, 8, 11, 12, 19, 20, 21, 55, -4, 9999] {
            assert!(ordnance_spec(w).is_none(), "{w}");
        }
        assert_eq!(
            OrdnanceKind::Grenade.bounce().map(|b| b.restitution),
            Some(0.45)
        );
        assert!(OrdnanceKind::Rocket.bounce().is_none());
    }

    #[test]
    fn dir_bytes_and_pool_reuse_delay() {
        assert_eq!(dir_to_byte(Vec3::Z), 5);
        assert_eq!(dir_to_byte(Vec3::NEG_Z), 84);
        assert_eq!(dir_to_byte(Vec3::new(0.9, 0.1, 0.2)), 52);
        assert_eq!(dir_to_byte(Vec3::new(-0.9, 0.1, 0.2)), 143);
        assert_eq!(dir_to_byte(Vec3::new(0.1, -0.9, 0.2)), 104);
        assert_eq!(dir_to_byte(Vec3::splat(f32::NAN)), 5);

        let mut pool = EntityPool::new(1000, 1003);
        let a = pool.alloc(0).expect("a");
        let b = pool.alloc(0).expect("b");
        let c = pool.alloc(0).expect("c");
        assert_eq!((a, b, c), (1000, 1001, 1002));
        assert_eq!(pool.alloc(0), None, "exhausted");
        pool.free(b, 100);
        pool.free(b, 100);
        pool.free(5, 100);
        assert_eq!(pool.alloc(500), None, "reuse delay");
        assert_eq!(pool.alloc(100 + SLOT_REUSE_DELAY_MS), Some(1001));
        assert_eq!(pool.in_use(), 3);
        assert_eq!(EntityPool::new(10, 5).alloc(0), None);

        let state = OrdnanceState::new(512, 4);
        assert_eq!(state.pool.base, ORDNANCE_ENTITY_MIN);
        let crowded = OrdnanceState::new(512, 300);
        assert_eq!(crowded.pool.base, 812);
        let full = OrdnanceState::new(512, 600);
        assert!(full.pool.freed_at.is_empty());
    }
}
