//! Full-screen ET:Legacy / W:ET main-menu & server-browser backdrop (`ui/global.menu`
//! `background_1`, `ui/main.menu`, `scripts/ui_assets.shader` `ui/assets/et_clouds`) built from
//! the user's VFS art (Issues #46, #113, #119).
//!
//! Layers (back to front): warm parchment base (`.70 .63 .49`), live 5-stage animated
//! `ui/assets/et_clouds` composite drawn on the GPU by [`EtCloudsMaterial`] from the shared
//! [`UiVfsImages`] textures (dual scrolling `textures/skies_sd/wurzburg_clouds`, two
//! flashing `textures/skies_sd/ydnar_lightning` storm-lightning stages with triangle/noise waves,
//! and pulsing `ui/assets/background_mask` vignette via `tcMod stretch sin`), subtle top/bottom
//! `ui/assets/blackgrad` bands, centred `ui/assets/et_logo_huge`
//! emblem (full opacity on the Main Menu, 25% darkened watermark behind the
//! Server Browser), bottom-corner company logos (`logo_sd`, `logo_atvi`, `logo_id` at 25% alpha
//! on the Main Menu), and the smooth `fadebox_black` fade-in matching `main_opener`. When none of
//! these images are in the VFS the backdrop stays hidden and the procedural look is unchanged.

use bevy::asset::uuid_handle;
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;
use bevy::ui_render::prelude::{MaterialNode, UiMaterial, UiMaterialPlugin};
use bevy::window::PrimaryWindow;
use etgold_shader::{WaveForm, WaveFunc};

use crate::render::MapVfsResource;
use crate::roq::CinematicPlayerState;
use crate::ui::state::UiScreen;
use crate::ui::vfs_assets::{
    UiVfsImages, VfsImageSlot, load_et_clouds_image, preferred_clouds_path, preferred_huge_logo,
    vfs_image_bundle,
};
use crate::ui::virtual_screen::{HAnchor, ScreenRect, VAnchor, VRect, VirtualScreen};

/// Stock storm-cloud backdrop image (`ui/assets/et_clouds` stages 0 & 1).
pub const WURZBURG_CLOUDS: &str = "textures/skies_sd/wurzburg_clouds";
/// Fallback clouds texture.
pub const CLOUDS: &str = "ui/assets/clouds";
/// Storm-lightning flash texture (`ui/assets/et_clouds` stages 2 & 3).
pub const YDNAR_LIGHTNING: &str = "textures/skies_sd/ydnar_lightning";
/// Full-frame parchment vignette mask (`ui/assets/et_clouds` final stage).
pub const BACKGROUND_MASK: &str = "ui/assets/background_mask";
/// Vertical black gradient framing band.
pub const BLACKGRAD: &str = "ui/assets/blackgrad";
/// Large Wolfenstein: Enemy Territory emblem (stock W:ET).
pub const LOGO: &str = "ui/assets/et_logo_huge";
/// Bottom-left Splash Damage emblem (`ui/main.menu` `sd_logo`).
pub const LOGO_SD: &str = "ui/assets/logo_sd";
/// Bottom-right Activision emblem (`ui/main.menu` `atvi_logo`).
pub const LOGO_ATVI: &str = "ui/assets/logo_atvi";
/// Bottom-right id Software emblem (`ui/main.menu` `id_logo`).
pub const LOGO_ID: &str = "ui/assets/logo_id";

/// ET:Legacy `background_1` base parchment tan (`backcolor .70 .63 .49 1`).
pub const BACKDROP_TAN: Color = Color::srgb(0.70, 0.63, 0.49);
/// Subtle clouds tint over the parchment base (static fallback path).
const CLOUDS_TINT: Color = Color::srgba(0.88, 0.84, 0.76, 0.85);
/// Subtle top/bottom gradient alpha.
const BAND_TINT: Color = Color::srgba(1.0, 1.0, 1.0, 0.45);
/// Darkened watermark alpha behind secondary front-end screens and center modals.
const WATERMARK_ALPHA: f32 = 0.14;

/// Duration of the `main_opener` `fadebox_black` fade-in transition in seconds.
pub const MAIN_OPENER_FADE_SECS: f32 = 0.75;

/// Centred logo rectangle in 640x480 virtual units (`ui/global.menu` `W/2-100, 140, 200, 200`).
pub const LOGO_RECT: VRect = VRect::new(220.0, 140.0, 200.0, 200.0);
/// Bottom-left Splash Damage logo (`ui/main.menu`: sits cleanly above the bottom version string).
pub const LOGO_SD_RECT: VRect = VRect::new(16.0, 398.0, 54.0, 54.0);
/// Bottom-right Activision logo (`ui/main.menu`: left of `id_logo`).
pub const LOGO_ATVI_RECT: VRect = VRect::new(464.0, 437.0, 108.0, 27.0);
/// Bottom-right id Software logo (`ui/main.menu`: `W-64, 416, 48, 48`).
pub const LOGO_ID_RECT: VRect = VRect::new(576.0, 416.0, 48.0, 48.0);
/// Height of the top / bottom gradient bands in virtual units.
pub const BAND_HEIGHT: f32 = 44.0;

/// Optional trigger resource set by [`crate::roq`] when a full-screen cinematic finishes or is
/// skipped so the Main Menu performs a smooth `fadebox_black` fade-in.
#[derive(Resource, Debug, Default)]
pub struct MenuFadeTrigger {
    /// When `true`, restart the `fadebox_black` fade-in on the next menu backdrop update.
    pub pending: bool,
}

/// Root of the menu backdrop hierarchy.
#[derive(Component)]
pub struct MenuBackdropRoot;

/// Full-screen `fadebox_black` fade-in overlay (`ui/main.menu` `main_opener`).
#[derive(Component)]
pub struct MenuFadeBox;

/// Backdrop layer placement rule.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackdropLayer {
    /// Cover-fit centred storm clouds (aspect = image w/h); hidden while the GPU
    /// [`EtCloudsMaterial`] draws the animated 5-stage `et_clouds`.
    Cover,
    /// Full-viewport vignette mask (`ui/assets/background_mask`).
    FullViewportMask,
    /// Full-width band at the top.
    TopBand,
    /// Full-width band at the bottom (flipped gradient).
    BottomBand,
    /// Centred large logo (`et_logo_huge`).
    Logo,
    /// Bottom-left Splash Damage watermark (Main Menu only).
    LogoSd,
    /// Bottom-right Activision watermark (Main Menu only).
    LogoAtvi,
    /// Bottom-right id Software watermark (Main Menu only).
    LogoId,
}

/// Fits an image with `aspect` (`w / h`) inside `bounds` without distortion, aligned to `(h, v)`.
#[must_use]
fn fit_vrect_aspect(bounds: VRect, aspect: f32, h: HAnchor, v: VAnchor) -> VRect {
    let box_aspect = bounds.w / bounds.h.max(1e-4);
    let (w, h_dim) = if aspect >= box_aspect {
        (bounds.w, bounds.w / aspect)
    } else {
        (bounds.h * aspect, bounds.h)
    };
    let x = match h {
        HAnchor::Left => bounds.x,
        HAnchor::Center => bounds.x + (bounds.w - w) * 0.5,
        HAnchor::Right => bounds.x + (bounds.w - w),
    };
    let y = match v {
        VAnchor::Top => bounds.y,
        VAnchor::Middle => bounds.y + (bounds.h - h_dim) * 0.5,
        VAnchor::Bottom => bounds.y + (bounds.h - h_dim),
    };
    VRect::new(x, y, w, h_dim)
}

/// Computes a backdrop layer rectangle (screen units) for an image of `aspect` (w/h).
#[must_use]
pub fn backdrop_layer_rect(layer: BackdropLayer, vs: &VirtualScreen, aspect: f32) -> ScreenRect {
    let aspect = if aspect.is_finite() && aspect > 0.0 {
        aspect
    } else {
        1.0
    };
    // Backdrop is not affected by `cg_hudScale`.
    let base = VirtualScreen::new(vs.width, vs.height, 1.0);
    match layer {
        BackdropLayer::Cover => base.cover_rect(aspect),
        BackdropLayer::FullViewportMask => ScreenRect {
            x: 0.0,
            y: 0.0,
            w: base.width,
            h: base.height,
        },
        BackdropLayer::TopBand => ScreenRect {
            x: 0.0,
            y: 0.0,
            w: base.width,
            h: base.px(BAND_HEIGHT),
        },
        BackdropLayer::BottomBand => {
            let h = base.px(BAND_HEIGHT);
            ScreenRect {
                x: 0.0,
                y: base.height - h,
                w: base.width,
                h,
            }
        }
        BackdropLayer::Logo => {
            // Preserve the loaded logo's natural aspect ratio (2:1 stock `et_logo_huge` ->
            // 400x200 virtual units; 1:1 square -> 200x200 virtual units), centered.
            const MAX_LOGO_VIRTUAL_WIDTH: f32 = 600.0;
            let (w, h) = if LOGO_RECT.h * aspect <= MAX_LOGO_VIRTUAL_WIDTH {
                (LOGO_RECT.h * aspect, LOGO_RECT.h)
            } else {
                (MAX_LOGO_VIRTUAL_WIDTH, MAX_LOGO_VIRTUAL_WIDTH / aspect)
            };
            let cx = LOGO_RECT.x + LOGO_RECT.w * 0.5;
            let cy = LOGO_RECT.y + LOGO_RECT.h * 0.5;
            let rect = VRect::new(cx - w * 0.5, cy - h * 0.5, w, h);
            base.to_screen(rect, HAnchor::Center, VAnchor::Middle)
        }
        BackdropLayer::LogoSd => {
            let rect = fit_vrect_aspect(LOGO_SD_RECT, aspect, HAnchor::Left, VAnchor::Bottom);
            base.to_screen(rect, HAnchor::Left, VAnchor::Bottom)
        }
        BackdropLayer::LogoAtvi => {
            let rect = fit_vrect_aspect(LOGO_ATVI_RECT, aspect, HAnchor::Right, VAnchor::Bottom);
            base.to_screen(rect, HAnchor::Right, VAnchor::Bottom)
        }
        BackdropLayer::LogoId => {
            let rect = fit_vrect_aspect(LOGO_ID_RECT, aspect, HAnchor::Right, VAnchor::Bottom);
            base.to_screen(rect, HAnchor::Right, VAnchor::Bottom)
        }
    }
}

/// Waveforms matching `scripts/ui_assets.shader :: ui/assets/et_clouds`.
const LIGHTNING_1_RGB_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Triangle,
    base: -8.0,
    amplitude: 9.0,
    phase: 0.63,
    freq: 0.137,
};
const LIGHTNING_1_ALPHA_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Noise,
    base: -3.0,
    amplitude: 4.0,
    phase: 0.0,
    freq: 2.37,
};
const LIGHTNING_2_RGB_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Triangle,
    base: -8.0,
    amplitude: 9.0,
    phase: 0.91,
    freq: 0.15,
};
const LIGHTNING_2_ALPHA_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Noise,
    base: -3.0,
    amplitude: 4.0,
    phase: 0.0,
    freq: 2.57,
};
const MASK_STRETCH_WAVE: WaveForm = WaveForm {
    func: WaveFunc::Sin,
    base: 1.1,
    amplitude: 0.1,
    phase: 0.0,
    freq: 0.0125,
};

/// Stable handle of the embedded `et_clouds.wgsl` UI material shader.
pub const ET_CLOUDS_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000002101");
/// Embedded `ui/assets/et_clouds` fragment shader source (WGSL).
pub const ET_CLOUDS_SHADER_SOURCE: &str = include_str!("../../assets/shaders/et_clouds.wgsl");

/// `et_clouds` flag: storm-cloud stages 1 & 2 are bound.
pub const ET_CLOUDS_FLAG_CLOUDS: u32 = 1 << 0;
/// `et_clouds` flag: lightning stages 3 & 4 are bound.
pub const ET_CLOUDS_FLAG_LIGHTNING: u32 = 1 << 1;
/// `et_clouds` flag: the `background_mask` vignette stage is bound.
pub const ET_CLOUDS_FLAG_MASK: u32 = 1 << 2;

/// Returns the `(lightning1_weight, lightning2_weight, mask_inv_scale)` modulation factors of
/// `ui/assets/et_clouds` at `time_sec` (`rgbGen wave` x `alphaGen wave`, `tcMod stretch`).
#[must_use]
pub fn et_clouds_stage_waves(time_sec: f32) -> (f32, f32, f32) {
    let l1 = LIGHTNING_1_RGB_WAVE.evaluate(time_sec).clamp(0.0, 1.0)
        * LIGHTNING_1_ALPHA_WAVE.evaluate(time_sec).clamp(0.0, 1.0);
    let l2 = LIGHTNING_2_RGB_WAVE.evaluate(time_sec).clamp(0.0, 1.0)
        * LIGHTNING_2_ALPHA_WAVE.evaluate(time_sec).clamp(0.0, 1.0);
    let stretch = MASK_STRETCH_WAVE.evaluate(time_sec);
    let inv_scale = if stretch.is_finite() && stretch.abs() > 1e-4 {
        1.0 / stretch
    } else {
        1.0
    };
    (l1, l2, inv_scale)
}

/// GPU parameters of [`EtCloudsMaterial`] (mirrors `EtCloudsParams` in `et_clouds.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct EtCloudsUniform {
    /// `xy` = stage 1 scroll, `zw` = stage 2 scroll (`tcMod scroll`, wrapped to `[0, 1)`).
    pub clouds_scroll: Vec4,
    /// `xy` = stage 3 scroll, `zw` = stage 4 scroll (`tcMod scroll`, wrapped to `[0, 1)`).
    pub lightning_scroll: Vec4,
    /// `x` / `y` = lightning stage weights, `z` = mask inverse stretch, `w` = time in seconds.
    pub waves: Vec4,
    /// `x` = `ET_CLOUDS_FLAG_*`.
    pub flags: UVec4,
}

impl EtCloudsUniform {
    /// Evaluates every time-dependent `et_clouds` term at `time_sec` (scrolls are wrapped on the
    /// CPU so the shader keeps full `f32` precision however long the menu stays open).
    #[must_use]
    pub fn at(time_sec: f32, flags: u32) -> Self {
        let (l1, l2, mask_inv_scale) = et_clouds_stage_waves(time_sec);
        let scroll = |speed: f32| (speed * time_sec).rem_euclid(1.0);
        Self {
            clouds_scroll: Vec4::new(scroll(0.0025), scroll(-0.002), scroll(0.055), scroll(-0.04)),
            lightning_scroll: Vec4::new(
                scroll(0.0025),
                scroll(-0.002),
                scroll(0.0025),
                scroll(0.002),
            ),
            waves: Vec4::new(l1, l2, mask_inv_scale, time_sec),
            flags: UVec4::new(flags, 0, 0, 0),
        }
    }
}

/// `bevy_ui` material drawing the live 5-stage `ui/assets/et_clouds` backdrop on the GPU from the
/// already-uploaded [`UiVfsImages`] textures (no CPU compositing, no per-frame texture upload).
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct EtCloudsMaterial {
    /// Time-dependent stage parameters.
    #[uniform(0)]
    pub params: EtCloudsUniform,
    /// `textures/skies_sd/wurzburg_clouds` (or `ui/assets/clouds`).
    #[texture(1)]
    #[sampler(2)]
    pub clouds: Option<Handle<Image>>,
    /// `textures/skies_sd/ydnar_lightning`.
    #[texture(3)]
    #[sampler(4)]
    pub lightning: Option<Handle<Image>>,
    /// `ui/assets/background_mask`.
    #[texture(5)]
    #[sampler(6)]
    pub mask: Option<Handle<Image>>,
}

impl UiMaterial for EtCloudsMaterial {
    fn fragment_shader() -> ShaderRef {
        ET_CLOUDS_SHADER_HANDLE.into()
    }
}

/// Registers the GPU `et_clouds` backdrop material and its embedded shader.
pub struct MenuBackdropPlugin;

impl Plugin for MenuBackdropPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wgsl(
                ET_CLOUDS_SHADER_SOURCE,
                "embedded://etgold_client/et_clouds.wgsl",
            );
            let _ = shaders.insert(&ET_CLOUDS_SHADER_HANDLE, shader);
        }
        // `UiMaterialPlugin` needs the asset server; headless apps without one keep the static
        // cover-image fallback.
        if app.world().contains_resource::<AssetServer>()
            && !app.is_plugin_added::<UiMaterialPlugin<EtCloudsMaterial>>()
        {
            app.add_plugins(UiMaterialPlugin::<EtCloudsMaterial>::default());
        }
    }
}

/// Full-viewport [`EtCloudsMaterial`] node (shown instead of the static `Cover` image while
/// the animated backdrop is available).
#[derive(Component)]
pub struct EtCloudsLayer;

/// `et_clouds` source textures resolved from [`UiVfsImages`].
#[derive(Debug, Clone, Default, PartialEq)]
struct EtCloudsSources {
    clouds: Option<Handle<Image>>,
    lightning: Option<Handle<Image>>,
    mask: Option<Handle<Image>>,
}

impl EtCloudsSources {
    fn from_ui_images(ui_images: &UiVfsImages) -> Self {
        let handle = |path: &str| ui_images.get(path).map(|i| i.handle.clone());
        Self {
            clouds: handle(preferred_clouds_path(ui_images)),
            lightning: handle(YDNAR_LIGHTNING),
            mask: handle(BACKGROUND_MASK),
        }
    }

    const fn any(&self) -> bool {
        self.clouds.is_some() || self.lightning.is_some() || self.mask.is_some()
    }

    const fn flags(&self) -> u32 {
        let mut flags = 0;
        if self.clouds.is_some() {
            flags |= ET_CLOUDS_FLAG_CLOUDS;
        }
        if self.lightning.is_some() {
            flags |= ET_CLOUDS_FLAG_LIGHTNING;
        }
        if self.mask.is_some() {
            flags |= ET_CLOUDS_FLAG_MASK;
        }
        flags
    }
}

/// Test hook forcing the "cinematic playing" branch (a live RoQ cannot be faked headlessly).
#[cfg(test)]
#[derive(Resource, Default)]
pub struct ForceCinematicPlaying;

/// GPU material storage, lazy `ydnar_lightning` loading and the RoQ cinematic gate.
#[derive(SystemParam)]
pub struct EtCloudsGpu<'w> {
    materials: Option<ResMut<'w, Assets<EtCloudsMaterial>>>,
    images: ResMut<'w, Assets<Image>>,
    vfs: Option<Res<'w, MapVfsResource>>,
    cinematic: Option<Res<'w, CinematicPlayerState>>,
    #[cfg(test)]
    force_cinematic: Option<Res<'w, ForceCinematicPlaying>>,
}

impl EtCloudsGpu<'_> {
    /// `true` while an opaque full-screen RoQ cinematic covers the menu.
    fn cinematic_playing(&self) -> bool {
        #[cfg(test)]
        if self.force_cinematic.is_some() {
            return true;
        }
        self.cinematic
            .as_deref()
            .is_some_and(CinematicPlayerState::is_playing)
    }

    /// Loads `ydnar_lightning` (not part of the eager UI image list) once per VFS mount into
    /// [`UiVfsImages`] so every consumer shares one decode / GPU texture.
    fn ensure_lightning_loaded(&mut self, ui_images: &mut ResMut<UiVfsImages>) {
        if ui_images.contains(YDNAR_LIGHTNING) || ui_images.is_known_missing(YDNAR_LIGHTNING) {
            return;
        }
        let Some(vfs) = self.vfs.as_ref() else {
            return;
        };
        match load_et_clouds_image(&vfs.vfs, YDNAR_LIGHTNING, true, &mut self.images) {
            Some(image) => ui_images.insert(YDNAR_LIGHTNING, image),
            None => ui_images.mark_missing(YDNAR_LIGHTNING),
        }
    }
}

/// System-local state for the live animated `et_clouds` material and `fadebox_black` fade-in.
#[derive(Default)]
pub struct AnimatedBackdropState {
    material: Option<Handle<EtCloudsMaterial>>,
    sources: EtCloudsSources,
    sources_ready: bool,
    was_visible: bool,
    fade_elapsed: Option<f32>,
}

/// Spawns the (hidden) backdrop hierarchy behind every other UI node.
pub fn spawn_menu_backdrop_system(mut commands: Commands) {
    commands
        .spawn((
            MenuBackdropRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::clip(),
                ..default()
            },
            BackgroundColor(BACKDROP_TAN),
            Visibility::Hidden,
            GlobalZIndex(-10),
        ))
        .with_children(|root| {
            // Live GPU `ui/assets/et_clouds` (takes the `Cover` slot while animated).
            root.spawn((
                EtCloudsLayer,
                MaterialNode::<EtCloudsMaterial>::default(),
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    top: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                Visibility::Hidden,
            ));
            let layers = [
                (BackdropLayer::Cover, WURZBURG_CLOUDS, false, CLOUDS_TINT),
                (
                    BackdropLayer::FullViewportMask,
                    BACKGROUND_MASK,
                    false,
                    Color::WHITE,
                ),
                (BackdropLayer::TopBand, BLACKGRAD, false, BAND_TINT),
                (BackdropLayer::BottomBand, BLACKGRAD, true, BAND_TINT),
                (BackdropLayer::Logo, LOGO, false, Color::WHITE),
                (
                    BackdropLayer::LogoSd,
                    LOGO_SD,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
                (
                    BackdropLayer::LogoAtvi,
                    LOGO_ATVI,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
                (
                    BackdropLayer::LogoId,
                    LOGO_ID,
                    false,
                    Color::srgba(1.0, 1.0, 1.0, WATERMARK_ALPHA),
                ),
            ];
            for (layer, path, flip, color) in layers {
                let (slot, mut image, vis) = vfs_image_bundle(path);
                image.flip_y = flip;
                image.color = color;
                root.spawn((
                    layer,
                    Node {
                        position_type: PositionType::Absolute,
                        ..default()
                    },
                    slot,
                    image,
                    vis,
                ));
            }
            // `fadebox_black` fade-in layer matching `ui/main.menu` `main_opener`.
            root.spawn((
                MenuFadeBox,
                Node {
                    position_type: PositionType::Absolute,
                    left: Val::Px(0.0),
                    top: Val::Px(0.0),
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
                BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.0)),
                Visibility::Hidden,
            ));
        });
}

/// Grouped optional modal resources inspected to dim the centre logo behind front-end dialogs.
#[derive(bevy::ecs::system::SystemParam)]
pub struct BackdropModalState<'w> {
    overlays: Option<Res<'w, crate::ui::UiOverlays>>,
    map_explorer: Option<Res<'w, crate::ui::MapExplorerState>>,
    profile_manager: Option<Res<'w, crate::profile::ProfileManagerState>>,
    credits: Option<Res<'w, crate::ui::credits::CreditsUiState>>,
    demo_ui: Option<Res<'w, crate::demo_play::DemoUiState>>,
    irc: Option<Res<'w, crate::irc::IrcClient>>,
}

impl BackdropModalState<'_> {
    fn any_center_modal_open(&self) -> bool {
        self.overlays.as_deref().is_some_and(|o| o.show_settings)
            || self.map_explorer.as_deref().is_some_and(|m| m.open)
            || self
                .profile_manager
                .as_deref()
                .is_some_and(|p| p.open || p.initial_create.is_some())
            || self
                .credits
                .as_deref()
                .is_some_and(|c| c.show_credits || c.show_changelog)
            || self.demo_ui.as_deref().is_some_and(|d| d.show_browser)
            || self.irc.as_deref().is_some_and(|i| i.show_pane)
    }
}

/// Shows the backdrop on the main menu / server browser when VFS art exists, animates the
/// 5-stage `ui/assets/et_clouds` GPU material, drives the `fadebox_black` fade-in, and lays out
/// all backdrop layers. Everything is suspended (and hidden) while an opaque full-screen RoQ
/// cinematic plays.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_menu_backdrop_system(
    time: Res<Time>,
    screen: Res<State<UiScreen>>,
    mut gpu: EtCloudsGpu<'_>,
    mut ui_images: ResMut<UiVfsImages>,
    ui_scale: Res<UiScale>,
    fade_trigger: Option<ResMut<MenuFadeTrigger>>,
    modals: BackdropModalState<'_>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut roots: Query<(&mut Visibility, &mut BackgroundColor), With<MenuBackdropRoot>>,
    mut layers: Query<
        (
            &BackdropLayer,
            &mut VfsImageSlot,
            &mut ImageNode,
            &mut Visibility,
            &mut Node,
        ),
        (Without<MenuBackdropRoot>, Without<MenuFadeBox>),
    >,
    mut fade_boxes: Query<
        (&mut BackgroundColor, &mut Visibility),
        (
            With<MenuFadeBox>,
            Without<MenuBackdropRoot>,
            Without<BackdropLayer>,
        ),
    >,
    mut clouds_nodes: Query<
        (&mut MaterialNode<EtCloudsMaterial>, &mut Visibility),
        (
            With<EtCloudsLayer>,
            Without<BackdropLayer>,
            Without<MenuBackdropRoot>,
            Without<MenuFadeBox>,
        ),
    >,
    mut anim: Local<AnimatedBackdropState>,
) {
    let on_main = *screen.get() == UiScreen::MainMenu;
    let on_menu = matches!(screen.get(), UiScreen::MainMenu | UiScreen::ServerBrowser);
    if !on_menu {
        for (mut vis, _) in &mut roots {
            vis.set_if_neq(Visibility::Hidden);
        }
        if let Some(mut trigger) = fade_trigger
            && trigger.pending
        {
            trigger.pending = false;
        }
        anim.was_visible = false;
        anim.fade_elapsed = None;
        return;
    }

    // An opaque full-screen RoQ cinematic (`etintro.roq`) covers the menu: skip all backdrop
    // work and hide the tree so the GPU does not draw it either. The fade state is kept so the
    // `MenuFadeTrigger` raised when the cinematic ends still runs the `main_opener` fade-in.
    if gpu.cinematic_playing() {
        for (mut vis, _) in &mut roots {
            vis.set_if_neq(Visibility::Hidden);
        }
        return;
    }

    let animatable = gpu.materials.is_some();
    if animatable {
        gpu.ensure_lightning_loaded(&mut ui_images);
    }
    // Re-resolve the shared VFS textures whenever the UI image set changes (remounts).
    let sources_changed = if !anim.sources_ready || ui_images.is_changed() {
        let sources = EtCloudsSources::from_ui_images(&ui_images);
        anim.sources_ready = true;
        let changed = sources != anim.sources;
        anim.sources = sources;
        changed
    } else {
        false
    };
    let animated_active = animatable && anim.sources.any();

    let has_art = animated_active
        || ui_images.contains(WURZBURG_CLOUDS)
        || ui_images.contains(CLOUDS)
        || ui_images.contains(LOGO);
    let visible = has_art;
    for (mut vis, _) in &mut roots {
        vis.set_if_neq(if visible {
            Visibility::Visible
        } else {
            Visibility::Hidden
        });
    }

    let external_fade = fade_trigger.as_deref().is_some_and(|t| t.pending);
    if external_fade && let Some(mut trigger) = fade_trigger {
        trigger.pending = false;
    }
    if !visible {
        anim.was_visible = false;
        anim.fade_elapsed = None;
        return;
    }

    // Trigger smooth `fadebox_black` fade-in when entering the Main Menu (skipped under `--screenshot`).
    let entering_main = (!anim.was_visible && on_main) || external_fade;
    anim.was_visible = true;
    if entering_main && !crate::ui::wizard::is_screenshot_launch() {
        anim.fade_elapsed = Some(0.0);
    }
    if let Some(elapsed) = &mut anim.fade_elapsed {
        *elapsed += time.delta_secs();
        let alpha = (1.0 - *elapsed / MAIN_OPENER_FADE_SECS).clamp(0.0, 1.0);
        for (mut bg, mut vis) in &mut fade_boxes {
            if alpha <= 0.001 {
                vis.set_if_neq(Visibility::Hidden);
            } else {
                bg.0 = Color::srgba(0.0, 0.0, 0.0, alpha);
                vis.set_if_neq(Visibility::Inherited);
            }
        }
        if alpha <= 0.001 {
            anim.fade_elapsed = None;
        }
    } else {
        for (_, mut vis) in &mut fade_boxes {
            vis.set_if_neq(Visibility::Hidden);
        }
    }

    // Advance the animated 5-stage `et_clouds` material: only a small uniform changes per
    // frame; the stage textures are the shared `UiVfsImages` GPU textures.
    let anim = &mut *anim;
    if animated_active && let Some(materials) = gpu.materials.as_deref_mut() {
        let params = EtCloudsUniform::at(time.elapsed_secs(), anim.sources.flags());
        let mut updated = false;
        if let Some(handle) = &anim.material
            && let Some(mut material) = materials.get_mut(handle)
        {
            material.params = params;
            if sources_changed {
                material.clouds.clone_from(&anim.sources.clouds);
                material.lightning.clone_from(&anim.sources.lightning);
                material.mask.clone_from(&anim.sources.mask);
            }
            updated = true;
        }
        if !updated {
            anim.material = Some(materials.add(EtCloudsMaterial {
                params,
                clouds: anim.sources.clouds.clone(),
                lightning: anim.sources.lightning.clone(),
                mask: anim.sources.mask.clone(),
            }));
        }
    }
    let mut clouds_visible = false;
    for (mut node, mut vis) in &mut clouds_nodes {
        match (&anim.material, animated_active) {
            (Some(handle), true) => {
                if node.0 != *handle {
                    node.0 = handle.clone();
                }
                vis.set_if_neq(Visibility::Inherited);
                clouds_visible = true;
            }
            _ => {
                vis.set_if_neq(Visibility::Hidden);
            }
        }
    }
    // `EtCloudsLayer` outputs an opaque full-screen quad; clear the root fill while it is active
    // to eliminate 100% full-screen overdraw (#373).
    let desired_root_bg = if clouds_visible {
        Color::NONE
    } else {
        BACKDROP_TAN
    };
    for (_, mut bg) in &mut roots {
        if bg.0 != desired_root_bg {
            bg.0 = desired_root_bg;
        }
    }

    let Ok(window) = windows.single() else {
        return;
    };
    let vs = VirtualScreen::new(window.width(), window.height(), 1.0);
    let inv = 1.0 / ui_scale.0.max(0.01);
    let clouds_path = preferred_clouds_path(&ui_images);
    let logo_path = preferred_huge_logo(&ui_images);
    let animated_has_mask = animated_active && anim.sources.mask.is_some();

    for (layer, mut slot, mut img_node, mut vis, mut node) in &mut layers {
        let desired_path = match *layer {
            BackdropLayer::Cover => Some(clouds_path),
            BackdropLayer::Logo => Some(logo_path),
            _ => None,
        };
        if let Some(target) = desired_path
            && slot.path != target
        {
            slot.path = target.to_owned();
            if let Some(loaded) = ui_images.get(target) {
                img_node.image = loaded.handle.clone();
            }
        }

        // The animated `et_clouds` material replaces the static cover image.
        if *layer == BackdropLayer::Cover && animated_active {
            vis.set_if_neq(Visibility::Hidden);
        }

        // Stage 5 of `et_clouds` already draws the pulsing vignette mask; hide the static duplicate.
        if *layer == BackdropLayer::FullViewportMask && animated_has_mask {
            vis.set_if_neq(Visibility::Hidden);
        }

        // Logo is full-strength on the unobstructed Main Menu and a subtle watermark behind the
        // Server Browser or any front-end center modal.
        if *layer == BackdropLayer::Logo {
            let center_modal_open = modals.any_center_modal_open();
            let alpha = if on_main && !center_modal_open {
                1.0
            } else {
                WATERMARK_ALPHA
            };
            let desired_color = Color::srgba(1.0, 1.0, 1.0, alpha);
            if img_node.color != desired_color {
                img_node.color = desired_color;
            }
        }

        // Corner company logos appear only on the Main Menu (`ui/main.menu`).
        if matches!(
            *layer,
            BackdropLayer::LogoSd | BackdropLayer::LogoAtvi | BackdropLayer::LogoId
        ) {
            let show = on_main && ui_images.contains(&slot.path);
            vis.set_if_neq(if show {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }

        let aspect = ui_images
            .get(&slot.path)
            .map_or(1.0, |img| img.size.x as f32 / img.size.y.max(1) as f32);
        let r = backdrop_layer_rect(*layer, &vs, aspect);
        let (left, top, width, height) = (
            Val::Px(r.x * inv),
            Val::Px(r.y * inv),
            Val::Px(r.w * inv),
            Val::Px(r.h * inv),
        );
        if node.left != left || node.top != top || node.width != width || node.height != height {
            node.left = left;
            node.top = top;
            node.width = width;
            node.height = height;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::vfs_assets::UiVfsImage;

    #[test]
    fn clouds_cover_widescreen_without_distortion() {
        let vs = VirtualScreen::new(2560.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::Cover, &vs, 1.0);
        assert!((r.w - r.h).abs() < 1e-3);
        assert!(r.w >= 2560.0 && r.h >= 1080.0);
        assert!((r.x + r.w * 0.5 - 1280.0).abs() < 1e-3);
    }

    #[test]
    fn mask_fills_entire_viewport() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let r = backdrop_layer_rect(BackdropLayer::FullViewportMask, &vs, 1.0);
        assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn logo_is_dead_centered_and_ignores_hud_scale() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 0.5);
        let r = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
        assert!((r.x + r.w * 0.5 - 960.0).abs() < 1e-3);
        assert!((r.y + r.h * 0.5 - 540.0).abs() < 1e-3);
        assert!((r.w - 200.0 * 2.25).abs() < 1e-3);
        let band = backdrop_layer_rect(BackdropLayer::BottomBand, &vs, 2.0);
        assert!((band.y + band.h - 1080.0).abs() < 1e-3);
    }

    #[test]
    fn logo_respects_natural_aspect_ratio_across_4_3_16_9_and_21_9() {
        let viewports = [
            (1024.0, 768.0),  // 4:3
            (1280.0, 720.0),  // 16:9
            (1920.0, 1080.0), // 16:9
            (2560.0, 1080.0), // 21:9
        ];
        for (w, h) in viewports {
            let vs = VirtualScreen::new(w, h, 1.0);
            let scale = (w / 640.0).min(h / 480.0);

            // Stock 2:1 `et_logo_huge.tga` (1024x512) -> 400x200 virtual units, centered.
            let et = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1024.0 / 512.0);
            assert!(
                (et.w / et.h - 2.0).abs() < 1e-3,
                "2:1 logo distorted at {w}x{h}"
            );
            assert!((et.w - 400.0 * scale).abs() < 1e-2);
            assert!((et.h - 200.0 * scale).abs() < 1e-2);
            assert!((et.x + et.w * 0.5 - w * 0.5).abs() < 1e-2);
            assert!((et.y + et.h * 0.5 - h * 0.5).abs() < 1e-2);

            // 1:1 square logo (512x512) -> 200x200 virtual units, centered.
            let sq = backdrop_layer_rect(BackdropLayer::Logo, &vs, 1.0);
            assert!(
                (sq.w / sq.h - 1.0).abs() < 1e-3,
                "1:1 logo distorted at {w}x{h}"
            );
            assert!((sq.w - 200.0 * scale).abs() < 1e-2);
            assert!((sq.h - 200.0 * scale).abs() < 1e-2);
            assert!((sq.x + sq.w * 0.5 - w * 0.5).abs() < 1e-2);
            assert!((sq.y + sq.h * 0.5 - h * 0.5).abs() < 1e-2);
        }
    }

    #[test]
    fn corner_company_logos_anchor_to_bottom_edges() {
        let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
        let sd = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 1.0);
        let id = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 1.0);
        let atvi = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 4.0);
        assert!(sd.x < 100.0 && sd.y + sd.h < 1080.0);
        assert!(id.x + id.w > 1820.0);
        assert!(atvi.x + atvi.w <= id.x + 1.0);

        // Non-default aspects on corner logos stay undistorted and within their bounds.
        let sd_wide = backdrop_layer_rect(BackdropLayer::LogoSd, &vs, 2.0);
        assert!((sd_wide.w / sd_wide.h - 2.0).abs() < 1e-3);
        let atvi_2_1 = backdrop_layer_rect(BackdropLayer::LogoAtvi, &vs, 2.0);
        assert!((atvi_2_1.w / atvi_2_1.h - 2.0).abs() < 1e-3);
        assert!(atvi_2_1.x + atvi_2_1.w <= id.x + 1.0);
        let id_wide = backdrop_layer_rect(BackdropLayer::LogoId, &vs, 2.0);
        assert!((id_wide.w / id_wide.h - 2.0).abs() < 1e-3);
    }

    #[test]
    fn et_clouds_uniform_animates_and_wraps_scrolls() {
        let flags = ET_CLOUDS_FLAG_CLOUDS | ET_CLOUDS_FLAG_LIGHTNING | ET_CLOUDS_FLAG_MASK;
        let t0 = EtCloudsUniform::at(0.0, flags);
        let t2 = EtCloudsUniform::at(2.0, flags);
        assert_eq!(t0.flags.x, flags);
        assert_ne!(t0.clouds_scroll, t2.clouds_scroll);
        assert_ne!(t0.lightning_scroll, t2.lightning_scroll);
        // Stage 2 scrolls `0.055 -0.04` per second (wrapped to `[0, 1)`).
        assert!((t2.clouds_scroll.z - 0.11).abs() < 1e-5);
        assert!((t2.clouds_scroll.w - 0.92).abs() < 1e-5);

        // Scroll offsets stay wrapped even after hours on the menu.
        let late = EtCloudsUniform::at(36_000.5, flags);
        for v in late
            .clouds_scroll
            .to_array()
            .into_iter()
            .chain(late.lightning_scroll.to_array())
        {
            assert!((0.0..=1.0).contains(&v), "scroll {v} not wrapped");
        }

        // Mask stretch wave breathes over time.
        let (_, _, scale_0) = et_clouds_stage_waves(0.0);
        let (_, _, scale_20) = et_clouds_stage_waves(20.0);
        assert!(
            (scale_0 - scale_20).abs() > 0.05,
            "background_mask tcMod stretch sin must modulate over time: {scale_0} vs {scale_20}"
        );
        // Lightning weights stay within `[0, 1]`.
        for i in 0..200 {
            let (l1, l2, _) = et_clouds_stage_waves(i as f32 * 0.137);
            assert!((0.0..=1.0).contains(&l1) && (0.0..=1.0).contains(&l2));
        }
    }

    #[derive(Resource, Default)]
    struct ImageMutations(u32);

    fn count_image_mutations(images: Res<Assets<Image>>, mut hits: ResMut<ImageMutations>) {
        if images.is_changed() {
            hits.0 += 1;
        }
    }

    fn backdrop_app(with_material: bool) -> (App, Handle<Image>, Handle<Image>) {
        let mut app = App::new();
        app.add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<Time>()
            .init_resource::<UiScale>()
            .init_resource::<UiVfsImages>()
            .init_resource::<Assets<Image>>()
            .init_resource::<ImageMutations>()
            .add_systems(Startup, spawn_menu_backdrop_system)
            .add_systems(
                Update,
                (update_menu_backdrop_system, count_image_mutations).chain(),
            );
        if with_material {
            app.init_resource::<Assets<EtCloudsMaterial>>();
        }
        let (clouds, mask) = {
            let mut images = app.world_mut().resource_mut::<Assets<Image>>();
            (images.add(Image::default()), images.add(Image::default()))
        };
        {
            let mut ui = app.world_mut().resource_mut::<UiVfsImages>();
            for (path, handle, size) in [
                (WURZBURG_CLOUDS, &clouds, UVec2::new(256, 256)),
                (BACKGROUND_MASK, &mask, UVec2::new(640, 480)),
            ] {
                ui.insert(
                    path,
                    UiVfsImage {
                        handle: handle.clone(),
                        egui_handle: handle.clone(),
                        size,
                    },
                );
            }
        }
        (app, clouds, mask)
    }

    fn root_visibility(app: &mut App) -> Visibility {
        let world = app.world_mut();
        let mut q = world.query_filtered::<&Visibility, With<MenuBackdropRoot>>();
        *q.single(world).expect("one backdrop root")
    }

    fn root_background(app: &mut App) -> Color {
        let world = app.world_mut();
        let mut q = world.query_filtered::<&BackgroundColor, With<MenuBackdropRoot>>();
        q.single(world).expect("one backdrop root").0
    }

    fn clouds_node(app: &mut App) -> (Handle<EtCloudsMaterial>, Visibility) {
        let world = app.world_mut();
        // Only the `EtCloudsLayer` node carries an `EtCloudsMaterial`.
        let mut q = world.query::<(&MaterialNode<EtCloudsMaterial>, &Visibility)>();
        let (node, vis) = q.single(world).expect("one et_clouds node");
        (node.0.clone(), *vis)
    }

    fn material_params(app: &App, handle: &Handle<EtCloudsMaterial>) -> EtCloudsUniform {
        app.world()
            .resource::<Assets<EtCloudsMaterial>>()
            .get(handle)
            .expect("et_clouds material")
            .params
    }

    #[test]
    fn et_clouds_runs_on_gpu_material_without_per_frame_image_uploads() {
        let (mut app, clouds, mask) = backdrop_app(true);
        app.update();

        // One material sampling the shared `UiVfsImages` textures (no CPU decode / composite).
        assert_eq!(app.world().resource::<Assets<EtCloudsMaterial>>().len(), 1);
        let (handle, vis) = clouds_node(&mut app);
        assert_eq!(vis, Visibility::Inherited);
        assert_eq!(root_visibility(&mut app), Visibility::Visible);
        assert_eq!(root_background(&mut app), Color::NONE);
        {
            let materials = app.world().resource::<Assets<EtCloudsMaterial>>();
            let material = materials.get(&handle).expect("material bound to node");
            assert_eq!(material.clouds.as_ref(), Some(&clouds));
            assert_eq!(material.mask.as_ref(), Some(&mask));
            assert!(material.lightning.is_none());
            assert_eq!(
                material.params.flags.x,
                ET_CLOUDS_FLAG_CLOUDS | ET_CLOUDS_FLAG_MASK
            );
        }
        let images_before = app.world().resource::<Assets<Image>>().len();
        let first = material_params(&app, &handle);

        // Animation advances every frame through the uniform only: `Assets<Image>` is untouched.
        app.world_mut().resource_mut::<ImageMutations>().0 = 0;
        for _ in 0..3 {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(std::time::Duration::from_millis(500));
            app.update();
        }
        assert_eq!(app.world().resource::<ImageMutations>().0, 0);
        let images_after = app.world().resource::<Assets<Image>>().len();
        assert_eq!(images_after, images_before);
        assert_eq!(app.world().resource::<Assets<EtCloudsMaterial>>().len(), 1);
        let animated = material_params(&app, &handle);
        assert_ne!(first.clouds_scroll, animated.clouds_scroll);

        // An opaque RoQ cinematic pauses the backdrop and hides it from the GPU.
        app.insert_resource(ForceCinematicPlaying);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs(1));
        app.update();
        assert_eq!(root_visibility(&mut app), Visibility::Hidden);
        assert_eq!(material_params(&app, &handle), animated);

        // Resumes once the cinematic ends.
        app.world_mut().remove_resource::<ForceCinematicPlaying>();
        app.update();
        assert_eq!(root_visibility(&mut app), Visibility::Visible);
        assert_ne!(material_params(&app, &handle), animated);
    }

    #[test]
    fn backdrop_falls_back_to_static_cover_without_material_plugin() {
        let (mut app, _, _) = backdrop_app(false);
        app.update();
        app.update();
        let (_, vis) = clouds_node(&mut app);
        assert_eq!(vis, Visibility::Hidden);
        assert_eq!(root_visibility(&mut app), Visibility::Visible);
        assert_eq!(root_background(&mut app), BACKDROP_TAN);
    }
}
