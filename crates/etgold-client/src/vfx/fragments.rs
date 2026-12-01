//! Model-based `LE_FRAGMENT` local entities: brass casings (`cgs.media.*BrassModel`), character
//! gibs (`<mesh>.gibs`, `CG_GibPlayer` / `CG_LaunchGib`) and the helmet knocked off by a headshot
//! (`EV_LOSE_HAT`, `CG_LoseHat`).
//!
//! Fragments spawn with a placeholder mesh (or none) plus a [`FragmentModel`]; once the model
//! loads from the VFS its frame-0 surfaces replace the placeholder. Flight, bounces and lifetime
//! are the shared [`ShellCasingPhysics`] / [`WorldBounce`] / [`EphemeralVfx`] simulation.

use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::events::{EV_EVENT_MASK, EntityEvent, decode_byte_dir};
use etgold_cgame::{CGameModule, InterpolatedEntity, VfxKind};
use etgold_models::{AccessoryKind, LoadedCharacter, TagPose, angles_to_axis};
use etgold_net::ProtocolProfile;
use etgold_vfs::Vfs;

use super::decals::{DecalKind, SpawnDecalEvent};
use super::gore::GoreSettings;
use super::particles::{
    BrassModel, EphemeralVfx, PlayerGibChunk, ShellCasingPhysics, SpawnVfxEvent, WorldBounce,
};
use super::{et_dir_to_bevy, et_pos_to_bevy};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::characters::{
    CharacterAnimState, CharacterRig, EF_CROUCHING, EF_DEAD, EF_HEADSHOT, EF_PRONE,
};
use crate::render::coords::bevy_to_et_pos;
use crate::render::lighting::LightgridLit;
use crate::render::models::{Q3ModelAssetCtx, et_axis_to_bevy_rotation};
use crate::render::seasonal_hat::SeasonalHatPiece;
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
/// ETGold gore: extra splatter rays traced around the body after the `GIB_BLOOD_DOTS`.
pub const GORE_SPLATTER_RAYS: usize = 14;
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
const MAX_CLIENTS: usize = 64;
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
    if !legacy {
        let mut vel = glam::Vec3::new(
            dir.x * (0.5 + rand()) * GIB_VELOCITY * 0.3,
            dir.y * (0.5 + rand()) * GIB_VELOCITY * 0.3,
            GIB_JUMP + dir.z * (0.5 + rand()) * GIB_VELOCITY * 0.5,
        );
        vel += launch_dir * GIB_VELOCITY;
        return vel;
    }

    let direct_heavy_scale = if heavy_direct_gib {
        GIB_HEAVY_DIRECT_SCALE
    } else {
        1.0
    };
    let launch = launch_dir.normalize_or_zero();
    if launch == glam::Vec3::ZERO {
        glam::Vec3::new(
            dir.x * (0.5 + rand()) * GIB_VELOCITY * 0.3,
            dir.y * (0.5 + rand()) * GIB_VELOCITY * 0.3,
            GIB_JUMP + dir.z * (0.5 + rand()) * GIB_VELOCITY * 0.5,
        )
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
pub struct ClientEventHistory([Option<i32>; MAX_CLIENTS]);

impl Default for ClientEventHistory {
    fn default() -> Self {
        Self([None; MAX_CLIENTS])
    }
}

/// Calls `on_event` for each client entity (`0..64`) whose raw `entity_event_t` changed since the
/// previous frame and matches `event`, then clears slots for clients absent from this snapshot
/// (`CG_CheckEvents`) using a `u64` seen bitmask in a single `O(E)` pass.
pub fn for_each_client_event<'a>(
    previous: &mut [Option<i32>; MAX_CLIENTS],
    entities: impl IntoIterator<Item = &'a InterpolatedEntity>,
    event: EntityEvent,
    mut on_event: impl FnMut(&'a InterpolatedEntity),
) {
    let mut seen: u64 = 0;
    for ent in entities {
        let Ok(slot) = usize::try_from(ent.number) else {
            continue;
        };
        if slot >= MAX_CLIENTS {
            continue;
        }
        seen |= 1u64 << slot;
        let raw = ent.state.event;
        if previous[slot].replace(raw) == Some(raw) {
            continue;
        }
        if EntityEvent::from_raw(raw & EV_EVENT_MASK) == event {
            on_event(ent);
        }
    }
    for (slot, prev) in previous.iter_mut().enumerate() {
        if seen & (1u64 << slot) == 0 {
            *prev = None;
        }
    }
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

/// What a knocked-off hat looks like.
#[derive(Debug, Clone)]
pub enum LostHatModel {
    /// The character's own `ACC_HAT` model.
    Stock(FragmentModel),
    /// The seasonal Santa hat it was wearing instead (#22).
    Seasonal(SeasonalHatPiece),
}

/// The hat `rig` loses on a headshot / gib: its Santa hat if it wears one, else its `ACC_HAT`.
#[must_use]
pub fn lost_hat_model(rig: &CharacterRig) -> Option<LostHatModel> {
    match &rig.seasonal_hat {
        Some(hat) => Some(LostHatModel::Seasonal(hat.clone())),
        None => hat_model(&rig.character).map(LostHatModel::Stock),
    }
}

/// Spawns a flying helmet (`CG_LoseHat`) at `origin_et` along `dir_et`.
fn spawn_lost_hat(
    commands: &mut Commands,
    model: LostHatModel,
    origin_et: glam::Vec3,
    dir_et: glam::Vec3,
    rng: &mut u32,
) {
    let vel = lose_hat_velocity(dir_et, || next_rand(rng));
    // `angles.trDelta = (0, (100 + (rand() & 500)) - 300, 400)` deg/s (yaw spin, one flip).
    let yaw_rate = (100 + (next_u32(rng) & 500) as i32 - 300) as f32;
    let life = gib_lifetime_secs_rand(|| next_rand(rng));
    let hat = commands
        .spawn((
            Name::new("LostHat"),
            Transform::from_translation(et_pos_to_bevy(origin_et)),
            Visibility::Visible,
            ShellCasingPhysics {
                velocity: et_dir_to_bevy(vel),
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
        ))
        .id();
    match model {
        LostHatModel::Stock(model) => {
            commands.entity(hat).insert(model);
        }
        LostHatModel::Seasonal(piece) => {
            if piece.lit {
                commands.entity(hat).insert(LightgridLit::new());
            }
            piece.material.spawn_lightgrid_child(
                commands,
                piece.mesh,
                Transform::from_scale(Vec3::splat(piece.scale)),
                hat,
                false,
                piece.lit,
            );
        }
    }
}

/// `PostUpdate`: `EV_LOSE_HAT` launches the character's helmet (`CG_LoseHat`): it flies from
/// the posed `tag_mouth` along the knock-off direction, spins once and bounces for 15-25 s.
pub fn spawn_lost_hats_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    rigs: Query<(&CharacterAnimState, &CharacterRig, &Transform)>,
    mut previous: Local<ClientEventHistory>,
    mut rng: Local<u32>,
) {
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        previous.0.fill(None);
        return;
    }
    // `G_AddEvent(targ, EV_LOSE_HAT, ...)` lands on the headshot client's own entity.
    let rng = &mut *rng;
    for_each_client_event(
        &mut previous.0,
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
            spawn_lost_hat(&mut commands, model, origin, dir, rng);
        },
    );
}

/// `PostUpdate` (after `net_frame_system`, before `sync_live_entities_system`): executes
/// `CG_GibPlayer` for every `EV_GIB_PLAYER` in `frame.output.gibs` while the gibbed body's
/// [`CharacterRig`] is still alive in the ECS before `ET_INVISIBLE` despawns it.
///
/// Samples posed skeletal `gibTags[]`, spawns junction blood clouds (`CG_ParticleBloodCloud`),
/// projects `GIB_BLOOD_DOTS` floor/wall splatters, launches gib chunks with `CG_LaunchGib`
/// orientation/spin/lifetime, and knocks off the helmet (`CG_LoseHat`) if not already lost.
#[allow(clippy::too_many_arguments)]
pub fn spawn_player_gibs_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    gore: Option<Res<GoreSettings>>,
    rigs: Query<(&CharacterAnimState, &CharacterRig, &Transform)>,
    mut vfx: MessageWriter<SpawnVfxEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    mut rng: Local<u32>,
    mut blasts: Local<Vec<(glam::Vec3, i32)>>,
) {
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        blasts.clear();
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
    let gore = gore.map(|g| *g).unwrap_or_default();
    let clip = session.link.clipmap.as_deref();
    let legacy = session.cgame.events.profile() == ProtocolProfile::EtLegacy;
    let entities = session.cgame.interpolated_entities();
    let rng = &mut *rng;

    let stock_models: Vec<String> = STOCK_GIB_MODELS.iter().map(|p| (*p).to_owned()).collect();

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
                        pos: et_pos_to_bevy(from_tag.origin),
                        normal: et_dir_to_bevy(dir_et),
                        scale: GORE_JUNCTION_CLOUD_SCALE,
                    });
                }
            }

            // `GIB_BLOOD_DOTS`: trace up to 6 rays around `playerOrigin`, stopping after 4 hits.
            if gore.blood_time_secs > 0
                && let Some(clip) = clip
            {
                let endpoints = gib_blood_dot_endpoints(body_origin_et, || next_rand(rng));
                let mut count = 0usize;
                for end_et in endpoints {
                    let tr = clip.box_trace(
                        body_origin_et,
                        end_et,
                        glam::Vec3::ZERO,
                        glam::Vec3::ZERO,
                        0,
                        etgold_physics::CONTENTS_SOLID,
                    );
                    if tr.fraction < 1.0 && !tr.start_solid {
                        let hit_et = body_origin_et.lerp(end_et, tr.fraction);
                        decals.write(SpawnDecalEvent {
                            pos: et_pos_to_bevy(hit_et),
                            normal: et_dir_to_bevy(tr.plane_normal).normalize_or(Vec3::Y),
                            radius: GIB_BLOOD_DOT_RADIUS,
                            kind: DecalKind::Blood,
                            rotation: None,
                        });
                        count += 1;
                        if count > GIB_BLOOD_DOTS {
                            break;
                        }
                    }
                }

                // Wide splatter painted over nearby floors, walls and ceilings.
                for end_et in gore_splatter_endpoints(body_origin_et, push, || next_rand(rng)) {
                    let tr = clip.box_trace(
                        body_origin_et,
                        end_et,
                        glam::Vec3::ZERO,
                        glam::Vec3::ZERO,
                        0,
                        etgold_physics::CONTENTS_SOLID,
                    );
                    if tr.fraction < 1.0 && !tr.start_solid {
                        let hit_et = body_origin_et.lerp(end_et, tr.fraction);
                        // Closer surfaces catch bigger, heavier splashes.
                        let radius = GIB_BLOOD_DOT_RADIUS
                            * (0.8 + 1.4 * (1.0 - tr.fraction))
                            * (0.8 + 0.5 * next_rand(rng));
                        decals.write(SpawnDecalEvent {
                            pos: et_pos_to_bevy(hit_et),
                            normal: et_dir_to_bevy(tr.plane_normal).normalize_or(Vec3::Y),
                            radius,
                            kind: DecalKind::Blood,
                            rotation: None,
                        });
                    }
                }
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
                // faster spray around the main chunk (a cone along the kill direction).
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
                        pos: et_pos_to_bevy(pose.origin),
                        rotation: et_axis_to_bevy_rotation(pose.axis),
                        velocity: et_dir_to_bevy(vel_et + scatter),
                        angular_velocity: spin,
                        lifetime_sec: gib_lifetime_secs_rand(|| next_rand(rng)),
                        scale: GORE_SCRAP_SCALE.0
                            + (GORE_SCRAP_SCALE.1 - GORE_SCRAP_SCALE.0) * next_rand(rng),
                    });
                }
                chunks.push(PlayerGibChunk {
                    model,
                    pos: et_pos_to_bevy(pose.origin),
                    rotation: et_axis_to_bevy_rotation(pose.axis),
                    velocity: et_dir_to_bevy(vel_et),
                    angular_velocity: gib_angular_velocity_bevy(|| next_u32(rng)) * 1.5,
                    lifetime_sec: gib_lifetime_secs_rand(|| next_rand(rng)),
                    scale: GORE_CHUNK_SCALE,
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
            spawn_lost_hat(&mut commands, model, mouth, hat_dir, rng);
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

/// `PostUpdate`: syncs [`BrassModelCache`] once per mounted VFS and replaces each new
/// [`FragmentModel`]'s placeholder mesh with the model's frame-0 surfaces (kept as is when the
/// model is missing).
pub fn attach_fragment_models_system(
    mut commands: Commands,
    pending: Query<(Entity, &FragmentModel), Without<FragmentModelResolved>>,
    vfs: Option<Res<MapVfsResource>>,
    cache: Option<ResMut<WeaponAssetCache>>,
    assets: Option<HeldWeaponAssetParams>,
    mut brass: Option<ResMut<BrassModelCache>>,
) {
    let Some(vfs) = vfs else {
        if brass.as_deref().is_some_and(|b| b.vfs_id() != 0)
            && let Some(brass) = brass.as_deref_mut()
        {
            brass.clear();
        }
        return;
    };
    let need_brass_sync = brass.as_deref().is_some_and(|b| b.needs_sync(&vfs.vfs));
    if pending.is_empty() && !need_brass_sync {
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
    for (entity, fragment) in &pending {
        commands.entity(entity).insert(FragmentModelResolved);
        let Some(parts) = cache.static_parts(&fragment.path, fragment.skin.as_deref(), &mut ctx)
        else {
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
mod tests {
    use super::*;
    use etgold_net::EntityState;

    fn test_entity(
        number: i32,
        origin: glam::Vec3,
        state: etgold_net::EntityState,
    ) -> InterpolatedEntity {
        InterpolatedEntity {
            number,
            e_type: 1,
            e_flags: 0,
            origin,
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: None,
            model_index: 0,
            weapon: 0,
            client_num: number,
            team_num: 0,
            teleported: false,
            state,
        }
    }

    #[test]
    fn character_gibs_follow_cg_gib_player() {
        let models: Vec<String> = ["foot", "foot", "leg", "leg", "abdomen", "intestine"]
            .iter()
            .map(|m| format!("models/gibs/{m}.md3"))
            .collect();
        let origin = glam::Vec3::new(100.0, 0.0, 40.0);
        let gibs = launch_character_gibs(&models, origin, glam::Vec3::Z, || 0.5);
        // One gib per tag that has a model (6 models < 9 tags).
        assert_eq!(gibs.len(), 6);
        assert_eq!(gibs[0].0, "models/gibs/foot.md3");
        assert_eq!(gibs[0].1, origin + glam::Vec3::new(0.0, -6.0, -20.0));
        for (_, pos, vel) in &gibs {
            // Upward launch `GIB_JUMP + GIB_VELOCITY` plus a small spread away from the body.
            let spread = (*pos - origin).normalize() * (0.225 * GIB_VELOCITY);
            assert!((vel.z - (GIB_JUMP + GIB_VELOCITY + spread.z)).abs() < 1e-3);
            assert!(vel.truncate().length() < 0.3 * GIB_VELOCITY);
        }
        // No launch direction: the outward / upward fallback spray.
        let gibs = launch_character_gibs(&models, origin, glam::Vec3::ZERO, || 0.5);
        assert!(gibs.iter().all(|(_, _, v)| v.z > GIB_JUMP - 40.0));
        // Stock 2.60b has no `.gibs`: nothing launches (the burst keeps its fallback chunks).
        assert!(launch_character_gibs(&[], origin, glam::Vec3::Z, || 0.5).is_empty());
    }

    #[test]
    fn lost_hat_flies_like_cg_lose_hat() {
        let v = lose_hat_velocity(glam::Vec3::X, || 0.25);
        assert!((v.x - GIB_VELOCITY).abs() < 1e-4);
        assert_eq!(v.y, 0.0);
        assert!((v.z - (GIB_JUMP - 50.0)).abs() < 1e-4);
        assert_eq!(mouth_height(0), 36.0);
        assert!(mouth_height(EF_CROUCHING) < mouth_height(0));
        assert!(mouth_height(EF_DEAD) < mouth_height(EF_CROUCHING));
    }

    #[test]
    fn entity_event_changes_fire_once() {
        let ent = |number: i32, event: i32, parm: i32| {
            test_entity(
                number,
                glam::Vec3::ZERO,
                EntityState {
                    event,
                    event_parm: parm,
                    ..EntityState::default()
                },
            )
        };
        let collect = |prev: &mut [Option<i32>; MAX_CLIENTS], frame: &[InterpolatedEntity]| {
            let mut fired = Vec::new();
            for_each_client_event(prev, frame, EntityEvent::LoseHat, |e| {
                fired.push((e.number, e.state.event_parm));
            });
            fired
        };
        let lose_hat = EntityEvent::LoseHat.as_raw();
        let mut prev = [None; MAX_CLIENTS];
        // Non-client entities (>= MAX_CLIENTS or < 0) are safely ignored.
        let frame = [
            ent(3, lose_hat, 7),
            ent(4, 0, 0),
            ent(64, lose_hat, 11),
            ent(-1, lose_hat, 12),
        ];
        assert_eq!(collect(&mut prev, &frame), [(3, 7)]);
        // The same event value on later frames is not re-fired.
        assert!(collect(&mut prev, &frame).is_empty());
        // A new occurrence toggles `EV_EVENT_BITS`.
        let frame = [ent(3, lose_hat | 0x100, 9)];
        assert_eq!(collect(&mut prev, &frame), [(3, 9)]);
        // Client 4 disappeared from the previous frame, so its slot was cleared by the bitmask.
        assert_eq!(prev[4], None);
        // Other events do not launch hats.
        let frame = [ent(3, EntityEvent::FireWeapon.as_raw(), 0)];
        assert!(collect(&mut prev, &frame).is_empty());
        // Client 3 leaves and later returns with the original raw value: fires again.
        assert!(collect(&mut prev, &[]).is_empty());
        assert_eq!(prev[3], None);
        let frame = [ent(3, lose_hat, 5)];
        assert_eq!(collect(&mut prev, &frame), [(3, 5)]);
    }

    #[test]
    fn gib_launch_matches_vanilla_260b_and_etlegacy_formulas() {
        let origin = glam::Vec3::new(0.0, 0.0, 32.0);
        let head = origin + glam::Vec3::new(0.0, 0.0, 28.0);

        // Vanilla 2.60b: always adds `GIB_JUMP` on Z plus `GIB_VELOCITY * gdir`.
        let v_vanilla = gib_launch_velocity(head, origin, glam::Vec3::X, false, false, || 0.5);
        assert!((v_vanilla.x - GIB_VELOCITY).abs() < 1e-3);
        assert!((v_vanilla.z - (GIB_JUMP + 0.5 * GIB_VELOCITY)).abs() < 1e-3);

        // ET:Legacy: scales along `launch_dir`; `heavy_direct_gib` multiplies by 1.75x.
        let v_norm = gib_launch_velocity(head, origin, glam::Vec3::X, true, false, || 0.5);
        let v_heavy = gib_launch_velocity(head, origin, glam::Vec3::X, true, true, || 0.5);
        assert!(v_heavy.x > v_norm.x * 1.7 && v_heavy.x < v_norm.x * 1.8);

        // Lifetime (`15..=25` s) and angular velocity bounds (`CG_LaunchGib`).
        assert!((gib_lifetime_secs_rand(|| 0.0) - 15.0).abs() < 1e-4);
        assert!((gib_lifetime_secs_rand(|| 1.0) - 25.0).abs() < 1e-4);
        let mut s = 1u32;
        for _ in 0..32 {
            let w = gib_angular_velocity_bevy(|| next_u32(&mut s));
            let (wx, wy, wz) = (w.x.to_degrees(), w.y.to_degrees(), w.z.to_degrees());
            assert!((-20.001..=30.001).contains(&wx), "wx={wx}");
            assert!((-200.001..=300.001).contains(&wy), "wy={wy}");
            assert!((-30.001..=20.001).contains(&wz), "wz={wz}");
        }

        // Blood dot rays: ray 0 straight down `-64`, rays 1..6 diagonal `±(40..=80), ±40`.
        let dots = gib_blood_dot_endpoints(origin, || 0.5);
        assert_eq!(dots[0], origin + glam::Vec3::new(0.0, 0.0, -64.0));
        for p in &dots[1..] {
            let d = *p - origin;
            assert!((d.x.abs() - 60.0).abs() < 1e-3);
            assert!((d.y.abs() - 60.0).abs() < 1e-3);
            assert!((d.z.abs() - 40.0).abs() < 1e-3);
        }

        // Prone fallback poses lie near ground height rather than standing `z = +28`.
        let prone = fallback_gib_tag_poses(origin, 0.0, EF_DEAD);
        assert!(prone[8].unwrap().origin.z < origin.z);
    }

    #[test]
    fn fragment_fade_shrinks_transform_only_during_final_second() {
        let mut app = App::new();
        app.add_systems(Update, tick_fragment_fade_system);

        let frag = app
            .world_mut()
            .spawn((
                Transform::from_scale(Vec3::splat(2.0)),
                EphemeralVfx { remaining_sec: 2.0 },
                FragmentFade::new(1.0),
            ))
            .id();

        // Above fade threshold: scale stays untouched.
        app.update();
        assert_eq!(
            app.world().get::<Transform>(frag).unwrap().scale,
            Vec3::splat(2.0)
        );

        // Halfway through final second: shrinks to half its original scale with zero material churn.
        app.world_mut()
            .get_mut::<EphemeralVfx>(frag)
            .unwrap()
            .remaining_sec = 0.5;
        app.update();
        let scale = app.world().get::<Transform>(frag).unwrap().scale;
        assert!((scale - Vec3::splat(1.0)).length() < 1e-4);
    }
}
