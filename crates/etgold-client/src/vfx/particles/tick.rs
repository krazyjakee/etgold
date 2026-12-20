//! Per-frame simulation of transient combat VFX: lifetimes, muzzle following, tracers, brass /
//! gib ballistics and underwater bubbles.

use bevy_hanabi::EffectSpawner;

use super::pools::{BubblePoolQuery, emit_pooled_bubble};
use super::*;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::{bevy_to_et_pos, et_to_bevy_pos};
use crate::render::fog::{GlobalFogState, MapCollision, SubmersionMedium, is_submerged};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::VisualLabConfig;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};

/// `PostUpdate` (after `viewmodel::sync_viewmodel_system`, before `TransformSystems::Propagate`):
/// locks active local first-person muzzle emitters (`LocalMuzzleFollow`) and newly spawned
/// first-person tracers (`TracerFlight::snap_local_muzzle`) to this frame's exact viewmodel
/// `tag_flash` (falling back to the live first-person camera pose when the viewmodel is hidden,
/// e.g. `cg_drawGun 0`), preventing 1-frame strafe / recoil lag between `Update` and `PostUpdate`.
#[allow(clippy::type_complexity)]
pub fn sync_local_muzzle_vfx_system(
    mut muzzle_followers: Query<(&mut Transform, &LocalMuzzleFollow), Without<TracerFlight>>,
    mut spawn_tracers: Query<
        (&mut Transform, &mut TracerFlight, &mut PooledTracer),
        Without<LocalMuzzleFollow>,
    >,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
    frame: Option<Res<crate::bridge::net_loop::LiveFrame>>,
    gore: Option<Res<crate::vfx::gore::GoreSettings>>,
) {
    let has_followers = muzzle_followers.iter().any(|(_, follow)| follow.active);
    let has_snap_tracers = spawn_tracers
        .iter()
        .any(|(_, flight, _)| flight.snap_local_muzzle.is_some());
    if !has_followers && !has_snap_tracers {
        return;
    }
    let live_camera = frame.as_deref().filter(|f| f.active).and_then(|f| {
        f.output.render.iter().rev().find_map(|ev| match ev {
            etgold_cgame::CGameRenderEvent::CameraUpdate {
                origin,
                angles_deg,
                third_person: false,
                ..
            } => Some((*origin, *angles_deg)),
            _ => None,
        })
    });
    if has_followers
        && let Some((pos, dir)) = live_first_person_muzzle(anchors.as_deref()).or_else(|| {
            live_camera.map(|(origin, angles)| {
                crate::vfx::routing::fallback_local_muzzle_pose(origin, angles)
            })
        })
    {
        let next = muzzle_transform(pos, dir);
        for (mut tf, follow) in &mut muzzle_followers {
            if follow.active {
                tf.set_if_neq(next);
            }
        }
    }
    if has_snap_tracers {
        let gore = gore.map(|g| *g).unwrap_or_default();
        let eye_bevy = live_camera.map(|(origin, _)| et_to_bevy_pos(origin));
        for (mut tf, mut flight, mut pooled) in &mut spawn_tracers {
            let Some((end, left_hand)) = flight.snap_local_muzzle.take() else {
                continue;
            };
            if !pooled.active {
                continue;
            }
            let live_muzzle = live_first_person_muzzle_for_hand(anchors.as_deref(), left_hand)
                .or_else(|| {
                    live_camera.map(|(origin, angles)| {
                        crate::vfx::routing::fallback_local_muzzle_pose(origin, angles)
                    })
                });
            let Some((muzzle, _)) = live_muzzle else {
                continue;
            };
            let start = eye_bevy.map_or(muzzle, |eye| {
                crate::vfx::routing::clamp_first_person_tracer_start(eye, muzzle, end)
            });
            if let Some((next_tf, velocity, flight_sec)) =
                super::spawn::tracer_kinematics(start, end, gore)
            {
                tf.set_if_neq(next_tf);
                flight.velocity = velocity;
                pooled.remaining_sec = flight_sec;
            }
        }
    }
}

/// Despawns transient VFX entities once their [`EphemeralVfx::remaining_sec`] timer expires,
/// hides idle [`PooledBurstEffect`] emitters once their burst expires, and keeps active
/// local first-person muzzle flashes anchored to the live viewmodel `tag_flash`.
/// Pooled shell casings ([`PooledShellCasing`]) are retired by [`tick_shell_casings`] instead of
/// despawned.
pub fn tick_ephemeral_vfx(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut query: Query<
        (Entity, &mut EphemeralVfx),
        (Without<PooledShellCasing>, Without<PooledCombatDebris>),
    >,
    mut muzzle_followers: Query<(&mut Transform, &mut LocalMuzzleFollow), Without<EphemeralVfx>>,
    mut pooled_bursts: Query<(&PooledBurstEffect, &mut Visibility), Without<EphemeralVfx>>,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
) {
    let dt = crate::vfx::sanitize_nonneg_dt(crate::render::PresentationClock::resolve_delta_secs(
        clock.as_deref(),
        &time,
    ));
    let now_secs =
        crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    for (entity, mut vfx) in &mut query {
        vfx.remaining_sec -= dt;
        if vfx.remaining_sec <= 0.0 {
            // `try_despawn`: ring-cap eviction or a level reset may despawn it the same frame.
            commands.entity(entity).try_despawn();
        }
    }
    for (burst, mut vis) in &mut pooled_bursts {
        if now_secs >= burst.expires_at_secs {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    let live_muzzle =
        live_first_person_muzzle(anchors.as_deref()).map(|(pos, dir)| muzzle_transform(pos, dir));
    for (mut tf, mut follow) in &mut muzzle_followers {
        if !follow.active {
            continue;
        }
        follow.remaining_sec -= dt;
        if follow.remaining_sec <= 0.0 {
            follow.active = false;
            continue;
        }
        if let Some(next) = live_muzzle {
            tf.set_if_neq(next);
        }
    }
}

/// Moves tracer streaks along their bullet path and hides expired pooled tracers in place.
/// Instant full-length beams (zero velocity) and inactive pooled tracers are skipped so their
/// [`Transform`] is never marked changed.
pub fn tick_tracers(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    mut query: Query<(
        &mut Transform,
        &TracerFlight,
        Option<&mut PooledTracer>,
        Option<&mut Visibility>,
    )>,
) {
    let raw_dt = crate::render::PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
    let lifetime_dt = crate::vfx::sanitize_nonneg_dt(raw_dt);
    let sim_dt = crate::vfx::clamp_visual_dt(raw_dt);
    if lifetime_dt <= 0.0 {
        return;
    }
    for (mut transform, flight, pooled, vis) in &mut query {
        if let Some(mut pooled) = pooled {
            if !pooled.active {
                continue;
            }
            pooled.remaining_sec -= lifetime_dt;
            if pooled.remaining_sec <= 0.0 {
                pooled.active = false;
                if let Some(mut vis) = vis {
                    vis.set_if_neq(Visibility::Hidden);
                }
                continue;
            }
        }
        if flight.velocity != Vec3::ZERO && sim_dt > 0.0 {
            transform.translation += flight.velocity * sim_dt;
        }
    }
}

/// Integrates ballistic gravity, spin, and world-bounce physics (`#200`, `CG_AddFragment` /
/// `CG_ReflectVelocity`) for ejected shell casings, gib chunks, lost hats, and combat debris,
/// hiding expired pooled casings in place.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn tick_shell_casings(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    collision: Option<Res<MapCollision>>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    mut query: Query<(
        Entity,
        &mut Transform,
        &mut ShellCasingPhysics,
        Option<&mut ExpCombatDebris>,
        Option<&mut WorldBounce>,
        Option<&mut GibChunk>,
        Option<&mut PooledShellCasing>,
        Option<&mut PooledCombatDebris>,
        Option<&mut EphemeralVfx>,
        Option<&mut Visibility>,
    )>,
    children: Query<&Children>,
    mut spawners: Query<&mut EffectSpawner, With<GibBloodTrail>>,
    (mut last_blood_mark, mut gib_rng, mut last_clock_epoch): (
        Local<Option<f64>>,
        Local<u32>,
        Local<u64>,
    ),
) {
    if crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch) {
        *last_blood_mark = None;
        if let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("gib_rng", 0))
        {
            *gib_rng = seed;
        }
    } else if *gib_rng == 0
        && let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("gib_rng", 0))
    {
        *gib_rng = seed;
    }
    let raw_dt = crate::render::PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
    let lifetime_dt = crate::vfx::sanitize_nonneg_dt(raw_dt);
    let dt = crate::vfx::clamp_visual_dt(raw_dt);
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    for (
        entity,
        mut transform,
        mut phys,
        debris,
        world_bounce,
        gib,
        pooled_shell,
        pooled_debris,
        vfx,
        vis,
    ) in &mut query
    {
        if let Some(mut pooled) = pooled_shell {
            if !pooled.active {
                continue;
            }
            if let Some(mut vfx) = vfx {
                vfx.remaining_sec -= lifetime_dt;
                if vfx.remaining_sec <= 0.0 {
                    pooled.active = false;
                    if let Some(mut vis) = vis {
                        vis.set_if_neq(Visibility::Hidden);
                    }
                    phys.velocity = Vec3::ZERO;
                    phys.angular_velocity = Vec3::ZERO;
                    continue;
                }
            }
        } else if let Some(mut pooled) = pooled_debris {
            if !pooled.active {
                continue;
            }
            if let Some(mut vfx) = vfx {
                vfx.remaining_sec -= lifetime_dt;
                if vfx.remaining_sec <= 0.0 {
                    pooled.active = false;
                    if let Some(mut vis) = vis {
                        vis.set_if_neq(Visibility::Hidden);
                    }
                    phys.velocity = Vec3::ZERO;
                    phys.angular_velocity = Vec3::ZERO;
                    continue;
                }
            }
        }
        if dt <= 0.0 {
            continue;
        }
        if gib.as_ref().is_some_and(|g| g.stationary) {
            continue;
        }
        // A non-gib fragment that used up its bounces rests where it landed until it expires.
        if gib.is_none()
            && (world_bounce
                .as_ref()
                .is_some_and(|b| b.bounces_remaining == 0)
                || debris.as_ref().is_some_and(|d| d.bounces_remaining == 0))
            && phys.velocity == Vec3::ZERO
        {
            continue;
        }
        // Exact constant-acceleration midpoint step (`x + v*dt - 0.5*g*dt^2`) so ballistic arcs
        // are frame-rate-independent across 60 / 125 / 144 / 240 / 360+ FPS.
        // Gibs match `TR_GRAVITY` (`DEFAULT_GRAVITY = 800`); shell casings keep `640`.
        let gravity = if gib.is_some() {
            etgold_cgame::DEFAULT_GRAVITY
        } else {
            640.0
        };
        let prev_vel = phys.velocity;
        phys.velocity.y -= gravity * dt;
        let next_pos = transform.translation + (prev_vel + phys.velocity) * (0.5 * dt);
        if let Some(mut gib) = gib {
            if let Some(clip) = clip {
                let start_et = bevy_to_et_pos(transform.translation);
                let end_et = bevy_to_et_pos(next_pos);
                let tr = clip.box_trace(
                    start_et,
                    end_et,
                    glam::Vec3::ZERO,
                    glam::Vec3::ZERO,
                    0,
                    etgold_physics::CONTENTS_SOLID,
                );
                if tr.fraction < 1.0 || tr.all_solid {
                    let hit_et = if tr.all_solid {
                        start_et
                    } else {
                        start_et.lerp(end_et, tr.fraction)
                    };
                    // `CG_AddFragment`: remove gibs that hit or enter a `CONTENTS_NODROP` pit.
                    if (tr.contents | clip.point_contents(hit_et, 0))
                        & etgold_physics::CONTENTS_NODROP
                        != 0
                    {
                        commands.entity(entity).try_despawn();
                        continue;
                    }
                    let hit_pos = et_to_bevy_pos(hit_et);
                    let n = et_to_bevy_pos(tr.plane_normal).normalize_or(Vec3::Y);
                    let bounce_factor = world_bounce.as_ref().map_or(0.3, |b| b.bounce_factor);
                    // `CG_ReflectVelocity`: evaluate velocity at impact fraction and reflect.
                    let hit_vel = prev_vel.lerp(phys.velocity, tr.fraction.clamp(0.0, 1.0));
                    let reflected = (hit_vel - 2.0 * hit_vel.dot(n) * n) * bounce_factor;
                    phys.velocity = reflected;
                    transform.translation = if tr.all_solid {
                        hit_pos
                    } else {
                        hit_pos + n * 0.5
                    };
                    // `CG_ReflectVelocity`: settle only on `allsolid` or an upward-facing surface
                    // (`plane.normal.z > 0` -> `n.y > 0`) with low upward rebound (`< 40` u/s).
                    // Never freeze mid-air against a vertical wall.
                    if tr.all_solid || (n.y > 0.0 && phys.velocity.y < 40.0) {
                        gib.stationary = true;
                        if let Some(mut bounce) = world_bounce {
                            bounce.bounces_remaining = 0;
                        }
                        phys.velocity = Vec3::ZERO;
                        phys.angular_velocity = Vec3::ZERO;
                        if let Ok(kids) = children.get(entity) {
                            for kid in kids.iter() {
                                if let Ok(mut spawner) = spawners.get_mut(kid) {
                                    spawner.active = false;
                                    // Despawn the idle blood-trail emitter shortly after landing so
                                    // resting gibs do not retain zombie GPU emitters for 15–25s.
                                    // `try_insert`: the global `GibBloodTrail` ring cap may have
                                    // evicted and despawned `kid` earlier on the same frame.
                                    commands
                                        .entity(kid)
                                        .try_insert(EphemeralVfx { remaining_sec: 0.6 });
                                }
                            }
                        }
                        // `CG_AddFragment` + `CG_FragmentBounceMark`: stamp at most one blood
                        // decal (`16 + (rand & 31)` u) when settling, rate-limited to 100 ms.
                        if gib.can_leave_mark {
                            gib.can_leave_mark = false;
                            if !tr.all_solid && tr.plane_normal.length_squared() > 0.0 {
                                let now =
                                    crate::render::PresentationClock::resolve_elapsed_secs_f64(
                                        clock.as_deref(),
                                        &time,
                                    );
                                let can_stamp = last_blood_mark.is_none_or(|prev| {
                                    !prev.is_finite() || now < prev || now - prev >= 0.1
                                });
                                if can_stamp {
                                    *last_blood_mark = Some(now);
                                    let mut x = if *gib_rng == 0 { 0x6D2B_79F5 } else { *gib_rng };
                                    x ^= x << 13;
                                    x ^= x >> 17;
                                    x ^= x << 5;
                                    *gib_rng = x;
                                    let radius = 16.0 + f32::from((x & 31) as u8);
                                    decals.write(SpawnDecalEvent {
                                        pos: hit_pos,
                                        normal: n,
                                        radius,
                                        kind: DecalKind::Blood,
                                        rotation: None,
                                    });
                                }
                            }
                        }
                    }
                    continue;
                }
            }
        } else if let Some(mut bounce) = world_bounce
            && bounce.bounces_remaining > 0
            && let Some(clip) = clip
            && let Some((hit_pos, n)) = trace_bounce(clip, transform.translation, next_pos)
        {
            let (factor, bounces) = (bounce.bounce_factor, &mut bounce.bounces_remaining);
            bounce_off(&mut transform, &mut phys, bounces, hit_pos, n, factor);
            continue;
        }
        if let Some(mut debris) = debris
            && debris.bounces_remaining > 0
            && let Some(clip) = clip
            && let Some((hit_pos, n)) = trace_bounce(clip, transform.translation, next_pos)
        {
            let bounces = &mut debris.bounces_remaining;
            bounce_off(&mut transform, &mut phys, bounces, hit_pos, n, 0.42);
            continue;
        }
        transform.translation = next_pos;
        let spin = phys.angular_velocity * dt;
        if spin.length_squared() > 1e-12 && spin.is_finite() {
            transform.rotation = (transform.rotation * Quat::from_scaled_axis(spin)).normalize();
        }
    }
}

/// Point-size world trace from `from` to `to` (Bevy Y-up): `(hit position, Y-up plane normal)`.
fn trace_bounce(clip: &etgold_physics::ClipMap, from: Vec3, to: Vec3) -> Option<(Vec3, Vec3)> {
    let tr = clip.box_trace(
        bevy_to_et_pos(from),
        bevy_to_et_pos(to),
        glam::Vec3::splat(-1.0),
        glam::Vec3::splat(1.0),
        0,
        etgold_physics::MASK_SOLID,
    );
    (tr.fraction < 1.0 && !tr.start_solid).then(|| {
        let n = et_to_bevy_pos(tr.plane_normal).normalize_or(Vec3::Y);
        (from.lerp(to, tr.fraction), n)
    })
}

/// Reflects a fragment off the plane `n` at `hit_pos`, scaling its speed by `factor`; it comes to
/// rest on its last bounce (or once slow) instead of sinking through the floor.
fn bounce_off(
    transform: &mut Transform,
    phys: &mut ShellCasingPhysics,
    bounces_remaining: &mut u8,
    hit_pos: Vec3,
    n: Vec3,
    factor: f32,
) {
    let reflected = phys.velocity - 2.0 * phys.velocity.dot(n) * n;
    phys.velocity = reflected * factor;
    phys.angular_velocity *= 0.6;
    transform.translation = hit_pos + n * 0.8;
    *bounces_remaining = bounces_remaining.saturating_sub(1);
    if *bounces_remaining == 0 || phys.velocity.length_squared() < 400.0 {
        *bounces_remaining = 0;
        phys.velocity = Vec3::ZERO;
        phys.angular_velocity = Vec3::ZERO;
    }
}

/// Spawns and animates rising underwater bubbles, plunge bursts, and suspended underwater motes
/// around the camera when submerged in `Enhanced` / `Ultra` (`r_waterQuality > 0`, boosted by
/// Visual Lab `r_expUnderwaterFx`, `#196`). Bubbles pop immediately upon breaching the surface.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn tick_underwater_bubbles_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    (fog_state, collision, visual_lab, render_settings, loaded_map, presets): (
        Option<Res<GlobalFogState>>,
        Option<Res<MapCollision>>,
        Option<Res<VisualLabConfig>>,
        Option<Res<RenderSettings>>,
        Option<Res<LoadedMapAssets>>,
        Option<Res<VfxEffectPresets>>,
    ),
    mut bubble_pool_res: Option<ResMut<UnderwaterBubblePool>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut bubbles: BubblePoolQuery<'_, '_>,
    (
        mut spawn_accum,
        mut rng_seq,
        mut was_underwater,
        mut last_clock_epoch,
        mut local_pool,
        mut spawned_this_run,
    ): (
        Local<f32>,
        Local<u32>,
        Local<bool>,
        Local<u64>,
        Local<UnderwaterBubblePool>,
        Local<Vec<Entity>>,
    ),
) {
    const BUBBLE_SPAWN_INTERVAL_SEC: f32 = 0.095;
    const BASE_MAX_UNDERWATER_BUBBLES: usize = 38;

    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if epoch_reset {
        for (_, mut vis, _, mut pooled) in &mut bubbles {
            if pooled.active {
                pooled.active = false;
                vis.set_if_neq(Visibility::Hidden);
            }
        }
        *spawn_accum = 0.0;
        *was_underwater = false;
        *rng_seq = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("underwater_bubbles", 0))
            .unwrap_or(0);
    } else if *rng_seq == 0
        && let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("underwater_bubbles", 0))
    {
        *rng_seq = seed;
    }

    let raw_dt = crate::render::PresentationClock::resolve_delta_secs(clock.as_deref(), &time);
    let lifetime_dt = crate::vfx::sanitize_nonneg_dt(raw_dt);
    let dt = crate::vfx::clamp_visual_dt(raw_dt);
    let clip = collision.as_deref().and_then(|c| c.clip.as_ref());
    let t_f64 = crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let phase_x = if t_f64.is_finite() {
        (t_f64 * 3.1).rem_euclid(std::f64::consts::TAU) as f32
    } else {
        0.0
    };
    let phase_z = if t_f64.is_finite() {
        (t_f64 * 2.7).rem_euclid(std::f64::consts::TAU) as f32
    } else {
        0.0
    };
    if (dt > 0.0 || lifetime_dt > 0.0) && !epoch_reset {
        for (mut tf, mut vis, b, mut pooled) in &mut bubbles {
            if !pooled.active {
                continue;
            }
            pooled.remaining_sec -= lifetime_dt;
            if pooled.remaining_sec <= 0.0 {
                pooled.active = false;
                vis.set_if_neq(Visibility::Hidden);
                continue;
            }
            if dt > 0.0 {
                tf.translation.y += b.rise_speed * dt;
                tf.translation.x += (phase_x + b.wobble_phase).sin() * b.wobble_amp * dt;
                tf.translation.z += (phase_z + b.wobble_phase).cos() * b.wobble_amp * dt;
                if let Some(clip) = clip
                    && !is_submerged(clip.point_contents(bevy_to_et_pos(tf.translation), 0))
                {
                    pooled.active = false;
                    vis.set_if_neq(Visibility::Hidden);
                }
            }
        }
    }

    let underwater = fog_state.as_deref().is_some_and(|f| f.underwater);
    let medium = fog_state
        .as_deref()
        .map_or(SubmersionMedium::None, GlobalFogState::active_medium);
    let just_submerged = underwater && !*was_underwater;
    *was_underwater = underwater;

    if !underwater || medium == SubmersionMedium::Lava {
        *spawn_accum = 0.0;
        return;
    }

    let water_quality = render_settings
        .as_deref()
        .map_or(0.55, RenderSettings::water_quality);
    if water_quality <= 0.0 {
        *spawn_accum = 0.0;
        return;
    }

    let preset = render_settings
        .as_deref()
        .map_or(VisualPreset::EtGold, |s| s.preset);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let vl_boost = visual_lab
        .as_deref()
        .is_some_and(|cfg| cfg.effective(preset, map_name).underwater_fx);
    let (Some(presets), Some(cam_tf)) = (presets.as_deref(), cameras.iter().next()) else {
        return;
    };

    let q_scale = (0.60 + 0.40 * water_quality.clamp(0.0, 1.0)) * if vl_boost { 1.18 } else { 1.0 };
    let max_bubbles = ((BASE_MAX_UNDERWATER_BUBBLES as f32) * q_scale).round() as usize;
    let active_bubbles = if epoch_reset {
        0
    } else {
        bubbles.iter().filter(|(_, _, _, p)| p.active).count()
    };
    let remaining_slots = max_bubbles.saturating_sub(active_bubbles);
    if remaining_slots == 0 {
        return;
    }

    let bubble_pool = bubble_pool_res.as_deref_mut().unwrap_or(&mut *local_pool);
    spawned_this_run.clear();

    let mut next_rand = || {
        *rng_seq = rng_seq.wrapping_add(1);
        hash3(*rng_seq)
    };

    let cam_pos = cam_tf.translation();
    let forward = *cam_tf.forward();
    let right = *cam_tf.right();
    let up = *cam_tf.up();

    let mut spawned = 0usize;

    // Dramatic plunge burst on entering water/slime.
    if just_submerged {
        let burst = (((16.0 * q_scale).round() as usize).min(remaining_slots)).min(22);
        for _ in 0..burst {
            let (h1, h2, h3) = next_rand();
            let angle = h1 * std::f32::consts::TAU;
            let ring_r = 12.0 + h2 * 38.0;
            let depth_fwd = 26.0 + h3 * 46.0;
            let pos = cam_pos
                + forward * depth_fwd
                + right * (angle.cos() * ring_r)
                + up * (angle.sin() * ring_r * 0.7 - 12.0);
            if let Some(clip) = clip
                && !is_submerged(clip.point_contents(bevy_to_et_pos(pos), 0))
            {
                continue;
            }
            emit_pooled_bubble(
                &mut commands,
                bubble_pool,
                &mut spawned_this_run,
                &mut bubbles,
                presets,
                pos,
                0.35 + h3 * 0.75,
                UnderwaterBubble {
                    rise_speed: 30.0 + h2 * 28.0,
                    wobble_phase: h1 * std::f32::consts::TAU,
                    wobble_amp: 9.5 + h3 * 6.0,
                },
                1.0 + h2 * 0.9,
            );
            spawned += 1;
        }
    }

    let steady_slots = remaining_slots.saturating_sub(spawned);
    if steady_slots == 0 {
        return;
    }

    let interval = BUBBLE_SPAWN_INTERVAL_SEC / q_scale.max(0.5);
    let to_spawn = crate::vfx::advance_spawn_accumulator(
        &mut spawn_accum,
        dt,
        interval,
        steady_slots.min(4) as u32,
    );
    for _ in 0..to_spawn {
        let (h1, h2, h3) = next_rand();
        // Micro-motes are already rendered cheaply by `underwater_ripple.wgsl`; only spawn real
        // rising 3D bubbles here.
        if h3 < 0.42 {
            continue;
        }
        let lateral = (h1 - 0.5) * 125.0;
        let depth_fwd = 28.0 + h2 * 96.0;
        let vertical = -26.0 - h2 * 18.0;
        let pos = cam_pos + forward * depth_fwd + right * lateral + Vec3::Y * vertical;
        if let Some(clip) = clip
            && !is_submerged(clip.point_contents(bevy_to_et_pos(pos), 0))
        {
            continue;
        }
        emit_pooled_bubble(
            &mut commands,
            bubble_pool,
            &mut spawned_this_run,
            &mut bubbles,
            presets,
            pos,
            0.38 + h1 * 0.68,
            UnderwaterBubble {
                rise_speed: 22.0 + h2 * 20.0,
                wobble_phase: h1 * std::f32::consts::TAU,
                wobble_amp: 6.8,
            },
            1.5 + h2 * 1.0,
        );
    }
}
