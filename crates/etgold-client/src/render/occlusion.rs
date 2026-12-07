//! World-view occlusion (#209): stop rendering the 3D world behind opaque screens.
//!
//! - [`spawn_ui_camera`] gives `bevy_ui` and `bevy_egui` their own lightweight SDR [`Camera2d`]
//!   (`Msaa::Off`, no `Hdr` / bloom / SSAO / tonemapping) composited over the world camera, so
//!   the world [`Camera3d`]s can be switched off without losing the menus.
//! - [`update_world_view_occlusion_system`] decides once per frame whether the world view is
//!   covered ([`world_view_occluded`]: any screen other than [`UiScreen::InGame`], or a
//!   full-screen RoQ cinematic) and then sets `Camera::is_active = false` on every world camera
//!   (main view, [`super::sky::SkyPortalCamera`], multiview PIPs). With no active 3D view Bevy
//!   builds no CSM cascades, runs no shadow / forward passes, and `WhenVisible` GPU effects stop
//!   simulating. Exactly the cameras it switched off are switched back on the frame the view is
//!   visible again. In-game overlays (console, scoreboard, limbo, Esc menu, chat) keep the world
//!   rendering.
//! - [`unload_world_on_menu_return_system`] drops the loaded map, sky portal, weather and smoke
//!   once the client is back on a front-end screen with nothing live (disconnect, demo end,
//!   offline `/disconnect`).

use std::sync::Arc;

use bevy::camera::CameraOutputMode;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::render_resource::BlendState;
use bevy_egui::PrimaryEguiContext;
use etgold_bsp::BspMap;

use super::bsp_loader::{LoadedMapAssets, MapLoadState, TextureCache};
use super::fog::MapCollision;
use super::lighting::MapEntity;
use super::pipeline_warmup::PipelineWarmupState;
use super::shader_remap::ShaderRemapState;
use super::sky::{SkyPortalState, SkyRenderState};
use super::splash::{WaterSplash, WaterSplashAssets};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LinkPhase;
use crate::bridge::offline::OfflinePlayer;
use crate::demo_play::DemoPlayback;
use crate::roq::CinematicPlayerState;
use crate::ui::state::UiScreen;
use crate::vfx::ambient::AmbientParticleEmitter;
use crate::vfx::weather::WeatherEmitter;
use crate::vfx::{ActiveSmokePlume, SkyCeilingMap, WeatherConfig};

/// Render order of the UI overlay camera: above the world camera (`0`), the sky portal (`-1`)
/// and the off-screen multiview targets.
pub const UI_CAMERA_ORDER: isize = 100;

/// Render layer of the UI overlay camera. No world entity uses it, so the 2D camera never draws
/// world content (e.g. `bevy_hanabi` effects, which also queue into 2D views); `bevy_ui` and
/// egui ignore render layers.
pub const UI_CAMERA_RENDER_LAYER: usize = 31;

/// Marker of the dedicated `bevy_ui` / `bevy_egui` overlay camera.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct UiOverlayCamera;

/// Spawns the UI overlay camera hosting every `bevy_ui` node ([`IsDefaultUiCamera`]) and the
/// primary egui context ([`PrimaryEguiContext`]).
///
/// It clears its own target to transparent and blends (premultiplied alpha) over whatever the
/// world camera wrote; when no world camera is active it is the first writer of the window and
/// clears it to [`ClearColor`] first.
///
/// Callers must disable `bevy_egui`'s `auto_create_primary_context` so the primary context is
/// not also attached to the world camera.
pub fn spawn_ui_camera(commands: &mut Commands) -> Entity {
    commands
        .spawn((
            Name::new("UiOverlayCamera"),
            UiOverlayCamera,
            Camera2d,
            Camera {
                order: UI_CAMERA_ORDER,
                clear_color: ClearColorConfig::Custom(Color::NONE),
                output_mode: CameraOutputMode::Write {
                    blend_state: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    clear_color: ClearColorConfig::Default,
                },
                ..default()
            },
            RenderLayers::layer(UI_CAMERA_RENDER_LAYER),
            Msaa::Off,
            Tonemapping::None,
            DebandDither::Disabled,
            // Required alongside world cameras so Bevy's `extract_meshes_for_gpu_building` sees
            // every camera as direct-draw (`any_gpu_culling == false`).
            bevy::render::view::NoIndirectDrawing,
            IsDefaultUiCamera,
            PrimaryEguiContext,
        ))
        .id()
}

/// `true` while an opaque screen covers the whole world view: every non-[`UiScreen::InGame`]
/// screen (main menu, server browser, first-launch wizard, connecting / downloading) and any
/// full-screen RoQ cinematic. `None` (no UI state machine, e.g. headless tools) never occludes.
#[must_use]
pub fn world_view_occluded(screen: Option<UiScreen>, cinematic_playing: bool) -> bool {
    cinematic_playing || screen.is_some_and(|s| s != UiScreen::InGame)
}

/// Whether the world view is currently covered, plus the cameras switched off because of it.
#[derive(Resource, Debug, Default)]
pub struct WorldViewOcclusion {
    occluded: bool,
    suspended: Vec<Entity>,
    /// Primary SDR `Camera3d` temporarily hosting [`IsDefaultUiCamera`] during Classic gameplay so
    /// the dedicated [`UiOverlayCamera`] pass and full-screen alpha composite can be skipped.
    ui_fast_path_camera: Option<Entity>,
    /// `Camera::is_active` state of [`UiOverlayCamera`] right before entering the SDR fast path.
    ui_camera_was_active: bool,
}

impl WorldViewOcclusion {
    /// `true` while an opaque menu or cinematic covers the world (see [`world_view_occluded`]).
    #[must_use]
    pub const fn is_occluded(&self) -> bool {
        self.occluded
    }

    /// `true` while [`IsDefaultUiCamera`] is routed directly to the primary SDR `Camera3d` and
    /// [`UiOverlayCamera`] is suspended.
    #[must_use]
    pub const fn is_ui_fast_path(&self) -> bool {
        self.ui_fast_path_camera.is_some()
    }

    /// Test constructor with a fixed occlusion state.
    #[cfg(test)]
    #[must_use]
    pub const fn with_occluded(occluded: bool) -> Self {
        Self {
            occluded,
            suspended: Vec::new(),
            ui_fast_path_camera: None,
            ui_camera_was_active: false,
        }
    }
}

/// Optional inputs of [`world_view_occluded`] and pipeline-warmup primary-camera override (#348).
#[derive(SystemParam)]
pub struct OcclusionInputs<'w> {
    screen: Option<Res<'w, State<UiScreen>>>,
    cinematic: Option<Res<'w, CinematicPlayerState>>,
    map_load: Option<Res<'w, MapLoadState>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    warmup: Option<Res<'w, PipelineWarmupState>>,
    #[cfg(test)]
    force_cinematic: Option<Res<'w, crate::ui::menu_backdrop::ForceCinematicPlaying>>,
}

impl OcclusionInputs<'_> {
    fn cinematic_playing(&self) -> bool {
        #[cfg(test)]
        let forced = self.force_cinematic.is_some();
        #[cfg(not(test))]
        let forced = false;
        let playing = self.cinematic.as_ref().is_some_and(|c| c.is_playing());
        forced || playing
    }

    fn occluded(&self) -> bool {
        world_view_occluded(
            self.screen.as_ref().map(|s| *s.get()),
            self.cinematic_playing(),
        )
    }

    /// Keeps the primary 3D camera active beneath the opaque UI overlay while startup warmup,
    /// a map load, or Phase-2 map pipeline warmup is in progress so Bevy extracts and compiles
    /// shader pipelines before entering gameplay (#348). Never wakes the 3D camera during a
    /// cinematic or the first-launch setup wizard.
    fn keep_primary_camera_for_warmup(&self) -> bool {
        if self.cinematic_playing()
            || self
                .screen
                .as_deref()
                .is_some_and(|s| *s.get() == UiScreen::FirstLaunchWizard)
        {
            return false;
        }
        let loading = self
            .map_load
            .as_deref()
            .is_some_and(MapLoadState::is_loading);
        let bsp_ptr = self
            .loaded_map
            .as_deref()
            .and_then(|m| m.bsp.as_ref())
            .map(|b| Arc::as_ptr(b) as usize);
        let pending = self
            .warmup
            .as_deref()
            .is_some_and(|w| w.needs_primary_camera(bsp_ptr));
        loading || pending
    }

    /// Keeps the map's [`SkyPortalCamera`](super::sky::SkyPortalCamera) active behind the loading
    /// screen during Phase-2 map pipeline warmup so sky-portal shader pipelines compile during
    /// `WarmingPipelines` instead of stalling `Finalizing`.
    fn keep_portal_camera_for_warmup(&self) -> bool {
        if self.cinematic_playing() {
            return false;
        }
        let bsp_ptr = self
            .loaded_map
            .as_deref()
            .and_then(|m| m.bsp.as_ref())
            .map(|b| Arc::as_ptr(b) as usize);
        self.warmup
            .as_deref()
            .is_some_and(|w| w.needs_sky_portal_camera(bsp_ptr))
    }
}

/// `PostUpdate` (before transform propagation, visibility and cascade building): deactivates
/// every active world [`Camera3d`] while [`world_view_occluded`], and re-activates exactly those
/// cameras once the view is visible again. During map loading / pipeline warmup (#348) the
/// primary 3D camera stays active beneath the opaque [`UiOverlayCamera`] so render pipelines
/// actually compile instead of waiting for `UiScreen::InGame`. Cameras spawned or re-enabled by
/// other systems while occluded are switched off (and later restored) too; cameras that were
/// already inactive are left alone.
#[allow(clippy::type_complexity)]
pub fn update_world_view_occlusion_system(
    inputs: OcclusionInputs,
    mut occlusion: ResMut<WorldViewOcclusion>,
    mut cameras: Query<
        (
            Entity,
            &mut Camera,
            Has<super::sky::SkyPortalCamera>,
            Has<super::multiview::MultiviewCamera>,
        ),
        With<Camera3d>,
    >,
) {
    let occluded = inputs.occluded();
    let keep_primary_for_warmup = occluded && inputs.keep_primary_camera_for_warmup();
    let keep_portal_for_warmup = occluded && inputs.keep_portal_camera_for_warmup();
    if occluded {
        if (keep_primary_for_warmup || keep_portal_for_warmup) && !occlusion.suspended.is_empty() {
            occlusion.suspended.retain(|&entity| {
                if let Ok((_, mut camera, is_portal, is_multiview)) = cameras.get_mut(entity)
                    && !is_multiview
                    && ((!is_portal && keep_primary_for_warmup)
                        || (is_portal && keep_portal_for_warmup))
                {
                    if !camera.is_active {
                        camera.is_active = true;
                    }
                    return false;
                }
                true
            });
        }
        for (entity, mut camera, is_portal, is_multiview) in &mut cameras {
            if !is_multiview
                && ((!is_portal && keep_primary_for_warmup)
                    || (is_portal && keep_portal_for_warmup))
            {
                continue;
            }
            if camera.is_active {
                camera.is_active = false;
                if !occlusion.suspended.contains(&entity) {
                    occlusion.suspended.push(entity);
                }
            }
        }
    } else if occlusion.occluded || !occlusion.suspended.is_empty() {
        let occlusion = &mut *occlusion;
        for entity in occlusion.suspended.drain(..) {
            if let Ok((_, mut camera, _, _)) = cameras.get_mut(entity)
                && !camera.is_active
            {
                camera.is_active = true;
            }
        }
    }
    if occlusion.occluded != occluded {
        occlusion.occluded = occluded;
    }
}

/// `true` for the front-end screens shown with no level running.
#[must_use]
pub const fn is_front_end_screen(screen: UiScreen) -> bool {
    matches!(
        screen,
        UiScreen::MainMenu | UiScreen::ServerBrowser | UiScreen::FirstLaunchWizard
    )
}

/// Sources that keep a level alive behind the menus.
#[derive(SystemParam)]
pub struct LiveWorldSources<'w> {
    session: Option<Res<'w, ClientGameSession>>,
    demo: Option<Res<'w, DemoPlayback>>,
    offline: Option<Res<'w, OfflinePlayer>>,
}

impl LiveWorldSources<'_> {
    /// A server connection (or attempt), demo playback, or offline `/map` session is running.
    fn any_live(&self) -> bool {
        let session_live = self
            .session
            .as_deref()
            .is_some_and(|s| s.is_connected() || s.link.phase != LinkPhase::Idle);
        let demo_live = self.demo.as_ref().is_some_and(|d| d.active());
        let offline_live = self.offline.as_ref().is_some_and(|o| o.is_active());
        session_live || demo_live || offline_live
    }
}

/// Per-level render / VFX state dropped by [`unload_world_on_menu_return_system`].
#[derive(SystemParam)]
pub struct WorldUnloadState<'w, 's> {
    loaded_map: Option<ResMut<'w, LoadedMapAssets>>,
    sky: Option<ResMut<'w, SkyRenderState>>,
    portal: Option<ResMut<'w, SkyPortalState>>,
    weather: Option<ResMut<'w, WeatherConfig>>,
    ceiling: Option<ResMut<'w, SkyCeilingMap>>,
    collision: Option<ResMut<'w, MapCollision>>,
    remaps: Option<ResMut<'w, ShaderRemapState>>,
    textures: Option<ResMut<'w, TextureCache>>,
    splashes: Option<ResMut<'w, WaterSplashAssets>>,
    map_load: Option<ResMut<'w, MapLoadState>>,
    map_entities: Query<'w, 's, Entity, With<MapEntity>>,
    vfx: Query<
        'w,
        's,
        Entity,
        Or<(
            With<WeatherEmitter>,
            With<AmbientParticleEmitter>,
            With<ActiveSmokePlume>,
            With<WaterSplash>,
        )>,
    >,
}

impl WorldUnloadState<'_, '_> {
    fn has_world(&self) -> bool {
        self.loaded_map
            .as_deref()
            .is_some_and(|m| m.map_name.is_some() || m.bsp.is_some())
            || !self.map_entities.is_empty()
            || !self.vfx.is_empty()
    }

    /// Despawns and resets the level; returns the dropped BSP (see [`MenuReturnWatch`]).
    fn unload(&mut self, commands: &mut Commands) -> Option<Arc<BspMap>> {
        let map_name = self.loaded_map.as_ref().and_then(|m| m.map_name.clone());
        for entity in self.map_entities.iter().chain(self.vfx.iter()) {
            commands.entity(entity).try_despawn();
        }
        if let Some(sky) = self.sky.as_deref_mut() {
            if let Some(camera) = sky.portal_camera.take() {
                commands.entity(camera).try_despawn();
            }
            *sky = SkyRenderState::default();
        }
        if let Some(portal) = self.portal.as_deref_mut()
            && *portal != SkyPortalState::default()
        {
            *portal = SkyPortalState::default();
        }
        if let Some(weather) = self.weather.as_deref_mut() {
            *weather = WeatherConfig::default();
        }
        if let Some(ceiling) = self.ceiling.as_deref_mut() {
            *ceiling = SkyCeilingMap::empty();
        }
        if let Some(collision) = self.collision.as_deref_mut() {
            collision.clip = None;
        }
        if let Some(remaps) = self.remaps.as_deref_mut() {
            remaps.reset_map_materials();
        }
        // A background load would otherwise commit a level behind the menus (#211).
        if let Some(map_load) = self.map_load.as_deref_mut() {
            map_load.cancel();
        }
        // Release the level's textures once its materials are gone (#204).
        if let Some(textures) = self.textures.as_deref_mut() {
            textures.begin_map_generation();
            textures.schedule_eviction();
        }
        // Release cached water-splash materials and live queue on map unload (#372).
        if let Some(splashes) = self.splashes.as_deref_mut() {
            splashes.clear();
        }
        // An unloaded BSP also resets the pooled bursts, transient VFX rings and decals.
        let mut bsp = None;
        if let Some(loaded_map) = self.loaded_map.as_deref_mut() {
            bsp = loaded_map.bsp.take();
            *loaded_map = LoadedMapAssets::default();
        }
        tracing::info!(map = ?map_name, "unloaded world on return to the front-end menus");
        bsp
    }
}

/// Edge tracking of [`unload_world_on_menu_return_system`].
///
/// The unloaded BSP is kept alive until the next map is loaded: several per-map systems detect
/// a new level by its `Arc` address, which a fresh allocation could otherwise reuse.
#[derive(Debug, Default)]
pub struct MenuReturnWatch {
    last_screen: Option<UiScreen>,
    was_live: bool,
    retired_bsp: Option<Arc<BspMap>>,
}

/// Unloads the level (`MapEntity`s, [`LoadedMapAssets`], sky portal camera / state, weather
/// emitter and config, smoke plumes) when the client enters a front-end screen, or the last
/// live source ends while on one, with no connection, demo or offline session left: after
/// `/disconnect`, a dropped connection, or the end of demo playback.
pub fn unload_world_on_menu_return_system(
    mut commands: Commands,
    screen: Option<Res<State<UiScreen>>>,
    live: LiveWorldSources,
    mut world: WorldUnloadState,
    mut watch: Local<MenuReturnWatch>,
) {
    let current = screen.as_deref().map(|s| *s.get());
    let is_live = live.any_live();
    let entered = current != watch.last_screen;
    let ended = watch.was_live && !is_live;
    watch.last_screen = current;
    watch.was_live = is_live;
    let map_loaded = world.loaded_map.as_ref().is_some_and(|m| m.bsp.is_some());
    if map_loaded {
        watch.retired_bsp = None;
    }

    if is_live || !(entered || ended) || !current.is_some_and(is_front_end_screen) {
        return;
    }
    if world.has_world() {
        watch.retired_bsp = world.unload(&mut commands);
    }
}

/// `PostUpdate` (after [`update_world_view_occlusion_system`]): during gameplay with no visible
/// `bevy_egui` overlays, routes [`IsDefaultUiCamera`] to a camera that already draws to the
/// window and suspends [`UiOverlayCamera`], avoiding a second full-screen render target clear,
/// `Core2d` pass, and premultiplied-alpha compositing blit every frame:
///
/// - Scaled 3D (`r_scale != 1.0`, any preset): the plain SDR
///   [`WorldUpscaleCamera`](super::render_scale::WorldUpscaleCamera), so `bevy_ui` stays at
///   native HiDPI resolution over the upscaled world image. This matters most exactly where
///   `r_scale` is lowered: on fill-rate-bound GPUs the native-resolution composite otherwise
///   costs more than the scaled 3D pass saves.
/// - Native-resolution pure Classic SDR: the active primary [`Camera3d`].
///
/// The moment an egui overlay opens (console, Esc menu, scoreboard, limbo, settings, map explorer),
/// a non-gameplay screen or cinematic starts, or (at native resolution) the preset leaves pure SDR
/// (`Hdr`, `Msaa`, `Tonemapping`, `Fxaa`, or `Bloom`), [`IsDefaultUiCamera`] and
/// [`UiOverlayCamera`] are restored.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_classic_sdr_ui_camera_system(
    mut commands: Commands,
    render_settings: Option<Res<super::presets::RenderSettings>>,
    render_scale: Option<Res<super::render_scale::WorldRenderScaleState>>,
    egui_gate: crate::ui::EguiOverlayGateParams,
    mut occlusion: ResMut<WorldViewOcclusion>,
    primary_cameras: Query<
        (Entity, &Camera),
        (
            With<Camera3d>,
            Without<super::sky::SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
            Without<UiOverlayCamera>,
        ),
    >,
    upscale_cameras: Query<
        (Entity, &Camera),
        (
            With<super::render_scale::WorldUpscaleCamera>,
            Without<UiOverlayCamera>,
        ),
    >,
    mut ui_cameras: Query<(Entity, &mut Camera), With<UiOverlayCamera>>,
) {
    let classic_sdr = render_settings.as_deref().is_some_and(|rs| {
        if rs.preset != super::presets::VisualPreset::Classic {
            return false;
        }
        let p = rs.profile();
        !p.hdr_enabled
            && p.msaa == Msaa::Off
            && p.tonemapping == Tonemapping::None
            && !p.fxaa_enabled
            && p.bloom_intensity.is_none()
    });
    // When `r_scale != 1.0`, the primary 3D camera renders into a scaled off-screen image, so
    // the UI must be hosted by a camera on the primary window to stay at native HiDPI: the
    // upscale blit camera (once spawned and active), never the scaled 3D camera.
    let render_scaled = render_scale
        .as_deref()
        .is_some_and(super::render_scale::WorldRenderScaleState::is_active);
    let host_camera = if render_scaled {
        upscale_cameras
            .iter()
            .find_map(|(entity, cam)| cam.is_active.then_some(entity))
    } else if classic_sdr {
        primary_cameras
            .iter()
            .find_map(|(entity, cam)| cam.is_active.then_some(entity))
    } else {
        None
    };
    let blocked = occlusion.is_occluded() || crate::ui::any_egui_overlay_visible(egui_gate);
    let fast_path_camera = if blocked { None } else { host_camera };

    if let Some(target_cam) = fast_path_camera {
        if occlusion.ui_fast_path_camera == Some(target_cam) {
            return;
        }
        // Moving between hosts (scaled <-> native Classic) finds `UiOverlayCamera` already
        // suspended: keep its remembered pre-fast-path state so leaving the fast path later
        // still reactivates it.
        let mut was_active = false;
        if let Some(prev) = occlusion.ui_fast_path_camera.take() {
            commands.entity(prev).try_remove::<IsDefaultUiCamera>();
            was_active = occlusion.ui_camera_was_active;
        }
        let mut any_ui = false;
        for (ui_ent, mut ui_cam) in &mut ui_cameras {
            any_ui = true;
            was_active |= ui_cam.is_active;
            if ui_cam.is_active {
                ui_cam.is_active = false;
            }
            commands.entity(ui_ent).try_remove::<IsDefaultUiCamera>();
        }
        if any_ui {
            commands.entity(target_cam).insert(IsDefaultUiCamera);
            occlusion.ui_fast_path_camera = Some(target_cam);
            occlusion.ui_camera_was_active = was_active;
        } else {
            occlusion.ui_camera_was_active = false;
        }
    } else if let Some(prev) = occlusion.ui_fast_path_camera.take() {
        commands.entity(prev).try_remove::<IsDefaultUiCamera>();
        let restore_active = occlusion.ui_camera_was_active;
        occlusion.ui_camera_was_active = false;
        for (ui_ent, mut ui_cam) in &mut ui_cameras {
            commands.entity(ui_ent).insert(IsDefaultUiCamera);
            if restore_active && !ui_cam.is_active {
                ui_cam.is_active = true;
            }
        }
    }
}

/// Registers [`WorldViewOcclusion`] and the occlusion / unload systems.
pub struct WorldOcclusionPlugin;

impl Plugin for WorldOcclusionPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<WorldViewOcclusion>().add_systems(
            PostUpdate,
            (
                unload_world_on_menu_return_system,
                update_world_view_occlusion_system,
                sync_classic_sdr_ui_camera_system,
            )
                .chain()
                .before(TransformSystems::Propagate),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::sky::SkyPortalCamera;
    use crate::ui::UiOverlays;
    use crate::ui::menu_backdrop::ForceCinematicPlaying;
    use crate::vfx::{SmokeKind, WeatherKind};

    struct Cams {
        main: Entity,
        portal: Entity,
        ui: Entity,
    }

    fn app_with_cameras() -> (App, Cams) {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<CinematicPlayerState>()
            .init_resource::<UiOverlays>()
            .add_plugins(WorldOcclusionPlugin);
        let main = app.world_mut().spawn(Camera3d::default()).id();
        let portal = app
            .world_mut()
            .spawn((Camera3d::default(), SkyPortalCamera))
            .id();
        let ui = {
            let mut commands = app.world_mut().commands();
            spawn_ui_camera(&mut commands)
        };
        app.world_mut().flush();
        (app, Cams { main, portal, ui })
    }

    fn active(app: &App, entity: Entity) -> bool {
        app.world().get::<Camera>(entity).unwrap().is_active
    }

    fn set_screen(app: &mut App, screen: UiScreen) {
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(screen);
        app.update();
    }

    #[test]
    fn occlusion_predicate_covers_menus_and_cinematics_only() {
        assert!(world_view_occluded(Some(UiScreen::MainMenu), false));
        assert!(world_view_occluded(Some(UiScreen::ServerBrowser), false));
        assert!(world_view_occluded(
            Some(UiScreen::FirstLaunchWizard),
            false
        ));
        assert!(world_view_occluded(Some(UiScreen::Connecting), false));
        assert!(!world_view_occluded(Some(UiScreen::InGame), false));
        assert!(world_view_occluded(Some(UiScreen::InGame), true));
        assert!(!world_view_occluded(None, false));
    }

    #[test]
    fn opaque_menu_deactivates_world_cameras_and_closing_restores_them() {
        let (mut app, cams) = app_with_cameras();
        // Default screen is the Main Menu.
        app.update();
        assert!(app.world().resource::<WorldViewOcclusion>().is_occluded());
        assert!(
            !active(&app, cams.main),
            "main 3D camera idles behind the menu"
        );
        assert!(
            !active(&app, cams.portal),
            "sky portal camera idles behind the menu"
        );
        assert!(
            active(&app, cams.ui),
            "the UI camera keeps drawing the menu"
        );

        set_screen(&mut app, UiScreen::ServerBrowser);
        assert!(!active(&app, cams.main));
        assert!(!active(&app, cams.portal));

        set_screen(&mut app, UiScreen::InGame);
        assert!(!app.world().resource::<WorldViewOcclusion>().is_occluded());
        assert!(
            active(&app, cams.main),
            "entering the game restores the world camera"
        );
        assert!(active(&app, cams.portal));
        assert!(active(&app, cams.ui));
    }

    #[test]
    fn in_game_overlays_keep_the_world_rendering() {
        let (mut app, cams) = app_with_cameras();
        set_screen(&mut app, UiScreen::InGame);
        {
            let mut overlays = app.world_mut().resource_mut::<UiOverlays>();
            overlays.show_console = true;
            overlays.show_scoreboard = true;
            overlays.show_limbo = true;
        }
        app.update();
        assert!(!app.world().resource::<WorldViewOcclusion>().is_occluded());
        assert!(active(&app, cams.main));
        assert!(active(&app, cams.portal));
    }

    #[test]
    fn cinematic_deactivates_world_cameras_until_it_ends() {
        let (mut app, cams) = app_with_cameras();
        set_screen(&mut app, UiScreen::InGame);
        assert!(active(&app, cams.main));

        app.insert_resource(ForceCinematicPlaying);
        app.update();
        assert!(app.world().resource::<WorldViewOcclusion>().is_occluded());
        assert!(!active(&app, cams.main));
        assert!(!active(&app, cams.portal));
        assert!(active(&app, cams.ui));

        app.world_mut().remove_resource::<ForceCinematicPlaying>();
        app.update();
        assert!(active(&app, cams.main));
        assert!(active(&app, cams.portal));
    }

    #[test]
    fn restore_only_touches_cameras_it_suspended() {
        let (mut app, cams) = app_with_cameras();
        set_screen(&mut app, UiScreen::InGame);
        // An idle (culled) portal camera must stay idle after the menu closes.
        app.world_mut()
            .get_mut::<Camera>(cams.portal)
            .unwrap()
            .is_active = false;
        set_screen(&mut app, UiScreen::MainMenu);
        // A camera spawned behind the menu is switched off too, and one despawned meanwhile
        // must not break the restore.
        let late = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(!active(&app, late));
        app.world_mut().despawn(cams.main);
        // Another system re-enabling a world camera while occluded is overridden.
        app.world_mut().get_mut::<Camera>(late).unwrap().is_active = true;
        app.update();
        assert!(!active(&app, late));

        set_screen(&mut app, UiScreen::InGame);
        assert!(active(&app, late));
        assert!(
            !active(&app, cams.portal),
            "pre-existing idle state is preserved"
        );
    }

    fn app_with_world() -> App {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<CinematicPlayerState>()
            .init_resource::<ClientGameSession>()
            .init_resource::<OfflinePlayer>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<SkyRenderState>()
            .init_resource::<SkyPortalState>()
            .init_resource::<SkyCeilingMap>()
            .insert_resource(WeatherConfig {
                kind: WeatherKind::Rain,
                ..default()
            })
            .add_plugins(WorldOcclusionPlugin);
        set_screen(&mut app, UiScreen::InGame);
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("radar".to_owned());
        app.world_mut().spawn(MapEntity);
        app.world_mut().spawn(MapEntity);
        app.world_mut().spawn(WeatherEmitter {
            kind: WeatherKind::Rain,
        });
        app.world_mut().spawn(ActiveSmokePlume {
            kind: SmokeKind::CovertSmoke,
            center: Vec3::ZERO,
            occlusion_radius: 160.0,
            core_opacity: 0.9,
            elapsed_sec: 1.0,
            duration_sec: 15.0,
        });
        let portal = app
            .world_mut()
            .spawn((Camera3d::default(), SkyPortalCamera))
            .id();
        app.world_mut()
            .resource_mut::<SkyRenderState>()
            .portal_camera = Some(portal);
        app.update();
        app
    }

    fn map_name(app: &App) -> Option<String> {
        app.world().resource::<LoadedMapAssets>().map_name.clone()
    }

    fn count<T: Component>(app: &mut App) -> usize {
        let mut q = app.world_mut().query_filtered::<(), With<T>>();
        q.iter(app.world()).count()
    }

    #[test]
    fn disconnect_to_main_menu_unloads_world_and_vfx() {
        let mut app = app_with_world();
        assert_eq!(
            count::<MapEntity>(&mut app),
            2,
            "in-game world stays loaded"
        );

        set_screen(&mut app, UiScreen::MainMenu);
        assert_eq!(count::<MapEntity>(&mut app), 0);
        assert_eq!(count::<WeatherEmitter>(&mut app), 0);
        assert_eq!(count::<ActiveSmokePlume>(&mut app), 0);
        assert_eq!(count::<SkyPortalCamera>(&mut app), 0);
        assert!(map_name(&app).is_none());
        assert!(
            app.world()
                .resource::<SkyRenderState>()
                .portal_camera
                .is_none()
        );
        assert_eq!(
            app.world().resource::<WeatherConfig>().kind,
            WeatherKind::None
        );
    }

    #[test]
    fn live_offline_session_keeps_world_behind_the_menu() {
        let mut app = app_with_world();
        app.world_mut()
            .resource_mut::<OfflinePlayer>()
            .start("radar", false, None);
        set_screen(&mut app, UiScreen::MainMenu);
        assert_eq!(count::<MapEntity>(&mut app), 2);
        assert_eq!(map_name(&app).as_deref(), Some("radar"));

        // Ending the session while already on the menu unloads it.
        app.world_mut().resource_mut::<OfflinePlayer>().stop();
        app.update();
        assert_eq!(count::<MapEntity>(&mut app), 0);
        assert!(map_name(&app).is_none());
    }

    #[test]
    fn ui_overlay_camera_disables_indirect_drawing() {
        let mut app = App::new();
        app.add_systems(Startup, |mut commands: Commands| {
            spawn_ui_camera(&mut commands);
        });
        app.update();
        let mut q = app
            .world_mut()
            .query_filtered::<Has<bevy::render::view::NoIndirectDrawing>, With<UiOverlayCamera>>();
        let no_indirect = q.single(app.world()).expect("UI overlay camera");
        assert!(
            no_indirect,
            "UiOverlayCamera must carry NoIndirectDrawing so Bevy's mesh extraction stays off indirect GPU binning"
        );
    }

    #[test]
    fn pipeline_warmup_keeps_primary_camera_active_behind_connecting_screen() {
        let (mut app, cams) = app_with_cameras();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<PipelineWarmupState>();

        // On MainMenu with no warmup pending, both cameras idle.
        app.update();
        assert!(app.world().resource::<WorldViewOcclusion>().is_occluded());
        assert!(!active(&app, cams.main));
        assert!(!active(&app, cams.portal));

        // Transition to Connecting with Phase-2 map warmup pending: primary Camera3d wakes up
        // beneath the opaque UI overlay while SkyPortalCamera stays suspended (#348).
        app.world_mut()
            .resource_mut::<PipelineWarmupState>()
            .set_map_proxies_active_for_test(true);
        set_screen(&mut app, UiScreen::Connecting);
        assert!(app.world().resource::<WorldViewOcclusion>().is_occluded());
        assert!(
            active(&app, cams.main),
            "primary 3D camera must stay active during pipeline warmup"
        );
        assert!(
            !active(&app, cams.portal),
            "sky portal camera remains occluded behind the loading screen"
        );

        // Once warmup ends while still on an occluded screen, primary camera suspends again.
        app.world_mut()
            .resource_mut::<PipelineWarmupState>()
            .set_map_proxies_active_for_test(false);
        app.update();
        assert!(!active(&app, cams.main));
        assert!(!active(&app, cams.portal));

        // Front-end startup warmup wakes only the primary camera behind MainMenu, then suspends it.
        set_screen(&mut app, UiScreen::MainMenu);
        app.world_mut()
            .resource_mut::<PipelineWarmupState>()
            .set_startup_active_for_test(true);
        app.update();
        assert!(active(&app, cams.main));
        assert!(!active(&app, cams.portal));

        // First-launch setup wizard never wakes the 3D camera for warmup.
        set_screen(&mut app, UiScreen::FirstLaunchWizard);
        assert!(!active(&app, cams.main));
        assert!(!active(&app, cams.portal));

        set_screen(&mut app, UiScreen::MainMenu);
        app.world_mut()
            .resource_mut::<PipelineWarmupState>()
            .set_startup_active_for_test(false);
        app.update();
        assert!(!active(&app, cams.main));
    }

    #[test]
    fn classic_sdr_gameplay_routes_ui_to_primary_camera_and_restores_on_overlay_or_preset() {
        use crate::render::presets::{RenderSettings, VisualPreset};

        let (mut app, cams) = app_with_cameras();
        app.insert_resource(RenderSettings::with_preset(VisualPreset::Classic));
        // Live match frame so offline map explorer egui overlay does not trigger.
        let live = crate::bridge::net_loop::LiveFrame {
            active: true,
            ..Default::default()
        };
        app.insert_resource(live);

        // On MainMenu, UiOverlayCamera owns IsDefaultUiCamera and stays active.
        app.update();
        assert!(
            !app.world()
                .resource::<WorldViewOcclusion>()
                .is_ui_fast_path()
        );
        assert!(active(&app, cams.ui));
        assert!(app.world().get::<IsDefaultUiCamera>(cams.ui).is_some());
        assert!(app.world().get::<IsDefaultUiCamera>(cams.main).is_none());

        // Enter Classic SDR gameplay with no egui overlay: primary Camera3d hosts IsDefaultUiCamera
        // and UiOverlayCamera is suspended to eliminate the second full-screen pass.
        set_screen(&mut app, UiScreen::InGame);
        assert!(
            app.world()
                .resource::<WorldViewOcclusion>()
                .is_ui_fast_path()
        );
        assert!(active(&app, cams.main));
        assert!(!active(&app, cams.ui));
        assert!(app.world().get::<IsDefaultUiCamera>(cams.main).is_some());
        assert!(app.world().get::<IsDefaultUiCamera>(cams.ui).is_none());

        // Opening an egui overlay (console) immediately restores UiOverlayCamera.
        app.world_mut().resource_mut::<UiOverlays>().show_console = true;
        app.update();
        assert!(
            !app.world()
                .resource::<WorldViewOcclusion>()
                .is_ui_fast_path()
        );
        assert!(active(&app, cams.ui));
        assert!(app.world().get::<IsDefaultUiCamera>(cams.ui).is_some());
        assert!(app.world().get::<IsDefaultUiCamera>(cams.main).is_none());

        // Closing the console re-enters the fast path.
        app.world_mut().resource_mut::<UiOverlays>().show_console = false;
        app.update();
        assert!(
            app.world()
                .resource::<WorldViewOcclusion>()
                .is_ui_fast_path()
        );
        assert!(!active(&app, cams.ui));

        // Switching to ET Gold (HDR) restores UiOverlayCamera so HUD stays un-tonemapped.
        app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::EtGold;
        app.update();
        assert!(
            !app.world()
                .resource::<WorldViewOcclusion>()
                .is_ui_fast_path()
        );
        assert!(active(&app, cams.ui));
        assert!(app.world().get::<IsDefaultUiCamera>(cams.ui).is_some());
    }
}
