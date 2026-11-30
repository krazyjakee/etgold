//! W:ET skies (#38) and sky portals (#66).
//!
//! - [`SkyMaterial`] (`q3_sky.wgsl`) renders the map's sky shader analytically from the view
//!   direction: `skyParms` farbox (6 faces packed into a 3×2 atlas), curved cloud-dome stages
//!   with their `tcMod scale/scroll/transform`, `blendFunc` and `rgbGen`, `skyfogvars` fog and
//!   `r_fastsky`. A huge inward-facing cube follows the camera, so world geometry always
//!   occludes it; sky BSP faces of the map's main sky shader stay skipped. The main view's sky
//!   idles while no sky cluster is in its PVS (ET only draws the sky for visible sky polygons).
//! - Per-surface skies (#282): every other sky shader is drawn on its own BSP sky faces (e.g. a
//!   skybox room's sky next to the world sky), with the same material. Their vertices are
//!   pushed out along the view rays ([`SKY_FLAG_RADIAL`]), so like ET's `glDepthRange(1, 1)`
//!   sky they never hide geometry in front of the face, yet win over the cube where visible.
//!   ET draws the sky at the far plane, so sky brushes do not occlude geometry behind them
//!   either (the issue's "occlusion" wording; ETGold follows `tr_sky.c`).
//! - Multiview PIPs (#207) draw a view-centred cube ([`SKY_FLAG_VIEW_CENTRED`],
//!   [`SKY_MULTIVIEW_LAYER`]) with the plain sky shader instead of the main view's (portal) sky.
//! - Sky portals: a `props_skyportal` entity (offline) or `CS_SKYBOXORG` (server) enables a
//!   [`SkyPortalCamera`] rendering the portal scene from the portal origin with the main view's
//!   rotation into a half-resolution image (HDR unless the preset is SDR), which the main sky
//!   samples in screen space. The portal camera only renders [`SKY_PORTAL_SCENE_LAYER`] (the
//!   world content its own PVS reaches, see `pvs_visibility_system`), casts no sun shadow
//!   cascades and idles while no sky surface is in the main view's PVS (#207).
//!
//! Bridge API (#41): the [`SkyPortalState`] resource —
//! [`SkyPortalState::set_from_configstring`] for `CS_SKYBOXORG` (= 19), and
//! [`SkyPortalState::clear_server`] on disconnect.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::camera::{Hdr, RenderTarget};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::pbr::{DistanceFog, FogFalloff};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, ShaderType, TextureDimension, TextureFormat, TextureUsages,
};
use bevy::shader::ShaderRef;
use bevy::window::PrimaryWindow;
use etgold_bsp::{BspEntity, BspMap};
use etgold_shader::sky::{SKYBOX_SUFFIXES, skybox_atlas_cell, skybox_face_paths};
use etgold_shader::{AlphaGen, MapSource, RgbGen, ShaderDef, ShaderLibrary, ShaderStage};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::bsp_loader::{
    LoadedMapAssets, MapVfsResource, StagedImages, TextureCache, decode_rgba_from_vfs,
};
use super::coords::et_to_bevy_pos;
use super::image_quality::{RenderCvarState, TextureLoadFlags, build_texture_image};
use super::lighting::MapEntity;
use super::material::{
    Q3_LAYER_ACTIVE, Q3StageLayerUniform, build_stage_layer, is_cpu_wave, stage_color_mod,
    stage_gpu_waves,
};

/// Stable handle of the embedded `q3_sky.wgsl` shader.
pub const Q3_SKY_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001102");

/// Embedded sky shader source (WESL).
pub const Q3_SKY_SHADER_SOURCE: &str = include_str!("../../assets/shaders/q3_sky.wgsl");

/// Number of sky shader stages composited on the cloud dome.
pub const SKY_MAX_LAYERS: usize = 3;
/// Sky flag: a farbox atlas is bound.
pub const SKY_FLAG_FARBOX: u32 = 1 << 0;
/// Sky flag: show the sky-portal render instead of the sky.
pub const SKY_FLAG_PORTAL: u32 = 1 << 1;
/// Sky flag: `r_fastsky` flat colour.
pub const SKY_FLAG_FAST: u32 = 1 << 2;
/// Sky flag: `skyfogvars` fog.
pub const SKY_FLAG_FOG: u32 = 1 << 3;
/// Sky flag: opt-in Visual Lab (`#201`) atmospheric horizon blending & `q3map_sun` halo.
pub const SKY_FLAG_EXP_ATMOSPHERE: u32 = 1 << 4;
/// Sky flag: in-shader `r_gamma` / `r_intensity` grading for SDR (Classic) cameras, matching
/// `Q3_FLAG_SDR_GRADING` on world surfaces (#208, [`RenderSettings::sdr_shader_grading`]).
///
/// [`RenderSettings::sdr_shader_grading`]: super::presets::RenderSettings::sdr_shader_grading
pub const SKY_FLAG_SDR_GRADING: u32 = 1 << 5;
/// `skyParms` nearbox (inner box) composited over the cloud layers (`DrawSkyBoxInner`, #282).
pub const SKY_FLAG_NEARBOX: u32 = 1 << 6;
/// Vertex placement of BSP sky faces (#282): vertices are pushed out along their view rays to at
/// least [`SKY_FACE_RADIUS`], keeping the face's screen coverage while never drawing nearer than
/// the face (ET's sky never occludes, `glDepthRange(1, 1)`) and staying in front of the cube.
pub const SKY_FLAG_RADIAL: u32 = 1 << 7;
/// Vertex placement of the multiview sky cube (#207): the unit cube is centred on the current
/// view at [`SKY_VIEW_RADIUS`], so one cube serves every PIP camera.
pub const SKY_FLAG_VIEW_CENTRED: u32 = 1 << 8;
/// Sky flag: initialize sky colour to `sky.fog.rgb` instead of black when the sky shader has
/// no farbox, nearbox, active cloud stages, or `skyfogvars` (e.g. stock `railgun`'s
/// `textures/mp_railgun/sky`), matching W:ET's `RB_BeginDrawingView` clearing to the active
/// global fog colour.
pub const SKY_FLAG_CLEAR_FOG: u32 = 1 << 9;
/// Sky flag: render a detailed procedural lunar disc (maria, craters, limb darkening, star
/// occlusion, and cool lunar corona) instead of a flat solar halo on night/moonlit maps.
pub const SKY_FLAG_MOON: u32 = 1 << 10;

/// Render layer of the main view's sky (seen only by non-portal cameras).
pub const SKY_MAIN_LAYER: usize = 21;
/// Render layer of the portal scene's sky (seen only by the portal camera).
pub const SKY_PORTAL_LAYER: usize = 22;
/// Render layer of world content inside the sky portal camera's PVS (#207).
pub const SKY_PORTAL_SCENE_LAYER: usize = 23;
/// Render layer of the multiview PIP cameras' sky (#207).
pub const SKY_MULTIVIEW_LAYER: usize = 25;

/// Portal render target scale relative to the window's physical size (#207).
pub const SKY_PORTAL_TARGET_SCALE: f32 = 0.5;
/// Largest portal render target (`1920×1080`, i.e. a 4K window renders the portal at 1080p).
pub const SKY_PORTAL_TARGET_MAX: UVec2 = UVec2::new(1920, 1080);

/// Half extent of the camera-following sky cube (inside the infinite reverse-Z frustum and
/// beyond any stock map's playable distance).
pub const SKY_CUBE_HALF_EXTENT: f32 = 24_000.0;

/// Minimum view distance of [`SKY_FLAG_RADIAL`] sky-face vertices (inside the sky cube, whose
/// nearest point is [`SKY_CUBE_HALF_EXTENT`] away). Mirrored in `q3_sky.wgsl`.
pub const SKY_FACE_RADIUS: f32 = SKY_CUBE_HALF_EXTENT * 0.95;

/// View distance of [`SKY_FLAG_VIEW_CENTRED`] cube corners (its face centres stay beyond any
/// stock map's extent). Mirrored in `q3_sky.wgsl`.
pub const SKY_VIEW_RADIUS: f32 = 200_000.0;

// Face skies stay in front of the cube; the view-centred cube's face centres
// (`SKY_VIEW_RADIUS / sqrt(3)`) stay beyond any map coordinate.
const _: () = assert!(SKY_FACE_RADIUS < SKY_CUBE_HALF_EXTENT);
const _: () = assert!(SKY_VIEW_RADIUS * 0.57 > 65_536.0);

/// Largest farbox face edge kept in the atlas.
const MAX_FARBOX_FACE: u32 = 1024;

/// Settle delay (seconds) before recreating the sky-portal render target after a window resize
/// so drag-resizing doesn't reallocate GPU targets and despawn/respawn the camera every frame
/// (#365).
const SKY_PORTAL_RESIZE_DEBOUNCE_SECS: f64 = 0.15;

/// GPU parameters of [`SkyMaterial`] (mirrors `SkyUniform` in `q3_sky.wgsl`).
#[derive(Clone, Copy, Debug, Reflect, ShaderType)]
pub struct SkyUniform {
    /// `x` = time (s), `y` = cloud height, `z` = farbox texel inset, `w` = layer count.
    pub params: Vec4,
    /// `rgb` = `skyfogvars` / fast-sky colour (linear), `a` = `skyfogvars` density.
    pub fog: Vec4,
    /// `SKY_FLAG_*`.
    pub flags: u32,
    /// Padding.
    pub _pad0: u32,
    /// Padding.
    pub _pad1: u32,
    /// Padding.
    pub _pad2: u32,
    /// Cloud-dome stage layers.
    pub layers: [Q3StageLayerUniform; SKY_MAX_LAYERS],
    /// Visual Lab (`#201`): `xyz` = ET Z-up direction toward `q3map_sun`, `w` = halo strength (`0` = hidden).
    pub exp_sun: Vec4,
    /// Visual Lab (`#201`): `rgb` = linear horizon/fog colour, `a` = blend strength (`0..1`).
    pub exp_horizon: Vec4,
    /// Visual Lab (`#201`): `rgb` = linear sun halo tint, `a` = nearbox half-texel inset
    /// (`0.0` when no nearbox, #365).
    pub exp_sun_color: Vec4,
    /// `Q3_WAVE_*` codes per cloud layer (`xyz`): bits `0..4` = `rgbGen` function, bits `4..8`
    /// = `alphaGen` function, evaluated on the GPU from `globals.time` (#203).
    pub wave_funcs: UVec4,
    /// GPU `rgbGen wave` generators `(base, amplitude, phase, freq)` per cloud layer.
    pub rgb_waves: [Vec4; SKY_MAX_LAYERS],
    /// GPU `alphaGen wave` generators per cloud layer.
    pub alpha_waves: [Vec4; SKY_MAX_LAYERS],
}

impl Default for SkyUniform {
    fn default() -> Self {
        Self {
            params: Vec4::new(-1.0, 128.0, 0.0, 0.0),
            fog: Vec4::ZERO,
            flags: 0,
            _pad0: 0,
            _pad1: 0,
            _pad2: 0,
            layers: [Q3StageLayerUniform::default(); SKY_MAX_LAYERS],
            exp_sun: Vec4::new(0.45, 0.35, 0.82, 0.0),
            exp_horizon: Vec4::ZERO,
            exp_sun_color: Vec4::new(1.0, 1.0, 1.0, 0.0),
            wave_funcs: UVec4::ZERO,
            rgb_waves: [Vec4::ZERO; SKY_MAX_LAYERS],
            alpha_waves: [Vec4::ZERO; SKY_MAX_LAYERS],
        }
    }
}

/// Material drawing a W:ET sky shader (see module docs).
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct SkyMaterial {
    /// Sky parameters.
    #[uniform(0)]
    pub params: SkyUniform,
    /// 3×2 farbox atlas (`_rt _bk _lf` / `_ft _up _dn`).
    #[texture(1)]
    #[sampler(2)]
    pub farbox: Option<Handle<Image>>,
    /// Cloud stage 0 texture.
    #[texture(3)]
    #[sampler(4)]
    pub layer0: Option<Handle<Image>>,
    /// Cloud stage 1 texture.
    #[texture(5)]
    #[sampler(6)]
    pub layer1: Option<Handle<Image>>,
    /// Cloud stage 2 texture.
    #[texture(7)]
    #[sampler(8)]
    pub layer2: Option<Handle<Image>>,
    /// Sky-portal camera render (portal mode only).
    #[texture(9)]
    #[sampler(10)]
    pub portal: Option<Handle<Image>>,
    /// 3×2 `skyParms` nearbox atlas (transparent where faces are missing, #282).
    #[texture(11)]
    #[sampler(12)]
    pub nearbox: Option<Handle<Image>>,
}

impl Material for SkyMaterial {
    fn vertex_shader() -> ShaderRef {
        Q3_SKY_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        Q3_SKY_SHADER_HANDLE.into()
    }

    // `Mask` moves the sky into the `AlphaMask3d` phase, which Bevy draws after every
    // `Opaque3d` item in the main opaque pass: world geometry is already in the depth buffer,
    // so occluded sky pixels fail early-Z instead of being shaded (#213). The sky shader never
    // discards, so the output is unchanged.
    fn alpha_mode(&self) -> AlphaMode {
        AlphaMode::Mask(0.0)
    }

    // The sky must never write depth in a prepass (it would occlude the world) nor cast
    // shadows.
    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// Whether a BSP shader entry (`def` = its script) is a drawn sky shader.
fn is_drawn_sky_shader(def: &ShaderDef, bsp_shader: &etgold_bsp::BspShader) -> bool {
    const SURF_SKY: i32 = 0x4;
    let is_sky = def.sky_parms.is_some()
        || (def.is_sky() && !def.stages.is_empty())
        || (bsp_shader.surface_flags & SURF_SKY) != 0;
    is_sky && !(def.is_nodraw() && def.sky_parms.is_none())
}

/// Picks the map's sky shader: the sky shader used by the most worldspawn faces.
#[must_use]
pub fn select_sky_shader(bsp: &BspMap, shaders: &ShaderLibrary) -> Option<ShaderDef> {
    let mut counts: HashMap<usize, usize> = HashMap::new();
    for face in &bsp.faces {
        if let Ok(idx) = usize::try_from(face.shader_num) {
            *counts.entry(idx).or_default() += 1;
        }
    }
    // Only scripted shaders can be skies (a synthesized default never has `skyParms`, sky
    // stages or a library entry), so look them up without building defaults (#211).
    let mut best: Option<(usize, &ShaderDef)> = None;
    for (idx, bsp_shader) in bsp.shaders.iter().enumerate() {
        let Some(def) = shaders.get(&bsp_shader.name) else {
            continue;
        };
        if !is_drawn_sky_shader(def, bsp_shader) {
            continue;
        }
        let n = counts.get(&idx).copied().unwrap_or(0);
        if best.as_ref().is_none_or(|(c, _)| n > *c) {
            best = Some((n, def));
        }
    }
    best.map(|(_, def)| def.clone())
}

/// Worldspawn sky faces of every drawn sky shader other than `primary` (the camera-following
/// cube's shader), grouped per shader in BSP shader order (#282). ET draws each sky shader on its
/// own visible sky polygons (`RB_StageIteratorSky` per shader batch), so maps mixing sky shaders
/// (e.g. a main-world sky and a skybox-room sky) keep both.
#[must_use]
pub fn secondary_sky_faces(
    bsp: &BspMap,
    shaders: &ShaderLibrary,
    primary: &str,
) -> Vec<(ShaderDef, Vec<usize>)> {
    let world = bsp.models.first().map_or(0..bsp.faces.len(), |m| {
        let first = usize::try_from(m.first_face).unwrap_or(0);
        let count = usize::try_from(m.num_faces).unwrap_or(0);
        first.min(bsp.faces.len())..(first + count).min(bsp.faces.len())
    });
    let mut groups: Vec<(usize, ShaderDef, Vec<usize>)> = Vec::new();
    for face_idx in world {
        let face = &bsp.faces[face_idx];
        if face.face_type == etgold_bsp::FaceType::Flare || face.num_verts <= 0 {
            continue;
        }
        let Some((shader_idx, bsp_shader)) = usize::try_from(face.shader_num)
            .ok()
            .and_then(|i| bsp.shaders.get(i).map(|sh| (i, sh)))
        else {
            continue;
        };
        if bsp_shader.name.eq_ignore_ascii_case(primary) {
            continue;
        }
        if let Some((_, _, faces)) = groups.iter_mut().find(|(i, ..)| *i == shader_idx) {
            faces.push(face_idx);
            continue;
        }
        let Some(def) = shaders.get(&bsp_shader.name) else {
            continue;
        };
        if is_drawn_sky_shader(def, bsp_shader) && !def.name.eq_ignore_ascii_case(primary) {
            groups.push((shader_idx, def.clone(), vec![face_idx]));
        }
    }
    groups.sort_by_key(|(i, ..)| *i);
    groups
        .into_iter()
        .map(|(_, def, faces)| (def, faces))
        .collect()
}

/// Triangle mesh of BSP faces `faces` in Bevy space (positions only; patches tessellated), or
/// `None` without triangles.
#[must_use]
pub fn sky_faces_mesh(bsp: &BspMap, faces: &[usize]) -> Option<Mesh> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    for face in faces.iter().filter_map(|&i| bsp.faces.get(i)) {
        let (Ok(first), Ok(count)) = (
            usize::try_from(face.first_vert),
            usize::try_from(face.num_verts),
        ) else {
            continue;
        };
        let Some(verts) = bsp.draw_verts.get(first..first + count) else {
            continue;
        };
        let base = positions.len() as u32;
        if face.face_type == etgold_bsp::FaceType::Patch {
            let (Ok(w), Ok(h)) = (
                usize::try_from(face.patch_width),
                usize::try_from(face.patch_height),
            ) else {
                continue;
            };
            let Ok(patch) = etgold_bsp::patch::tessellate_patch_adaptive(
                verts,
                w,
                h,
                etgold_bsp::patch::DEFAULT_PATCH_SUBDIVISIONS,
            ) else {
                continue;
            };
            positions.extend(
                patch
                    .vertices
                    .iter()
                    .map(|v| et_to_bevy_pos(v.position).to_array()),
            );
            indices.extend(patch.indices.iter().map(|i| base + i));
            continue;
        }
        let (Ok(first_index), Ok(num_indexes)) = (
            usize::try_from(face.first_index),
            usize::try_from(face.num_indexes),
        ) else {
            continue;
        };
        let Some(idx) = bsp.draw_indexes.get(first_index..first_index + num_indexes) else {
            continue;
        };
        if idx
            .iter()
            .any(|&i| usize::try_from(i).map_or(true, |i| i >= count))
        {
            continue;
        }
        positions.extend(verts.iter().map(|v| et_to_bevy_pos(v.position).to_array()));
        indices.extend(idx.iter().map(|&i| base + i as u32));
    }
    if indices.is_empty() {
        return None;
    }
    Some(
        Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
        .with_inserted_indices(Indices::U32(indices)),
    )
}

/// Farbox atlas and decoded faces of a map's sky, decoded by the background map load (#211)
/// and consumed by [`spawn_map_sky_system`] and Visual Lab IBL synthesis instead of decoding
/// the six faces twice on the main thread.
#[derive(Resource, Debug, Default)]
pub struct PrefetchedSkyFarbox {
    /// `skyParms` farbox base the atlas was built from.
    pub base: String,
    /// 3×2 atlas (`None` when every face is missing).
    pub atlas: Option<RgbaImage>,
    /// Individual faces in [`SKYBOX_SUFFIXES`] order for Visual Lab IBL probe synthesis.
    pub faces: Option<[Option<RgbaImage>; 6]>,
}

/// Decodes the farbox atlas and cloud-layer textures of `bsp`'s sky shader (worker side of
/// [`PrefetchedSkyFarbox`], #211); the cloud textures land in `textures`.
pub fn prefetch_sky_farbox(
    bsp: &BspMap,
    shaders: &ShaderLibrary,
    vfs: &Vfs,
    textures: &mut TextureCache,
    images: &mut StagedImages,
) -> Option<PrefetchedSkyFarbox> {
    let def = select_sky_shader(bsp, shaders)?;
    let flags = TextureLoadFlags {
        allow_picmip: !def.no_picmip,
        mipmaps: !def.no_mipmaps,
    };
    for stage in sky_cloud_stages(&def) {
        let clamped = matches!(stage.map, Some(MapSource::ClampMap(_)));
        if let Some(path) = stage.map.as_ref().and_then(MapSource::primary_texture) {
            textures.load_diffuse_if_present(vfs, images, path, clamped, flags);
        }
    }
    let base = def.sky_parms.as_ref()?.farbox.clone()?;
    let paths = skybox_face_paths(&base);
    let faces: [Option<RgbaImage>; 6] =
        std::array::from_fn(|i| decode_rgba_from_vfs(vfs, &paths[i]));
    if faces.iter().all(Option::is_none) {
        tracing::debug!(skybox = %base, suffixes = ?SKYBOX_SUFFIXES, "sky box images missing");
    }
    let atlas = build_farbox_atlas(&faces);
    Some(PrefetchedSkyFarbox {
        base,
        atlas,
        faces: Some(faces),
    })
}

/// Visible cloud-dome stages of a sky shader (texture stages, in draw order).
#[must_use]
pub fn sky_cloud_stages(def: &ShaderDef) -> Vec<&ShaderStage> {
    def.stages
        .iter()
        .filter(|s| {
            matches!(
                s.map,
                Some(MapSource::Map(_) | MapSource::ClampMap(_) | MapSource::AnimMap { .. })
            )
        })
        .take(SKY_MAX_LAYERS)
        .collect()
}

/// Builds the [`SkyUniform`] of a sky shader (time 0, no portal / fast flags).
#[must_use]
pub fn sky_uniform_for_shader(def: &ShaderDef, has_farbox: bool) -> SkyUniform {
    let mut u = SkyUniform::default();
    if let Some(parms) = &def.sky_parms {
        u.params.y = if parms.cloud_height.is_finite() {
            parms.cloud_height.max(1.0)
        } else {
            128.0
        };
    }
    let stages = sky_cloud_stages(def);
    for (i, stage) in stages.iter().enumerate().take(SKY_MAX_LAYERS) {
        u.layers[i] = build_stage_layer(stage, 0.0);
        let (funcs, rgb, alpha) = stage_gpu_waves(stage.rgb_gen, stage.alpha_gen);
        u.wave_funcs[i] = funcs;
        u.rgb_waves[i] = rgb;
        u.alpha_waves[i] = alpha;
    }
    u.params.w = stages.len() as f32;
    if has_farbox {
        u.flags |= SKY_FLAG_FARBOX;
    }
    // `skyfogvars` fogs every sky stage unless the shader is `nofog` and no stage asks for
    // `fog on` (`RB_IterateStagesGeneric` per-stage `isFogged` only matters with `noFog`).
    let fogged = !def.no_fog || def.stages.iter().any(|st| st.fog == Some(true));
    if let Some(fog) = def
        .sky_fog
        .filter(|fog| fogged && fog.color.is_finite() && fog.density.is_finite())
    {
        let rgb = fog.color.clamp(Vec3::ZERO, Vec3::ONE);
        let c = Color::srgb(rgb.x, rgb.y, rgb.z).to_linear();
        u.fog = Vec4::new(c.red, c.green, c.blue, fog.density.clamp(0.0, 1.0));
        u.flags |= SKY_FLAG_FOG;
    }
    u
}

/// Packs six farbox faces (in [`SKYBOX_SUFFIXES`] order) into a 3×2 atlas of square cells.
/// Missing faces are left black; returns `None` if every face is missing.
#[must_use]
pub fn build_farbox_atlas(faces: &[Option<RgbaImage>; 6]) -> Option<RgbaImage> {
    build_skybox_atlas(faces, [0, 0, 0, 255])
}

/// [`build_farbox_atlas`] with missing faces filled with `fill` (transparent for nearboxes).
#[must_use]
pub fn build_skybox_atlas(faces: &[Option<RgbaImage>; 6], fill: [u8; 4]) -> Option<RgbaImage> {
    let cell = faces
        .iter()
        .flatten()
        .map(|f| f.width().max(f.height()))
        .max()?
        .clamp(1, MAX_FARBOX_FACE);
    let mut atlas = RgbaImage::from_pixel(cell * 3, cell * 2, image::Rgba(fill));
    for (idx, face) in faces.iter().enumerate() {
        let Some(face) = face else {
            continue;
        };
        let resized;
        let src = if face.width() == cell && face.height() == cell {
            face
        } else {
            resized =
                image::imageops::resize(face, cell, cell, image::imageops::FilterType::Triangle);
            &resized
        };
        let (col, row) = skybox_atlas_cell(idx);
        image::imageops::replace(
            &mut atlas,
            src,
            i64::from(col * cell),
            i64::from(row * cell),
        );
    }
    Some(atlas)
}

/// An inward-facing cube mesh (front faces visible from inside), half extent `1`.
#[must_use]
pub fn inward_cube_mesh() -> Mesh {
    // (outward normal, u, v) with u × v = -normal so corners wind CCW seen from inside.
    let faces = [
        (Vec3::X, Vec3::Z, Vec3::Y),
        (Vec3::NEG_X, Vec3::Y, Vec3::Z),
        (Vec3::Y, Vec3::X, Vec3::Z),
        (Vec3::NEG_Y, Vec3::Z, Vec3::X),
        (Vec3::Z, Vec3::Y, Vec3::X),
        (Vec3::NEG_Z, Vec3::X, Vec3::Y),
    ];
    let mut positions = Vec::with_capacity(24);
    let mut normals = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    for (n, u, v) in faces {
        let base = positions.len() as u32;
        for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            positions.push((n + u * su + v * sv).to_array());
            normals.push((-n).to_array());
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_indices(Indices::U32(indices))
}

// ---------------------------------------------------------------------------------------------
// Sky portals
// ---------------------------------------------------------------------------------------------

/// Fog of the sky-portal view (`FOG_PORTALVIEW`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyPortalFog {
    /// Fog colour (`0..1`).
    pub color: Vec3,
    /// Linear fog start.
    pub near: f32,
    /// Linear fog end.
    pub far: f32,
}

/// One sky portal (`CS_SKYBOXORG` / `props_skyportal`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SkyPortal {
    /// Portal view origin in ET Z-up space.
    pub origin: Vec3,
    /// Portal horizontal FOV in degrees (informational: ET uses the player's FOV).
    pub fov: f32,
    /// Optional portal view fog.
    pub fog: Option<SkyPortalFog>,
}

impl SkyPortal {
    /// Parses `CS_SKYBOXORG` (`"x y z fov isfog r g b near far"`, `CG_ParseSkyBox`). An empty
    /// string disables the portal.
    #[must_use]
    pub fn parse_configstring(configstring: &str) -> Option<Self> {
        let tokens: Vec<&str> = configstring.split_whitespace().collect();
        if tokens.len() < 3 {
            return None;
        }
        let f = |i: usize| -> f32 {
            tokens
                .get(i)
                .and_then(|t| t.parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
        };
        let fov = f(3).trunc();
        let fog = (f(4) as i32 != 0).then(|| SkyPortalFog {
            color: Vec3::new(f(5), f(6), f(7)),
            near: f(8).trunc(),
            far: f(9).trunc(),
        });
        Some(Self {
            origin: Vec3::new(f(0), f(1), f(2)),
            fov: if fov == 0.0 { 90.0 } else { fov },
            fog: fog.filter(|fog| fog.far > fog.near),
        })
    }

    /// Builds the portal from a `props_skyportal` entity (`SP_skyportal` semantics). Rejects
    /// non-finite origins and sanitizes non-finite `fov` / fog parameters (#361).
    #[must_use]
    pub fn from_entity(ent: &BspEntity) -> Option<Self> {
        let origin = ent.origin()?;
        if !origin.is_finite() {
            return None;
        }
        let raw_fov = ent.get_f32("fov").filter(|v| v.is_finite()).unwrap_or(90.0);
        let fov = if raw_fov <= 0.0 {
            90.0
        } else {
            raw_fov.clamp(1.0, 179.0)
        };
        let has_fog = ent.get("fogcolor").is_some()
            || ent.get("fognear").is_some()
            || ent.get("fogfar").is_some();
        let fog = if has_fog {
            let color = if ent.get("fogcolor").is_some() {
                ent.get_vec3("fogcolor")
                    .filter(|c| c.is_finite())
                    .map(|c| c.clamp(Vec3::ZERO, Vec3::ONE))
            } else {
                Some(Vec3::ZERO)
            };
            let near = if ent.get("fognear").is_some() {
                ent.get_f32("fognear")
                    .filter(|v| v.is_finite())
                    .map(|v| v.max(0.0))
            } else {
                Some(0.0)
            };
            let far = if ent.get("fogfar").is_some() {
                ent.get_f32("fogfar").filter(|v| v.is_finite())
            } else {
                Some(300.0)
            };
            match (color, near, far) {
                (Some(color), Some(near), Some(far)) if far > near => {
                    Some(SkyPortalFog { color, near, far })
                }
                _ => None,
            }
        } else {
            None
        };
        Some(Self { origin, fov, fog })
    }
}

/// Sky-portal sources; the server configstring overrides the map entity once received.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct SkyPortalState {
    /// Portal from the loaded BSP's `props_skyportal` entity.
    pub map: Option<SkyPortal>,
    /// Portal from `CS_SKYBOXORG` (`Some(None)` = server says "no portal").
    pub server: Option<Option<SkyPortal>>,
}

impl SkyPortalState {
    /// Applies a `CS_SKYBOXORG` configstring.
    pub fn set_from_configstring(&mut self, configstring: &str) {
        self.server = Some(SkyPortal::parse_configstring(configstring));
    }

    /// Forgets the server portal (disconnect).
    pub fn clear_server(&mut self) {
        self.server = None;
    }

    /// Active portal.
    #[must_use]
    pub fn effective(&self) -> Option<SkyPortal> {
        match self.server {
            Some(server) => server,
            None => self.map,
        }
    }
}

/// Marker of the sky-portal camera.
#[derive(Component, Debug, Clone, Copy)]
pub struct SkyPortalCamera;

/// Which camera draws a [`SkySurface`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkyView {
    /// Main view ([`SKY_MAIN_LAYER`]; shows the sky-portal render in portal mode).
    Main,
    /// Sky-portal camera ([`SKY_PORTAL_LAYER`]): the portal scene's own sky.
    Portal,
    /// Multiview PIP cameras ([`SKY_MULTIVIEW_LAYER`], #207): the plain sky shader.
    Multiview,
}

/// A sky mesh: a sky cube or the BSP sky faces of a secondary sky shader (#282).
#[derive(Component, Debug, Clone)]
pub struct SkySurface {
    /// Camera drawing this sky.
    pub view: SkyView,
    /// `true` for the cubes following their camera ([`SkyView::Main`] / [`SkyView::Portal`]);
    /// BSP sky faces stay in place and the multiview cube is centred in the vertex shader.
    pub follow_camera: bool,
    /// Cloud stages, for per-frame CPU `rgbGen` / `alphaGen` `noise` evaluation (other waves
    /// run on the GPU).
    pub stages: Vec<ShaderStage>,
    /// `animMap` cloud layers and their frames, swapped by [`update_sky_system`] (#282).
    pub anim_frames: Vec<SkyAnimLayer>,
}

/// One `animMap` cloud layer of a [`SkySurface`].
#[derive(Debug, Clone)]
pub struct SkyAnimLayer {
    /// Cloud layer index (`0..SKY_MAX_LAYERS`).
    pub layer: usize,
    /// `animMap` frames per second.
    pub frequency: f32,
    /// Loaded frames.
    pub frames: Vec<Handle<Image>>,
}

/// Runtime sky resources of the loaded map.
#[derive(Resource, Debug, Default)]
pub struct SkyRenderState {
    /// Sky material of the main view.
    pub main_material: Option<Handle<SkyMaterial>>,
    /// Sky material of the portal view.
    pub portal_material: Option<Handle<SkyMaterial>>,
    /// HDR render target of the portal camera.
    pub portal_target: Option<Handle<Image>>,
    /// Size of [`Self::portal_target`].
    pub portal_target_size: UVec2,
    /// Portal camera entity.
    pub portal_camera: Option<Entity>,
    /// Portal fog last applied to the portal camera.
    portal_fog_applied: Option<Option<SkyPortalFog>>,
    /// Whether [`Self::portal_target`] is an HDR (`Rgba16Float`) target.
    portal_target_hdr: bool,
    /// Pending window-resized portal target `(size, first_seen_secs)` for resize debouncing (#365).
    portal_resize_pending: Option<(UVec2, f64)>,
    /// Set by `pvs_visibility_system` while no sky surface is potentially visible from the main
    /// view; the portal camera idles (`Camera::is_active = false`) meanwhile (#207).
    pub sky_pvs_culled: bool,
}

/// Physical size of the sky-portal render target for a `window` of physical size `window`:
/// [`SKY_PORTAL_TARGET_SCALE`] of it, aspect-preserving, capped at [`SKY_PORTAL_TARGET_MAX`].
#[must_use]
pub fn portal_target_size(window: UVec2) -> UVec2 {
    let w = window.x.max(1) as f32;
    let h = window.y.max(1) as f32;
    let scale = SKY_PORTAL_TARGET_SCALE
        .min(SKY_PORTAL_TARGET_MAX.x as f32 / w)
        .min(SKY_PORTAL_TARGET_MAX.y as f32 / h);
    UVec2::new(
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

fn load_farbox(vfs: &Vfs, base: &str) -> Option<RgbaImage> {
    load_skybox_atlas(vfs, base, [0, 0, 0, 255])
}

fn load_skybox_atlas(vfs: &Vfs, base: &str, fill: [u8; 4]) -> Option<RgbaImage> {
    let paths = skybox_face_paths(base);
    let faces: [Option<RgbaImage>; 6] =
        std::array::from_fn(|i| decode_rgba_from_vfs(vfs, &paths[i]));
    if faces.iter().all(Option::is_none) {
        tracing::debug!(skybox = base, suffixes = ?SKYBOX_SUFFIXES, "sky box images missing");
    }
    build_skybox_atlas(&faces, fill)
}

/// GPU image of a 3×2 sky box atlas (clamped, linear, GPU-only) and its half-texel inset.
fn skybox_atlas_image(atlas: &RgbaImage, images: &mut Assets<Image>) -> (Handle<Image>, f32) {
    let cell = (atlas.width() / 3).max(1);
    let mut image = build_texture_image(atlas, TextureFormat::Rgba8UnormSrgb, false);
    // Never read back on the CPU: GPU-only after upload (#204).
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: None,
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    (images.add(image), 0.5 / cell as f32)
}

/// Current frame of an `animMap` stage at `time_sec` (`RB_BindAnimatedImage`:
/// `floor(time * frequency) % frames`).
#[must_use]
pub fn anim_map_frame(time_sec: f32, frequency: f32, frames: usize) -> usize {
    if frames == 0 {
        return 0;
    }
    let index = (time_sec * frequency).floor();
    if !index.is_finite() || index < 0.0 {
        return 0;
    }
    (index as u64 % frames as u64) as usize
}

/// Sky material of one sky shader with its CPU-animated cloud state.
struct BuiltSky {
    material: SkyMaterial,
    stages: Vec<ShaderStage>,
    anim_frames: Vec<SkyAnimLayer>,
}

/// Loads the farbox / nearbox / cloud textures of sky shader `def` into a [`SkyMaterial`].
fn build_sky_material(
    def: &ShaderDef,
    vfs: &Vfs,
    images: &mut Assets<Image>,
    texture_cache: &mut TextureCache,
    prefetched: Option<&mut PrefetchedSkyFarbox>,
) -> BuiltSky {
    let farbox = def
        .sky_parms
        .as_ref()
        .and_then(|p| p.farbox.as_deref())
        .and_then(|base| {
            // Prefer the atlas the background map load decoded (#211).
            match prefetched {
                Some(pre) if pre.base == base => pre.atlas.take(),
                _ => load_farbox(vfs, base),
            }
        })
        .map(|atlas| skybox_atlas_image(&atlas, images));
    // `skyParms` nearbox (`DrawSkyBoxInner`): alpha-blended over the clouds (#282).
    let nearbox = def
        .sky_parms
        .as_ref()
        .and_then(|p| p.nearbox.as_deref())
        .and_then(|base| load_skybox_atlas(vfs, base, [0, 0, 0, 0]))
        .map(|atlas| skybox_atlas_image(&atlas, images));

    let mut params = sky_uniform_for_shader(def, farbox.is_some());
    if let Some((_, inset)) = &nearbox {
        params.flags |= SKY_FLAG_NEARBOX;
        params.exp_sun_color.w = *inset;
    } else {
        params.exp_sun_color.w = 0.0;
    }
    if let Some((_, inset)) = &farbox {
        params.params.z = *inset;
    }
    let flags = TextureLoadFlags {
        allow_picmip: !def.no_picmip,
        mipmaps: !def.no_mipmaps,
    };
    let stages: Vec<ShaderStage> = sky_cloud_stages(def).into_iter().cloned().collect();
    let mut layers: [Option<Handle<Image>>; SKY_MAX_LAYERS] = Default::default();
    let mut anim_frames = Vec::new();
    for (i, (slot, stage)) in layers.iter_mut().zip(stages.iter()).enumerate() {
        let clamped = matches!(stage.map, Some(MapSource::ClampMap(_)));
        // `animMap` cloud layers cycle through every frame (#282).
        if let Some(MapSource::AnimMap { frequency, frames }) = &stage.map
            && frames.len() > 1
        {
            let handles: Option<Vec<Handle<Image>>> = frames
                .iter()
                .map(|path| texture_cache.load_diffuse_if_present(vfs, images, path, false, flags))
                .collect();
            if let Some(handles) = handles {
                anim_frames.push(SkyAnimLayer {
                    layer: i,
                    frequency: *frequency,
                    frames: handles,
                });
            }
        }
        let loaded = stage
            .map
            .as_ref()
            .and_then(MapSource::primary_texture)
            .and_then(|path| {
                texture_cache.load_diffuse_if_present(vfs, images, path, clamped, flags)
            });
        match loaded {
            Some(handle) => *slot = Some(handle),
            // Missing cloud image: drop the stage instead of drawing the checkerboard.
            None => params.layers[i].modes.z &= !Q3_LAYER_ACTIVE,
        }
    }
    let [layer0, layer1, layer2] = layers;
    BuiltSky {
        material: SkyMaterial {
            params,
            farbox: farbox.map(|(h, _)| h),
            layer0,
            layer1,
            layer2,
            portal: None,
            nearbox: nearbox.map(|(h, _)| h),
        },
        stages,
        anim_frames,
    }
}

/// `def` through the active shader remaps (`CS_SHADERSTATE` / `remapShader`, #286).
fn remap_sky_shader(
    def: ShaderDef,
    remaps: Option<&crate::render::shader_remap::ShaderRemapState>,
    shaders: &ShaderLibrary,
) -> ShaderDef {
    let target = remaps.map(|r| r.table.resolve(&def.name).to_owned());
    match target {
        Some(target) if !target.eq_ignore_ascii_case(&def.name) => {
            shaders.get(&target).cloned().unwrap_or(def)
        }
        _ => def,
    }
}

/// Spawns the sky whenever a new BSP is loaded, and rebuilds it when a shader remap
/// (`CS_SHADERSTATE` / `remapShader`) swaps a sky shader (#286):
///
/// - the map's main sky shader ([`select_sky_shader`]) on camera-following cubes for the main
///   and portal views, plus a view-centred cube for the multiview PIPs (#207);
/// - every other sky shader on its own BSP sky faces (#282), per view, so maps mixing sky
///   shaders draw each one where its sky polygons are.
#[allow(clippy::too_many_arguments)]
pub fn spawn_map_sky_system(
    mut commands: Commands,
    loaded_map: Res<LoadedMapAssets>,
    remaps: Option<Res<crate::render::shader_remap::ShaderRemapState>>,
    existing: Query<Entity, With<SkySurface>>,
    mut sky_shader: Local<Option<String>>,
    mut map_sky: Local<Option<(ShaderDef, Vec<(ShaderDef, Vec<usize>)>)>>,
    vfs_res: Option<Res<MapVfsResource>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut sky_materials: ResMut<Assets<SkyMaterial>>,
    mut texture_cache: ResMut<TextureCache>,
    mut sky_state: ResMut<SkyRenderState>,
    mut portal_state: ResMut<SkyPortalState>,
    mut prefetched: Option<ResMut<PrefetchedSkyFarbox>>,
    mut last_bsp: Local<Option<usize>>,
) {
    let remaps_changed = remaps.as_ref().is_some_and(|r| r.is_changed());
    if !loaded_map.is_changed() && !remaps_changed {
        return;
    }
    let (Some(bsp), Some(vfs_res)) = (loaded_map.bsp.as_ref(), vfs_res) else {
        return;
    };
    let ptr = Arc::as_ptr(bsp) as usize;
    let new_map = *last_bsp != Some(ptr);
    if new_map {
        *map_sky = select_sky_shader(bsp, &vfs_res.shaders).map(|primary| {
            let secondary = secondary_sky_faces(bsp, &vfs_res.shaders, &primary.name);
            (primary, secondary)
        });
    }
    // The sky shaders actually drawn: the map's skies, through active remaps.
    let remaps_ref = remaps.as_deref();
    let resolved = map_sky.clone().map(|(primary, secondary)| {
        let primary = remap_sky_shader(primary, remaps_ref, &vfs_res.shaders);
        let secondary: Vec<(ShaderDef, Vec<usize>)> = secondary
            .into_iter()
            .map(|(def, faces)| (remap_sky_shader(def, remaps_ref, &vfs_res.shaders), faces))
            .collect();
        (primary, secondary)
    });
    let resolved_name = resolved.as_ref().map(|(primary, secondary)| {
        let mut key = primary.name.to_ascii_lowercase();
        for (def, _) in secondary {
            key.push('|');
            key.push_str(&def.name.to_ascii_lowercase());
        }
        key
    });
    if !new_map && *sky_shader == resolved_name {
        return;
    }
    *last_bsp = Some(ptr);
    *sky_shader = resolved_name;
    if !new_map {
        // A remap swapped a sky: replace the skies (map entities go with the map anyway).
        for entity in &existing {
            commands.entity(entity).despawn();
        }
    }

    portal_state.map = bsp
        .entities
        .iter()
        .find(|e| {
            e.classname()
                .is_some_and(|c| c.eq_ignore_ascii_case("props_skyportal"))
        })
        .and_then(SkyPortal::from_entity);
    sky_state.main_material = None;
    sky_state.portal_material = None;

    let Some((def, secondary)) = resolved else {
        tracing::info!("map has no sky shader; keeping clear colour");
        return;
    };

    let BuiltSky {
        material,
        stages,
        anim_frames,
    } = build_sky_material(
        &def,
        &vfs_res.vfs,
        &mut images,
        &mut texture_cache,
        prefetched.as_deref_mut(),
    );
    let params = material.params;
    let mut multiview_material = material.clone();
    multiview_material.params.flags |= SKY_FLAG_VIEW_CENTRED;
    let main = sky_materials.add(material.clone());
    let portal = sky_materials.add(material);
    let multiview = sky_materials.add(multiview_material);
    let mesh = meshes.add(inward_cube_mesh());

    for (view, handle, layer) in [
        (SkyView::Main, main.clone(), SKY_MAIN_LAYER),
        (SkyView::Portal, portal.clone(), SKY_PORTAL_LAYER),
        (SkyView::Multiview, multiview, SKY_MULTIVIEW_LAYER),
    ] {
        // The multiview cube is placed around each PIP view by the vertex shader.
        let scale = if view == SkyView::Multiview {
            1.0
        } else {
            SKY_CUBE_HALF_EXTENT
        };
        commands.spawn((
            Name::new(match view {
                SkyView::Main => "Sky",
                SkyView::Portal => "SkyPortalViewSky",
                SkyView::Multiview => "SkyMultiviewSky",
            }),
            MapEntity,
            SkySurface {
                view,
                follow_camera: view != SkyView::Multiview,
                stages: stages.clone(),
                anim_frames: anim_frames.clone(),
            },
            Mesh3d(mesh.clone()),
            MeshMaterial3d(handle),
            Transform::from_scale(Vec3::splat(scale)),
            Visibility::Inherited,
            RenderLayers::layer(layer),
            NoFrustumCulling,
            NotShadowCaster,
            NotShadowReceiver,
        ));
    }

    // Other sky shaders: drawn on their own BSP sky faces (#282).
    let mut secondary_names = Vec::new();
    for (sec_def, faces) in &secondary {
        let Some(face_mesh) = sky_faces_mesh(bsp, faces) else {
            continue;
        };
        let face_mesh = meshes.add(face_mesh);
        let built =
            build_sky_material(sec_def, &vfs_res.vfs, &mut images, &mut texture_cache, None);
        let mut material = built.material;
        material.params.flags |= SKY_FLAG_RADIAL;
        for (view, layer) in [
            (SkyView::Main, SKY_MAIN_LAYER),
            (SkyView::Portal, SKY_PORTAL_LAYER),
            (SkyView::Multiview, SKY_MULTIVIEW_LAYER),
        ] {
            commands.spawn((
                Name::new(format!("SkyFaces {}", sec_def.name)),
                MapEntity,
                SkySurface {
                    view,
                    follow_camera: false,
                    stages: built.stages.clone(),
                    anim_frames: built.anim_frames.clone(),
                },
                Mesh3d(face_mesh.clone()),
                MeshMaterial3d(sky_materials.add(material.clone())),
                Transform::IDENTITY,
                Visibility::Inherited,
                RenderLayers::layer(layer),
                NotShadowCaster,
                NotShadowReceiver,
            ));
        }
        secondary_names.push(sec_def.name.clone());
    }

    sky_state.main_material = Some(main);
    sky_state.portal_material = Some(portal);
    tracing::info!(
        sky = %def.name,
        farbox = (params.flags & SKY_FLAG_FARBOX) != 0,
        cloud_layers = stages.len(),
        cloud_height = params.params.y,
        sky_fog = (params.flags & SKY_FLAG_FOG) != 0,
        portal = portal_state.effective().is_some(),
        face_skies = ?secondary_names,
        "spawned map sky"
    );
}

/// Gives main cameras the [`SKY_MAIN_LAYER`] (in addition to the default layer 0).
pub fn ensure_camera_sky_layers_system(
    mut commands: Commands,
    cameras: Query<
        Entity,
        (
            With<Camera3d>,
            Without<RenderLayers>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    for entity in &cameras {
        commands
            .entity(entity)
            .insert(RenderLayers::from_layers(&[0, SKY_MAIN_LAYER]));
    }
}

fn portal_distance_fog(fog: SkyPortalFog) -> DistanceFog {
    let unit = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let near = if fog.near.is_finite() {
        fog.near.max(0.0)
    } else {
        0.0
    };
    let far = if fog.far.is_finite() {
        fog.far.max(near + 1.0)
    } else {
        near + 300.0
    };
    DistanceFog {
        color: Color::srgb(unit(fog.color.x), unit(fog.color.y), unit(fog.color.z)),
        directional_light_color: Color::NONE,
        directional_light_exponent: 8.0,
        falloff: FogFalloff::Linear {
            start: near,
            end: far,
        },
    }
}

/// Spawns / updates / despawns the sky-portal camera and its render target.
///
/// `PostUpdate`, after every camera writer and before transform propagation (#214): reads the
/// (root) main camera's current-frame `Transform`. Window resize recreation is debounced by
/// [`SKY_PORTAL_RESIZE_DEBOUNCE_SECS`] (#365), and final `Camera::is_active` toggling runs in
/// [`sync_sky_visibility_and_portal_system`] after both PVS and occlusion complete.
#[allow(clippy::too_many_arguments)]
pub fn update_sky_portal_camera_system(
    mut commands: Commands,
    time: Option<Res<Time>>,
    portal_state: Res<SkyPortalState>,
    cvars: Res<RenderCvarState>,
    settings: Option<Res<super::presets::RenderSettings>>,
    map_fog: Option<Res<crate::vfx::MapFogSettings>>,
    occlusion: Option<Res<super::occlusion::WorldViewOcclusion>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    main_cameras: Query<
        (&Transform, &Projection),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut portal_cameras: Query<
        (&mut Transform, &mut Projection),
        (With<SkyPortalCamera>, With<Camera3d>),
    >,
    mut images: ResMut<Assets<Image>>,
    mut state: ResMut<SkyRenderState>,
) {
    let portal = portal_state
        .effective()
        .filter(|_| cvars.sky_portal && !cvars.fast_sky && state.main_material.is_some());
    let Some(portal) = portal else {
        if let Some(entity) = state.portal_camera.take() {
            commands.entity(entity).despawn();
        }
        // Release the (up to 64 MiB) portal render target when leaving a sky-portal map or
        // disabling the portal (#204); it is recreated on demand.
        if state.portal_target.is_some() {
            state.portal_target = None;
            state.portal_target_size = UVec2::ZERO;
        }
        state.portal_resize_pending = None;
        return;
    };
    let Some((main_transform, main_projection)) = main_cameras.iter().next() else {
        return;
    };

    // (Re)create the render target at half the window's physical size (#207). SDR presets
    // (Classic, no colour grading) render the portal straight into an sRGB target. Initial
    // allocation and HDR/SDR switches happen immediately; window drag-resizes debounce (#365).
    let window = windows.iter().next().map_or(UVec2::new(1280, 720), |w| {
        UVec2::new(w.physical_width().max(1), w.physical_height().max(1))
    });
    let size = portal_target_size(window);
    let hdr = settings.as_deref().is_none_or(|s| s.profile().hdr_enabled);
    let needs_immediate_target = state.portal_target.is_none() || state.portal_target_hdr != hdr;
    let needs_resized_target = if needs_immediate_target || state.portal_target_size == size {
        state.portal_resize_pending = None;
        false
    } else if let Some(time) = time.as_deref() {
        let now = time.elapsed_secs_f64();
        match state.portal_resize_pending {
            Some((pending_size, since)) if pending_size == size => {
                if now - since >= SKY_PORTAL_RESIZE_DEBOUNCE_SECS {
                    state.portal_resize_pending = None;
                    true
                } else {
                    false
                }
            }
            _ => {
                state.portal_resize_pending = Some((size, now));
                false
            }
        }
    } else {
        true
    };
    if needs_immediate_target || needs_resized_target {
        let format = if hdr {
            TextureFormat::Rgba16Float
        } else {
            TextureFormat::Rgba8UnormSrgb
        };
        let mut image = Image::new_uninit(
            Extent3d {
                width: size.x,
                height: size.y,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.usage =
            TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT;
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            label: None,
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            ..default()
        });
        let handle = images.add(image);
        state.portal_target = Some(handle);
        state.portal_target_size = size;
        state.portal_target_hdr = hdr;
        state.portal_resize_pending = None;
        if let Some(entity) = state.portal_camera.take() {
            commands.entity(entity).despawn();
        }
    }
    if state.portal_target.is_none() {
        return;
    }

    let transform = Transform::from_translation(et_to_bevy_pos(portal.origin))
        .with_rotation(main_transform.rotation);

    if let Some(entity) = state.portal_camera
        && let Ok((mut cam_tf, mut projection)) = portal_cameras.get_mut(entity)
    {
        if *cam_tf != transform {
            *cam_tf = transform;
        }
        // Follow the main view's FOV / clip planes; the aspect ratio is the portal target's own
        // (Bevy derives it from the scaled target). Compare fields directly without cloning
        // `main_projection` in steady state.
        if let Projection::Perspective(main) = main_projection {
            let needs_update = match &*projection {
                Projection::Perspective(current) => Some(
                    current.fov != main.fov || current.near != main.near || current.far != main.far,
                ),
                _ => None,
            };
            match needs_update {
                Some(false) => {}
                Some(true) => {
                    if let Projection::Perspective(cur_mut) = &mut *projection {
                        cur_mut.fov = main.fov;
                        cur_mut.near = main.near;
                        cur_mut.far = main.far;
                    }
                }
                None => *projection = main_projection.clone(),
            }
        } else if !projections_equal(&projection, main_projection) {
            *projection = main_projection.clone();
        }
        // Keep the portal's own fog (`FOG_PORTALVIEW`), re-applying it after the map fog sync
        // (which targets every camera) changed.
        let map_fog_changed = map_fog.as_ref().is_some_and(|f| f.is_changed());
        if state.portal_fog_applied != Some(portal.fog) || map_fog_changed {
            match portal.fog {
                Some(f) => {
                    commands.entity(entity).insert(portal_distance_fog(f));
                }
                None => {
                    commands.entity(entity).remove::<DistanceFog>();
                }
            }
            state.portal_fog_applied = Some(portal.fog);
        }
        return;
    }

    let Some(target) = state.portal_target.clone() else {
        return;
    };
    let occluded = occlusion.as_deref().is_some_and(|o| o.is_occluded());
    let wanted_active = !state.sky_pvs_culled && !occluded;
    let mut ec = commands.spawn((
        Name::new("SkyPortalCamera"),
        SkyPortalCamera,
        Camera3d::default(),
        Camera {
            order: -1,
            is_active: wanted_active,
            clear_color: ClearColorConfig::Custom(Color::BLACK),
            ..default()
        },
        RenderTarget::Image(target.into()),
        Tonemapping::None,
        DebandDither::Disabled,
        Msaa::Off,
        bevy::render::view::NoIndirectDrawing,
        bevy::light::cluster::ClusterConfig::Single,
        main_projection.clone(),
        transform,
        // Only the portal PVS' world content + the portal sky: no layer 0, so the main map sun
        // (and its CSM cascades) never runs for this view; `multiview` mirrors it unshadowed.
        RenderLayers::from_layers(&[SKY_PORTAL_SCENE_LAYER, SKY_PORTAL_LAYER]),
    ));
    if hdr {
        ec.insert(Hdr);
    }
    if let Some(f) = portal.fog {
        ec.insert(portal_distance_fog(f));
    }
    state.portal_fog_applied = Some(portal.fog);
    state.portal_camera = Some(ec.id());
    tracing::info!(origin = ?portal.origin, "sky portal camera enabled");
}

/// `PostUpdate` (after [`super::bsp_loader::pvs_visibility_system`] and
/// [`super::occlusion::update_world_view_occlusion_system`], before
/// `VisibilitySystems::VisibilityPropagate`): applies this frame's PVS and occlusion state to
/// main-view sky [`Visibility`] and [`SkyPortalCamera`] activation, eliminating the 1-frame
/// black-sky flash when stepping out of an indoor cluster (#365).
pub fn sync_sky_visibility_and_portal_system(
    state: Res<SkyRenderState>,
    occlusion: Option<Res<super::occlusion::WorldViewOcclusion>>,
    mut skies: Query<(&SkySurface, &mut Visibility), Without<Camera3d>>,
    mut portal_cameras: Query<&mut Camera, (With<SkyPortalCamera>, With<Camera3d>)>,
) {
    let wanted_vis = if state.sky_pvs_culled {
        Visibility::Hidden
    } else {
        Visibility::Inherited
    };
    for (surface, mut visibility) in &mut skies {
        if surface.view == SkyView::Main {
            visibility.set_if_neq(wanted_vis);
        }
    }

    let occluded = occlusion.as_deref().is_some_and(|o| o.is_occluded());
    let wanted_active = !state.sky_pvs_culled && !occluded;
    if let Some(entity) = state.portal_camera
        && let Ok(mut camera) = portal_cameras.get_mut(entity)
        && camera.is_active != wanted_active
    {
        camera.is_active = wanted_active;
    }
}

/// Per-frame sky update: follow cameras, CPU `noise` wave stages, `r_fastsky`, portal mode,
/// SDR grading and opt-in Visual Lab (`#201`) horizon blending & `q3map_sun` halo.
///
/// `PostUpdate`, after the portal camera update and before transform propagation (#214): the
/// sky cubes follow the cameras' current-frame `Transform`s (main and portal cameras are root
/// entities).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_sky_system(
    time: Res<Time>,
    cvars: Res<RenderCvarState>,
    state: Res<SkyRenderState>,
    portal_state: Option<Res<SkyPortalState>>,
    visual_lab: Option<Res<super::visual_lab::VisualLabConfig>>,
    cached_vl: Option<Res<super::visual_lab::CachedEffectiveVisualLab>>,
    vl_runtime: Option<Res<super::visual_lab::VisualLabRuntimeAssets>>,
    settings: Option<Res<super::presets::RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    map_fog: Option<Res<crate::vfx::MapFogSettings>>,
    fog_state: Option<Res<super::fog::GlobalFogState>>,
    main_cameras: Query<
        &Transform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    portal_cameras: Query<&Transform, (With<SkyPortalCamera>, With<Camera3d>)>,
    mut skies: Query<
        (&SkySurface, &mut Transform, &MeshMaterial3d<SkyMaterial>),
        Without<Camera3d>,
    >,
    mut materials: ResMut<Assets<SkyMaterial>>,
) {
    let elapsed = time.elapsed_secs();
    let main_pos = main_cameras.iter().next().map(|t| t.translation);
    let portal_pos = portal_cameras.iter().next().map(|t| t.translation);
    let portal_active = state.portal_camera.is_some() && state.portal_target.is_some();

    let sdr_grading = settings
        .as_deref()
        .is_some_and(super::presets::RenderSettings::sdr_shader_grading);
    let eff = cached_vl.as_deref().map_or_else(
        || {
            let preset = settings
                .as_deref()
                .map_or(super::presets::VisualPreset::EtGold, |s| s.preset);
            let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
            visual_lab
                .as_deref()
                .map_or_else(Default::default, |cfg| cfg.effective(preset, map_name))
        },
        |c| c.0,
    );
    let sky_atmo_on = eff.sky_atmosphere;
    let mood = eff.mood_preset;
    let mood_on = mood != super::visual_lab::VisualLabMoodPreset::Map;

    // Active global fog colour in linear space (for stageless/boxless skies like `railgun`
    // and `r_fastsky 1`, matching W:ET `RB_BeginDrawingView` `glClearColor(fog)`).
    let main_fog_linear = map_fog
        .as_deref()
        .and_then(|m| m.fog.as_ref())
        .map(|f| {
            let c = f.color.to_linear();
            Vec4::new(c.red, c.green, c.blue, 1.0)
        })
        .or_else(|| {
            fog_state.as_deref().and_then(|fs| {
                let mut spec = fs.effective()?;
                if !(fs.underwater && fs.water.is_some()) && mood_on {
                    spec.color = super::visual_lab::mood::apply_mood_to_fog_color(spec.color, mood);
                }
                let c = Color::srgb(
                    spec.color.x.clamp(0.0, 1.0),
                    spec.color.y.clamp(0.0, 1.0),
                    spec.color.z.clamp(0.0, 1.0),
                )
                .to_linear();
                Some(Vec4::new(c.red, c.green, c.blue, 1.0))
            })
        });
    let portal_fog_linear = portal_state
        .as_deref()
        .and_then(SkyPortalState::effective)
        .and_then(|p| p.fog)
        .map(|f| {
            let c = Color::srgb(
                f.color.x.clamp(0.0, 1.0),
                f.color.y.clamp(0.0, 1.0),
                f.color.z.clamp(0.0, 1.0),
            )
            .to_linear();
            Vec4::new(c.red, c.green, c.blue, 1.0)
        });

    for (surface, mut transform, material) in &mut skies {
        let portal_view = surface.view == SkyView::Portal;
        let main_view = surface.view == SkyView::Main;
        if portal_view && !portal_active {
            continue;
        }
        let follow = match surface.view {
            _ if !surface.follow_camera => None,
            SkyView::Portal => portal_pos,
            _ => main_pos,
        };
        if let Some(pos) = follow
            && transform.translation != pos
        {
            transform.translation = pos;
        }

        let Some(mat_ref) = materials.get(&material.0) else {
            continue;
        };
        let p_ref = &mat_ref.params;
        let mut new_flags = p_ref.flags;
        set_flag(&mut new_flags, SKY_FLAG_FAST, cvars.fast_sky);
        let portal_mode = main_view && portal_active && !cvars.fast_sky;
        set_flag(&mut new_flags, SKY_FLAG_PORTAL, portal_mode);
        let atmo_active = sky_atmo_on && !portal_mode && !cvars.fast_sky && main_view;
        let mood_horizon_active = mood_on && !portal_mode && !cvars.fast_sky && main_view;
        set_flag(
            &mut new_flags,
            SKY_FLAG_EXP_ATMOSPHERE,
            atmo_active || mood_horizon_active,
        );
        let is_moon_sky = atmo_active
            && (mood == super::visual_lab::VisualLabMoodPreset::Moonlit
                || vl_runtime.as_deref().is_some_and(|r| r.sun_is_moon));
        set_flag(&mut new_flags, SKY_FLAG_MOON, is_moon_sky);
        set_flag(&mut new_flags, SKY_FLAG_SDR_GRADING, sdr_grading);

        let view_fog_linear = if portal_view {
            portal_fog_linear
        } else {
            main_fog_linear
        };
        let has_sky_fog = (p_ref.flags & SKY_FLAG_FOG) != 0;
        let has_sky_content = (p_ref.flags & (SKY_FLAG_FARBOX | SKY_FLAG_NEARBOX)) != 0
            || (p_ref.params.w > 0.5
                && p_ref
                    .layers
                    .iter()
                    .any(|l| (l.modes.z & Q3_LAYER_ACTIVE) != 0));
        let clear_fog = !has_sky_fog
            && !has_sky_content
            && !portal_mode
            && !cvars.fast_sky
            && view_fog_linear.is_some();
        set_flag(&mut new_flags, SKY_FLAG_CLEAR_FOG, clear_fog);

        let new_fog = if has_sky_fog {
            p_ref.fog
        } else if clear_fog || cvars.fast_sky {
            view_fog_linear.unwrap_or(Vec4::ZERO)
        } else {
            Vec4::ZERO
        };
        let (new_exp_sun, new_exp_horizon, new_exp_sun_col) = if atmo_active || mood_horizon_active
        {
            let rt = vl_runtime.as_deref();
            let map_fog = fog_state
                .as_deref()
                .and_then(super::fog::GlobalFogState::effective);
            // Derive horizon haze from map fogvars / skyfogvars / farbox edge — never hardcoded blue.
            let base_horizon_rgb = map_fog
                .map(|f| {
                    let lin = Color::srgb(f.color.x, f.color.y, f.color.z).to_linear();
                    Vec3::new(lin.red, lin.green, lin.blue)
                })
                .or_else(|| {
                    ((p_ref.flags & SKY_FLAG_FOG) != 0).then_some(Vec3::new(
                        p_ref.fog.x,
                        p_ref.fog.y,
                        p_ref.fog.z,
                    ))
                })
                .or_else(|| rt.map(|r| r.sky_horizon_tint))
                .unwrap_or(Vec3::splat(0.25));
            let horizon_rgb =
                super::visual_lab::mood::apply_mood_to_sky_horizon(base_horizon_rgb, mood);

            if atmo_active {
                let (sun_dir, sun_w, base_sun_col) = match rt {
                    Some(r) if r.has_sun => (r.sun_dir_et, 1.0_f32, r.sun_color_linear),
                    Some(r) => (r.sun_dir_et, 0.0_f32, r.sun_color_linear),
                    None => (Vec3::new(0.45, 0.35, 0.82), 0.0_f32, Vec3::ONE),
                };
                let sun_col = super::visual_lab::mood::mood_params(mood)
                    .map_or(base_sun_col, |p| base_sun_col * p.sun_color_tint);
                let horizon_strength = if map_fog.is_some() { 0.78 } else { 0.38 };
                (
                    Vec4::new(sun_dir.x, sun_dir.y, sun_dir.z, sun_w),
                    Vec4::new(
                        horizon_rgb.x,
                        horizon_rgb.y,
                        horizon_rgb.z,
                        horizon_strength,
                    ),
                    Vec4::new(sun_col.x, sun_col.y, sun_col.z, p_ref.exp_sun_color.w),
                )
            } else {
                // #315: Mood horizon tint active without `r_expSkyAtmosphere` (no sun halo).
                let horizon_strength = if map_fog.is_some() { 0.52 } else { 0.42 };
                (
                    Vec4::new(p_ref.exp_sun.x, p_ref.exp_sun.y, p_ref.exp_sun.z, 0.0),
                    Vec4::new(
                        horizon_rgb.x,
                        horizon_rgb.y,
                        horizon_rgb.z,
                        horizon_strength,
                    ),
                    p_ref.exp_sun_color,
                )
            }
        } else {
            (
                Vec4::new(p_ref.exp_sun.x, p_ref.exp_sun.y, p_ref.exp_sun.z, 0.0),
                Vec4::ZERO,
                p_ref.exp_sun_color,
            )
        };

        let portal_tex = if portal_mode {
            state.portal_target.as_ref()
        } else {
            None
        };
        let portal_changed = mat_ref.portal.as_ref() != portal_tex;

        let mut new_colors: [Option<Vec4>; SKY_MAX_LAYERS] = [None; SKY_MAX_LAYERS];
        let mut color_changed = false;
        for (i, stage) in surface.stages.iter().enumerate().take(SKY_MAX_LAYERS) {
            // Only `noise` waves stay on the CPU; the others run in `q3_sky.wgsl` (#203).
            if matches!(stage.rgb_gen, RgbGen::Wave(w) if is_cpu_wave(&w))
                || matches!(stage.alpha_gen, AlphaGen::Wave(w) if is_cpu_wave(&w))
            {
                let c = stage_color_mod(stage, elapsed);
                if c != p_ref.layers[i].color {
                    new_colors[i] = Some(c);
                    color_changed = true;
                }
            }
        }

        let layer_slot = |m: &SkyMaterial, layer: usize| match layer {
            0 => m.layer0.clone(),
            1 => m.layer1.clone(),
            _ => m.layer2.clone(),
        };
        let mut new_frames: [Option<Handle<Image>>; SKY_MAX_LAYERS] = Default::default();
        let mut frames_changed = false;
        for anim in &surface.anim_frames {
            let frame = &anim.frames[anim_map_frame(elapsed, anim.frequency, anim.frames.len())];
            if anim.layer < SKY_MAX_LAYERS
                && layer_slot(mat_ref, anim.layer).as_ref() != Some(frame)
            {
                new_frames[anim.layer] = Some(frame.clone());
                frames_changed = true;
            }
        }

        if new_flags == p_ref.flags
            && new_fog == p_ref.fog
            && new_exp_sun == p_ref.exp_sun
            && new_exp_horizon == p_ref.exp_horizon
            && new_exp_sun_col == p_ref.exp_sun_color
            && !portal_changed
            && !color_changed
            && !frames_changed
        {
            continue;
        }

        let Some(mut mat) = materials.get_mut(&material.0) else {
            continue;
        };
        mat.params.flags = new_flags;
        mat.params.fog = new_fog;
        mat.params.exp_sun = new_exp_sun;
        mat.params.exp_horizon = new_exp_horizon;
        mat.params.exp_sun_color = new_exp_sun_col;
        for (slot, c) in mat.params.layers.iter_mut().zip(new_colors) {
            if let Some(c) = c {
                slot.color = c;
            }
        }
        if portal_changed {
            mat.portal = portal_tex.cloned();
        }
        let [f0, f1, f2] = new_frames;
        if let Some(f) = f0 {
            mat.layer0 = Some(f);
        }
        if let Some(f) = f1 {
            mat.layer1 = Some(f);
        }
        if let Some(f) = f2 {
            mat.layer2 = Some(f);
        }
    }
}

fn projections_equal(a: &Projection, b: &Projection) -> bool {
    match (a, b) {
        (Projection::Perspective(pa), Projection::Perspective(pb)) => {
            pa.fov == pb.fov
                && pa.aspect_ratio == pb.aspect_ratio
                && pa.near == pb.near
                && pa.far == pb.far
        }
        (Projection::Orthographic(oa), Projection::Orthographic(ob)) => {
            oa.near == ob.near && oa.far == ob.far && oa.scale == ob.scale && oa.area == ob.area
        }
        _ => false,
    }
}

fn set_flag(flags: &mut u32, flag: u32, on: bool) {
    if on {
        *flags |= flag;
    } else {
        *flags &= !flag;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lib(script: &str) -> ShaderLibrary {
        let mut lib = ShaderLibrary::default();
        lib.add_script(script);
        lib
    }

    const GOLDRUSH_SKY: &str = r#"
textures/skies/sd_goldrush
{
	skyparms - 200 -
	surfaceparm sky
	skyparms textures/skies_sd/wurzburg_env/sky 512 -
	skyfogvars ( 0.5 0.5 0.6 ) 0.2
	{
		fog off
		map textures/skies_sd/goldrush_clouds.tga
		tcMod scale 5 5
		tcMod scroll 0.0015 -0.003
		rgbGen identityLighting
	}
	{
		fog off
		map textures/skies/nightsky1.jpg
		tcMod scale 10 10
		blendfunc add
		rgbGen identityLighting
	}
	{
		fog off
		clampmap textures/skies_sd/goldrush_mask.tga
		blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
		tcMod scale 0.956 0.956
		tcMod transform 1 0 0 1 -1 -1
		rgbGen const ( 0.4 0.4 0.4 )
	}
}
"#;

    #[test]
    fn goldrush_sky_resolves_farbox_clouds_and_fog() {
        let lib = lib(GOLDRUSH_SKY);
        let def = lib.get_or_default("textures/skies/sd_goldrush");
        // The last `skyparms` wins (stock goldrush declares two).
        let parms = def.sky_parms.clone().expect("skyparms");
        assert_eq!(
            parms.farbox.as_deref(),
            Some("textures/skies_sd/wurzburg_env/sky")
        );
        assert_eq!(
            skybox_face_paths(parms.farbox.as_deref().unwrap_or_default())[3],
            "textures/skies_sd/wurzburg_env/sky_ft"
        );

        let u = sky_uniform_for_shader(&def, true);
        assert_eq!(u.params.y, 512.0);
        assert_eq!(u.params.w, 3.0);
        assert_ne!(u.flags & SKY_FLAG_FARBOX, 0);
        assert_ne!(u.flags & SKY_FLAG_FOG, 0);
        assert!((u.fog.w - 0.2).abs() < 1e-6);
        // Stage 0 replaces (GL_ONE, GL_ZERO) and scrolls; stage 1 is additive.
        assert_eq!((u.layers[0].modes.x, u.layers[0].modes.y), (1, 0));
        assert_eq!(u.layers[0].tc_matrix, Vec4::new(5.0, 0.0, 0.0, 5.0));
        assert_eq!(u.layers[0].tc_offset.z, 0.0015);
        assert_eq!(u.layers[0].tc_offset.w, -0.003);
        assert_eq!((u.layers[1].modes.x, u.layers[1].modes.y), (1, 1));
        // Mask stage: scale then transform translation -1.
        assert!((u.layers[2].tc_offset.x + 1.0).abs() < 1e-6);
        assert!((u.layers[2].color.x - 0.4).abs() < 1e-6);
    }

    #[test]
    fn farbox_atlas_packs_faces_in_suffix_order() {
        let face = |v: u8, size: u32| {
            Some(RgbaImage::from_pixel(
                size,
                size,
                image::Rgba([v, v, v, 255]),
            ))
        };
        let faces = [
            face(10, 8),
            face(20, 8),
            face(30, 4),
            None,
            face(50, 8),
            face(60, 8),
        ];
        let atlas = build_farbox_atlas(&faces).expect("atlas");
        assert_eq!(atlas.dimensions(), (24, 16));
        assert_eq!(atlas.get_pixel(1, 1).0[0], 10); // rt at (0, 0)
        assert_eq!(atlas.get_pixel(9, 1).0[0], 20); // bk at (1, 0)
        assert_eq!(atlas.get_pixel(17, 1).0[0], 30); // lf (upscaled) at (2, 0)
        assert_eq!(atlas.get_pixel(1, 9).0[0], 0); // missing ft stays black
        assert_eq!(atlas.get_pixel(9, 9).0[0], 50); // up
        assert_eq!(atlas.get_pixel(17, 9).0[0], 60); // dn
        assert!(build_farbox_atlas(&Default::default()).is_none());
    }

    #[test]
    fn inward_cube_faces_wind_towards_the_centre() {
        let mesh = inward_cube_mesh();
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        let Some(Indices::U32(idx)) = mesh.indices() else {
            panic!("indices");
        };
        assert_eq!(idx.len(), 36);
        for tri in idx.chunks(3) {
            let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(pos[i as usize]));
            let centroid = (a + b + c) / 3.0;
            let n = (b - a).cross(c - a);
            // CCW normal points at the viewer inside the cube (towards the origin).
            assert!(n.dot(-centroid) > 0.0, "triangle {tri:?} faces outwards");
        }
    }

    #[test]
    fn sky_portal_target_is_half_resolution_and_capped() {
        assert_eq!(
            portal_target_size(UVec2::new(1920, 1080)),
            UVec2::new(960, 540)
        );
        assert_eq!(
            portal_target_size(UVec2::new(2560, 1440)),
            UVec2::new(1280, 720)
        );
        // 4K and beyond cap at 1080p while keeping the aspect ratio.
        assert_eq!(
            portal_target_size(UVec2::new(3840, 2160)),
            UVec2::new(1920, 1080)
        );
        assert_eq!(
            portal_target_size(UVec2::new(7680, 4320)),
            UVec2::new(1920, 1080)
        );
        assert_eq!(portal_target_size(UVec2::new(1, 1)), UVec2::new(1, 1));
        assert_eq!(portal_target_size(UVec2::ZERO), UVec2::new(1, 1));
    }

    #[test]
    fn periodic_sky_waves_run_on_the_gpu_and_noise_stays_on_the_cpu() {
        let lib = lib(r#"
textures/skies/waves
{
	surfaceparm sky
	skyparms - 256 -
	{
		map textures/skies/a.tga
		rgbGen wave sin 0.5 0.25 0.1 2
	}
	{
		map textures/skies/b.tga
		blendfunc add
		alphaGen wave sawtooth 0 1 0 0.5
	}
	{
		map textures/skies/c.tga
		blendfunc add
		rgbGen wave noise 0.5 0.5 0 1
	}
}
"#);
        let def = lib.get_or_default("textures/skies/waves");
        let u = sky_uniform_for_shader(&def, false);
        assert_eq!(u.wave_funcs.x, crate::render::material::Q3_WAVE_SIN);
        assert_eq!(u.rgb_waves[0], Vec4::new(0.5, 0.25, 0.1, 2.0));
        assert_eq!(
            u.wave_funcs.y,
            crate::render::material::Q3_WAVE_SAWTOOTH << 4
        );
        assert_eq!(u.alpha_waves[1], Vec4::new(0.0, 1.0, 0.0, 0.5));
        // `noise` has no GPU equivalent and keeps the CPU path.
        assert_eq!(u.wave_funcs.z, 0);
        let stages = sky_cloud_stages(&def);
        let cpu = |stage: &ShaderStage| {
            matches!(stage.rgb_gen, RgbGen::Wave(w) if is_cpu_wave(&w))
                || matches!(stage.alpha_gen, AlphaGen::Wave(w) if is_cpu_wave(&w))
        };
        assert!(!cpu(stages[0]));
        assert!(!cpu(stages[1]));
        assert!(cpu(stages[2]));
    }

    #[test]
    fn sky_follows_the_current_camera_transform_and_grades_sdr_presets() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .insert_resource(super::super::presets::RenderSettings {
                brightness_graded: true,
                ..super::super::presets::RenderSettings::with_preset(
                    super::super::presets::VisualPreset::Classic,
                )
            })
            .add_systems(Update, update_sky_system);
        let material = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial::default());
        // Camera moved this frame: `GlobalTransform` is still last frame's (not propagated).
        app.world_mut().spawn((
            Camera3d::default(),
            Transform::from_xyz(100.0, 20.0, -50.0),
            GlobalTransform::default(),
        ));
        let sky = app
            .world_mut()
            .spawn((
                SkySurface {
                    view: SkyView::Main,
                    follow_camera: true,
                    stages: Vec::new(),
                    anim_frames: Vec::new(),
                },
                Transform::default(),
                MeshMaterial3d(material.clone()),
            ))
            .id();
        app.update();
        assert_eq!(
            app.world().get::<Transform>(sky).unwrap().translation,
            Vec3::new(100.0, 20.0, -50.0)
        );
        let flags = app
            .world()
            .resource::<Assets<SkyMaterial>>()
            .get(&material)
            .unwrap()
            .params
            .flags;
        assert_ne!(flags & SKY_FLAG_SDR_GRADING, 0);

        // HDR presets grade in the tonemapping pass instead.
        app.world_mut()
            .resource_mut::<super::super::presets::RenderSettings>()
            .set_preset(super::super::presets::VisualPreset::EtGold);
        app.update();
        let flags = app
            .world()
            .resource::<Assets<SkyMaterial>>()
            .get(&material)
            .unwrap()
            .params
            .flags;
        assert_eq!(flags & SKY_FLAG_SDR_GRADING, 0);
    }

    #[test]
    fn sky_draws_after_opaque_world_geometry() {
        assert!(matches!(
            SkyMaterial::default().alpha_mode(),
            AlphaMode::Mask(_)
        ));
        assert!(!SkyMaterial::enable_prepass());
        assert!(!SkyMaterial::enable_shadows());
    }

    #[test]
    fn sky_portal_configstring_and_entity_parse() {
        // `SP_skyportal`: "%.2f %.2f %.2f %.1f %i %.2f %.2f %.2f %i %i".
        let p =
            SkyPortal::parse_configstring("2104.00 -1248.00 -8.00 90.0 3 0.50 0.60 0.70 64 2048")
                .expect("portal");
        assert_eq!(p.origin, Vec3::new(2104.0, -1248.0, -8.0));
        assert_eq!(p.fov, 90.0);
        assert_eq!(
            p.fog,
            Some(SkyPortalFog {
                color: Vec3::new(0.5, 0.6, 0.7),
                near: 64.0,
                far: 2048.0
            })
        );
        let no_fog = SkyPortal::parse_configstring("1 2 3 0 0 0 0 0 0 0").expect("portal");
        assert_eq!(no_fog.fov, 90.0);
        assert!(no_fog.fog.is_none());
        assert!(SkyPortal::parse_configstring("").is_none());

        let ents = etgold_bsp::parse_entities(
            "{\n\"origin\" \"2104 -1248 -8\"\n\"classname\" \"props_skyportal\"\n}\n",
        )
        .expect("entities");
        let from_ent = SkyPortal::from_entity(&ents[0]).expect("entity portal");
        assert_eq!(from_ent.origin, Vec3::new(2104.0, -1248.0, -8.0));
        assert!(from_ent.fog.is_none());

        let mut state = SkyPortalState {
            map: Some(from_ent),
            ..default()
        };
        assert_eq!(state.effective(), Some(from_ent));
        state.set_from_configstring("");
        assert_eq!(state.effective(), None);
        state.set_from_configstring("1 2 3 75 0 0 0 0 0 0");
        assert_eq!(state.effective().map(|p| p.fov), Some(75.0));
        state.clear_server();
        assert_eq!(state.effective(), Some(from_ent));
    }

    /// Main + portal sky surfaces driven by `update_sky_system` with Visual Lab state (#201).
    fn atmosphere_app() -> (App, Handle<SkyMaterial>, Handle<SkyMaterial>) {
        use super::super::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .init_resource::<LoadedMapAssets>()
            .init_resource::<super::super::fog::GlobalFogState>()
            .insert_resource(super::super::presets::RenderSettings::with_preset(
                super::super::presets::VisualPreset::EtGold,
            ))
            .insert_resource(VisualLabConfig {
                enabled: true,
                sky_atmosphere: true,
                ..Default::default()
            })
            .insert_resource(VisualLabRuntimeAssets {
                has_sun: true,
                sun_dir_et: Vec3::new(0.3, 0.2, 0.93).normalize(),
                sun_color_linear: Vec3::new(1.0, 0.9, 0.7),
                sky_horizon_tint: Vec3::new(0.05, 0.04, 0.09),
                ..Default::default()
            })
            .add_systems(Update, update_sky_system);
        app.world_mut()
            .spawn((Camera3d::default(), Transform::default()));
        let mut mats = app.world_mut().resource_mut::<Assets<SkyMaterial>>();
        let main = mats.add(SkyMaterial::default());
        let portal = mats.add(SkyMaterial::default());
        for (handle, view) in [
            (main.clone(), SkyView::Main),
            (portal.clone(), SkyView::Portal),
        ] {
            app.world_mut().spawn((
                SkySurface {
                    view,
                    follow_camera: true,
                    stages: Vec::new(),
                    anim_frames: Vec::new(),
                },
                Transform::default(),
                MeshMaterial3d(handle),
            ));
        }
        (app, main, portal)
    }

    fn sky_params(app: &App, h: &Handle<SkyMaterial>) -> SkyUniform {
        app.world()
            .resource::<Assets<SkyMaterial>>()
            .get(h)
            .unwrap()
            .params
    }

    #[test]
    fn sky_atmosphere_bypasses_portal_fast_sky_missing_sun_and_classic() {
        use super::super::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
        let (mut app, main, portal) = atmosphere_app();
        // Map fog drives the horizon haze colour (never a hardcoded daytime blue).
        app.world_mut()
            .resource_mut::<super::super::fog::GlobalFogState>()
            .map = Some(super::super::fog::FogSpec {
            color: Vec3::new(0.2, 0.1, 0.05),
            mode: super::super::fog::FogMode::Linear {
                start: 0.0,
                end: 4000.0,
            },
        });
        app.update();
        let p = sky_params(&app, &main);
        assert_ne!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        assert_eq!(p.flags & SKY_FLAG_MOON, 0);
        assert_eq!(p.exp_sun.w, 1.0);
        assert!((p.exp_sun.truncate() - Vec3::new(0.3, 0.2, 0.93).normalize()).length() < 1e-5);

        // Night maps with a lunar `q3map_sun` / `sunshader` set `SKY_FLAG_MOON`.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .sun_is_moon = true;
        app.update();
        assert_ne!(sky_params(&app, &main).flags & SKY_FLAG_MOON, 0);
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .sun_is_moon = false;
        app.update();
        assert_eq!(sky_params(&app, &main).flags & SKY_FLAG_MOON, 0);
        let fog_lin = Color::srgb(0.2, 0.1, 0.05).to_linear();
        assert!((p.exp_horizon.x - fog_lin.red).abs() < 1e-6);
        assert!(
            p.exp_horizon.x > p.exp_horizon.z,
            "horizon haze ignored map fog"
        );
        assert!(p.exp_horizon.w > 0.0);
        // The portal scene's own sky never gets the atmosphere pass.
        assert_eq!(sky_params(&app, &portal).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);

        // No `q3map_sun`: horizon blend only, the halo is hidden.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = false;
        app.update();
        let p = sky_params(&app, &main);
        assert_ne!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        assert_eq!(p.exp_sun.w, 0.0);

        // No map fog / skyfogvars: haze comes from the map's own farbox horizon tint.
        app.world_mut()
            .resource_mut::<super::super::fog::GlobalFogState>()
            .map = None;
        app.update();
        let p = sky_params(&app, &main);
        assert!((p.exp_horizon.truncate() - Vec3::new(0.05, 0.04, 0.09)).length() < 1e-6);

        // `r_fastsky 1` bypasses.
        app.world_mut().resource_mut::<RenderCvarState>().fast_sky = true;
        app.update();
        let p = sky_params(&app, &main);
        assert_eq!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        assert_eq!(p.exp_horizon, Vec4::ZERO);
        assert_eq!(p.exp_sun.w, 0.0);
        app.world_mut().resource_mut::<RenderCvarState>().fast_sky = false;
        app.update();
        assert_ne!(sky_params(&app, &main).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);

        // Active 3D sky portal (`CS_SKYBOXORG`) bypasses.
        let portal_cam = app.world_mut().spawn_empty().id();
        {
            let mut state = app.world_mut().resource_mut::<SkyRenderState>();
            state.portal_camera = Some(portal_cam);
            state.portal_target = Some(Handle::default());
        }
        app.update();
        let p = sky_params(&app, &main);
        assert_ne!(p.flags & SKY_FLAG_PORTAL, 0);
        assert_eq!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        assert_eq!(p.exp_horizon, Vec4::ZERO);
        {
            let mut state = app.world_mut().resource_mut::<SkyRenderState>();
            state.portal_camera = None;
            state.portal_target = None;
        }
        app.update();
        assert_ne!(sky_params(&app, &main).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);

        // Live toggle off, then Classic with it on: both fully off.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .sky_atmosphere = false;
        app.update();
        assert_eq!(sky_params(&app, &main).flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .sky_atmosphere = true;
        app.world_mut()
            .resource_mut::<super::super::presets::RenderSettings>()
            .set_preset(super::super::presets::VisualPreset::Classic);
        app.update();
        let p = sky_params(&app, &main);
        assert_eq!(p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        assert_eq!(p.exp_horizon, Vec4::ZERO);
    }

    #[test]
    fn anim_map_sky_frames_advance_at_their_frequency() {
        assert_eq!(anim_map_frame(0.0, 2.0, 3), 0);
        assert_eq!(anim_map_frame(0.49, 2.0, 3), 0);
        assert_eq!(anim_map_frame(0.5, 2.0, 3), 1);
        assert_eq!(anim_map_frame(1.0, 2.0, 3), 2);
        assert_eq!(anim_map_frame(1.5, 2.0, 3), 0);
        assert_eq!(anim_map_frame(5.0, 2.0, 0), 0);
        assert_eq!(anim_map_frame(-1.0, 2.0, 3), 0);
    }

    #[test]
    fn nearbox_atlas_keeps_missing_faces_transparent() {
        let face = RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 128]));
        let faces = [Some(face), None, None, None, None, None];
        let near = build_skybox_atlas(&faces, [0, 0, 0, 0]).expect("atlas");
        let far = build_farbox_atlas(&faces).expect("atlas");
        let (col, row) = skybox_atlas_cell(1);
        let (x, y) = (col * 4 + 1, row * 4 + 1);
        assert_eq!(near.get_pixel(x, y).0[3], 0);
        assert_eq!(far.get_pixel(x, y).0[3], 255);
        let (col0, row0) = skybox_atlas_cell(0);
        assert_eq!(
            near.get_pixel(col0 * 4 + 1, row0 * 4 + 1).0,
            [255, 0, 0, 128]
        );
    }

    #[test]
    fn skyfogvars_respects_nofog_with_per_stage_fog_on() {
        let fogged = lib(GOLDRUSH_SKY);
        let def = fogged.get("textures/skies/sd_goldrush").expect("sky");
        // Without `nofog`, ET fogs every sky stage even when they say `fog off`.
        assert_ne!(sky_uniform_for_shader(def, true).flags & SKY_FLAG_FOG, 0);

        let nofog = lib(
            "textures/skies/nofog_sky\n{\n\tnofog\n\tskyfogvars ( 0.5 0.5 0.6 ) 0.2\n\t{\n\t\tfog off\n\t\tmap textures/skies/a.tga\n\t}\n}\n",
        );
        let def = nofog.get("textures/skies/nofog_sky").expect("sky");
        assert!(def.no_fog);
        assert_eq!(sky_uniform_for_shader(def, true).flags & SKY_FLAG_FOG, 0);

        let fog_on = lib(
            "textures/skies/fog_on_sky\n{\n\tnofog\n\tskyfogvars ( 0.5 0.5 0.6 ) 0.2\n\t{\n\t\tfog on\n\t\tmap textures/skies/a.tga\n\t}\n}\n",
        );
        let def = fog_on.get("textures/skies/fog_on_sky").expect("sky");
        assert_ne!(sky_uniform_for_shader(def, true).flags & SKY_FLAG_FOG, 0);
    }

    const DUAL_SKY: &str = r#"
textures/skies/world_sky
{
	surfaceparm sky
	surfaceparm noimpact
	skyparms - 256 -
	{
		map textures/skies/world_clouds.tga
	}
}
textures/skies/room_sky
{
	surfaceparm sky
	skyparms textures/skies/room_env/sky - -
}
"#;

    /// Worldspawn: three `world_sky` quads, one `room_sky` quad and one wall quad; inline model
    /// `*1`: another `room_sky` quad.
    fn dual_sky_map() -> BspMap {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspDrawVert, BspFace, BspHeader, BspModel, BspShader,
            BspVisData, FaceType, LUMP_COUNT, LightGrid, LumpDirEntry,
        };
        let shader = |name: &str, flags: i32| BspShader {
            name: name.to_owned(),
            surface_flags: flags,
            content_flags: 1,
        };
        let mut draw_verts = Vec::new();
        let mut faces = Vec::new();
        for (i, shader_num) in [0, 0, 0, 1, 2, 1].into_iter().enumerate() {
            let z = 512.0 + 64.0 * i as f32;
            let first_vert = draw_verts.len() as i32;
            for (x, y) in [(-64.0, -64.0), (64.0, -64.0), (64.0, 64.0), (-64.0, 64.0)] {
                draw_verts.push(BspDrawVert {
                    position: glam::Vec3::new(x, y, z),
                    uv0: glam::Vec2::ZERO,
                    uv1: glam::Vec2::ZERO,
                    normal: glam::Vec3::NEG_Z,
                    color: [255; 4],
                });
            }
            faces.push(BspFace {
                shader_num,
                fog_num: -1,
                face_type: FaceType::Planar,
                first_vert,
                num_verts: 4,
                first_index: 0,
                num_indexes: 6,
                lightmap_num: -1,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 0,
                lightmap_height: 0,
                lightmap_origin: glam::Vec3::ZERO,
                lightmap_vecs: [glam::Vec3::ZERO; 3],
                patch_width: 0,
                patch_height: 0,
            });
        }
        let model = |first_face: i32, num_faces: i32| BspModel {
            mins: glam::Vec3::splat(-1024.0),
            maxs: glam::Vec3::splat(1024.0),
            first_face,
            num_faces,
            first_brush: 0,
            num_brushes: 0,
        };
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: vec![
                shader("textures/skies/world_sky", 0x4),
                shader("textures/skies/room_sky", 0x4),
                shader("textures/test/wall", 0),
            ],
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: vec![model(0, 5), model(5, 1)],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts,
            draw_indexes: vec![0, 1, 2, 0, 2, 3],
            fogs: Vec::new(),
            faces,
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::splat(64.0),
                bounds: [0, 0, 0],
                cells: Vec::new(),
            },
            vis_data: BspVisData::default(),
        }
    }

    #[test]
    fn secondary_sky_shaders_keep_their_own_worldspawn_faces() {
        let bsp = dual_sky_map();
        let shaders = lib(DUAL_SKY);
        let primary = select_sky_shader(&bsp, &shaders).expect("primary sky");
        assert_eq!(primary.name, "textures/skies/world_sky");
        let secondary = secondary_sky_faces(&bsp, &shaders, &primary.name);
        assert_eq!(secondary.len(), 1);
        assert_eq!(secondary[0].0.name, "textures/skies/room_sky");
        // Worldspawn face 3 only: the inline model's sky face (5) is not world geometry.
        assert_eq!(secondary[0].1, vec![3]);
        // The other way round, the world sky keeps its three faces; walls never become skies.
        let other = secondary_sky_faces(&bsp, &shaders, "TEXTURES/SKIES/ROOM_SKY");
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].1, vec![0, 1, 2]);

        let mesh = sky_faces_mesh(&bsp, &secondary[0].1).expect("face mesh");
        assert_eq!(mesh.count_vertices(), 4);
        assert_eq!(mesh.indices().map(Indices::len), Some(6));
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        // ET Z-up 704 (face 3) is Bevy Y-up 704.
        assert!(pos.iter().all(|p| (p[1] - 704.0).abs() < 1e-3));
        assert!(sky_faces_mesh(&bsp, &[]).is_none());
    }

    #[test]
    fn dual_sky_map_spawns_face_skies_for_every_view() {
        let root = std::env::temp_dir().join(format!("etgold_dual_sky_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etmain")).expect("etmain dir");
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain")).expect("mount");
        let mut app = App::new();
        app.init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<Image>>()
            .init_resource::<Assets<SkyMaterial>>()
            .init_resource::<TextureCache>()
            .init_resource::<SkyRenderState>()
            .init_resource::<SkyPortalState>()
            .insert_resource(MapVfsResource {
                vfs: Arc::new(vfs),
                shaders: Arc::new(lib(DUAL_SKY)),
            })
            .insert_resource(LoadedMapAssets {
                bsp: Some(Arc::new(dual_sky_map())),
                ..Default::default()
            })
            .add_systems(Update, spawn_map_sky_system);
        app.update();
        let _ = std::fs::remove_dir_all(&root);

        let world = app.world_mut();
        let mut q = world.query::<(
            &SkySurface,
            &RenderLayers,
            &Transform,
            &MeshMaterial3d<SkyMaterial>,
            Has<NoFrustumCulling>,
        )>();
        let skies: Vec<_> = q
            .iter(world)
            .map(|(s, l, t, m, nfc)| (s.view, s.follow_camera, l.clone(), *t, m.0.clone(), nfc))
            .collect();
        assert_eq!(skies.len(), 6, "3 cubes + room_sky faces for 3 views");
        let materials = world.resource::<Assets<SkyMaterial>>();
        let flags = |h: &Handle<SkyMaterial>| materials.get(h).expect("material").params.flags;
        for view in [SkyView::Main, SkyView::Portal, SkyView::Multiview] {
            let layer = match view {
                SkyView::Main => SKY_MAIN_LAYER,
                SkyView::Portal => SKY_PORTAL_LAYER,
                SkyView::Multiview => SKY_MULTIVIEW_LAYER,
            };
            let of_view: Vec<_> = skies.iter().filter(|s| s.0 == view).collect();
            assert_eq!(of_view.len(), 2, "{view:?}: cube + faces");
            for (_, follow, layers, transform, handle, no_cull) in of_view {
                assert_eq!(*layers, RenderLayers::layer(layer));
                let f = flags(handle);
                if *no_cull {
                    // The world-sky cube: camera-following, except the view-centred PIP cube.
                    assert_eq!(f & SKY_FLAG_RADIAL, 0);
                    assert_eq!(*follow, view != SkyView::Multiview);
                    assert_eq!(f & SKY_FLAG_VIEW_CENTRED != 0, view == SkyView::Multiview);
                } else {
                    // `room_sky` faces: world-placed, radially pushed out, own farbox flag.
                    assert!(!*follow);
                    assert_eq!(*transform, Transform::IDENTITY);
                    assert_ne!(f & SKY_FLAG_RADIAL, 0);
                    assert_eq!(f & SKY_FLAG_VIEW_CENTRED, 0);
                }
            }
        }
    }

    #[test]
    fn main_view_skies_idle_outside_the_sky_pvs_and_face_skies_stay_in_place() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .add_systems(
                Update,
                (update_sky_system, sync_sky_visibility_and_portal_system).chain(),
            );
        app.world_mut()
            .spawn((Camera3d::default(), Transform::from_xyz(10.0, 20.0, 30.0)));
        let portal_cam = app
            .world_mut()
            .spawn((Camera3d::default(), SkyPortalCamera))
            .id();
        app.world_mut()
            .resource_mut::<SkyRenderState>()
            .portal_camera = Some(portal_cam);
        let spawn = |app: &mut App, view: SkyView, follow_camera: bool| {
            let material = app
                .world_mut()
                .resource_mut::<Assets<SkyMaterial>>()
                .add(SkyMaterial::default());
            app.world_mut()
                .spawn((
                    SkySurface {
                        view,
                        follow_camera,
                        stages: Vec::new(),
                        anim_frames: Vec::new(),
                    },
                    Transform::default(),
                    Visibility::Inherited,
                    MeshMaterial3d(material),
                ))
                .id()
        };
        let cube = spawn(&mut app, SkyView::Main, true);
        let faces = spawn(&mut app, SkyView::Main, false);
        let pip = spawn(&mut app, SkyView::Multiview, false);
        app.update();
        assert_eq!(
            app.world().get::<Transform>(cube).unwrap().translation,
            Vec3::new(10.0, 20.0, 30.0)
        );
        assert_eq!(
            app.world().get::<Transform>(faces).unwrap().translation,
            Vec3::ZERO
        );
        assert_eq!(
            app.world().get::<Transform>(pip).unwrap().translation,
            Vec3::ZERO
        );
        assert!(app.world().get::<Camera>(portal_cam).unwrap().is_active);

        app.world_mut()
            .resource_mut::<SkyRenderState>()
            .sky_pvs_culled = true;
        app.update();
        let vis = |app: &App, e: Entity| *app.world().get::<Visibility>(e).unwrap();
        assert_eq!(vis(&app, cube), Visibility::Hidden);
        assert_eq!(vis(&app, faces), Visibility::Hidden);
        assert!(!app.world().get::<Camera>(portal_cam).unwrap().is_active);
        // PIPs have their own PVS: the main view's culling never hides their sky.
        assert_eq!(vis(&app, pip), Visibility::Inherited);
        app.world_mut()
            .resource_mut::<SkyRenderState>()
            .sky_pvs_culled = false;
        app.update();
        assert_eq!(vis(&app, cube), Visibility::Inherited);
        assert!(app.world().get::<Camera>(portal_cam).unwrap().is_active);
    }

    #[test]
    fn sky_portal_target_uses_render_world_uninit_canonical_sampler_and_debounces_resize() {
        use std::time::Duration;

        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<Image>>()
            .insert_resource(SkyPortalState {
                map: Some(SkyPortal {
                    origin: Vec3::new(0.0, 0.0, 64.0),
                    fov: 90.0,
                    fog: None,
                }),
                server: None,
            })
            .add_systems(Update, update_sky_portal_camera_system);

        app.world_mut()
            .resource_mut::<SkyRenderState>()
            .main_material = Some(Handle::default());
        app.world_mut().spawn((
            Camera3d::default(),
            Transform::IDENTITY,
            Projection::default(),
        ));
        let win = app
            .world_mut()
            .spawn((
                Window {
                    resolution: bevy::window::WindowResolution::new(1280, 720),
                    ..default()
                },
                PrimaryWindow,
            ))
            .id();

        app.update();
        let state = app.world().resource::<SkyRenderState>();
        let initial_target = state.portal_target.clone().expect("portal target");
        let initial_cam = state.portal_camera.expect("portal camera");
        assert_eq!(state.portal_target_size, UVec2::new(640, 360));
        let img = app
            .world()
            .resource::<Assets<Image>>()
            .get(&initial_target)
            .expect("image");
        assert_eq!(img.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert_eq!(
            img.texture_descriptor.usage,
            TextureUsages::TEXTURE_BINDING | TextureUsages::RENDER_ATTACHMENT
        );
        assert!(matches!(
            img.sampler,
            ImageSampler::Descriptor(ImageSamplerDescriptor { label: None, .. })
        ));

        // Drag-resizing within the debounce window keeps the existing target & camera.
        app.world_mut()
            .get_mut::<Window>(win)
            .unwrap()
            .resolution
            .set_physical_resolution(1600, 900);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(50));
        app.update();
        assert_eq!(
            app.world().resource::<SkyRenderState>().portal_camera,
            Some(initial_cam)
        );
        assert_eq!(
            app.world().resource::<SkyRenderState>().portal_target_size,
            UVec2::new(640, 360)
        );

        // Once the resize settles past SKY_PORTAL_RESIZE_DEBOUNCE_SECS, the target recreates.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(200));
        app.update();
        let state = app.world().resource::<SkyRenderState>();
        assert_eq!(state.portal_target_size, UVec2::new(800, 450));
        assert_ne!(state.portal_camera, Some(initial_cam));
    }

    #[test]
    fn sky_portal_from_entity_rejects_non_finite_origin_and_sanitizes_fields() {
        let ents = etgold_bsp::parse_entities(
            r#"{
"classname" "props_skyportal"
"origin" "NaN 10 20"
}
{
"classname" "props_skyportal"
"origin" "10 20 30"
"fov" "NaN"
"fogcolor" "NaN 0.5 0.5"
"fognear" "inf"
"fogfar" "NaN"
}
"#,
        )
        .expect("entities");
        assert!(SkyPortal::from_entity(&ents[0]).is_none());
        let p = SkyPortal::from_entity(&ents[1]).expect("valid origin");
        assert_eq!(p.fov, 90.0);
        assert!(p.fog.is_none());
    }

    #[test]
    fn sky_vertex_placement_constants_match_the_shader() {
        for line in [
            format!("const SKY_FACE_RADIUS: f32 = {SKY_FACE_RADIUS:.1};"),
            format!("const SKY_VIEW_RADIUS: f32 = {SKY_VIEW_RADIUS:.1};"),
            format!(
                "const SKY_FLAG_RADIAL: u32 = 1u << {}u;",
                SKY_FLAG_RADIAL.trailing_zeros()
            ),
            format!(
                "const SKY_FLAG_VIEW_CENTRED: u32 = 1u << {}u;",
                SKY_FLAG_VIEW_CENTRED.trailing_zeros()
            ),
            format!(
                "const SKY_FLAG_CLEAR_FOG: u32 = 1u << {}u;",
                SKY_FLAG_CLEAR_FOG.trailing_zeros()
            ),
        ] {
            assert!(Q3_SKY_SHADER_SOURCE.contains(&line), "missing `{line}`");
        }
        assert!(Q3_SKY_SHADER_SOURCE.contains("@vertex"));
    }

    #[test]
    fn stageless_boxless_sky_uses_global_fog_clear_color() {
        // Stock `railgun`: `skyparms - 200 -`, no stages, no `skyfogvars`, global `_fog` (0.6).
        let shaders = lib(r#"
textures/mp_railgun/sky
{
    skyparms - 200 -
    surfaceparm sky
}
"#);
        let def = shaders.get("textures/mp_railgun/sky").expect("sky");
        let empty_params = sky_uniform_for_shader(def, false);
        assert_eq!(empty_params.flags & (SKY_FLAG_FARBOX | SKY_FLAG_FOG), 0);
        assert_eq!(empty_params.params.w, 0.0);

        let mut app = App::new();
        app.insert_resource(Time::<()>::default())
            .init_resource::<RenderCvarState>()
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .init_resource::<super::super::fog::GlobalFogState>()
            .add_systems(Update, update_sky_system);

        let fog_srgb = Color::srgb(0.6, 0.6, 0.6);
        let fog_lin = fog_srgb.to_linear();
        app.world_mut()
            .resource_mut::<super::super::fog::GlobalFogState>()
            .map = super::super::fog::FogSpec::from_fog_parms(&etgold_shader::FogParms {
            color: Vec3::splat(0.6),
            depth_for_opaque: 2560.0,
        });

        let empty_mat = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial {
                params: empty_params,
                ..default()
            });
        let farbox_mat = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial {
                params: sky_uniform_for_shader(def, true),
                ..default()
            });
        app.world_mut().spawn((
            SkySurface {
                view: SkyView::Main,
                follow_camera: false,
                stages: Vec::new(),
                anim_frames: Vec::new(),
            },
            Transform::IDENTITY,
            MeshMaterial3d(empty_mat.clone()),
        ));
        app.world_mut().spawn((
            SkySurface {
                view: SkyView::Main,
                follow_camera: false,
                stages: Vec::new(),
                anim_frames: Vec::new(),
            },
            Transform::IDENTITY,
            MeshMaterial3d(farbox_mat.clone()),
        ));

        app.update();
        let mats = app.world().resource::<Assets<SkyMaterial>>();
        let empty = &mats.get(&empty_mat).expect("empty sky").params;
        assert_ne!(empty.flags & SKY_FLAG_CLEAR_FOG, 0);
        assert!((empty.fog.x - fog_lin.red).abs() < 1e-5);
        assert!((empty.fog.y - fog_lin.green).abs() < 1e-5);
        assert!((empty.fog.z - fog_lin.blue).abs() < 1e-5);

        // A sky with a farbox keeps drawing its farbox instead of filling with clear fog.
        let farbox = &mats.get(&farbox_mat).expect("farbox sky").params;
        assert_eq!(farbox.flags & SKY_FLAG_CLEAR_FOG, 0);

        // `r_fastsky 1` also fills with the active global fog colour when `skyfogvars` is absent.
        app.world_mut().resource_mut::<RenderCvarState>().fast_sky = true;
        app.update();
        let empty_fast = &app
            .world()
            .resource::<Assets<SkyMaterial>>()
            .get(&empty_mat)
            .expect("empty fast sky")
            .params;
        assert_ne!(empty_fast.flags & SKY_FLAG_FAST, 0);
        assert_eq!(empty_fast.flags & SKY_FLAG_CLEAR_FOG, 0);
        assert!((empty_fast.fog.x - fog_lin.red).abs() < 1e-5);
    }
}
