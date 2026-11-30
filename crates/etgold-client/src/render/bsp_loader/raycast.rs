//! Crosshair BSP shader raycast (`raycast_bsp_shader`) and developer HUD inspector system
//! (`update_crosshair_shader_system`).

use bevy::prelude::*;
use etgold_bsp::{BspFace, BspMap, FaceType};
use etgold_physics::contents::SURF_NODRAW;
use etgold_physics::{ClipMap, MASK_ALL};

use super::{CrosshairShaderInfo, LoadedMapAssets};
use crate::render::coords::{bevy_to_et_normal, bevy_to_et_pos};
use crate::render::sky::SkyPortalCamera;

/// Slab test: whether the ray `origin + t * dir`, `t` in `(0, max_t)`, can touch the box
/// `mins..=maxs` (cheap pre-reject before per-triangle tests).
pub(super) fn ray_hits_aabb(
    origin: glam::Vec3,
    dir: glam::Vec3,
    mins: glam::Vec3,
    maxs: glam::Vec3,
    max_t: f32,
) -> bool {
    let inv = dir.recip();
    let t0 = (mins - origin) * inv;
    let t1 = (maxs - origin) * inv;
    // Axes the ray is parallel to yield `NaN` / `inf`; `min` / `max` drop the `NaN`s.
    let near = t0.min(t1).max_element().max(0.0);
    let far = t0.max(t1).min_element().min(max_t);
    // Inclusive with a small slack so grazing hits the triangle test would accept still pass.
    near <= far + 1e-3
}

/// Möller–Trumbore ray-triangle intersection returning distance `t > 0.001` if hit.
fn ray_triangle_intersect(
    origin: glam::Vec3,
    dir: glam::Vec3,
    v0: glam::Vec3,
    v1: glam::Vec3,
    v2: glam::Vec3,
) -> Option<f32> {
    const EPS: f32 = 1e-6;
    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let h = dir.cross(e2);
    let a = e1.dot(h);
    if a.abs() < EPS {
        return None;
    }
    let f = 1.0 / a;
    let s = origin - v0;
    let u = f * s.dot(h);
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = f * dir.dot(q);
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = f * e2.dot(q);
    (t > 0.001).then_some(t)
}

/// Center-ray BSP face shader lookup for the Dev Tools Shader Overlay (`devtools.show_shader_names`).
///
/// Combines [`ClipMap::box_trace`] (when loaded) with exact ray-face intersection against the
/// worldspawn BSP faces so the readout reports the exact Q3 shader name, face type, lightmap
/// index, surface/content flags, distance, and camera PVS cluster.
#[must_use]
pub fn raycast_bsp_shader(
    bsp: &BspMap,
    clipmap: Option<&ClipMap>,
    origin_et: glam::Vec3,
    forward_et: glam::Vec3,
    max_dist: f32,
) -> CrosshairShaderInfo {
    let dir = forward_et.normalize_or_zero();
    let cluster = bsp.point_cluster(origin_et);
    if dir.length_squared() < 1e-6 || max_dist <= 0.0 {
        return CrosshairShaderInfo {
            cluster,
            ..Default::default()
        };
    }

    let clip_hit = clipmap.map(|cm| {
        let end_et = origin_et + dir * max_dist;
        cm.box_trace(
            origin_et,
            end_et,
            glam::Vec3::ZERO,
            glam::Vec3::ZERO,
            0,
            MASK_ALL,
        )
    });

    let mut best_t = clip_hit
        .filter(|tr| tr.fraction < 1.0)
        .map_or(max_dist, |tr| (tr.fraction * max_dist + 4.0).min(max_dist));
    let mut best_face: Option<(usize, &BspFace)> = None;

    let face_range = bsp
        .worldspawn_model()
        .map(|m| m.face_range)
        .unwrap_or(0..bsp.faces.len());

    for face_idx in face_range {
        let Some(face) = bsp.faces.get(face_idx) else {
            continue;
        };
        if matches!(face.face_type, FaceType::Flare | FaceType::Foliage) {
            continue;
        }
        let Ok(shader_idx) = usize::try_from(face.shader_num) else {
            continue;
        };
        if let Some(sh) = bsp.shaders.get(shader_idx)
            && (sh.surface_flags & (SURF_NODRAW as i32)) != 0
        {
            continue;
        }

        match face.face_type {
            FaceType::Planar | FaceType::Mesh => {
                let (Some(verts), Some(indices)) =
                    (bsp.face_vertices(face), bsp.face_indices(face))
                else {
                    continue;
                };
                if verts.is_empty() || indices.len() < 3 {
                    continue;
                }
                // Bounding-box pre-reject for triangle soups: most worldspawn meshes
                // are nowhere near the centre ray.
                if face.face_type == FaceType::Mesh {
                    let (mins, maxs) = verts.iter().fold(
                        (
                            glam::Vec3::splat(f32::INFINITY),
                            glam::Vec3::splat(f32::NEG_INFINITY),
                        ),
                        |(lo, hi), v| (lo.min(v.position), hi.max(v.position)),
                    );
                    if !ray_hits_aabb(origin_et, dir, mins - 1.0, maxs + 1.0, best_t) {
                        continue;
                    }
                }
                // Fast O(1) ray-plane distance pre-reject for planar faces.
                if face.face_type == FaceType::Planar {
                    let n = if face.lightmap_vecs[2].length_squared() > 1e-6 {
                        face.lightmap_vecs[2]
                    } else {
                        verts[0].normal
                    };
                    let denom = n.dot(dir);
                    if denom.abs() > 1e-6 {
                        let t_plane = (verts[0].position - origin_et).dot(n) / denom;
                        if t_plane <= 0.001 || t_plane >= best_t {
                            continue;
                        }
                    }
                }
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
                    if let Some(t) = ray_triangle_intersect(
                        origin_et,
                        dir,
                        v0.position,
                        v1.position,
                        v2.position,
                    ) && t < best_t
                    {
                        best_t = t;
                        best_face = Some((face_idx, face));
                    }
                }
            }
            FaceType::Patch => {
                let Some(verts) = bsp.face_vertices(face) else {
                    continue;
                };
                if verts.is_empty() {
                    continue;
                }
                // Quick bounding-sphere reject before tessellating the patch at coarse LOD.
                let mut mins = glam::Vec3::splat(f32::INFINITY);
                let mut maxs = glam::Vec3::splat(f32::NEG_INFINITY);
                for v in verts {
                    mins = mins.min(v.position);
                    maxs = maxs.max(v.position);
                }
                let center = (mins + maxs) * 0.5;
                let radius = (maxs - center).length();
                let to_center = center - origin_et;
                let proj = to_center.dot(dir);
                if proj + radius < 0.0 || proj - radius > best_t {
                    continue;
                }
                let perp_sq = to_center.length_squared() - proj * proj;
                if perp_sq > radius * radius {
                    continue;
                }
                if let Ok(patch) = bsp.tessellate_face(face_idx, 2) {
                    for tri in patch.indices.as_chunks::<3>().0 {
                        let (Some(v0), Some(v1), Some(v2)) = (
                            patch.vertices.get(tri[0] as usize),
                            patch.vertices.get(tri[1] as usize),
                            patch.vertices.get(tri[2] as usize),
                        ) else {
                            continue;
                        };
                        if let Some(t) = ray_triangle_intersect(
                            origin_et,
                            dir,
                            v0.position,
                            v1.position,
                            v2.position,
                        ) && t < best_t
                        {
                            best_t = t;
                            best_face = Some((face_idx, face));
                        }
                    }
                }
            }
            FaceType::Flare | FaceType::Foliage => {}
        }
    }

    if let Some((_, face)) = best_face {
        let bsp_shader = usize::try_from(face.shader_num)
            .ok()
            .and_then(|idx| bsp.shaders.get(idx));
        let face_type = Some(match face.face_type {
            FaceType::Planar => "Planar",
            FaceType::Patch => "Patch",
            FaceType::Mesh => "Mesh",
            FaceType::Foliage => "Foliage",
            FaceType::Flare => "Flare",
        });
        let (surface_flags, contents) = match (clip_hit.filter(|tr| tr.fraction < 1.0), bsp_shader)
        {
            (Some(tr), _) if (tr.fraction * max_dist - best_t).abs() < 8.0 => {
                (tr.surface_flags, tr.contents)
            }
            (_, Some(sh)) => (sh.surface_flags as u32, sh.content_flags as u32),
            _ => (0, 0),
        };
        return CrosshairShaderInfo {
            shader_name: bsp_shader.map(|s| s.name.clone()),
            distance: best_t,
            surface_flags,
            contents,
            face_type,
            lightmap_num: (face.lightmap_num >= 0).then_some(face.lightmap_num),
            cluster,
        };
    }

    if let Some(tr) = clip_hit.filter(|tr| tr.fraction < 1.0) {
        return CrosshairShaderInfo {
            shader_name: Some("(clip brush)".to_owned()),
            distance: tr.fraction * max_dist,
            surface_flags: tr.surface_flags,
            contents: tr.contents,
            face_type: Some("Brush"),
            lightmap_num: None,
            cluster,
        };
    }

    CrosshairShaderInfo {
        cluster,
        ..Default::default()
    }
}

/// Updates [`CrosshairShaderInfo`] along the main camera's center ray while Dev Tools'
/// Shader Overlay (`devtools.show_shader_names`) is active.
pub fn update_crosshair_shader_system(
    devtools: Option<Res<crate::ui::DevToolsState>>,
    loaded_map: Res<LoadedMapAssets>,
    collision: Option<Res<crate::render::fog::MapCollision>>,
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut info: ResMut<CrosshairShaderInfo>,
    mut last_ray: Local<Option<(glam::Vec3, glam::Vec3, usize, usize)>>,
) {
    let enabled = devtools.as_ref().is_some_and(|d| d.show_shader_names);
    if !enabled {
        *last_ray = None;
        if info.shader_name.is_some() {
            *info = CrosshairShaderInfo::default();
        }
        return;
    }
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        *last_ray = None;
        info.set_if_neq(CrosshairShaderInfo::default());
        return;
    };
    let Some(cam_tf) = camera_query.iter().next() else {
        return;
    };
    let origin_et = bevy_to_et_pos(cam_tf.translation());
    let forward_et = bevy_to_et_normal(*cam_tf.forward());
    let clipmap = collision.as_ref().and_then(|c| c.clip.as_deref());
    // The world is static: a still camera re-reads the same face, so skip the re-trace.
    let ray = (
        origin_et,
        forward_et,
        std::ptr::from_ref(bsp) as usize,
        clipmap.map_or(0, |c| std::ptr::from_ref(c) as usize),
    );
    if *last_ray == Some(ray) {
        return;
    }
    *last_ray = Some(ray);
    info.set_if_neq(raycast_bsp_shader(
        bsp, clipmap, origin_et, forward_et, 8192.0,
    ));
}
