use std::collections::{HashMap, HashSet};

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::CGameModule;
use etgold_net::{ET_VEHICLE, VehicleNetState};

use super::impact::{self, ShotHitKind};
use crate::audio::{AudioBus, PlaySoundEvent};
use crate::bridge::ClientGameSession;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::coords::et_to_bevy_pos;
use crate::render::material::ModelMaterialCache;
use crate::render::models::{Q3ModelAssetCtx, Q3ModelAssetParams, tag_model_deform_entity};
use crate::render::weapons::{MUZZLE_FLASH_TIME_MS, WeaponAssetCache, muzzle_flash_roll_deg};
use crate::ui::CvarStore;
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

/// Per-vehicle state of the last snapshot handled by [`vehicle_weapon_fx_system`].
#[derive(Debug, Clone, Copy, Default)]
pub struct VehicleFxState {
    cannon_ready_time: i32,
    destroyed: bool,
    mg_overheated: bool,
    snapshot_time: i32,
}

/// Reusable scratch storage for [`vehicle_weapon_fx_system`].
#[derive(Default)]
pub struct VehicleFxScratch {
    seen: HashMap<i32, VehicleFxState>,
    alive: HashSet<i32>,
    shot_targets: Vec<impact::FrameShotTarget>,
    last_snapshot_time: Option<i32>,
}

/// Cannon / top-MG / wreck VFX and original W:ET vehicle weapon audio (cannon blast,
/// MG42/Browning gunfire, overheat steam, destruction explosion) driven by server snapshots.
/// Continuous engine, turret traverse, and suspension audio run per frame in
/// [`crate::audio::vehicle_engine::update_vehicle_engine_audio`].
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn vehicle_weapon_fx_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    cvars: Option<Res<CvarStore>>,
    vfs: Option<Res<MapVfsResource>>,
    mut weapons: Option<ResMut<WeaponAssetCache>>,
    mut material_cache: Option<ResMut<ModelMaterialCache>>,
    mut asset_params: Q3ModelAssetParams,
    mut vfx: MessageWriter<SpawnVfxEvent>,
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

    let clip = session.link.clipmap.as_deref();
    let seated = session.cgame.prediction.seated_vehicle();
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
                seated.map(|s| (s.vehicle_entity_num, &s.presentation.to)),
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
        let Some(state) = etgold_cgame::net_state_to_vehicle_move(&net, snap.server_time) else {
            continue;
        };
        scratch.alive.insert(net.entity_num);

        let prev = scratch.seen.insert(
            net.entity_num,
            VehicleFxState {
                cannon_ready_time: net.cannon_ready_time,
                destroyed: net.destroyed,
                mg_overheated: net.mg_overheated,
                snapshot_time: snap.server_time,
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
            vfx.write(SpawnVfxEvent::Explosion {
                pos: boom_pos,
                radius: 420.0,
                kind: ExplosionKind::Artillery,
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                sounds.write(PlaySoundEvent::Spatial {
                    path: SOUND_VEHICLE_EXPLODE.to_owned(),
                    pos: boom_pos,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        // The local crew's own vehicle is drawn at its presentation pose: fire from there.
        let muzzle_state = seated
            .filter(|s| s.vehicle_entity_num == net.entity_num)
            .map_or(&state, |s| &s.presentation.to);
        if net.cannon_ready_time > prev.cannon_ready_time
            && let Some((muzzle, dir)) = etgold_physics::tank_cannon_muzzle(muzzle_state)
        {
            tracing::debug!(vehicle = net.entity_num, ?muzzle, "vehicle cannon fired");
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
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
                sounds.write(PlaySoundEvent::Spatial {
                    path: SOUND_TANK_FIRE.to_owned(),
                    pos: muzzle_bevy,
                    volume: 1.0,
                    max_distance: 3200.0,
                    bus: AudioBus::Effects,
                });
            }
        }
        if net.mg_firing
            && let Some((muzzle, dir)) = etgold_physics::tank_top_mg_muzzle(muzzle_state)
        {
            let (impact, hit) = shot_impact(net.entity_num, muzzle, dir, &mut scratch.shot_targets);
            let muzzle_bevy = et_to_bevy_pos(muzzle);
            let dir_bevy = et_to_bevy_pos(dir);
            if allow_vehicle_flash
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
            vfx.write(SpawnVfxEvent::MuzzleFlash {
                pos: muzzle_bevy,
                dir: dir_bevy,
                weapon_id: TOP_MG_FLASH_WEAPON,
                follow_local_muzzle: false,
            });
            vfx.write(SpawnVfxEvent::Tracer {
                start: muzzle_bevy,
                end: et_to_bevy_pos(impact),
                color: Color::srgb(1.0, 0.9, 0.6),
            });
            vfx.write(SpawnVfxEvent::ImpactSparks {
                pos: et_to_bevy_pos(impact),
                normal: et_to_bevy_pos(-dir).normalize_or(Vec3::Y),
                surface: match hit {
                    ShotHitKind::Vehicle => ImpactSurface::Metal,
                    ShotHitKind::Player => ImpactSurface::Flesh,
                    ShotHitKind::World => ImpactSurface::Dirt,
                },
            });
            if let Some(sounds) = sound_writer.as_deref_mut() {
                let fire_path = if net.team_num == 1 {
                    SOUND_MG42_FIRE
                } else {
                    SOUND_BROWNING_FIRE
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
            let heat_path = if net.team_num == 1 {
                SOUND_MG42_HEAT
            } else {
                SOUND_BROWNING_HEAT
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
