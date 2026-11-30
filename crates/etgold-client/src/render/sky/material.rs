//! Skybox material (`SkyMaterial`, `q3_sky.wgsl`), farbox/nearbox 3×2 atlas packing,
//! inward sky cube & secondary sky face mesh generation, and shader stage compilation.

use std::collections::HashMap;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType, TextureFormat};
use bevy::shader::ShaderRef;
use etgold_bsp::BspMap;
use etgold_shader::sky::{SKYBOX_SUFFIXES, skybox_atlas_cell, skybox_face_paths};
use etgold_shader::{MapSource, ShaderDef, ShaderLibrary, ShaderStage};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::{SKY_FLAG_FARBOX, SKY_FLAG_FOG, SKY_FLAG_NEARBOX, SKY_MAX_LAYERS, SkyAnimLayer};
use crate::render::bsp_loader::{StagedImages, TextureCache, decode_rgba_from_vfs};
use crate::render::coords::et_to_bevy_pos;
use crate::render::image_quality::{TextureLoadFlags, build_texture_image};
use crate::render::material::{
    Q3_LAYER_ACTIVE, Q3StageLayerUniform, build_stage_layer, stage_gpu_waves,
};

/// Stable handle of the embedded `q3_sky.wgsl` shader.
pub const Q3_SKY_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001102");

/// Embedded sky shader source (WESL).
pub const Q3_SKY_SHADER_SOURCE: &str = include_str!("../../../assets/shaders/q3_sky.wgsl");

/// Largest farbox face edge kept in the atlas.
const MAX_FARBOX_FACE: u32 = 1024;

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
    /// Visual Lab: `xyz` = ET Z-up direction toward `q3map_sun`, `w` = halo strength (`0` = hidden).
    pub exp_sun: Vec4,
    /// Visual Lab: `rgb` = linear horizon/fog colour, `a` = blend strength (`0..1`).
    pub exp_horizon: Vec4,
    /// Visual Lab: `rgb` = linear sun halo tint, `a` = nearbox half-texel inset
    /// (`0.0` when no nearbox).
    pub exp_sun_color: Vec4,
    /// `Q3_WAVE_*` codes per cloud layer (`xyz`): bits `0..4` = `rgbGen` function, bits `4..8`
    /// = `alphaGen` function, evaluated on the GPU from `globals.time`.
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
    /// 3×2 `skyParms` nearbox atlas (transparent where faces are missing).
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
    // so occluded sky pixels fail early-Z instead of being shaded. The sky shader never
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
    use etgold_physics::contents::SURF_SKY;
    let is_sky = def.sky_parms.is_some()
        || (def.is_sky() && !def.stages.is_empty())
        || (bsp_shader.surface_flags & (SURF_SKY as i32)) != 0;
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
    // stages or a library entry), so look them up without building defaults.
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
/// cube's shader), grouped per shader in BSP shader order. ET draws each sky shader on its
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

/// Farbox atlas and decoded faces of a map's sky, decoded by the background map load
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
/// [`PrefetchedSkyFarbox`]); the cloud textures land in `textures`.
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

// Sky portals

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
    // Never read back on the CPU: GPU-only after upload.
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
pub(super) struct BuiltSky {
    pub(super) material: SkyMaterial,
    pub(super) stages: Vec<ShaderStage>,
    pub(super) anim_frames: Vec<SkyAnimLayer>,
}

/// Loads the farbox / nearbox / cloud textures of sky shader `def` into a [`SkyMaterial`].
pub(super) fn build_sky_material(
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
            // Prefer the atlas the background map load decoded.
            match prefetched {
                Some(pre) if pre.base == base => pre.atlas.take(),
                _ => load_farbox(vfs, base),
            }
        })
        .map(|atlas| skybox_atlas_image(&atlas, images));
    // `skyParms` nearbox (`DrawSkyBoxInner`): alpha-blended over the clouds.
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
        // `animMap` cloud layers cycle through every frame.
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

/// `def` through the active shader remaps (`CS_SHADERSTATE` / `remapShader`).
pub(super) fn remap_sky_shader(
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
