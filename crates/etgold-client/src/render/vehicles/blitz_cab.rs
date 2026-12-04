//! Procedural Opel Blitz cab interior (inward shell liner, floorboard, firewall, dashboard,
//! split-windshield divider, bench seat, steering column/wheel, and gearshift) so a seated driver
//! is clearly visible through translucent cab windows.

use std::collections::HashMap;

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_models::EvaluatedMesh;

use super::assets::{BLITZ_CENTER_OFFSET_ET, StockSurfacePart};
use crate::render::coords::et_to_bevy_pos;
use crate::render::models::{ModelMaterial, evaluated_static_mesh_to_bevy_mesh};

/// Build an inward-facing cab interior liner from `blitzbody.md3`'s outward-only `Cab` surface so
/// looking through the transparent windshield or side windows never reveals backface-culled roof,
/// rear wall, or door shells.
pub(super) fn build_blitz_cab_liner(cab_eval: &EvaluatedMesh) -> Option<EvaluatedMesh> {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();
    let mut remap: HashMap<u32, u32> = HashMap::new();

    for tri in cab_eval.indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0], tri[1], tri[2]);
        let (Some(&p0), Some(&p1), Some(&p2)) = (
            cab_eval.positions.get(i0 as usize),
            cab_eval.positions.get(i1 as usize),
            cab_eval.positions.get(i2 as usize),
        ) else {
            continue;
        };
        let centroid_centered = (p0 + p1 + p2) * (1.0 / 3.0) + BLITZ_CENTER_OFFSET_ET;
        // Restrict to the cab enclosure (`x = 24..86`, `z >= 26`) so hood/fenders stay single-sided.
        if !(24.0..=86.0).contains(&centroid_centered.x) || centroid_centered.z < 26.0 {
            continue;
        }
        let mut out_tri = [0u32; 3];
        for (slot, &orig_idx) in [i0, i2, i1].iter().enumerate() {
            let new_idx = *remap.entry(orig_idx).or_insert_with(|| {
                let idx = positions.len() as u32;
                let pos = cab_eval.positions[orig_idx as usize];
                let out_n = cab_eval
                    .normals
                    .get(orig_idx as usize)
                    .copied()
                    .unwrap_or(glam::Vec3::Z)
                    .normalize_or_zero();
                let in_n = -out_n;
                // Inset slightly inside the outer painted metal shell to prevent Z-fighting.
                positions.push(pos + in_n * 0.35);
                normals.push(in_n);
                uvs.push(
                    cab_eval
                        .uvs
                        .get(orig_idx as usize)
                        .copied()
                        .unwrap_or(glam::Vec2::ZERO),
                );
                idx
            });
            out_tri[slot] = new_idx;
        }
        indices.extend_from_slice(&out_tri);
    }

    if indices.is_empty() {
        return None;
    }
    Some(EvaluatedMesh {
        positions,
        normals,
        uvs,
        indices,
    })
}

/// Small mesh accumulator in ET Z-up centered coordinates (automatically shifted into `blitzbody`
/// MD3 local space and converted to Bevy Y-up with verified CCW outward winding).
#[derive(Default)]
struct BlitzInteriorMeshBuilder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    indices: Vec<u32>,
}

impl BlitzInteriorMeshBuilder {
    /// Convert a centered ET Z-up point into `blitzbody.md3` local Bevy Y-up space.
    #[inline]
    fn to_md3_bevy(p_centered_et: glam::Vec3) -> Vec3 {
        et_to_bevy_pos(p_centered_et - BLITZ_CENTER_OFFSET_ET)
    }

    fn push_quad(&mut self, corners_et: [glam::Vec3; 4], normal_et: glam::Vec3) {
        let base = self.positions.len() as u32;
        let p = corners_et.map(Self::to_md3_bevy);
        let n = et_to_bevy_pos(normal_et).normalize_or_zero();
        for v in p {
            self.positions.push(v.to_array());
            self.normals.push(n.to_array());
        }
        self.uvs
            .extend_from_slice(&[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        if (p[1] - p[0]).cross(p[2] - p[0]).dot(n) >= 0.0 {
            self.indices
                .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
        } else {
            self.indices
                .extend_from_slice(&[base, base + 2, base + 1, base, base + 3, base + 2]);
        }
    }

    fn push_box(&mut self, min: glam::Vec3, max: glam::Vec3) {
        let (x0, y0, z0) = (min.x, min.y, min.z);
        let (x1, y1, z1) = (max.x, max.y, max.z);
        let v = glam::Vec3::new;
        // +X front
        self.push_quad(
            [v(x1, y0, z0), v(x1, y1, z0), v(x1, y1, z1), v(x1, y0, z1)],
            glam::Vec3::X,
        );
        // -X rear
        self.push_quad(
            [v(x0, y1, z0), v(x0, y0, z0), v(x0, y0, z1), v(x0, y1, z1)],
            glam::Vec3::NEG_X,
        );
        // +Y left
        self.push_quad(
            [v(x1, y1, z0), v(x0, y1, z0), v(x0, y1, z1), v(x1, y1, z1)],
            glam::Vec3::Y,
        );
        // -Y right
        self.push_quad(
            [v(x0, y0, z0), v(x1, y0, z0), v(x1, y0, z1), v(x0, y0, z1)],
            glam::Vec3::NEG_Y,
        );
        // +Z top
        self.push_quad(
            [v(x0, y0, z1), v(x1, y0, z1), v(x1, y1, z1), v(x0, y1, z1)],
            glam::Vec3::Z,
        );
        // -Z bottom
        self.push_quad(
            [v(x0, y1, z0), v(x1, y1, z0), v(x1, y0, z0), v(x0, y0, z0)],
            glam::Vec3::NEG_Z,
        );
    }

    /// Push a rectangular prism aligned along the segment `a -> b` with rectangular cross-section
    /// half-extents `(half_u, half_v)` perpendicular to the segment.
    fn push_beam(
        &mut self,
        a: glam::Vec3,
        b: glam::Vec3,
        half_u: f32,
        half_v: f32,
        up_hint: glam::Vec3,
    ) {
        let axis = (b - a).normalize_or_zero();
        if axis.length_squared() < 1e-6 {
            return;
        }
        let u = axis.cross(up_hint).normalize_or_zero();
        let u = if u.length_squared() < 1e-6 {
            axis.cross(glam::Vec3::X).normalize_or_zero()
        } else {
            u
        };
        let v = u.cross(axis).normalize_or_zero();
        let ring = |c: glam::Vec3| -> [glam::Vec3; 4] {
            [
                c - u * half_u - v * half_v,
                c + u * half_u - v * half_v,
                c + u * half_u + v * half_v,
                c - u * half_u + v * half_v,
            ]
        };
        let ra = ring(a);
        let rb = ring(b);
        let side_normals = [-v, u, v, -u];
        for i in 0..4 {
            let j = (i + 1) % 4;
            self.push_quad([ra[i], ra[j], rb[j], rb[i]], side_normals[i]);
        }
        self.push_quad([ra[3], ra[2], ra[1], ra[0]], -axis);
        self.push_quad([rb[0], rb[1], rb[2], rb[3]], axis);
    }

    /// Push a 3-spoke steering wheel ring centered at `center` with plane normal `normal_et`
    /// pointing toward the driver.
    fn push_steering_wheel(
        &mut self,
        center: glam::Vec3,
        normal_et: glam::Vec3,
        radius: f32,
        rim_half_thick: f32,
    ) {
        let n = normal_et.normalize_or_zero();
        let right = glam::Vec3::Z.cross(n).normalize_or_zero();
        let up = n.cross(right).normalize_or_zero();
        const SEGMENTS: usize = 12;
        let pt = |angle: f32, r: f32| -> glam::Vec3 {
            center + (right * angle.cos() + up * angle.sin()) * r
        };
        for i in 0..SEGMENTS {
            let a0 = (i as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
            let a1 = ((i + 1) as f32 / SEGMENTS as f32) * std::f32::consts::TAU;
            self.push_beam(
                pt(a0, radius),
                pt(a1, radius),
                rim_half_thick,
                rim_half_thick,
                n,
            );
        }
        // Center hub + 3 spokes (bottom, upper-left, upper-right).
        self.push_beam(
            center - n * 1.4,
            center + n * 1.4,
            2.1,
            2.1,
            up,
        );
        for deg in [270.0_f32, 30.0, 150.0] {
            let a = deg.to_radians();
            self.push_beam(
                center,
                pt(a, radius - rim_half_thick * 0.5),
                0.75,
                0.55,
                n,
            );
        }
    }

    fn finish(self) -> Option<Mesh> {
        if self.indices.is_empty() {
            return None;
        }
        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::RENDER_WORLD,
        );
        mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, self.positions);
        mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, self.normals);
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, self.uvs);
        mesh.insert_indices(Indices::U32(self.indices));
        Some(mesh)
    }
}

/// Append the Opel Blitz cab interior (inward shell liner, floorboard, firewall, dashboard,
/// split-windshield divider, bench seat, steering column/wheel, and gearshift) to `hull_parts`.
pub(super) fn append_blitz_cab_interior(
    hull_parts: &mut Vec<StockSurfacePart>,
    cab_liner_eval: Option<&EvaluatedMesh>,
    destroyed: bool,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
) {
    let steel_color = if destroyed {
        Color::srgb(0.08, 0.08, 0.08)
    } else {
        Color::srgb(0.15, 0.16, 0.15)
    };
    let seat_color = if destroyed {
        Color::srgb(0.07, 0.06, 0.06)
    } else {
        Color::srgb(0.28, 0.20, 0.14)
    };
    let wheel_color = if destroyed {
        Color::srgb(0.05, 0.05, 0.05)
    } else {
        Color::srgb(0.08, 0.08, 0.09)
    };

    let steel_mat = ModelMaterial::Standard(materials.add(StandardMaterial {
        base_color: steel_color,
        perceptual_roughness: 0.78,
        metallic: 0.22,
        ..default()
    }));
    let seat_mat = ModelMaterial::Standard(materials.add(StandardMaterial {
        base_color: seat_color,
        perceptual_roughness: 0.88,
        metallic: 0.02,
        ..default()
    }));
    let wheel_mat = ModelMaterial::Standard(materials.add(StandardMaterial {
        base_color: wheel_color,
        perceptual_roughness: 0.48,
        metallic: 0.15,
        ..default()
    }));

    if let Some(liner) = cab_liner_eval {
        let liner_mesh = evaluated_static_mesh_to_bevy_mesh(liner, false);
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(liner_mesh),
            material: steel_mat.clone(),
            track_anim: None,
            casts_shadow: false,
        });
    }

    // 1. Painted-steel interior structure: floorboard, firewall, dashboard, windshield mullion,
    //    steering column, and gearshift stalk.
    let mut steel = BlitzInteriorMeshBuilder::default();
    // Cab floorboard (sits cleanly above frame rails & wheel arches).
    steel.push_box(
        glam::Vec3::new(28.5, -39.0, 47.0),
        glam::Vec3::new(81.0, 41.5, 49.5),
    );
    // Front firewall behind dashboard.
    steel.push_box(
        glam::Vec3::new(79.5, -37.0, 49.0),
        glam::Vec3::new(82.0, 39.5, 78.5),
    );
    // Dashboard cowl & driver instrument binnacle.
    steel.push_box(
        glam::Vec3::new(71.5, -36.5, 70.5),
        glam::Vec3::new(80.5, 39.0, 78.5),
    );
    steel.push_box(
        glam::Vec3::new(69.8, 11.0, 73.0),
        glam::Vec3::new(72.0, 25.0, 78.8),
    );
    // Split-windshield center divider bar (matches `blitzbody.md3`'s +1.35 Y center, seated flush
    // into bottom sill and top header).
    steel.push_beam(
        glam::Vec3::new(82.6, 1.35, 78.8),
        glam::Vec3::new(77.0, 1.35, 99.4),
        1.0,
        0.9,
        glam::Vec3::Y,
    );
    // Steering column shaft from firewall up to the steering wheel hub (LHD: +Y).
    steel.push_beam(
        glam::Vec3::new(80.5, 18.0, 64.0),
        glam::Vec3::new(66.0, 18.0, 77.0),
        1.25,
        1.25,
        glam::Vec3::Z,
    );
    // Center gearshift stalk.
    steel.push_beam(
        glam::Vec3::new(62.5, 1.35, 49.5),
        glam::Vec3::new(57.5, 1.35, 72.0),
        0.65,
        0.65,
        glam::Vec3::Y,
    );
    if let Some(mesh) = steel.finish() {
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(mesh),
            material: steel_mat,
            track_anim: None,
            casts_shadow: false,
        });
    }

    // 2. Full-width leather/canvas cab bench seat & slightly reclined backrest.
    let mut seat = BlitzInteriorMeshBuilder::default();
    seat.push_box(
        glam::Vec3::new(31.0, -37.0, 49.5),
        glam::Vec3::new(53.5, 39.5, 61.5),
    );
    seat.push_box(
        glam::Vec3::new(29.0, -37.0, 61.0),
        glam::Vec3::new(35.5, 39.5, 72.5),
    );
    seat.push_box(
        glam::Vec3::new(28.5, -37.0, 72.0),
        glam::Vec3::new(34.0, 39.5, 83.0),
    );
    if let Some(mesh) = seat.finish() {
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(mesh),
            material: seat_mat,
            track_anim: None,
            casts_shadow: false,
        });
    }

    // 3. Three-spoke WWII steering wheel + gearshift knob.
    let mut controls = BlitzInteriorMeshBuilder::default();
    controls.push_steering_wheel(
        glam::Vec3::new(65.5, 18.0, 77.5),
        glam::Vec3::new(-0.78, 0.0, 0.62),
        8.0,
        0.9,
    );
    controls.push_box(
        glam::Vec3::new(56.2, 0.05, 71.8),
        glam::Vec3::new(58.8, 2.65, 74.4),
    );
    if let Some(mesh) = controls.finish() {
        hull_parts.push(StockSurfacePart {
            mesh: meshes.add(mesh),
            material: wheel_mat,
            track_anim: None,
            casts_shadow: false,
        });
    }
}
