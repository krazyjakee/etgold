//! Model-based `LE_FRAGMENT` local entities: brass casings (`cgs.media.*BrassModel`), character
//! gibs (`<mesh>.gibs`, `CG_GibPlayer` / `CG_LaunchGib`) and the helmet knocked off by a headshot
//! (`EV_LOSE_HAT`, `CG_LoseHat`).
//!
//! Fragments spawn with a placeholder mesh (or none) plus a [`FragmentModel`]; once the model
//! loads from the VFS its frame-0 surfaces replace the placeholder. Flight, bounces and lifetime
//! are the shared [`ShellCasingPhysics`] / [`WorldBounce`] / [`EphemeralVfx`] simulation.

use std::collections::HashMap;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::events::{EV_EVENT_MASK, EntityEvent, decode_byte_dir};
use etgold_cgame::{CGameModule, InterpolatedEntity};
use etgold_models::{AccessoryKind, LoadedCharacter};

use super::particles::{EphemeralVfx, ShellCasingPhysics, WorldBounce};
use super::{et_dir_to_bevy, et_pos_to_bevy};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::characters::{
    CharacterAnimState, CharacterRig, EF_CROUCHING, EF_DEAD, EF_PRONE,
};
use crate::render::weapons::{HeldWeaponAssetParams, WeaponAssetCache};

/// `GIB_VELOCITY` (`cg_effects.c`).
pub const GIB_VELOCITY: f32 = 75.0;
/// `GIB_JUMP` (`cg_effects.c`).
pub const GIB_JUMP: f32 = 250.0;
/// `MAX_CLIENTS`.
const MAX_CLIENTS: i32 = 64;
/// `CG_LoseHat` `le->bounceFactor`.
pub const HAT_BOUNCE_FACTOR: f32 = 0.2;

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

/// `CG_GibPlayer` `gibTags`, approximated as offsets (forward, left, up) from the player origin
/// of a standing body: feet, legs, torso, chest, arms, head.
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

/// `CG_GibPlayer`: one gib per `gibTags` entry that has a `gibModels[]` entry, launched along
/// `launch_dir` (`GIB_JUMP + (0.5 + random) * GIB_VELOCITY`) with a small cone spread away from
/// the body origin; a zero `launch_dir` uses the outward / upward fallback spray. `rand` yields
/// uniform `0.0..1.0`.
#[must_use]
pub fn launch_character_gibs(
    gib_models: &[String],
    origin: glam::Vec3,
    launch_dir: glam::Vec3,
    mut rand: impl FnMut() -> f32,
) -> Vec<LaunchedGib> {
    let launch = launch_dir.normalize_or_zero();
    // Steep downward impulses get a small lift (`topDownLift`).
    let lift = if launch != glam::Vec3::ZERO && launch.z < -0.45 {
        ((-launch.z - 0.45) / 0.55).clamp(0.0, 1.0) * GIB_VELOCITY * 0.75
    } else {
        0.0
    };
    GIB_TAG_OFFSETS
        .iter()
        .zip(gib_models)
        .map(|(offset, model)| {
            let pos = origin + glam::Vec3::from(*offset);
            let dir = (pos - origin).normalize_or_zero();
            let vel = if launch == glam::Vec3::ZERO {
                glam::Vec3::new(
                    dir.x * (0.5 + rand()) * GIB_VELOCITY * 0.3,
                    dir.y * (0.5 + rand()) * GIB_VELOCITY * 0.3,
                    GIB_JUMP + dir.z * (0.5 + rand()) * GIB_VELOCITY * 0.5,
                )
            } else {
                launch * (GIB_JUMP + (0.5 + rand()) * GIB_VELOCITY)
                    + dir * ((0.15 + 0.15 * rand()) * GIB_VELOCITY)
                    + glam::Vec3::Z * lift
            };
            (model.clone(), pos, vel)
        })
        .collect()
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

/// Raw `entity_event_t` changes per entity (`CG_CheckEvents`: `currentState.event` differing
/// from `previousEvent`). Returns the entities whose new event is `event`, with its parm.
pub fn new_entity_events<'a>(
    previous: &mut HashMap<i32, i32>,
    entities: impl IntoIterator<Item = &'a InterpolatedEntity>,
    event: EntityEvent,
) -> Vec<(i32, i32)> {
    let mut fired = Vec::new();
    for e in entities {
        let raw = e.state.event;
        if previous.insert(e.number, raw) == Some(raw) {
            continue;
        }
        if EntityEvent::from_raw(raw & EV_EVENT_MASK) == event {
            fired.push((e.number, e.state.event_parm));
        }
    }
    fired
}

/// Uniform `0.0..1.0` xorshift (`random()`).
fn next_rand(state: &mut u32) -> f32 {
    let mut x = if *state == 0 { 0x2545_F491 } else { *state };
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x >> 8) as f32 / (1u32 << 24) as f32
}

/// `PostUpdate`: `EV_LOSE_HAT` launches the character's helmet (`CG_LoseHat`): it flies from
/// the mouth tag along the knock-off direction, spins once and bounces for 15-25 s.
pub fn spawn_lost_hats_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    rigs: Query<(&CharacterAnimState, &CharacterRig)>,
    mut previous: Local<HashMap<i32, i32>>,
    mut rng: Local<u32>,
) {
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        previous.clear();
        return;
    }
    // `G_AddEvent(targ, EV_LOSE_HAT, ...)` lands on the headshot client's own entity.
    let players = || {
        session
            .cgame
            .interpolated_entities()
            .iter()
            .filter(|e| e.number < MAX_CLIENTS)
    };
    let fired = new_entity_events(&mut previous, players(), EntityEvent::LoseHat);
    previous.retain(|n, _| players().any(|e| e.number == *n));
    for (num, parm) in fired {
        let Some(ent) = players().find(|e| e.number == num) else {
            continue;
        };
        let Some(model) = rigs
            .iter()
            .find(|(state, _)| state.client_num == num)
            .and_then(|(_, rig)| hat_model(&rig.character))
        else {
            continue;
        };
        let rng = &mut *rng;
        let dir = decode_byte_dir(parm);
        let vel = lose_hat_velocity(dir, || next_rand(rng));
        let origin = ent.origin + glam::Vec3::Z * mouth_height(ent.e_flags);
        // `angles.trDelta = (0, (100 + rand & 500) - 300, 400)` deg/s (yaw spin, one flip).
        let yaw_rate = (100.0 + next_rand(rng) * 500.0 - 300.0).to_radians();
        let life = 20.0 + (next_rand(rng) * 2.0 - 1.0) * 5.0;
        commands.spawn((
            Name::new("LostHat"),
            Transform::from_translation(et_pos_to_bevy(origin)),
            Visibility::Visible,
            ShellCasingPhysics {
                velocity: et_dir_to_bevy(vel),
                angular_velocity: Vec3::new(400f32.to_radians(), yaw_rate, 0.0),
            },
            WorldBounce {
                bounces_remaining: 4,
                bounce_factor: HAT_BOUNCE_FACTOR,
            },
            EphemeralVfx {
                remaining_sec: life,
            },
            model,
        ));
    }
}

/// `PostUpdate`: replaces each new [`FragmentModel`]'s placeholder mesh with the model's
/// frame-0 surfaces (kept as is when the model is missing).
pub fn attach_fragment_models_system(
    mut commands: Commands,
    pending: Query<(Entity, &FragmentModel), Without<FragmentModelResolved>>,
    vfs: Option<Res<MapVfsResource>>,
    cache: Option<ResMut<WeaponAssetCache>>,
    assets: Option<HeldWeaponAssetParams>,
) {
    if pending.is_empty() {
        return;
    }
    let (Some(vfs), Some(mut cache), Some(mut assets)) = (vfs, cache, assets) else {
        return;
    };
    cache.sync_vfs(&vfs.vfs);
    let mut ctx = assets.ctx(&vfs);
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
        let lose_hat = EntityEvent::LoseHat.as_raw();
        let mut prev = HashMap::new();
        let frame = [ent(3, lose_hat, 7), ent(4, 0, 0)];
        assert_eq!(
            new_entity_events(&mut prev, &frame, EntityEvent::LoseHat),
            [(3, 7)]
        );
        // The same event value on later frames is not re-fired.
        assert!(new_entity_events(&mut prev, &frame, EntityEvent::LoseHat).is_empty());
        // A new occurrence toggles `EV_EVENT_BITS`.
        let frame = [ent(3, lose_hat | 0x100, 9)];
        assert_eq!(
            new_entity_events(&mut prev, &frame, EntityEvent::LoseHat),
            [(3, 9)]
        );
        // Other events do not launch hats.
        let frame = [ent(3, EntityEvent::FireWeapon.as_raw(), 0)];
        assert!(new_entity_events(&mut prev, &frame, EntityEvent::LoseHat).is_empty());
    }
}
