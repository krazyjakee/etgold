//! Load-time deluxemap synthesis: static light extraction, per-texel ClipMap-traced dominant
//! light direction, triangle rasterization into lightmap atlas tiles and gutter dilation.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use bevy::tasks::AsyncComputeTaskPool;
use etgold_bsp::{BspEntity, BspFace, BspMap, FaceType};
use etgold_physics::{ClipMap, MASK_OPAQUE, SURF_SKY};
use etgold_shader::{ShaderDef, ShaderLibrary, SunLightDef};

use crate::render::coords::et_to_bevy_normal;
use crate::render::lighting::{LightmapTile, MapLightmaps, find_map_sun_light};

use super::*;

/// Extracts bounded static point light emitters from `bsp.entities` for deluxemap synthesis.
///
/// Unlike the real-time dynamic `PointLight` pool (capped at 32), deluxemap baking considers up
/// to [`MAX_DELUXE_LIGHTS`] baked `light`, `lightjunior`, `corona`, `dlight`, and fire/lamp
/// entities so indoor rooms across the entire map receive directional highlights.
#[must_use]
pub fn extract_deluxemap_point_lights(bsp: &BspMap) -> Vec<DeluxemapPointLight> {
    let mut lights = Vec::new();
    for ent in &bsp.entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let Some(origin_et) = ent.origin() else {
            continue;
        };
        if !origin_et.is_finite() {
            continue;
        }
        let lower = classname.to_ascii_lowercase();
        let is_light =
            lower == "light" || lower == "lightjunior" || lower == "corona" || lower == "dlight";
        let is_lamp = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire")
            || lower.contains("lamp");
        if !is_light && !is_lamp {
            continue;
        }
        let intensity = ent
            .get_f32("light")
            .filter(|v| v.is_finite())
            .or_else(|| ent.get_f32("_light").filter(|v| v.is_finite()))
            .unwrap_or_else(|| {
                if lower == "light" {
                    // Q3Map2 default `light` entity intensity.
                    300.0
                } else if lower == "corona" {
                    let scale = ent
                        .get_f32("scale")
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .clamp(0.4, 4.0);
                    (200.0 * scale.sqrt()).clamp(160.0, 400.0)
                } else {
                    220.0
                }
            });
        if !intensity.is_finite() || intensity <= 1.0 {
            continue;
        }
        let intensity = intensity.min(50_000.0);
        let luma = parse_entity_light_luma(ent);
        let radius = (intensity * 2.2).clamp(160.0, 1024.0);
        lights.push(DeluxemapPointLight {
            origin_et,
            intensity,
            luma,
            radius,
        });
    }
    if lights.len() > MAX_DELUXE_LIGHTS {
        lights.sort_by(|a, b| (b.intensity * b.luma).total_cmp(&(a.intensity * a.luma)));
        lights.truncate(MAX_DELUXE_LIGHTS);
    }
    lights
}

fn parse_entity_light_luma(ent: &BspEntity) -> f32 {
    let Some(c) = ent
        .get_vec3("_color")
        .or_else(|| ent.get_vec3("color"))
        .filter(|v| v.is_finite())
    else {
        return 1.0;
    };
    let max_c = c.x.max(c.y).max(c.z);
    let norm = if max_c > 1.0 && max_c.is_finite() {
        (c / max_c).clamp(glam::Vec3::ZERO, glam::Vec3::ONE)
    } else {
        c.clamp(glam::Vec3::ZERO, glam::Vec3::ONE)
    };
    norm.dot(LUMA_WEIGHTS).clamp(0.15, 1.0)
}

/// Evaluates the dominant incoming light direction (converted to Bevy Y-up) and directionality
/// weight `d` in `[0, 1]` at a single native Z-up surface point `(pos_et, normal_et)`.
#[must_use]
pub fn evaluate_surface_deluxemap_sample(
    pos_et: glam::Vec3,
    normal_et: glam::Vec3,
    bsp: &BspMap,
    clip: &ClipMap,
    sun: Option<&SunLightDef>,
    lights: &[DeluxemapPointLight],
    face_lights: &[usize],
) -> (Vec3, f32) {
    let n = if normal_et.is_finite() && normal_et.length_squared() > 1e-6 {
        normal_et.normalize()
    } else {
        glam::Vec3::Z
    };
    if !pos_et.is_finite() {
        return (et_to_bevy_normal(n), 0.0);
    }

    let ray_start = pos_et + n * TRACE_NORMAL_BIAS;
    let mut dir_sum = glam::Vec3::ZERO;
    let mut dir_energy = 0.0_f32;
    let mut amb_energy = 0.08_f32;

    // 1. Directional sun (`q3map_sun` / `q3map_sunExt`) with ClipMap sky-visibility trace.
    if let Some(sun) = sun
        && sun.intensity.is_finite()
        && sun.intensity > 0.5
    {
        let sun_dir = sun.sun_direction_zup();
        let ndotl = n.dot(sun_dir);
        if sun_dir.is_finite() && sun_dir.length_squared() > 0.5 && ndotl > 0.02 {
            let trace_end = ray_start + sun_dir * SUN_TRACE_DIST;
            let tr = clip.box_trace(
                ray_start,
                trace_end,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_OPAQUE,
            );
            let visible =
                !tr.start_solid && (tr.fraction >= 0.999 || (tr.surface_flags & SURF_SKY) != 0);
            if visible {
                let sun_rgb = if sun.color.is_finite() {
                    let m = sun.color.max_element();
                    if m > 1.0 {
                        sun.color / m
                    } else {
                        sun.color.clamp(glam::Vec3::ZERO, glam::Vec3::ONE)
                    }
                } else {
                    glam::Vec3::ONE
                };
                let sun_luma = sun_rgb.dot(LUMA_WEIGHTS).clamp(0.2, 1.0);
                let sun_scale = (sun.intensity / 100.0).clamp(0.15, 3.0);
                let weight = sun_luma * sun_scale * ndotl * 2.5;
                dir_sum += sun_dir * weight;
                dir_energy += weight;
            }
        }
    }

    // 2. Nearby BSP `light` entities (bounded top-K line-of-sight traces per texel).
    if !face_lights.is_empty() {
        let mut ranked: [(usize, f32, glam::Vec3, f32); MAX_LIGHTS_PER_FACE] =
            [(0, 0.0, glam::Vec3::ZERO, 0.0); MAX_LIGHTS_PER_FACE];
        let mut count = 0usize;
        for &light_idx in face_lights.iter().take(MAX_LIGHTS_PER_FACE) {
            let Some(light) = lights.get(light_idx) else {
                continue;
            };
            let to_light = light.origin_et - ray_start;
            let dist_sq = to_light.length_squared();
            let radius_sq = light.radius * light.radius;
            if dist_sq <= 1.0 || dist_sq >= radius_sq {
                continue;
            }
            let dist = dist_sq.sqrt();
            let l_dir = to_light / dist;
            let ndotl = n.dot(l_dir);
            if ndotl <= 0.02 {
                continue;
            }
            let ratio = dist / light.radius;
            let falloff = (1.0 - ratio * ratio).max(0.0);
            let weight =
                (light.intensity * light.luma * 32.0 / (dist_sq + 2048.0)) * falloff * ndotl;
            if weight <= 1e-4 {
                continue;
            }
            ranked[count] = (light_idx, weight, l_dir, dist);
            count += 1;
        }
        // Sort the small stack array descending by unoccluded potential weight.
        ranked[..count].sort_by(|a, b| b.1.total_cmp(&a.1));
        for &(_, weight, l_dir, dist) in ranked[..count].iter().take(MAX_TRACED_LIGHTS_PER_TEXEL) {
            let pull_back = (dist * 0.05).min(8.0);
            let trace_end = ray_start + l_dir * (dist - pull_back).max(1.0);
            let tr = clip.box_trace(
                ray_start,
                trace_end,
                glam::Vec3::ZERO,
                glam::Vec3::ZERO,
                0,
                MASK_OPAQUE,
            );
            if !tr.start_solid && tr.fraction >= 0.99 {
                dir_sum += l_dir * weight;
                dir_energy += weight;
            }
        }
    }

    // 3. BSP `LUMP_LIGHTGRID` ambient estimate & directional fallback when no explicit sun/point
    //    light illuminates this surface directly.
    if !bsp.light_grid.is_empty() {
        let mut lg = bsp.sample_lightgrid(pos_et + n * 16.0);
        if lg.ambient.length_squared() <= 1e-6 && lg.directed.length_squared() <= 1e-6 {
            lg = bsp.sample_lightgrid(pos_et + n * 32.0);
        }
        let amb_luma = lg.ambient.max(glam::Vec3::ZERO).dot(LUMA_WEIGHTS);
        let dir_luma = lg.directed.max(glam::Vec3::ZERO).dot(LUMA_WEIGHTS);
        amb_energy += amb_luma * 1.2;

        if dir_luma > 1e-4 && lg.direction.is_finite() && lg.direction.length_squared() > 1e-6 {
            let lg_dir = lg.direction.normalize();
            let lg_ndotl = n.dot(lg_dir);
            if lg_ndotl > 0.02 {
                let scale = if dir_energy > 0.05 { 0.25 } else { 1.5 };
                let weight = dir_luma * lg_ndotl * scale;
                dir_sum += lg_dir * weight;
                dir_energy += weight;
            }
        }
    }

    let vec_len = dir_sum.length();
    let total_energy = dir_energy + amb_energy;
    let (l_et, d) = if vec_len > 1e-5 && total_energy > 1e-5 {
        let dir = dir_sum / vec_len;
        let directionality = (vec_len / total_energy).clamp(0.0, 1.0);
        (dir, directionality)
    } else {
        (n, 0.0)
    };

    let l_bevy = et_to_bevy_normal(l_et);
    let safe_bevy = if l_bevy.is_finite() && l_bevy.length_squared() > 1e-6 {
        l_bevy.normalize()
    } else {
        Vec3::Y
    };
    (safe_bevy, d)
}

/// Computes target `(width, height)` for each deluxemap atlas page aligned with `MapLightmaps`.
fn compute_page_dimensions(lightmaps: &MapLightmaps) -> Vec<(u32, u32)> {
    let page_count = lightmaps.pages.len().min(MAX_DELUXE_PAGES);
    let mut min_fracs = vec![(1.0_f32, 1.0_f32); page_count];
    for tile in &lightmaps.tiles {
        if let Some(entry) = min_fracs.get_mut(tile.page) {
            let w = tile.uv_rect.width();
            let h = tile.uv_rect.height();
            if w > 1e-4 {
                entry.0 = entry.0.min(w);
            }
            if h > 1e-4 {
                entry.1 = entry.1.min(h);
            }
        }
    }
    min_fracs
        .into_iter()
        .map(|(min_w, min_h)| {
            // External 512px lightmaps pack <= 4x4 per page (min_frac >= 0.20) -> 64px per tile
            // (256x256 page); dense 128px embedded slabs (min_frac < 0.20) -> 32px per tile
            // (up to 512x512 page).
            let target_tile_w = if min_w >= 0.20 { 64.0 } else { 32.0 };
            let target_tile_h = if min_h >= 0.20 { 64.0 } else { 32.0 };
            let pw = (target_tile_w / min_w.max(1.0 / 32.0))
                .round()
                .clamp(MIN_DELUXE_PAGE_DIM as f32, MAX_DELUXE_PAGE_DIM as f32)
                as u32;
            let ph = (target_tile_h / min_h.max(1.0 / 32.0))
                .round()
                .clamp(MIN_DELUXE_PAGE_DIM as f32, MAX_DELUXE_PAGE_DIM as f32)
                as u32;
            (pw, ph)
        })
        .collect()
}

/// Per-texel G-buffer entry filled during Pass 1 triangle rasterization.
#[derive(Clone, Copy)]
struct TexelSample {
    pos_et: [f32; 3],
    normal_et: [f32; 3],
    face_idx: u32,
}

impl Default for TexelSample {
    fn default() -> Self {
        Self {
            pos_et: [0.0; 3],
            normal_et: [0.0; 3],
            face_idx: u32::MAX,
        }
    }
}

impl TexelSample {
    #[inline]
    fn is_covered(self) -> bool {
        self.face_idx != u32::MAX
    }
}

/// Pixel-space inclusive-exclusive bounds of a [`LightmapTile`] inside a deluxemap page.
#[inline]
fn tile_pixel_bounds(tile: LightmapTile, page_w: u32, page_h: u32) -> (u32, u32, u32, u32) {
    let x0 = (tile.uv_rect.min.x * page_w as f32)
        .floor()
        .clamp(0.0, (page_w - 1) as f32) as u32;
    let y0 = (tile.uv_rect.min.y * page_h as f32)
        .floor()
        .clamp(0.0, (page_h - 1) as f32) as u32;
    let x1 = (tile.uv_rect.max.x * page_w as f32)
        .ceil()
        .clamp((x0 + 1) as f32, page_w as f32) as u32;
    let y1 = (tile.uv_rect.max.y * page_h as f32)
        .ceil()
        .clamp((y0 + 1) as f32, page_h as f32) as u32;
    (x0, y0, x1, y1)
}

/// Rasterizes one triangle into the page G-buffer in lightmap-atlas pixel space.
#[allow(clippy::too_many_arguments)]
fn rasterize_deluxe_triangle(
    page_w: u32,
    page_h: u32,
    tile: LightmapTile,
    tile_bounds: (u32, u32, u32, u32),
    face_idx: u32,
    p: [glam::Vec3; 3],
    n: [glam::Vec3; 3],
    uv1: [glam::Vec2; 3],
    gbuf: &mut [TexelSample],
) {
    let geo_n = (p[1] - p[0]).cross(p[2] - p[0]).normalize_or_zero();
    let to_px = |uv: glam::Vec2| -> Vec2 {
        let mapped = tile.remap(Vec2::new(uv.x, uv.y));
        Vec2::new(mapped.x * page_w as f32, mapped.y * page_h as f32)
    };
    let t0 = to_px(uv1[0]);
    let t1 = to_px(uv1[1]);
    let t2 = to_px(uv1[2]);

    let (tx0, ty0, tx1, ty1) = tile_bounds;
    let min_x = t0.x.min(t1.x).min(t2.x).floor().max(tx0 as f32) as u32;
    let max_x = t0.x.max(t1.x).max(t2.x).ceil().min(tx1 as f32) as u32;
    let min_y = t0.y.min(t1.y).min(t2.y).floor().max(ty0 as f32) as u32;
    let max_y = t0.y.max(t1.y).max(t2.y).ceil().min(ty1 as f32) as u32;

    let edge = |a: Vec2, b: Vec2, c: Vec2| -> f32 {
        (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
    };
    let area = edge(t0, t1, t2);
    let mut wrote_any = false;

    if area.abs() > 1e-5 {
        let inv_area = 1.0 / area;
        for y in min_y..max_y {
            let py = y as f32 + 0.5;
            let row = (y as usize) * (page_w as usize);
            for x in min_x..max_x {
                let pt = Vec2::new(x as f32 + 0.5, py);
                let w0 = edge(t1, t2, pt) * inv_area;
                let w1 = edge(t2, t0, pt) * inv_area;
                let w2 = 1.0 - w0 - w1;
                if w0 >= -0.05 && w1 >= -0.05 && w2 >= -0.05 {
                    let pos = p[0] * w0 + p[1] * w1 + p[2] * w2;
                    let mut norm = (n[0] * w0 + n[1] * w1 + n[2] * w2).normalize_or_zero();
                    if norm.length_squared() <= 1e-6 {
                        norm = geo_n;
                    }
                    if pos.is_finite() && norm.is_finite() && norm.length_squared() > 1e-6 {
                        gbuf[row + x as usize] = TexelSample {
                            pos_et: pos.to_array(),
                            normal_et: norm.to_array(),
                            face_idx,
                        };
                        wrote_any = true;
                    }
                }
            }
        }
    }

    // Sliver / sub-texel triangle fallback: stamp the triangle centroid into its nearest pixel.
    if !wrote_any {
        let centroid_px = (t0 + t1 + t2) / 3.0;
        let cx = centroid_px.x.floor().clamp(tx0 as f32, (tx1 - 1) as f32) as u32;
        let cy = centroid_px.y.floor().clamp(ty0 as f32, (ty1 - 1) as f32) as u32;
        let idx = (cy as usize) * (page_w as usize) + (cx as usize);
        if let Some(slot) = gbuf.get_mut(idx)
            && !slot.is_covered()
        {
            let pos = (p[0] + p[1] + p[2]) / 3.0;
            let mut norm = (n[0] + n[1] + n[2]).normalize_or_zero();
            if norm.length_squared() <= 1e-6 {
                norm = geo_n;
            }
            if pos.is_finite() && norm.is_finite() && norm.length_squared() > 1e-6 {
                *slot = TexelSample {
                    pos_et: pos.to_array(),
                    normal_et: norm.to_array(),
                    face_idx,
                };
            }
        }
    }
}

/// Returns `true` when `shader` should skip deluxemap synthesis (non-world/non-opaque-lit faces).
fn should_skip_deluxemap_shader(shader: &ShaderDef) -> bool {
    shader.is_sky() || shader.is_nodraw() || shader.pbr_hint.is_water || shader.pbr_hint.is_glass
}

/// Maps each inline brush submodel index (`1..`) to its initial entity world origin (Z-up),
/// so lightmapped submodel faces with `origin` brushes trace from their placed world position.
fn inline_model_origins_et(bsp: &BspMap) -> HashMap<usize, glam::Vec3> {
    let mut map = HashMap::new();
    for ent in &bsp.entities {
        if let Some(idx) = ent.inline_model_index()
            && idx > 0
            && let Some(origin) = ent.origin()
            && origin.is_finite()
        {
            map.entry(idx).or_insert(origin);
        }
    }
    map
}

/// Returns the world origin offset (Z-up) for every face index in `bsp.faces`.
fn face_origin_offsets(bsp: &BspMap) -> Vec<glam::Vec3> {
    let mut offsets = vec![glam::Vec3::ZERO; bsp.faces.len()];
    let origins = inline_model_origins_et(bsp);
    for sub in bsp.inline_models() {
        if let Some(&origin) = origins.get(&sub.index)
            && origin != glam::Vec3::ZERO
        {
            for face_idx in sub.face_range {
                if let Some(slot) = offsets.get_mut(face_idx) {
                    *slot = origin;
                }
            }
        }
    }
    offsets
}

/// Computes the world-space Z-up AABB of a face's vertices (shifted by `offset`), for fast
/// per-face point light pre-filtering.
fn face_world_aabb(
    bsp: &BspMap,
    face: &BspFace,
    offset: glam::Vec3,
) -> Option<(glam::Vec3, glam::Vec3)> {
    let verts = bsp.face_vertices(face)?;
    let mut mins = glam::Vec3::splat(f32::INFINITY);
    let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
    let mut any = false;
    for v in verts {
        let p = v.position + offset;
        if p.is_finite() {
            mins = mins.min(p);
            maxs = maxs.max(p);
            any = true;
        }
    }
    any.then_some((mins, maxs))
}

/// Pre-filters `lights` to at most [`MAX_LIGHTS_PER_FACE`] nearest overlapping emitters for `aabb`.
fn collect_face_lights(
    aabb: (glam::Vec3, glam::Vec3),
    lights: &[DeluxemapPointLight],
) -> Vec<usize> {
    let (mins, maxs) = aabb;
    let center = (mins + maxs) * 0.5;
    let mut candidates: Vec<(usize, f32)> = Vec::new();
    for (idx, light) in lights.iter().enumerate() {
        let closest = light.origin_et.clamp(mins, maxs);
        let dist_sq = closest.distance_squared(light.origin_et);
        if dist_sq >= light.radius * light.radius {
            continue;
        }
        let center_dist_sq = center.distance_squared(light.origin_et);
        let score = light.intensity * light.luma / (center_dist_sq + 2048.0);
        candidates.push((idx, score));
    }
    if candidates.len() > MAX_LIGHTS_PER_FACE {
        candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
        candidates.truncate(MAX_LIGHTS_PER_FACE);
    }
    candidates.into_iter().map(|(idx, _)| idx).collect()
}

/// Runs 2-pass 8-neighbor gutter dilation inside each tile's pixel bounds so bilinear sampling
/// near lightmap UV island boundaries never bleeds neutral background pixels or adjacent tiles.
fn dilate_page_tile_gutters(
    width: u32,
    height: u32,
    tile_bounds_list: &[(u32, u32, u32, u32)],
    covered: &mut [bool],
    pixels: &mut [u8],
) {
    let w = width as usize;
    let mut next_covered = covered.to_vec();
    let mut next_pixels = pixels.to_vec();

    for _pass in 0..2 {
        next_covered.copy_from_slice(covered);
        next_pixels.copy_from_slice(pixels);
        for &(x0, y0, x1, y1) in tile_bounds_list {
            let x1 = x1.min(width);
            let y1 = y1.min(height);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = (y as usize) * w + (x as usize);
                    if covered[idx] {
                        continue;
                    }
                    let mut sum_dir = Vec3::ZERO;
                    let mut sum_d = 0.0_f32;
                    let mut count = 0.0_f32;
                    let ny0 = y.saturating_sub(1).max(y0);
                    let ny1 = (y + 1).min(y1 - 1);
                    let nx0 = x.saturating_sub(1).max(x0);
                    let nx1 = (x + 1).min(x1 - 1);
                    for ny in ny0..=ny1 {
                        for nx in nx0..=nx1 {
                            if nx == x && ny == y {
                                continue;
                            }
                            let nidx = (ny as usize) * w + (nx as usize);
                            if covered[nidx] {
                                let base = nidx * 4;
                                let (dir, d) = decode_deluxemap_texel([
                                    pixels[base],
                                    pixels[base + 1],
                                    pixels[base + 2],
                                    pixels[base + 3],
                                ]);
                                sum_dir += dir;
                                sum_d += d;
                                count += 1.0;
                            }
                        }
                    }
                    if count > 0.0 {
                        let encoded = encode_deluxemap_texel(sum_dir, sum_d / count);
                        let dst = idx * 4;
                        next_pixels[dst..dst + 4].copy_from_slice(&encoded);
                        next_covered[idx] = true;
                    }
                }
            }
        }
        covered.copy_from_slice(&next_covered);
        pixels.copy_from_slice(&next_pixels);
    }
}

/// Synthesizes directional deluxemap atlas pages aligned 1:1 with `lightmaps`.
///
/// Runs deterministically in 3 bounded passes:
/// 1. Rasterize lightmapped faces (planar, mesh, curved patches) into per-page G-buffers.
/// 2. Shade every covered texel via sun visibility, bounded point light LOS, and lightgrid fallback
///    (parallelized across bounded off-ECS load worker threads so `ComputeTaskPool` stays free).
/// 3. Dilate UV island gutters strictly within each [`LightmapTile`] rect.
#[must_use]
pub fn synthesize_deluxemap_pages(
    bsp: &BspMap,
    clip: &ClipMap,
    shaders: &ShaderLibrary,
    lightmaps: &MapLightmaps,
) -> Vec<DeluxemapPageData> {
    if lightmaps.pages.is_empty() || lightmaps.tiles.is_empty() {
        return Vec::new();
    }

    let page_dims = compute_page_dimensions(lightmaps);
    let page_count = page_dims.len();
    let sun = find_map_sun_light(bsp, shaders);
    let lights = extract_deluxemap_point_lights(bsp);
    let offsets = face_origin_offsets(bsp);

    let mut gbufs: Vec<Vec<TexelSample>> = page_dims
        .iter()
        .map(|&(w, h)| vec![TexelSample::default(); (w as usize) * (h as usize)])
        .collect();
    let mut face_lights: Vec<Vec<usize>> = vec![Vec::new(); bsp.faces.len()];

    // Pass 1: rasterize every lightmapped face into its deluxemap page G-buffer.
    for (face_idx, face) in bsp.faces.iter().enumerate() {
        if matches!(face.face_type, FaceType::Flare | FaceType::Foliage) {
            continue;
        }
        let Some(tile) = lightmaps.tile(face.lightmap_num) else {
            continue;
        };
        if tile.page >= page_count {
            continue;
        }
        if let Ok(shader_idx) = usize::try_from(face.shader_num)
            && let Some(bsp_shader) = bsp.shaders.get(shader_idx)
        {
            let def = shaders.get_or_default_cow(&bsp_shader.name);
            if should_skip_deluxemap_shader(&def) {
                continue;
            }
        }
        let offset = offsets[face_idx];
        if !lights.is_empty()
            && let Some(aabb) = face_world_aabb(bsp, face, offset)
        {
            face_lights[face_idx] = collect_face_lights(aabb, &lights);
        }

        let (page_w, page_h) = page_dims[tile.page];
        let tile_bounds = tile_pixel_bounds(tile, page_w, page_h);
        let gbuf = &mut gbufs[tile.page];
        let f_u32 = face_idx as u32;

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                for tri in indices.as_chunks::<3>().0 {
                    let (Ok(i0), Ok(i1), Ok(i2)) = (
                        usize::try_from(tri[0]),
                        usize::try_from(tri[1]),
                        usize::try_from(tri[2]),
                    ) else {
                        continue;
                    };
                    let (Some(v0), Some(v1), Some(v2)) =
                        (verts.get(i0), verts.get(i1), verts.get(i2))
                    else {
                        continue;
                    };
                    rasterize_deluxe_triangle(
                        page_w,
                        page_h,
                        tile,
                        tile_bounds,
                        f_u32,
                        [
                            v0.position + offset,
                            v1.position + offset,
                            v2.position + offset,
                        ],
                        [v0.normal, v1.normal, v2.normal],
                        [v0.uv1, v1.uv1, v2.uv1],
                        gbuf,
                    );
                }
            }
            FaceType::Patch => {
                let Ok(patch) = bsp.tessellate_face(face_idx, DELUXE_PATCH_SUBDIVISIONS) else {
                    continue;
                };
                for tri in patch.indices.as_chunks::<3>().0 {
                    let (Some(v0), Some(v1), Some(v2)) = (
                        patch.vertices.get(tri[0] as usize),
                        patch.vertices.get(tri[1] as usize),
                        patch.vertices.get(tri[2] as usize),
                    ) else {
                        continue;
                    };
                    rasterize_deluxe_triangle(
                        page_w,
                        page_h,
                        tile,
                        tile_bounds,
                        f_u32,
                        [
                            v0.position + offset,
                            v1.position + offset,
                            v2.position + offset,
                        ],
                        [v0.normal, v1.normal, v2.normal],
                        [v0.uv1, v1.uv1, v2.uv1],
                        gbuf,
                    );
                }
            }
            FaceType::Flare | FaceType::Foliage => {}
        }
    }

    // Group tile pixel bounds per page for Pass 3 in-tile gutter dilation.
    let mut page_tile_bounds: Vec<Vec<(u32, u32, u32, u32)>> = vec![Vec::new(); page_count];
    for tile in &lightmaps.tiles {
        if tile.page < page_count {
            let (pw, ph) = page_dims[tile.page];
            page_tile_bounds[tile.page].push(tile_pixel_bounds(*tile, pw, ph));
        }
    }

    // Pass 2 & Pass 3: shade covered texels (parallelized per row block) and dilate tile gutters.
    let sun_ref = sun.as_ref();
    let lights_ref = lights.as_slice();
    let face_lights_ref = face_lights.as_slice();
    let neutral = neutral_deluxemap_texel();

    let mut pages_out = Vec::with_capacity(page_count);
    for (page_idx, (&(width, height), gbuf)) in page_dims.iter().zip(gbufs.iter()).enumerate() {
        let total = (width as usize) * (height as usize);
        let mut pixels = vec![0u8; total * 4];
        let mut covered = vec![false; total];
        for (idx, sample) in gbuf.iter().enumerate() {
            covered[idx] = sample.is_covered();
            let dst = idx * 4;
            pixels[dst..dst + 4].copy_from_slice(&neutral);
        }

        let shade_slice = |start_idx: usize, slice: &mut [u8]| {
            for (local_i, chunk) in slice.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let sample = gbuf[start_idx + local_i];
                if !sample.is_covered() {
                    continue;
                }
                let f_lights = face_lights_ref
                    .get(sample.face_idx as usize)
                    .map_or(&[][..], Vec::as_slice);
                let (dir_bevy, d) = evaluate_surface_deluxemap_sample(
                    glam::Vec3::from_array(sample.pos_et),
                    glam::Vec3::from_array(sample.normal_et),
                    bsp,
                    clip,
                    sun_ref,
                    lights_ref,
                    f_lights,
                );
                chunk.copy_from_slice(&encode_deluxemap_texel(dir_bevy, d));
            }
        };

        let workers = deluxemap_worker_threads();
        if workers > 1 && total >= 256 {
            // Dynamic work-stealing across small texel bands avoids straggler tails when one
            // atlas region has dense ClipMap raycasts, without touching `ComputeTaskPool` (#109).
            const TEXELS_PER_CHUNK: usize = 256;
            let bytes_per_chunk = TEXELS_PER_CHUNK * 4;
            let chunks: Vec<Mutex<Option<(usize, &mut [u8])>>> = pixels
                .chunks_mut(bytes_per_chunk)
                .enumerate()
                .map(|(chunk_idx, slice)| Mutex::new(Some((chunk_idx * TEXELS_PER_CHUNK, slice))))
                .collect();
            let chunk_count = chunks.len();
            let next_chunk = AtomicUsize::new(0);
            let active_workers = workers.min(chunk_count);
            let shade_slice = &shade_slice;
            let run_worker = || {
                loop {
                    let idx = next_chunk.fetch_add(1, Ordering::Relaxed);
                    if idx >= chunk_count {
                        break;
                    }
                    let slot = chunks[idx]
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    if let Some((start_texel, pixel_chunk)) = slot {
                        shade_slice(start_texel, pixel_chunk);
                    }
                }
            };
            let run_worker_ref = &run_worker;
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(active_workers.saturating_sub(1));
                for _ in 1..active_workers {
                    handles.push(scope.spawn(run_worker_ref));
                }
                run_worker_ref();
                for handle in handles {
                    if let Err(payload) = handle.join() {
                        std::panic::resume_unwind(payload);
                    }
                }
            });
        } else {
            shade_slice(0, &mut pixels);
        }

        dilate_page_tile_gutters(
            width,
            height,
            &page_tile_bounds[page_idx],
            &mut covered,
            &mut pixels,
        );

        pages_out.push(DeluxemapPageData {
            width,
            height,
            pixels,
        });
    }

    pages_out
}

/// Worker count for load-time deluxemap shading, leaving `ComputeTaskPool` free for ECS (#109).
fn deluxemap_worker_threads() -> usize {
    const MAX_WORKERS: usize = 16;
    if let Some(pool) = AsyncComputeTaskPool::try_get() {
        return pool.thread_num().clamp(1, MAX_WORKERS);
    }
    let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    if cores <= 1 {
        1
    } else {
        let compute = (cores / 2).clamp(1, 4);
        cores
            .saturating_sub(compute)
            .saturating_sub(1)
            .clamp(2, MAX_WORKERS)
    }
}
