//! Model-based `LE_FRAGMENT` local entities: brass casings (`cgs.media.*BrassModel`), character
//! gibs (`<mesh>.gibs`, `CG_GibPlayer` / `CG_LaunchGib`) and the helmet knocked off by a headshot
//! (`EV_LOSE_HAT`, `CG_LoseHat`).
//!
//! Fragments spawn with a placeholder mesh (or none) plus a [`FragmentModel`]; once the model
//! loads from the VFS its frame-0 surfaces replace the placeholder. Flight, bounces and lifetime
//! are the shared [`ShellCasingPhysics`] / [`WorldBounce`] / [`EphemeralVfx`] simulation.

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::bg_public::{EF_CROUCHING, EF_PRONE};
use etgold_cgame::events::{EV_EVENT_MASK, EntityEvent, decode_byte_dir};
use etgold_cgame::{CGameModule, InterpolatedEntity, VfxKind};
use etgold_models::{AccessoryKind, LoadedCharacter, TagPose, angles_to_axis};
use etgold_net::{NATIVE_MAX_CLIENTS, ProtocolProfile};
use etgold_vfs::Vfs;

use super::decals::{DecalKind, SpawnDecalEvent};
use super::gore::GoreSettings;
use super::particles::{
    BrassModel, EphemeralVfx, GibChunk, PlayerGibChunk, ShellCasingPhysics, SpawnVfxEvent,
    VfxEntityRing, WorldBounce,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::characters::{CharacterAnimState, CharacterRig, EF_DEAD, EF_HEADSHOT};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::models::{Q3ModelAssetCtx, et_axis_to_bevy_rotation};
use crate::render::weapons::{HeldWeaponAssetParams, ModelParts, WeaponAssetCache};

/// `GIB_VELOCITY` (`cg_effects.c`).
pub const GIB_VELOCITY: f32 = 75.0;
/// `GIB_JUMP` (`cg_effects.c`).
pub const GIB_JUMP: f32 = 250.0;
/// `directHeavyScale` for ET:Legacy direct heavy-projectile gibs (`cg_effects.c`).
pub const GIB_HEAVY_DIRECT_SCALE: f32 = 1.75;
/// `GIB_BLOOD_DOTS` (`cg_effects.c`): traces `GIB_BLOOD_DOTS * 2` rays, stops after `count > 3`.
pub const GIB_BLOOD_DOTS: usize = 3;
/// Radius of `CG_GibPlayer`'s projected blood dots (ET:Legacy `20.0`).
pub const GIB_BLOOD_DOT_RADIUS: f32 = 20.0;
/// ETGold gore on top of `CG_GibPlayer`: launch speed multiplier for every gib chunk.
pub const GORE_LAUNCH_SCALE: f32 = 1.6;
/// ETGold gore: extra shredded scraps thrown per body-tag gib chunk.
pub const GORE_SCRAPS_PER_CHUNK: usize = 3;
/// ETGold gore: model scale of the main body-tag gib chunks (stock gib models are tiny).
pub const GORE_CHUNK_SCALE: f32 = 1.5;
/// ETGold gore: model scale range `(min, max)` of the shredded scraps.
pub const GORE_SCRAP_SCALE: (f32, f32) = (0.75, 1.15);
/// ETGold gore: scale of junction blood clouds along each torn limb.
pub const GORE_JUNCTION_CLOUD_SCALE: f32 = 1.6;
/// ETGold gore: extra directional splatter rays traced around the body after the close
/// `GIB_BLOOD_DOTS` rays (kept compact so multi-kill gibs cannot flood BSP traces/decals, #124).
pub const GORE_SPLATTER_RAYS: usize = 4;
/// Maximum total BSP splatter box traces per gibbed player (#124).
pub const MAX_GIB_SPLATTER_TRACES_PER_GIB: usize = 6;
/// Maximum total blood splatter decals projected per gibbed player (#124).
pub const MAX_GIB_SPLATTER_DECALS_PER_GIB: usize = 5;
/// Global per-frame budget for blood splatter decals across all players gibbed on the same frame
/// (guards multi-kill airstrikes/artillery from spiking hundreds of BSP decal projections, #124).
pub const MAX_GIB_SPLATTER_DECALS_PER_FRAME: usize = 12;
/// Concurrent flying helmet cap (`CG_LoseHat` from `EV_LOSE_HAT` / `CG_GibPlayer`, #124).
pub const MAX_LOST_HATS: usize = 16;
/// ETGold gore: reach of the extra splatter rays (units).
pub const GORE_SPLATTER_REACH: f32 = 180.0;
/// ETGold gore: minimum speed (units/s) every gib carries along the kill direction, so bodies
/// blow apart away from the shooter / blast instead of popping straight up.
pub const GORE_DIRECTIONAL_SPEED: f32 = 440.0;
/// ETGold gore: how long (cgame msec) an explosion is remembered as the possible source of a gib.
pub const GORE_BLAST_MEMORY_MS: i32 = 300;
/// ETGold gore: furthest an explosion may be from a gibbed body to count as its source (units;
/// covers the largest splash radii: dynamite, satchel, airstrike and artillery).
pub const GORE_BLAST_RADIUS: f32 = 450.0;
/// ETGold gore: explosions closer than this to the body (direct rocket / grenade hits) give no
/// usable direction, so the server's damage direction is kept.
pub const GORE_BLAST_MIN_DIST: f32 = 12.0;
/// ETGold gore: how strongly the extra splatter rays lean toward the kill direction.
pub const GORE_SPLATTER_DIRECTIONAL_BIAS: f32 = 1.3;
/// Duration of the final alpha fade-out (`re->fadeStartTime = le->endTime - 1000`).
pub const FRAGMENT_FADE_SECS: f32 = 1.0;
/// `MAX_CLIENTS`.
const MAX_CLIENTS: usize = etgold_cgame::MAX_CLIENTS as usize;
/// `CG_LoseHat` `le->bounceFactor`.
pub const HAT_BOUNCE_FACTOR: f32 = 0.2;

/// `CG_GibPlayer` `JunctiongibTags` -> `ConnectTags` index pairs into [`GIB_TAG_OFFSETS`] /
/// [`crate::render::characters::GIB_TAG_NAMES`] (`cg_effects.c`):
/// `0=footright, 1=footleft, 2=legright, 3=legleft, 4=torso, 5=chest, 6=armright, 7=armleft`.
pub const GIB_JUNCTIONS: [(usize, usize); 8] = [
    (0, 2),
    (1, 3),
    (2, 4),
    (3, 4),
    (6, 5),
    (7, 5),
    (4, 5),
    (5, 4),
];

/// Cached frame-0 mesh/material parts for the three [`BrassModel`] variants, synced once per
/// mounted VFS so ejected shell casings spawn directly with their final render components instead
/// of going through [`FragmentModel`] placeholder replacement (#340).
#[derive(Resource, Default, Clone)]
pub struct BrassModelCache {
    vfs_id: usize,
    parts: [Option<ModelParts>; 3],
}

impl BrassModelCache {
    /// Mounted VFS identity that populated this cache (`0` when unpopulated).
    #[must_use]
    pub const fn vfs_id(&self) -> usize {
        self.vfs_id
    }

    /// Returns `true` when `vfs` differs from the VFS that populated this cache.
    #[must_use]
    pub fn needs_sync(&self, vfs: &Arc<Vfs>) -> bool {
        Arc::as_ptr(vfs) as usize != self.vfs_id
    }

    /// Clears all cached brass model parts (e.g. when the VFS unmounts).
    pub fn clear(&mut self) {
        self.vfs_id = 0;
        self.parts = [None, None, None];
    }

    /// Loads and caches frame-0 [`ModelParts`] for every [`BrassModel`] variant from `vfs`.
    pub fn sync(
        &mut self,
        vfs: &Arc<Vfs>,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) {
        self.vfs_id = Arc::as_ptr(vfs) as usize;
        for model in BrassModel::ALL {
            self.parts[model.index()] = cache.static_parts(model.model_path(), None, ctx);
        }
    }

    /// Returns the cached frame-0 [`ModelParts`] for `model`, or `None` when unavailable.
    #[must_use]
    pub fn parts(&self, model: BrassModel) -> Option<&ModelParts> {
        self.parts[model.index()].as_ref()
    }
}

/// Cached frame-0 mesh/material parts for gib models ([`STOCK_GIB_MODELS`] plus any custom
/// character `.gibs` paths cached on first resolution), synced once per mounted VFS so gib chunks
/// spawn directly with their final render components instead of spawning placeholder
/// `(Mesh3d, MeshMaterial3d)` and migrating archetypes in [`attach_fragment_models_system`]
/// (#124).
#[derive(Resource, Default, Clone)]
pub struct GibModelCache {
    vfs_id: usize,
    parts: HashMap<String, Option<ModelParts>>,
}

impl GibModelCache {
    /// Mounted VFS identity that populated this cache (`0` when unpopulated).
    #[must_use]
    pub const fn vfs_id(&self) -> usize {
        self.vfs_id
    }

    /// Returns `true` when `vfs` differs from the VFS that populated this cache.
    #[must_use]
    pub fn needs_sync(&self, vfs: &Arc<Vfs>) -> bool {
        Arc::as_ptr(vfs) as usize != self.vfs_id
    }

    /// Clears all cached gib model parts (e.g. when the VFS unmounts).
    pub fn clear(&mut self) {
        self.vfs_id = 0;
        self.parts.clear();
    }

    /// Loads and caches frame-0 [`ModelParts`] for every unique path in [`STOCK_GIB_MODELS`].
    pub fn sync(
        &mut self,
        vfs: &Arc<Vfs>,
        cache: &mut WeaponAssetCache,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) {
        self.vfs_id = Arc::as_ptr(vfs) as usize;
        self.parts.clear();
        for path in STOCK_GIB_MODELS {
            let key = path.to_ascii_lowercase();
            self.parts
                .entry(key)
                .or_insert_with(|| cache.static_parts(path, None, ctx));
        }
    }

    /// Records a resolved (or confirmed-missing) gib model entry under `path`.
    pub fn insert(&mut self, path: &str, parts: Option<ModelParts>) {
        self.parts.insert(path.to_ascii_lowercase(), parts);
    }

    /// Looks up `path` in the cache:
    /// - `Some(Some(parts))` when the model is cached and available,
    /// - `Some(None)` when the model was already probed for this VFS and found missing,
    /// - `None` when `path` has not been cached yet.
    #[must_use]
    pub fn lookup(&self, path: &str) -> Option<Option<&ModelParts>> {
        if let Some(entry) = self.parts.get(path) {
            return Some(entry.as_ref());
        }
        if path.bytes().any(|b| b.is_ascii_uppercase()) {
            return self
                .parts
                .get(&path.to_ascii_lowercase())
                .map(Option::as_ref);
        }
        None
    }

    /// Returns the cached frame-0 [`ModelParts`] for `path`, or `None` when uncached or missing.
    #[must_use]
    pub fn parts(&self, path: &str) -> Option<&ModelParts> {
        self.lookup(path).flatten()
    }
}

/// Fixed-cap FIFO ring bounding live flying helmets (`CG_LoseHat`) spawned by
/// [`spawn_lost_hats_system`] and [`spawn_player_gibs_system`] (#124).
#[derive(Resource, Debug, Clone)]
pub struct LostHatRing {
    pub ring: VfxEntityRing,
    last_reset_epoch: Option<u64>,
}

impl Default for LostHatRing {
    fn default() -> Self {
        Self {
            ring: VfxEntityRing::new(MAX_LOST_HATS),
            last_reset_epoch: None,
        }
    }
}

impl LostHatRing {
    /// Tracks `entity` and returns the evicted oldest helmet entity when the ring is full.
    pub fn push(&mut self, entity: Entity) -> Option<Entity> {
        self.ring.push(entity)
    }

    /// Drops references to helmets that already expired on their own.
    pub fn retain_alive(&mut self, alive: impl FnMut(Entity) -> bool) {
        self.ring.retain_alive(alive);
    }

    /// Removes and returns all tracked helmets.
    pub fn drain(&mut self) -> Vec<Entity> {
        self.ring.drain()
    }

    /// Drains all tracked helmets at most once per presentation clock `epoch`.
    pub fn drain_on_epoch(&mut self, epoch: u64) -> Vec<Entity> {
        if self.last_reset_epoch == Some(epoch) {
            return Vec::new();
        }
        self.last_reset_epoch = Some(epoch);
        self.ring.drain()
    }
}

/// A vertex model drawn in place of a fragment's placeholder mesh.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct FragmentModel {
    /// Model path (`.md3`, falling back to `.mdc`).
    pub path: String,
    /// Optional `.skin` path.
    pub skin: Option<String>,
}

/// The [`FragmentModel`] was resolved (loaded and attached, or found missing).
#[derive(Component, Debug, Clone, Copy)]
pub struct FragmentModelResolved;

/// Linearly fades a fragment's meshes out over its final `fade_secs` seconds
/// (`re->fadeStartTime = le->endTime - 1000; re->fadeEndTime = le->endTime`).
#[derive(Component, Debug, Clone, Copy)]
pub struct FragmentFade {
    /// Duration of the shrink-out before expiration (seconds).
    pub fade_secs: f32,
    /// Captured initial transform scale before shrink-out begins.
    base_scale: Option<Vec3>,
}

impl FragmentFade {
    /// Creates a shrink-out controller over the final `fade_secs` seconds of an [`EphemeralVfx`].
    #[must_use]
    pub const fn new(fade_secs: f32) -> Self {
        Self {
            fade_secs,
            base_scale: None,
        }
    }
}

/// `CG_GibPlayer` `gibTags`, approximated as offsets (forward, left, up) from the player origin
/// of a standing body when no posed [`CharacterRig`] is available:
/// `footright`, `footleft`, `legright`, `legleft`, `torso`, `chest`, `armright`, `armleft`, `head`.
pub const GIB_TAG_OFFSETS: [[f32; 3]; 9] = [
    [0.0, -6.0, -20.0],
    [0.0, 6.0, -20.0],
    [0.0, -5.0, -8.0],
    [0.0, 5.0, -8.0],
    [0.0, 0.0, 4.0],
    [0.0, 0.0, 16.0],
    [0.0, -10.0, 14.0],
    [0.0, 10.0, 14.0],
    [0.0, 0.0, 28.0],
];

/// Fallback horizontal body offsets (forward, left, up) for a dead / prone body when no posed
/// [`CharacterRig`] is available.
const PRONE_GIB_TAG_OFFSETS: [[f32; 3]; 9] = [
    [-26.0, -6.0, -16.0],
    [-26.0, 6.0, -16.0],
    [-14.0, -5.0, -16.0],
    [-14.0, 5.0, -16.0],
    [0.0, 0.0, -14.0],
    [12.0, 0.0, -14.0],
    [10.0, -10.0, -15.0],
    [10.0, 10.0, -15.0],
    [24.0, 0.0, -14.0],
];

/// Stock ET:Legacy / W:ET gib model paths matching `body.gibs` (`models/gibs/*.mdc`, resolved via
/// `.md3` -> `.mdc` fallback in [`FragmentModel`]), used when a gibbed player's rig has already
/// been removed from the scene or its character definition carries no `.gibs` list.
pub const STOCK_GIB_MODELS: [&str; 9] = [
    "models/gibs/foot.md3",
    "models/gibs/foot.md3",
    "models/gibs/leg.md3",
    "models/gibs/leg.md3",
    "models/gibs/abdomen.md3",
    "models/gibs/intestine.md3",
    "models/gibs/forearm.md3",
    "models/gibs/forearm.md3",
    "models/gibs/skull.md3",
];

/// One launched character gib (native Z-up): `(model, origin, velocity)`.
pub type LaunchedGib = (String, glam::Vec3, glam::Vec3);

/// One launched character gib with full posed orientation (native Z-up):
/// `(model, tag_pose, velocity)`.
pub type LaunchedPosedGib = (String, TagPose, glam::Vec3);

/// `CG_LaunchGib` lifetime (`le->endTime = startTime + 20000 + crandom() * 5000`, `15..=25` s).
/// `rand` yields uniform `0.0..1.0`.
#[must_use]
pub fn gib_lifetime_secs_rand(mut rand: impl FnMut() -> f32) -> f32 {
    20.0 + (rand() * 2.0 - 1.0) * 5.0
}

/// `CG_LaunchGib` tumbling angular velocity converted from ET degrees/second (`pitch = -20..=30`,
/// `yaw = -200..=300`, `roll = -20..=30`) into Bevy local radians/second.
#[must_use]
pub fn gib_angular_velocity_bevy(mut rand_u32: impl FnMut() -> u32) -> Vec3 {
    let pitch_deg = (10 + (rand_u32() & 50) as i32 - 30) as f32;
    let yaw_deg = (100 + (rand_u32() & 500) as i32 - 300) as f32;
    let roll_deg = (10 + (rand_u32() & 50) as i32 - 30) as f32;
    // Basis change `(x, y, z)_et -> (x, z, -y)_bevy`:
    // roll around +X_et -> +X_bevy, yaw around +Z_et -> +Y_bevy, pitch around +Y_et -> -Z_bevy.
    Vec3::new(
        roll_deg.to_radians(),
        yaw_deg.to_radians(),
        -pitch_deg.to_radians(),
    )
}

/// `CG_GibPlayer` launch velocity for one gib tag in native ET Z-up space.
///
/// - Vanilla W:ET 2.60b (`legacy == false`): outward spray with vertical `GIB_JUMP` (`250`) plus
///   `GIB_VELOCITY * launch_dir`.
/// - ET:Legacy (`legacy == true`): dominant `launch_dir` scaled by `directHeavyScale` (`1.75` for
///   heavy direct hits) with tag-offset cone spread and `topDownLift` for steep downward hits; a
///   zero `launch_dir` falls back to the outward / upward spray.
#[must_use]
pub fn gib_launch_velocity(
    tag_origin: glam::Vec3,
    body_origin: glam::Vec3,
    launch_dir: glam::Vec3,
    legacy: bool,
    heavy_direct_gib: bool,
    mut rand: impl FnMut() -> f32,
) -> glam::Vec3 {
    let dir = (tag_origin - body_origin).normalize_or_zero();
    let mut spray = || {
        glam::Vec3::new(
            dir.x * (0.5 + rand()) * GIB_VELOCITY * 0.3,
            dir.y * (0.5 + rand()) * GIB_VELOCITY * 0.3,
            GIB_JUMP + dir.z * (0.5 + rand()) * GIB_VELOCITY * 0.5,
        )
    };
    if !legacy {
        return spray() + launch_dir * GIB_VELOCITY;
    }

    let direct_heavy_scale = if heavy_direct_gib {
        GIB_HEAVY_DIRECT_SCALE
    } else {
        1.0
    };
    let launch = launch_dir.normalize_or_zero();
    if launch == glam::Vec3::ZERO {
        spray()
    } else {
        let lift = if launch.z < -0.45 {
            ((-launch.z - 0.45) / 0.55).clamp(0.0, 1.0) * GIB_VELOCITY * 0.75
        } else {
            0.0
        };
        launch * (direct_heavy_scale * (GIB_JUMP + (0.5 + rand()) * GIB_VELOCITY))
            + dir * ((0.15 + 0.15 * rand()) * GIB_VELOCITY)
            + glam::Vec3::Z * lift
    }
}

/// Fallback world-space ET Z-up tag poses when no posed [`CharacterRig`] is present.
#[must_use]
pub fn fallback_gib_tag_poses(
    origin: glam::Vec3,
    yaw_deg: f32,
    e_flags: i32,
) -> [Option<TagPose>; 9] {
    let axis = angles_to_axis(glam::Vec3::new(0.0, yaw_deg, 0.0));
    let offsets = if e_flags & (EF_DEAD | EF_PRONE) != 0 {
        &PRONE_GIB_TAG_OFFSETS
    } else {
        &GIB_TAG_OFFSETS
    };
    offsets.map(|offset| {
        Some(TagPose {
            origin: origin + axis * glam::Vec3::from(offset),
            axis,
        })
    })
}

/// `CG_GibPlayer`: one gib per `gibTags` entry that has both a posed tag and a `gibModels[]`
/// entry, keeping each tag's world origin and skeletal orientation. `rand` yields uniform
/// `0.0..1.0`.
#[must_use]
pub fn launch_posed_character_gibs(
    gib_models: &[String],
    tag_poses: &[Option<TagPose>; 9],
    body_origin: glam::Vec3,
    launch_dir: glam::Vec3,
    legacy: bool,
    heavy_direct_gib: bool,
    mut rand: impl FnMut() -> f32,
) -> Vec<LaunchedPosedGib> {
    tag_poses
        .iter()
        .zip(gib_models)
        .filter_map(|(pose, model)| {
            let pose = (*pose)?;
            let vel = gib_launch_velocity(
                pose.origin,
                body_origin,
                launch_dir,
                legacy,
                heavy_direct_gib,
                &mut rand,
            );
            Some((model.clone(), pose, vel))
        })
        .collect()
}

/// `CG_GibPlayer` using static standing offsets (for non-rig callers such as `target_effect`
/// gore bursts). `rand` yields uniform `0.0..1.0`.
#[must_use]
pub fn launch_character_gibs(
    gib_models: &[String],
    origin: glam::Vec3,
    launch_dir: glam::Vec3,
    rand: impl FnMut() -> f32,
) -> Vec<LaunchedGib> {
    let poses = GIB_TAG_OFFSETS.map(|offset| {
        Some(TagPose {
            origin: origin + glam::Vec3::from(offset),
            axis: glam::Mat3::IDENTITY,
        })
    });
    launch_posed_character_gibs(gib_models, &poses, origin, launch_dir, true, false, rand)
        .into_iter()
        .map(|(model, pose, vel)| (model, pose.origin, vel))
        .collect()
}

/// `CG_GibPlayer` `GIB_BLOOD_DOTS * 2` ray endpoints around `player_origin` (native ET Z-up):
/// ray 0 points straight down (`-64`), rays `1..6` fan diagonally `(±(40..80), ±(40..80), ±40)`.
#[must_use]
pub fn gib_blood_dot_endpoints(
    player_origin: glam::Vec3,
    mut rand: impl FnMut() -> f32,
) -> [glam::Vec3; GIB_BLOOD_DOTS * 2] {
    std::array::from_fn(|i| {
        let offset = if i == 0 {
            glam::Vec3::new(0.0, 0.0, -64.0)
        } else {
            let sx = if i % 2 == 1 { 1.0 } else { -1.0 };
            let sy = if (i / 2) % 2 == 1 { 1.0 } else { -1.0 };
            let sz = if i < GIB_BLOOD_DOTS { 1.0 } else { -1.0 };
            glam::Vec3::new(
                sx * (40.0 + 40.0 * rand()),
                sy * (40.0 + 40.0 * rand()),
                sz * 40.0,
            )
        };
        player_origin + offset
    })
}

/// Direction the gore is thrown for a `CG_GibPlayer` damage direction (native Z-up), or `None`
/// when the server sent no direction (world / self kills keep the plain upward burst). Steep
/// downward hits are flattened with a little lift so the gibs fly out instead of into the floor.
#[must_use]
pub fn gore_push_dir(dir: glam::Vec3) -> Option<glam::Vec3> {
    let dir = dir.normalize_or_zero();
    if dir == glam::Vec3::ZERO {
        return None;
    }
    let flat = glam::Vec3::new(dir.x, dir.y, dir.z.max(0.2));
    Some(flat.normalize_or(glam::Vec3::Z))
}

/// Direction (native Z-up) from the nearest explosion in `blasts` (`(origin, cg_time_ms)`) that
/// went off within [`GORE_BLAST_MEMORY_MS`] of `now_ms` and [`GORE_BLAST_RADIUS`] of `body`, or
/// `None` when the body wasn't caught by a blast (or the blast hit it dead centre).
#[must_use]
pub fn gore_blast_dir(
    body: glam::Vec3,
    blasts: &[(glam::Vec3, i32)],
    now_ms: i32,
) -> Option<glam::Vec3> {
    let (origin, dist) = blasts
        .iter()
        .filter(|(_, t)| (0..=GORE_BLAST_MEMORY_MS).contains(&now_ms.wrapping_sub(*t)))
        .map(|(origin, _)| (*origin, origin.distance(body)))
        .filter(|(_, d)| d.is_finite() && *d <= GORE_BLAST_RADIUS)
        .min_by(|a, b| a.1.total_cmp(&b.1))?;
    (dist >= GORE_BLAST_MIN_DIST).then(|| (body - origin) / dist)
}

/// Tops up `vel` (native Z-up) so its component along `push` reaches `min_speed`, keeping the
/// sideways and vertical spread of the original launch.
#[must_use]
pub fn gore_directional_velocity(vel: glam::Vec3, push: glam::Vec3, min_speed: f32) -> glam::Vec3 {
    let along = vel.dot(push);
    vel + push * (min_speed - along).max(0.0)
}

/// [`GORE_SPLATTER_RAYS`] ray endpoints spread over a sphere of [`GORE_SPLATTER_REACH`] around
/// `origin` (native ET Z-up), biased toward the floor and, when given, toward the kill
/// direction `push` (blood sprays onto the wall and floor behind the victim). `rand` yields
/// uniform `0.0..1.0`.
#[must_use]
pub fn gore_splatter_endpoints(
    origin: glam::Vec3,
    push: Option<glam::Vec3>,
    mut rand: impl FnMut() -> f32,
) -> [glam::Vec3; GORE_SPLATTER_RAYS] {
    std::array::from_fn(|i| {
        // Golden-angle spiral for even coverage, jittered so every gib paints differently.
        let t = (i as f32 + 0.5 + (rand() - 0.5) * 0.8) / GORE_SPLATTER_RAYS as f32;
        let z = 0.6 - 1.6 * t.clamp(0.0, 1.0);
        let r = (1.0 - z * z).max(0.0).sqrt();
        let phi = i as f32 * 2.399_963 + rand() * 0.6;
        let sphere =
            glam::Vec3::new(r * phi.cos(), r * phi.sin(), z).normalize_or(glam::Vec3::NEG_Z);
        let (dir, reach) = match push {
            Some(push) => {
                let dir = (sphere + push * GORE_SPLATTER_DIRECTIONAL_BIAS).normalize_or(sphere);
                // Blood carries further in the direction it was blown.
                (dir, 1.0 + 0.6 * dir.dot(push).max(0.0))
            }
            None => (sphere, 1.0),
        };
        origin + dir * (GORE_SPLATTER_REACH * reach * (0.6 + 0.4 * rand()))
    })
}

/// `CG_LoseHat` launch velocity for the knock-off direction `dir` (native Z-up).
#[must_use]
pub fn lose_hat_velocity(dir: glam::Vec3, mut rand: impl FnMut() -> f32) -> glam::Vec3 {
    glam::Vec3::new(
        dir.x * (0.75 + rand()) * GIB_VELOCITY,
        dir.y * (0.75 + rand()) * GIB_VELOCITY,
        GIB_JUMP - 50.0 + dir.z * (0.5 + rand()) * GIB_VELOCITY,
    )
}

/// Approximate `tag_mouth` height above a player origin for its stance (standing, crouching,
/// prone / dead), from the stock view heights minus the eye-to-mouth drop.
#[must_use]
pub const fn mouth_height(e_flags: i32) -> f32 {
    if e_flags & (EF_DEAD | EF_PRONE) != 0 {
        -12.0
    } else if e_flags & EF_CROUCHING != 0 {
        12.0
    } else {
        36.0
    }
}

/// `character->accModels[ACC_HAT]` and its `accSkins[ACC_HAT]` (`<model>_<skin>.skin`).
#[must_use]
pub fn hat_model(character: &LoadedCharacter) -> Option<FragmentModel> {
    let hat = character
        .accessories
        .iter()
        .find(|a| a.kind == AccessoryKind::Hat)?;
    let skin = character.def.skin.as_deref().map(|skin| {
        let stem = hat
            .model_path
            .rfind('.')
            .map_or(hat.model_path.as_str(), |dot| &hat.model_path[..dot]);
        format!("{stem}_{skin}.skin")
    });
    Some(FragmentModel {
        path: hat.model_path.clone(),
        skin,
    })
}

/// Per-client last-seen raw `entity_event_t` for [`spawn_lost_hats_system`].
#[derive(Debug, Clone)]
pub struct ClientEventHistory([Option<i32>; NATIVE_MAX_CLIENTS]);

impl Default for ClientEventHistory {
    fn default() -> Self {
        Self([None; NATIVE_MAX_CLIENTS])
    }
}

/// Calls `on_event` for each client entity (`0..max_clients`) whose raw `entity_event_t`
/// changed since the previous frame and matches `event`, then clears slots for clients absent
/// from this snapshot (`CG_CheckEvents`) using a `u128` seen bitmask in a single `O(E)` pass.
pub fn for_each_client_event_in<'a>(
    previous: &mut [Option<i32>],
    max_clients: usize,
    entities: impl IntoIterator<Item = &'a InterpolatedEntity>,
    event: EntityEvent,
    mut on_event: impl FnMut(&'a InterpolatedEntity),
) {
    let limit = max_clients.min(previous.len()).min(u128::BITS as usize);
    let mut seen: u128 = 0;
    for ent in entities {
        let Ok(slot) = usize::try_from(ent.number) else {
            continue;
        };
        if slot >= limit {
            continue;
        }
        seen |= 1u128 << slot;
        let raw = ent.state.event;
        if previous[slot].replace(raw) == Some(raw) {
            continue;
        }
        if EntityEvent::from_raw(raw & EV_EVENT_MASK) == event {
            on_event(ent);
        }
    }
    for (slot, prev) in previous.iter_mut().enumerate() {
        if slot >= limit || (seen & (1u128 << slot)) == 0 {
            *prev = None;
        }
    }
}

/// Classic 64-slot wrapper over [`for_each_client_event_in`].
pub fn for_each_client_event<'a>(
    previous: &mut [Option<i32>; MAX_CLIENTS],
    entities: impl IntoIterator<Item = &'a InterpolatedEntity>,
    event: EntityEvent,
    on_event: impl FnMut(&'a InterpolatedEntity),
) {
    for_each_client_event_in(previous, MAX_CLIENTS, entities, event, on_event);
}

/// Raw xorshift32 step (`rand()`).
fn next_u32(state: &mut u32) -> u32 {
    let mut x = if *state == 0 { 0x2545_F491 } else { *state };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

/// Uniform `0.0..1.0` xorshift (`random()`).
fn next_rand(state: &mut u32) -> f32 {
    (next_u32(state) >> 8) as f32 / (1u32 << 24) as f32
}

/// The hat `rig` loses on a headshot / gib: its `ACC_HAT` model.
#[must_use]
pub fn lost_hat_model(rig: &CharacterRig) -> Option<FragmentModel> {
    hat_model(&rig.character)
}

/// Projects bounded blood splatter decals around a gibbed body (`body_origin_et`), enforcing
/// [`MAX_GIB_SPLATTER_TRACES_PER_GIB`], [`MAX_GIB_SPLATTER_DECALS_PER_GIB`], and the shared
/// per-frame [`MAX_GIB_SPLATTER_DECALS_PER_FRAME`] budget (`frame_decals`) (#124).
///
/// Traces up to 2 close `GIB_BLOOD_DOTS` rays (ray 0 straight down onto the floor plus 1
/// diagonal) followed by [`GORE_SPLATTER_RAYS`] directional wide-splatter rays, returning
/// `(traces_performed, decals_emitted)` for this gib.
pub fn project_gib_blood_splatters(
    clip: &etgold_physics::ClipMap,
    body_origin_et: glam::Vec3,
    push: Option<glam::Vec3>,
    frame_decals: &mut usize,
    mut rand: impl FnMut() -> f32,
    mut emit_decal: impl FnMut(SpawnDecalEvent),
) -> (usize, usize) {
    if *frame_decals >= MAX_GIB_SPLATTER_DECALS_PER_FRAME {
        return (0, 0);
    }
    let mut gib_traces = 0usize;
    let mut gib_decals = 0usize;
    let mut trace_and_splat = |end_et: glam::Vec3, radius: &mut dyn FnMut(f32) -> f32| -> bool {
        if gib_traces >= MAX_GIB_SPLATTER_TRACES_PER_GIB
            || gib_decals >= MAX_GIB_SPLATTER_DECALS_PER_GIB
            || *frame_decals >= MAX_GIB_SPLATTER_DECALS_PER_FRAME
        {
            return false;
        }
        gib_traces += 1;
        let tr = clip.box_trace(
            body_origin_et,
            end_et,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            etgold_physics::CONTENTS_SOLID,
        );
        if tr.fraction < 1.0 && !tr.start_solid {
            gib_decals += 1;
            *frame_decals += 1;
            emit_decal(SpawnDecalEvent {
                pos: et_to_bevy_pos(body_origin_et.lerp(end_et, tr.fraction)),
                normal: et_to_bevy_pos(tr.plane_normal).normalize_or(Vec3::Y),
                radius: radius(tr.fraction),
                kind: DecalKind::Blood,
                rotation: None,
            });
        }
        true
    };

    // Close blood dots: down ray onto the floor directly under the body plus one diagonal ray.
    let dot_endpoints = gib_blood_dot_endpoints(body_origin_et, &mut rand);
    for &end_et in dot_endpoints.iter().take(2) {
        if !trace_and_splat(end_et, &mut |_| GIB_BLOOD_DOT_RADIUS) {
            break;
        }
    }

    // Wide directional splatter painted over nearby floors, walls and ceilings.
    let splatter_endpoints = gore_splatter_endpoints(body_origin_et, push, &mut rand);
    for end_et in splatter_endpoints {
        if !trace_and_splat(end_et, &mut |fraction| {
            GIB_BLOOD_DOT_RADIUS * (0.8 + 1.4 * (1.0 - fraction)) * (0.8 + 0.5 * rand())
        }) {
            break;
        }
    }
    (gib_traces, gib_decals)
}

/// Spawns a flying helmet (`CG_LoseHat`) at `origin_et` along `dir_et`, bounded by `lost_hats`.
fn spawn_lost_hat(
    commands: &mut Commands,
    lost_hats: Option<&mut LostHatRing>,
    model: FragmentModel,
    origin_et: glam::Vec3,
    dir_et: glam::Vec3,
    rng: &mut u32,
) -> Entity {
    let vel = lose_hat_velocity(dir_et, || next_rand(rng));
    // `angles.trDelta = (0, (100 + (rand() & 500)) - 300, 400)` deg/s (yaw spin, one flip).
    let yaw_rate = (100 + (next_u32(rng) & 500) as i32 - 300) as f32;
    let life = gib_lifetime_secs_rand(|| next_rand(rng));
    let entity = commands
        .spawn((
            Name::new("LostHat"),
            Transform::from_translation(et_to_bevy_pos(origin_et)),
            Visibility::Visible,
            ShellCasingPhysics {
                velocity: et_to_bevy_pos(vel),
                angular_velocity: Vec3::new(400f32.to_radians(), yaw_rate.to_radians(), 0.0),
            },
            WorldBounce {
                bounces_remaining: 4,
                bounce_factor: HAT_BOUNCE_FACTOR,
            },
            EphemeralVfx {
                remaining_sec: life,
            },
            FragmentFade::new(FRAGMENT_FADE_SECS),
            model,
        ))
        .id();
    if let Some(ring) = lost_hats
        && let Some(oldest) = ring.push(entity)
    {
        commands.entity(oldest).try_despawn();
    }
    entity
}

/// `PostUpdate`: `EV_LOSE_HAT` launches the character's helmet (`CG_LoseHat`): it flies from
/// the posed `tag_mouth` along the knock-off direction, spins once and bounces for 15-25 s.
#[allow(clippy::too_many_arguments)]
pub fn spawn_lost_hats_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    clock: Option<Res<crate::render::PresentationClock>>,
    rigs: Query<(&CharacterAnimState, &CharacterRig, &Transform)>,
    (mut lost_hats, alive_hats): (Option<ResMut<LostHatRing>>, Query<(), With<EphemeralVfx>>),
    mut previous: Local<ClientEventHistory>,
    (mut rng, mut last_clock_epoch): (Local<u32>, Local<u64>),
) {
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if epoch_reset {
        if let Some(s) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("lost_hats", 0))
        {
            *rng = s;
        }
        if let Some(c) = clock.as_deref()
            && let Some(ring) = lost_hats.as_deref_mut()
        {
            for entity in ring.drain_on_epoch(c.epoch()) {
                commands.entity(entity).try_despawn();
            }
        }
    } else if *rng == 0
        && let Some(s) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("lost_hats", 0))
    {
        *rng = s;
    }
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        previous.0.fill(None);
        if let Some(ring) = lost_hats.as_deref_mut() {
            for entity in ring.drain() {
                commands.entity(entity).try_despawn();
            }
        }
        return;
    }
    if let Some(ring) = lost_hats.as_deref_mut() {
        ring.retain_alive(|e| alive_hats.contains(e));
    }
    // `G_AddEvent(targ, EV_LOSE_HAT, ...)` lands on the headshot client's own entity.
    let rng = &mut *rng;
    let max_clients = session.cgame.events.profile().max_clients();
    for_each_client_event_in(
        &mut previous.0,
        max_clients,
        session.cgame.interpolated_entities(),
        EntityEvent::LoseHat,
        |ent| {
            let Some((_, rig, tf)) = rigs
                .iter()
                .find(|(state, _, _)| state.client_num == ent.number)
            else {
                return;
            };
            let Some(model) = lost_hat_model(rig) else {
                return;
            };
            let dir = decode_byte_dir(ent.state.event_parm);
            let origin = rig
                .world_mouth_origin(bevy_to_et_pos(tf.translation))
                .unwrap_or_else(|| ent.origin + glam::Vec3::Z * mouth_height(ent.e_flags));
            spawn_lost_hat(
                &mut commands,
                lost_hats.as_deref_mut(),
                model,
                origin,
                dir,
                rng,
            );
        },
    );
}

/// `PostUpdate` (after `net_frame_system`, before `sync_live_entities_system`): executes
/// `CG_GibPlayer` for every `EV_GIB_PLAYER` in `frame.output.gibs` while the gibbed body's
/// [`CharacterRig`] is still alive in the ECS before `ET_INVISIBLE` despawns it.
///
/// Samples posed skeletal `gibTags[]`, spawns junction blood clouds (`CG_ParticleBloodCloud`),
/// projects bounded floor/wall blood splatters, launches gib chunks with `CG_LaunchGib`
/// orientation/spin/lifetime, and knocks off the helmet (`CG_LoseHat`) if not already lost.
#[allow(clippy::too_many_arguments)]
pub fn spawn_player_gibs_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    (gore, clock): (
        Option<Res<GoreSettings>>,
        Option<Res<crate::render::PresentationClock>>,
    ),
    rigs: Query<(&CharacterAnimState, &CharacterRig, &Transform)>,
    (mut lost_hats, alive_hats): (Option<ResMut<LostHatRing>>, Query<(), With<EphemeralVfx>>),
    mut vfx: MessageWriter<SpawnVfxEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    (mut rng, mut last_clock_epoch): (Local<u32>, Local<u64>),
    mut blasts: Local<Vec<(glam::Vec3, i32)>>,
) {
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if epoch_reset {
        if let Some(s) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("player_gibs", 0))
        {
            *rng = s;
        }
        blasts.clear();
        if let Some(c) = clock.as_deref()
            && let Some(ring) = lost_hats.as_deref_mut()
        {
            for entity in ring.drain_on_epoch(c.epoch()) {
                commands.entity(entity).try_despawn();
            }
        }
    } else if *rng == 0
        && let Some(s) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("player_gibs", 0))
    {
        *rng = s;
    }
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        blasts.clear();
        if let Some(ring) = lost_hats.as_deref_mut() {
            for entity in ring.drain() {
                commands.entity(entity).try_despawn();
            }
        }
        return;
    }
    // Remember recent explosions so a body blown apart by one flies away from the blast rather
    // than from whoever threw it (the server's `EV_GIB_PLAYER` direction points away from the
    // attacker, which is only right for bullets and direct hits).
    let now_ms = frame.cg_time_ms;
    blasts.retain(|(_, t)| (0..=GORE_BLAST_MEMORY_MS).contains(&now_ms.wrapping_sub(*t)));
    for ev in &frame.output.vfx {
        if ev.kind == VfxKind::Explosion
            && ev.origin.is_finite()
            && !blasts
                .iter()
                .any(|(o, _)| o.distance_squared(ev.origin) < 1.0)
        {
            if blasts.len() >= 64 {
                blasts.remove(0);
            }
            blasts.push((ev.origin, now_ms));
        }
    }
    if frame.output.gibs.is_empty() {
        return;
    }
    if let Some(ring) = lost_hats.as_deref_mut() {
        ring.retain_alive(|e| alive_hats.contains(e));
    }
    let gore = gore.map(|g| *g).unwrap_or_default();
    let clip = session.link.clipmap.as_deref();
    let legacy = session.cgame.events.profile() != ProtocolProfile::Et260b;
    let entities = session.cgame.interpolated_entities();
    let rng = &mut *rng;

    let stock_models: Vec<String> = STOCK_GIB_MODELS.iter().map(|p| (*p).to_owned()).collect();
    let mut frame_splatter_decals = 0usize;

    for gib in &frame.output.gibs {
        let matched_rig = (gib.body_entity_num >= 0).then(|| {
            rigs.iter()
                .find(|(state, _, _)| state.client_num == gib.body_entity_num)
        });
        let matched_rig = matched_rig.flatten();
        let body_ent = (gib.body_entity_num >= 0)
            .then(|| entities.iter().find(|e| e.number == gib.body_entity_num))
            .flatten();

        let body_origin_et = matched_rig
            .map(|(_, _, tf)| bevy_to_et_pos(tf.translation))
            .unwrap_or(gib.origin);
        let e_flags = matched_rig
            .map(|(state, _, _)| state.e_flags)
            .or_else(|| body_ent.map(|e| e.e_flags))
            .unwrap_or(0);
        let fallback_yaw = body_ent.map_or(0.0, |e| e.angles.y);

        let tag_poses = match matched_rig {
            Some((_, rig, _)) => {
                let posed = rig.world_gib_tags(body_origin_et);
                if posed.iter().any(Option::is_some) {
                    posed
                } else {
                    fallback_gib_tag_poses(body_origin_et, fallback_yaw, e_flags)
                }
            }
            None => fallback_gib_tag_poses(body_origin_et, fallback_yaw, e_flags),
        };

        // Where the damage came from: away from a nearby explosion, else the server direction.
        let damage_dir = gore_blast_dir(body_origin_et, &blasts, now_ms).unwrap_or(gib.dir);
        let push = gore_push_dir(damage_dir);

        if gore.show_blood {
            // Junction blood clouds (`CG_ParticleBloodCloud` along each connected limb pair).
            for (from_idx, to_idx) in GIB_JUNCTIONS {
                if let (Some(from_tag), Some(to_tag)) = (tag_poses[from_idx], tag_poses[to_idx]) {
                    let dir_et = (from_tag.origin - to_tag.origin).normalize_or_zero();
                    vfx.write(SpawnVfxEvent::BloodPuff {
                        pos: et_to_bevy_pos(from_tag.origin),
                        normal: et_to_bevy_pos(dir_et),
                        scale: GORE_JUNCTION_CLOUD_SCALE,
                    });
                }
            }

            // Bounded floor/wall blood splatters (per-gib + per-frame global decal cap, #124).
            if gore.blood_time_secs > 0
                && let Some(clip) = clip
            {
                project_gib_blood_splatters(
                    clip,
                    body_origin_et,
                    push,
                    &mut frame_splatter_decals,
                    || next_rand(rng),
                    |event| {
                        decals.write(event);
                    },
                );
            }
        }

        if gore.gibs_enabled() {
            let models: &[String] = matched_rig
                .map(|(_, rig, _)| rig.character.gib_models.as_slice())
                .filter(|m| !m.is_empty())
                .unwrap_or(&stock_models);
            let launched = launch_posed_character_gibs(
                models,
                &tag_poses,
                body_origin_et,
                damage_dir,
                legacy,
                gib.heavy_direct_gib,
                || next_rand(rng),
            );
            let mut chunks: Vec<PlayerGibChunk> =
                Vec::with_capacity(launched.len() * (1 + GORE_SCRAPS_PER_CHUNK));
            for (model, pose, vel_et) in launched {
                // Blow the body apart along the kill direction: every chunk carries at least
                // `GORE_DIRECTIONAL_SPEED` (with some per-chunk variation) away from the killer.
                let vel_et = match push {
                    Some(push) => gore_directional_velocity(
                        vel_et * GORE_LAUNCH_SCALE,
                        push,
                        GORE_DIRECTIONAL_SPEED * (0.75 + 0.5 * next_rand(rng)),
                    ),
                    None => vel_et * GORE_LAUNCH_SCALE,
                };
                // Shredded scraps: smaller copies of the same body part torn off in a wider,
                // faster spray around the main chunk (no GPU blood-trail emitter attached).
                for _ in 0..GORE_SCRAPS_PER_CHUNK {
                    let jitter = glam::Vec3::new(
                        next_rand(rng) * 2.0 - 1.0,
                        next_rand(rng) * 2.0 - 1.0,
                        next_rand(rng) * 1.5 - 0.25,
                    );
                    let scatter = match push {
                        Some(push) => {
                            jitter * (GIB_JUMP * 0.6)
                                + push * (GIB_JUMP * (0.4 + 0.8 * next_rand(rng)))
                        }
                        None => jitter * (GIB_JUMP * (0.6 + 0.8 * next_rand(rng))),
                    };
                    let spin = gib_angular_velocity_bevy(|| next_u32(rng)) * 2.5;
                    chunks.push(PlayerGibChunk {
                        model: model.clone(),
                        pos: et_to_bevy_pos(pose.origin),
                        rotation: et_axis_to_bevy_rotation(pose.axis),
                        velocity: et_to_bevy_pos(vel_et + scatter),
                        angular_velocity: spin,
                        lifetime_sec: gib_lifetime_secs_rand(|| next_rand(rng)),
                        scale: GORE_SCRAP_SCALE.0
                            + (GORE_SCRAP_SCALE.1 - GORE_SCRAP_SCALE.0) * next_rand(rng),
                        is_main_chunk: false,
                    });
                }
                chunks.push(PlayerGibChunk {
                    model,
                    pos: et_to_bevy_pos(pose.origin),
                    rotation: et_axis_to_bevy_rotation(pose.axis),
                    velocity: et_to_bevy_pos(vel_et),
                    angular_velocity: gib_angular_velocity_bevy(|| next_u32(rng)) * 1.5,
                    lifetime_sec: gib_lifetime_secs_rand(|| next_rand(rng)),
                    scale: GORE_CHUNK_SCALE,
                    is_main_chunk: true,
                });
            }
            let on_fire = body_ent.is_some_and(|e| {
                e.state.on_fire_start > 0
                    && e.state.on_fire_start < frame.cg_time_ms
                    && e.state.on_fire_end > frame.cg_time_ms
            });
            if !chunks.is_empty() {
                vfx.write(SpawnVfxEvent::PlayerGibs { chunks, on_fire });
            }
        }

        // `CG_GibPlayer`: knock off the helmet if the player hadn't already lost it.
        if e_flags & EF_HEADSHOT == 0
            && let Some((_, rig, _)) = matched_rig
            && let Some(model) = lost_hat_model(rig)
        {
            let mouth = rig
                .world_mouth_origin(body_origin_et)
                .unwrap_or_else(|| body_origin_et + glam::Vec3::Z * mouth_height(e_flags));
            // Knocked off upward, leaning the way the body was blown apart.
            let hat_dir = push.map_or(glam::Vec3::Z, |p| (p * 2.0 + glam::Vec3::Z).normalize());
            spawn_lost_hat(
                &mut commands,
                lost_hats.as_deref_mut(),
                model,
                mouth,
                hat_dir,
                rng,
            );
        }
    }
}

/// `Update`: shrinks [`FragmentFade`] entities (gibs, lost hats) smoothly to zero scale over
/// their final `fade_secs` seconds without cloning shared materials or switching pipelines from
/// opaque to alpha-blended.
pub fn tick_fragment_fade_system(
    mut fragments: Query<(&EphemeralVfx, &mut FragmentFade, &mut Transform)>,
) {
    for (vfx, mut fade, mut transform) in &mut fragments {
        if vfx.remaining_sec > fade.fade_secs || fade.fade_secs <= 0.0 {
            continue;
        }
        let base_scale = *fade.base_scale.get_or_insert(transform.scale);
        let t = (vfx.remaining_sec / fade.fade_secs).clamp(0.0, 1.0);
        transform.scale = base_scale * t;
    }
}

/// `PostUpdate`: syncs [`BrassModelCache`] and [`GibModelCache`] once per mounted VFS and
/// replaces each new [`FragmentModel`]'s placeholder mesh with the model's frame-0 surfaces (kept
/// as is when the model is missing).
pub fn attach_fragment_models_system(
    mut commands: Commands,
    pending: Query<(Entity, &FragmentModel, Has<GibChunk>), Without<FragmentModelResolved>>,
    vfs: Option<Res<MapVfsResource>>,
    cache: Option<ResMut<WeaponAssetCache>>,
    assets: Option<HeldWeaponAssetParams>,
    (mut brass, mut gibs): (
        Option<ResMut<BrassModelCache>>,
        Option<ResMut<GibModelCache>>,
    ),
) {
    let Some(vfs) = vfs else {
        if brass.as_deref().is_some_and(|b| b.vfs_id() != 0)
            && let Some(brass) = brass.as_deref_mut()
        {
            brass.clear();
        }
        if gibs.as_deref().is_some_and(|g| g.vfs_id() != 0)
            && let Some(gibs) = gibs.as_deref_mut()
        {
            gibs.clear();
        }
        return;
    };
    let need_brass_sync = brass.as_deref().is_some_and(|b| b.needs_sync(&vfs.vfs));
    let need_gib_sync = gibs.as_deref().is_some_and(|g| g.needs_sync(&vfs.vfs));
    if pending.is_empty() && !need_brass_sync && !need_gib_sync {
        return;
    }
    let (Some(mut cache), Some(mut assets)) = (cache, assets) else {
        return;
    };
    cache.sync_vfs(&vfs.vfs);
    let mut ctx = assets.ctx(&vfs);
    if need_brass_sync && let Some(brass) = brass.as_deref_mut() {
        brass.sync(&vfs.vfs, &mut cache, &mut ctx);
    }
    if need_gib_sync && let Some(gibs) = gibs.as_deref_mut() {
        gibs.sync(&vfs.vfs, &mut cache, &mut ctx);
    }
    for (entity, fragment, is_gib) in &pending {
        commands.entity(entity).insert(FragmentModelResolved);
        let parts = cache.static_parts(&fragment.path, fragment.skin.as_deref(), &mut ctx);
        if is_gib
            && fragment.skin.is_none()
            && let Some(gibs) = gibs.as_deref_mut()
        {
            gibs.insert(&fragment.path, parts.clone());
        }
        let Some(parts) = parts else {
            continue;
        };
        commands
            .entity(entity)
            .remove::<(Mesh3d, MeshMaterial3d<StandardMaterial>)>();
        for (mesh, material) in parts.iter() {
            material
                .spawn_mesh(&mut commands, mesh.clone(), Transform::IDENTITY, entity)
                .insert(NotShadowCaster);
        }
    }
}

#[cfg(test)]
mod native_tests {
    use super::*;
    use etgold_net::EntityState;

    #[test]
    fn native_client_event_history_tracks_slots_64_to_127() {
        let ent = |number: i32, event: i32, parm: i32| InterpolatedEntity {
            number,
            e_type: 1,
            e_flags: 0,
            origin: glam::Vec3::ZERO,
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: number,
            team_num: 0,
            teleported: false,
            state: EntityState {
                number,
                event,
                event_parm: parm,
                ..EntityState::default()
            },
        };
        let lose_hat = EntityEvent::LoseHat.as_raw();
        let mut history = ClientEventHistory::default();
        let frame = [
            ent(64, lose_hat, 10),
            ent(127, lose_hat, 20),
            ent(128, lose_hat, 30),
        ];

        // Classic 64-slot limit ignores slot 64.
        let mut classic_fired = Vec::new();
        for_each_client_event_in(
            &mut history.0,
            MAX_CLIENTS,
            &frame,
            EntityEvent::LoseHat,
            |e| {
                classic_fired.push((e.number, e.state.event_parm));
            },
        );
        assert!(classic_fired.is_empty());

        // Native 128-slot limit fires 64 and 127 while ignoring 128.
        let mut native_fired = Vec::new();
        for_each_client_event_in(
            &mut history.0,
            NATIVE_MAX_CLIENTS,
            &frame,
            EntityEvent::LoseHat,
            |e| {
                native_fired.push((e.number, e.state.event_parm));
            },
        );
        assert_eq!(native_fired, [(64, 10), (127, 20)]);

        // Absent slots clear via the u128 bitmask and fire again on re-entry.
        for_each_client_event_in(
            &mut history.0,
            NATIVE_MAX_CLIENTS,
            &[],
            EntityEvent::LoseHat,
            |_| {},
        );
        assert_eq!(history.0[64], None);
        assert_eq!(history.0[127], None);
    }
}
