use std::collections::{HashMap, HashSet};

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::CGameModule;
use etgold_cgame::vehicles::{decode_vehicle_def_id, net_state_to_vehicle_move_with_spec};
use etgold_net::{ET_VEHICLE, VehicleNetState};
use etgold_physics::{
    SeatRole, angle_vectors, vehicle_cannon_muzzle_with_spec, vehicle_local_to_world,
    vehicle_seat_world_transform_with_spec, vehicle_top_mg_muzzle_with_spec,
};

use super::assets::ClientVehicleDefs;
use super::impact::{self, ShotHitKind};
use crate::audio::{AudioBus, PlaySoundEvent};
use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::ModelMaterialCache;
use crate::render::models::{Q3ModelAssetCtx, Q3ModelAssetParams, tag_model_deform_entity};
use crate::render::viewmodel::VIEWMODEL_DEPTH_SCALE;
use crate::render::weapons::{
    MUZZLE_FLASH_TIME_MS, MuzzleAnchors, WeaponAssetCache, muzzle_flash_roll_deg,
};
use crate::ui::CvarStore;
use crate::vfx::decals::{DecalKind, SpawnDecalEvent};
use crate::vfx::particles::{EphemeralVfx, ExplosionKind};
use crate::vfx::{ImpactSurface, SpawnVfxEvent};

// Original W:ET vehicle weapon & destruction audio paths (`pak0.pk3`).
// Continuous engine, turret traverse, and suspension audio are driven per frame by
// `crate::audio::vehicle_engine`.
const SOUND_TANK_FIRE: &str = "sound/vehicles/tank/tank_fire.wav";
const SOUND_MG42_FIRE: &str = "sound/weapons/mg42/mg42_fire.wav";
const SOUND_MG42_HEAT: &str = "sound/weapons/mg42/mg42_heat.wav";
const SOUND_BROWNING_FIRE: &str = "sound/weapons/browning/browning_fire.wav";
const SOUND_BROWNING_HEAT: &str = "sound/weapons/browning/browning_heat.wav";
const SOUND_VEHICLE_EXPLODE: &str = "sound/weapons/artillery/artillery_expl_1.wav";

/// `WP_PANZERFAUST`: muzzle-flash profile reused for the tank main cannon.
const CANNON_FLASH_WEAPON: u16 = 5;
/// `WP_MOBILE_MG42_SET`: muzzle-flash profile reused for the tank top MG.
const TOP_MG_FLASH_WEAPON: u16 = 47;
/// Stock tank cannon muzzle flash model (`pak0.pk3`).
const TANK_CANNON_FLASH_MODEL: &str = "models/mapobjects/tanks_sd/churchhill_flash.mdc";
/// Stock tank top-MG muzzle flash model (`pak0.pk3`).
const TANK_MG_FLASH_MODEL: &str = "models/weapons2/machinegun/mg42_flash.mdc";
/// Effect trace range (Quake units), the server's `VEHICLE_WEAPON_MAX_RANGE`.
const VEHICLE_WEAPON_TRACE_RANGE: f32 = 24_000.0;

/// Spawns a transient 30 ms (`MUZZLE_FLASH_TIME_MS`) stock 3D muzzle flash model at a vehicle
/// muzzle (`muzzle_bevy`, pointing along `dir_bevy`), rolled `±10°` around forward (`+X`).
#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_flash_model(
    commands: &mut Commands,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    model_path: &str,
    muzzle_bevy: Vec3,
    dir_bevy: Vec3,
    scale: f32,
    roll_deg: f32,
) {
    let Some(parts) = weapons.static_parts(model_path, None, ctx) else {
        return;
    };
    let forward = dir_bevy.normalize_or(Vec3::X);
    let rot =
        Quat::from_rotation_arc(Vec3::X, forward) * Quat::from_rotation_x(roll_deg.to_radians());
    let tf = Transform {
        translation: muzzle_bevy,
        rotation: rot,
        scale: Vec3::splat(scale),
    };
    let duration_sec = (MUZZLE_FLASH_TIME_MS as f32) / 1000.0;
    let node = commands
        .spawn((
            Name::new("VehicleMuzzleFlash"),
            tf,
            Visibility::Inherited,
            EphemeralVfx {
                remaining_sec: duration_sec,
            },
        ))
        .id();
    for (mesh, material) in parts.iter() {
        let child = material
            .spawn_mesh(commands, mesh.clone(), Transform::IDENTITY, node)
            .insert(NotShadowCaster)
            .id();
        tag_model_deform_entity(commands, child, mesh, ctx.material_animations);
    }
}

/// Interval (ms) between periodic ambient `.etgfx` exhaust / damage-smoke / fire bursts per
/// vehicle so continuous vehicle hooks stay budget-friendly at 20 Hz snapshot rates.
const VEHICLE_AMBIENT_ETGFX_INTERVAL_MS: i32 = 250;

/// Derive `(stem, full_path)` candidate `.etgfx` effect names for a `[effects]` VFS path (e.g.
/// `"effects/jeep_exhaust.etgfx"` -> `("jeep_exhaust", "effects/jeep_exhaust.etgfx")`).
#[must_use]
pub fn etgfx_effect_name_candidates(path: &str) -> (&str, &str) {
    let trimmed = path.trim();
    let file = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let stem = file
        .strip_suffix(".etgfx")
        .or_else(|| file.strip_suffix(".ETGFX"))
        .unwrap_or(file);
    (stem, trimmed)
}

#[allow(clippy::too_many_arguments)]
fn spawn_vehicle_etgfx_hook(
    commands: &mut Commands,
    mod_fx: Option<&crate::vfx::modfx::ModFx>,
    path: Option<&str>,
    pos_bevy: Vec3,
    dir_bevy: Vec3,
    power: f32,
    quality: crate::vfx::VfxQuality,
    seed: &mut u32,
) -> bool {
    let Some(mod_fx) = mod_fx else {
        return false;
    };
    let Some(raw) = path else {
        return false;
    };
    let (stem, full) = etgfx_effect_name_candidates(raw);
    if mod_fx
        .spawn_named_effect(commands, stem, pos_bevy, dir_bevy, power, quality, seed)
        .is_some()
    {
        return true;
    }
    full != stem
        && mod_fx
            .spawn_named_effect(commands, full, pos_bevy, dir_bevy, power, quality, seed)
            .is_some()
}

/// Resolves the Bevy-space tracer origin for a vehicle top MG shot.
///
/// For the local gunner in first person (`own_first_person_mg`), starts the tracer from the
/// first-person mounted MG viewmodel's `tag_flash` anchor (`anchors.first_person`) so bullets
/// emerge from the visible barrel tip rather than the third-person hull muzzle below it. When a
/// point-blank impact sits closer than the uncompressed viewmodel muzzle, slides the start back
/// along the `eye -> muzzle` ray so it still projects onto the exact barrel-tip pixel without
/// firing backward.
#[must_use]
pub(super) fn resolve_top_mg_tracer_start(
    own_first_person_mg: bool,
    local_client_num: i32,
    anchors: Option<&MuzzleAnchors>,
    eye_bevy: Option<Vec3>,
    world_muzzle_bevy: Vec3,
    impact_bevy: Vec3,
) -> Vec3 {
    if !own_first_person_mg {
        return world_muzzle_bevy;
    }
    let Some((_, fp_muzzle, _)) = anchors
        .and_then(|a| a.first_person)
        .filter(|(client, _, _)| *client == local_client_num)
    else {
        return world_muzzle_bevy;
    };
    let Some(eye) = eye_bevy else {
        return fp_muzzle;
    };
    let to_muzzle = fp_muzzle - eye;
    let to_impact = impact_bevy - eye;
    let aim = to_impact.normalize_or_zero();
    if aim == Vec3::ZERO {
        return fp_muzzle;
    }
    let muzzle_along = to_muzzle.dot(aim);
    let impact_along = to_impact.dot(aim);
    if muzzle_along > 1e-3 && impact_along <= muzzle_along + 4.0 {
        let t = ((impact_along * 0.5) / muzzle_along).clamp(VIEWMODEL_DEPTH_SCALE, 1.0);
        eye + to_muzzle * t
    } else {
        fp_muzzle
    }
}

/// Per-vehicle state of the last snapshot handled by [`vehicle_weapon_fx_system`].
#[derive(Debug, Clone, Copy, Default)]
pub struct VehicleFxState {
    cannon_ready_time: i32,
    destroyed: bool,
    mg_overheated: bool,
    snapshot_time: i32,
    next_ambient_fx_ms: i32,
}

/// Reusable scratch storage for [`vehicle_weapon_fx_system`].
#[derive(Default)]
pub struct VehicleFxScratch {
    seen: HashMap<i32, VehicleFxState>,
    alive: HashSet<i32>,
    shot_targets: Vec<impact::FrameShotTarget>,
    last_snapshot_time: Option<i32>,
    etgfx_seed: u32,
}

/// Cannon / top-MG / wreck VFX, `.etgfx` exhaust/damage/destruction hooks, and vehicle weapon
/// audio (cannon blast, MG42/Browning/custom gunfire, overheat steam, destruction explosion)
/// driven by server snapshots and the active [`etgold_physics::VehicleDefRegistry`].
/// Continuous engine, turret traverse, and suspension audio run per frame in
/// [`crate::audio::vehicle_engine::update_vehicle_engine_audio`].
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn vehicle_weapon_fx_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    client_defs: Option<Res<ClientVehicleDefs>>,
    cvars: Option<Res<CvarStore>>,
    vfs: Option<Res<MapVfsResource>>,
    mod_fx: Option<Res<crate::vfx::modfx::ModFx>>,
    vfx_quality: Option<Res<crate::vfx::VfxQuality>>,
    anchors: Option<Res<MuzzleAnchors>>,
    mut weapons: Option<ResMut<WeaponAssetCache>>,
    mut material_cache: Option<ResMut<ModelMaterialCache>>,
    mut asset_params: Q3ModelAssetParams,
    (mut vfx, mut splashes): (
        MessageWriter<SpawnVfxEvent>,
        Option<ResMut<Messages<crate::render::splash::WaterSplashEvent>>>,
    ),
    mut decals: Option<ResMut<Messages<SpawnDecalEvent>>>,
    mut sound_writer: Option<ResMut<Messages<PlaySoundEvent>>>,
    mut scratch: Local<VehicleFxScratch>,
) {
    let Some(session) = session else {
        return;
    };
    let scratch = &mut *scratch;
    let Some(snap) = session.cgame.interpolator.snap() else {
        scratch.seen.clear();
        scratch.last_snapshot_time = None;
        return;
    };

    // Unchanged snapshot: nothing new to fire (zero work between 20 Hz server snapshots).
    if scratch.last_snapshot_time == Some(snap.server_time) {
        return;
    }
    scratch.last_snapshot_time = Some(snap.server_time);

    if scratch.seen.is_empty() && !snap.entities.iter().any(|es| es.e_type == ET_VEHICLE) {
        return;
    }

    let registry = client_defs
        .as_deref()
        .map_or(&session.cgame.state.vehicle_defs, |d| &d.registry);
    let quality = vfx_quality
        .as_deref()
        .copied()
        .unwrap_or(crate::vfx::VfxQuality::Enhanced);
    let clip = session.link.clipmap.as_deref();
    let seated = session.cgame.prediction.seated_vehicle();
    let local_client_num = session.cgame.prediction.predicted_player_state().client_num;
    // A first-person mounted MG gunner sees the muzzle flash on the first-person MG
    // (`CG_AddViewWeapon`); `CG_AddPlayerWeapon` skips the world flash for them.
    let first_person_gunner = seated
        .filter(|s| s.role == SeatRole::Gunner && session.cgame.view.settings.third_person == 0);
    let allow_vehicle_flash = cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
        .unwrap_or(1)
        != 0;
    if let (Some(vfs), Some(weapons)) = (vfs.as_deref(), weapons.as_deref_mut()) {
        weapons.sync_vfs(&vfs.vfs);
    }
    let mut flash_ctx = vfs
        .as_deref()
        .map(|v| asset_params.ctx(Some(v), material_cache.as_deref_mut()));
    // Lazily collect shot targets once per frame on the first vehicle shot and reuse
    // `scratch.shot_targets` across all cannon/top-MG shots this snapshot.
    let mut targets_ready = false;
    let mut shot_impact = |shooter: i32,
                           start: glam::Vec3,
                           dir: glam::Vec3,
                           targets: &mut Vec<impact::FrameShotTarget>|
     -> (glam::Vec3, ShotHitKind) {
        if !targets_ready {
            impact::collect_frame_shot_targets_into(
                session.cgame.interpolated_entities(),
                registry,
                seated.map(|s| (s.vehicle_entity_num, s.spec.as_ref(), &s.presentation.to)),
                Some(session.cgame.prediction.predicted_player_state()),
                targets,
            );
            targets_ready = true;
        }
        impact::vehicle_shot_impact_from_frame(
            clip,
            shooter,
            start,
            dir,
            VEHICLE_WEAPON_TRACE_RANGE,
            targets,
        )
    };
    scratch.alive.clear();
    for es in &snap.entities {
        if es.e_type != ET_VEHICLE {
            continue;
        }
        let Some(net) = VehicleNetState::from_entity_state(es) else {
            continue;
        };
        let Some(def_id) = decode_vehicle_def_id(&net) else {
            continue;
        };
        let Some(def) = registry.get(def_id) else {
            continue;
        };
        let Some(spec) = registry.get_spec(def_id) else {
            continue;
        };
        let state = net_state_to_vehicle_move_with_spec(&net, spec, snap.server_time);
        scratch.alive.insert(net.entity_num);

        let prev_next_ambient = scratch
            .seen
            .get(&net.entity_num)
            .map_or(snap.server_time, |s| s.next_ambient_fx_ms);
        let prev = scratch.seen.insert(
            net.entity_num,
            VehicleFxState {
                cannon_ready_time: net.cannon_ready_time,
                destroyed: net.destroyed,
                mg_overheated: net.mg_overheated,
                snapshot_time: snap.server_time,
                next_ambient_fx_ms: prev_next_ambient,
            },
        );
        let Some(prev) = prev else {
            continue;
        };
        if prev.snapshot_time == snap.server_time {
            continue;
        }
        if net.destroyed && !prev.destroyed {
            let boom_pos = et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, 48.0));
            let deck_pos = et_to_bevy_pos(vehicle_local_to_world(
                net.origin,
                net.hull_angles,
                glam::Vec3::new(spec.hull_maxs.x * 0.25, 0.0, spec.deck_height + 14.0),
            ));
            let _ = spawn_vehicle_etgfx_hook(
                &mut commands,
                mod_fx.as_deref(),
                def.effects.destruction.as_deref(),
                boom_pos,
                Vec3::Y,
                1.0,
                quality,
                &mut scratch.etgfx_seed,
            );
            // Primary heavy detonation + offset secondary fuel/ammo cook-off blast.
            vfx.write(SpawnVfxEvent::Explosion {
                pos: boom_pos,
                normal: Vec3::Y,
                radius: 260.0,
                kind: ExplosionKind::Artillery,
                surface: crate::vfx::particles::ImpactSurface::Metal,
            });
            vfx.write(SpawnVfxEvent::Explosion {
                pos: deck_pos,
                normal: Vec3::Y,
                radius: 220.0,
                kind: ExplosionKind::VehicleCookoff,
                surface: crate::vfx::particles::ImpactSurface::Metal,
            });
            // Erupting charred steel shrapnel & fiery metal wreckage debris.
            let charred_steel = Color::srgb(0.10, 0.09, 0.085);
            for (dir, scale) in [
                (Vec3::new(0.35, 1.0, 0.25), 2.5_f32),
                (Vec3::new(-0.4, 0.95, -0.3), 2.2_f32),
                (Vec3::new(0.0, 1.0, -0.45), 2.0_f32),
            ] {
                vfx.write(SpawnVfxEvent::Debris {
                    pos: boom_pos,
                    normal: dir.normalize(),
                    color: charred_steel,
                    scale,
                });
            }
            // Stamp a large blast scorch crater directly beneath the destroyed vehicle.
            if let Some(decals) = decals.as_deref_mut() {
                let hull_span = (spec.hull_maxs - spec.hull_mins).x.max(120.0);
                decals.write(SpawnDecalEvent {
                    pos: et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, 2.0)),
                    normal: Vec3::Y,
                    radius: (hull_span * 0.58).clamp(96.0, 190.0),
                    kind: DecalKind::ScorchMark,
                    rotation: None,
                });
            }
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let explode_path = def
                    .audio
                    .destruction
                    .as_deref()
                    .unwrap_or(SOUND_VEHICLE_EXPLODE);
                sounds.write(PlaySoundEvent::Spatial {
                    path: explode_path.to_owned(),
                    pos: boom_pos,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        // Periodic `.etgfx` exhaust, damaged smoke, and critical fire hooks.
        if !net.destroyed
            && (def.effects.exhaust.is_some()
                || def.effects.damaged_smoke.is_some()
                || def.effects.critical_fire.is_some())
            && snap.server_time >= prev_next_ambient
        {
            if let Some(fx_state) = scratch.seen.get_mut(&net.entity_num) {
                fx_state.next_ambient_fx_ms = snap
                    .server_time
                    .saturating_add(VEHICLE_AMBIENT_ETGFX_INTERVAL_MS);
            }
            if def.effects.exhaust.is_some()
                && (net.occupied_count() > 0 || net.forward_speed.abs() > 8.0)
            {
                let exhaust_local =
                    glam::Vec3::new(spec.hull_mins.x, 0.0, spec.ground_clearance + 16.0);
                let exhaust_pos = et_to_bevy_pos(vehicle_local_to_world(
                    net.origin,
                    net.hull_angles,
                    exhaust_local,
                ));
                let (fwd, _, _) = angle_vectors(net.hull_angles);
                let exhaust_dir = et_to_bevy_pos(-fwd).normalize_or(Vec3::Y);
                let _ = spawn_vehicle_etgfx_hook(
                    &mut commands,
                    mod_fx.as_deref(),
                    def.effects.exhaust.as_deref(),
                    exhaust_pos,
                    exhaust_dir,
                    1.0,
                    quality,
                    &mut scratch.etgfx_seed,
                );
            }
            let max_hp = net.max_health.max(spec.max_health).max(1) as f32;
            let hp_frac = (net.health.max(0) as f32 / max_hp).clamp(0.0, 1.0);
            let dmg_hook = if hp_frac <= 0.25 {
                def.effects
                    .critical_fire
                    .as_deref()
                    .or(def.effects.damaged_smoke.as_deref())
            } else if hp_frac <= 0.50 {
                def.effects.damaged_smoke.as_deref()
            } else {
                None
            };
            if dmg_hook.is_some() {
                let deck_local = glam::Vec3::new(spec.hull_mins.x * 0.4, 0.0, spec.deck_height);
                let deck_pos = et_to_bevy_pos(vehicle_local_to_world(
                    net.origin,
                    net.hull_angles,
                    deck_local,
                ));
                let _ = spawn_vehicle_etgfx_hook(
                    &mut commands,
                    mod_fx.as_deref(),
                    dmg_hook,
                    deck_pos,
                    Vec3::Y,
                    1.0,
                    quality,
                    &mut scratch.etgfx_seed,
                );
            }
        }
        // The local crew's own vehicle is drawn at its presentation pose: fire from there.
        let muzzle_state = seated
            .filter(|s| s.vehicle_entity_num == net.entity_num)
            .map_or(&state, |s| &s.presentation.to);
        if net.cannon_ready_time > prev.cannon_ready_time
            && let Some((muzzle, dir)) = vehicle_cannon_muzzle_with_spec(muzzle_state, spec)
        {
            tracing::debug!(vehicle = net.entity_num, ?muzzle, "vehicle cannon fired");
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
            let _ = spawn_vehicle_etgfx_hook(
                &mut commands,
                mod_fx.as_deref(),
                def.effects.main_muzzle.as_deref(),
                muzzle_bevy,
                dir_bevy,
                1.0,
                quality,
                &mut scratch.etgfx_seed,
            );
            if allow_vehicle_flash
                && let (Some(weapons), Some(ctx)) = (weapons.as_deref_mut(), flash_ctx.as_mut())
            {
                let roll = muzzle_flash_roll_deg(snap.server_time, net.entity_num);
                spawn_vehicle_flash_model(
                    &mut commands,
                    weapons,
                    ctx,
                    TANK_CANNON_FLASH_MODEL,
                    muzzle_bevy,
                    dir_bevy,
                    1.8,
                    roll,
                );
            }
            vfx.write(SpawnVfxEvent::MuzzleFlash {
                pos: muzzle_bevy,
                dir: dir_bevy,
                weapon_id: CANNON_FLASH_WEAPON,
                follow_local_muzzle: false,
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let fire_path = def
                    .weapons
                    .main_cannon
                    .as_ref()
                    .and_then(|c| c.fire_sound.as_deref())
                    .or_else(|| def.audio.effective_main_weapon_fire())
                    .unwrap_or(SOUND_TANK_FIRE);
                sounds.write(PlaySoundEvent::Spatial {
                    path: fire_path.to_owned(),
                    pos: muzzle_bevy,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        if net.mg_firing
            && let Some((muzzle, dir)) = vehicle_top_mg_muzzle_with_spec(muzzle_state, spec)
        {
            let (impact, hit) = shot_impact(net.entity_num, muzzle, dir, &mut scratch.shot_targets);
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
            let impact_bevy = et_to_bevy_pos(impact);
            let own_gunner_seat =
                first_person_gunner.filter(|s| s.vehicle_entity_num == net.entity_num);
            let own_first_person_mg = own_gunner_seat.is_some();
            let gunner_eye_bevy = own_gunner_seat
                .and_then(|s| {
                    vehicle_seat_world_transform_with_spec(muzzle_state, spec, s.seat_index)
                })
                .map(|pose| et_to_bevy_pos(pose.eye_origin));
            let tracer_start = resolve_top_mg_tracer_start(
                own_first_person_mg,
                local_client_num,
                anchors.as_deref(),
                gunner_eye_bevy,
                muzzle_bevy,
                impact_bevy,
            );
            let _ = spawn_vehicle_etgfx_hook(
                &mut commands,
                mod_fx.as_deref(),
                def.effects.mg_muzzle.as_deref(),
                tracer_start,
                dir_bevy,
                1.0,
                quality,
                &mut scratch.etgfx_seed,
            );
            if allow_vehicle_flash
                && !own_first_person_mg
                && let (Some(weapons), Some(ctx)) = (weapons.as_deref_mut(), flash_ctx.as_mut())
            {
                let roll = muzzle_flash_roll_deg(snap.server_time, net.entity_num.wrapping_add(1));
                spawn_vehicle_flash_model(
                    &mut commands,
                    weapons,
                    ctx,
                    TANK_MG_FLASH_MODEL,
                    muzzle_bevy,
                    dir_bevy,
                    0.85,
                    roll,
                );
            }
            if !own_first_person_mg {
                vfx.write(SpawnVfxEvent::MuzzleFlash {
                    pos: muzzle_bevy,
                    dir: dir_bevy,
                    weapon_id: TOP_MG_FLASH_WEAPON,
                    follow_local_muzzle: false,
                });
            }
            vfx.write(SpawnVfxEvent::Tracer {
                start: tracer_start,
                end: impact_bevy,
                color: Color::srgb(1.0, 0.9, 0.6),
            });
            let water_hit =
                clip.and_then(|c| crate::vfx::routing::water_crossing(c, muzzle, impact));
            if let Some(crossing) = water_hit {
                let mut water_vfx = Vec::new();
                let mut water_splashes = Vec::new();
                if let Some(surface) = crossing.surface {
                    let scale = if crossing.exiting { 0.85 } else { 1.25 };
                    crate::vfx::routing::route_bullet_water_splash(
                        &mut water_vfx,
                        &mut water_splashes,
                        surface,
                        crossing.surface_normal,
                        dir,
                        scale,
                    );
                }
                if let Some((exit_pos, exit_normal)) = crossing.exit_surface {
                    crate::vfx::routing::route_bullet_water_splash(
                        &mut water_vfx,
                        &mut water_splashes,
                        exit_pos,
                        exit_normal,
                        dir,
                        0.85,
                    );
                }
                for ev in water_vfx {
                    vfx.write(ev);
                }
                if let Some(splashes) = splashes.as_deref_mut() {
                    for ev in water_splashes {
                        splashes.write(ev);
                    }
                }
                if let Some((a, b)) = crossing.bubbles {
                    vfx.write(SpawnVfxEvent::BubbleTrail {
                        start: et_to_bevy_pos(a),
                        end: et_to_bevy_pos(b),
                    });
                }
            }
            if !(hit == ShotHitKind::World && water_hit.is_some_and(|w| w.impact_in_water)) {
                vfx.write(SpawnVfxEvent::ImpactSparks {
                    pos: impact_bevy,
                    normal: et_to_bevy_pos(-dir).normalize_or(Vec3::Y),
                    surface: match hit {
                        ShotHitKind::Vehicle => ImpactSurface::Metal,
                        ShotHitKind::Player => ImpactSurface::Flesh,
                        ShotHitKind::World => ImpactSurface::Dirt,
                    },
                });
            }
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let fire_path = if def.name == "tank" {
                    if net.team_num == 1 {
                        SOUND_MG42_FIRE
                    } else {
                        SOUND_BROWNING_FIRE
                    }
                } else {
                    def.weapons
                        .top_mg
                        .as_ref()
                        .and_then(|m| m.fire_sound.as_deref())
                        .or_else(|| def.audio.effective_mg_fire())
                        .unwrap_or(if net.team_num == 1 {
                            SOUND_MG42_FIRE
                        } else {
                            SOUND_BROWNING_FIRE
                        })
                };
                sounds.write(PlaySoundEvent::Spatial {
                    path: fire_path.to_owned(),
                    pos: muzzle_bevy,
                    volume: 0.85,
                    max_distance: 2200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        if net.mg_overheated
            && !prev.mg_overheated
            && let Some(sounds) = sound_writer.as_deref_mut()
        {
            let heat_path = if def.name == "tank" {
                if net.team_num == 1 {
                    SOUND_MG42_HEAT
                } else {
                    SOUND_BROWNING_HEAT
                }
            } else {
                def.audio
                    .mg_overheat
                    .as_deref()
                    .unwrap_or(if net.team_num == 1 {
                        SOUND_MG42_HEAT
                    } else {
                        SOUND_BROWNING_HEAT
                    })
            };
            sounds.write(PlaySoundEvent::Spatial {
                path: heat_path.to_owned(),
                pos: et_to_bevy_pos(net.origin + glam::Vec3::new(0.0, 0.0, 96.0)),
                volume: 0.75,
                max_distance: 900.0,
                bus: AudioBus::Effects,
            });
        }
    }
    scratch.seen.retain(|num, _| scratch.alive.contains(num));
}
