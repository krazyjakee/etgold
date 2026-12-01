//! Static flare sources of a map: client-side `corona` entities (`SP_corona`), BSP flare
//! surfaces (`ParseFlare`) and the lamp fixture models coronas are anchored to.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap, FaceType};
use etgold_models::angles_to_axis;

use super::{FlareKind, FlareSource};
use crate::render::gamemodels::extract_misc_gamemodels;

/// ET `SP_corona` colour: `_color` / `color` keys, transmitted as 8-bit channels (values above
/// 1.0 wrap); white when neither key is present.
#[must_use]
pub(super) fn corona_color(ent: &BspEntity) -> Vec3 {
    let Some(c) = ent.get_vec3("_color").or_else(|| ent.get_vec3("color")) else {
        return Vec3::ONE;
    };
    let wrap = |v: f32| (((v * 255.0) as i32) & 0xFF) as f32 / 255.0;
    Vec3::new(wrap(c.x), wrap(c.y), wrap(c.z))
}

/// Extracts client-side coronas (`SP_corona`: entities with a `targetname`, `scriptname` or
/// `spawnflags` are server-side and skipped) and BSP flare surfaces.
#[must_use]
pub(super) fn extract_flare_sources(bsp: &BspMap) -> Vec<FlareSource> {
    let mut out = Vec::new();
    for ent in &bsp.entities {
        if !ent
            .classname()
            .is_some_and(|c| c.eq_ignore_ascii_case("corona"))
        {
            continue;
        }
        if ent.get("targetname").is_some()
            || ent.get("scriptname").is_some()
            || ent.get("spawnflags").is_some()
        {
            continue;
        }
        let origin = ent.origin().unwrap_or(Vec3::ZERO);
        // `scale` is networked as a 10-bit integer of `scale * 255`.
        let scale = ent.get_f32("scale").unwrap_or(1.0);
        let scale = (((scale * 255.0) as i32) & 0x3FF) as f32 / 255.0;
        out.push(FlareSource {
            origin,
            color: corona_color(ent),
            scale,
            kind: FlareKind::Corona,
        });
    }
    for face in &bsp.faces {
        if face.face_type != FaceType::Flare {
            continue;
        }
        // ET `ParseFlare`: origin = lightmapOrigin, colour = lightmapVecs[0], normal = [2].
        out.push(FlareSource {
            origin: face.lightmap_origin,
            color: face.lightmap_vecs[0].clamp(Vec3::ZERO, Vec3::ONE),
            scale: 1.0,
            kind: FlareKind::Surface {
                normal: face.lightmap_vecs[2].normalize_or_zero(),
            },
        });
    }
    out
}

/// A corona within this distance (ET units) of a light fixture model's bounds belongs to it.
pub(super) const CORONA_FIXTURE_REACH: f32 = 6.0;

/// Maximum distance (ET units) a corona is moved to reach its fixture's vertical axis.
pub(super) const CORONA_FIXTURE_MAX_SHIFT: f32 = 16.0;

/// Largest horizontal half extent (ET units) of a model that still counts as a light fixture:
/// lanterns, sconces and lamp heads qualify, vehicles and furniture do not.
pub(super) const CORONA_FIXTURE_MAX_HALF_EXTENT: f32 = 20.0;

/// World-space (ET Z-up) axis-aligned bounds of a small static model a corona may belong to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct FixtureBounds {
    /// Minimum corner.
    pub(super) mins: Vec3,
    /// Maximum corner.
    pub(super) maxs: Vec3,
}

/// World bounds of a model placed at `origin` with ET `angles` (degrees) and `scale` whose local
/// bounds are `mins..maxs`. `None` for degenerate / non-finite placements and for models too
/// wide to be a light fixture ([`CORONA_FIXTURE_MAX_HALF_EXTENT`]).
#[must_use]
pub(super) fn fixture_world_bounds(
    origin: Vec3,
    angles: Vec3,
    scale: Vec3,
    mins: Vec3,
    maxs: Vec3,
) -> Option<FixtureBounds> {
    if !(origin.is_finite()
        && angles.is_finite()
        && scale.is_finite()
        && mins.is_finite()
        && maxs.is_finite())
    {
        return None;
    }
    let axis = angles_to_axis(angles);
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for i in 0..8 {
        let corner = Vec3::new(
            if i & 1 == 0 { mins.x } else { maxs.x },
            if i & 2 == 0 { mins.y } else { maxs.y },
            if i & 4 == 0 { mins.z } else { maxs.z },
        );
        let world = origin + axis * (corner * scale);
        lo = lo.min(world);
        hi = hi.max(world);
    }
    let half = (hi - lo) * 0.5;
    if !(lo.is_finite() && hi.is_finite())
        || half.x.max(half.y) > CORONA_FIXTURE_MAX_HALF_EXTENT
        || half.max_element() < 0.5
    {
        return None;
    }
    Some(FixtureBounds { mins: lo, maxs: hi })
}

/// Light fixture candidates of a map: every small client-side `misc_gamemodel` whose model
/// bounds are known (`models` is keyed by lowercase VFS path).
#[must_use]
pub(super) fn extract_fixture_bounds(
    bsp: &BspMap,
    models: &HashMap<String, Arc<etgold_models::Md3LodSet>>,
) -> Vec<FixtureBounds> {
    if models.is_empty() {
        return Vec::new();
    }
    extract_misc_gamemodels(bsp)
        .iter()
        .filter_map(|spawn| {
            let set = models.get(&spawn.model.to_ascii_lowercase())?;
            let frame = set.lods.first()?.frames.first()?;
            fixture_world_bounds(
                spawn.origin,
                spawn.angles,
                spawn.scale,
                frame.mins,
                frame.maxs,
            )
        })
        .collect()
}

/// Emitter position (ET Z-up) of the light fixture a corona at `origin` belongs to.
///
/// Mappers place `corona` entities a few units in front of their lamp model (stock Gold Rush:
/// 6 units beside every lantern) because ET's screen-space flare is far larger than the fixture
/// and hides the offset. A fixture-sized glow drawn at the raw origin floats beside the lamp, so
/// the corona is moved horizontally onto the vertical axis of the nearest fixture within
/// [`CORONA_FIXTURE_REACH`], keeping the mapper's height. `None` when no fixture is close enough
/// (free-standing coronas and brush-built lamps keep their origin).
#[must_use]
pub(super) fn corona_fixture_anchor(origin: Vec3, fixtures: &[FixtureBounds]) -> Option<Vec3> {
    if !origin.is_finite() {
        return None;
    }
    let mut best: Option<(f32, Vec3)> = None;
    for fixture in fixtures {
        let nearest = origin.clamp(fixture.mins, fixture.maxs);
        if origin.distance_squared(nearest) > CORONA_FIXTURE_REACH * CORONA_FIXTURE_REACH {
            continue;
        }
        let center = (fixture.mins + fixture.maxs) * 0.5;
        let anchor = Vec3::new(
            center.x,
            center.y,
            origin.z.clamp(fixture.mins.z, fixture.maxs.z),
        );
        let shift = anchor.distance_squared(origin);
        if shift > CORONA_FIXTURE_MAX_SHIFT * CORONA_FIXTURE_MAX_SHIFT {
            continue;
        }
        if best.is_none_or(|(d, _)| shift < d) {
            best = Some((shift, anchor));
        }
    }
    best.map(|(_, anchor)| anchor)
}
