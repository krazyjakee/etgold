//! Bevy ECS systems for lost hats, character gibs, fragment fade-out, and model attachment.

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::events::{EntityEvent, decode_byte_dir};
use etgold_cgame::{CGameModule, VfxKind};
use etgold_net::ProtocolProfile;

use super::caches::{
    BrassModelCache, FragmentFade, FragmentModel, FragmentModelResolved, GibModelCache,
    LostHatRing, STOCK_GIB_MODELS, darken_gib_model_parts,
};
use super::math::{
    ClientEventHistory, FRAGMENT_FADE_SECS, GIB_JUMP, GIB_JUNCTIONS, GORE_BLAST_MEMORY_MS,
    GORE_CHUNK_SCALE, GORE_DIRECTIONAL_SPEED, GORE_JUNCTION_CLOUD_SCALE, GORE_LAUNCH_SCALE,
    GORE_SCRAP_SCALE, GORE_SCRAPS_PER_CHUNK, HAT_BOUNCE_FACTOR, fallback_gib_tag_poses,
    for_each_client_event_in, gib_angular_velocity_bevy, gib_lifetime_secs_rand, gore_blast_dir,
    gore_directional_velocity, gore_push_dir, launch_posed_character_gibs, lose_hat_velocity,
    lost_hat_model, mouth_height, next_rand, next_u32, project_gib_blood_splatters,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::characters::{CharacterAnimState, CharacterRig, EF_HEADSHOT};
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::models::et_axis_to_bevy_rotation;
use crate::render::weapons::{HeldWeaponAssetParams, WeaponAssetCache};
use crate::vfx::decals::SpawnDecalEvent;
use crate::vfx::gore::GoreSettings;
use crate::vfx::particles::{
    EphemeralVfx, GibChunk, PlayerGibChunk, ShellCasingPhysics, SpawnVfxEvent, WorldBounce,
};

/// Spawns a flying helmet (`CG_LoseHat`) at `origin_et` along `dir_et`, bounded by `lost_hats`.
pub(super) fn spawn_lost_hat(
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
                    vfx.write(SpawnVfxEvent::GibBloodCloud {
                        pos: et_to_bevy_pos(from_tag.origin),
                        normal: et_to_bevy_pos(dir_et),
                        scale: GORE_JUNCTION_CLOUD_SCALE,
                    });
                }
            }

            // Bounded floor/wall blood splatters (per-gib + per-frame global decal cap).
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
        let parts = cache
            .static_parts(&fragment.path, fragment.skin.as_deref(), &mut ctx)
            .map(|parts| {
                if is_gib {
                    darken_gib_model_parts(&parts, &mut ctx)
                } else {
                    parts
                }
            });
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
