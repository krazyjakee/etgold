//! `.egw` static prop models (#52, #54): drawable `.glb` parts with collision-only `col_*` nodes
//! stripped, model bounds and averaged colour for far representations, merged HLOD cluster
//! proxies, and model-sized, model-coloured impostor billboards.

use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_models::{GlbPrimitive, GlbScene};

use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::models::ModelMaterial;

/// Case-insensitive name prefix of glTF nodes that only feed build-time collision brushes and are
/// never drawn.
pub const COLLISION_NODE_PREFIX: &str = "col_";

/// Vertex cap of one merged HLOD cluster proxy; larger clusters fall back to member boxes.
pub const MAX_HLOD_PROXY_VERTICES: usize = 262_144;

/// Model-space box (Z-up, Quake units) assumed for props whose model failed to load.
const FALLBACK_PROP_HALF_EXTENT: f32 = 64.0;

/// Whether `prim` is instanced by a collision-only glTF node (`col_*`, case-insensitive), the
/// same rule `etgold-modkit` uses to compile prop collision brushes at build time.
#[must_use]
pub fn is_collision_only_glb_primitive(prim: &GlbPrimitive) -> bool {
    prim.node_name.as_deref().is_some_and(|name| {
        name.get(..COLLISION_NODE_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(COLLISION_NODE_PREFIX))
    })
}

/// Remove every collision-only primitive from `scene`, returning how many were dropped.
pub fn strip_collision_only_primitives(scene: &mut GlbScene) -> usize {
    let before = scene.primitives.len();
    scene
        .primitives
        .retain(|prim| !is_collision_only_glb_primitive(prim));
    before - scene.primitives.len()
}

/// Far-representation metadata of a drawable `.glb` model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EgwPropModelInfo {
    /// Model-space (id Tech 3 Z-up) minimum corner of the drawable primitives.
    pub bounds_min: Vec3,
    /// Model-space (id Tech 3 Z-up) maximum corner of the drawable primitives.
    pub bounds_max: Vec3,
    /// Surface-area-weighted average base colour, in the same sRGB-encoded convention
    /// [`super::glb_standard_material`] gives the glTF factor.
    pub average_srgb: Vec3,
}

impl EgwPropModelInfo {
    /// Bounds and area-weighted colour of `scene`'s primitives (`None` without finite geometry).
    #[must_use]
    pub fn from_scene(scene: &GlbScene) -> Option<Self> {
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        let mut color_sum = Vec3::ZERO;
        let mut area_sum = 0.0_f32;
        let mut plain_sum = Vec3::ZERO;
        for prim in &scene.primitives {
            let color = primitive_srgb(scene, prim);
            plain_sum += color;
            for p in prim.positions.iter().filter(|p| p.is_finite()) {
                lo = lo.min(*p);
                hi = hi.max(*p);
            }
            let mut area = 0.0_f32;
            for tri in prim.indices.as_chunks::<3>().0 {
                let (Some(a), Some(b), Some(c)) = (
                    prim.positions.get(tri[0] as usize),
                    prim.positions.get(tri[1] as usize),
                    prim.positions.get(tri[2] as usize),
                ) else {
                    continue;
                };
                let twice = (*b - *a).cross(*c - *a).length();
                if twice.is_finite() {
                    area += twice * 0.5;
                }
            }
            color_sum += color * area;
            area_sum += area;
        }
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let average_srgb = if area_sum > 1e-6 && color_sum.is_finite() {
            color_sum / area_sum
        } else if scene.primitives.is_empty() {
            Vec3::splat(0.5)
        } else {
            plain_sum / scene.primitives.len() as f32
        };
        Some(Self {
            bounds_min: lo,
            bounds_max: hi,
            average_srgb: average_srgb.clamp(Vec3::ZERO, Vec3::ONE),
        })
    }

    /// Radius around the model origin enclosing the whole model, whatever its rotation.
    #[must_use]
    pub fn radius(&self) -> f32 {
        self.bounds_min.length().max(self.bounds_max.length())
    }
}

/// sRGB-encoded base colour factor of `prim`'s material (glTF default material: white).
fn primitive_srgb(scene: &GlbScene, prim: &GlbPrimitive) -> Vec3 {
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

/// A drawable prop model loaded for an `.egw` world: a `.glb` (plain PBR factors, or Q3 shader
/// materials via [`super::stock`]) or a stock `.md3` / `.mdc`.
#[derive(Debug, Clone, Default)]
pub struct EgwPropModel {
    /// Render meshes + materials (empty when the model is missing or has nothing drawable).
    pub parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// Bounds / averaged colour of the drawable geometry.
    pub info: Option<EgwPropModelInfo>,
    /// Drawable geometry (embedded images dropped) kept while the world spawns, for merged HLOD
    /// cluster proxies.
    pub scene: Option<Arc<GlbScene>>,
}

/// Load `path` from the VFS as an [`EgwPropModel`] (empty, logged, on any error).
pub fn load_prop_model(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) -> EgwPropModel {
    // Stock id Tech 3 models are prepared by `stock::prepare_egw_stock_assets_system`.
    if super::stock::is_q3_model_path(path) {
        return EgwPropModel::default();
    }
    let Some(mut scene) = super::read_glb_scene(vfs, path) else {
        return EgwPropModel::default();
    };
    let parts = super::glb_scene_parts(&scene, meshes, materials)
        .into_iter()
        .map(|(mesh, mat)| (mesh, ModelMaterial::Standard(mat)))
        .collect();
    super::stock::bake_embedded_base_color_averages(&mut scene);
    let info = EgwPropModelInfo::from_scene(&scene);
    // Only geometry + material factors are needed past this point.
    scene.images = Vec::new();
    EgwPropModel {
        parts,
        info,
        scene: Some(Arc::new(scene)),
    }
}

/// World transform of an `.egw` instance root (Bevy Y-up), `None` for non-finite placements.
#[must_use]
pub fn instance_transform(instance: &etgold_bsp::EgwInstance) -> Option<Transform> {
    let origin = Vec3::from_array(instance.origin);
    let angles = Vec3::from_array(instance.angles_deg);
    if !origin.is_finite() || !angles.is_finite() {
        return None;
    }
    let scale = if instance.scale.is_finite() && instance.scale > 0.0 {
        instance.scale
    } else {
        1.0
    };
    Some(Transform {
        translation: et_to_bevy_pos(origin),
        rotation: crate::render::vehicles::et_model_angles_to_bevy_quat(angles),
        scale: Vec3::splat(scale),
    })
}

/// Billboard impostor quad for a model with Z-up model-space bounds `info`: as wide as the
/// model's widest horizontal extent, as tall as the model, facing `+Z` (rotated toward the camera
/// around its vertical axis), with a darker base like ambient-occluded foliage. Returns the mesh
/// and the child translation (Bevy Y-up, model space) placing its bottom centre under the model.
#[must_use]
pub fn build_prop_impostor(info: Option<&EgwPropModelInfo>) -> (Mesh, Vec3) {
    let (lo, hi) = info.map_or(
        (Vec3::new(-48.0, -48.0, 0.0), Vec3::new(48.0, 48.0, 128.0)),
        |i| (i.bounds_min, i.bounds_max),
    );
    let size = (hi - lo).max(Vec3::splat(8.0));
    let hw = size.x.max(size.y) * 0.5;
    let h = size.z;
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_POSITION,
        vec![[-hw, 0.0, 0.0], [hw, 0.0, 0.0], [hw, h, 0.0], [-hw, h, 0.0]],
    );
    // Half sky-facing so distant props are lit like the ground around them rather than flipping
    // brightness with the view direction.
    let n = Vec3::new(0.0, 0.6, 0.8).to_array();
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![n; 4]);
    mesh.insert_attribute(
        Mesh::ATTRIBUTE_UV_0,
        vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
    );
    let base = [0.7, 0.7, 0.7, 1.0];
    let top = [1.0, 1.0, 1.0, 1.0];
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![base, base, top, top]);
    mesh.insert_indices(Indices::U32(vec![0, 1, 2, 0, 2, 3]));
    let center = (lo + hi) * 0.5;
    let offset = et_to_bevy_pos(Vec3::new(center.x, center.y, lo.z));
    (
        mesh,
        if offset.is_finite() {
            offset
        } else {
            Vec3::ZERO
        },
    )
}

/// Impostor material for a model's averaged colour (vertex colours shade it).
#[must_use]
pub fn prop_impostor_material(info: Option<&EgwPropModelInfo>) -> StandardMaterial {
    let c = info.map_or(Vec3::new(0.46, 0.50, 0.42), |i| i.average_srgb);
    StandardMaterial {
        base_color: Color::srgb(c.x, c.y, c.z),
        perceptual_roughness: 0.95,
        reflectance: 0.2,
        double_sided: true,
        cull_mode: None,
        ..default()
    }
}

/// Accumulates HLOD cluster members (transformed into world space) into one vertex-coloured
/// proxy mesh, so a distant cluster is one draw that keeps its members' shapes and colours.
#[derive(Debug, Default)]
pub struct HlodProxyBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    colors: Vec<[f32; 4]>,
    indices: Vec<u32>,
}

impl HlodProxyBuilder {
    /// Vertices accumulated so far.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// Append every primitive of `scene` placed by `transform`; returns `false` (appending
    /// nothing) when it would exceed [`MAX_HLOD_PROXY_VERTICES`].
    pub fn add_scene(&mut self, scene: &GlbScene, transform: &Transform) -> bool {
        let verts: usize = scene.primitives.iter().map(|p| p.positions.len()).sum();
        if self.positions.len().saturating_add(verts) > MAX_HLOD_PROXY_VERTICES {
            return false;
        }
        for prim in &scene.primitives {
            let Ok(base) = u32::try_from(self.positions.len()) else {
                return false;
            };
            let srgb = primitive_srgb(scene, prim);
            let lin = Color::srgb(srgb.x, srgb.y, srgb.z).to_linear();
            let color = [lin.red, lin.green, lin.blue, 1.0];
            for (i, p) in prim.positions.iter().enumerate() {
                let world = transform.transform_point(et_to_bevy_pos(*p));
                let world = if world.is_finite() {
                    world
                } else {
                    transform.translation
                };
                self.positions.push(world.to_array());
                let n = prim
                    .normals
                    .get(i)
                    .map(|n| (transform.rotation * et_to_bevy_normal(*n)).normalize_or(Vec3::Y))
                    .unwrap_or(Vec3::Y);
                self.normals.push(n.to_array());
                self.colors.push(color);
            }
            let count = prim.positions.len();
            for tri in prim.indices.as_chunks::<3>().0 {
                if tri.iter().all(|&i| (i as usize) < count) {
                    self.indices
                        .extend(tri.iter().map(|&i| base.saturating_add(i)));
                }
            }
        }
        true
    }

    /// Append an axial model-space box (Z-up `lo..hi`, sRGB colour) placed by `transform`.
    pub fn add_box(&mut self, lo: Vec3, hi: Vec3, transform: &Transform, srgb: Vec3) {
        if !lo.is_finite() || !hi.is_finite() || self.positions.len() + 24 > MAX_HLOD_PROXY_VERTICES
        {
            return;
        }
        let Ok(base) = u32::try_from(self.positions.len()) else {
            return;
        };
        // Bevy Y-up corners of the Z-up box (`(x, y, z) -> (x, z, -y)`).
        let l = Vec3::new(lo.x.min(hi.x), lo.z.min(hi.z), -lo.y.max(hi.y));
        let h = Vec3::new(lo.x.max(hi.x), lo.z.max(hi.z), -lo.y.min(hi.y));
        let faces: [([Vec3; 4], Vec3); 6] = [
            (
                [
                    Vec3::new(h.x, l.y, l.z),
                    Vec3::new(h.x, h.y, l.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(h.x, l.y, h.z),
                ],
                Vec3::X,
            ),
            (
                [
                    Vec3::new(l.x, l.y, l.z),
                    Vec3::new(l.x, l.y, h.z),
                    Vec3::new(l.x, h.y, h.z),
                    Vec3::new(l.x, h.y, l.z),
                ],
                Vec3::NEG_X,
            ),
            (
                [
                    Vec3::new(l.x, h.y, l.z),
                    Vec3::new(l.x, h.y, h.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(h.x, h.y, l.z),
                ],
                Vec3::Y,
            ),
            (
                [
                    Vec3::new(l.x, l.y, l.z),
                    Vec3::new(h.x, l.y, l.z),
                    Vec3::new(h.x, l.y, h.z),
                    Vec3::new(l.x, l.y, h.z),
                ],
                Vec3::NEG_Y,
            ),
            (
                [
                    Vec3::new(l.x, l.y, h.z),
                    Vec3::new(h.x, l.y, h.z),
                    Vec3::new(h.x, h.y, h.z),
                    Vec3::new(l.x, h.y, h.z),
                ],
                Vec3::Z,
            ),
            (
                [
                    Vec3::new(l.x, l.y, l.z),
                    Vec3::new(l.x, h.y, l.z),
                    Vec3::new(h.x, h.y, l.z),
                    Vec3::new(h.x, l.y, l.z),
                ],
                Vec3::NEG_Z,
            ),
        ];
        let lin = Color::srgb(srgb.x, srgb.y, srgb.z).to_linear();
        let color = [lin.red, lin.green, lin.blue, 1.0];
        for (k, (corners, normal)) in faces.iter().enumerate() {
            let n = (transform.rotation * *normal)
                .normalize_or(Vec3::Y)
                .to_array();
            for c in corners {
                self.positions
                    .push(transform.transform_point(*c).to_array());
                self.normals.push(n);
                self.colors.push(color);
            }
            let f = base + (k as u32) * 4;
            self.indices
                .extend_from_slice(&[f, f + 1, f + 2, f, f + 2, f + 3]);
        }
    }

    /// Append the fallback box used for a member whose model did not load.
    pub fn add_fallback_box(&mut self, transform: &Transform) {
        let e = FALLBACK_PROP_HALF_EXTENT;
        self.add_box(
            Vec3::splat(-e),
            Vec3::splat(e),
            transform,
            Vec3::new(0.50, 0.49, 0.46),
        );
    }

    /// Finish the proxy mesh (`None` when nothing was added).
    #[must_use]
    pub fn build(self) -> Option<Mesh> {
        if self.indices.is_empty() {
            return None;
        }
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
        );
        let uvs = vec![[0.0_f32, 0.0]; self.positions.len()];
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, self.colors);
        mesh.insert_indices(Indices::U32(self.indices));
        Some(mesh)
    }
}

#[cfg(test)]
mod tests {
    use etgold_models::GlbMaterial;

    use super::*;

    fn prim(
        node: Option<&str>,
        mesh: Option<&str>,
        z0: f32,
        material: Option<usize>,
    ) -> GlbPrimitive {
        GlbPrimitive {
            node_name: node.map(str::to_owned),
            mesh_name: mesh.map(str::to_owned),
            material,
            positions: vec![
                Vec3::new(-10.0, -10.0, z0),
                Vec3::new(10.0, -10.0, z0),
                Vec3::new(0.0, 10.0, z0 + 40.0),
            ],
            normals: vec![Vec3::Z; 3],
            uvs: vec![Vec2::ZERO; 3],
            colors: None,
            indices: vec![0, 1, 2],
        }
    }

    fn scene() -> GlbScene {
        GlbScene {
            primitives: vec![
                prim(Some("trunk"), None, 0.0, Some(0)),
                prim(Some("COL_trunk"), None, -500.0, Some(1)),
                prim(Some("col_canopy"), Some("canopy_hull"), 900.0, None),
                // Only node names mark collision (as in `etgold-modkit`).
                prim(Some("canopy"), Some("col_mesh_name_ignored"), 40.0, Some(1)),
            ],
            materials: vec![
                GlbMaterial {
                    base_color_factor: [0.4, 0.3, 0.2, 1.0],
                    ..GlbMaterial::default()
                },
                GlbMaterial {
                    base_color_factor: [0.1, 0.6, 0.1, 1.0],
                    ..GlbMaterial::default()
                },
            ],
            ..GlbScene::default()
        }
    }

    #[test]
    fn collision_only_nodes_are_stripped_before_bounds_and_drawing() {
        let mut s = scene();
        assert_eq!(strip_collision_only_primitives(&mut s), 2);
        let names: Vec<_> = s.primitives.iter().map(|p| p.node_name.clone()).collect();
        assert_eq!(
            names,
            vec![Some("trunk".to_owned()), Some("canopy".to_owned())]
        );
        let info = EgwPropModelInfo::from_scene(&s).expect("info");
        // Bounds come from the drawable trunk + canopy only (collision nodes at -500 / 900).
        assert_eq!(info.bounds_min.z, 0.0);
        assert_eq!(info.bounds_max.z, 80.0);
        // Equal-area trunk + canopy average their colours.
        assert!((info.average_srgb - Vec3::new(0.25, 0.45, 0.15)).length() < 1e-4);
        assert!((info.radius() - Vec3::new(10.0, 10.0, 80.0).length()).abs() < 1e-3);
    }

    #[test]
    fn impostor_quad_is_sized_and_anchored_from_model_bounds() {
        let info = EgwPropModelInfo {
            bounds_min: Vec3::new(-150.0, -100.0, -8.0),
            bounds_max: Vec3::new(250.0, 100.0, 592.0),
            average_srgb: Vec3::new(0.2, 0.4, 0.1),
        };
        let (mesh, offset) = build_prop_impostor(Some(&info));
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        // 400 wide (widest horizontal extent), 600 tall, bottom at the model base.
        assert_eq!(pos[1][0] - pos[0][0], 400.0);
        assert_eq!(pos[2][1], 600.0);
        assert_eq!(offset, et_to_bevy_pos(Vec3::new(50.0, 0.0, -8.0)));
        let mat = prop_impostor_material(Some(&info));
        assert_eq!(mat.base_color, Color::srgb(0.2, 0.4, 0.1));
        // Unknown models still get a sane default quad.
        let (fallback, _) = build_prop_impostor(None);
        assert_eq!(fallback.count_vertices(), 4);
    }

    #[test]
    fn hlod_proxy_merges_members_in_world_space_with_vertex_colours() {
        let mut s = scene();
        strip_collision_only_primitives(&mut s);
        let mut builder = HlodProxyBuilder::default();
        let far = Transform::from_translation(et_to_bevy_pos(Vec3::new(9000.0, -4000.0, 64.0)));
        assert!(builder.add_scene(&s, &far));
        builder.add_fallback_box(&Transform::from_translation(Vec3::new(100.0, 0.0, 0.0)));
        assert_eq!(builder.vertex_count(), 6 + 24);
        let mesh = builder.build().expect("proxy mesh");
        let Some(bevy::mesh::VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("positions");
        };
        assert!(
            (Vec3::from_array(pos[0]) - et_to_bevy_pos(Vec3::new(8990.0, -4010.0, 64.0))).length()
                < 1e-2
        );
        assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
        // Box faces wind outward.
        let Some(Indices::U32(idx)) = mesh.indices() else {
            panic!("indices");
        };
        let box_center = Vec3::new(100.0, 0.0, 0.0);
        for tri in idx[6..].as_chunks::<3>().0 {
            let [a, b, c] = [tri[0], tri[1], tri[2]].map(|i| Vec3::from_array(pos[i as usize]));
            let normal = (b - a).cross(c - a);
            assert!(normal.dot((a + b + c) / 3.0 - box_center) > 0.0);
        }
        assert!(HlodProxyBuilder::default().build().is_none());
    }
}
