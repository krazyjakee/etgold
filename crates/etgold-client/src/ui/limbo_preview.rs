//! Limbo 3D character preview (#297, ET:Legacy `CG_LimboPanel_RenderHead` /
//! `CG_DrawPlayerHead`): while the limbo menu is open with a playing team selected, the
//! selected team / class `.char` body holding the selected primary weapon idles on a turntable
//! in front of its own camera, rendered into a small image the limbo panel draws.
//!
//! - Cheap: the camera, light, image and rig exist only while the limbo menu is open (and
//!   are despawned when it closes); the target is [`LIMBO_PREVIEW_SIZE`] and SDR.
//! - Isolated: everything lives on [`LIMBO_PREVIEW_LAYER`] far below the map, so neither the
//!   main view nor the map sun's shadow cascades see it, and the camera sees nothing else.
//!   The camera carries [`MultiviewCamera`] (with [`PREVIEW_CLIENT_NUM`]) so every single
//!   main-camera query, render preset and sky / fog system skips it like a PIP view.
//! - The rig reuses [`spawn_character_preview`] / the live character pipeline (animation
//!   script idle, CPU skinning, held weapon from `update_held_weapons_system`).

use bevy::camera::RenderTarget;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use bevy_egui::{EguiContexts, EguiTextureHandle, egui};
use etgold_cgame::Team as CgTeam;

use crate::bridge::world::player_character;
use crate::render::characters::{PREVIEW_CLIENT_NUM, spawn_character_preview};
use crate::render::multiview::MultiviewCamera;
use crate::render::{
    CharacterCache, MapVfsResource, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
    Q3ModelAssetCtx, RenderSettings, TextureCache, et_to_bevy_pos,
};
use crate::ui::state::{LimboViewModel, PlayerClass, Team, UiOverlays, UiScreen};

/// Render layer of the limbo preview rig, light and camera (unused by every other view).
pub const LIMBO_PREVIEW_LAYER: usize = 26;
/// Preview render target size (physical pixels, portrait).
pub const LIMBO_PREVIEW_SIZE: UVec2 = UVec2::new(240, 320);
/// Render order of the preview camera (before the PIPs, sky portal and main view).
const LIMBO_PREVIEW_CAMERA_ORDER: isize = -3;
/// Where the preview stands (ET units): far below any stock map.
const PREVIEW_ORIGIN_ET: glam::Vec3 = glam::Vec3::new(0.0, 0.0, -60_000.0);
/// Height (ET units, above the entity origin) the camera looks at: mid-body of a standing
/// player whose feet are at `-24`.
const PREVIEW_LOOK_HEIGHT: f32 = 10.0;
/// Camera distance (ET units) framing a standing player with a [`PREVIEW_FOV_Y_DEG`] lens.
const PREVIEW_DISTANCE: f32 = 150.0;
/// Vertical field of view of the preview camera.
const PREVIEW_FOV_Y_DEG: f32 = 30.0;
/// Turntable speed (degrees per second).
const PREVIEW_TURN_DEG_PER_SEC: f32 = 30.0;
/// Starting turntable yaw: the idle body (turned with its weapon) shows its front to the
/// camera, like `CG_DrawPlayerHead`'s yaw `180`.
const PREVIEW_START_YAW_DEG: f32 = 180.0;

/// What the preview shows: `.char`, held weapon (internal `weapon_t`), uniform team, rank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewKey {
    /// Stock `.char` path.
    pub char_path: &'static str,
    /// Held weapon.
    pub weapon: i32,
    /// Uniform team (`TEAM_AXIS` / `TEAM_ALLIES`).
    pub team: i32,
    /// Rank badge.
    pub rank: u8,
}

/// The preview for the limbo selection, `None` for spectators (`CG_LimboPanel_RenderHead`
/// draws the spectator picture instead).
#[must_use]
pub fn preview_key(limbo: &LimboViewModel, weapon: Option<i32>, rank: u8) -> Option<PreviewKey> {
    let team = match limbo.selected_team {
        Team::Axis => CgTeam::Axis,
        Team::Allies => CgTeam::Allies,
        Team::Spectator => return None,
    };
    let class = match limbo.selected_class {
        PlayerClass::Soldier => 0,
        PlayerClass::Medic => 1,
        PlayerClass::Engineer => 2,
        PlayerClass::FieldOps => 3,
        PlayerClass::CovertOps => 4,
    };
    Some(PreviewKey {
        char_path: player_character(team, class, 0)?,
        weapon: weapon.unwrap_or(0),
        team: team as i32,
        rank,
    })
}

/// Preview camera / target / rig bookkeeping.
#[derive(Resource, Default)]
pub struct LimboPreview {
    /// Render target (while the preview is up).
    pub image: Option<Handle<Image>>,
    /// egui texture of [`Self::image`] (registered by the limbo panel).
    pub texture: Option<egui::TextureId>,
    /// Shown selection.
    pub key: Option<PreviewKey>,
    /// Wanted selection for this frame (written by the limbo panel).
    pub wanted: Option<PreviewKey>,
    camera: Option<Entity>,
    light: Option<Entity>,
    root: Option<Entity>,
    /// The rig spawned (`false`: the character could not be loaded; the panel shows nothing).
    pub rig_ready: bool,
    yaw_deg: f32,
}

impl LimboPreview {
    /// egui texture of the preview image, registering it on first use.
    pub fn texture(&mut self, contexts: &mut EguiContexts) -> Option<egui::TextureId> {
        let image = self.image.as_ref()?;
        if self.texture.is_none() {
            // Weak: removing the image asset also frees the egui texture slot.
            self.texture = Some(contexts.add_image(EguiTextureHandle::Weak(image.id())));
        }
        self.texture.filter(|_| self.rig_ready)
    }
}

/// Marks the preview root (turntable).
#[derive(Component, Debug, Clone, Copy)]
pub struct LimboPreviewRoot;

/// Asset stores the preview rig needs (all optional: headless apps without the renderer
/// never show a preview).
#[derive(SystemParam)]
pub struct LimboPreviewAssets<'w> {
    meshes: Option<ResMut<'w, Assets<Mesh>>>,
    materials: Option<ResMut<'w, Assets<StandardMaterial>>>,
    q3_materials: Option<ResMut<'w, Assets<Q3EnhancedMaterial>>>,
    material_animations: Option<ResMut<'w, Q3MaterialAnimations>>,
    images: Option<ResMut<'w, Assets<Image>>>,
    textures: Option<ResMut<'w, TextureCache>>,
    settings: Option<Res<'w, RenderSettings>>,
    material_cache: Option<ResMut<'w, ModelMaterialCache>>,
    characters: Option<ResMut<'w, CharacterCache>>,
    vfs: Option<Res<'w, MapVfsResource>>,
}

fn preview_layers() -> RenderLayers {
    RenderLayers::layer(LIMBO_PREVIEW_LAYER)
}

/// Despawns the preview camera, light, rig and image.
fn teardown(
    commands: &mut Commands,
    preview: &mut LimboPreview,
    images: Option<&mut Assets<Image>>,
) {
    for entity in [
        preview.camera.take(),
        preview.light.take(),
        preview.root.take(),
    ]
    .into_iter()
    .flatten()
    {
        commands.entity(entity).try_despawn();
    }
    if let (Some(image), Some(images)) = (preview.image.take(), images) {
        images.remove(&image);
    }
    preview.texture = None;
    preview.key = None;
    preview.rig_ready = false;
}

/// Keeps the preview in step with the limbo menu: spawns camera / light / target when it
/// opens with a playing team, respawns the rig when team / class / weapon change, turns it,
/// keeps every rig part on the preview layer, and tears everything down when the menu closes.
#[allow(clippy::too_many_arguments)]
pub fn sync_limbo_preview_system(
    mut commands: Commands,
    screen: Option<Res<State<UiScreen>>>,
    overlays: Res<UiOverlays>,
    time: Res<Time<Real>>,
    mut preview: ResMut<LimboPreview>,
    mut assets: LimboPreviewAssets,
    mut roots: Query<&mut Transform, With<LimboPreviewRoot>>,
    children: Query<&Children>,
    layers: Query<Option<&RenderLayers>>,
    added_meshes: Query<(), Added<Mesh3d>>,
    mut layers_dirty: Local<u8>,
) {
    let preview = &mut *preview;
    let open = overlays.show_limbo && screen.is_some_and(|s| *s.get() == UiScreen::InGame);
    let wanted = preview.wanted.filter(|_| open);
    let Some(wanted) = wanted else {
        if preview.camera.is_some() || preview.image.is_some() {
            teardown(&mut commands, preview, assets.images.as_deref_mut());
            *layers_dirty = 0;
        }
        return;
    };

    // Only mutably borrow asset stores when spawning the preview camera or respawning the rig.
    if preview.camera.is_none() || preview.key != Some(wanted) {
        let a = &mut assets;
        let (
            Some(meshes),
            Some(materials),
            Some(q3_materials),
            Some(material_animations),
            Some(images),
            Some(textures),
            Some(settings),
            Some(characters),
            Some(vfs),
        ) = (
            a.meshes.as_deref_mut(),
            a.materials.as_deref_mut(),
            a.q3_materials.as_deref_mut(),
            a.material_animations.as_deref_mut(),
            a.images.as_deref_mut(),
            a.textures.as_deref_mut(),
            a.settings.as_deref(),
            a.characters.as_deref_mut(),
            a.vfs.as_deref(),
        )
        else {
            return;
        };

        // Camera, light and render target.
        if preview.camera.is_none() {
            let image = images.add(Image::new_target_texture(
                LIMBO_PREVIEW_SIZE.x,
                LIMBO_PREVIEW_SIZE.y,
                TextureFormat::Rgba8UnormSrgb,
                None,
            ));
            let look_at = PREVIEW_ORIGIN_ET + glam::Vec3::new(0.0, 0.0, PREVIEW_LOOK_HEIGHT);
            let eye = look_at + glam::Vec3::new(PREVIEW_DISTANCE, 0.0, 0.0);
            let camera = commands
                .spawn((
                    Name::new("LimboPreviewCamera"),
                    MultiviewCamera {
                        pid: PREVIEW_CLIENT_NUM,
                    },
                    Camera3d::default(),
                    Camera {
                        order: LIMBO_PREVIEW_CAMERA_ORDER,
                        clear_color: ClearColorConfig::Custom(Color::srgb(0.05, 0.05, 0.05)),
                        ..default()
                    },
                    RenderTarget::Image(image.clone().into()),
                    Msaa::Sample2,
                    Tonemapping::None,
                    DebandDither::Disabled,
                    bevy::render::view::NoIndirectDrawing,
                    // Lit only by a single directional key light + ambient fill (no clustered lights).
                    bevy::light::cluster::ClusterConfig::None,
                    Projection::Perspective(PerspectiveProjection {
                        fov: PREVIEW_FOV_Y_DEG.to_radians(),
                        aspect_ratio: LIMBO_PREVIEW_SIZE.x as f32 / LIMBO_PREVIEW_SIZE.y as f32,
                        near: 4.0,
                        far: 1024.0,
                        ..default()
                    }),
                    Transform::from_translation(et_to_bevy_pos(eye))
                        .looking_at(et_to_bevy_pos(look_at), Vec3::Y),
                    // `RF_MINLIGHT`-style fill so unlit sides stay readable.
                    AmbientLight {
                        color: Color::WHITE,
                        brightness: 1500.0,
                        affects_lightmapped_meshes: false,
                    },
                    preview_layers(),
                ))
                .id();
            // Key light from the front-left, above.
            let key_dir = et_to_bevy_pos(glam::Vec3::new(-1.0, -0.6, -0.8));
            let light = commands
                .spawn((
                    Name::new("LimboPreviewLight"),
                    DirectionalLight {
                        illuminance: 6_000.0,
                        shadow_maps_enabled: false,
                        ..default()
                    },
                    Transform::default().looking_to(key_dir, Vec3::Y),
                    preview_layers(),
                ))
                .id();
            preview.camera = Some(camera);
            preview.light = Some(light);
            preview.image = Some(image);
            preview.yaw_deg = PREVIEW_START_YAW_DEG;
        }

        // Rig: respawned on selection changes.
        if preview.key != Some(wanted) {
            if let Some(root) = preview.root.take() {
                commands.entity(root).try_despawn();
            }
            let root = commands
                .spawn((
                    Name::new("LimboPreviewRig"),
                    LimboPreviewRoot,
                    Transform::from_translation(et_to_bevy_pos(PREVIEW_ORIGIN_ET)),
                    Visibility::Inherited,
                    preview_layers(),
                ))
                .id();
            let mut ctx = Q3ModelAssetCtx {
                meshes,
                materials,
                q3_materials,
                material_animations,
                images,
                textures,
                vfs: Some(&*vfs.vfs),
                shaders: Some(&*vfs.shaders),
                settings,
                material_cache: a.material_cache.as_deref_mut(),
            };
            characters.sync_vfs(&vfs.vfs);
            preview.rig_ready = spawn_character_preview(
                &mut commands,
                &mut ctx,
                characters,
                root,
                wanted.char_path,
                wanted.rank,
                wanted.team,
                wanted.weapon,
            );
            preview.root = Some(root);
            preview.key = Some(wanted);
            // Sweep descendants for 3 frames to catch rig children and held weapons spawned later.
            *layers_dirty = 3;
        }
    }

    // Turntable.
    preview.yaw_deg = (preview.yaw_deg + PREVIEW_TURN_DEG_PER_SEC * time.delta_secs()) % 360.0;
    if let Some(root) = preview.root
        && let Ok(mut transform) = roots.get_mut(root)
    {
        transform.rotation = Quat::from_rotation_y(preview.yaw_deg.to_radians());
        if *layers_dirty > 0 || !added_meshes.is_empty() {
            *layers_dirty = layers_dirty.saturating_sub(1);
            // Every rig part (meshes, attachments, the held weapon spawned later) on the
            // preview layer only.
            let want = preview_layers();
            for entity in children.iter_descendants(root) {
                if layers.get(entity).ok().flatten() != Some(&want) {
                    commands
                        .entity(entity)
                        .try_insert((want.clone(), bevy::light::NotShadowCaster));
                }
            }
        }
    }
}

/// Bevy plugin for the limbo character preview.
pub struct LimboPreviewPlugin;

impl Plugin for LimboPreviewPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<LimboPreview>()
            .add_systems(Update, sync_limbo_preview_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_key_follows_team_class_and_weapon() {
        let mut limbo = LimboViewModel {
            selected_team: Team::Axis,
            selected_class: PlayerClass::Medic,
            ..LimboViewModel::default()
        };
        let key = preview_key(&limbo, Some(3), 2).expect("axis medic");
        assert_eq!(key.char_path, "characters/temperate/axis/medic.char");
        assert_eq!(
            (key.weapon, key.team, key.rank),
            (3, CgTeam::Axis as i32, 2)
        );
        limbo.selected_team = Team::Allies;
        limbo.selected_class = PlayerClass::CovertOps;
        let key = preview_key(&limbo, None, 0).expect("allied covert ops");
        assert_eq!(key.char_path, "characters/temperate/allied/cvops.char");
        assert_eq!(key.weapon, 0);
        limbo.selected_team = Team::Spectator;
        assert_eq!(
            preview_key(&limbo, Some(8), 0),
            None,
            "spectators get no body"
        );
    }

    fn preview_app() -> App {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(bevy::state::app::StatesPlugin)
            .init_state::<UiScreen>()
            .init_resource::<UiOverlays>()
            .init_resource::<Assets<Image>>()
            .add_plugins(LimboPreviewPlugin);
        app
    }

    #[test]
    fn preview_only_exists_while_limbo_is_open_with_render_assets() {
        let mut app = preview_app();
        let key = PreviewKey {
            char_path: "characters/temperate/axis/soldier.char",
            weapon: 3,
            team: CgTeam::Axis as i32,
            rank: 0,
        };
        app.world_mut().resource_mut::<LimboPreview>().wanted = Some(key);
        app.update();
        // Closed limbo: nothing is spawned.
        let cams = |app: &mut App| {
            app.world_mut()
                .query_filtered::<(), With<MultiviewCamera>>()
                .iter(app.world())
                .count()
        };
        assert_eq!(cams(&mut app), 0);
        // Open limbo in game, but without the renderer's asset stores: still nothing.
        app.world_mut()
            .resource_mut::<NextState<UiScreen>>()
            .set(UiScreen::InGame);
        app.world_mut().resource_mut::<UiOverlays>().show_limbo = true;
        app.update();
        app.update();
        assert_eq!(cams(&mut app), 0);
        assert!(app.world().resource::<LimboPreview>().image.is_none());
    }

    #[test]
    fn teardown_releases_camera_rig_and_target() {
        let mut app = preview_app();
        let image = app
            .world_mut()
            .resource_mut::<Assets<Image>>()
            .add(Image::default());
        let camera = app.world_mut().spawn(MultiviewCamera { pid: -1 }).id();
        let root = app.world_mut().spawn(LimboPreviewRoot).id();
        {
            let mut preview = app.world_mut().resource_mut::<LimboPreview>();
            preview.camera = Some(camera);
            preview.root = Some(root);
            preview.image = Some(image.clone());
            preview.rig_ready = true;
            preview.wanted = None;
        }
        app.update();
        let world = app.world();
        assert!(world.get_entity(camera).is_err());
        assert!(world.get_entity(root).is_err());
        assert!(world.resource::<Assets<Image>>().get(&image).is_none());
        let preview = world.resource::<LimboPreview>();
        assert!(preview.image.is_none() && !preview.rig_ready && preview.key.is_none());
    }
}
