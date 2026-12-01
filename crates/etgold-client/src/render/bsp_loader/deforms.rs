//! CPU `deformVertexes` (`wave`/`move`/`bulge`/`normal`/`autosprite`/`autosprite2`) of world
//! batches and dynamic `.md3` model surfaces (#65).

use std::collections::{HashMap, HashSet};

use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::mesh::VertexAttributeValues;
use bevy::prelude::*;
use etgold_shader::DeformVertexes;
use etgold_shader::eval::{
    apply_vertex_deforms, apply_vertex_deforms_with_normals, autosprite_quad, autosprite2_quad,
    has_animated_deform, has_normal_deform,
};

use super::{DeformCapture, InlineBrushModel, deform_padding_parts};
use crate::render::coords::{bevy_to_et_normal, bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use crate::render::models::HasModelDeform;
use crate::render::sky::SkyPortalCamera;

/// CPU `deformVertexes` state attached to deformed world batches (#65): flags, curtains and
/// foliage (`wave`/`move`/`bulge`) and camera-facing sprites (`autosprite`/`autosprite2`).
#[derive(Component, Debug, Clone)]
pub struct Q3DeformedSurface {
    /// Shader deforms in declaration order.
    pub deforms: Vec<DeformVertexes>,
    /// Undeformed Z-up vertex positions.
    pub et_positions: Vec<glam::Vec3>,
    /// Undeformed Z-up vertex normals.
    pub et_normals: Vec<glam::Vec3>,
    /// Base texture coordinates (`bulge` uses `s`).
    pub uvs: Vec<glam::Vec2>,
    /// First vertex of each 4-vertex quad eligible for `autosprite` / `autosprite2`.
    pub quads: Vec<u32>,
}

/// Camera axes in id Tech 3 Z-up space (`left` = ET `axis[1]`, `up` = `axis[2]`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EtViewAxes {
    pub forward: glam::Vec3,
    pub left: glam::Vec3,
    pub up: glam::Vec3,
}

impl EtViewAxes {
    /// Converts a Bevy camera transform into Z-up view axes.
    #[must_use]
    pub fn from_bevy(transform: &GlobalTransform) -> Self {
        Self {
            forward: bevy_to_et_normal(*transform.forward()),
            left: bevy_to_et_normal(*transform.left()),
            up: bevy_to_et_normal(*transform.up()),
        }
    }

    /// Transforms world-space Bevy camera axes into an inline brush entity's local Z-up space
    /// so `autosprite` / `autosprite2` quads face the camera on rotated brush movers.
    #[must_use]
    pub fn from_bevy_local(camera: &GlobalTransform, entity: &GlobalTransform) -> Self {
        let inv_rot = entity.rotation().inverse();
        Self {
            forward: bevy_to_et_normal(inv_rot * *camera.forward()),
            left: bevy_to_et_normal(inv_rot * *camera.left()),
            up: bevy_to_et_normal(inv_rot * *camera.up()),
        }
    }
}

impl Q3DeformedSurface {
    pub(super) fn from_capture(deforms: Vec<DeformVertexes>, capture: DeformCapture) -> Self {
        Self {
            deforms,
            et_positions: capture.et_positions,
            et_normals: capture.et_normals,
            uvs: capture.uvs,
            quads: capture.quads,
        }
    }

    /// CPU deform state of a `.md3` / `.mdc` model surface whose shader has time-varying
    /// deforms (`wave` / `move` / `bulge` / `normal`, e.g. waving checkpoint flags), from its
    /// Z-up model-space vertices; `None` when the shader does not animate the mesh.
    /// Camera-facing autosprites are not applied to shared model meshes.
    #[must_use]
    pub fn for_model(
        deforms: &[DeformVertexes],
        positions: &[glam::Vec3],
        normals: &[glam::Vec3],
        uvs: &[glam::Vec2],
    ) -> Option<Self> {
        if !has_animated_deform(deforms) || positions.is_empty() {
            return None;
        }
        Some(Self {
            deforms: deforms.to_vec(),
            et_positions: positions.to_vec(),
            et_normals: normals.to_vec(),
            uvs: uvs.to_vec(),
            quads: Vec::new(),
        })
    }

    /// Conservative Bevy mesh-space bounds padded by the maximum deform displacement, suitable
    /// for inserting alongside [`NoAutoAabb`] on deformed model entities so Bevy skips per-frame
    /// AABB recomputation.
    #[must_use]
    pub fn conservative_aabb(&self) -> Option<Aabb> {
        let mut iter = self
            .et_positions
            .iter()
            .filter(|p| p.is_finite())
            .map(|&p| et_to_bevy_pos(p));
        let first = iter.next()?;
        let (mut min, mut max) = (first, first);
        for b in iter {
            min = min.min(b);
            max = max.max(b);
        }
        let pad = deform_padding_parts(
            &self.deforms,
            &self.et_positions,
            &self.et_normals,
            &self.quads,
        );
        Some(Aabb::from_min_max(min - pad, max + pad))
    }

    /// Evaluates all deforms at `time_sec` into caller-provided Z-up scratch buffers, avoiding
    /// per-frame allocations. Returns `true` when `normals` were written (autosprite or
    /// `deformVertexes normal`).
    pub fn evaluate_into(
        &self,
        time_sec: f32,
        view: Option<EtViewAxes>,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) -> bool {
        let time_sec = if time_sec.is_finite() { time_sec } else { 0.0 };
        positions.clear();
        positions.extend_from_slice(&self.et_positions);
        let mut wrote_normals = false;
        if has_normal_deform(&self.deforms) {
            normals.clear();
            normals.extend_from_slice(&self.et_normals);
            apply_vertex_deforms_with_normals(
                &self.deforms,
                positions,
                normals,
                &self.uvs,
                time_sec,
            );
            wrote_normals = true;
        } else {
            apply_vertex_deforms(
                &self.deforms,
                positions,
                &self.et_normals,
                &self.uvs,
                time_sec,
            );
        }

        if let Some(view) = view {
            for deform in &self.deforms {
                let sprite2 = match deform {
                    DeformVertexes::AutoSprite => false,
                    DeformVertexes::AutoSprite2 => true,
                    _ => continue,
                };
                if !wrote_normals {
                    normals.clear();
                    normals.extend_from_slice(&self.et_normals);
                    wrote_normals = true;
                }
                for &first in &self.quads {
                    let i = first as usize;
                    let Some(corners) = positions.get(i..i + 4) else {
                        continue;
                    };
                    let corners = [corners[0], corners[1], corners[2], corners[3]];
                    let stamped = if sprite2 {
                        autosprite2_quad(corners, view.forward)
                    } else {
                        autosprite_quad(corners, view.left, view.up)
                    };
                    positions[i..i + 4].copy_from_slice(&stamped);
                    if !sprite2 && let Some(n) = normals.get_mut(i..i + 4) {
                        n.fill(-view.forward);
                    }
                }
            }
        }
        wrote_normals
    }

    /// Evaluates all deforms at `time_sec`, returning Bevy Y-up positions and, when an
    /// autosprite deform re-oriented quads, Bevy Y-up normals.
    #[must_use]
    pub fn evaluate(
        &self,
        time_sec: f32,
        view: Option<EtViewAxes>,
    ) -> (Vec<[f32; 3]>, Option<Vec<[f32; 3]>>) {
        let mut positions = Vec::with_capacity(self.et_positions.len());
        let mut normals = Vec::new();
        let wrote_normals = self.evaluate_into(time_sec, view, &mut positions, &mut normals);

        let positions: Vec<[f32; 3]> = positions
            .iter()
            .map(|v| et_to_bevy_pos(*v).to_array())
            .collect();
        let normals = wrote_normals.then(|| {
            normals
                .iter()
                .map(|v| et_to_bevy_normal(*v).to_array())
                .collect()
        });
        (positions, normals)
    }
}

/// CPU deform state of one shared `.md3` / `.mdc` model mesh (#283), registered by
/// `render::models::md3_parts_q3` in [`crate::render::material::Q3MaterialAnimations::model_deforms`]
/// and evaluated by [`update_q3_deforms_system`]. Every instance of the model shares the mesh;
/// the deforms only depend on model-space vertices and time, so all instances wave alike (as in
/// ET, where they are evaluated in model space).
#[derive(Debug, Clone)]
pub struct Q3ModelDeform {
    /// Undeformed model-space source and the shader deforms.
    pub surface: Q3DeformedSurface,
    /// Bevy positions written last frame. A mismatch means another system re-posed the mesh
    /// (vertex animation / skinning); the undeformed source is then re-captured from it so the
    /// deform composes with the animation instead of freezing it.
    last_written: Vec<[f32; 3]>,
}

impl Q3ModelDeform {
    /// Wraps the deform state of a model surface.
    #[must_use]
    pub fn new(surface: Q3DeformedSurface) -> Self {
        Self {
            surface,
            last_written: Vec::new(),
        }
    }

    /// Deforms `mesh` at `time_sec` using the scratch buffers.
    pub fn apply(
        &mut self,
        mesh: &mut Mesh,
        time_sec: f32,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) {
        let count = self.surface.et_positions.len();
        if let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            && buf.len() == count
            && !self.last_written.is_empty()
            && buf.as_slice() != self.last_written.as_slice()
        {
            self.surface.et_positions.clear();
            self.surface
                .et_positions
                .extend(buf.iter().map(|&p| bevy_to_et_pos(Vec3::from_array(p))));
            if let Some(VertexAttributeValues::Float32x3(nbuf)) =
                mesh.attribute(Mesh::ATTRIBUTE_NORMAL)
                && nbuf.len() == count
            {
                self.surface.et_normals.clear();
                self.surface
                    .et_normals
                    .extend(nbuf.iter().map(|&n| bevy_to_et_normal(Vec3::from_array(n))));
            }
        }
        let wrote_normals = self
            .surface
            .evaluate_into(time_sec, None, positions, normals);
        let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        else {
            return;
        };
        if buf.len() != positions.len() {
            return;
        }
        for (dst, &src) in buf.iter_mut().zip(positions.iter()) {
            *dst = et_to_bevy_pos(src).to_array();
        }
        self.last_written.clone_from(buf);
        if wrote_normals
            && let Some(VertexAttributeValues::Float32x3(nbuf)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
            && nbuf.len() == normals.len()
        {
            for (dst, &src) in nbuf.iter_mut().zip(normals.iter()) {
                *dst = et_to_bevy_normal(src).to_array();
            }
        }
    }
}

/// Wrap period (seconds) for CPU `deformVertexes` clocks (`1 hour`, matching Bevy's
/// `elapsed_secs_wrapped` so common rational shader frequencies wrap seamlessly while preserving
/// sub-millisecond `f32` precision on long matches, #376).
const DEFORM_CLOCK_WRAP_SECS: f64 = 3600.0;

/// Converts an `f64` elapsed render clock into a finite, precision-preserving `f32` clock for
/// CPU `deformVertexes` evaluation (`#376`).
#[inline]
#[must_use]
pub fn deform_clock_secs(elapsed_sec: f64) -> f32 {
    if !elapsed_sec.is_finite() || elapsed_sec < 0.0 {
        return 0.0;
    }
    elapsed_sec.rem_euclid(DEFORM_CLOCK_WRAP_SECS) as f32
}

/// Reusable scratch buffers and dirty-check state for [`update_q3_deforms_system`].
#[derive(Default)]
pub struct Q3DeformScratch {
    et_positions: Vec<glam::Vec3>,
    et_normals: Vec<glam::Vec3>,
    last_autosprite_views: HashMap<Entity, Option<EtViewAxes>>,
}

/// Per-frame system re-evaluating CPU `deformVertexes` on visible deformed world and inline brush
/// submodel batches using reusable scratch buffers.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_q3_deforms_system(
    mut commands: Commands,
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    camera_query: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    surfaces: Query<(
        Entity,
        &Q3DeformedSurface,
        &Mesh3d,
        Option<&GlobalTransform>,
        Option<&InlineBrushModel>,
        Option<&ViewVisibility>,
        Option<&InheritedVisibility>,
    )>,
    model_meshes: Query<
        (
            &Mesh3d,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
        ),
        (With<HasModelDeform>, Without<Q3DeformedSurface>),
    >,
    added_model_meshes: Query<
        (
            Entity,
            &Mesh3d,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
            Option<&NoAutoAabb>,
        ),
        (
            Added<Mesh3d>,
            Without<Q3DeformedSurface>,
            Without<HasModelDeform>,
        ),
    >,
    mut meshes: ResMut<Assets<Mesh>>,
    mut scratch: Local<Q3DeformScratch>,
    mut visible_model_meshes: Local<HashSet<AssetId<Mesh>>>,
    model_deforms: Option<ResMut<crate::render::material::Q3MaterialAnimations>>,
) {
    let time_sec = deform_clock_secs(crate::render::PresentationClock::resolve_elapsed_secs_f64(
        clock.as_deref(),
        &time,
    ));
    if let Some(mut registry) = model_deforms
        && !registry.model_deforms.is_empty()
    {
        visible_model_meshes.clear();
        for (entity, mesh3d, view_vis, inh_vis, no_auto_aabb) in &added_model_meshes {
            let mesh_id = mesh3d.0.id();
            if let Some(deform) = registry.model_deforms.get(&mesh_id) {
                let mut ec = commands.entity(entity);
                ec.insert(HasModelDeform);
                if no_auto_aabb.is_none()
                    && let Some(aabb) = deform.surface.conservative_aabb()
                {
                    ec.insert((aabb, NoAutoAabb));
                }
                let visible = inh_vis.is_none_or(|v| v.get()) && view_vis.is_none_or(|v| v.get());
                if visible {
                    visible_model_meshes.insert(mesh_id);
                }
            }
        }
        for (mesh3d, view_vis, inh_vis) in &model_meshes {
            let mesh_id = mesh3d.0.id();
            let visible = inh_vis.is_none_or(|v| v.get()) && view_vis.is_none_or(|v| v.get());
            if visible && registry.model_deforms.contains_key(&mesh_id) {
                visible_model_meshes.insert(mesh_id);
            }
        }
        let Q3DeformScratch {
            et_positions,
            et_normals,
            ..
        } = &mut *scratch;
        // Check immutably whether any entry needs pruning so steady frames do not mark
        // `ResMut<Q3MaterialAnimations>` changed via `retain` (#373).
        let needs_prune = registry
            .model_deforms
            .keys()
            .any(|id| !meshes.contains(*id));
        if needs_prune {
            // Meshes dropped with their model are pruned here; off-screen/PVS-culled meshes skip
            // CPU deform evaluation and GPU vertex buffer re-upload.
            registry.model_deforms.retain(|id, deform| {
                if !meshes.contains(*id) {
                    return false;
                }
                if visible_model_meshes.contains(id)
                    && let Some(mut mesh) = meshes.get_mut(*id)
                {
                    deform.apply(&mut mesh, time_sec, et_positions, et_normals);
                }
                true
            });
        } else if !visible_model_meshes.is_empty() {
            let reg = registry.bypass_change_detection();
            for id in visible_model_meshes.iter() {
                if let Some(deform) = reg.model_deforms.get_mut(id)
                    && let Some(mut mesh) = meshes.get_mut(*id)
                {
                    deform.apply(&mut mesh, time_sec, et_positions, et_normals);
                }
            }
        }
    }
    if surfaces.is_empty() {
        scratch.last_autosprite_views.clear();
        return;
    }
    let scratch = &mut *scratch;
    let cam_tf = camera_query.iter().next();
    let world_view = cam_tf.map(EtViewAxes::from_bevy);

    if scratch.last_autosprite_views.len() > surfaces.iter().len().saturating_mul(2) {
        scratch
            .last_autosprite_views
            .retain(|e, _| surfaces.contains(*e));
    }

    for (entity, surface, mesh3d, entity_tf, inline, view_vis, inh_vis) in &surfaces {
        if inh_vis.is_some_and(|v| !v.get()) || view_vis.is_some_and(|v| !v.get()) {
            continue;
        }
        let view = match (cam_tf, entity_tf, inline) {
            (Some(cam), Some(ent), Some(_)) => Some(EtViewAxes::from_bevy_local(cam, ent)),
            _ => world_view,
        };
        // Autosprite-only batches depend purely on camera/entity orientation: skip rebuild &
        // GPU re-upload whenever the view axes did not change.
        if !has_animated_deform(&surface.deforms) {
            if scratch.last_autosprite_views.get(&entity) == Some(&view) {
                continue;
            }
            scratch.last_autosprite_views.insert(entity, view);
        }

        let wrote_normals = surface.evaluate_into(
            time_sec,
            view,
            &mut scratch.et_positions,
            &mut scratch.et_normals,
        );
        let Some(mut mesh) = meshes.get_mut(&mesh3d.0) else {
            continue;
        };
        let count = scratch.et_positions.len();
        if mesh.count_vertices() != count {
            continue;
        }
        if let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
            && buf.len() == count
        {
            for (dst, &src) in buf.iter_mut().zip(&scratch.et_positions) {
                *dst = et_to_bevy_pos(src).to_array();
            }
        } else {
            let positions: Vec<[f32; 3]> = scratch
                .et_positions
                .iter()
                .map(|&v| et_to_bevy_pos(v).to_array())
                .collect();
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
        }
        if wrote_normals {
            if let Some(VertexAttributeValues::Float32x3(buf)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
                && buf.len() == scratch.et_normals.len()
            {
                for (dst, &src) in buf.iter_mut().zip(&scratch.et_normals) {
                    *dst = et_to_bevy_normal(src).to_array();
                }
            } else {
                let normals: Vec<[f32; 3]> = scratch
                    .et_normals
                    .iter()
                    .map(|&v| et_to_bevy_normal(v).to_array())
                    .collect();
                mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
            }
        }
    }
}
