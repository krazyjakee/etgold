//! Offline `/map` / `/devmap` exploration (#160): the local player runs the real
//! `etgold-physics` `Pmove` (`bg_pmove.c`) against the loaded map's [`ClipMap`], driven by the
//! same usercmd the network path sends ([`InputState::last_user_cmd`], built from the player's
//! binds and `sensitivity` / `m_*` / `cl_mouseAccel` / `j_*` cvars).
//!
//! - Walking, jumping, crouching, prone, ladders, water, stairs and gravity come from `Pmove`,
//!   against the world and the map's solid inline brush entities (doors, bridges, walls,
//!   constructibles) where the renderer places them.
//! - The eye follows the cgame view: lean roll and offset (`leanf`), stair-step and landing
//!   smoothing (`EV_STEP_*` / `EV_FALL_*`).
//! - `/noclip` toggles `PM_NOCLIP` flight; like the game module it needs cheats (`/devmap`).
//! - Connecting, playing a demo or `/disconnect` hand the camera back to the free-cam.
//! - The Map Explorer (and [`OfflinePlayer::viewer_only`]) keeps the free-flying viewer.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_cgame::{
    CGameOutput, EntityEvent, EventContext, EventDispatcher, ViewHeightEvent, ViewState,
    usercmd_to_pmove_input,
};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_physics::{
    ClipMap, CompositeWorld, DynamicEntityCollider, MASK_PLAYERSOLID, MAX_PS_EVENTS, PM_JUMP_DELAY,
    PmType, PmoveConfig, PmovePlayerState, STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, angle_vectors,
    pmove,
};
use tracing::{info, warn};

use super::ClientGameSession;
use super::net_loop::{LinkPhase, LiveFrame, normalize_map_name};
use crate::audio::{PlaySoundEvent, play_sound_from_cgame};
use crate::cmd::{CmdContext, CommandRegistry};
use crate::demo_play::DemoPlayback;
use crate::input::InputState;
use crate::render::{
    FreeCamController, LoadedMapAssets, MapCollision, bevy_to_et_normal, bevy_to_et_pos,
    et_angles_to_bevy_quat, et_to_bevy_pos,
};
use crate::ui::{CvarStore, UiScreen};

/// Spawn entities tried in order for the offline player (`SelectSpawnPoint`).
const SPAWN_CLASSES: [&str; 4] = [
    "info_player_deathmatch",
    "info_player_start",
    "team_CTF_bluespawn",
    "team_CTF_redspawn",
];

/// `SelectSpawnPoint` lifts the spawn origin 9 units off the spot.
const SPAWN_LIFT: f32 = 9.0;

/// Message printed when `/noclip` is refused without cheats (`G_CheatsOk`).
pub const CHEATS_DISABLED: &str = "Cheats are not enabled on this server.";

/// Offline local-player state for `/map` / `/devmap` exploration.
#[derive(Resource, Debug, Default)]
pub struct OfflinePlayer {
    /// Keep the free-flying viewer instead of local `Pmove` (scripted screenshot / benchmark
    /// launches that place the camera themselves).
    pub viewer_only: bool,
    /// Active offline map session, from `/map` or `/devmap` until a connection, demo or
    /// `/disconnect`.
    session: Option<OfflineSession>,
    /// Whether local `Pmove` positioned the camera last frame.
    camera_held: bool,
}

#[derive(Debug)]
struct OfflineSession {
    /// Requested map (normalized).
    map: String,
    /// `/devmap` (`sv_cheats 1`).
    cheats: bool,
    /// The map that was loaded when the command ran; never spawn into it.
    stale_bsp: Option<Arc<BspMap>>,
    /// `client->noclip`.
    noclip: bool,
    /// The spawned player, once the requested map and its collision are loaded.
    player: Option<SpawnedPlayer>,
}

#[derive(Debug)]
struct SpawnedPlayer {
    ps: PmovePlayerState,
    /// Previous tick pose for smooth sub-tick interpolation when rendering faster than `com_maxfps`.
    prev_origin: glam::Vec3,
    prev_leanf: f32,
    /// Fractional accumulator (seconds) for decoupled fixed-step offline `pmove`.
    tick_accum_secs: f32,
    bsp: Arc<BspMap>,
    clip: Arc<ClipMap>,
    /// The map's solid inline brush entities ([`offline_brush_colliders`]).
    brushes: Vec<DynamicEntityCollider>,
    /// Stair-step, landing, and crouch / prone eye smoothing (`cg.stepChange`, `cg.landChange`,
    /// `cg.duckChange`).
    view: ViewState,
    /// Camera transform written last frame, to notice external teleports.
    camera: Option<Transform>,
    /// `CG_CheckPlayerstateEvents` -> `CG_EntityEvent` for the local player's movement
    /// events (footsteps, landings, water), #295.
    events: EventDispatcher,
}

/// First entity number given to the offline brush colliders (after the client slots).
const FIRST_BRUSH_ENTITY: i32 = 64;
/// `ENTITYNUM_MAX_NORMAL`: brush colliders past it are dropped.
const MAX_BRUSH_ENTITY: i32 = 1021;

/// The map's inline brush entities offline, placed like the renderer places them
/// (`bsp_loader`): every `*N` submodel except triggers and `func_invisible_user`, skipping
/// entities hidden/removed at spawn by BSP spawnflags or `maps/<map>.script` and applying
/// their resolved initial `origin` / `angles`.
fn offline_brush_colliders(
    bsp: &BspMap,
    clip: &ClipMap,
    initial_state: Option<&crate::render::map_script::MapScriptInitialState>,
) -> Vec<DynamicEntityCollider> {
    const ANGLED_CLASSES: [&str; 3] = ["script_mover", "func_pendulum", "func_train_rotating"];
    let mut colliders = Vec::new();
    for (index, ent) in bsp.entities.iter().enumerate() {
        let Some(model_idx) = ent.inline_model_index().filter(|&m| m > 0) else {
            continue;
        };
        let classname = ent.classname().unwrap_or_default();
        if classname.starts_with("trigger_") || classname == "func_invisible_user" {
            continue;
        }
        if clip.model_bounds(model_idx).is_none() {
            continue;
        }
        let resolved = initial_state.and_then(|s| s.entity(index));
        if resolved.is_some_and(|r| !r.visible) {
            continue;
        }
        let Some(entity_num) = i32::try_from(index)
            .ok()
            .map(|i| FIRST_BRUSH_ENTITY + i)
            .filter(|&n| n <= MAX_BRUSH_ENTITY)
        else {
            break;
        };
        let angled = ANGLED_CLASSES
            .iter()
            .any(|a| a.eq_ignore_ascii_case(classname));
        let origin = resolved
            .map(|r| r.origin)
            .or_else(|| ent.origin())
            .filter(|o| o.is_finite())
            .unwrap_or(glam::Vec3::ZERO);
        let angles_deg = resolved
            .filter(|r| r.has_angles && r.angles.is_finite())
            .map(|r| r.angles)
            .or_else(|| ent.angles().filter(|_| angled))
            .unwrap_or(glam::Vec3::ZERO);
        colliders.push(DynamicEntityCollider::InlineModel {
            entity_num,
            model_idx,
            origin,
            angles_deg,
        });
    }
    colliders
}

impl OfflinePlayer {
    /// `/map` (`cheats == false`) or `/devmap` (`cheats == true`): spawn into `map` once it is
    /// loaded. `loaded_bsp` is the map resident when the command ran (it never counts as the
    /// requested load, even with the same name).
    pub fn start(&mut self, map: &str, cheats: bool, loaded_bsp: Option<Arc<BspMap>>) {
        self.session = Some(OfflineSession {
            map: normalize_map_name(map),
            cheats,
            stale_bsp: loaded_bsp,
            noclip: false,
            player: None,
        });
    }

    /// Ends offline play (`/disconnect`, `/connect`, demo playback).
    pub fn stop(&mut self) {
        self.session = None;
    }

    /// Whether a `/map` / `/devmap` session is active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.session.is_some()
    }

    /// Whether local `Pmove` owns the camera (the free-cam stands by).
    #[must_use]
    pub fn drives_camera(&self) -> bool {
        self.camera_held && !self.viewer_only
    }

    /// The simulated player state, once spawned.
    #[must_use]
    pub fn player_state(&self) -> Option<&PmovePlayerState> {
        self.session
            .as_ref()
            .and_then(|s| s.player.as_ref())
            .map(|p| &p.ps)
    }

    /// `Cmd_Noclip_f`: toggles noclip and returns the new state, or the refusal message.
    pub fn toggle_noclip(&mut self) -> Result<bool, &'static str> {
        let Some(session) = self.session.as_mut() else {
            return Err("noclip is only available after /map or /devmap.");
        };
        if !session.cheats {
            return Err(CHEATS_DISABLED);
        }
        session.noclip = !session.noclip;
        let noclip = session.noclip;
        if let Some(player) = session.player.as_mut() {
            player.ps.pm_type = if noclip {
                PmType::Noclip
            } else {
                PmType::Normal
            };
        }
        Ok(noclip)
    }

    #[cfg(test)]
    pub(crate) fn driving_for_tests() -> Self {
        Self {
            camera_held: true,
            ..Self::default()
        }
    }
}

/// `Startup` (before the cgame command table): registers `noclip` (forwarded to the server while
/// connected and handled by [`OfflinePlayer`] offline) and the local offline physics cvars
/// (`g_fixedphysics`, `g_fixedphysicsfps`, `g_jumpDelay`).
pub fn register_offline_commands_system(
    registry: Option<ResMut<CommandRegistry>>,
    cvars: Option<ResMut<CvarStore>>,
) {
    if let Some(mut registry) = registry
        && !registry.contains("noclip")
    {
        registry.add(
            "noclip",
            "Toggles noclip flight (needs cheats, e.g. /devmap).",
            cmd_noclip,
        );
    }
    if let Some(mut cvars) = cvars {
        let _ = cvars.0.register("g_fixedphysics", "1", CvarFlags::empty());
        let _ = cvars
            .0
            .register("g_fixedphysicsfps", "125", CvarFlags::empty());
        let _ = cvars.0.register(
            "g_jumpDelay",
            &PM_JUMP_DELAY.to_string(),
            CvarFlags::empty(),
        );
    }
}

fn cmd_noclip(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if ctx.connected {
        ctx.forwarded.push(args.argv(0).to_owned());
    } else {
        ctx.dispatched.push(args.clone());
    }
}

/// Whether `clip` was built from `bsp` (same model count and world / last model bounds).
fn clip_matches_bsp(clip: &ClipMap, bsp: &BspMap) -> bool {
    let (Some(first), Some(last)) = (bsp.models.first(), bsp.models.last()) else {
        return false;
    };
    let last_idx = bsp.models.len() - 1;
    clip.model_bounds(0) == Some((first.mins, first.maxs))
        && clip.model_bounds(last_idx) == Some((last.mins, last.maxs))
        && clip.model_bounds(bsp.models.len()).is_none()
}

fn has_class(ent: &BspEntity, class: &str) -> bool {
    ent.classname()
        .is_some_and(|c| c.eq_ignore_ascii_case(class))
}

/// The first player spawn entity: `(origin, angles)` with the `SelectSpawnPoint` lift.
#[must_use]
pub fn find_offline_spawn(bsp: &BspMap) -> Option<(glam::Vec3, glam::Vec3)> {
    SPAWN_CLASSES.iter().find_map(|class| {
        bsp.entities
            .iter()
            .filter(|ent| has_class(ent, class))
            .find_map(|ent| {
                let origin = ent.origin()? + glam::Vec3::new(0.0, 0.0, SPAWN_LIFT);
                Some((origin, ent.angles().unwrap_or(glam::Vec3::ZERO)))
            })
    })
}

/// ET `(origin, [pitch, yaw, roll])` of a player whose eye is at camera `transform`.
fn player_from_camera(transform: &Transform, view_height: i32) -> (glam::Vec3, glam::Vec3) {
    let eye = bevy_to_et_pos(transform.translation);
    let forward = bevy_to_et_normal(transform.rotation * Vec3::NEG_Z);
    let pitch = -forward.z.clamp(-1.0, 1.0).asin().to_degrees();
    let yaw = forward.y.atan2(forward.x).to_degrees();
    (
        eye - glam::Vec3::new(0.0, 0.0, view_height as f32),
        glam::Vec3::new(pitch, yaw, 0.0),
    )
}

/// Wraps an angle in degrees into `[-180, 180)`.
fn wrap180(angle: f32) -> f32 {
    (angle + 180.0).rem_euclid(360.0) - 180.0
}

/// `SetClientViewAngle`: points the view at `angles` by offsetting `delta_angles` from the
/// current usercmd angles.
fn set_view_angles(ps: &mut PmovePlayerState, angles: glam::Vec3, cmd_angles: glam::Vec3) {
    ps.view_angles = angles;
    ps.delta_angles = glam::Vec3::new(
        wrap180(angles.x - cmd_angles.x),
        wrap180(angles.y - cmd_angles.y),
        wrap180(angles.z - cmd_angles.z),
    );
}

/// Lifts `origin` out of solid brushes (up to 64 units), like a spawn spot clear check.
fn unstick(clip: &ClipMap, origin: glam::Vec3) -> Option<glam::Vec3> {
    (0..=8_u8)
        .map(|step| origin + glam::Vec3::new(0.0, 0.0, f32::from(step) * 8.0))
        .find(|&o| {
            !clip
                .box_trace(o, o, STAND_MINS, STAND_MAXS, 0, MASK_PLAYERSOLID)
                .start_solid
        })
}

/// `ClientSpawn`: a fresh living player at `origin` looking along `angles`.
fn spawn_player_state(
    clip: &ClipMap,
    origin: glam::Vec3,
    angles: glam::Vec3,
    cmd_angles: glam::Vec3,
    command_time: i32,
    noclip: &mut bool,
) -> PmovePlayerState {
    let mut ps = PmovePlayerState {
        origin,
        command_time,
        ..PmovePlayerState::default()
    };
    set_view_angles(&mut ps, angles, cmd_angles);
    if !*noclip {
        if let Some(free) = unstick(clip, origin) {
            ps.origin = free;
        } else {
            warn!(
                ?origin,
                "offline spawn point is inside solid; enabling noclip"
            );
            *noclip = true;
        }
    }
    if *noclip {
        ps.pm_type = PmType::Noclip;
    }
    ps
}

/// `pmove_fixed` / `pmove_msec`, `cg_activateLean` and the local game's `g_fixedphysics` /
/// `g_fixedphysicsfps` / `g_jumpDelay` from the cvar store (defaults to ET:Legacy's local server
/// `g_fixedphysics 1` @ `125` fps so jumping and strafing aren't penalized at non-125 FPS).
fn offline_pmove_config(cvars: Option<&CvarRegistry>) -> PmoveConfig {
    let mut config = PmoveConfig {
        fixed_physics: true,
        ..PmoveConfig::default()
    };
    if let Some(reg) = cvars {
        if let Some(fixed) = reg.get_bool("pmove_fixed") {
            config.pmove_fixed = fixed;
        }
        if let Some(msec) = reg.get_i32("pmove_msec") {
            config.pmove_msec = msec.clamp(8, 33);
        }
        if let Some(lean) = reg.get_i32("cg_activateLean") {
            config.activate_lean = lean != 0;
        }
        if let Some(fixed) = reg.get_bool("g_fixedphysics") {
            config.fixed_physics = fixed;
        }
        if let Some(fps) = reg.get_i32("g_fixedphysicsfps").filter(|&fps| fps > 0) {
            config.fixed_physics_fps = fps;
        }
        if let Some(delay) = reg.get_i32("g_jumpDelay") {
            config.jump_delay_ms = delay.max(0);
        }
    }
    config
}

/// Feeds crouch / prone viewheight changes (`CG_TransitionPlayerState` `cg.duckChange`) and the
/// predictable events `pmove` raised since `event_sequence` (`CG_CheckPlayerstateEvents` ->
/// `EV_STEP_*` / `EV_FALL_*`) to the eye smoothing.
///
/// Returns the exact upward stair / slope delta absorbed into `cg.stepChange` so decoupled
/// sub-tick origin interpolation can lift `prev_origin.z` by the same amount and stay continuous.
fn smooth_view_height(
    view: &mut ViewState,
    prev_view_height: i32,
    prev_origin_z: f32,
    ps: &PmovePlayerState,
    event_sequence: i32,
    time: i32,
) -> f32 {
    if ps.view_height != prev_view_height {
        view.on_viewheight_change(prev_view_height, ps.view_height, ps.is_prone(), time);
    }
    let mut step_event_total = 0i32;
    let mut step_event_count = 0i32;
    let first = event_sequence.max(ps.event_sequence - MAX_PS_EVENTS as i32);
    for seq in first..ps.event_sequence {
        let event = ps.events[(seq as usize) & (MAX_PS_EVENTS - 1)];
        if let Some(reaction) = EntityEvent::from_raw(event).view_height_event() {
            match reaction {
                ViewHeightEvent::Step(step) => {
                    step_event_total += step;
                    step_event_count += 1;
                }
                ViewHeightEvent::Land(change) => {
                    view.on_land(change as f32, time, 0.0);
                }
            }
        }
    }
    if step_event_total > 0 {
        let actual_dz = ps.origin.z - prev_origin_z;
        let max_step = step_event_total as f32 + 3.0 * step_event_count as f32;
        let step = actual_dz.clamp(0.0, max_step);
        view.on_step(step, time, 0.0, false)
    } else {
        0.0
    }
}

/// Runs the player's new `pmove` events through the cgame's entity event handler as client 0
/// (stock `cg_event.c` sounds: `EV_FOOTSTEP*` on `CHAN_BODY`, `EV_FALL_*`, `EV_WATER_*`)
/// and queues their sounds.
fn movement_sounds(player: &mut SpawnedPlayer, time: i32, sounds: &mut Vec<PlaySoundEvent>) {
    let ps = &player.ps;
    let ent = etgold_net::EntityState {
        number: 0,
        client_num: 0,
        e_type: 1, // ET_PLAYER
        origin: ps.origin,
        weapon: ps.weapon,
        event_sequence: ps.event_sequence,
        events: ps.events,
        event_parms: ps.event_parms,
        ..etgold_net::EntityState::default()
    };
    let ctx = EventContext {
        server_time_ms: time,
        view_origin: ps.origin + glam::Vec3::new(0.0, 0.0, ps.view_height as f32),
        clipmap: Some(player.clip.as_ref()),
        ..EventContext::default()
    };
    let mut out = CGameOutput::new();
    player
        .events
        .dispatch_entity_events(&ent, ps.origin, &ctx, &mut out);
    sounds.extend(out.audio.iter().filter_map(play_sound_from_cgame));
}

/// Camera transform at the player's eye (`CG_OffsetFirstPersonView`): `origin + viewheight`
/// plus the step / landing offset `view_z`, rolled by `leanf / 2` and moved `leanf` along the
/// rolled right vector.
fn eye_transform_interpolated(
    origin: glam::Vec3,
    view_height: f32,
    leanf: f32,
    mut angles: glam::Vec3,
    view_z: f32,
) -> Transform {
    let mut eye = origin + glam::Vec3::new(0.0, 0.0, view_height + view_z);
    if leanf != 0.0 {
        angles.z += leanf / 2.0;
        let (_, right, _) = angle_vectors(angles);
        eye += right * leanf;
    }
    Transform::from_translation(et_to_bevy_pos(eye)).with_rotation(et_angles_to_bevy_quat(angles))
}

#[cfg(test)]
fn eye_transform(ps: &PmovePlayerState, view_z: f32) -> Transform {
    eye_transform_interpolated(
        ps.origin,
        ps.view_height as f32,
        ps.leanf,
        ps.view_angles,
        view_z,
    )
}

/// Whether something other than this module moved the camera (map load, scripted placement).
fn camera_teleported(current: &Transform, last: &Transform) -> bool {
    current.translation.distance(last.translation) > 1.0
        || current.rotation.angle_between(last.rotation) > 1e-2
}

/// `PostUpdate` (after the live camera sync, before transform propagation): spawns the offline
/// player once the requested map and its [`MapCollision`] are loaded, runs `Pmove` with the
/// frame's usercmd, and puts the camera at the player's eye.
#[allow(clippy::too_many_arguments)]
pub fn offline_pmove_system(
    mut offline: ResMut<OfflinePlayer>,
    session: Res<ClientGameSession>,
    frame: Option<Res<LiveFrame>>,
    demo: Option<Res<DemoPlayback>>,
    screen: Option<Res<State<UiScreen>>>,
    loaded: Res<LoadedMapAssets>,
    collision: Option<Res<MapCollision>>,
    input: Res<InputState>,
    cvars: Option<Res<CvarStore>>,
    real_time: Option<Res<Time<Real>>>,
    mut cameras: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
    // Optional: headless apps without the audio plugin.
    sound_writer: Option<ResMut<Messages<PlaySoundEvent>>>,
    mut scratch: Local<Vec<PlaySoundEvent>>,
) {
    if offline.session.is_none() && !offline.camera_held {
        return;
    }
    let live = session.is_connected()
        || session.link.phase != LinkPhase::Idle
        || frame.as_deref().is_some_and(|f| f.active)
        || demo.as_deref().is_some_and(DemoPlayback::active);
    if live {
        offline.stop();
    }

    let dt_secs = real_time.as_deref().map(Time::delta_secs);
    let held = drive_player(
        &mut offline,
        screen.as_deref().map(State::get),
        &loaded,
        collision.as_deref(),
        &input,
        cvars.as_deref().map(|c| &c.0),
        dt_secs,
        &mut cameras,
        &mut scratch,
    );
    if let Some(mut writer) = sound_writer {
        for sound in scratch.drain(..) {
            writer.write(sound);
        }
    } else {
        scratch.clear();
    }

    if offline.camera_held && !held {
        // Hand the view back to the free-cam where the player stood.
        for (transform, mut controller) in &mut cameras {
            controller.sync_angles_from_transform(&transform);
        }
    }
    if offline.camera_held != held {
        offline.camera_held = held;
    }
}

/// One offline frame; returns whether the camera is at the player's eye.
#[allow(clippy::too_many_arguments)]
fn drive_player(
    offline: &mut OfflinePlayer,
    screen: Option<&UiScreen>,
    loaded: &LoadedMapAssets,
    collision: Option<&MapCollision>,
    input: &InputState,
    cvars: Option<&CvarRegistry>,
    dt_secs: Option<f32>,
    cameras: &mut Query<'_, '_, (&mut Transform, &mut FreeCamController), With<Camera3d>>,
    sounds: &mut Vec<PlaySoundEvent>,
) -> bool {
    if offline.viewer_only {
        return false;
    }
    let Some(session) = offline.session.as_mut() else {
        return false;
    };
    let Some(bsp) = loaded.bsp.as_ref() else {
        return false;
    };
    if session
        .stale_bsp
        .as_ref()
        .is_some_and(|stale| Arc::ptr_eq(stale, bsp))
        || !loaded
            .map_name
            .as_deref()
            .is_some_and(|name| normalize_map_name(name) == session.map)
    {
        // The requested map has not finished loading yet.
        return false;
    }
    session.stale_bsp = None;

    let cmd = usercmd_to_pmove_input(&input.last_user_cmd);
    let current_camera = cameras.iter().next().map(|(t, _)| *t);

    let respawn = session
        .player
        .as_ref()
        .is_none_or(|p| !Arc::ptr_eq(&p.bsp, bsp));
    if respawn {
        // Reuse the renderer's collision map once it has been rebuilt for this BSP.
        let clip = match collision {
            Some(mc) => match mc.clip.as_ref().filter(|c| clip_matches_bsp(c, bsp)) {
                Some(clip) => Arc::clone(clip),
                None => return false,
            },
            None => Arc::new(ClipMap::from_bsp(bsp)),
        };
        let (origin, angles) = find_offline_spawn(bsp)
            .unwrap_or_else(|| player_from_camera(&loaded.spawn_transform, STAND_VIEWHEIGHT));
        let ps = spawn_player_state(
            &clip,
            origin,
            angles,
            cmd.angles,
            cmd.server_time,
            &mut session.noclip,
        );
        let brushes = offline_brush_colliders(bsp, &clip, loaded.script_initial_state.as_deref());
        info!(
            map = %session.map,
            origin = ?ps.origin,
            brushes = brushes.len(),
            "offline player spawned"
        );
        let init_origin = ps.origin;
        let init_lean = ps.leanf;
        let spawn_time = ps.command_time;
        let mut player = SpawnedPlayer {
            ps,
            prev_origin: init_origin,
            prev_leanf: init_lean,
            tick_accum_secs: 0.0,
            bsp: Arc::clone(bsp),
            clip,
            brushes,
            view: ViewState::default(),
            camera: None,
            events: EventDispatcher::new(),
        };
        // Start tracking the event ring at the spawn sequence (`CG_ResetEntity`): a first-seen
        // entity only primes the dispatcher, so the first `pmove` tick's events count as new.
        movement_sounds(&mut player, spawn_time, &mut Vec::new());
        session.player = Some(player);
    }
    let Some(player) = session.player.as_mut() else {
        return false;
    };

    // Something else placed the camera (e.g. a scripted viewpoint): continue from there.
    if let (Some(current), Some(last)) = (current_camera, player.camera)
        && camera_teleported(&current, &last)
    {
        let (origin, angles) = player_from_camera(&current, player.ps.view_height);
        player.ps.origin = origin;
        player.ps.velocity = glam::Vec3::ZERO;
        player.prev_origin = origin;
        player.prev_leanf = player.ps.leanf;
        player.tick_accum_secs = 0.0;
        player.view.clear_step();
        player.view.clear_duck();
        set_view_angles(&mut player.ps, angles, cmd.angles);
    }

    let tick_msec = crate::input::pacing::tick_interval_msec(
        cvars.and_then(|c| c.get_i32("com_maxfps")).unwrap_or(125),
    );
    let tick_secs = tick_msec as f32 / 1000.0;
    let paused = screen.is_some_and(|s| *s != UiScreen::InGame) || !input.capture_gameplay_input;
    let alpha = if paused {
        // Menus and the console pause the local game (`cl_paused`).
        player.ps.command_time = cmd.server_time;
        player.prev_origin = player.ps.origin;
        player.prev_leanf = player.ps.leanf;
        player.tick_accum_secs = 0.0;
        1.0
    } else if let Some(dt) = dt_secs.filter(|&d| d.is_finite() && d > 0.0)
        && tick_msec > 1
    {
        // Decoupled fixed-tick offline physics: step `pmove` in exact `tick_msec` increments
        // (`com_maxfps`) and interpolate translation smoothly across intermediate render frames.
        player.tick_accum_secs = (player.tick_accum_secs + dt).min(0.2);
        let pmove_cfg = offline_pmove_config(cvars);
        let mut steps = 0usize;
        while player.tick_accum_secs >= tick_secs && steps < etgold_net::MAX_USERCMDS_PER_FRAME {
            player.tick_accum_secs -= tick_secs;
            player.prev_origin = player.ps.origin;
            player.prev_leanf = player.ps.leanf;
            let prev_view_height = player.ps.view_height;
            let mut step_cmd = cmd;
            step_cmd.weapon = player.ps.weapon;
            step_cmd.server_time = player.ps.command_time.wrapping_add(tick_msec as i32);
            let world = CompositeWorld {
                clipmap: player.clip.as_ref(),
                entities: &player.brushes,
            };
            let event_sequence = player.ps.event_sequence;
            pmove(&mut player.ps, &step_cmd, &world, &pmove_cfg);
            let step_absorbed = smooth_view_height(
                &mut player.view,
                prev_view_height,
                player.prev_origin.z,
                &player.ps,
                event_sequence,
                step_cmd.server_time,
            );
            player.prev_origin.z += step_absorbed;
            movement_sounds(player, step_cmd.server_time, sounds);
            steps += 1;
        }
        (player.tick_accum_secs / tick_secs).clamp(0.0, 1.0)
    } else {
        // Headless test without `Time<Real>` or `com_maxfps 0`: step directly on `cmd.server_time`.
        player.prev_origin = player.ps.origin;
        player.prev_leanf = player.ps.leanf;
        let prev_view_height = player.ps.view_height;
        let mut cmd = cmd;
        cmd.weapon = player.ps.weapon;
        let world = CompositeWorld {
            clipmap: player.clip.as_ref(),
            entities: &player.brushes,
        };
        let event_sequence = player.ps.event_sequence;
        pmove(&mut player.ps, &cmd, &world, &offline_pmove_config(cvars));
        let _ = smooth_view_height(
            &mut player.view,
            prev_view_height,
            player.prev_origin.z,
            &player.ps,
            event_sequence,
            cmd.server_time,
        );
        movement_sounds(player, cmd.server_time, sounds);
        1.0
    };

    // Instantaneous 0 ms mouse look on every render frame; smooth sub-tick translation.
    let render_origin = player.prev_origin.lerp(player.ps.origin, alpha);
    let render_lean = player.prev_leanf + (player.ps.leanf - player.prev_leanf) * alpha;
    let render_angles = if paused {
        player.ps.view_angles
    } else {
        let pitch_short = (etgold_net::angle2short(cmd.angles.x) as i32
            + etgold_net::angle2short(player.ps.delta_angles.x) as i32)
            as i16;
        let yaw_short = (etgold_net::angle2short(cmd.angles.y) as i32
            + etgold_net::angle2short(player.ps.delta_angles.y) as i32)
            as i16;
        let roll_short = (etgold_net::angle2short(cmd.angles.z) as i32
            + etgold_net::angle2short(player.ps.delta_angles.z) as i32)
            as i16;
        glam::Vec3::new(
            etgold_net::short2angle(pitch_short.clamp(-16000, 16000)),
            etgold_net::short2angle(yaw_short),
            etgold_net::short2angle(roll_short),
        )
    };
    let sub_ms = player.tick_accum_secs * 1000.0;
    let view_z = player
        .view
        .step_and_land_offset_sub(player.ps.command_time, sub_ms)
        + player
            .view
            .duck_offset_sub(player.ps.is_prone(), player.ps.command_time, sub_ms);
    let eye = eye_transform_interpolated(
        render_origin,
        player.ps.view_height as f32,
        render_lean,
        render_angles,
        view_z,
    );
    for (mut transform, _) in cameras.iter_mut() {
        if transform.translation != eye.translation || transform.rotation != eye.rotation {
            transform.translation = eye.translation;
            transform.rotation = eye.rotation;
        }
    }
    player.camera = Some(eye);
    true
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    use etgold_physics::{CONTENTS_SOLID, ENTITYNUM_NONE, bg_add_predictable_event};

    use super::*;
    use crate::cmd::{CmdSystems, EtCmdPlugin};
    use crate::input::{
        ConsoleCommandEvent, InputKey, InputSettings, KeyBindTable, bind_press_commands,
        bind_release_commands,
    };
    use crate::ui::ConsoleState;

    const MAP: &str = "offline_test";

    /// A synthetic BSP of axis-aligned solid boxes and one `info_player_deathmatch`.
    fn synthetic_bsp(boxes: &[(glam::Vec3, glam::Vec3)], spawn: &str) -> BspMap {
        let mut planes = vec![BspPlane {
            normal: glam::Vec3::X,
            dist: 0.0,
        }];
        let mut brush_sides = Vec::new();
        let mut brushes = Vec::new();
        for &(mins, maxs) in boxes {
            let first_side = brush_sides.len() as i32;
            for (normal, dist) in [
                (glam::Vec3::X, maxs.x),
                (-glam::Vec3::X, -mins.x),
                (glam::Vec3::Y, maxs.y),
                (-glam::Vec3::Y, -mins.y),
                (glam::Vec3::Z, maxs.z),
                (-glam::Vec3::Z, -mins.z),
            ] {
                brush_sides.push(BspBrushSide {
                    plane_num: planes.len() as i32,
                    shader_num: 0,
                });
                planes.push(BspPlane { normal, dist });
            }
            brushes.push(BspBrush {
                first_side,
                num_sides: 6,
                shader_num: 0,
            });
        }
        let num_brushes = brushes.len() as i32;
        let leaf = |cluster: i32, mins: [i32; 3], maxs: [i32; 3]| BspLeaf {
            cluster,
            area: 0,
            mins,
            maxs,
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: num_brushes,
        };
        let mut worldspawn = HashMap::new();
        worldspawn.insert("classname".to_owned(), "worldspawn".to_owned());
        let mut spawn_ent = HashMap::new();
        spawn_ent.insert("classname".to_owned(), "info_player_deathmatch".to_owned());
        spawn_ent.insert("origin".to_owned(), spawn.to_owned());
        spawn_ent.insert("angle".to_owned(), "0".to_owned());
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: vec![
                BspEntity {
                    properties: worldspawn,
                },
                BspEntity {
                    properties: spawn_ent,
                },
            ],
            shaders: vec![BspShader {
                name: "textures/common/stone".to_owned(),
                surface_flags: 0,
                content_flags: CONTENTS_SOLID as i32,
            }],
            planes,
            nodes: vec![BspNode {
                plane: 0,
                children: [-1, -2],
                mins: [-4096, -4096, -4096],
                maxs: [4096, 4096, 4096],
            }],
            leaves: vec![
                leaf(0, [0, -4096, -4096], [4096, 4096, 4096]),
                leaf(1, [-4096, -4096, -4096], [0, 4096, 4096]),
            ],
            leaf_faces: Vec::new(),
            leaf_brushes: (0..num_brushes).collect(),
            models: vec![BspModel {
                mins: glam::Vec3::splat(-4096.0),
                maxs: glam::Vec3::splat(4096.0),
                first_face: 0,
                num_faces: 0,
                first_brush: 0,
                num_brushes,
            }],
            brushes,
            brush_sides,
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: LightGrid::empty(),
            vis_data: BspVisData::default(),
        }
    }

    /// Floor top at `z = 0` and a wall whose near face is at `x = 128`.
    fn floor_and_wall() -> BspMap {
        synthetic_bsp(
            &[
                (
                    glam::Vec3::new(-1024.0, -1024.0, -64.0),
                    glam::Vec3::new(1024.0, 1024.0, 0.0),
                ),
                (
                    glam::Vec3::new(128.0, -1024.0, 0.0),
                    glam::Vec3::new(192.0, 1024.0, 256.0),
                ),
            ],
            "0 0 64",
        )
    }

    #[derive(Resource, Default)]
    struct TestClock(u64);

    /// The input plugin's `build_usercmd_system` on a fixed 8 msec (125 fps) clock.
    fn test_usercmd_system(
        mut clock: ResMut<TestClock>,
        settings: Res<InputSettings>,
        mut state: ResMut<InputState>,
    ) {
        clock.0 += 8;
        state.advance_frame_time(clock.0);
        let msec = state.frame_msec;
        state.last_user_cmd = state.create_cmd(&settings, msec);
        state.buttons.clear_was_pressed();
    }

    /// Sound files the offline player made.
    #[derive(Resource, Default)]
    struct HeardSounds(Vec<String>);

    fn hear_sounds_system(
        mut heard: ResMut<HeardSounds>,
        mut sounds: MessageReader<PlaySoundEvent>,
    ) {
        for sound in sounds.read() {
            if let PlaySoundEvent::Entity { path, .. } = sound {
                heard.0.push(path.clone());
            }
        }
    }

    fn offline_app(bsp: BspMap, cheats: bool) -> (App, Entity) {
        let bsp = Arc::new(bsp);
        let clip = Arc::new(ClipMap::from_bsp(&bsp));
        let mut app = App::new();
        app.add_plugins(EtCmdPlugin)
            .init_resource::<CvarStore>()
            .init_resource::<KeyBindTable>()
            .init_resource::<InputState>()
            .init_resource::<InputSettings>()
            .init_resource::<ConsoleState>()
            .init_resource::<ClientGameSession>()
            .init_resource::<LiveFrame>()
            .init_resource::<OfflinePlayer>()
            .init_resource::<TestClock>()
            .insert_resource(LoadedMapAssets {
                map_name: Some(MAP.to_owned()),
                bsp: Some(bsp),
                ..LoadedMapAssets::default()
            })
            .insert_resource(MapCollision { clip: Some(clip) })
            .add_message::<PlaySoundEvent>()
            .init_resource::<HeardSounds>()
            .add_systems(Update, test_usercmd_system.after(CmdSystems::Execute))
            .add_systems(PostUpdate, offline_pmove_system)
            .add_systems(Last, hear_sounds_system);
        app.world_mut()
            .resource_mut::<InputState>()
            .capture_gameplay_input = true;
        app.world_mut()
            .resource_mut::<OfflinePlayer>()
            .start(MAP, cheats, None);
        let cam = app
            .world_mut()
            .spawn((
                Camera3d::default(),
                Transform::default(),
                FreeCamController::default(),
            ))
            .id();
        (app, cam)
    }

    fn ps(app: &App) -> PmovePlayerState {
        app.world()
            .resource::<OfflinePlayer>()
            .player_state()
            .expect("offline player spawned")
            .clone()
    }

    fn run(app: &mut App, frames: usize) {
        for _ in 0..frames {
            app.update();
        }
    }

    /// Presses / releases `key` through the real bind table and command buffer.
    fn key(app: &mut App, code: KeyCode, name: &str, pressed: bool) {
        let binding = app
            .world()
            .resource::<KeyBindTable>()
            .get(InputKey::Key(code))
            .expect("key is bound")
            .to_owned();
        let lines = if pressed {
            bind_press_commands(&binding, name)
        } else {
            bind_release_commands(&binding, name)
        };
        for line in lines {
            app.world_mut().write_message(ConsoleCommandEvent(line));
        }
    }

    #[test]
    fn offline_player_falls_under_gravity_and_lands_on_the_floor() {
        let (mut app, cam) = offline_app(floor_and_wall(), false);
        app.update();
        let spawned = ps(&app);
        assert!((spawned.origin.z - (64.0 + SPAWN_LIFT)).abs() < 1e-3);
        assert!(app.world().resource::<OfflinePlayer>().drives_camera());

        run(&mut app, 10);
        let falling = ps(&app);
        assert!(falling.origin.z < spawned.origin.z, "{:?}", falling.origin);
        assert!(falling.velocity.z < 0.0);
        assert_eq!(falling.ground_entity_num, ENTITYNUM_NONE);

        run(&mut app, 200);
        let landed = ps(&app);
        assert!(
            (landed.origin.z - 24.125).abs() < 0.5,
            "player must rest on the floor brush: {:?}",
            landed.origin
        );
        assert_ne!(landed.ground_entity_num, ENTITYNUM_NONE);
        // #295: the landing goes through the cgame's `EV_FALL_*` handler.
        let heard = &app.world().resource::<HeardSounds>().0;
        assert!(
            heard.iter().any(|p| p.ends_with("_jump.wav")),
            "landing sound: {heard:?}"
        );

        // The camera sits at the player's eye.
        let tf = *app.world().get::<Transform>(cam).unwrap();
        let eye = landed.origin + glam::Vec3::new(0.0, 0.0, landed.view_height as f32);
        assert!(tf.translation.distance(et_to_bevy_pos(eye)) < 1e-3);
    }

    #[test]
    fn user_binds_walk_the_player_into_clipmap_walls() {
        let (mut app, _) = offline_app(floor_and_wall(), false);
        // A non-default bind, like a player's rebound movement key.
        app.world_mut()
            .write_message(ConsoleCommandEvent("bind i +forward".to_owned()));
        run(&mut app, 120);
        let standing = ps(&app);
        assert!(standing.origin.x.abs() < 1e-3);

        key(&mut app, KeyCode::KeyI, "i", true);
        run(&mut app, 60);
        let walking = ps(&app);
        assert!(
            walking.origin.x > 50.0,
            "+forward must walk: {:?}",
            walking.origin
        );
        // #295: Explore Map footsteps (`EV_FOOTSTEP` on `CHAN_BODY`).
        let heard = &app.world().resource::<HeardSounds>().0;
        assert!(
            heard
                .iter()
                .any(|p| p.starts_with("sound/player/footsteps/") && !p.ends_with("_jump.wav")),
            "footsteps: {heard:?}"
        );

        run(&mut app, 200);
        let blocked = ps(&app);
        let wall_contact = 128.0 - STAND_MAXS.x;
        assert!(
            blocked.origin.x <= wall_contact + 0.5 && blocked.origin.x > wall_contact - 2.0,
            "the wall brush must stop the player: {:?}",
            blocked.origin
        );

        key(&mut app, KeyCode::KeyI, "i", false);
        run(&mut app, 60);
        assert!(ps(&app).velocity.length() < 1.0);
    }

    #[test]
    fn sensitivity_and_m_yaw_cvars_scale_offline_view() {
        let yaw_turn = |sensitivity: &str, m_yaw: &str| {
            let (mut app, _) = offline_app(floor_and_wall(), false);
            let mut reg = CvarRegistry::new();
            let _ = reg.register("sensitivity", sensitivity, CvarFlags::ARCHIVE);
            let _ = reg.register("m_yaw", m_yaw, CvarFlags::ARCHIVE);
            let _ = reg.register("cl_mouseAccel", "0", CvarFlags::ARCHIVE);
            app.world_mut()
                .resource_mut::<InputSettings>()
                .sync_from_cvars(&reg);
            run(&mut app, 2);
            let before = ps(&app).view_angles.y;
            app.world_mut().resource_mut::<InputState>().pending_mouse = Vec2::new(-100.0, 0.0);
            app.update();
            wrap180(ps(&app).view_angles.y - before)
        };
        let base = yaw_turn("1", "0.022");
        assert!((base - 2.2).abs() < 0.02, "{base}");
        assert!((yaw_turn("3", "0.022") - base * 3.0).abs() < 0.05);
        assert!((yaw_turn("1", "0.044") - base * 2.0).abs() < 0.05);
    }

    #[test]
    fn noclip_needs_devmap_and_flies_without_gravity() {
        let (mut app, _) = offline_app(floor_and_wall(), false);
        app.update();
        assert_eq!(
            app.world_mut()
                .resource_mut::<OfflinePlayer>()
                .toggle_noclip(),
            Err(CHEATS_DISABLED)
        );

        let (mut app, _) = offline_app(floor_and_wall(), true);
        app.update();
        let start = ps(&app).origin;
        assert_eq!(
            app.world_mut()
                .resource_mut::<OfflinePlayer>()
                .toggle_noclip(),
            Ok(true)
        );
        run(&mut app, 60);
        let floating = ps(&app);
        assert_eq!(floating.pm_type, PmType::Noclip);
        assert!((floating.origin.z - start.z).abs() < 1e-3, "{floating:?}");
        assert_eq!(
            app.world_mut()
                .resource_mut::<OfflinePlayer>()
                .toggle_noclip(),
            Ok(false)
        );
        run(&mut app, 120);
        assert!(ps(&app).origin.z < start.z - 20.0);
    }

    #[test]
    fn waits_for_the_requested_map_and_yields_when_going_live() {
        let (mut app, _) = offline_app(floor_and_wall(), false);
        // The resident map at command time never counts as the requested load.
        let resident = app.world().resource::<LoadedMapAssets>().bsp.clone();
        app.world_mut()
            .resource_mut::<OfflinePlayer>()
            .start(MAP, false, resident);
        run(&mut app, 3);
        assert!(
            app.world()
                .resource::<OfflinePlayer>()
                .player_state()
                .is_none()
        );
        assert!(!app.world().resource::<OfflinePlayer>().drives_camera());

        let reloaded = Arc::new(floor_and_wall());
        let clip = Arc::new(ClipMap::from_bsp(&reloaded));
        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(reloaded);
        app.world_mut().resource_mut::<MapCollision>().clip = Some(clip);
        app.update();
        assert!(app.world().resource::<OfflinePlayer>().drives_camera());

        app.world_mut()
            .resource_mut::<ClientGameSession>()
            .link
            .phase = LinkPhase::Handshake;
        app.update();
        let offline = app.world().resource::<OfflinePlayer>();
        assert!(!offline.is_active());
        assert!(!offline.drives_camera());
    }

    /// [`floor_and_wall`] with the wall moved into inline model `*1`, owned by a `classname`
    /// entity (a door, or a trigger).
    fn floor_and_brush_entity(classname: &str) -> BspMap {
        let mut bsp = floor_and_wall();
        bsp.models[0].num_brushes = 1;
        bsp.models.push(BspModel {
            mins: glam::Vec3::new(128.0, -1024.0, 0.0),
            maxs: glam::Vec3::new(192.0, 1024.0, 256.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 1,
            num_brushes: 1,
        });
        bsp.leaf_brushes = vec![0];
        for leaf in &mut bsp.leaves {
            leaf.num_leaf_brushes = 1;
        }
        let mut door = HashMap::new();
        door.insert("classname".to_owned(), classname.to_owned());
        door.insert("model".to_owned(), "*1".to_owned());
        bsp.entities
            .push(etgold_bsp::BspEntity { properties: door });
        bsp
    }

    /// Walks `+forward` for a while and returns how far the player got.
    fn walk_forward(bsp: BspMap) -> f32 {
        let (mut app, _) = offline_app(bsp, false);
        app.world_mut()
            .write_message(ConsoleCommandEvent("bind i +forward".to_owned()));
        run(&mut app, 120);
        key(&mut app, KeyCode::KeyI, "i", true);
        run(&mut app, 260);
        ps(&app).origin.x
    }

    /// #263: inline brush entities (doors, walls, bridges) block the offline player; triggers
    /// do not.
    #[test]
    fn inline_brush_entities_block_the_offline_player() {
        let door = floor_and_brush_entity("func_door");
        let clip = ClipMap::from_bsp(&door);
        assert_eq!(offline_brush_colliders(&door, &clip, None).len(), 1);
        let wall_contact = 128.0 - STAND_MAXS.x;
        let x = walk_forward(door);
        assert!(
            x <= wall_contact + 0.5 && x > wall_contact - 2.0,
            "the door must stop the player: {x}"
        );

        let trigger = floor_and_brush_entity("trigger_multiple");
        let clip = ClipMap::from_bsp(&trigger);
        assert!(offline_brush_colliders(&trigger, &clip, None).is_empty());
        assert!(walk_forward(trigger) > 192.0, "triggers are not solid");
    }

    /// #263: the offline eye leans like `CG_OffsetFirstPersonView` and smooths stair steps.
    #[test]
    fn offline_eye_leans_and_smooths_steps() {
        let mut ps = PmovePlayerState {
            origin: glam::Vec3::new(0.0, 0.0, 24.0),
            view_height: 40,
            ..PmovePlayerState::default()
        };
        let upright = eye_transform(&ps, 0.0);
        ps.leanf = 20.0;
        let leaning = eye_transform(&ps, 0.0);
        let eye = bevy_to_et_pos(leaning.translation);
        // Rolled right vector at yaw 0 is -Y (and slightly down): the eye moves right.
        assert!(eye.y < -19.0 && eye.z < 64.0, "{eye:?}");
        assert!(leaning.rotation.angle_between(upright.rotation) > 0.1);

        let mut view = ViewState::default();
        let prev_z = ps.origin.z;
        ps.origin.z += 16.0;
        bg_add_predictable_event(&mut ps, etgold_physics::EV_STEP_16, 0);
        let absorbed = smooth_view_height(&mut view, ps.view_height, prev_z, &ps, 0, 1000);
        assert!((absorbed - 16.0).abs() < 1e-3, "{absorbed}");
        let lifted_prev_z = prev_z + absorbed;
        // At `alpha = 0` (start of the 8 ms tick), lifted `prev_z + step_offset` stays at `prev_z`
        // (zero downward plunge) and glides smoothly across intermediate sub-tick render frames.
        let eye_0 = lifted_prev_z + view.step_and_land_offset_sub(1000, 0.0);
        let eye_4 = lifted_prev_z + view.step_and_land_offset_sub(1000, 4.0);
        assert!((eye_0 - prev_z).abs() < 1e-3, "{eye_0} vs {prev_z}");
        assert!((eye_4 - (prev_z + 0.32)).abs() < 1e-3, "{eye_4}");
        assert_eq!(view.step_and_land_offset_sub(1500, 0.0), 0.0);

        // Uphill `EV_STEP_4` seam with exact `2.2` unit rise smooths `2.2` (not `4.0`).
        let uphill_prev_z = ps.origin.z;
        ps.origin.z += 2.2;
        let seq = ps.event_sequence;
        bg_add_predictable_event(&mut ps, etgold_physics::EV_STEP_4, 0);
        let uphill_absorbed =
            smooth_view_height(&mut view, ps.view_height, uphill_prev_z, &ps, seq, 1600);
        assert!((uphill_absorbed - 2.2).abs() < 1e-3, "{uphill_absorbed}");
        assert!(
            ((uphill_prev_z + uphill_absorbed) + view.step_and_land_offset_sub(1600, 0.0)
                - uphill_prev_z)
                .abs()
                < 1e-3
        );

        // Crouch (`DUCK_TIME` = 100 ms) and prone (`PRONE_TIME` = 500 ms) smooth viewheight.
        ps.view_height = 16;
        let _ = smooth_view_height(&mut view, 40, ps.origin.z, &ps, ps.event_sequence, 2000);
        assert!((view.duck_offset_sub(false, 2000, 0.0) - 24.0).abs() < 1e-3);
        assert!((view.duck_offset_sub(false, 2048, 2.0) - 12.0).abs() < 1e-3);
        assert_eq!(view.duck_offset_sub(false, 2100, 0.0), 0.0);

        ps.view_height = -8;
        ps.eflags.insert(etgold_physics::EntityFlags::PRONE);
        let _ = smooth_view_height(&mut view, 16, ps.origin.z, &ps, ps.event_sequence, 3000);
        assert!((view.duck_offset_sub(true, 3000, 0.0) - 24.0).abs() < 1e-3);
        assert!((view.duck_offset_sub(true, 3250, 0.0) - 12.0).abs() < 1e-3);
        assert_eq!(view.duck_offset_sub(true, 3500, 0.0), 0.0);
    }

    /// #263: `cg_activateLean` and the local game's fixed physics reach offline `Pmove`.
    #[test]
    fn offline_pmove_config_reads_lean_and_fixed_physics() {
        let mut reg = CvarRegistry::new();
        let _ = reg.register("cg_activateLean", "1", CvarFlags::ARCHIVE);
        let _ = reg.register("g_fixedphysics", "1", CvarFlags::empty());
        let _ = reg.register("g_fixedphysicsfps", "333", CvarFlags::empty());
        let _ = reg.register("g_jumpDelay", "0", CvarFlags::empty());
        let config = offline_pmove_config(Some(&reg));
        assert!(config.activate_lean);
        assert!(config.fixed_physics);
        assert_eq!(config.fixed_physics_fps, 333);
        assert_eq!(config.jump_delay_ms, 0);
        let _ = reg.set("g_fixedphysics", "0");
        assert!(!offline_pmove_config(Some(&reg)).fixed_physics);
        let defaults = offline_pmove_config(None);
        assert!(!defaults.activate_lean && defaults.fixed_physics);
        assert_eq!(defaults.fixed_physics_fps, 125);
        assert_eq!(defaults.jump_delay_ms, PM_JUMP_DELAY);
    }

    #[test]
    fn spawn_prefers_player_spawns_with_select_spawn_point_lift() {
        let bsp = floor_and_wall();
        let (origin, angles) = find_offline_spawn(&bsp).unwrap();
        assert_eq!(origin, glam::Vec3::new(0.0, 0.0, 64.0 + SPAWN_LIFT));
        assert_eq!(angles, glam::Vec3::ZERO);

        let t = Transform::from_translation(et_to_bevy_pos(glam::Vec3::new(10.0, 20.0, 70.0)))
            .with_rotation(et_angles_to_bevy_quat(glam::Vec3::new(15.0, 90.0, 0.0)));
        let (o, a) = player_from_camera(&t, 40);
        assert!(
            (o - glam::Vec3::new(10.0, 20.0, 30.0)).length() < 1e-3,
            "{o:?}"
        );
        assert!(
            (a.x - 15.0).abs() < 1e-2 && (a.y - 90.0).abs() < 1e-2,
            "{a:?}"
        );
    }
}
