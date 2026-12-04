//! Pure-Rust gib launch, blood splatter raycasting, hat kinematics, and client event helpers.

use bevy::prelude::*;
use etgold_cgame::InterpolatedEntity;
use etgold_cgame::bg_public::{EF_CROUCHING, EF_PRONE};
use etgold_cgame::events::{EV_EVENT_MASK, EntityEvent};
use etgold_models::{AccessoryKind, LoadedCharacter, TagPose, angles_to_axis};
use etgold_net::NATIVE_MAX_CLIENTS;

use super::caches::FragmentModel;
use crate::render::characters::{CharacterRig, EF_DEAD};
use crate::render::coords::et_to_bevy_pos;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};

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
/// `GIB_BLOOD_DOTS` rays (kept compact so multi-kill gibs cannot flood BSP traces/decals).
pub const GORE_SPLATTER_RAYS: usize = 4;
/// Maximum total BSP splatter box traces per gibbed player.
pub const MAX_GIB_SPLATTER_TRACES_PER_GIB: usize = 6;
/// Maximum total blood splatter decals projected per gibbed player.
pub const MAX_GIB_SPLATTER_DECALS_PER_GIB: usize = 5;
/// Global per-frame budget for blood splatter decals across all players gibbed on the same frame
/// (guards multi-kill airstrikes/artillery from spiking hundreds of BSP decal projections).
pub const MAX_GIB_SPLATTER_DECALS_PER_FRAME: usize = 12;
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
pub(super) const MAX_CLIENTS: usize = etgold_cgame::MAX_CLIENTS as usize;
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

/// Per-client last-seen raw `entity_event_t` for [`super::spawn_lost_hats_system`].
#[derive(Debug, Clone)]
pub struct ClientEventHistory(pub(super) [Option<i32>; NATIVE_MAX_CLIENTS]);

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
pub(super) fn next_u32(state: &mut u32) -> u32 {
    let mut x = if *state == 0 { 0x2545_F491 } else { *state };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

/// Uniform `0.0..1.0` xorshift (`random()`).
pub(super) fn next_rand(state: &mut u32) -> f32 {
    (next_u32(state) >> 8) as f32 / (1u32 << 24) as f32
}

/// The hat `rig` loses on a headshot / gib: its `ACC_HAT` model.
#[must_use]
pub fn lost_hat_model(rig: &CharacterRig) -> Option<FragmentModel> {
    hat_model(&rig.character)
}

/// Projects bounded blood splatter decals around a gibbed body (`body_origin_et`), enforcing
/// [`MAX_GIB_SPLATTER_TRACES_PER_GIB`], [`MAX_GIB_SPLATTER_DECALS_PER_GIB`], and the shared
/// per-frame [`MAX_GIB_SPLATTER_DECALS_PER_FRAME`] budget (`frame_decals`).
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
