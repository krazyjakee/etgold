//! Visual Lab tinted alpha / stained-glass sun light projections.
//!
//! Because standard raster Cascaded Shadow Maps store depth only (no RGB transmittance), this
//! module identifies sunlit translucent colored/stained glass BSP surfaces at map load — filtering
//! out opaque brushes and neutral/clear/grey window panes by chroma saturation — and projects
//! subtle colored light-cookie quads onto receiving interior floors and walls along the map's
//! `q3map_sun` direction.
//!
//! - Gated behind `r_expTintedGlassShadows` (`0`/`1`, default `0`, toggles live without reload).
//! - Hard-capped at [`MAX_TINTED_GLASS_COOKIES`] PVS-culled projections per map with physically
//!   restrained intensity so indoor readability and player contrast are never compromised.
//! - Zero runtime overhead and clean auto-bypass when `r_shadowQuality 0`, no `q3map_sun`, no
//!   tinted glass on the map, or `VisualPreset::Classic`.

use std::collections::HashMap;

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, Face, TextureDimension, TextureFormat};
use etgold_bsp::{BspMap, FaceType};
use etgold_physics::{ClipMap, MASK_SOLID, SURF_NODRAW, SURF_SKY};
use etgold_shader::{RgbGen, ShaderDef, SurfaceParms};
use image::RgbaImage;

use super::{CachedEffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets};
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster, all_scene_layers};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::lighting::MapEntity;
use crate::render::material::{map_alpha_mode, primary_diffuse_stage};
use crate::render::presets::RenderSettings;

/// Hard cap on projected stained-glass light cookies spawned per map.
pub const MAX_TINTED_GLASS_COOKIES: usize = 32;

/// Maximum ray projection distance (Quake units) from a sunlit tinted-glass window to an interior
/// receiving floor or wall.
const TINTED_GLASS_MAX_PROJECTION_DIST: f32 = 768.0;

/// Minimum sRGB chroma saturation `max(r,g,b) - min(r,g,b)` required to classify a translucent
/// glass shader as colored/stained (excludes neutral/clear/grey panes).
const TINTED_GLASS_MIN_CHROMA: f32 = 0.14;

/// Maximum average alpha for non-blend-stage glass textures to count as translucent.
const TINTED_GLASS_MAX_AVG_ALPHA: f32 = 0.96;

/// Normal offset (Quake units) lifting each light-cookie quad off the receiving brush face to
/// prevent Z-fighting.
const TINTED_GLASS_SURFACE_OFFSET: f32 = 0.35;

/// One precomputed interior stained-glass sunlight projection spec extracted at map load.
#[derive(Debug, Clone, PartialEq)]
pub struct TintedGlassProjectionSpec {
    /// Receiving floor/wall impact point in Bevy Y-up world space (before normal offset).
    pub hit_pos_bevy: Vec3,
    /// Unit outward normal of the receiving surface in Bevy Y-up space.
    pub hit_normal_bevy: Vec3,
    /// Unit tangent axis on the receiving plane.
    pub right_bevy: Vec3,
    /// Unit bitangent axis on the receiving plane (`right.cross(up) == hit_normal`).
    pub up_bevy: Vec3,
    /// Half-width and half-height of the projected light pool in Quake units.
    pub half_extents: Vec2,
    /// Saturated linear RGB tint of the transmitted sunlight.
    pub tint_linear: Vec3,
    /// Physically restrained cookie opacity/strength in `[0.06, 0.28]`.
    pub opacity: f32,
    /// PVS clusters at the receiving hit location for per-view PVS culling.
    pub clusters: Vec<i32>,
    /// Sorting priority (larger, more vivid sunlit windows win when capped).
    pub priority_area: f32,
}

/// Per-map stained-glass projection specs extracted at map load.
#[derive(Resource, Debug, Clone, Default)]
pub struct TintedGlassProjections {
    /// Capped, priority-sorted stained-glass projection specs (`<= MAX_TINTED_GLASS_COOKIES`).
    pub specs: Vec<TintedGlassProjectionSpec>,
    /// Total sunlit colored/stained-glass BSP faces detected on the current map.
    pub surface_count: usize,
}

/// Marker component for spawned stained-glass light-cookie quad entities.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct TintedGlassCookieEntity;

/// Returns `true` when `shader` is a candidate translucent glass shader (excluding sky, nodraw,
/// decals, water, and opaque non-translucent brushes).
#[must_use]
pub fn is_translucent_glass_shader(shader: &ShaderDef) -> bool {
    if shader.is_sky() || shader.is_nodraw() || shader.polygon_offset || shader.pbr_hint.is_water {
        return false;
    }
    if !shader.pbr_hint.is_glass {
        return false;
    }
    let translucent_blend = matches!(
        map_alpha_mode(shader),
        AlphaMode::Blend | AlphaMode::Add | AlphaMode::Multiply
    );
    translucent_blend || shader.surface_parms.contains(SurfaceParms::TRANSLUCENT)
}

/// Evaluates whether a translucent glass shader + optional decoded diffuse RGBA image represents
/// genuinely colored/stained glass rather than neutral/clear/grey or opaque glass.
///
/// Returns `Some((linear_tint_rgb, srgb_chroma))` when accepted, `None` when excluded.
#[must_use]
pub fn evaluate_tinted_glass_color(
    rgba: Option<&RgbaImage>,
    shader: &ShaderDef,
) -> Option<(Vec3, f32)> {
    evaluate_tinted_glass_color_rgba(
        rgba.map(|img| (img.width(), img.height(), img.as_raw().as_slice())),
        shader,
    )
}

/// Evaluates whether a translucent glass shader + optional raw RGBA8 diffuse buffer (`w * h * 4`
/// bytes, mip 0) represents genuinely colored/stained glass, allowing map loading to reuse
/// already-staged diffuse images without re-reading VFS.
#[must_use]
pub fn evaluate_tinted_glass_color_rgba(
    rgba: Option<(u32, u32, &[u8])>,
    shader: &ShaderDef,
) -> Option<(Vec3, f32)> {
    if !is_translucent_glass_shader(shader) {
        return None;
    }
    let translucent_blend = matches!(
        map_alpha_mode(shader),
        AlphaMode::Blend | AlphaMode::Add | AlphaMode::Multiply
    );
    let const_tint = primary_diffuse_stage(shader).and_then(|st| match st.rgb_gen {
        RgbGen::Const(c) => Some(Vec3::new(c.x, c.y, c.z).clamp(Vec3::ZERO, Vec3::ONE)),
        _ => None,
    });

    let (srgb, avg_alpha) = if let Some((w, h, data)) = rgba {
        if w == 0 || h == 0 {
            return None;
        }
        let expected_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if data.len() < expected_bytes {
            return None;
        }
        let step_x = (w / 64).max(1);
        let step_y = (h / 64).max(1);
        let mut rgb_sum = Vec3::ZERO;
        let mut weight_sum = 0.0_f32;
        let mut alpha_sum = 0.0_f32;
        let mut count = 0.0_f32;
        for y in (0..h).step_by(step_y as usize) {
            let row_offset = (y as usize) * (w as usize) * 4;
            for x in (0..w).step_by(step_x as usize) {
                let idx = row_offset + (x as usize) * 4;
                let r = f32::from(data[idx]) / 255.0;
                let g = f32::from(data[idx + 1]) / 255.0;
                let b = f32::from(data[idx + 2]) / 255.0;
                let a = f32::from(data[idx + 3]) / 255.0;
                // Weight slightly by alpha so transparent cutouts don't dilute the pane hue.
                let weight = a.max(0.05);
                rgb_sum += Vec3::new(r, g, b) * weight;
                weight_sum += weight;
                alpha_sum += a;
                count += 1.0;
            }
        }
        if count <= 0.0 || weight_sum <= 0.0 {
            return None;
        }
        let mut avg_rgb = (rgb_sum / weight_sum).clamp(Vec3::ZERO, Vec3::ONE);
        if let Some(ct) = const_tint {
            avg_rgb = (avg_rgb * ct).clamp(Vec3::ZERO, Vec3::ONE);
        }
        (avg_rgb, (alpha_sum / count).clamp(0.0, 1.0))
    } else {
        let ct = const_tint?;
        (ct, 0.5)
    };

    if !translucent_blend && avg_alpha >= TINTED_GLASS_MAX_AVG_ALPHA {
        return None;
    }

    let c_max = srgb.x.max(srgb.y).max(srgb.z);
    let c_min = srgb.x.min(srgb.y).min(srgb.z);
    let chroma = c_max - c_min;
    if c_max < 0.18 || chroma < TINTED_GLASS_MIN_CHROMA {
        return None;
    }

    // Normalize peak channel toward 1.0 so deep stained glass projects a clear hue without turning
    // muddily dark, then convert sRGB -> linear.
    let boosted = (srgb / c_max.max(1e-4)).clamp(Vec3::ZERO, Vec3::ONE);
    let lin = Color::srgb(boosted.x, boosted.y, boosted.z).to_linear();
    let linear_tint = Vec3::new(lin.red, lin.green, lin.blue).clamp(Vec3::ZERO, Vec3::ONE);
    Some((linear_tint, chroma.clamp(0.0, 1.0)))
}

/// Extracts sunlit stained-glass interior projection specs from `bsp` and `clip` given a map of
/// `shader_idx -> (linear_tint, chroma)` and the map's `q3map_sun` direction (Z-up, pointing
/// toward the sun) and linear sun colour.
#[must_use]
pub fn extract_tinted_glass_projections(
    bsp: &BspMap,
    clip: &ClipMap,
    shader_tints: &HashMap<usize, (Vec3, f32)>,
    sun_dir_et: glam::Vec3,
    sun_color_linear: Vec3,
) -> TintedGlassProjections {
    if shader_tints.is_empty() || !sun_dir_et.is_finite() || sun_dir_et.length_squared() < 1e-6 {
        return TintedGlassProjections::default();
    }
    let sun_dir = sun_dir_et.normalize();
    let ray_dir = -sun_dir;
    let sun_rgb = sun_color_linear.clamp(Vec3::splat(0.25), Vec3::ONE);

    let face_range = bsp
        .worldspawn_model()
        .map(|m| m.face_range)
        .unwrap_or(0..bsp.faces.len());

    let mut surface_count = 0usize;
    let mut specs: Vec<TintedGlassProjectionSpec> = Vec::new();

    for face_idx in face_range {
        let Some(face) = bsp.faces.get(face_idx) else {
            continue;
        };
        if !matches!(face.face_type, FaceType::Planar | FaceType::Mesh) {
            continue;
        }
        let Ok(shader_idx) = usize::try_from(face.shader_num) else {
            continue;
        };
        let Some(&(glass_tint_linear, chroma)) = shader_tints.get(&shader_idx) else {
            continue;
        };
        let Some(verts) = bsp.face_vertices(face) else {
            continue;
        };
        if verts.len() < 3 {
            continue;
        }

        // Compute centroid and average outward normal in ET Z-up space.
        let mut center_et = glam::Vec3::ZERO;
        let mut normal_sum = glam::Vec3::ZERO;
        let mut valid_verts = 0u32;
        for v in verts {
            if !v.position.is_finite() {
                continue;
            }
            center_et += v.position;
            if v.normal.is_finite() {
                normal_sum += v.normal;
            }
            valid_verts += 1;
        }
        if valid_verts < 3 {
            continue;
        }
        center_et /= valid_verts as f32;

        let face_normal = if normal_sum.length_squared() > 1e-4 {
            normal_sum.normalize()
        } else {
            (verts[1].position - verts[0].position)
                .cross(verts[2].position - verts[0].position)
                .normalize_or_zero()
        };
        if face_normal.length_squared() < 0.25 {
            continue;
        }

        // Require the window face to catch non-grazing sunlight.
        let cos_inc = face_normal.dot(sun_dir).abs();
        if cos_inc <= 0.12 {
            continue;
        }

        // Measure window width / height in its own plane.
        let ref_up = if face_normal.z.abs() < 0.9 {
            glam::Vec3::Z
        } else {
            glam::Vec3::X
        };
        let u_et = ref_up.cross(face_normal).normalize_or_zero();
        let v_et = face_normal.cross(u_et).normalize_or_zero();
        if u_et.length_squared() < 0.25 || v_et.length_squared() < 0.25 {
            continue;
        }
        let mut u_min = f32::INFINITY;
        let mut u_max = f32::NEG_INFINITY;
        let mut v_min = f32::INFINITY;
        let mut v_max = f32::NEG_INFINITY;
        for v in verts {
            if !v.position.is_finite() {
                continue;
            }
            let rel = v.position - center_et;
            let du = rel.dot(u_et);
            let dv = rel.dot(v_et);
            u_min = u_min.min(du);
            u_max = u_max.max(du);
            v_min = v_min.min(dv);
            v_max = v_max.max(dv);
        }
        let half_w = ((u_max - u_min) * 0.5).max(0.0);
        let half_h = ((v_max - v_min) * 0.5).max(0.0);
        if half_w < 4.0 || half_h < 4.0 {
            continue;
        }

        surface_count += 1;

        // Cast sun ray through the glass into the interior until it hits a solid floor/wall.
        let end_et = center_et + ray_dir * TINTED_GLASS_MAX_PROJECTION_DIST;
        let mut tr = clip.box_trace(
            center_et + ray_dir * 4.0,
            end_et,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_SOLID,
        );
        if tr.start_solid {
            tr = clip.box_trace(
                center_et + ray_dir * 16.0,
                end_et,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_SOLID,
            );
        }
        if tr.all_solid
            || tr.start_solid
            || tr.fraction >= 0.999
            || tr.fraction <= 0.001
            || (tr.surface_flags & (SURF_SKY | SURF_NODRAW)) != 0
            || tr.plane_normal.length_squared() < 0.25
            || !tr.end_pos.is_finite()
            || !tr.plane_normal.is_finite()
        {
            continue;
        }

        let recv_cos = tr.plane_normal.dot(sun_dir);
        if recv_cos <= 0.08 {
            continue;
        }

        let hit_pos_bevy = et_to_bevy_pos(tr.end_pos);
        let hit_normal_bevy = et_to_bevy_normal(tr.plane_normal).normalize_or(Vec3::Y);
        if !hit_pos_bevy.is_finite() || !hit_normal_bevy.is_finite() {
            continue;
        }

        // Deduplicate closely overlapping projections on the same receiving surface (e.g.
        // multi-face split window panes projecting onto the same floor patch).
        if specs.iter().any(|existing| {
            existing.hit_pos_bevy.distance_squared(hit_pos_bevy) < 20.0 * 20.0
                && existing.hit_normal_bevy.dot(hit_normal_bevy) > 0.92
        }) {
            continue;
        }

        let u_bevy = et_to_bevy_normal(u_et);
        let proj_u = u_bevy - hit_normal_bevy * u_bevy.dot(hit_normal_bevy);
        let right_bevy = if proj_u.length_squared() > 1e-4 {
            proj_u.normalize()
        } else {
            hit_normal_bevy.any_orthonormal_pair().0
        };
        let up_bevy = hit_normal_bevy.cross(right_bevy).normalize_or_zero();
        if up_bevy.length_squared() < 0.25 {
            continue;
        }

        let stretch = (1.0 / recv_cos.max(0.35)).min(2.2);
        let pool_half_w = (half_w * 0.95).clamp(8.0, 192.0);
        let pool_half_h = (half_h * stretch * 0.95).clamp(8.0, 192.0);
        let dist = (tr.end_pos - center_et).length();
        let dist_fade = (1.0 - dist / TINTED_GLASS_MAX_PROJECTION_DIST).clamp(0.0, 1.0);
        let opacity =
            ((0.10 + chroma * 0.18) * cos_inc.sqrt() * recv_cos.sqrt() * (0.4 + 0.6 * dist_fade))
                .clamp(0.06, 0.28);
        let tint_linear = (glass_tint_linear * sun_rgb).clamp(Vec3::ZERO, Vec3::ONE);
        let cluster = bsp.point_cluster(tr.end_pos + tr.plane_normal * 2.0);
        let clusters = if cluster >= 0 {
            vec![cluster]
        } else {
            Vec::new()
        };

        specs.push(TintedGlassProjectionSpec {
            hit_pos_bevy,
            hit_normal_bevy,
            right_bevy,
            up_bevy,
            half_extents: Vec2::new(pool_half_w, pool_half_h),
            tint_linear,
            opacity,
            clusters,
            priority_area: pool_half_w * pool_half_h * chroma * (0.5 + 0.5 * dist_fade),
        });
    }

    specs.sort_by(|a, b| b.priority_area.total_cmp(&a.priority_area));
    specs.truncate(MAX_TINTED_GLASS_COOKIES);

    TintedGlassProjections {
        specs,
        surface_count,
    }
}

/// Builds a soft feathered rounded-window cookie texture (`32x32` `Rgba8UnormSrgb`) so projected
/// stained-glass sunlight pools blend gently into interior floors and walls without harsh edges.
fn build_tinted_glass_cookie_image() -> Image {
    const SIZE: u32 = 32;
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        let ny = ((y as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
        for x in 0..SIZE {
            let nx = ((x as f32 + 0.5) / SIZE as f32) * 2.0 - 1.0;
            // Superellipse (rounded window rectangle) with soft Gaussian-like perimeter falloff.
            let r = (nx.abs().powf(3.2) + ny.abs().powf(3.2)).powf(1.0 / 3.2);
            let t = (1.0 - ((r - 0.52) / 0.48).clamp(0.0, 1.0)).clamp(0.0, 1.0);
            let falloff = t * t * (3.0 - 2.0 * t);
            let a = (falloff * 255.0).round().clamp(0.0, 255.0) as u8;
            data.extend_from_slice(&[255, 255, 255, a]);
        }
    }
    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_tinted_glass_cookie".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// Builds a single world-space merged [`Mesh`] containing all stained-glass light-cookie quads
/// (capped at [`MAX_TINTED_GLASS_COOKIES`]), baking each cookie's linear RGBA tint & opacity into
/// `Mesh::ATTRIBUTE_COLOR` so all cookies render with one shared `StandardMaterial`.
///
/// Returns `Some((mesh, baked_count, merged_clusters))` when at least one valid cookie quad is
/// built. `merged_clusters` is empty if any cookie is unclustered so it is never wrongly culled.
fn build_merged_cookie_mesh(
    specs: &[TintedGlassProjectionSpec],
) -> Option<(Mesh, usize, Vec<i32>)> {
    let cap = specs.len().min(MAX_TINTED_GLASS_COOKIES);
    if cap == 0 {
        return None;
    }

    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(cap * 4);
    let mut normals: Vec<[f32; 3]> = Vec::with_capacity(cap * 4);
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(cap * 4);
    let mut colors: Vec<[f32; 4]> = Vec::with_capacity(cap * 4);
    let mut indices: Vec<u16> = Vec::with_capacity(cap * 6);
    let mut merged_clusters: Vec<i32> = Vec::new();
    let mut any_unclustered = false;
    let mut baked = 0usize;

    for spec in specs.iter().take(MAX_TINTED_GLASS_COOKIES) {
        let basis = Mat3::from_cols(spec.right_bevy, spec.up_bevy, spec.hit_normal_bevy);
        let rotation = Quat::from_mat3(&basis).normalize();
        if !rotation.is_finite()
            || !spec.hit_pos_bevy.is_finite()
            || !spec.hit_normal_bevy.is_finite()
            || !spec.half_extents.is_finite()
            || !spec.tint_linear.is_finite()
            || !spec.opacity.is_finite()
        {
            continue;
        }
        let Ok(base) = u16::try_from(positions.len()) else {
            break;
        };
        let center = spec.hit_pos_bevy + spec.hit_normal_bevy * TINTED_GLASS_SURFACE_OFFSET;
        let right = spec.right_bevy * spec.half_extents.x;
        let up = spec.up_bevy * spec.half_extents.y;
        let normal = spec.hit_normal_bevy.to_array();
        // `StandardMaterial` multiplies `base_color * vertex_color * base_color_texture` in linear
        // RGBA; with `base_color: Color::WHITE` and `unlit: true`, vertex color matches per-cookie
        // `base_color` identically under `AlphaMode::Add`.
        let color = [
            spec.tint_linear.x,
            spec.tint_linear.y,
            spec.tint_linear.z,
            spec.opacity,
        ];

        positions.extend_from_slice(&[
            (center - right - up).to_array(),
            (center + right - up).to_array(),
            (center + right + up).to_array(),
            (center - right + up).to_array(),
        ]);
        normals.extend_from_slice(&[normal; 4]);
        uvs.extend_from_slice(&[[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        colors.extend_from_slice(&[color; 4]);
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);

        if spec.clusters.is_empty() {
            any_unclustered = true;
        } else if !any_unclustered {
            for &c in &spec.clusters {
                if !merged_clusters.contains(&c) {
                    merged_clusters.push(c);
                }
            }
        }
        baked += 1;
    }

    if baked == 0 {
        return None;
    }
    if any_unclustered {
        merged_clusters.clear();
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    mesh.insert_indices(Indices::U16(indices));
    Some((mesh, baked, merged_clusters))
}

/// Cached shared soft-edge cookie texture & single [`StandardMaterial`] for
/// [`update_tinted_glass_shadows_system`].
#[derive(Default)]
pub struct TintedGlassRenderCache {
    cookie_tex: Option<Handle<Image>>,
    shared_material: Option<Handle<StandardMaterial>>,
}

/// Spawns or despawns stained-glass projected light-cookie quads live when
/// `r_expTintedGlassShadows` is toggled. Cleanly despawns all cookies when
/// disabled, `r_shadowQuality 0`, no sun, no tinted glass, or `VisualPreset::Classic`.
#[allow(clippy::too_many_arguments)]
pub fn update_tinted_glass_shadows_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    projections: Option<Res<TintedGlassProjections>>,
    runtime: Option<ResMut<VisualLabRuntimeAssets>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    existing_cookies: Query<Entity, With<TintedGlassCookieEntity>>,
    mut cache: Local<TintedGlassRenderCache>,
    mut was_active: Local<bool>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let profile = settings.profile();
    let has_sun = runtime.as_deref().is_some_and(|rt| rt.has_sun);
    let want_active = eff.active
        && eff.tinted_glass_shadows
        && has_sun
        && profile.directional_shadows
        && settings.overrides.shadow_quality != Some(0);
    if !want_active && !*was_active && existing_cookies.is_empty() {
        return;
    }
    *was_active = want_active;

    let surface_count = projections.as_deref().map_or(0, |p| p.surface_count);
    let specs = projections
        .as_deref()
        .map_or(&[][..], |p| p.specs.as_slice());
    let proj_changed = projections.as_ref().is_some_and(|p| p.is_changed());
    let current_count = existing_cookies.iter().count();

    let active_cookies = if !want_active || specs.is_empty() {
        if current_count > 0 {
            for entity in &existing_cookies {
                commands.entity(entity).try_despawn();
            }
        }
        0
    } else if current_count == 0 || proj_changed {
        for entity in &existing_cookies {
            commands.entity(entity).try_despawn();
        }
        if let Some((merged_mesh, baked_count, merged_clusters)) = build_merged_cookie_mesh(specs) {
            let cookie_tex = cache
                .cookie_tex
                .get_or_insert_with(|| images.add(build_tinted_glass_cookie_image()))
                .clone();
            let shared_mat = cache
                .shared_material
                .get_or_insert_with(|| {
                    materials.add(StandardMaterial {
                        base_color: Color::WHITE,
                        base_color_texture: Some(cookie_tex),
                        unlit: true,
                        alpha_mode: AlphaMode::Add,
                        cull_mode: Some(Face::Back),
                        double_sided: false,
                        ..default()
                    })
                })
                .clone();
            let mesh_handle = meshes.add(merged_mesh);
            commands.spawn((
                Name::new("TintedGlassCookies"),
                TintedGlassCookieEntity,
                MapEntity,
                PvsCluster::from_clusters(merged_clusters),
                Mesh3d(mesh_handle),
                MeshMaterial3d(shared_mat),
                Transform::IDENTITY,
                Visibility::Inherited,
                all_scene_layers(),
                NotShadowCaster,
                NotShadowReceiver,
            ));
            baked_count
        } else {
            0
        }
    } else {
        specs.len().min(MAX_TINTED_GLASS_COOKIES)
    };

    if let Some(mut rt) = runtime
        && (rt.tinted_glass_surfaces != surface_count || rt.tinted_glass_cookies != active_cookies)
    {
        rt.tinted_glass_surfaces = surface_count;
        rt.tinted_glass_cookies = active_cookies;
    }
}

#[cfg(test)]
mod tests;
