//! Clustered sightline transmittance queries for occluding lamp coronas and surface flares behind
//! live depth-sorted smoke columns.

use std::collections::HashMap;

use bevy::prelude::*;

use super::pool::SortedSmokePool;
use super::presets::{SmokeAtlas, SmokeParticle};

/// One live opaque smoke puff extracted from [`SortedSmokePool`] for sightline transmittance
/// checks (e.g. occluding lamp coronas and surface flares behind burning-tank, explosion, or
/// grenade smoke columns).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeSightlinePuff {
    /// World-space puff centre (Bevy Y-up).
    pub center: Vec3,
    /// Effective occluding radius in world units.
    pub radius: f32,
    /// Peak opacity of this puff (`0..=1`).
    pub opacity: f32,
}

/// Spatial cluster of sightline smoke puffs (grouped by emitter) with a tight world-space AABB
/// so flare occlusion rejects unrelated smoke columns in O(1) before testing individual puffs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmokeSightlineCluster {
    /// World-space AABB minimum (Bevy Y-up).
    pub bounds_min: Vec3,
    /// World-space AABB maximum (Bevy Y-up).
    pub bounds_max: Vec3,
    /// Start index in [`SmokeSightlineIndex::puffs`].
    pub start: usize,
    /// Number of puffs in this cluster.
    pub count: usize,
}

/// Reusable emitter-clustered sightline index over active opaque puffs in [`SortedSmokePool`].
#[derive(Debug, Default)]
pub struct SmokeSightlineIndex {
    /// Enclosing world-space AABB of all active clusters, or `None` when empty.
    pub bounds: Option<(Vec3, Vec3)>,
    /// Per-emitter clusters with tight AABBs referencing contiguous slices of [`Self::puffs`].
    pub clusters: Vec<SmokeSightlineCluster>,
    /// Puffs packed contiguously by cluster.
    pub puffs: Vec<SmokeSightlinePuff>,
    group_lookup: HashMap<Option<Entity>, usize>,
    staging: Vec<(usize, SmokeSightlinePuff)>,
    write_cursors: Vec<usize>,
}

impl SmokeSightlineIndex {
    /// Clears all clusters and puffs while keeping scratch capacities for reuse across frames.
    pub fn clear(&mut self) {
        self.bounds = None;
        self.clusters.clear();
        self.puffs.clear();
        self.group_lookup.clear();
        self.staging.clear();
        self.write_cursors.clear();
    }

    /// Returns `true` when no occluding smoke puffs are indexed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bounds.is_none()
    }

    /// Optical transmittance in `[0.0, 1.0]` along the Bevy Y-up sightline `start..=end`, broad-
    /// phasing against the global AABB and each cluster's AABB before inspecting individual puffs.
    #[must_use]
    pub fn transmittance(&self, start: Vec3, end: Vec3) -> f32 {
        let Some(bounds) = self.bounds else {
            return 1.0;
        };
        let seg = end - start;
        let len_sq = seg.length_squared();
        if !len_sq.is_finite() || len_sq <= 1e-6 {
            return 1.0;
        }
        if !segment_hits_aabb(start, seg, bounds.0, bounds.1) {
            return 1.0;
        }
        let inv_len_sq = 1.0 / len_sq;
        let mut transmittance = 1.0_f32;
        for cluster in &self.clusters {
            if !segment_hits_aabb(start, seg, cluster.bounds_min, cluster.bounds_max) {
                continue;
            }
            let slice = &self.puffs[cluster.start..cluster.start + cluster.count];
            transmittance = attenuate_puffs(slice, start, seg, inv_len_sq, transmittance);
            if transmittance <= 0.02 {
                return 0.0;
            }
        }
        transmittance
    }
}

#[inline]
fn segment_hits_aabb(start: Vec3, seg: Vec3, min: Vec3, max: Vec3) -> bool {
    let mut tmin = 0.0_f32;
    let mut tmax = 1.0_f32;
    for axis in 0..3 {
        let d = seg[axis];
        let o = start[axis];
        if d.abs() < 1e-6 {
            if o < min[axis] || o > max[axis] {
                return false;
            }
        } else {
            let inv = 1.0 / d;
            let mut t0 = (min[axis] - o) * inv;
            let mut t1 = (max[axis] - o) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmin > tmax {
                return false;
            }
        }
    }
    true
}

#[inline]
fn attenuate_puffs(
    puffs: &[SmokeSightlinePuff],
    start: Vec3,
    seg: Vec3,
    inv_len_sq: f32,
    mut transmittance: f32,
) -> f32 {
    for puff in puffs {
        let rel = puff.center - start;
        let t = rel.dot(seg) * inv_len_sq;
        // Only puffs positioned between the camera and the light source occlude it.
        if !(0.0..=1.0).contains(&t) {
            continue;
        }
        let closest = start + seg * t;
        let dist_sq = (puff.center - closest).length_squared();
        let r_sq = puff.radius * puff.radius;
        if dist_sq >= r_sq {
            continue;
        }
        let radial = 1.0 - dist_sq / r_sq;
        let occ = (puff.opacity * radial).clamp(0.0, 1.0);
        transmittance *= 1.0 - occ;
        if transmittance <= 0.02 {
            return 0.0;
        }
    }
    transmittance
}

/// Optical transmittance in `[0.0, 1.0]` along the Bevy Y-up sightline `start..=end` through the
/// live smoke puffs in `puffs` (broad-phased against their enclosing `bounds`).
///
/// Only puffs lying between `start` and `end` attenuate the ray, so lights in front of a smoke
/// column remain unaffected while lights behind thick smoke fade to `0.0`.
#[must_use]
pub fn smoke_puffs_transmittance(
    puffs: &[SmokeSightlinePuff],
    bounds: (Vec3, Vec3),
    start: Vec3,
    end: Vec3,
) -> f32 {
    if puffs.is_empty() {
        return 1.0;
    }
    let seg = end - start;
    let len_sq = seg.length_squared();
    if !len_sq.is_finite() || len_sq <= 1e-6 {
        return 1.0;
    }
    if !segment_hits_aabb(start, seg, bounds.0, bounds.1) {
        return 1.0;
    }
    attenuate_puffs(puffs, start, seg, 1.0 / len_sq, 1.0)
}

#[inline]
fn extract_sightline_puff(p: &SmokeParticle) -> Option<SmokeSightlinePuff> {
    if p.age < 0.0 || !matches!(p.atlas, SmokeAtlas::Cloud | SmokeAtlas::Wispy) {
        return None;
    }
    let opacity = p.current_color()[3];
    if !opacity.is_finite() || opacity < 0.08 {
        return None;
    }
    let half = p.current_size() * 0.5 * p.current_stretch().clamp(0.5, 2.5);
    // Flipbook smoke sprites have soft wispy rims; 85% of half-size matches the solid body.
    let radius = half * 0.85;
    if !radius.is_finite() || radius < 4.0 || !p.pos.is_finite() {
        return None;
    }
    Some(SmokeSightlinePuff {
        center: p.pos,
        radius,
        opacity: opacity.clamp(0.0, 1.0),
    })
}

impl SortedSmokePool {
    /// Populates `index` with alive opaque smoke puffs grouped by emitter into per-cluster AABBs
    /// so flare sightlines test cluster bounds before iterating individual puffs.
    pub fn collect_sightline_index(&self, index: &mut SmokeSightlineIndex) {
        index.clear();
        if self.particles.is_empty() {
            return;
        }
        let mut bounds_min = Vec3::splat(f32::INFINITY);
        let mut bounds_max = Vec3::splat(f32::NEG_INFINITY);

        for p in &self.particles {
            let Some(puff) = extract_sightline_puff(p) else {
                continue;
            };
            let r_vec = Vec3::splat(puff.radius);
            let p_min = puff.center - r_vec;
            let p_max = puff.center + r_vec;
            bounds_min = bounds_min.min(p_min);
            bounds_max = bounds_max.max(p_max);

            let group_idx = match index.group_lookup.get(&p.emitter) {
                Some(&idx) => {
                    let cluster = &mut index.clusters[idx];
                    cluster.bounds_min = cluster.bounds_min.min(p_min);
                    cluster.bounds_max = cluster.bounds_max.max(p_max);
                    cluster.count += 1;
                    idx
                }
                None => {
                    let idx = index.clusters.len();
                    index.group_lookup.insert(p.emitter, idx);
                    index.clusters.push(SmokeSightlineCluster {
                        bounds_min: p_min,
                        bounds_max: p_max,
                        start: 0,
                        count: 1,
                    });
                    idx
                }
            };
            index.staging.push((group_idx, puff));
        }

        if index.staging.is_empty() {
            return;
        }

        let mut offset = 0usize;
        for cluster in &mut index.clusters {
            cluster.start = offset;
            index.write_cursors.push(offset);
            offset += cluster.count;
        }
        let placeholder = SmokeSightlinePuff {
            center: Vec3::ZERO,
            radius: 0.0,
            opacity: 0.0,
        };
        index.puffs.resize(offset, placeholder);
        for &(group_idx, puff) in &index.staging {
            let dst = index.write_cursors[group_idx];
            index.puffs[dst] = puff;
            index.write_cursors[group_idx] = dst + 1;
        }
        index.bounds = Some((bounds_min, bounds_max));
    }
}
