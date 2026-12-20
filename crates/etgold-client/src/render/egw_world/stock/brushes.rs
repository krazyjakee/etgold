use std::collections::{BTreeMap, HashMap, HashSet};

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::egw::EgwInlineBrushFace;
use etgold_bsp::{BspMap, EgwBrushFace, EgwCollisionBrush, EgwManifest, EgwSurfaceTable};
use etgold_physics::{
    CONTENTS_LAVA, CONTENTS_SLIME, CONTENTS_SOLID, CONTENTS_WATER, SURF_HINT, SURF_NODRAW,
    SURF_SKIP,
};
use etgold_shader::ShaderLibrary;

use super::shader_image_path;
use crate::render::InlineBrushModel;
use crate::render::bsp_loader::{
    SubmodelMeshPart, read_vfs_texture_bytes, spawn_inline_model_part,
};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::egw_world::EgwWorldEntity;
use crate::render::egw_world::materials::build_egw_detail_texture;
use crate::render::egw_world::water::is_egw_water_shader;
use crate::render::lighting::MapEntity;
use crate::render::material::{Q3EnhancedMaterial, plain_q3_material};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, ensure_valid_mesh_tangents, model_material_q3,
};

/// Side length (Quake units) of the XY cells textured brush faces are merged into, so far
/// batches still frustum-cull.
pub const BRUSH_BATCH_CELL: f32 = 4096.0;

/// Texture size assumed when a brush face's image cannot be read.
const DEFAULT_TEXTURE_DIM: f32 = 256.0;

/// Distance (Quake units) within which a clipped face point lies on a plane.
const PLANE_EPSILON: f32 = 0.05;

/// Open-sea horizon skirt width as a fraction of the water brush's larger XY side, and its
/// clamp range (Quake units).
const OPEN_SEA_SKIRT_FRACTION: f32 = 0.25;
const OPEN_SEA_SKIRT_MIN: f32 = 4096.0;
const OPEN_SEA_SKIRT_MAX: f32 = 32_768.0;

/// Offset added to the skirt's `0..=1` fade in vertex alpha. Real vertex alpha never exceeds 1,
/// so `q3_enhanced.wgsl` recognises skirt vertices by `alpha > 1.5` and leaves every other
/// water mesh (including BSP water with authored vertex alpha) untouched.
const OPEN_SEA_SKIRT_ALPHA_BASE: f32 = 2.0;

/// Non-drawing surface flags skipped on untextured inline brush fallback geometry.
const INLINE_NON_DRAWING_FACE: u32 = SURF_NODRAW | SURF_SKIP | SURF_HINT;

/// Triangle batch of textured brush faces sharing one shader and cell.
#[derive(Default)]
struct BrushBatch {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// Original-size dimensions of the image behind shader / texture `name` (picmip-independent;
/// reuses [`TextureCache::cached_diffuse_dims_any`] when already pre-decoded, falling back to
/// a header-only VFS probe).
fn texture_dims(
    vfs: &etgold_vfs::Vfs,
    shaders: &ShaderLibrary,
    textures: &crate::render::bsp_loader::TextureCache,
    name: &str,
) -> Vec2 {
    let image = shader_image_path(shaders, name).unwrap_or_else(|| name.to_owned());
    if let Some((w, h)) = textures
        .cached_diffuse_dims_any(&image)
        .filter(|&(w, h)| w > 0 && h > 0)
    {
        return Vec2::new(w as f32, h as f32);
    }
    read_vfs_texture_bytes(vfs, &image)
        .and_then(|(resolved, bytes)| {
            let cursor = std::io::Cursor::new(bytes);
            let reader = match image::ImageFormat::from_path(&resolved) {
                Ok(fmt) => image::ImageReader::with_format(cursor, fmt),
                Err(_) => image::ImageReader::new(cursor).with_guessed_format().ok()?,
            };
            reader.into_dimensions().ok()
        })
        .filter(|&(w, h)| w > 0 && h > 0)
        .map_or(Vec2::splat(DEFAULT_TEXTURE_DIM), |(w, h)| {
            Vec2::new(w as f32, h as f32)
        })
}

/// Unit planes `(normal, dist)` of `brush` (axial box when it has none).
pub(super) fn brush_planes(brush: &EgwCollisionBrush) -> Vec<(Vec3, f32)> {
    if brush.planes.is_empty() {
        let lo = Vec3::from_array(brush.mins);
        let hi = Vec3::from_array(brush.maxs);
        return vec![
            (Vec3::X, hi.x),
            (Vec3::NEG_X, -lo.x),
            (Vec3::Y, hi.y),
            (Vec3::NEG_Y, -lo.y),
            (Vec3::Z, hi.z),
            (Vec3::NEG_Z, -lo.z),
        ];
    }
    brush
        .planes
        .iter()
        .map(|p| {
            let n = Vec3::from_array(p.normal);
            let len = n.length();
            if n.is_finite() && p.dist.is_finite() && len > 0.7 {
                (n / len, p.dist / len)
            } else {
                (Vec3::Z, f32::INFINITY)
            }
        })
        .collect()
}

/// Convex polygon of plane `face` of a brush (clipped by all its other planes).
pub(super) fn face_winding(
    planes: &[(Vec3, f32)],
    face: usize,
    lo: Vec3,
    hi: Vec3,
) -> Option<Vec<Vec3>> {
    let &(n, dist) = planes.get(face)?;
    if !dist.is_finite() || !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let box_center = (lo + hi) * 0.5;
    let extent = (hi - lo).length().clamp(1.0, 262_144.0);
    let up = if n.z.abs() > 0.9 { Vec3::X } else { Vec3::Z };
    let right = up.cross(n).normalize();
    let up = n.cross(right);
    let center = box_center - n * (n.dot(box_center) - dist);
    let mut winding = vec![
        center + (right + up) * extent,
        center + (-right + up) * extent,
        center + (-right - up) * extent,
        center + (right - up) * extent,
    ];
    for (j, &(m, d)) in planes.iter().enumerate() {
        if j == face || !d.is_finite() {
            continue;
        }
        // A duplicate coplanar plane would clip the face away entirely.
        if m.dot(n) > 0.999 && (d - dist).abs() <= PLANE_EPSILON {
            continue;
        }
        winding = clip_winding(&winding, m, d);
        if winding.len() < 3 {
            return None;
        }
    }
    Some(winding)
}

/// Keep the part of `winding` behind plane `(n, d)` (`n · p <= d`).
fn clip_winding(winding: &[Vec3], n: Vec3, d: f32) -> Vec<Vec3> {
    let mut out = Vec::with_capacity(winding.len() + 1);
    for (i, &a) in winding.iter().enumerate() {
        let b = winding[(i + 1) % winding.len()];
        let da = n.dot(a) - d;
        let db = n.dot(b) - d;
        if da <= PLANE_EPSILON {
            out.push(a);
        }
        if (da < -PLANE_EPSILON && db > PLANE_EPSILON)
            || (da > PLANE_EPSILON && db < -PLANE_EPSILON)
        {
            let t = da / (da - db);
            out.push(a + (b - a) * t);
        }
    }
    out
}

/// Build and spawn merged meshes for every textured face of `table`, recording drawn brushes in
/// `textured` and appending `(material, aabb_min_bevy, aabb_max_bevy)` to `stream_bounds` for
/// spatial HD texture streaming. Returns the number of spawned batches.
pub(super) fn spawn_textured_brushes(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    shaders: &ShaderLibrary,
    manifest: &EgwManifest,
    table: &EgwSurfaceTable,
    textured: &mut HashSet<usize>,
    stream_bounds: &mut Vec<(ModelMaterial, Vec3, Vec3)>,
) -> usize {
    let Some(vfs) = ctx.vfs else {
        return 0;
    };
    let mut by_brush: BTreeMap<u32, Vec<&EgwBrushFace>> = BTreeMap::new();
    for face in table.faces_for(manifest) {
        by_brush.entry(face.brush).or_default().push(face);
    }
    let mut dims: HashMap<String, Vec2> = HashMap::new();
    let mut batches: BTreeMap<(String, i32, i32), BrushBatch> = BTreeMap::new();
    let terrain_xy = heightfield_xy_bounds(manifest);
    let mut sea_skirts: BTreeMap<String, BrushBatch> = BTreeMap::new();
    for (brush_index, faces) in by_brush {
        let Some(brush) = manifest.collision_brushes.get(brush_index as usize) else {
            continue;
        };
        let lo = Vec3::from_array(brush.mins);
        let hi = Vec3::from_array(brush.maxs);
        let planes = brush_planes(brush);
        let center = (lo + hi) * 0.5;
        let cell = (
            (center.x / BRUSH_BATCH_CELL).floor() as i32,
            (center.y / BRUSH_BATCH_CELL).floor() as i32,
        );
        textured.insert(brush_index as usize);
        for face in faces {
            let Some(winding) = face_winding(&planes, face.plane as usize, lo, hi) else {
                continue;
            };
            let shader = face.shader.trim().to_owned();
            let size = *dims
                .entry(shader.clone())
                .or_insert_with(|| texture_dims(vfs, shaders, ctx.textures, &shader));
            let n = planes[face.plane as usize].0;
            // A water surface covering the whole heightfield is the open sea: its outer edge
            // would otherwise end in a hard line against the 3D skybox ocean behind it.
            if n.z > 0.999
                && brush.contents & CONTENTS_WATER != 0
                && terrain_xy.is_some_and(|(t_lo, t_hi)| {
                    lo.x <= t_lo.x + 1.0
                        && lo.y <= t_lo.y + 1.0
                        && hi.x >= t_hi.x - 1.0
                        && hi.y >= t_hi.y - 1.0
                })
                && is_egw_water_shader(&shader, shaders.get(&shader))
            {
                let skirt = sea_skirts.entry(shader.clone()).or_default();
                append_open_sea_skirt(skirt, lo, hi, face.s, face.t, size);
            }
            let batch = batches.entry((shader, cell.0, cell.1)).or_default();
            append_projected_face(batch, &winding, n, face.s, face.t, size);
        }
    }
    for (shader, skirt) in sea_skirts {
        let Some(mesh) = build_open_sea_skirt_mesh(skirt) else {
            continue;
        };
        // Only the enhanced water material fades by vertex alpha.
        let Some(ModelMaterial::Enhanced(material)) = model_material_q3(ctx, &shader) else {
            continue;
        };
        // Named like a brush batch so `upgrade_egw_water_brush_entities_system` treats it as
        // part of the same water surface.
        commands.spawn((
            Mesh3d(ctx.meshes.add(mesh)),
            MeshMaterial3d(material),
            Transform::IDENTITY,
            Visibility::default(),
            MapEntity,
            EgwWorldEntity,
            bevy::light::NotShadowCaster,
            Name::new(format!("egw_brushes {shader} [horizon skirt]")),
        ));
    }
    let mut spawned = 0usize;
    for ((shader, cx, cy), batch) in batches {
        let mut lo_bevy = Vec3::splat(f32::INFINITY);
        let mut hi_bevy = Vec3::splat(f32::NEG_INFINITY);
        for &p in &batch.positions {
            let v = Vec3::from_array(p);
            if v.is_finite() {
                lo_bevy = lo_bevy.min(v);
                hi_bevy = hi_bevy.max(v);
            }
        }
        let Some(mesh) = build_brush_batch_mesh(batch) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, &shader) else {
            continue;
        };
        if lo_bevy.is_finite() && hi_bevy.is_finite() {
            stream_bounds.push((material.clone(), lo_bevy, hi_bevy));
        }
        let mesh = ctx.meshes.add(mesh);
        let name = Name::new(format!("egw_brushes {shader} [{cx},{cy}]"));
        let common = (
            Mesh3d(mesh),
            Transform::IDENTITY,
            Visibility::default(),
            MapEntity,
            EgwWorldEntity,
            name,
        );
        let is_liquid = shader.to_ascii_lowercase().contains("liquids");
        let mut ec = match material {
            ModelMaterial::Standard(h) => commands.spawn((common, MeshMaterial3d(h))),
            ModelMaterial::Enhanced(h) => commands.spawn((common, MeshMaterial3d(h))),
        };
        if is_liquid {
            ec.insert(bevy::light::NotShadowCaster);
        }
        spawned += 1;
    }
    spawned
}

/// XY bounds `(min, max)` of every heightfield tile of `manifest` (`None` without valid tiles).
fn heightfield_xy_bounds(manifest: &EgwManifest) -> Option<(Vec2, Vec2)> {
    let mut lo = Vec2::splat(f32::INFINITY);
    let mut hi = Vec2::splat(f32::NEG_INFINITY);
    for tile in &manifest.tiles {
        let origin = Vec2::from_array(tile.origin_xy);
        if !origin.is_finite() || !tile.tile_size.is_finite() || tile.tile_size <= 0.0 {
            continue;
        }
        lo = lo.min(origin);
        hi = hi.max(origin + Vec2::splat(tile.tile_size));
    }
    (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
}

/// Append the horizon skirt of an open-sea water top face spanning `lo..hi`: four mitred
/// trapezoids continuing the surface outward with the same texel projection. Each trapezoid
/// emits its two inner (water edge) vertices first and its two outer vertices last, the order
/// [`build_open_sea_skirt_mesh`] relies on.
fn append_open_sea_skirt(
    batch: &mut BrushBatch,
    lo: Vec3,
    hi: Vec3,
    s_proj: [f32; 4],
    t_proj: [f32; 4],
    tex_size: Vec2,
) {
    let side = (hi.x - lo.x).max(hi.y - lo.y);
    if !side.is_finite() || !hi.z.is_finite() {
        return;
    }
    let w = (side * OPEN_SEA_SKIRT_FRACTION).clamp(OPEN_SEA_SKIRT_MIN, OPEN_SEA_SKIRT_MAX);
    let z = hi.z;
    let inner = [
        Vec3::new(lo.x, lo.y, z),
        Vec3::new(hi.x, lo.y, z),
        Vec3::new(hi.x, hi.y, z),
        Vec3::new(lo.x, hi.y, z),
    ];
    let outer = [
        Vec3::new(lo.x - w, lo.y - w, z),
        Vec3::new(hi.x + w, lo.y - w, z),
        Vec3::new(hi.x + w, hi.y + w, z),
        Vec3::new(lo.x - w, hi.y + w, z),
    ];
    for (i, j) in [(0, 1), (1, 2), (2, 3), (3, 0)] {
        let quad = [inner[i], inner[j], outer[j], outer[i]];
        append_projected_face(batch, &quad, Vec3::Z, s_proj, t_proj, tex_size);
    }
}

/// Mesh of an [`append_open_sea_skirt`] batch whose vertex alpha carries a fade falling from 1
/// on the water edge to 0 on the outer rim, offset by [`OPEN_SEA_SKIRT_ALPHA_BASE`]. The water
/// branch of `q3_enhanced.wgsl` multiplies its output alpha by that fade, dissolving the
/// playable sea into whatever horizon ocean the sky portal drew behind it.
fn build_open_sea_skirt_mesh(batch: BrushBatch) -> Option<Mesh> {
    let vertex_count = batch.positions.len();
    let mut mesh = build_brush_batch_mesh(batch)?;
    let colors: Vec<[f32; 4]> = (0..vertex_count)
        .map(|i| {
            let fade = if i % 4 < 2 { 1.0 } else { 0.0 };
            [1.0, 1.0, 1.0, OPEN_SEA_SKIRT_ALPHA_BASE + fade]
        })
        .collect();
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    Some(mesh)
}

/// Append one clipped Z-up face polygon with explicit `(s, t)` texel projection into `batch`,
/// converting positions and normals to Bevy Y-up via [`et_to_bevy_pos`] / [`et_to_bevy_normal`].
fn append_projected_face(
    batch: &mut BrushBatch,
    winding: &[Vec3],
    normal_et: Vec3,
    s_proj: [f32; 4],
    t_proj: [f32; 4],
    tex_size: Vec2,
) {
    if winding.len() < 3 {
        return;
    }
    let Ok(base) = u32::try_from(batch.positions.len()) else {
        return;
    };
    let bevy_n = et_to_bevy_normal(normal_et).to_array();
    let s = Vec3::new(s_proj[0], s_proj[1], s_proj[2]);
    let t = Vec3::new(t_proj[0], t_proj[1], t_proj[2]);
    for p in winding {
        batch.positions.push(et_to_bevy_pos(*p).to_array());
        batch.normals.push(bevy_n);
        batch.uvs.push([
            (s.dot(*p) + s_proj[3]) / tex_size.x,
            (t.dot(*p) + t_proj[3]) / tex_size.y,
        ]);
    }
    // Front faces along the plane normal (counter-clockwise in Bevy's right-handed
    // space, whose axis swap preserves handedness).
    let a = winding[0];
    let flip = (winding[1] - a).cross(winding[2] - a).dot(normal_et) < 0.0;
    for k in 1..(winding.len() as u32 - 1) {
        if flip {
            batch
                .indices
                .extend_from_slice(&[base, base + k + 1, base + k]);
        } else {
            batch
                .indices
                .extend_from_slice(&[base, base + k, base + k + 1]);
        }
    }
}

/// Append one clipped Z-up face polygon with box-projected UVs (fallback for untextured solid
/// inline brushes without `.egwsurf` entries).
fn append_planar_fallback_face(batch: &mut BrushBatch, winding: &[Vec3], normal_et: Vec3) {
    if winding.len() < 3 {
        return;
    }
    let Ok(base) = u32::try_from(batch.positions.len()) else {
        return;
    };
    let bevy_n = et_to_bevy_normal(normal_et);
    let abs_n = bevy_n.abs();
    for p in winding {
        let bp = et_to_bevy_pos(*p);
        batch.positions.push(bp.to_array());
        batch.normals.push(bevy_n.to_array());
        batch.uvs.push(if abs_n.y >= abs_n.x && abs_n.y >= abs_n.z {
            [bp.x / 128.0, bp.z / 128.0]
        } else if abs_n.x >= abs_n.z {
            [bp.z / 128.0, -bp.y / 128.0]
        } else {
            [bp.x / 128.0, -bp.y / 128.0]
        });
    }
    let a = winding[0];
    let flip = (winding[1] - a).cross(winding[2] - a).dot(normal_et) < 0.0;
    for k in 1..(winding.len() as u32 - 1) {
        if flip {
            batch
                .indices
                .extend_from_slice(&[base, base + k + 1, base + k]);
        } else {
            batch
                .indices
                .extend_from_slice(&[base, base + k, base + k + 1]);
        }
    }
}

fn build_brush_batch_mesh(batch: BrushBatch) -> Option<Mesh> {
    if batch.indices.is_empty() {
        return None;
    }
    let vertex_count = batch.positions.len();
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, batch.positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, batch.normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, batch.uvs);
    // Unified vertex-colour layout shared with the other Q3 model pipelines.
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0_f32; 4]; vertex_count]);
    mesh.insert_indices(Indices::U32(batch.indices));
    ensure_valid_mesh_tangents(&mut mesh);
    Some(mesh)
}

fn resolve_inline_q3_material(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shader: &str,
) -> Option<Handle<Q3EnhancedMaterial>> {
    match model_material_q3(ctx, shader)? {
        ModelMaterial::Enhanced(h) => Some(h),
        ModelMaterial::Standard(h) => {
            let base = ctx.materials.get(&h).cloned().unwrap_or_default();
            Some(ctx.q3_materials.add(plain_q3_material(base, ctx.settings)))
        }
    }
}

/// Build renderable [`SubmodelMeshPart`]s for every inline brush submodel (`*1..N`) in `manifest`,
/// combining `.egwsurf` textured faces with default-material clipped geometry for untextured solid
/// inline brushes. Trigger/nodraw inline models (`SURF_NODRAW` on every face) emit no parts.
pub(crate) fn build_egw_inline_models(
    ctx: &mut Q3ModelAssetCtx<'_>,
    shaders: Option<&ShaderLibrary>,
    manifest: &EgwManifest,
    surface_table: Option<&EgwSurfaceTable>,
) -> HashMap<usize, Vec<SubmodelMeshPart>> {
    let mut out: HashMap<usize, Vec<SubmodelMeshPart>> = HashMap::new();
    if manifest.inline_models.is_empty() {
        return out;
    }

    let mut by_model_brush: BTreeMap<(usize, usize), Vec<&EgwInlineBrushFace>> = BTreeMap::new();
    if let Some(table) = surface_table {
        for face in table.inline_faces_for(manifest) {
            by_model_brush
                .entry((face.model as usize, face.brush as usize))
                .or_default()
                .push(face);
        }
    }

    let mut dims: HashMap<String, Vec2> = HashMap::new();
    let mut fallback_mat: Option<Handle<Q3EnhancedMaterial>> = None;

    for (idx, inline) in manifest.inline_models.iter().enumerate() {
        let model_idx = idx + 1;
        let sub_extent = (Vec3::from_array(inline.maxs) - Vec3::from_array(inline.mins))
            .abs()
            .max_element();
        let sub_casts_shadows = sub_extent.is_finite() && sub_extent >= 16.0;
        let sub_has_liquid = inline
            .brushes
            .iter()
            .any(|b| b.contents & (CONTENTS_WATER | CONTENTS_SLIME | CONTENTS_LAVA) != 0);

        let mut shader_batches: BTreeMap<String, BrushBatch> = BTreeMap::new();
        let mut fallback_batch = BrushBatch::default();

        for (brush_idx, brush) in inline.brushes.iter().enumerate() {
            let lo = Vec3::from_array(brush.mins);
            let hi = Vec3::from_array(brush.maxs);
            if !lo.is_finite() || !hi.is_finite() {
                continue;
            }
            let planes = brush_planes(brush);
            if let Some(faces) = by_model_brush.get(&(model_idx, brush_idx)) {
                for face in faces {
                    let Some(winding) = face_winding(&planes, face.plane as usize, lo, hi) else {
                        continue;
                    };
                    let shader = face.shader.trim().to_owned();
                    let size =
                        *dims
                            .entry(shader.clone())
                            .or_insert_with(|| match (ctx.vfs, shaders) {
                                (Some(vfs), Some(sh)) => {
                                    texture_dims(vfs, sh, ctx.textures, &shader)
                                }
                                _ => Vec2::splat(DEFAULT_TEXTURE_DIM),
                            });
                    let n = planes[face.plane as usize].0;
                    let batch = shader_batches.entry(shader).or_default();
                    append_projected_face(batch, &winding, n, face.s, face.t, size);
                }
            } else if brush.contents & CONTENTS_SOLID != 0 {
                if !brush.planes.is_empty()
                    && brush
                        .planes
                        .iter()
                        .all(|p| p.surface_flags & INLINE_NON_DRAWING_FACE != 0)
                {
                    continue;
                }
                for (p_idx, &(n, _)) in planes.iter().enumerate() {
                    if brush
                        .planes
                        .get(p_idx)
                        .is_some_and(|p| p.surface_flags & INLINE_NON_DRAWING_FACE != 0)
                    {
                        continue;
                    }
                    let Some(winding) = face_winding(&planes, p_idx, lo, hi) else {
                        continue;
                    };
                    append_planar_fallback_face(&mut fallback_batch, &winding, n);
                }
            }
        }

        let mut parts: Vec<SubmodelMeshPart> = Vec::new();
        let mut liquid_tagged = false;
        for (shader, batch) in shader_batches {
            let Some(mesh) = build_brush_batch_mesh(batch) else {
                continue;
            };
            let Some(material) = resolve_inline_q3_material(ctx, &shader) else {
                continue;
            };
            let is_liquid = shader.to_ascii_lowercase().contains("liquids");
            let tag_liquid = sub_has_liquid && !liquid_tagged;
            liquid_tagged |= tag_liquid;
            parts.push(SubmodelMeshPart {
                mesh: ctx.meshes.add(mesh),
                material,
                lightmap: None,
                lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                deform: None,
                deform_aabb: None,
                casts_shadows: sub_casts_shadows && !is_liquid,
                shadow_only_material: None,
                is_liquid_submodel: tag_liquid,
                light_beams: Vec::new(),
            });
        }
        if let Some(mesh) = build_brush_batch_mesh(fallback_batch) {
            let mat = fallback_mat
                .get_or_insert_with(|| {
                    let detail = ctx.images.add(build_egw_detail_texture(128, true));
                    let std_mat = StandardMaterial {
                        base_color: Color::srgb(0.56, 0.54, 0.50),
                        base_color_texture: Some(detail),
                        perceptual_roughness: 0.88,
                        ..default()
                    };
                    ctx.q3_materials
                        .add(plain_q3_material(std_mat, ctx.settings))
                })
                .clone();
            let tag_liquid = sub_has_liquid && !liquid_tagged;
            parts.push(SubmodelMeshPart {
                mesh: ctx.meshes.add(mesh),
                material: mat,
                lightmap: None,
                lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
                deform: None,
                deform_aabb: None,
                casts_shadows: sub_casts_shadows,
                shadow_only_material: None,
                is_liquid_submodel: tag_liquid,
                light_beams: Vec::new(),
            });
        }

        if !parts.is_empty() {
            out.insert(model_idx, parts);
        }
    }

    out
}

/// Spawn initial [`InlineBrushModel`] placements for non-trigger inline brush entities authored in
/// the `.egw` entity string so offline Map Explore shows doors/explosives/statics and live
/// `place_brush_entities` can drive or hide them from snapshots.
pub(super) fn spawn_egw_inline_model_placements(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    bsp: Option<&BspMap>,
    inline_models: &HashMap<usize, Vec<SubmodelMeshPart>>,
) -> usize {
    let Some(bsp) = bsp else {
        return 0;
    };
    let mut spawned = 0usize;
    for ent in &bsp.entities {
        let Some(model_idx) = ent.inline_model_index() else {
            continue;
        };
        if model_idx == 0 {
            continue;
        }
        if ent.classname().is_some_and(|c| {
            let lower = c.to_ascii_lowercase();
            lower.starts_with("trigger_") || lower == "func_invisible_user"
        }) {
            continue;
        }
        let Some(parts) = inline_models.get(&model_idx) else {
            continue;
        };
        let origin_bevy = ent
            .origin()
            .filter(|o| o.is_finite())
            .map(et_to_bevy_pos)
            .filter(|p| p.is_finite())
            .unwrap_or(Vec3::ZERO);
        let start_invisible = ent
            .classname()
            .is_some_and(|c| c.eq_ignore_ascii_case("func_static"))
            && ent
                .get("spawnflags")
                .and_then(|s| s.trim().parse::<u32>().ok())
                .is_some_and(|flags| (flags & 1) != 0);
        let transform = Transform::from_translation(origin_bevy);
        for (part_idx, part) in parts.iter().enumerate() {
            let mut ec =
                spawn_inline_model_part(commands, meshes, model_idx, part_idx, part, transform);
            ec.insert((
                InlineBrushModel {
                    model_index: model_idx,
                },
                EgwWorldEntity,
            ));
            if start_invisible {
                ec.insert(Visibility::Hidden);
            }
            spawned += 1;
        }
    }
    spawned
}
