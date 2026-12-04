use etgold_net::EntityState;
use etgold_physics::bg_classes::WP_SMOKE_MARKER;
use etgold_physics::{CollisionWorld, ENTITYNUM_NONE, MASK_SHOT, SURF_NOIMPACT};
use glam::Vec3;

use super::projectiles::means_of_death::{MOD_AIRSTRIKE, MOD_ARTY};
use super::projectiles::{OrdnanceKind, OrdnanceSpec, Path, spec};
use crate::interest::EntityTeam;

pub(in crate::vehicles) const ET_AIRSTRIKE_PLANE: i32 = 61;

/// `EV_GENERAL_SOUND` (`eventParm` = ET:Legacy cached game-sound index).
pub(in crate::vehicles) const EV_GENERAL_SOUND: i32 = 50;
/// `EV_ARTYMESSAGE` (`density`: 0 denied, 1 abort, 2 firing; `SVF_SINGLECLIENT`).
pub(in crate::vehicles) const EV_ARTYMESSAGE: i32 = 125;
/// `EV_AIRSTRIKEMESSAGE` (`density`: 0 denied, 1 abort, 2 firing; `SVF_SINGLECLIENT`).
pub(in crate::vehicles) const EV_AIRSTRIKEMESSAGE: i32 = 126;
/// Incoming artillery / mortar shell whistle.
pub(in crate::vehicles) const EV_MISSILE_FALLING: i32 = 131;

/// `sound/weapons/airstrike/airstrike_plane.wav`.
pub(in crate::vehicles) const GAMESOUND_WPN_AIRSTRIKE_PLANE: i32 = 4;

/// `WP_ARTY` artillery shell weapon ID.
pub(in crate::vehicles) const WP_ARTY: i32 = 13;

/// Queued airstrike bombs / artillery shells, server-wide.
pub(in crate::vehicles) const MAX_PENDING_STRIKES: usize = 96;

/// One airstrike bomb (`G_AirStrikeExplode`): 400 splash over 400 units.
pub(in crate::vehicles) const AIRSTRIKE_BOMB: OrdnanceSpec = spec(
    OrdnanceKind::Spotter,
    WP_SMOKE_MARKER,
    400,
    400.0,
    MOD_AIRSTRIKE,
);

/// One artillery shell (`artillerySpotterThink`): 400 splash over 400 units.
pub(in crate::vehicles) const ARTILLERY_SHELL: OrdnanceSpec =
    spec(OrdnanceKind::ArtilleryShell, WP_ARTY, 400, 400.0, MOD_ARTY);

/// Incoming artillery spotter round (`artillerySpotterThink` first bomb: `splashDamage = 90`,
/// `splashRadius = 50`); spawns the team-colored spotter smoke on impact.
pub(in crate::vehicles) const ARTILLERY_SPOTTER_SHELL: OrdnanceSpec =
    spec(OrdnanceKind::SpotterShell, WP_ARTY, 90, 50.0, MOD_ARTY);

/// Active airstrike bomber (`ET_AIRSTRIKE_PLANE`, `TR_LINEAR` bombing run).
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct AirstrikePlane {
    pub entity_num: i32,
    pub owner: i32,
    pub team: EntityTeam,
    pub path: Path,
    pub yaw_deg: f32,
    pub spawn_ms: i32,
    /// Time the first bomb drops (`es.time` transitions from `-1` pre-roll to `>= 0`).
    pub first_bomb_ms: i32,
    pub expire_at_ms: i32,
}

impl AirstrikePlane {
    pub(in crate::vehicles) fn entity_state(&self, team_wire: i32, now: i32) -> EntityState {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum StrikeKind {
    AirstrikeBomb,
    ArtillerySpotter { spotter_expire_at_ms: i32 },
    ArtilleryShell,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vehicles) struct PendingStrike {
    pub at_ms: i32,
    pub origin: Vec3,
    pub owner: i32,
    pub team: EntityTeam,
    pub spec: OrdnanceSpec,
    pub kind: StrikeKind,
}

/// `true` when `point` sees open sky straight up.
pub(in crate::vehicles) fn open_sky_above(world: &dyn CollisionWorld, point: Vec3) -> bool {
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
pub(in crate::vehicles) fn sky_altitude_above(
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

/// Impact point where a bomb or shell dropped over `(x, y)` near height `z` lands.
pub(in crate::vehicles) fn drop_point(
    world: &dyn CollisionWorld,
    x: f32,
    y: f32,
    z: f32,
) -> Option<Vec3> {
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
