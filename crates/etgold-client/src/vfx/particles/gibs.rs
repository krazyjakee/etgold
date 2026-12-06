//! `CG_GibPlayer` / `CG_LaunchGib`: gore clouds and ballistic gib chunks.

use bevy::light::NotShadowCaster;
use bevy_hanabi::{
    EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::pools::{BurstArchetype, BurstEmitter, TransientVfxRings, track_capped};
use super::presets::{
    GIB_BURNT_BITS_CAPACITY, GIB_BURNT_BITS_COUNT, GIB_BURNT_SOOT_CAPACITY, GIB_BURNT_SOOT_COUNT,
    GIB_BURST_CAPACITY, GIB_BURST_COUNT, GIB_DROPLET_COUNT,
};
use super::*;
use crate::render::coords::bevy_to_et_pos;
use crate::render::models::ModelMaterial;
use crate::vfx::fragments::{
    FRAGMENT_FADE_SECS, FragmentFade, FragmentModel, GORE_CHUNK_SCALE, GibModelCache,
    STOCK_GIB_MODELS, gib_angular_velocity_bevy, launch_character_gibs,
};
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind, PARTICLE_LIGHT_PROP};
use crate::vfx::routing::next_roll;

/// Scale of the central gore cloud thrown when a player is gibbed (`EV_GIB_PLAYER`).
pub(super) const GIB_SPRAY_SCALE: f32 = 1.8;

/// Emits the dark gib gore cloud, interleaved black/burnt soot, arterial droplet spray, and
/// ballistic charred/burnt bits at `tf`.
pub(super) fn emit_gore_spray(
    commands: &mut Commands,
    bursts: &mut BurstEmitter<'_, '_, '_>,
    presets: &VfxEffectPresets,
    tf: Transform,
) {
    bursts.emit(
        commands,
        BurstArchetype::GibBurst,
        presets.gib_burst_for(bursts.quality),
        GIB_BURST_COUNT,
        GIB_BURST_CAPACITY,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::GibBurntSoot,
        presets.gib_burnt_soot.clone(),
        GIB_BURNT_SOOT_COUNT,
        GIB_BURNT_SOOT_CAPACITY,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::GibDroplets,
        presets.gib_droplets.clone(),
        GIB_DROPLET_COUNT,
        128,
        tf,
    );
    bursts.emit(
        commands,
        BurstArchetype::GibBurntBits,
        presets.gib_burnt_bits.clone(),
        GIB_BURNT_BITS_COUNT,
        GIB_BURNT_BITS_CAPACITY,
        tf,
    );
}

/// Spawns one ballistic gib chunk (`CG_LaunchGib`) tracked by `rings.gib_chunks`.
///
/// Pre-cached gib models from `gib_cache` attach directly with zero placeholder mesh or
/// next-frame [`FragmentModel`] archetype migration (#124). Only primary body-tag chunks
/// (`chunk.is_main_chunk`) attach [`GibBloodTrail`] GPU emitters, which are globally bounded by
/// `rings.gib_blood_trails`. `bleeds = false` (a mod `on gib { suppress blood }` binding) drops
/// the chunk's blood trail and its blood mark on landing.
pub(super) fn spawn_gib_chunk(
    commands: &mut Commands,
    presets: &VfxEffectPresets,
    rings: &mut TransientVfxRings,
    gib_cache: Option<&GibModelCache>,
    chunk: &PlayerGibChunk,
    on_fire: bool,
    bleeds: bool,
) {
    let base = (
        Transform::from_translation(chunk.pos)
            .with_rotation(chunk.rotation)
            .with_scale(Vec3::splat(chunk.scale.clamp(0.1, 4.0))),
        Visibility::Inherited,
        NotShadowCaster,
        ShellCasingPhysics {
            velocity: chunk.velocity,
            angular_velocity: chunk.angular_velocity,
        },
        WorldBounce {
            bounces_remaining: 3,
            bounce_factor: 0.35,
        },
        GibChunk {
            can_leave_mark: bleeds,
            ..GibChunk::default()
        },
        EphemeralVfx {
            remaining_sec: chunk.lifetime_sec,
        },
        FragmentFade::new(FRAGMENT_FADE_SECS),
    );
    let entity = if !chunk.is_main_chunk {
        let scrap_seed = chunk
            .pos
            .x
            .to_bits()
            .wrapping_mul(31)
            .wrapping_add(chunk.velocity.x.to_bits().wrapping_mul(17))
            .wrapping_add(chunk.velocity.z.to_bits().wrapping_mul(13))
            .wrapping_add(chunk.scale.to_bits());
        let (mesh, mat) = presets.gib_stumps.scrap_for(scrap_seed, on_fire);
        commands
            .spawn((base, Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())))
            .id()
    } else {
        match gib_cache.and_then(|cache| cache.lookup(&chunk.model)) {
            Some(Some(parts)) if !parts.is_empty() => match parts.as_slice() {
                [(mesh, ModelMaterial::Standard(mat))] => commands
                    .spawn((base, Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())))
                    .id(),
                [(mesh, ModelMaterial::Enhanced(mat))] => commands
                    .spawn((base, Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())))
                    .id(),
                parts => {
                    let root = commands.spawn(base).id();
                    for (mesh, material) in parts {
                        material
                            .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, root)
                            .insert(NotShadowCaster);
                    }
                    root
                }
            },
            Some(_) => {
                let (mesh, mat) = presets.gib_stumps.main_chunk_for_model(&chunk.model);
                commands
                    .spawn((base, Mesh3d(mesh.clone()), MeshMaterial3d(mat.clone())))
                    .id()
            }
            None => {
                let (mesh, mat) = presets.gib_stumps.main_chunk_for_model(&chunk.model);
                commands
                    .spawn((
                        base,
                        Mesh3d(mesh.clone()),
                        MeshMaterial3d(mat.clone()),
                        FragmentModel {
                            path: chunk.model.clone(),
                            skin: None,
                        },
                    ))
                    .id()
            }
        }
    };

    if chunk.is_main_chunk {
        if bleeds {
            let trail = commands
                .spawn((
                    ChildOf(entity),
                    GibBloodTrail,
                    ParticleEffect::new(presets.fx.blood_trail.clone()),
                    EffectMaterial {
                        images: vec![presets.sprites.blood_splat.clone()],
                    },
                    EffectSpawner::new(&SpawnerSettings::rate(64.0.into())),
                    EffectProperties::default()
                        .with_properties([(PARTICLE_LIGHT_PROP.to_owned(), Vec4::ONE.into())]),
                    LitParticleEmitter::new(LitParticleKind::DustOrDebris),
                    Transform::default(),
                ))
                .id();
            track_capped(commands, &mut rings.gib_blood_trails, trail);
        }
        if on_fire {
            commands.spawn((
                ChildOf(entity),
                ParticleEffect::new(presets.fx.fire.clone()),
                EffectMaterial {
                    images: vec![presets.sprites.flame_fire.clone()],
                },
                EffectSpawner::new(&SpawnerSettings::rate(18.0.into())),
                EffectProperties::default().with_properties([
                    ("size".to_owned(), 10.0_f32.into()),
                    ("drift".to_owned(), Vec3::ZERO.into()),
                ]),
                Transform::default(),
            ));
        }
    }
    track_capped(commands, &mut rings.gib_chunks, entity);
}

/// Gib chunk lifetime (`CG_LaunchGib`: `endTime = startTime + 20000 + crandom() * 5000`,
/// `15..=25` s), spread deterministically per chunk for non-RNG callers.
#[must_use]
pub fn gib_lifetime_secs(index: usize) -> f32 {
    15.0 + ((index * 3) % 11) as f32
}

/// `character->gibModels` of the character rig nearest to a gib burst at `pos` (Bevy space,
/// within 96 units), if its `.char` has a `.gibs` file.
pub(super) fn nearest_gib_models<'a>(
    rigs: &'a Query<(&crate::render::characters::CharacterRig, &GlobalTransform)>,
    pos: Vec3,
) -> Option<&'a [String]> {
    rigs.iter()
        .map(|(rig, tf)| (rig, tf.translation().distance_squared(pos)))
        .filter(|(rig, d)| *d < 96.0 * 96.0 && !rig.character.gib_models.is_empty())
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(rig, _)| rig.character.gib_models.as_slice())
}

/// `CG_GibPlayer` chunks for a gib burst at `pos` (Bevy space) thrown along `up`: the gibbed
/// character's `.gibs` models (`models`), falling back to the stock `models/gibs/*.md3` (`.mdc`)
/// set when the dead player's rig is gone or has no `.gibs` file; `FragmentModel` keeps the matte
/// placeholder chunk only if the VFS has no gib models at all.
pub(super) fn launch_gib_burst_chunks(
    models: Option<&[String]>,
    pos: Vec3,
    up: Vec3,
) -> Vec<PlayerGibChunk> {
    let stock;
    let models = match models {
        Some(models) => models,
        None => {
            stock = STOCK_GIB_MODELS.map(str::to_owned);
            &stock[..]
        }
    };
    let mut seed = (pos.x.abs() * 13.7 + pos.z.abs() * 5.3).to_bits();
    launch_character_gibs(models, bevy_to_et_pos(pos), bevy_to_et_pos(up), || {
        next_roll(&mut seed)
    })
    .into_iter()
    .enumerate()
    .map(|(i, (model, p, v))| PlayerGibChunk {
        model,
        pos: crate::render::coords::et_to_bevy_pos(p),
        rotation: Quat::IDENTITY,
        velocity: crate::render::coords::et_to_bevy_pos(v),
        angular_velocity: gib_angular_velocity_bevy(|| {
            let _ = next_roll(&mut seed);
            seed
        }),
        lifetime_sec: gib_lifetime_secs(i),
        scale: GORE_CHUNK_SCALE,
        is_main_chunk: true,
    })
    .collect()
}
