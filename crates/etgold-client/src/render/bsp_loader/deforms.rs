//! CPU `deformVertexes` (`wave`/`move`/`bulge`/`normal`/`autosprite`/`autosprite2`) of world
//! batches and dynamic `.md3` model surfaces (#65).

use std::collections::HashMap;

use bevy::camera::primitives::Aabb;
use bevy::camera::visibility::NoAutoAabb;
use bevy::mesh::VertexAttributeValues;
use bevy::prelude::*;
use etgold_shader::eval::{
    apply_vertex_deforms, apply_vertex_deforms_with_normals, autosprite_quad, autosprite2_quad,
    has_animated_deform, has_autosprite, has_normal_deform,
};
use etgold_shader::{DeformVertexes, WaveForm, WaveFunc};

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

/// Per-axis Euclidean tolerance for comparing [`EtViewAxes`] on autosprite batches (#95).
/// `1e-3` (~0.057°) is visually imperceptible on billboarded quads while suppressing per-frame
/// mesh rebuilds from micro mouse jitter or floating-point drift.
pub const AUTOSPRITE_VIEW_AXIS_EPSILON: f32 = 1e-3;

/// Quantized evaluation cadence (Hz) for near deformed meshes (`<= 1024` Quake units).
const DEFORM_NEAR_HZ: f32 = 60.0;

/// Quantized evaluation cadence (Hz) for distant deformed meshes (`1024..=4096` Quake units).
const DEFORM_FAR_HZ: f32 = 30.0;

/// Squared distance threshold beyond which CPU deform cadence drops from 60 Hz to 30 Hz.
const DEFORM_FAR_DISTANCE_SQ: f32 = 1024.0 * 1024.0;

/// Squared distance threshold beyond which animated CPU deform uploads are paused.
const DEFORM_MAX_DISTANCE_SQ: f32 = 4096.0 * 4096.0;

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

    /// Returns `true` when all three view axes agree within `epsilon` (per-axis Euclidean
    /// distance), suppressing redundant autosprite mesh rebuilds on sub-pixel camera jitter (#95).
    #[inline]
    #[must_use]
    pub fn approx_eq(self, other: Self, epsilon: f32) -> bool {
        let eps_sq = epsilon * epsilon;
        self.forward.distance_squared(other.forward) <= eps_sq
            && self.left.distance_squared(other.left) <= eps_sq
            && self.up.distance_squared(other.up) <= eps_sq
    }
}

#[inline]
fn opt_view_axes_approx_eq(a: Option<EtViewAxes>, b: Option<EtViewAxes>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.approx_eq(b, AUTOSPRITE_VIEW_AXIS_EPSILON),
        (None, None) => true,
        _ => false,
    }
}

/// Compact dirty key identifying a quantized evaluation step and shader deform parameter set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeformDirtyKey {
    time_bucket: u64,
    deform_signature: u64,
}

#[inline]
fn fnv1a_u32(mut hash: u64, value: u32) -> u64 {
    hash ^= u64::from(value);
    hash.wrapping_mul(0x0000_0100_0000_01B3)
}

#[inline]
fn fnv1a_wave(mut hash: u64, wave: WaveForm) -> u64 {
    let func_code = match wave.func {
        WaveFunc::Sin => 1,
        WaveFunc::Triangle => 2,
        WaveFunc::Square => 3,
        WaveFunc::Sawtooth => 4,
        WaveFunc::InverseSawtooth => 5,
        WaveFunc::Noise => 6,
    };
    hash = fnv1a_u32(hash, func_code);
    hash = fnv1a_u32(hash, wave.base.to_bits());
    hash = fnv1a_u32(hash, wave.amplitude.to_bits());
    hash = fnv1a_u32(hash, wave.phase.to_bits());
    fnv1a_u32(hash, wave.freq.to_bits())
}

/// Computes a compact 64-bit signature of `deforms` so parameter changes invalidate cached writes.
fn deform_signature(deforms: &[DeformVertexes]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    hash = fnv1a_u32(hash, deforms.len() as u32);
    for deform in deforms {
        match *deform {
            DeformVertexes::Wave { div, wave } => {
                hash = fnv1a_u32(hash, 1);
                hash = fnv1a_u32(hash, div.to_bits());
                hash = fnv1a_wave(hash, wave);
            }
            DeformVertexes::AutoSprite => {
                hash = fnv1a_u32(hash, 2);
            }
            DeformVertexes::AutoSprite2 => {
                hash = fnv1a_u32(hash, 3);
            }
            DeformVertexes::Bulge {
                width,
                height,
                speed,
            } => {
                hash = fnv1a_u32(hash, 4);
                hash = fnv1a_u32(hash, width.to_bits());
                hash = fnv1a_u32(hash, height.to_bits());
                hash = fnv1a_u32(hash, speed.to_bits());
            }
            DeformVertexes::Move { offset, wave } => {
                hash = fnv1a_u32(hash, 5);
                hash = fnv1a_u32(hash, offset.x.to_bits());
                hash = fnv1a_u32(hash, offset.y.to_bits());
                hash = fnv1a_u32(hash, offset.z.to_bits());
                hash = fnv1a_wave(hash, wave);
            }
            DeformVertexes::Normal {
                amplitude,
                frequency,
            } => {
                hash = fnv1a_u32(hash, 6);
                hash = fnv1a_u32(hash, amplitude.to_bits());
                hash = fnv1a_u32(hash, frequency.to_bits());
            }
            DeformVertexes::ProjectionShadow => {
                hash = fnv1a_u32(hash, 7);
            }
            DeformVertexes::Text(idx) => {
                hash = fnv1a_u32(hash, 8);
                hash = fnv1a_u32(hash, u32::from(idx));
            }
        }
    }
    hash
}

/// Returns `true` if any deform in `deforms` actually varies with time (`amplitude != 0` and
/// `freq != 0`). Constant-offset deforms (e.g. `amplitude == 0` or `freq == 0`) evaluate once and
/// never trigger steady-state mesh re-uploads.
#[inline]
fn deform_is_time_varying(deforms: &[DeformVertexes]) -> bool {
    deforms.iter().any(|d| match *d {
        DeformVertexes::Wave { wave, .. } | DeformVertexes::Move { wave, .. } => {
            wave.amplitude.abs() > 0.0 && wave.freq.abs() > 0.0
        }
        DeformVertexes::Bulge { height, speed, .. } => height.abs() > 0.0 && speed.abs() > 0.0,
        DeformVertexes::Normal {
            amplitude,
            frequency,
        } => amplitude.abs() > 0.0 && frequency.abs() > 0.0,
        DeformVertexes::AutoSprite
        | DeformVertexes::AutoSprite2
        | DeformVertexes::ProjectionShadow
        | DeformVertexes::Text(_) => false,
    })
}

/// Quantizes `time_sec` into a monotonic integer bucket at `cadence_hz` (always `0` for
/// time-invariant deforms).
#[inline]
fn quantized_time_bucket(time_sec: f32, cadence_hz: f32, time_varying: bool) -> u64 {
    if !time_varying || !time_sec.is_finite() || cadence_hz <= 0.0 {
        return 0;
    }
    (time_sec.max(0.0) * cadence_hz).floor() as u64
}

/// Computes a compact 64-bit FNV-1a digest of a `Float32x3` vertex position buffer without
/// allocating or cloning the slice (#95).
#[inline]
fn position_slice_digest(buf: &[[f32; 3]]) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    hash = fnv1a_u32(hash, buf.len() as u32);
    for p in buf {
        hash = fnv1a_u32(hash, p[0].to_bits());
        hash = fnv1a_u32(hash, p[1].to_bits());
        hash = fnv1a_u32(hash, p[2].to_bits());
    }
    hash
}

/// Selects the CPU deform evaluation cadence (Hz) for squared camera distance `dist_sq`, or
/// `None` when the batch is beyond [`DEFORM_MAX_DISTANCE_SQ`].
#[inline]
fn deform_cadence_for_dist_sq(dist_sq: f32) -> Option<f32> {
    if !dist_sq.is_finite() || dist_sq <= DEFORM_FAR_DISTANCE_SQ {
        Some(DEFORM_NEAR_HZ)
    } else if dist_sq <= DEFORM_MAX_DISTANCE_SQ {
        Some(DEFORM_FAR_HZ)
    } else {
        None
    }
}

/// Squared distance from `cam_pos` to an entity's local `Aabb` (or world origin when no `Aabb` is
/// attached), avoiding an affine inverse on identity-transformed world batches.
#[inline]
fn entity_distance_sq_to_camera(
    cam_pos: Vec3,
    entity_tf: Option<&GlobalTransform>,
    aabb: Option<&Aabb>,
) -> f32 {
    if let Some(aabb) = aabb {
        let local_cam = match entity_tf {
            Some(tf) if *tf != GlobalTransform::IDENTITY => {
                tf.affine().inverse().transform_point3(cam_pos)
            }
            _ => cam_pos,
        };
        let lo = Vec3::from(aabb.min());
        let hi = Vec3::from(aabb.max());
        (local_cam.clamp(lo, hi) - local_cam).length_squared()
    } else if let Some(tf) = entity_tf {
        cam_pos.distance_squared(tf.translation())
    } else {
        0.0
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
    /// Quantized `(time_bucket, deform_signature)` of the last mesh write (#95).
    last_dirty_key: Option<DeformDirtyKey>,
    /// Compact 64-bit FNV-1a digest of the Bevy `Float32x3` positions written last time. A
    /// mismatch against the mesh's current position slice means another system re-posed the mesh
    /// (vertex animation / skinning); the undeformed source is then re-captured so the deform
    /// composes with the animation without storing or cloning a full `Vec<[f32; 3]>` copy (#95).
    last_written_digest: Option<u64>,
}

impl Q3ModelDeform {
    /// Wraps the deform state of a model surface.
    #[must_use]
    pub fn new(surface: Q3DeformedSurface) -> Self {
        Self {
            surface,
            last_dirty_key: None,
            last_written_digest: None,
        }
    }

    #[inline]
    fn dirty_key(&self, time_sec: f32, cadence_hz: f32) -> DeformDirtyKey {
        let time_varying = deform_is_time_varying(&self.surface.deforms);
        DeformDirtyKey {
            time_bucket: quantized_time_bucket(time_sec, cadence_hz, time_varying),
            deform_signature: deform_signature(&self.surface.deforms),
        }
    }

    /// Returns `true` if `mesh` requires a CPU deform write at `time_sec` / `cadence_hz` (either
    /// the quantized dirty key changed or another system externally re-posed the mesh). Evaluated
    /// read-only so [`update_q3_deforms_system`] skips `Assets<Mesh>::get_mut` on clean frames.
    #[must_use]
    pub fn needs_update(&self, mesh: &Mesh, time_sec: f32, cadence_hz: f32) -> bool {
        let count = self.surface.et_positions.len();
        let Some(VertexAttributeValues::Float32x3(buf)) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            return false;
        };
        if buf.len() != count {
            return false;
        }
        let key = self.dirty_key(time_sec, cadence_hz);
        if self.last_dirty_key != Some(key) {
            return true;
        }
        let Some(expected) = self.last_written_digest else {
            return true;
        };
        position_slice_digest(buf) != expected
    }

    /// Deforms `mesh` in-place at `time_sec` / `cadence_hz` using reusable scratch buffers,
    /// returning `true` if vertex buffers were written and `false` if skipped as clean (#95).
    pub fn apply_if_dirty(
        &mut self,
        mesh: &mut Mesh,
        time_sec: f32,
        cadence_hz: f32,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) -> bool {
        let count = self.surface.et_positions.len();
        let current_digest = match mesh.attribute(Mesh::ATTRIBUTE_POSITION) {
            Some(VertexAttributeValues::Float32x3(buf)) if buf.len() == count => {
                position_slice_digest(buf)
            }
            _ => return false,
        };
        let key = self.dirty_key(time_sec, cadence_hz);
        let reposed = self
            .last_written_digest
            .is_some_and(|expected| current_digest != expected);
        if !reposed && self.last_dirty_key == Some(key) && self.last_written_digest.is_some() {
            return false;
        }
        if reposed
            && let Some(VertexAttributeValues::Float32x3(buf)) =
                mesh.attribute(Mesh::ATTRIBUTE_POSITION)
            && buf.len() == count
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
            return false;
        };
        if buf.len() != positions.len() {
            return false;
        }
        let mut digest = fnv1a_u32(0xCBF2_9CE4_8422_2325_u64, buf.len() as u32);
        for (dst, &src) in buf.iter_mut().zip(positions.iter()) {
            let p = et_to_bevy_pos(src).to_array();
            *dst = p;
            digest = fnv1a_u32(digest, p[0].to_bits());
            digest = fnv1a_u32(digest, p[1].to_bits());
            digest = fnv1a_u32(digest, p[2].to_bits());
        }
        self.last_written_digest = Some(digest);
        self.last_dirty_key = Some(key);
        if wrote_normals
            && let Some(VertexAttributeValues::Float32x3(nbuf)) =
                mesh.attribute_mut(Mesh::ATTRIBUTE_NORMAL)
            && nbuf.len() == normals.len()
        {
            for (dst, &src) in nbuf.iter_mut().zip(normals.iter()) {
                *dst = et_to_bevy_normal(src).to_array();
            }
        }
        true
    }

    /// Deforms `mesh` at `time_sec` using the scratch buffers (at default near cadence).
    pub fn apply(
        &mut self,
        mesh: &mut Mesh,
        time_sec: f32,
        positions: &mut Vec<glam::Vec3>,
        normals: &mut Vec<glam::Vec3>,
    ) {
        self.apply_if_dirty(mesh, time_sec, DEFORM_NEAR_HZ, positions, normals);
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

/// Last committed dirty key and autosprite view axes for a [`Q3DeformedSurface`] entity.
#[derive(Debug, Clone, Copy)]
struct SurfaceDeformCacheEntry {
    dirty_key: DeformDirtyKey,
    view: Option<EtViewAxes>,
}

/// Reusable scratch buffers and dirty-check state for [`update_q3_deforms_system`].
#[derive(Default)]
pub struct Q3DeformScratch {
    et_positions: Vec<glam::Vec3>,
    et_normals: Vec<glam::Vec3>,
    surface_cache: HashMap<Entity, SurfaceDeformCacheEntry>,
}

/// Per-frame system re-evaluating CPU `deformVertexes` on visible, in-range deformed world and
/// inline brush submodel batches using reusable scratch buffers and dirty-key / epsilon gating.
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
        Option<&Visibility>,
        Option<&ViewVisibility>,
        Option<&InheritedVisibility>,
        Option<&Aabb>,
    )>,
    model_meshes: Query<
        (
            &Mesh3d,
            Option<&GlobalTransform>,
            Option<&Visibility>,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
            Option<&Aabb>,
        ),
        (With<HasModelDeform>, Without<Q3DeformedSurface>),
    >,
    added_model_meshes: Query<
        (
            Entity,
            &Mesh3d,
            Option<&GlobalTransform>,
            Option<&Visibility>,
            Option<&ViewVisibility>,
            Option<&InheritedVisibility>,
            Option<&NoAutoAabb>,
            Option<&Aabb>,
        ),
        (
            Added<Mesh3d>,
            Without<Q3DeformedSurface>,
            Without<HasModelDeform>,
        ),
    >,
    mut meshes: ResMut<Assets<Mesh>>,
    mut scratch: Local<Q3DeformScratch>,
    mut visible_model_meshes: Local<HashMap<AssetId<Mesh>, f32>>,
    model_deforms: Option<ResMut<crate::render::material::Q3MaterialAnimations>>,
) {
    let time_sec = deform_clock_secs(crate::render::PresentationClock::resolve_elapsed_secs_f64(
        clock.as_deref(),
        &time,
    ));
    let cam_tf = camera_query.iter().next();
    let cam_pos = cam_tf.map(GlobalTransform::translation);

    if let Some(mut registry) = model_deforms
        && !registry.model_deforms.is_empty()
    {
        visible_model_meshes.clear();
        for (entity, mesh3d, tf, vis, view_vis, inh_vis, no_auto_aabb, aabb) in &added_model_meshes
        {
            let mesh_id = mesh3d.0.id();
            if let Some(deform) = registry.model_deforms.get(&mesh_id) {
                let mut ec = commands.entity(entity);
                ec.insert(HasModelDeform);
                if no_auto_aabb.is_none()
                    && let Some(bounds) = deform.surface.conservative_aabb()
                {
                    ec.insert((bounds, NoAutoAabb));
                }
                let visible = !matches!(vis, Some(Visibility::Hidden))
                    && inh_vis.is_none_or(|v| v.get())
                    && view_vis.is_none_or(|v| v.get());
                if visible {
                    let dist_sq =
                        cam_pos.map_or(0.0, |eye| entity_distance_sq_to_camera(eye, tf, aabb));
                    visible_model_meshes
                        .entry(mesh_id)
                        .and_modify(|d| *d = d.min(dist_sq))
                        .or_insert(dist_sq);
                }
            }
        }
        for (mesh3d, tf, vis, view_vis, inh_vis, aabb) in &model_meshes {
            let mesh_id = mesh3d.0.id();
            let visible = !matches!(vis, Some(Visibility::Hidden))
                && inh_vis.is_none_or(|v| v.get())
                && view_vis.is_none_or(|v| v.get());
            if visible && registry.model_deforms.contains_key(&mesh_id) {
                let dist_sq =
                    cam_pos.map_or(0.0, |eye| entity_distance_sq_to_camera(eye, tf, aabb));
                visible_model_meshes
                    .entry(mesh_id)
                    .and_modify(|d| *d = d.min(dist_sq))
                    .or_insert(dist_sq);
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
            // Meshes dropped with their model are pruned here; off-screen/PVS-culled or clean
            // meshes skip CPU deform evaluation and GPU vertex buffer re-upload.
            registry.model_deforms.retain(|id, deform| {
                if !meshes.contains(*id) {
                    return false;
                }
                if let Some(&dist_sq) = visible_model_meshes.get(id)
                    && let Some(cadence_hz) = deform_cadence_for_dist_sq(dist_sq)
                    && meshes
                        .get(*id)
                        .is_some_and(|mesh| deform.needs_update(mesh, time_sec, cadence_hz))
                    && let Some(mut mesh) = meshes.get_mut(*id)
                {
                    deform.apply_if_dirty(
                        &mut mesh,
                        time_sec,
                        cadence_hz,
                        et_positions,
                        et_normals,
                    );
                }
                true
            });
        } else if !visible_model_meshes.is_empty() {
            let reg = registry.bypass_change_detection();
            for (&id, &dist_sq) in visible_model_meshes.iter() {
                if let Some(cadence_hz) = deform_cadence_for_dist_sq(dist_sq)
                    && let Some(deform) = reg.model_deforms.get_mut(&id)
                    && meshes
                        .get(id)
                        .is_some_and(|mesh| deform.needs_update(mesh, time_sec, cadence_hz))
                    && let Some(mut mesh) = meshes.get_mut(id)
                {
                    deform.apply_if_dirty(
                        &mut mesh,
                        time_sec,
                        cadence_hz,
                        et_positions,
                        et_normals,
                    );
                }
            }
        }
    }
    if surfaces.is_empty() {
        scratch.surface_cache.clear();
        return;
    }
    let scratch = &mut *scratch;
    let world_view = cam_tf.map(EtViewAxes::from_bevy);

    if scratch.surface_cache.len() > surfaces.iter().len().saturating_mul(2) {
        scratch.surface_cache.retain(|e, _| surfaces.contains(*e));
    }

    for (entity, surface, mesh3d, entity_tf, inline, vis, view_vis, inh_vis, aabb) in &surfaces {
        if matches!(vis, Some(Visibility::Hidden))
            || inh_vis.is_some_and(|v| !v.get())
            || view_vis.is_some_and(|v| !v.get())
        {
            continue;
        }
        let dist_sq = cam_pos.map_or(0.0, |eye| {
            entity_distance_sq_to_camera(eye, entity_tf, aabb)
        });
        let Some(cadence_hz) = deform_cadence_for_dist_sq(dist_sq) else {
            continue;
        };
        let animated = has_animated_deform(&surface.deforms);
        let autosprite = has_autosprite(&surface.deforms);
        let view = if autosprite {
            match (cam_tf, entity_tf, inline) {
                (Some(cam), Some(ent), Some(_)) => Some(EtViewAxes::from_bevy_local(cam, ent)),
                _ => world_view,
            }
        } else {
            None
        };
        let time_varying = animated && deform_is_time_varying(&surface.deforms);
        let dirty_key = DeformDirtyKey {
            time_bucket: quantized_time_bucket(time_sec, cadence_hz, time_varying),
            deform_signature: deform_signature(&surface.deforms),
        };
        if let Some(prev) = scratch.surface_cache.get(&entity) {
            let key_clean = prev.dirty_key == dirty_key;
            let view_clean = !autosprite || opt_view_axes_approx_eq(prev.view, view);
            if key_clean && view_clean {
                continue;
            }
        }

        // Validate mesh vertex count read-only before mutably borrowing `Assets<Mesh>` so a
        // missing or mismatched mesh never emits a spurious `AssetEvent::Modified`.
        let expected_count = surface.et_positions.len();
        let mesh_valid = meshes
            .get(&mesh3d.0)
            .is_some_and(|mesh| mesh.count_vertices() == expected_count);
        if !mesh_valid {
            continue;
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
        scratch
            .surface_cache
            .insert(entity, SurfaceDeformCacheEntry { dirty_key, view });
    }
}

#[cfg(test)]
mod tests {
    use bevy::asset::RenderAssetUsages;
    use bevy::mesh::PrimitiveTopology;

    use super::*;

    fn make_autosprite_quad() -> (Q3DeformedSurface, Mesh) {
        let quad = vec![
            glam::Vec3::new(0.0, -16.0, 16.0),
            glam::Vec3::new(0.0, 16.0, 16.0),
            glam::Vec3::new(0.0, 16.0, -16.0),
            glam::Vec3::new(0.0, -16.0, -16.0),
        ];
        let bevy_pos: Vec<[f32; 3]> = quad.iter().map(|&p| et_to_bevy_pos(p).to_array()).collect();
        let mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, bevy_pos)
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[1.0_f32, 0.0, 0.0]; 4]);
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::AutoSprite],
            et_positions: quad,
            et_normals: vec![glam::Vec3::X; 4],
            uvs: vec![
                glam::Vec2::new(0.0, 0.0),
                glam::Vec2::new(1.0, 0.0),
                glam::Vec2::new(1.0, 1.0),
                glam::Vec2::new(0.0, 1.0),
            ],
            quads: vec![0],
        };
        (surface, mesh)
    }

    #[test]
    fn autosprite_view_epsilon_suppresses_sub_epsilon_jitter_and_rebuilds_on_real_turn() {
        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Assets<Mesh>>()
            .add_systems(Update, update_q3_deforms_system);

        let (surface, mesh) = make_autosprite_quad();
        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        app.world_mut()
            .spawn((surface, Mesh3d(handle.clone()), ViewVisibility::VISIBLE));
        let cam = app
            .world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY))
            .id();

        // First update writes the initial camera-facing stamp.
        app.update();
        let ticks_initial = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;

        // Sub-epsilon yaw jitter (0.0002 rad < AUTOSPRITE_VIEW_AXIS_EPSILON = 1e-3) must NOT
        // mutate `Assets<Mesh>` or trigger a GPU vertex re-upload.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from(Transform::from_rotation(
                Quat::from_rotation_y(0.0002),
            )));
        app.update();
        let ticks_after_jitter = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        assert_eq!(
            ticks_initial, ticks_after_jitter,
            "sub-epsilon camera jitter must not rebuild autosprite mesh"
        );

        // Genuine camera turn (0.25 rad >> epsilon) must rebuild and mutate `Assets<Mesh>`.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from(Transform::from_rotation(
                Quat::from_rotation_y(0.25),
            )));
        app.update();
        let ticks_after_turn = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        assert_ne!(
            ticks_after_jitter, ticks_after_turn,
            "real camera turn must rebuild autosprite mesh"
        );
    }

    #[test]
    fn model_deform_skips_redundant_writes_within_same_time_bucket_and_tracks_reposing() {
        let deforms = [DeformVertexes::Wave {
            div: 100.0,
            wave: WaveForm {
                func: WaveFunc::Sin,
                base: 0.0,
                amplitude: 4.0,
                phase: 0.0,
                freq: 1.0,
            },
        }];
        let rest = [
            glam::Vec3::new(0.0, 0.0, 0.0),
            glam::Vec3::new(32.0, 0.0, 0.0),
        ];
        let surface = Q3DeformedSurface::for_model(
            &deforms,
            &rest,
            &[glam::Vec3::Z; 2],
            &[glam::Vec2::ZERO; 2],
        )
        .expect("wave deform animates");

        let mut mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(
            Mesh::ATTRIBUTE_POSITION,
            rest.iter()
                .map(|&p| et_to_bevy_pos(p).to_array())
                .collect::<Vec<_>>(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0_f32, 1.0, 0.0]; 2]);

        let mut model_deform = Q3ModelDeform::new(surface);
        let mut pos_scratch = Vec::new();
        let mut nrm_scratch = Vec::new();

        // First write at t = 0.100 s populates the mesh and dirty key.
        assert!(model_deform.needs_update(&mesh, 0.100, DEFORM_NEAR_HZ));
        assert!(model_deform.apply_if_dirty(
            &mut mesh,
            0.100,
            DEFORM_NEAR_HZ,
            &mut pos_scratch,
            &mut nrm_scratch,
        ));

        // Sub-bucket step (+2 ms, still inside 60 Hz bucket 6) skips without rewriting.
        assert!(!model_deform.needs_update(&mesh, 0.102, DEFORM_NEAR_HZ));
        assert!(!model_deform.apply_if_dirty(
            &mut mesh,
            0.102,
            DEFORM_NEAR_HZ,
            &mut pos_scratch,
            &mut nrm_scratch,
        ));

        // Advancing into the next quantized bucket (+20 ms -> bucket 7) re-evaluates in-place.
        assert!(model_deform.needs_update(&mesh, 0.120, DEFORM_NEAR_HZ));
        assert!(model_deform.apply_if_dirty(
            &mut mesh,
            0.120,
            DEFORM_NEAR_HZ,
            &mut pos_scratch,
            &mut nrm_scratch,
        ));

        // External re-posing within the exact same time bucket is detected via position digest.
        if let Some(VertexAttributeValues::Float32x3(buf)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        {
            buf[0] = [10.0, 20.0, 30.0];
        }
        assert!(model_deform.needs_update(&mesh, 0.120, DEFORM_NEAR_HZ));
        assert!(model_deform.apply_if_dirty(
            &mut mesh,
            0.120,
            DEFORM_NEAR_HZ,
            &mut pos_scratch,
            &mut nrm_scratch,
        ));
    }

    #[test]
    fn world_deform_gates_by_distance_cadence_and_visibility_without_mutating_mesh() {
        assert_eq!(deform_cadence_for_dist_sq(0.0), Some(DEFORM_NEAR_HZ));
        assert_eq!(
            deform_cadence_for_dist_sq(2000.0 * 2000.0),
            Some(DEFORM_FAR_HZ)
        );
        assert_eq!(deform_cadence_for_dist_sq(5000.0 * 5000.0), None);

        let mut app = App::new();
        app.init_resource::<Time>()
            .init_resource::<Assets<Mesh>>()
            .add_systems(Update, update_q3_deforms_system);

        let mesh = Mesh::new(
            PrimitiveTopology::TriangleList,
            RenderAssetUsages::default(),
        )
        .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.0_f32, 0.0, 0.0]]);
        let handle = app.world_mut().resource_mut::<Assets<Mesh>>().add(mesh);
        let surface = Q3DeformedSurface {
            deforms: vec![DeformVertexes::Move {
                offset: glam::Vec3::new(0.0, 0.0, 8.0),
                wave: WaveForm {
                    func: WaveFunc::Sin,
                    base: 0.0,
                    amplitude: 1.0,
                    phase: 0.0,
                    freq: 1.0,
                },
            }],
            et_positions: vec![glam::Vec3::ZERO],
            et_normals: vec![glam::Vec3::Z],
            uvs: vec![glam::Vec2::ZERO],
            quads: Vec::new(),
        };

        // Spawn camera at origin and deformed batch beyond DEFORM_MAX_DISTANCE_SQ (5000 units).
        app.world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY));
        app.world_mut().spawn((
            surface,
            Mesh3d(handle),
            GlobalTransform::from(Transform::from_xyz(5000.0, 0.0, 0.0)),
            ViewVisibility::VISIBLE,
        ));

        let ticks_before = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        app.update();
        let ticks_after = app
            .world()
            .get_resource_change_ticks::<Assets<Mesh>>()
            .expect("ticks")
            .changed;
        assert_eq!(
            ticks_before, ticks_after,
            "out-of-range deformed batch must never call Assets<Mesh>::get_mut"
        );
    }
}
