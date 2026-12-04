//! Stock id Tech 3 assets in ETGold Worlds (#138).
//!
//! `.egw` worlds may reference the mounted game data (`pak0.pk3`) directly instead of bundling
//! their own art:
//!
//! - **`.md3` / `.mdc` instances:** an [`etgold_bsp::EgwInstance`] `model_path` (or LOD path)
//!   ending in `.md3` / `.mdc` renders through the game-model pipeline
//!   ([`load_static_model_parts`] + Q3 shader materials: alpha-tested foliage, two-sided
//!   `cull none`, `tcMod`, …). Each path's full-detail mesh is one EGW LOD level; list `_1.md3`
//!   style files in `lod_models` for distance switching.
//! - **Q3-shaded `.glb` props:** glTF materials whose *name* is a Q3 shader or texture path
//!   (`textures/town_wall/town_c38a`, `models/mapobjects/tree_temperate_sd/leaves_temperate1`)
//!   render with that shader / stock texture (UVs from the glTF), so original geometry can wear
//!   the stock art. Other materials keep their glTF PBR factors.
//! - **Textured brushes:** faces listed in the `maps/<name>.egwsurf` companion
//!   ([`EgwSurfaceTable`]) draw with their Q3 shader and `.map` texture projection, merged per
//!   shader and 4096-unit cell.
//! - **Terrain layers:** [`shader_image_path`] resolves an [`etgold_bsp::EgwMaterialRef`]
//!   naming a Q3 shader to its first image stage.
//!
//! [`prepare_egw_stock_assets_system`] runs right before
//! [`super::spawn_egw_world_system`], which takes the prepared models and skips the brushes
//! drawn here.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_bsp::{EgwBrushFace, EgwCollisionBrush, EgwManifest, EgwSurfaceTable};
use etgold_models::SkinMapping;
use etgold_shader::ShaderLibrary;

use super::EgwWorldEntity;
use super::props::{EgwPropModel, EgwPropModelInfo};
use crate::render::bsp_loader::read_vfs_texture_bytes;
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::lighting::MapEntity;
use crate::render::material::ModelMaterialCache;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, Q3ModelAssetParams, ensure_valid_mesh_tangents, glb_parts_q3,
    load_static_model_parts, model_material_q3,
};

/// Side length (Quake units) of the XY cells textured brush faces are merged into, so far
/// batches still frustum-cull.
pub const BRUSH_BATCH_CELL: f32 = 4096.0;

/// Texture size assumed when a brush face's image cannot be read.
const DEFAULT_TEXTURE_DIM: f32 = 256.0;

/// Averaged colour (sRGB) given to stock models for impostors and HLOD proxy boxes.
const STOCK_MODEL_AVERAGE_SRGB: Vec3 = Vec3::new(0.42, 0.40, 0.34);

/// Distance (Quake units) within which a clipped face point lies on a plane.
const PLANE_EPSILON: f32 = 0.05;

/// Whether `path` names an id Tech 3 `.md3` / `.mdc` model.
#[must_use]
pub fn is_q3_model_path(path: &str) -> bool {
    let bytes = path.trim().as_bytes();
    bytes.len() > 4 && {
        let ext = &bytes[bytes.len() - 4..];
        ext.eq_ignore_ascii_case(b".md3") || ext.eq_ignore_ascii_case(b".mdc")
    }
}

/// Whether a glTF material name is a Q3 shader / texture reference (`textures/...`,
/// `models/...`) rather than a plain material label.
#[must_use]
pub fn is_q3_material_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    (lower.starts_with("textures/") || lower.starts_with("models/"))
        && lower.len() <= etgold_bsp::MAX_EGW_SHADER_NAME_LEN
        && !lower.contains("..")
        && !lower.contains(char::is_whitespace)
}

/// First image stage (or editor image) of Q3 shader `name`, when it is scripted.
#[must_use]
pub fn shader_image_path(shaders: &ShaderLibrary, name: &str) -> Option<String> {
    shaders
        .get(name.trim())
        .and_then(|def| def.primary_diffuse_texture())
        .map(str::to_owned)
}

/// Stock assets prepared for the loaded ETGold World.
#[derive(Resource, Debug, Default)]
pub struct EgwStockAssets {
    /// Prepared prop models by VFS path, taken by [`super::spawn_egw_world_system`].
    models: HashMap<String, EgwPropModel>,
    /// World brush indices drawn textured here (skipped by the default brush pass).
    textured_brushes: HashSet<usize>,
}

impl EgwStockAssets {
    /// Take the prepared model of `path` (`None`: not a stock / Q3-shaded model).
    pub fn take_model(&mut self, path: &str) -> Option<EgwPropModel> {
        self.models.remove(path)
    }

    /// Whether world brush `index` is drawn by the textured brush pass.
    #[must_use]
    pub fn is_textured_brush(&self, index: usize) -> bool {
        self.textured_brushes.contains(&index)
    }
}

/// Spawn one mesh part with `material` under `parent` (instance LOD groups).
pub fn spawn_part(
    parent: &mut ChildSpawnerCommands,
    mesh: &Handle<Mesh>,
    material: &ModelMaterial,
) {
    spawn_part_with_options(parent, mesh, material, true, None);
}

/// Spawn one mesh part under `parent` with optional shadow-caster suppression and
/// [`bevy::camera::visibility::VisibilityRange`] dithered LOD cross-fading (#139).
pub fn spawn_part_with_options(
    parent: &mut ChildSpawnerCommands,
    mesh: &Handle<Mesh>,
    material: &ModelMaterial,
    cast_shadows: bool,
    visibility_range: Option<&bevy::camera::visibility::VisibilityRange>,
) {
    let mut ec = match material {
        ModelMaterial::Standard(h) => {
            parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
        }
        ModelMaterial::Enhanced(h) => {
            parent.spawn((Mesh3d(mesh.clone()), MeshMaterial3d(h.clone())))
        }
    };
    if !cast_shadows {
        ec.insert(bevy::light::NotShadowCaster);
    }
    if let Some(range) = visibility_range {
        ec.insert(range.clone());
    }
}

/// Prepare stock models and spawn textured brushes for a newly loaded ETGold World (runs before
/// [`super::spawn_egw_world_system`], after the model material cache is cleared for the map).
#[allow(clippy::too_many_arguments)]
pub fn prepare_egw_stock_assets_system(
    mut commands: Commands,
    loaded: Res<crate::render::LoadedMapAssets>,
    vfs_res: Option<Res<crate::render::MapVfsResource>>,
    mut assets: Q3ModelAssetParams,
    mut material_cache: ResMut<ModelMaterialCache>,
    mut stock: ResMut<EgwStockAssets>,
    mut last: Local<Option<usize>>,
) {
    if !loaded.is_changed() {
        return;
    }
    let Some(egw) = loaded.egw.as_ref() else {
        if last.is_some() {
            *stock = EgwStockAssets::default();
            *last = None;
        }
        return;
    };
    let key = Arc::as_ptr(egw) as usize;
    if *last == Some(key) {
        return;
    }
    *last = Some(key);
    *stock = EgwStockAssets::default();
    let Some(vfs_res) = vfs_res.as_deref() else {
        return;
    };
    let manifest = &egw.manifest;
    let mut ctx = assets.ctx(Some(vfs_res), Some(&mut material_cache));

    let mut seen: HashSet<&str> = HashSet::new();
    let mut stock_models = 0usize;
    for inst in &manifest.instances {
        let paths = std::iter::once(inst.model_path.as_str())
            .chain(inst.lod_models.iter().map(|l| l.model_path.as_str()));
        for path in paths {
            if !seen.insert(path) {
                continue;
            }
            if let Some(model) = load_stock_model(&mut ctx, path) {
                stock_models += 1;
                stock.models.insert(path.to_owned(), model);
            }
        }
    }

    let map_name = loaded.map_name.as_deref().unwrap_or(manifest.name.as_str());
    let mut textured = HashSet::new();
    let brush_batches = match EgwSurfaceTable::load_from_vfs(&vfs_res.vfs, map_name) {
        None => 0,
        Some(Err(err)) => {
            tracing::warn!(map = %map_name, %err, "invalid .egwsurf brush surfaces; using defaults");
            0
        }
        Some(Ok(table)) => spawn_textured_brushes(
            &mut commands,
            &mut ctx,
            &vfs_res.shaders,
            manifest,
            &table,
            &mut textured,
        ),
    };
    stock.textured_brushes = textured;
    tracing::info!(
        map = %map_name,
        stock_models,
        textured_brushes = stock.textured_brushes.len(),
        brush_batches,
        "prepared ETGold World stock assets"
    );
}

/// Prepare `path` when it is a stock `.md3` / `.mdc`, or a `.glb` (Q3-named materials render
/// through their shaders; other `.glb`s keep plain PBR factors). `None` when it is neither or
/// fails to load (logged by the loaders).
fn load_stock_model(ctx: &mut Q3ModelAssetCtx<'_>, path: &str) -> Option<EgwPropModel> {
    if is_q3_model_path(path) {
        let resolved = load_static_model_parts(path, None, None, None, false, ctx)?;
        let info = resolved
            .md3_set
            .as_ref()
            .and_then(|set| set.lods.first())
            .and_then(|m| m.frames.first())
            .filter(|f| f.mins.is_finite() && f.maxs.is_finite() && f.mins.cmple(f.maxs).all())
            .map(|f| EgwPropModelInfo {
                bounds_min: f.mins,
                bounds_max: f.maxs,
                average_srgb: STOCK_MODEL_AVERAGE_SRGB,
            });
        let parts = resolved.lods.into_iter().next().unwrap_or_default();
        return Some(EgwPropModel {
            parts,
            info,
            scene: None,
        });
    }
    let vfs = ctx.vfs?;
    let mut scene = super::read_glb_scene(vfs, path)?;
    let skin_text: String = scene
        .materials
        .iter()
        .filter_map(|m| m.name.as_deref())
        .filter(|n| is_q3_material_name(n))
        .map(|n| format!("{n},{n}\n"))
        .collect();
    let parts = if skin_text.is_empty() {
        super::glb_scene_parts(&scene, ctx.meshes, ctx.materials)
            .into_iter()
            .map(|(mesh, mat)| (mesh, ModelMaterial::Standard(mat)))
            .collect()
    } else {
        let skin = SkinMapping::parse(&skin_text).ok()?;
        glb_parts_q3(&scene, Some(&skin), None, ctx)
    };
    let info = EgwPropModelInfo::from_scene(&scene);
    scene.images = Vec::new();
    Some(EgwPropModel {
        parts,
        info,
        scene: Some(Arc::new(scene)),
    })
}

/// Triangle batch of textured brush faces sharing one shader and cell.
#[derive(Default)]
struct BrushBatch {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

/// Original-size dimensions of the image behind shader / texture `name` (picmip-independent,
/// header only).
fn texture_dims(vfs: &etgold_vfs::Vfs, shaders: &ShaderLibrary, name: &str) -> Vec2 {
    let image = shader_image_path(shaders, name).unwrap_or_else(|| name.to_owned());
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
fn brush_planes(brush: &EgwCollisionBrush) -> Vec<(Vec3, f32)> {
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
fn face_winding(planes: &[(Vec3, f32)], face: usize, lo: Vec3, hi: Vec3) -> Option<Vec<Vec3>> {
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
/// `textured`. Returns the number of spawned batches.
fn spawn_textured_brushes(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    shaders: &ShaderLibrary,
    manifest: &EgwManifest,
    table: &EgwSurfaceTable,
    textured: &mut HashSet<usize>,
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
                .or_insert_with(|| texture_dims(vfs, shaders, &shader));
            let n = planes[face.plane as usize].0;
            let batch = batches.entry((shader, cell.0, cell.1)).or_default();
            let Ok(base) = u32::try_from(batch.positions.len()) else {
                continue;
            };
            let bevy_n = et_to_bevy_normal(n).to_array();
            let s = Vec3::new(face.s[0], face.s[1], face.s[2]);
            let t = Vec3::new(face.t[0], face.t[1], face.t[2]);
            for p in &winding {
                batch.positions.push(et_to_bevy_pos(*p).to_array());
                batch.normals.push(bevy_n);
                batch.uvs.push([
                    (s.dot(*p) + face.s[3]) / size.x,
                    (t.dot(*p) + face.t[3]) / size.y,
                ]);
            }
            // Front faces along the plane normal (counter-clockwise in Bevy's right-handed
            // space, whose axis swap preserves handedness).
            let a = winding[0];
            let flip = (winding[1] - a).cross(winding[2] - a).dot(n) < 0.0;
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
    }
    let mut spawned = 0usize;
    for ((shader, cx, cy), batch) in batches {
        if batch.indices.is_empty() {
            continue;
        }
        let Some(material) = model_material_q3(ctx, &shader) else {
            continue;
        };
        let vertex_count = batch.positions.len();
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, batch.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, batch.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, batch.uvs);
        // Unified vertex-colour layout shared with the other Q3 model pipelines.
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.0_f32; 4]; vertex_count]);
        mesh.insert_indices(Indices::U32(batch.indices));
        ensure_valid_mesh_tangents(&mut mesh);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q3_model_and_material_names_are_recognised() {
        assert!(is_q3_model_path(
            "models/mapobjects/miltary_trim/sandbag1_45.md3"
        ));
        assert!(is_q3_model_path("models/furniture/barrel/barrel_a.MDC"));
        assert!(!is_q3_model_path("models/iron_valley/house.glb"));
        assert!(is_q3_material_name("textures/town_wall/town_c38a"));
        assert!(is_q3_material_name(
            "models/mapobjects/tree_temperate_sd/leaves_temperate1"
        ));
        assert!(!is_q3_material_name("house_walls"));
        assert!(!is_q3_material_name("textures/../secret"));
    }

    #[test]
    fn box_face_winding_is_the_clipped_quad() {
        let brush = EgwCollisionBrush {
            mins: [1000.0, -16.0, 0.0],
            maxs: [1064.0, 16.0, 128.0],
            contents: 1,
            planes: Vec::new(),
        };
        let planes = brush_planes(&brush);
        let w = face_winding(
            &planes,
            0,
            Vec3::from_array(brush.mins),
            Vec3::from_array(brush.maxs),
        )
        .expect("+X face");
        assert_eq!(w.len(), 4);
        for p in w {
            assert!((p.x - 1064.0).abs() < 0.01);
            assert!(p.y >= -16.01 && p.y <= 16.01 && p.z >= -0.01 && p.z <= 128.01);
        }
    }
}
