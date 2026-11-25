//! Offline `/map` / `/devmap` exploration (#160): the local player runs the real
//! `etgold-physics` `Pmove` (`bg_pmove.c`) against the loaded map's [`ClipMap`], driven by the
//! same usercmd the network path sends ([`InputState::last_user_cmd`], built from the player's
//! binds and `sensitivity` / `m_*` / `cl_mouseAccel` / `j_*` cvars).
//!
//! - Walking, jumping, crouching, prone, ladders, water, stairs and gravity come from `Pmove`.
//! - `/noclip` toggles `PM_NOCLIP` flight; like the game module it needs cheats (`/devmap`).
//! - Connecting, playing a demo or `/disconnect` hand the camera back to the free-cam.
//! - The Map Explorer (and [`OfflinePlayer::viewer_only`]) keeps the free-flying viewer.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};
use etgold_cgame::usercmd_to_pmove_input;
use etgold_cvar::{CmdArgs, CvarRegistry};
use etgold_physics::{
    ClipMap, MASK_PLAYERSOLID, PmType, PmoveConfig, PmovePlayerState, STAND_MAXS, STAND_MINS,
    STAND_VIEWHEIGHT, pmove,
};
use tracing::{info, warn};

use super::ClientGameSession;
use super::net_loop::{LinkPhase, LiveFrame, normalize_map_name};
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
    bsp: Arc<BspMap>,
    clip: Arc<ClipMap>,
    /// Camera transform written last frame, to notice external teleports.
    camera: Option<Transform>,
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

/// `Startup` (before the cgame command table): registers `noclip`, forwarded to the server
/// while connected and handled by [`OfflinePlayer`] offline.
pub fn register_offline_commands_system(registry: Option<ResMut<CommandRegistry>>) {
    if let Some(mut registry) = registry
        && !registry.contains("noclip")
    {
        registry.add(
            "noclip",
            "Toggles noclip flight (needs cheats, e.g. /devmap).",
            cmd_noclip,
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

/// `pmove_fixed` / `pmove_msec` from the cvar store (defaults otherwise).
fn offline_pmove_config(cvars: Option<&CvarRegistry>) -> PmoveConfig {
    let mut config = PmoveConfig::default();
    if let Some(reg) = cvars {
        if let Some(fixed) = reg.get_bool("pmove_fixed") {
            config.pmove_fixed = fixed;
        }
        if let Some(msec) = reg.get_i32("pmove_msec") {
            config.pmove_msec = msec.clamp(8, 33);
        }
    }
    config
}

/// Camera transform at the player's eye (`origin + viewheight`, view angles).
fn eye_transform(ps: &PmovePlayerState) -> Transform {
    let eye = ps.origin + glam::Vec3::new(0.0, 0.0, ps.view_height as f32);
    Transform::from_translation(et_to_bevy_pos(eye))
        .with_rotation(et_angles_to_bevy_quat(ps.view_angles))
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
    mut cameras: Query<(&mut Transform, &mut FreeCamController), With<Camera3d>>,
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

    let held = drive_player(
        &mut offline,
        screen.as_deref().map(State::get),
        &loaded,
        collision.as_deref(),
        &input,
        cvars.as_deref().map(|c| &c.0),
        &mut cameras,
    );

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
fn drive_player(
    offline: &mut OfflinePlayer,
    screen: Option<&UiScreen>,
    loaded: &LoadedMapAssets,
    collision: Option<&MapCollision>,
    input: &InputState,
    cvars: Option<&CvarRegistry>,
    cameras: &mut Query<'_, '_, (&mut Transform, &mut FreeCamController), With<Camera3d>>,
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
        info!(map = %session.map, origin = ?ps.origin, "offline player spawned");
        session.player = Some(SpawnedPlayer {
            ps,
            bsp: Arc::clone(bsp),
            clip,
            camera: None,
        });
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
        set_view_angles(&mut player.ps, angles, cmd.angles);
    }

    let paused = screen.is_some_and(|s| *s != UiScreen::InGame) || !input.capture_gameplay_input;
    if paused {
        // Menus and the console pause the local game (`cl_paused`).
        player.ps.command_time = cmd.server_time;
    } else {
        let mut cmd = cmd;
        cmd.weapon = player.ps.weapon;
        pmove(
            &mut player.ps,
            &cmd,
            player.clip.as_ref(),
            &offline_pmove_config(cvars),
        );
    }

    let eye = eye_transform(&player.ps);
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
    use etgold_cvar::CvarFlags;
    use etgold_physics::{CONTENTS_SOLID, ENTITYNUM_NONE};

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
            .add_systems(Update, test_usercmd_system.after(CmdSystems::Execute))
            .add_systems(PostUpdate, offline_pmove_system);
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
