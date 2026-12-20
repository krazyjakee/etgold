//! 3D HUD character face portrait (`CG_DrawHead`): renders the local player's animated
//! `.char` `hudhead.md3` + skin + head accessories (`md3_hat`, `md3_rank`, etc.) into a small
//! offscreen render target displayed inside [`crate::ui::hud::HudPortraitFrame`].
//!
//! - Isolated on [`HUD_HEAD_LAYER`] far below the map with its own key light + ambient fill so
//!   main-world lighting, fog, and sun shadow cascades never interfere.
//! - Uses [`MultiviewCamera`] (`HUD_HEAD_CLIENT_NUM`) so every main-camera query skips it.
//! - Falls back cleanly to the 2D class icon when headless, spectating, or before VFS mounts.

use std::sync::Arc;

use bevy::camera::RenderTarget;
use bevy::camera::visibility::RenderLayers;
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::ecs::system::SystemParam;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_cgame::Team as CgTeam;
use etgold_models::{AccessoryKind, CharacterAccessory, LoadedCharacter, Md3Model, TagPose};

use crate::bridge::world::player_character;
use crate::render::characters::rank_badge_shader;
use crate::render::models::{
    md3_parts_q3_animated, md3_parts_q3_custom, update_bevy_mesh_in_place,
};
use crate::render::multiview::MultiviewCamera;
use crate::render::{
    CharacterCache, MapVfsResource, ModelMaterial, ModelMaterialCache, Q3EnhancedMaterial,
    Q3MaterialAnimations, Q3ModelAssetCtx, RenderSettings, TextureCache, et_to_bevy_pos,
    tag_pose_to_bevy,
};
use crate::ui::hud::{HudHeadPortraitImage, HudPortraitClassFallback, visible_if};
use crate::ui::state::{HudViewModel, PlayerClass, Team, UiScreen};

/// Render layer dedicated to the HUD 3D head camera, light, and head rig (unused elsewhere).
pub const HUD_HEAD_LAYER: usize = 20;
/// Offscreen portrait render target size (matches `layout::PORTRAIT` 62x80 aspect).
pub const HUD_HEAD_SIZE: UVec2 = UVec2::new(128, 160);
/// Render order (before limbo preview, PIPs, sky portals, and main view).
const HUD_HEAD_CAMERA_ORDER: isize = -4;
/// Sentinel [`MultiviewCamera::pid`] so all main-camera queries ignore the HUD head camera.
const HUD_HEAD_CLIENT_NUM: i32 = i32::MIN + 2;
/// World position of the HUD head rig in ET Z-up units (isolated far below any map).
const HUD_HEAD_ORIGIN_ET: glam::Vec3 = glam::Vec3::new(0.0, 1000.0, -60_000.0);
/// Vertical FOV (degrees) framing the chin-to-helmet head bounds cleanly.
const HUD_HEAD_FOV_Y_DEG: f32 = 34.0;
/// Pain expression duration in seconds after taking damage.
const PAIN_FLASH_SECS: f32 = 0.65;
/// Health threshold below which the head uses `HD_DAMAGED_IDLE1`.
const DAMAGED_HEALTH_THRESHOLD: i32 = 40;

/// One clip parsed from a W:ET `hudheadanims` file (`animations/human/heads/base.anim`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudHeadAnimClip {
    /// First MD3 frame index.
    pub first: usize,
    /// Number of frames in this clip.
    pub length: usize,
    /// Playback speed in frames per second.
    pub fps: f32,
}

/// Parses a stock W:ET `hudheadanims` table (`first length fps looping`).
#[must_use]
pub fn parse_hud_head_anims(text: &str) -> Vec<HudHeadAnimClip> {
    let mut clips = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let (Some(first), Some(length), Some(fps)) = (
            parts.next().and_then(|s| s.parse::<usize>().ok()),
            parts.next().and_then(|s| s.parse::<usize>().ok()),
            parts.next().and_then(|s| s.parse::<f32>().ok()),
        ) else {
            continue;
        };
        if length > 0 && fps.is_finite() && fps > 0.0 {
            clips.push(HudHeadAnimClip { first, length, fps });
        }
    }
    clips
}

/// Selects the active animation frame pair `(old_frame, frame, backlerp)` for the HUD head.
#[must_use]
pub fn select_hud_head_frame(
    clips: &[HudHeadAnimClip],
    num_frames: usize,
    health: i32,
    pain_timer: f32,
    elapsed_secs: f32,
) -> (usize, usize, f32) {
    if num_frames <= 1 {
        return (0, 0, 0.0);
    }
    // Stock `animations/human/heads/base.anim` indices:
    //   0 = HD_IDLE1, 8 = HD_DAMAGED_IDLE1, 15 = HD_PAIN1
    let clip = if pain_timer > 0.0 {
        clips
            .get(15)
            .or_else(|| clips.get(8))
            .or_else(|| clips.first())
    } else if health > 0 && health < DAMAGED_HEALTH_THRESHOLD {
        clips.get(8).or_else(|| clips.first())
    } else {
        clips.first()
    };
    let Some(clip) = clip else {
        return (0, 0, 0.0);
    };
    let max_frame = num_frames - 1;
    let total = clip.length.max(1);
    let pos = (elapsed_secs.max(0.0) * clip.fps) % (total as f32);
    let idx = pos.floor() as usize;
    let frac = pos - (idx as f32);
    let f0 = (clip.first + idx % total).min(max_frame);
    let f1 = (clip.first + (idx + 1) % total).min(max_frame);
    (f0, f1, 1.0 - frac)
}

/// Identifies which local player head is currently rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudHeadKey {
    /// Stock `.char` path.
    pub char_path: &'static str,
    /// Player rank (for `md3_rank` helmet insignia).
    pub rank: u8,
}

/// Derives the [`HudHeadKey`] for the current [`HudViewModel`] (`None` for spectators).
#[must_use]
pub fn hud_head_key(hud: &HudViewModel) -> Option<HudHeadKey> {
    let team = match hud.team {
        Team::Axis => CgTeam::Axis,
        Team::Allies => CgTeam::Allies,
        Team::Spectator => return None,
    };
    let class = match hud.player_class {
        PlayerClass::Soldier => 0,
        PlayerClass::Medic => 1,
        PlayerClass::Engineer => 2,
        PlayerClass::FieldOps => 3,
        PlayerClass::CovertOps => 4,
    };
    Some(HudHeadKey {
        char_path: player_character(team, class, 0)?,
        rank: hud.rank,
    })
}

/// Marks the HUD 3D head rig root entity.
#[derive(Component, Debug, Clone, Copy)]
pub struct HudHeadRigRoot;

/// Resource managing the HUD 3D character head camera, light, render target, and animation state.
#[derive(Resource, Default)]
pub struct HudHeadPreview {
    /// Offscreen render target displayed in [`HudHeadPortraitImage`].
    pub image: Option<Handle<Image>>,
    /// Currently spawned character head key.
    pub key: Option<HudHeadKey>,
    /// Whether the 3D head rig is spawned and ready for display.
    pub rig_ready: bool,
    camera: Option<Entity>,
    light: Option<Entity>,
    root: Option<Entity>,
    character: Option<Arc<LoadedCharacter>>,
    head_surfaces: Vec<(usize, Handle<Mesh>)>,
    mouth_accessories: Vec<Entity>,
    clips: Vec<HudHeadAnimClip>,
    last_health: i32,
    pain_timer: f32,
    anim_elapsed: f32,
    last_frame_key: Option<(usize, usize, u8)>,
    last_render_step: Option<u32>,
    rendered_dead: bool,
    cvar_gen: Option<u64>,
    draw_2d: bool,
    pending_teardown: bool,
    pending_respawn: bool,
    pending_render: bool,
}

/// Optional renderer asset stores shared by offscreen 3D character previews (HUD head portrait
/// and Limbo turntable; absent in headless apps).
#[derive(SystemParam)]
pub struct PreviewCharacterAssets<'w> {
    pub(super) meshes: Option<ResMut<'w, Assets<Mesh>>>,
    pub(super) materials: Option<ResMut<'w, Assets<StandardMaterial>>>,
    pub(super) q3_materials: Option<ResMut<'w, Assets<Q3EnhancedMaterial>>>,
    pub(super) material_animations: Option<ResMut<'w, Q3MaterialAnimations>>,
    pub(super) images: Option<ResMut<'w, Assets<Image>>>,
    pub(super) textures: Option<ResMut<'w, TextureCache>>,
    pub(super) settings: Option<Res<'w, RenderSettings>>,
    pub(super) material_cache: Option<ResMut<'w, ModelMaterialCache>>,
    pub(super) characters: Option<ResMut<'w, CharacterCache>>,
    pub(super) vfs: Option<Res<'w, MapVfsResource>>,
}

/// Despawns an offscreen 3D preview's camera, light, and rig root entities, and frees its render
/// target image from `images`.
pub(super) fn teardown_preview_rig(
    commands: &mut Commands,
    camera: &mut Option<Entity>,
    light: &mut Option<Entity>,
    root: &mut Option<Entity>,
    image: &mut Option<Handle<Image>>,
    images: Option<&mut Assets<Image>>,
) {
    for entity in [camera.take(), light.take(), root.take()]
        .into_iter()
        .flatten()
    {
        commands.entity(entity).try_despawn();
    }
    if let (Some(img), Some(images)) = (image.take(), images) {
        images.remove(&img);
    }
}

fn hud_head_layers() -> RenderLayers {
    RenderLayers::layer(HUD_HEAD_LAYER)
}

fn teardown_hud_head(
    commands: &mut Commands,
    preview: &mut HudHeadPreview,
    images: Option<&mut Assets<Image>>,
) {
    teardown_preview_rig(
        commands,
        &mut preview.camera,
        &mut preview.light,
        &mut preview.root,
        &mut preview.image,
        images,
    );
    preview.key = None;
    preview.rig_ready = false;
    preview.character = None;
    preview.head_surfaces.clear();
    preview.mouth_accessories.clear();
    preview.clips.clear();
    preview.last_frame_key = None;
    preview.last_render_step = None;
    preview.rendered_dead = false;
}

fn spawn_model_material_child(
    commands: &mut Commands,
    parent: Entity,
    mesh: Handle<Mesh>,
    material: ModelMaterial,
    layer: RenderLayers,
) {
    let mut ent = commands.spawn((
        Mesh3d(mesh),
        Transform::default(),
        Visibility::Inherited,
        NotShadowCaster,
        layer,
    ));
    match material {
        ModelMaterial::Standard(h) => {
            ent.insert(MeshMaterial3d(h));
        }
        ModelMaterial::Enhanced(h) => {
            ent.insert(MeshMaterial3d(h));
        }
    }
    let id = ent.id();
    commands.entity(parent).add_child(id);
}

/// Vertex bounding box of `model` at `frame` in ET Z-up space.
///
/// Prefers the decoded vertices over `Md3Frame::{mins, maxs}` because stock models such as
/// `axis/helmet.md3` ship placeholder `(-1..1)` frame headers.
fn md3_frame_vertex_bounds(model: &Md3Model, frame: usize) -> Option<(glam::Vec3, glam::Vec3)> {
    let mut lo = glam::Vec3::splat(f32::MAX);
    let mut hi = glam::Vec3::splat(f32::MIN);
    for surface in &model.surfaces {
        let Some(verts) = surface.frame_vertices(frame) else {
            continue;
        };
        for v in verts {
            let p = v.position();
            if p.is_finite() {
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
    }
    if hi.cmpge(lo).all() {
        return Some((lo, hi));
    }
    model
        .frames
        .get(frame)
        .or_else(|| model.frames.first())
        .filter(|f| f.mins.is_finite() && f.maxs.is_finite() && f.maxs.cmpge(f.mins).all())
        .map(|f| (f.mins, f.maxs))
}

/// Combined ET Z-up bounds of the HUD head and its visible head-mounted accessories (`md3_hat`,
/// `md3_rank`, etc.) so tall or wide hats stay framed inside the portrait instead of clipping.
fn hud_head_framing_bounds(
    head_model: &Md3Model,
    initial_frame: usize,
    mouth_pose: Option<&TagPose>,
    accessories: &[CharacterAccessory],
    rank: u8,
) -> Option<(glam::Vec3, glam::Vec3)> {
    let (mut lo, mut hi) = md3_frame_vertex_bounds(head_model, initial_frame)?;
    let pose = mouth_pose.copied().unwrap_or(TagPose::IDENTITY);
    for acc in accessories {
        if !acc.kind.on_head() {
            continue;
        }
        if acc.kind == AccessoryKind::Rank && rank_badge_shader(rank).is_none() {
            continue;
        }
        let Some((acc_lo, acc_hi)) = md3_frame_vertex_bounds(&acc.model, 0) else {
            continue;
        };
        for x in [acc_lo.x, acc_hi.x] {
            for y in [acc_lo.y, acc_hi.y] {
                for z in [acc_lo.z, acc_hi.z] {
                    let p = pose.origin + pose.axis * glam::Vec3::new(x, y, z);
                    if p.is_finite() {
                        lo = lo.min(p);
                        hi = hi.max(p);
                    }
                }
            }
        }
    }
    Some((lo, hi))
}

/// Computes `(center_z, dist)` in ET Z-up units to frame `lo..=hi` inside the `HUD_HEAD_SIZE`
/// portrait viewport with comfortable headroom and horizontal margin.
#[must_use]
pub fn hud_head_camera_framing(lo: glam::Vec3, hi: glam::Vec3) -> (f32, f32) {
    let cz = (lo.z + hi.z) * 0.5;
    let half_h = ((hi.z - lo.z).max(10.0) * 0.5) * 1.07;
    let half_w = (lo.y.abs().max(hi.y.abs()).max(4.0)) * 1.12;
    let tan_y = (HUD_HEAD_FOV_Y_DEG * 0.5).to_radians().tan();
    let aspect = HUD_HEAD_SIZE.x as f32 / HUD_HEAD_SIZE.y as f32;
    let tan_x = tan_y * aspect;
    // Account for perspective foreshortening of the front brim (+X faces the camera).
    let front_offset = hi.x.clamp(0.0, 12.0) * 0.2;
    let d_v = half_h / tan_y;
    let d_h = half_w / tan_x + front_offset;
    (cz, d_v.max(d_h).clamp(18.0, 52.0))
}

/// Portrait refresh cadence (~20 Hz, matching stock W:ET portrait animation rate).
const HUD_HEAD_RENDER_HZ: f32 = 20.0;
/// MD3 backlerp quantization buckets per keyframe (3 substeps at 8-15 fps = 24-45 Hz max).
const HUD_HEAD_BACKLERP_STEPS: f32 = 3.0;

/// Lightweight per-frame HUD head tick that advances timers and toggles `HudHeadCamera`
/// without borrowing [`PreviewCharacterAssets`] (`ResMut<Assets<Mesh>>`, etc.) or marking
/// [`HudHeadPreview`] changed on steady/between-step frames.
#[allow(clippy::too_many_arguments)]
pub fn tick_hud_head_system(
    screen: Option<Res<State<UiScreen>>>,
    overlays: Option<Res<crate::ui::state::UiOverlays>>,
    cvars: Option<Res<crate::ui::state::CvarStore>>,
    hw_profile: Option<Res<crate::hardware_profile::HardwareProfileState>>,
    hud: Res<HudViewModel>,
    time: Res<Time<Real>>,
    mut preview: ResMut<HudHeadPreview>,
    mut cameras: Query<&mut Camera, With<MultiviewCamera>>,
) {
    // Auto-disable the secondary 20 Hz 3D HUD head portrait camera on Low/Software tiers or
    // <=4-thread CPUs (the HUD cleanly shows the 2D class fallback icon instead).
    let low_end = hw_profile.as_deref().is_some_and(|hp| {
        matches!(
            hp.recommendation.tier,
            crate::hardware_profile::HardwareTier::Low
                | crate::hardware_profile::HardwareTier::Software
        ) || hp.snapshot.host.cpu_threads <= 4
    });
    let in_game = !low_end && screen.is_some_and(|s| *s.get() == UiScreen::InGame);
    let wanted = if in_game { hud_head_key(&hud) } else { None };
    let p = preview.bypass_change_detection();
    p.pending_teardown = false;
    p.pending_respawn = false;
    p.pending_render = false;

    let Some(wanted) = wanted else {
        if p.camera.is_some() || p.image.is_some() {
            p.pending_teardown = true;
        }
        return;
    };

    let draw_2d = if let Some(cvars) = cvars.as_deref() {
        let generation = cvars.0.generation();
        if p.cvar_gen != Some(generation) {
            p.cvar_gen = Some(generation);
            p.draw_2d = cvars.0.get_i32("cg_draw2D").unwrap_or(1) != 0;
        }
        p.draw_2d
    } else {
        true
    };
    let obscured = overlays
        .as_deref()
        .is_some_and(|o| o.show_limbo || o.show_settings || o.show_console);
    let portrait_visible = draw_2d && !obscured;

    // Detect damage flinch from HP drop.
    let dt = time.delta_secs().clamp(0.0, 0.1);
    let mut needs_render = false;
    if p.last_health > 0 && hud.health < p.last_health {
        p.pain_timer = PAIN_FLASH_SECS;
        needs_render = true;
    } else if p.pain_timer > 0.0 {
        p.pain_timer = (p.pain_timer - dt).max(0.0);
    }
    if hud.health > 0 {
        p.rendered_dead = false;
    }
    p.last_health = hud.health;
    p.anim_elapsed += dt;

    if p.key != Some(wanted) {
        p.pending_respawn = true;
        p.pending_render = portrait_visible;
        return;
    }

    if !portrait_visible || !p.rig_ready {
        if let Some(cam_ent) = p.camera
            && let Ok(mut cam) = cameras.get_mut(cam_ent)
            && cam.is_active
        {
            cam.is_active = false;
        }
        return;
    }

    let step = (p.anim_elapsed * HUD_HEAD_RENDER_HZ).floor() as u32;
    let is_dead = hud.health <= 0;
    if is_dead {
        if !p.rendered_dead {
            needs_render = true;
            p.rendered_dead = true;
        }
    } else if p.last_render_step != Some(step) {
        p.last_render_step = Some(step);
        needs_render = true;
    }

    if !needs_render {
        if let Some(cam_ent) = p.camera
            && let Ok(mut cam) = cameras.get_mut(cam_ent)
            && cam.is_active
        {
            cam.is_active = false;
        }
        return;
    }

    if let Some(cam_ent) = p.camera
        && let Ok(mut cam) = cameras.get_mut(cam_ent)
        && !cam.is_active
    {
        cam.is_active = true;
    }
    p.pending_render = true;
}

fn hud_head_needs_sync(preview: Res<HudHeadPreview>) -> bool {
    preview.pending_teardown || preview.pending_respawn || preview.pending_render
}

/// Spawns/tears down the 3D HUD character head rig or updates its quantized 20 Hz pose and MD3
/// facial expression. Gated by [`hud_head_needs_sync`] so steady frames between 20 Hz renders
/// never lock [`PreviewCharacterAssets`].
#[allow(clippy::too_many_arguments)]
pub fn sync_hud_head_system(
    mut commands: Commands,
    hud: Res<HudViewModel>,
    mut preview: ResMut<HudHeadPreview>,
    mut assets: PreviewCharacterAssets,
    mut cameras: Query<&mut Camera, With<MultiviewCamera>>,
    mut roots: Query<&mut Transform, With<HudHeadRigRoot>>,
    mut acc_transforms: Query<&mut Transform, Without<HudHeadRigRoot>>,
) {
    if preview.pending_teardown {
        if preview.camera.is_some() || preview.image.is_some() {
            teardown_hud_head(&mut commands, &mut preview, assets.images.as_deref_mut());
        }
        let p = preview.bypass_change_detection();
        p.pending_teardown = false;
        p.pending_respawn = false;
        p.pending_render = false;
        return;
    }

    // Respawn rig on team/class/rank change (triggers change detection so the portrait slot binds).
    if preview.pending_respawn {
        let Some(wanted) = hud_head_key(&hud) else {
            let p = preview.bypass_change_detection();
            p.pending_respawn = false;
            p.pending_render = false;
            return;
        };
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

        let preview = &mut *preview;
        preview.pending_respawn = false;
        if let Some(root) = preview.root.take() {
            commands.entity(root).try_despawn();
        }
        preview.head_surfaces.clear();
        preview.mouth_accessories.clear();
        preview.clips.clear();
        preview.last_frame_key = None;
        preview.last_render_step = None;
        preview.rendered_dead = false;
        preview.rig_ready = false;
        preview.character = None;

        characters.sync_vfs(&vfs.vfs);
        let Some(character) = characters.get_or_load(&vfs.vfs, wanted.char_path) else {
            preview.key = Some(wanted);
            preview.pending_render = false;
            return;
        };
        let Some((head_model, head_skin)) = &character.head else {
            preview.key = Some(wanted);
            preview.pending_render = false;
            return;
        };

        if let Some(anims_path) = character.def.hud_head_anims.as_deref()
            && let Ok(text) = vfs.vfs.read_string(anims_path)
        {
            preview.clips = parse_hud_head_anims(&text);
        }

        let initial_frame = preview
            .clips
            .first()
            .map_or(0, |c| c.first)
            .min(head_model.frames.len().saturating_sub(1));
        let mouth_pose =
            head_model.interpolate_tag_pose("tag_mouth", initial_frame, initial_frame, 0.0);

        let (center_z, dist) = hud_head_framing_bounds(
            head_model,
            initial_frame,
            mouth_pose.as_ref(),
            &character.accessories,
            wanted.rank,
        )
        .map_or((4.2, 26.0), |(lo, hi)| hud_head_camera_framing(lo, hi));
        let look_at = HUD_HEAD_ORIGIN_ET + glam::Vec3::new(0.0, 0.0, center_z);
        let eye = look_at + glam::Vec3::new(dist, 0.0, 0.4);
        let cam_transform = Transform::from_translation(et_to_bevy_pos(eye))
            .looking_at(et_to_bevy_pos(look_at), Vec3::Y);

        // Spawn camera, key light, and render target once; update framing on rig respawns.
        if let Some(cam_ent) = preview.camera {
            commands.entity(cam_ent).insert(cam_transform);
        } else {
            let image = images.add(Image::new_target_texture(
                HUD_HEAD_SIZE.x,
                HUD_HEAD_SIZE.y,
                TextureFormat::Rgba8UnormSrgb,
                None,
            ));
            let camera = commands
                .spawn((
                    Name::new("HudHeadCamera"),
                    MultiviewCamera {
                        pid: HUD_HEAD_CLIENT_NUM,
                    },
                    Camera3d::default(),
                    Camera {
                        order: HUD_HEAD_CAMERA_ORDER,
                        clear_color: ClearColorConfig::Custom(Color::NONE),
                        ..default()
                    },
                    RenderTarget::Image(image.clone().into()),
                    Msaa::Off,
                    Tonemapping::None,
                    DebandDither::Disabled,
                    bevy::render::view::NoIndirectDrawing,
                    bevy::light::cluster::ClusterConfig::None,
                    Projection::Perspective(PerspectiveProjection {
                        fov: HUD_HEAD_FOV_Y_DEG.to_radians(),
                        aspect_ratio: HUD_HEAD_SIZE.x as f32 / HUD_HEAD_SIZE.y as f32,
                        near: 2.0,
                        far: 256.0,
                        ..default()
                    }),
                    cam_transform,
                    AmbientLight {
                        color: Color::WHITE,
                        brightness: 1400.0,
                        affects_lightmapped_meshes: false,
                    },
                    hud_head_layers(),
                ))
                .id();
            let key_dir = et_to_bevy_pos(glam::Vec3::new(-1.0, -0.5, -0.7));
            let light = commands
                .spawn((
                    Name::new("HudHeadKeyLight"),
                    DirectionalLight {
                        illuminance: 6_500.0,
                        shadow_maps_enabled: false,
                        ..default()
                    },
                    Transform::default().looking_to(key_dir, Vec3::Y),
                    hud_head_layers(),
                ))
                .id();
            preview.camera = Some(camera);
            preview.light = Some(light);
            preview.image = Some(image);
        }

        let root = commands
            .spawn((
                Name::new("HudHeadRig"),
                HudHeadRigRoot,
                Transform::from_translation(et_to_bevy_pos(HUD_HEAD_ORIGIN_ET)),
                Visibility::Inherited,
                hud_head_layers(),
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

        let layer = hud_head_layers();
        // The head is re-posed by `update_bevy_mesh_in_place`, so its meshes must keep a
        // `MAIN_WORLD` copy (Bevy panics on `attribute_mut` of an extracted GPU-only mesh).
        let head_parts = md3_parts_q3_animated(
            head_model,
            initial_frame,
            head_skin.as_ref(),
            None,
            &mut ctx,
        );
        for (surf_idx, mesh, mat) in head_parts {
            preview.head_surfaces.push((surf_idx, mesh.clone()));
            spawn_model_material_child(&mut commands, root, mesh, mat, layer.clone());
        }

        // Attach head accessories (`Hat`, `Mouth2`, `Mouth3`, `Rank`) to `tag_mouth`.
        let mouth_tf = mouth_pose
            .as_ref()
            .map_or(Transform::IDENTITY, tag_pose_to_bevy);
        for acc in &character.accessories {
            if !acc.kind.on_head() {
                continue;
            }
            let custom_shader = if acc.kind == AccessoryKind::Rank {
                let Some(shader) = rank_badge_shader(wanted.rank) else {
                    continue;
                };
                Some(shader)
            } else {
                None
            };
            let parts = md3_parts_q3_custom(
                &acc.model,
                0,
                acc.skin.as_ref(),
                custom_shader.as_deref(),
                &mut ctx,
            );
            if parts.is_empty() {
                continue;
            }
            let pivot = commands
                .spawn((mouth_tf, Visibility::Inherited, layer.clone()))
                .id();
            commands.entity(root).add_child(pivot);
            for (_, mesh, mat) in parts {
                spawn_model_material_child(&mut commands, pivot, mesh, mat, layer.clone());
            }
            preview.mouth_accessories.push(pivot);
        }

        preview.rig_ready = !preview.head_surfaces.is_empty();
        preview.root = Some(root);
        preview.character = Some(character);
        preview.key = Some(wanted);

        if let Some(cam_ent) = preview.camera
            && let Ok(mut cam) = cameras.get_mut(cam_ent)
        {
            let active = preview.rig_ready && preview.pending_render;
            if cam.is_active != active {
                cam.is_active = active;
            }
        }
        if !preview.rig_ready || !preview.pending_render {
            preview.pending_render = false;
            return;
        }
    }

    // Pose-only 20 Hz updates bypass change detection so `sync_hud_head_portrait_node_system`
    // stays idle while the render target handle and `rig_ready` flag haven't changed.
    let preview = preview.bypass_change_detection();
    if !preview.pending_render || !preview.rig_ready {
        preview.pending_render = false;
        return;
    }
    preview.pending_render = false;

    let is_dead = hud.health <= 0;
    // Animate subtle `CG_DrawHead` yaw sway, dead tilt, and MD3 facial expression frames.
    if let Some(root) = preview.root
        && let Ok(mut tf) = roots.get_mut(root)
    {
        let (yaw_deg, pitch_deg) = if is_dead {
            (0.0, -22.0)
        } else {
            let sway = (preview.anim_elapsed * 0.85).sin() * 14.0;
            let flinch = if preview.pain_timer > 0.0 {
                (preview.pain_timer / PAIN_FLASH_SECS) * 10.0
            } else {
                0.0
            };
            (sway, flinch)
        };
        tf.rotation = Quat::from_euler(
            EulerRot::YXZ,
            yaw_deg.to_radians(),
            0.0,
            pitch_deg.to_radians(),
        );
    }

    if let Some(character) = &preview.character
        && let Some((head_model, _)) = &character.head
    {
        let num_frames = head_model.frames.len();
        let (f0, f1, backlerp) = select_hud_head_frame(
            &preview.clips,
            num_frames,
            hud.health,
            preview.pain_timer,
            preview.anim_elapsed,
        );
        let q = (backlerp * HUD_HEAD_BACKLERP_STEPS)
            .round()
            .clamp(0.0, HUD_HEAD_BACKLERP_STEPS) as u8;
        let frame_key = (f0, f1, q);
        if preview.last_frame_key != Some(frame_key) {
            preview.last_frame_key = Some(frame_key);
            let frac = f32::from(q) / HUD_HEAD_BACKLERP_STEPS;
            if let Some(meshes) = assets.meshes.as_deref_mut() {
                for (surf_idx, mesh_handle) in &preview.head_surfaces {
                    if let Ok(eval) = head_model.evaluate_surface(*surf_idx, f0, f1, frac)
                        && let Some(mut mesh) = meshes.get_mut(mesh_handle)
                    {
                        update_bevy_mesh_in_place(&mut mesh, &eval);
                    }
                }
            }
            if let Some(pose) = head_model.interpolate_tag_pose("tag_mouth", f0, f1, frac) {
                let mouth_tf = tag_pose_to_bevy(&pose);
                for &acc_ent in &preview.mouth_accessories {
                    if let Ok(mut tf) = acc_transforms.get_mut(acc_ent) {
                        *tf = mouth_tf;
                    }
                }
            }
        }
    }
}

/// Displays the rendered 3D HUD head image inside `HudPortraitFrame` when ready, otherwise falls
/// back to the 2D class icon. When the 3D head is visible, clears the portrait frame's box
/// background/border so the 3D head floats cleanly like stock W:ET (`14_ingame_hud_alive.png`).
#[allow(clippy::type_complexity)]
pub fn sync_hud_head_portrait_node_system(
    preview: Res<HudHeadPreview>,
    mut initialized: Local<bool>,
    mut portrait_nodes: Query<(&mut ImageNode, &mut Visibility), With<HudHeadPortraitImage>>,
    mut fallbacks: Query<
        &mut Visibility,
        (
            With<HudPortraitClassFallback>,
            Without<HudHeadPortraitImage>,
        ),
    >,
    mut frames: Query<
        (&mut BackgroundColor, &mut BorderColor),
        With<crate::ui::hud::HudPortraitFrame>,
    >,
) {
    if *initialized && !preview.is_changed() {
        return;
    }
    *initialized = true;
    let active_image = preview.rig_ready.then(|| preview.image.clone()).flatten();
    let head_visible = active_image.is_some();
    for (mut img_node, mut vis) in &mut portrait_nodes {
        if let Some(ref handle) = active_image {
            if img_node.image != *handle {
                img_node.image = handle.clone();
            }
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    let fallback_vis = visible_if(!head_visible);
    for mut vis in &mut fallbacks {
        vis.set_if_neq(fallback_vis);
    }
    for (mut bg, mut border) in &mut frames {
        let (desired_bg, desired_border) = if head_visible {
            (Color::NONE, Color::NONE)
        } else {
            (crate::ui::theme::HUD_BG, crate::ui::theme::HUD_BORDER)
        };
        if bg.0 != desired_bg {
            bg.0 = desired_bg;
        }
        if border.top != desired_border {
            border.set_all(desired_border);
        }
    }
}

fn hud_head_preview_changed(preview: Res<HudHeadPreview>) -> bool {
    preview.is_changed()
}

/// Bevy plugin for the 3D HUD character head portrait.
pub struct HudHeadPlugin;

impl Plugin for HudHeadPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<HudHeadPreview>().add_systems(
            Update,
            (
                tick_hud_head_system,
                sync_hud_head_system.run_if(hud_head_needs_sync),
                sync_hud_head_portrait_node_system.run_if(hud_head_preview_changed),
            )
                .chain(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stock_hud_head_anims_and_selects_idle_damaged_pain() {
        let sample = "\
// Base head anim
148\t40\t8\t40 // HD_IDLE1
63\t5\t10\t0  // HD_IDLE2
68\t13\t10\t0 // HD_IDLE3
5\t46\t10\t41 // HD_IDLE4
80\t27\t10\t0 // HD_IDLE5
107\t25\t10\t0 // HD_IDLE6
131\t18\t5\t0 // HD_IDLE7
178\t2\t10\t0 // HD_IDLE8
203\t50\t10\t50 // HD_DAMAGED_IDLE1
253\t75\t10\t0
238\t37\t10\t0
68\t13\t10\t0
131\t18\t5\t0
51\t9\t30\t2
59\t6\t20\t0
191\t7\t15\t0 // HD_PAIN 1
";
        let clips = parse_hud_head_anims(sample);
        assert_eq!(clips.len(), 16);
        assert_eq!(clips[0].first, 148);
        assert_eq!(clips[8].first, 203);
        assert_eq!(clips[15].first, 191);

        let (idle_f0, _, _) = select_hud_head_frame(&clips, 401, 100, 0.0, 0.0);
        assert_eq!(idle_f0, 148);

        let (dmg_f0, _, _) = select_hud_head_frame(&clips, 401, 25, 0.0, 0.0);
        assert_eq!(dmg_f0, 203);

        let (pain_f0, _, _) = select_hud_head_frame(&clips, 401, 80, 0.5, 0.0);
        assert_eq!(pain_f0, 191);
    }

    #[test]
    fn hud_head_key_skips_spectators() {
        let mut hud = HudViewModel {
            team: Team::Allies,
            player_class: PlayerClass::Medic,
            rank: 3,
            ..HudViewModel::default()
        };
        let key = hud_head_key(&hud).expect("allied medic");
        assert_eq!(key.char_path, "characters/temperate/allied/medic.char");
        assert_eq!(key.rank, 3);

        hud.team = Team::Spectator;
        assert_eq!(hud_head_key(&hud), None);
    }

    #[test]
    fn hud_head_framing_expands_for_tall_hats() {
        let (stock_cz, stock_dist) = hud_head_camera_framing(
            glam::Vec3::new(-4.8, -4.4, -2.8),
            glam::Vec3::new(6.0, 4.5, 11.4),
        );
        let (hat_cz, hat_dist) = hud_head_camera_framing(
            glam::Vec3::new(-8.5, -4.5, -2.8),
            glam::Vec3::new(5.5, 4.6, 15.2),
        );
        assert!(hat_cz > stock_cz, "tall hat shifts camera look_at up");
        assert!(hat_dist > stock_dist, "tall hat pulls camera back");
        let tan_y = (HUD_HEAD_FOV_Y_DEG * 0.5).to_radians().tan();
        assert!(
            hat_cz + hat_dist * tan_y > 15.2,
            "hat top fits inside vertical frustum"
        );
        assert!(
            hat_cz - hat_dist * tan_y < -2.8,
            "neck bottom fits inside vertical frustum"
        );
    }
}
