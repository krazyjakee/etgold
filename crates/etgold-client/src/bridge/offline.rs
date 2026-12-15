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
    etjump_map_has_jump_delay_bug, pmove,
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
    /// BSP `worldspawn` `"nojumpdelay"` flag (inverts `SURF_NOJUMPDELAY` on ETJump maps).
    worldspawn_no_jump_delay: bool,
    /// ETJump `jumpDelayBug` map flag (`solstice` / `stonehalls2`).
    jump_delay_bug: bool,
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
        let _ = cvars.0.register("g_fixedphysics", "0", CvarFlags::empty());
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

/// Reads the BSP `worldspawn` entity's ETJump `"nojumpdelay"` key (non-zero -> `true`).
fn bsp_worldspawn_no_jump_delay(bsp: &BspMap) -> bool {
    bsp.entities
        .iter()
        .find(|ent| has_class(ent, "worldspawn"))
        .and_then(|ent| {
            ent.properties
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("nojumpdelay"))
                .map(|(_, v)| v.trim().parse::<i32>().unwrap_or(0) != 0)
        })
        .unwrap_or(false)
}

/// `pmove_fixed` / `pmove_msec`, `cg_activateLean` and the local game's `g_fixedphysics` /
/// `g_fixedphysicsfps` / `g_jumpDelay` from the cvar store.
///
/// Defaults to `g_fixedphysics 0` (`SnapVector` velocity rounding every decoupled `com_maxfps`
/// step, matching vanilla W:ET 2.60b, ETJump 3.7.1, and ETGold Native) with ETJump's
/// `SURF_NOJUMPDELAY` surface toggle enabled.
fn offline_pmove_config(cvars: Option<&CvarRegistry>) -> PmoveConfig {
    let mut config = PmoveConfig {
        etjump_surface_jump_delay: true,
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

fn offline_pmove_config_for_player(
    cvars: Option<&CvarRegistry>,
    player: &SpawnedPlayer,
) -> PmoveConfig {
    let mut config = offline_pmove_config(cvars);
    config.worldspawn_no_jump_delay = player.worldspawn_no_jump_delay;
    config.jump_delay_bug = player.jump_delay_bug;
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
        || frame.as_deref().is_some_and(|f| f.active && !f.synthetic)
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
        let worldspawn_no_jump_delay = bsp_worldspawn_no_jump_delay(bsp);
        let jump_delay_bug = etjump_map_has_jump_delay_bug(&session.map);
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
            worldspawn_no_jump_delay,
            jump_delay_bug,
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
        let pmove_cfg = offline_pmove_config_for_player(cvars, player);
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
        let pmove_cfg = offline_pmove_config_for_player(cvars, player);
        let world = CompositeWorld {
            clipmap: player.clip.as_ref(),
            entities: &player.brushes,
        };
        let event_sequence = player.ps.event_sequence;
        pmove(&mut player.ps, &cmd, &world, &pmove_cfg);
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
mod tests;
