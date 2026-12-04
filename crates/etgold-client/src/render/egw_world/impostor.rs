//! Baked hemi-octahedral prop impostors and spatially chunked impostor batching for `.egw`
//! worlds (#139).
//!
//! Instead of drawing distant trees, rocks, bushes and buildings as thousands of individual 3D
//! meshes (or flat single-colour quads rotated on the CPU), each unique prop archetype's coarsest
//! geometry is software-baked once on load into a compact `6 × 6` hemi-octahedral atlas (albedo +
//! world-space normal). At runtime [`EgwImpostorMaterial`] expands billboards on the GPU, looks
//! up the matching view cell, shades with full PBR sun lighting, and applies smooth Bayer
//! screen-door distance cross-fading so transitions never pop on fog-free worlds like Iron Valley.
//!
//! Scattered props can also be merged into [`IMPOSTOR_CHUNK_SIZE`]-unit XY chunk meshes per
//! archetype ([`ImpostorChunkBuilder`]), collapsing hundreds of distant trees into a single draw
//! call with zero per-instance ECS entities.

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, ShaderType, TextureDimension, TextureFormat,
};
use bevy::shader::ShaderRef;
use etgold_models::{GlbAlphaMode, GlbPrimitive, GlbScene};
use etgold_shader::{AlphaFunc, ShaderLibrary, SurfaceParms};

use super::props::EgwPropModelInfo;
use crate::hardware_profile::HardwareTier;
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};

/// Stable handle of the embedded `egw_impostor.wgsl` shader.
pub const EGW_IMPOSTOR_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000e602");

/// Embedded hemi-octahedral impostor shader source (WESL).
pub const EGW_IMPOSTOR_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/egw_impostor.wgsl");

/// Environment kill switch: `ETGOLD_EGW_OCTAHEDRAL_IMPOSTORS=0` falls back to flat quad
/// impostors.
pub const EGW_OCTAHEDRAL_IMPOSTORS_ENV: &str = "ETGOLD_EGW_OCTAHEDRAL_IMPOSTORS";

/// Number of hemi-octahedral view cells along each atlas axis (`6 × 6 = 36` viewing directions).
pub const IMPOSTOR_ATLAS_GRID: u32 = 6;

/// Pixel resolution per view cell (`6 × 64 = 384 × 384` atlas, ~590 KiB per texture).
pub const IMPOSTOR_CELL_PIXELS: u32 = 64;

/// Alpha cutoff for impostor silhouette masking.
pub const IMPOSTOR_ALPHA_CUTOFF: f32 = 0.45;

/// Side length (Quake units) of XY spatial cells used to batch scattered impostors into single
/// draw calls (#139).
pub const IMPOSTOR_CHUNK_SIZE: f32 = 4096.0;

/// Distance cross-fade half-width (Quake units) for smooth fog-free `LOD1 <-> Impostor` and
/// `Impostor <-> Culled` dithered transitions.
pub const IMPOSTOR_FADE_HALF_WIDTH: f32 = 512.0;

/// Impostor PBR material extended with GPU hemi-octahedral billboarding and dithered cross-fade.
pub type EgwImpostorMaterial = ExtendedMaterial<StandardMaterial, EgwImpostorExtension>;

/// Uniform block of [`EgwImpostorExtension`] (mirrors `EgwImpostorUniform` in
/// `egw_impostor.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType, Reflect)]
pub struct EgwImpostorUniform {
    /// `x` = atlas grid cells per axis, `y` = cell pixels, `z` = alpha cutoff, `w` = reserved.
    pub atlas_params: Vec4,
    /// Per-impostor distance cross-fade band: `(fade_in_start, fade_in_end, fade_out_start,
    /// fade_out_end)` in world units.
    pub fade_range: Vec4,
}

/// Bindings for [`EgwImpostorMaterial`] at material slots `100..=103`.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct EgwImpostorExtension {
    #[uniform(100)]
    pub params: EgwImpostorUniform,
    /// Hemi-octahedral sRGB albedo + silhouette alpha atlas.
    #[texture(101)]
    #[sampler(102)]
    pub albedo: Option<Handle<Image>>,
    /// Hemi-octahedral packed model-space Bevy Y-up normals (`n * 0.5 + 0.5`).
    #[texture(103)]
    pub normal: Option<Handle<Image>>,
}

impl MaterialExtension for EgwImpostorExtension {
    fn vertex_shader() -> ShaderRef {
        EGW_IMPOSTOR_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        EGW_IMPOSTOR_SHADER_HANDLE.into()
    }

    fn prepass_vertex_shader() -> ShaderRef {
        EGW_IMPOSTOR_SHADER_HANDLE.into()
    }

    fn prepass_fragment_shader() -> ShaderRef {
        EGW_IMPOSTOR_SHADER_HANDLE.into()
    }

    fn deferred_vertex_shader() -> ShaderRef {
        EGW_IMPOSTOR_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        EGW_IMPOSTOR_SHADER_HANDLE.into()
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// Register the embedded `egw_impostor.wgsl` WESL shader.
pub fn register_egw_impostor_shader(app: &mut App) {
    register_embedded_shader(
        app,
        &EGW_IMPOSTOR_SHADER_HANDLE,
        "egw_impostor.wgsl",
        "embedded://etgold_client/egw_impostor.wesl",
        ShaderKind::Wesl,
        EGW_IMPOSTOR_SHADER_SOURCE,
    );
}

/// Registers the hemi-octahedral impostor shader and [`EgwImpostorMaterial`]'s render pipeline.
#[derive(Debug, Default)]
pub struct EgwImpostorMaterialPlugin;

impl Plugin for EgwImpostorMaterialPlugin {
    fn build(&self, app: &mut App) {
        register_egw_impostor_shader(app);
        app.add_plugins(MaterialPlugin::<EgwImpostorMaterial>::default());
    }
}

/// Whether baked GPU hemi-octahedral impostors should be used on `tier`.
#[must_use]
pub fn octahedral_impostors_enabled(tier: Option<HardwareTier>, env_value: Option<&str>) -> bool {
    let disabled = env_value.is_some_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    });
    !disabled && tier != Some(HardwareTier::Software)
}

/// Decode hemi-octahedral UV `(u, v) in [0, 1]^2` into a unit Bevy Y-up view direction with
/// `y >= 0`. Exact inverse of `hemi_oct_encode` in `egw_impostor.wgsl`.
#[must_use]
pub fn hemi_oct_decode(u: f32, v: f32) -> Vec3 {
    let a = 2.0 * u.clamp(0.0, 1.0) - 1.0;
    let b = 2.0 * v.clamp(0.0, 1.0) - 1.0;
    let ox = 0.5 * (a + b);
    let oz = 0.5 * (a - b);
    let oy = (1.0 - ox.abs() - oz.abs()).max(0.0);
    Vec3::new(ox, oy, oz).normalize_or(Vec3::Y)
}

/// Encode a Bevy Y-up direction (`y >= 0`) to hemi-octahedral UV in `[0, 1]^2`.
#[must_use]
pub fn hemi_oct_encode(dir: Vec3) -> Vec2 {
    let d = Vec3::new(dir.x, dir.y.max(0.0), dir.z);
    let l1 = (d.x.abs() + d.y.abs() + d.z.abs()).max(1e-5);
    let ox = d.x / l1;
    let oz = d.z / l1;
    Vec2::new(0.5 * (ox + oz) + 0.5, 0.5 * (ox - oz) + 0.5).clamp(Vec2::ZERO, Vec2::ONE)
}

/// Baked hemi-octahedral atlas textures and bounding-sphere metadata for one prop archetype.
#[derive(Debug, Clone)]
pub struct BakedImpostorAtlas {
    /// Model-space Bevy Y-up centre of the bounding sphere enclosing the prop.
    pub sphere_center_bevy: Vec3,
    /// Bounding-sphere radius in Quake units (before instance scale).
    pub sphere_radius: f32,
    /// `grid × cell_px` RGBA8 sRGB albedo + silhouette alpha image.
    pub albedo_rgba: Vec<u8>,
    /// `grid × cell_px` RGBA8 linear packed model-space Bevy Y-up normal image.
    pub normal_rgba: Vec<u8>,
    /// Atlas width / height in pixels (`grid * cell_px`).
    pub atlas_dim: u32,
    /// Grid cells per axis.
    pub grid: u32,
    /// Pixels per view cell.
    pub cell_px: u32,
}

/// Convert a linear RGB channel `[0, 1]` to sRGB for storage in an `Rgba8UnormSrgb` atlas.
fn linear_to_srgb_channel(v: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.003_130_8 {
        12.92 * v
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_for_primitive(scene: &GlbScene, prim: &GlbPrimitive) -> Vec3 {
    let factor = prim
        .material
        .and_then(|i| scene.materials.get(i))
        .map_or([1.0; 4], |m| m.base_color_factor);
    let c = Vec3::new(factor[0], factor[1], factor[2]);
    if c.is_finite() {
        // glTF 2.0 `baseColorFactor` is linear RGB; encode to sRGB before writing into the
        // `Rgba8UnormSrgb` impostor atlas (avoiding double-gamma darkening into pitch black),
        // with a mild lift matching W:ET's stock foliage/architecture brightness.
        let lifted = (c * 1.45).clamp(Vec3::ZERO, Vec3::ONE);
        Vec3::new(
            linear_to_srgb_channel(lifted.x),
            linear_to_srgb_channel(lifted.y),
            linear_to_srgb_channel(lifted.z),
        )
    } else {
        Vec3::ONE
    }
}

/// Resolved sRGB RGBA8 texture and alpha-cutout policy for one glTF material during
/// hemi-octahedral impostor baking (#139).
#[derive(Debug, Clone)]
pub struct ImpostorBakeTexture {
    /// Decoded sRGB RGBA8 diffuse texture image.
    pub rgba: image::RgbaImage,
    /// Alpha test threshold (`0..=255`; `None` for opaque materials).
    pub alpha_cutoff: Option<u8>,
    /// `true` when `alphaFunc LT128` (keep pixels strictly below `alpha_cutoff`).
    pub invert_alpha: bool,
    /// `true` when sourced from a Q3 shader (texture already carries full sRGB diffuse color,
    /// ignoring glTF `base_color_factor`).
    pub q3_shader_source: bool,
}

fn glb_mime_hint(mime_type: &str) -> &'static str {
    let lower = mime_type.trim();
    if lower.eq_ignore_ascii_case("image/png") {
        "embedded.png"
    } else if lower.eq_ignore_ascii_case("image/jpeg") || lower.eq_ignore_ascii_case("image/jpg") {
        "embedded.jpg"
    } else if lower.eq_ignore_ascii_case("image/webp") {
        "embedded.webp"
    } else {
        "embedded"
    }
}

fn looks_like_foliage_material(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("leaves")
        || lower.contains("leaf")
        || lower.contains("foliage")
        || lower.contains("branch")
        || lower.contains("needle")
        || lower.contains("fern")
        || lower.contains("bush")
        || lower.contains("hedge")
        || lower.contains("vine")
        || lower.contains("ivy")
}

/// Resolve diffuse textures and alpha-cutout rules for every material in `scene` from either Q3
/// stock shaders (`vfs` + `shaders`) or embedded glTF images (#139).
///
/// Returns `None` if the scene relies on an alpha-cutout stock Q3 shader (or masked glTF
/// texture) whose image cannot be resolved, so callers skip octahedral baking instead of
/// producing opaque black squares on leaf cards.
#[must_use]
pub fn resolve_impostor_bake_textures(
    scene: &GlbScene,
    vfs: Option<&etgold_vfs::Vfs>,
    shaders: Option<&ShaderLibrary>,
) -> Option<Vec<Option<ImpostorBakeTexture>>> {
    let mut out = Vec::with_capacity(scene.materials.len());
    for mat in &scene.materials {
        if let Some(name) = mat.name.as_deref().map(str::trim)
            && super::stock::is_q3_material_name(name)
        {
            let def = shaders.and_then(|lib| lib.get(name));
            let mut alpha_cutoff: Option<u8> = None;
            let mut invert_alpha = false;
            if let Some(def) = def {
                for stage in &def.stages {
                    match stage.alpha_func {
                        Some(AlphaFunc::Ge128) => {
                            alpha_cutoff = Some(128);
                            invert_alpha = false;
                            break;
                        }
                        Some(AlphaFunc::Gt0) => {
                            alpha_cutoff = Some(1);
                            invert_alpha = false;
                            break;
                        }
                        Some(AlphaFunc::Lt128) => {
                            alpha_cutoff = Some(128);
                            invert_alpha = true;
                            break;
                        }
                        None => {}
                    }
                }
                if alpha_cutoff.is_none()
                    && def
                        .surface_parms
                        .intersects(SurfaceParms::ALPHASHADOW | SurfaceParms::TRANSLUCENT)
                {
                    alpha_cutoff = Some(128);
                }
            }
            let foliage_hint = looks_like_foliage_material(name);
            let tex_path = def
                .and_then(|d| d.primary_diffuse_texture())
                .unwrap_or(name);
            let decoded = vfs.and_then(|v| super::load_egw_rgba_image(v, tex_path));
            if let Some(rgba) = decoded {
                let effective_cutoff = alpha_cutoff
                    .or_else(|| (foliage_hint || rgba.pixels().any(|p| p[3] < 240)).then_some(128));
                out.push(Some(ImpostorBakeTexture {
                    rgba,
                    alpha_cutoff: effective_cutoff,
                    invert_alpha,
                    q3_shader_source: true,
                }));
                continue;
            }
            if alpha_cutoff.is_some() || foliage_hint {
                // Missing alpha-tested stock foliage texture: abort baking rather than painting
                // solid opaque squares over leaf cards (#139).
                return None;
            }
            out.push(None);
            continue;
        }

        if let Some(tex_ref) = mat.base_color_texture {
            let alpha_cutoff = match mat.alpha_mode {
                GlbAlphaMode::Opaque => None,
                GlbAlphaMode::Mask => {
                    Some((mat.alpha_cutoff.clamp(0.0, 1.0) * 255.0).round() as u8)
                }
                GlbAlphaMode::Blend => Some(128),
            };
            if let Some(img) = scene.images.get(tex_ref.image)
                && let Some(rgba) = crate::render::bsp_loader::decode_rgba(
                    &img.bytes,
                    glb_mime_hint(&img.mime_type),
                )
            {
                out.push(Some(ImpostorBakeTexture {
                    rgba,
                    alpha_cutoff,
                    invert_alpha: false,
                    q3_shader_source: false,
                }));
                continue;
            }
            if alpha_cutoff.is_some() {
                return None;
            }
        }
        out.push(None);
    }
    Some(out)
}

fn sample_bake_texture(img: &image::RgbaImage, u: f32, v: f32) -> [u8; 4] {
    let w = img.width().max(1);
    let h = img.height().max(1);
    let su = if u.is_finite() {
        u.rem_euclid(1.0)
    } else {
        0.0
    };
    let sv = if v.is_finite() {
        v.rem_euclid(1.0)
    } else {
        0.0
    };
    let tx = ((su * w as f32).floor() as u32).min(w - 1);
    let ty = ((sv * h as f32).floor() as u32).min(h - 1);
    img.get_pixel(tx, ty).0
}

fn factor_tint_for_primitive(scene: &GlbScene, prim: &GlbPrimitive) -> Vec3 {
    let factor = prim
        .material
        .and_then(|i| scene.materials.get(i))
        .map_or([1.0; 4], |m| m.base_color_factor);
    let c = Vec3::new(factor[0], factor[1], factor[2]);
    if c.is_finite() {
        c.clamp(Vec3::ZERO, Vec3::ONE)
    } else {
        Vec3::ONE
    }
}

/// Software-bake a `grid × grid` hemi-octahedral albedo + normal atlas for `scene` (whose
/// geometry is in id Tech 3 Z-up model space, converted to Bevy Y-up inside the baker).
///
/// Honors embedded glTF `AlphaMode::Mask` cutouts; use [`bake_hemi_octahedral_atlas_from_vfs`]
/// when `scene` may reference Q3 stock-shader foliage materials (#139).
///
/// Returns `None` if `scene` contains no finite drawable triangles or references an unresolvable
/// alpha-cutout material.
#[must_use]
pub fn bake_hemi_octahedral_atlas(
    scene: &GlbScene,
    info: Option<&EgwPropModelInfo>,
    grid: u32,
    cell_px: u32,
) -> Option<BakedImpostorAtlas> {
    bake_hemi_octahedral_atlas_from_vfs(scene, info, grid, cell_px, None)
}

/// Like [`bake_hemi_octahedral_atlas`], resolving Q3 stock-shader foliage textures and
/// `alphaFunc` cutouts (`GE128` / `GT0` / `LT128`) from `vfs_shaders` so leaf cards bake with
/// crisp alpha silhouettes instead of opaque black squares (#139).
#[must_use]
pub fn bake_hemi_octahedral_atlas_from_vfs(
    scene: &GlbScene,
    info: Option<&EgwPropModelInfo>,
    grid: u32,
    cell_px: u32,
    vfs_shaders: Option<(&etgold_vfs::Vfs, &ShaderLibrary)>,
) -> Option<BakedImpostorAtlas> {
    let (vfs, shaders) = match vfs_shaders {
        Some((v, s)) => (Some(v), Some(s)),
        None => (None, None),
    };
    let textures = resolve_impostor_bake_textures(scene, vfs, shaders)?;
    bake_hemi_octahedral_atlas_with_textures(scene, info, grid, cell_px, &textures)
}

/// Software-bake a hemi-octahedral atlas using pre-resolved per-material diffuse/alpha textures.
#[must_use]
pub fn bake_hemi_octahedral_atlas_with_textures(
    scene: &GlbScene,
    info: Option<&EgwPropModelInfo>,
    grid: u32,
    cell_px: u32,
    textures: &[Option<ImpostorBakeTexture>],
) -> Option<BakedImpostorAtlas> {
    let grid = grid.clamp(2, 12);
    let cell_px = cell_px.clamp(8, 128);
    let atlas_dim = grid * cell_px;

    // Collect Bevy Y-up triangles `(p, n, uv, srgb, factor_tint, mat_idx)` once.
    struct Tri {
        p: [Vec3; 3],
        n: [Vec3; 3],
        uv: [Vec2; 3],
        srgb: Vec3,
        factor_tint: Vec3,
        mat_idx: Option<usize>,
    }
    let mut tris = Vec::new();
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);

    for prim in &scene.primitives {
        let srgb = srgb_for_primitive(scene, prim);
        let factor_tint = factor_tint_for_primitive(scene, prim);
        let mat_idx = prim.material;
        let count = prim.positions.len();
        for idx in prim.indices.as_chunks::<3>().0 {
            let [i0, i1, i2] = [idx[0] as usize, idx[1] as usize, idx[2] as usize];
            if i0 >= count || i1 >= count || i2 >= count {
                continue;
            }
            let p0 = et_to_bevy_pos(prim.positions[i0]);
            let p1 = et_to_bevy_pos(prim.positions[i1]);
            let p2 = et_to_bevy_pos(prim.positions[i2]);
            if !p0.is_finite() || !p1.is_finite() || !p2.is_finite() {
                continue;
            }
            let face_n = (p1 - p0).cross(p2 - p0).normalize_or(Vec3::Y);
            let vert_n = |i: usize| {
                prim.normals
                    .get(i)
                    .copied()
                    .filter(|n| n.is_finite() && n.length_squared() > 1e-8)
                    .map(et_to_bevy_normal)
                    .unwrap_or(face_n)
            };
            let vert_uv = |i: usize| {
                prim.uvs
                    .get(i)
                    .copied()
                    .filter(|uv| uv.is_finite())
                    .unwrap_or(Vec2::ZERO)
            };
            let n0 = vert_n(i0);
            let n1 = vert_n(i1);
            let n2 = vert_n(i2);
            for p in [p0, p1, p2] {
                lo = lo.min(p);
                hi = hi.max(p);
            }
            tris.push(Tri {
                p: [p0, p1, p2],
                n: [n0, n1, n2],
                uv: [vert_uv(i0), vert_uv(i1), vert_uv(i2)],
                srgb,
                factor_tint,
                mat_idx,
            });
        }
    }

    if tris.is_empty() || !lo.is_finite() || !hi.is_finite() {
        return None;
    }

    // Use `info` bounds if they expand the coarsest LOD slightly so LOD1 and impostor align.
    if let Some(info) = info {
        let a = et_to_bevy_pos(info.bounds_min);
        let b = et_to_bevy_pos(info.bounds_max);
        if a.is_finite() && b.is_finite() {
            lo = lo.min(a.min(b));
            hi = hi.max(a.max(b));
        }
    }

    let center = (lo + hi) * 0.5;
    let radius = ((hi - lo).length() * 0.5).max(8.0);
    let height_span = (hi.y - lo.y).max(1.0);

    let total_px = (atlas_dim as usize) * (atlas_dim as usize);
    let mut albedo = vec![0u8; total_px * 4];
    let mut normal = vec![0u8; total_px * 4];
    let mut depth = vec![f32::NEG_INFINITY; (cell_px as usize) * (cell_px as usize)];

    let inv_r = 1.0 / radius;
    let cell_f = cell_px as f32;
    let max_cell = (cell_px - 1) as i32;

    for cy in 0..grid {
        let v_oct = cy as f32 / (grid - 1) as f32;
        for cx in 0..grid {
            let u_oct = cx as f32 / (grid - 1) as f32;
            let dir = hemi_oct_decode(u_oct, v_oct);
            let up_ref = if dir.y.abs() > 0.99 {
                Vec3::NEG_Z
            } else {
                Vec3::Y
            };
            let right = up_ref.cross(dir).normalize();
            let up = dir.cross(right).normalize();

            depth.fill(f32::NEG_INFINITY);
            let ox_base = (cx * cell_px) as usize;
            let oy_base = (cy * cell_px) as usize;

            for tri in &tris {
                let mat_tex = tri
                    .mat_idx
                    .and_then(|i| textures.get(i))
                    .and_then(Option::as_ref);
                let mut sx = [0.0_f32; 3];
                let mut sy = [0.0_f32; 3];
                let mut sz = [0.0_f32; 3];
                let mut vy = [0.0_f32; 3];
                for k in 0..3 {
                    let rel = tri.p[k] - center;
                    let nx = rel.dot(right) * inv_r; // [-1, 1]
                    let ny = rel.dot(up) * inv_r; // [-1, 1]
                    sx[k] = (nx * 0.5 + 0.5) * cell_f;
                    sy[k] = (0.5 - ny * 0.5) * cell_f;
                    sz[k] = rel.dot(dir);
                    vy[k] = ((tri.p[k].y - lo.y) / height_span).clamp(0.0, 1.0);
                }

                let min_x = (sx[0].min(sx[1]).min(sx[2]).floor() as i32).clamp(0, max_cell);
                let max_x = (sx[0].max(sx[1]).max(sx[2]).ceil() as i32).clamp(0, max_cell);
                let min_y = (sy[0].min(sy[1]).min(sy[2]).floor() as i32).clamp(0, max_cell);
                let max_y = (sy[0].max(sy[1]).max(sy[2]).ceil() as i32).clamp(0, max_cell);

                let denom = (sy[1] - sy[2]) * (sx[0] - sx[2]) + (sx[2] - sx[1]) * (sy[0] - sy[2]);
                if denom.abs() < 1e-6 {
                    continue;
                }
                let inv_denom = 1.0 / denom;

                for py in min_y..=max_y {
                    let fy = py as f32 + 0.5;
                    for px in min_x..=max_x {
                        let fx = px as f32 + 0.5;
                        let w0 = ((sy[1] - sy[2]) * (fx - sx[2]) + (sx[2] - sx[1]) * (fy - sy[2]))
                            * inv_denom;
                        let w1 = ((sy[2] - sy[0]) * (fx - sx[2]) + (sx[0] - sx[2]) * (fy - sy[2]))
                            * inv_denom;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                            continue;
                        }
                        let z = w0 * sz[0] + w1 * sz[1] + w2 * sz[2];
                        let local_idx = (py as usize) * (cell_px as usize) + (px as usize);
                        if z <= depth[local_idx] {
                            continue;
                        }

                        // Evaluate diffuse texture + alpha cutout before committing depth so
                        // transparent leaf-card margins never occlude interior branches (#139).
                        let base_srgb = if let Some(tex) = mat_tex {
                            let uv = tri.uv[0] * w0 + tri.uv[1] * w1 + tri.uv[2] * w2;
                            let px_rgba = sample_bake_texture(&tex.rgba, uv.x, uv.y);
                            if let Some(cutoff) = tex.alpha_cutoff {
                                let discarded = if tex.invert_alpha {
                                    px_rgba[3] >= cutoff
                                } else {
                                    px_rgba[3] < cutoff
                                };
                                if discarded {
                                    continue;
                                }
                            }
                            let sample_rgb = Vec3::new(
                                f32::from(px_rgba[0]) / 255.0,
                                f32::from(px_rgba[1]) / 255.0,
                                f32::from(px_rgba[2]) / 255.0,
                            );
                            if tex.q3_shader_source {
                                sample_rgb
                            } else {
                                sample_rgb * tri.factor_tint
                            }
                        } else {
                            tri.srgb
                        };

                        depth[local_idx] = z;

                        // Subtle base-to-top AO (0.82..1.0) so canopies and buildings read with
                        // grounded depth at 20–50k units.
                        let h_frac = w0 * vy[0] + w1 * vy[1] + w2 * vy[2];
                        let ao = 0.82 + 0.18 * h_frac;
                        let rgb = (base_srgb * ao).clamp(Vec3::ZERO, Vec3::ONE);
                        let mut n =
                            (tri.n[0] * w0 + tri.n[1] * w1 + tri.n[2] * w2).normalize_or(Vec3::Y);
                        if n.dot(dir) < 0.0 {
                            n = -n;
                        }

                        let ax = ox_base + px as usize;
                        let ay = oy_base + py as usize;
                        let dst = (ay * (atlas_dim as usize) + ax) * 4;
                        albedo[dst] = (rgb.x * 255.0).round() as u8;
                        albedo[dst + 1] = (rgb.y * 255.0).round() as u8;
                        albedo[dst + 2] = (rgb.z * 255.0).round() as u8;
                        albedo[dst + 3] = 255;

                        normal[dst] = ((n.x * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                        normal[dst + 1] = ((n.y * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                        normal[dst + 2] = ((n.z * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8;
                        normal[dst + 3] = 255;
                    }
                }
            }

            // 1-pixel colour/normal edge bleed inside this cell so linear filtering never samples
            // black borders around the silhouette.
            dilate_cell_border(
                &mut albedo,
                &mut normal,
                atlas_dim as usize,
                ox_base,
                oy_base,
                cell_px as usize,
            );
        }
    }

    Some(BakedImpostorAtlas {
        sphere_center_bevy: center,
        sphere_radius: radius,
        albedo_rgba: albedo,
        normal_rgba: normal,
        atlas_dim,
        grid,
        cell_px,
    })
}

fn dilate_cell_border(
    albedo: &mut [u8],
    normal: &mut [u8],
    atlas_dim: usize,
    ox: usize,
    oy: usize,
    cell: usize,
) {
    let mut writes: Vec<(usize, [u8; 3], [u8; 3])> = Vec::new();
    for ly in 0..cell {
        for lx in 0..cell {
            let dst = ((oy + ly) * atlas_dim + (ox + lx)) * 4;
            if albedo[dst + 3] != 0 {
                continue;
            }
            let mut ar = 0u32;
            let mut ag = 0u32;
            let mut ab = 0u32;
            let mut nr = 0u32;
            let mut ng = 0u32;
            let mut nb = 0u32;
            let mut n = 0u32;
            for dy in -1i32..=1 {
                let ny = ly as i32 + dy;
                if ny < 0 || ny >= cell as i32 {
                    continue;
                }
                for dx in -1i32..=1 {
                    let nx = lx as i32 + dx;
                    if (dx == 0 && dy == 0) || nx < 0 || nx >= cell as i32 {
                        continue;
                    }
                    let src = ((oy + ny as usize) * atlas_dim + (ox + nx as usize)) * 4;
                    if albedo[src + 3] != 0 {
                        ar += u32::from(albedo[src]);
                        ag += u32::from(albedo[src + 1]);
                        ab += u32::from(albedo[src + 2]);
                        nr += u32::from(normal[src]);
                        ng += u32::from(normal[src + 1]);
                        nb += u32::from(normal[src + 2]);
                        n += 1;
                    }
                }
            }
            if let Some(ar_avg) = ar.checked_div(n) {
                writes.push((
                    dst,
                    [ar_avg as u8, (ag / n) as u8, (ab / n) as u8],
                    [(nr / n) as u8, (ng / n) as u8, (nb / n) as u8],
                ));
            }
        }
    }
    for (dst, rgb, nrm) in writes {
        albedo[dst] = rgb[0];
        albedo[dst + 1] = rgb[1];
        albedo[dst + 2] = rgb[2];
        // Alpha stays 0 so silhouette stays crisp; only RGB bleeds for bilinear taps.
        normal[dst] = nrm[0];
        normal[dst + 1] = nrm[1];
        normal[dst + 2] = nrm[2];
    }
}

/// Convert raw baked atlas bytes into a clamped linear-filtered Bevy [`Image`].
#[must_use]
pub fn build_impostor_atlas_image(dim: u32, rgba: Vec<u8>, format: TextureFormat) -> Image {
    let mut img = Image::new(
        Extent3d {
            width: dim,
            height: dim,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        format,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Nearest,
        ..default()
    });
    img
}

/// Create an [`EgwImpostorMaterial`] from a [`BakedImpostorAtlas`] and optional shader distance
/// fade band `(fade_in_start, fade_in_end, fade_out_start, fade_out_end)`.
pub fn create_impostor_material(
    atlas: &BakedImpostorAtlas,
    fade_range: Vec4,
    images: &mut Assets<Image>,
    impostor_materials: &mut Assets<EgwImpostorMaterial>,
) -> Handle<EgwImpostorMaterial> {
    let albedo = images.add(build_impostor_atlas_image(
        atlas.atlas_dim,
        atlas.albedo_rgba.clone(),
        TextureFormat::Rgba8UnormSrgb,
    ));
    let normal = images.add(build_impostor_atlas_image(
        atlas.atlas_dim,
        atlas.normal_rgba.clone(),
        TextureFormat::Rgba8Unorm,
    ));
    impostor_materials.add(EgwImpostorMaterial {
        base: StandardMaterial {
            base_color: Color::WHITE,
            alpha_mode: AlphaMode::Mask(IMPOSTOR_ALPHA_CUTOFF),
            perceptual_roughness: 0.92,
            reflectance: 0.16,
            double_sided: true,
            cull_mode: None,
            ..default()
        },
        extension: EgwImpostorExtension {
            params: EgwImpostorUniform {
                atlas_params: Vec4::new(
                    atlas.grid as f32,
                    atlas.cell_px as f32,
                    IMPOSTOR_ALPHA_CUTOFF,
                    0.0,
                ),
                fade_range,
            },
            albedo: Some(albedo),
            normal: Some(normal),
        },
    })
}

/// Build a single-instance GPU billboard mesh centred at `sphere_center_bevy` with half-size
/// `sphere_radius` for [`EgwImpostorMaterial`].
#[must_use]
pub fn build_gpu_impostor_quad_mesh(sphere_center_bevy: Vec3, sphere_radius: f32) -> Mesh {
    let mut builder = ImpostorChunkBuilder::default();
    builder.push(sphere_center_bevy, sphere_radius, 0.0, [1.0, 1.0, 1.0, 1.0]);
    builder
        .build()
        .expect("single impostor quad always produces a mesh")
        .0
}

/// Accumulates multiple prop impostors of the same archetype within one spatial chunk into a
/// single GPU-billboarded [`Mesh`] + tight conservative [`bevy::camera::primitives::Aabb`],
/// collapsing dozens or hundreds of distant props into 1 entity and 1 draw call (#139).
#[derive(Debug, Default)]
pub struct ImpostorChunkBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    uvs_b: Vec<[f32; 2]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
    aabb_min: Vec3,
    aabb_max: Vec3,
    count: usize,
}

impl ImpostorChunkBuilder {
    /// Append one billboard instance centred at `center_bevy` with radius `radius` and Y-up yaw
    /// `yaw_rad`.
    pub fn push(&mut self, center_bevy: Vec3, radius: f32, yaw_rad: f32, color: [f32; 4]) {
        if !center_bevy.is_finite() || !radius.is_finite() || radius <= 0.0 || !yaw_rad.is_finite()
        {
            return;
        }
        let Ok(base) = u32::try_from(self.positions.len()) else {
            return;
        };
        let pos = center_bevy.to_array();
        let meta = [radius, yaw_rad];
        self.positions.extend_from_slice(&[pos; 4]);
        self.normals.extend_from_slice(&[[0.0, 1.0, 0.0]; 4]);
        self.uvs
            .extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        self.uvs_b.extend_from_slice(&[meta; 4]);
        self.colors.extend_from_slice(&[color; 4]);
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);

        let ext = Vec3::splat(radius);
        let lo = center_bevy - ext;
        let hi = center_bevy + ext;
        if self.count == 0 {
            self.aabb_min = lo;
            self.aabb_max = hi;
        } else {
            self.aabb_min = self.aabb_min.min(lo);
            self.aabb_max = self.aabb_max.max(hi);
        }
        self.count += 1;
    }

    /// Number of billboard quads accumulated.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.count
    }

    /// Whether no billboards have been added.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Build the combined chunk mesh and its conservative world-space AABB (`None` if empty).
    #[must_use]
    pub fn build(self) -> Option<(Mesh, bevy::camera::primitives::Aabb)> {
        if self.count == 0 {
            return None;
        }
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_1, self.uvs_b);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        mesh.insert_indices(Indices::U32(self.indices));
        let aabb = bevy::camera::primitives::Aabb::from_min_max(self.aabb_min, self.aabb_max);
        Some((mesh, aabb))
    }
}

/// Spatial chunk key `(cx, cy)` for world XY position `origin_xy` (id Tech 3 Z-up).
#[must_use]
pub fn impostor_chunk_key(origin_xy: [f32; 2]) -> (i32, i32) {
    (
        (origin_xy[0] / IMPOSTOR_CHUNK_SIZE).floor() as i32,
        (origin_xy[1] / IMPOSTOR_CHUNK_SIZE).floor() as i32,
    )
}

#[cfg(test)]
mod tests {
    use etgold_models::GlbMaterial;

    use super::*;

    #[test]
    fn hemi_octahedral_encode_decode_round_trips_hemisphere() {
        let dirs = [
            Vec3::Y,
            Vec3::X,
            Vec3::NEG_X,
            Vec3::Z,
            Vec3::NEG_Z,
            Vec3::new(1.0, 1.0, 1.0).normalize(),
            Vec3::new(-0.6, 0.5, 0.62).normalize(),
            Vec3::new(0.3, 0.9, -0.31).normalize(),
        ];
        for dir in dirs {
            let uv = hemi_oct_encode(dir);
            assert!(uv.cmpge(Vec2::ZERO).all() && uv.cmple(Vec2::ONE).all());
            let back = hemi_oct_decode(uv.x, uv.y);
            assert!(
                dir.distance(back) < 1e-4,
                "dir={dir} -> uv={uv} -> back={back}"
            );
        }
    }

    #[test]
    fn bake_hemi_octahedral_atlas_rasterizes_silhouette_and_normals() {
        // Simple upright pyramid in id Tech 3 Z-up space.
        let scene = GlbScene {
            primitives: vec![GlbPrimitive {
                node_name: Some("canopy".to_owned()),
                mesh_name: None,
                material: Some(0),
                positions: vec![
                    Vec3::new(-40.0, -40.0, 0.0),
                    Vec3::new(40.0, -40.0, 0.0),
                    Vec3::new(40.0, 40.0, 0.0),
                    Vec3::new(-40.0, 40.0, 0.0),
                    Vec3::new(0.0, 0.0, 160.0),
                ],
                normals: vec![Vec3::Z; 5],
                uvs: vec![Vec2::ZERO; 5],
                colors: None,
                indices: vec![0, 1, 4, 1, 2, 4, 2, 3, 4, 3, 0, 4, 0, 2, 1, 0, 3, 2],
            }],
            materials: vec![GlbMaterial {
                base_color_factor: [0.2, 0.5, 0.15, 1.0],
                ..GlbMaterial::default()
            }],
            ..GlbScene::default()
        };

        let atlas = bake_hemi_octahedral_atlas(&scene, None, 4, 24).expect("baked atlas");
        assert_eq!(atlas.atlas_dim, 96);
        assert_eq!(atlas.albedo_rgba.len(), 96 * 96 * 4);
        assert_eq!(atlas.normal_rgba.len(), 96 * 96 * 4);
        assert!(atlas.sphere_radius > 80.0);

        let covered = atlas
            .albedo_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 255)
            .count();
        assert!(
            covered > 200,
            "expected covered silhouette pixels, got {covered}"
        );
        assert!(
            covered < 96 * 96,
            "expected transparent background around silhouette"
        );
    }

    #[test]
    fn chunk_builder_packs_multiple_impostors_with_conservative_aabb() {
        let mut builder = ImpostorChunkBuilder::default();
        builder.push(Vec3::new(100.0, 50.0, -200.0), 80.0, 0.5, [1.0; 4]);
        builder.push(Vec3::new(500.0, 70.0, -600.0), 120.0, 1.2, [1.0; 4]);
        assert_eq!(builder.len(), 2);
        let (mesh, aabb) = builder.build().expect("chunk mesh");
        assert_eq!(mesh.count_vertices(), 8);
        assert!(aabb.min().x <= 20.0 && aabb.max().x >= 620.0);
        assert!(aabb.min().y <= -50.0 && aabb.max().y >= 190.0);
    }

    #[test]
    fn impostor_shader_declares_extension_bindings_and_entry_points() {
        for binding in 100..=103 {
            assert!(
                EGW_IMPOSTOR_SHADER_SOURCE.contains(&format!("@binding({binding})")),
                "missing @binding({binding})"
            );
        }
        assert!(EGW_IMPOSTOR_SHADER_SOURCE.contains("fn vertex("));
        assert!(EGW_IMPOSTOR_SHADER_SOURCE.contains("fn fragment("));
        assert!(EGW_IMPOSTOR_SHADER_SOURCE.contains("hemi_oct_encode"));
    }

    #[test]
    fn bake_hemi_octahedral_atlas_honors_q3_shader_alpha_cutout_and_skips_missing() {
        // Build a 16x16 foliage texture: green opaque circle in center, transparent corners.
        let mut leaf_img = image::RgbaImage::new(16, 16);
        for y in 0..16 {
            for x in 0..16 {
                let dx = x as f32 - 7.5;
                let dy = y as f32 - 7.5;
                let px = if dx * dx + dy * dy <= 16.0 {
                    image::Rgba([45, 165, 50, 255])
                } else {
                    image::Rgba([0, 0, 0, 0])
                };
                leaf_img.put_pixel(x, y, px);
            }
        }
        let mut png_bytes = Vec::new();
        leaf_img
            .write_to(
                &mut std::io::Cursor::new(&mut png_bytes),
                image::ImageFormat::Png,
            )
            .expect("encode leaf png");

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!(
            "etgold_impostor_alpha_{}_{}",
            std::process::id(),
            nanos
        ));
        let tex_dir = root.join("etmain/models/mapobjects/tree_temperate_sd");
        std::fs::create_dir_all(&tex_dir).expect("create tex dir");
        std::fs::write(tex_dir.join("leaves_temperate1.png"), &png_bytes).expect("write png");
        let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, &root, "etmain"))
            .expect("mount vfs");

        let mut shaders = ShaderLibrary::new();
        shaders.add_script(
            r#"
            models/mapobjects/tree_temperate_sd/leaves_temperate1
            {
                surfaceparm alphashadow
                cull none
                {
                    map models/mapobjects/tree_temperate_sd/leaves_temperate1.png
                    alphaFunc GE128
                }
            }
            "#,
        );

        // Single upright leaf card quad in id Tech 3 Z-up space with dark/zero base_color_factor.
        let scene = GlbScene {
            primitives: vec![GlbPrimitive {
                node_name: Some("leaf_card".to_owned()),
                mesh_name: None,
                material: Some(0),
                positions: vec![
                    Vec3::new(-64.0, 0.0, 0.0),
                    Vec3::new(64.0, 0.0, 0.0),
                    Vec3::new(64.0, 0.0, 128.0),
                    Vec3::new(-64.0, 0.0, 128.0),
                ],
                normals: vec![Vec3::Y; 4],
                uvs: vec![
                    Vec2::new(0.0, 1.0),
                    Vec2::new(1.0, 1.0),
                    Vec2::new(1.0, 0.0),
                    Vec2::new(0.0, 0.0),
                ],
                colors: None,
                indices: vec![0, 1, 2, 0, 2, 3],
            }],
            materials: vec![GlbMaterial {
                name: Some("models/mapobjects/tree_temperate_sd/leaves_temperate1".to_owned()),
                base_color_factor: [0.0, 0.0, 0.0, 1.0],
                ..GlbMaterial::default()
            }],
            ..GlbScene::default()
        };

        // Without VFS/texture, alpha-tested stock foliage skips baking rather than emitting black
        // opaque squares (#139 comment #2).
        assert!(bake_hemi_octahedral_atlas(&scene, None, 2, 16).is_none());

        // With VFS + shader library, leaf card bakes green silhouette with transparent corners.
        let atlas =
            bake_hemi_octahedral_atlas_from_vfs(&scene, None, 3, 24, Some((&vfs, &shaders)))
                .expect("alpha-cutout foliage atlas");
        let opaque_pixels: Vec<&[u8; 4]> = atlas
            .albedo_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 255)
            .collect();
        assert!(
            !opaque_pixels.is_empty(),
            "leaf silhouette must be rasterized"
        );
        let transparent_pixels = atlas
            .albedo_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 0)
            .count();
        let opaque_count = opaque_pixels.len();
        assert!(
            transparent_pixels > opaque_count,
            "transparent leaf corners must stay cut out ({transparent_pixels} vs {opaque_count})",
        );
        for px in opaque_pixels {
            assert!(
                px[1] > px[0] && px[1] > px[2],
                "baked leaf pixels should be green, not black squares: {px:?}"
            );
        }

        // Embedded glTF AlphaMode::Mask texture also cuts out transparent corners automatically.
        let embedded_scene = GlbScene {
            primitives: scene.primitives,
            materials: vec![GlbMaterial {
                name: Some("PbrLeaves".to_owned()),
                base_color_factor: [1.0, 1.0, 1.0, 1.0],
                base_color_texture: Some(etgold_models::GlbTextureRef {
                    image: 0,
                    tex_coord: 0,
                }),
                alpha_mode: GlbAlphaMode::Mask,
                alpha_cutoff: 0.5,
                ..GlbMaterial::default()
            }],
            images: vec![etgold_models::GlbImage {
                name: Some("leaf".to_owned()),
                mime_type: "image/png".to_owned(),
                bytes: png_bytes,
            }],
            ..GlbScene::default()
        };
        let embedded_atlas =
            bake_hemi_octahedral_atlas(&embedded_scene, None, 3, 24).expect("embedded mask atlas");
        let emb_opaque = embedded_atlas
            .albedo_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 255)
            .count();
        let emb_trans = embedded_atlas
            .albedo_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] == 0)
            .count();
        assert!(emb_opaque > 0 && emb_trans > emb_opaque);

        let _ = std::fs::remove_dir_all(&root);
    }
}
