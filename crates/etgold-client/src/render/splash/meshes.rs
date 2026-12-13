//! Procedural splash meshes, animation curves, shoreline clamping, and water-body tinting.

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_physics::ClipMap;
use etgold_physics::contents::CONTENTS_WATER;

use super::SplashStyle;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::GlobalFogState;

/// Default linear water body absorption tint when the map defines no `waterfogvars`.
const DEFAULT_WATER_BODY_TINT: Vec3 = Vec3::new(0.14, 0.28, 0.34);

/// Number of radial segments on the 3D flaring liquid crown skirt mesh.
pub(super) const CROWN_SEGMENTS: u32 = 36;
/// Number of vertical rings on the 3D flaring liquid crown skirt mesh.
pub(super) const CROWN_RINGS: u32 = 6;
/// Segments around the soft ripple / foam meshes.
pub(super) const SOFT_MESH_SEGMENTS: u32 = 48;

/// `(radius, opacity)` loops of the ripple-train mesh: a strong leading crest at the rim trailed
/// by two weaker ones, each feathered to nothing on both sides. The mesh grows as a whole, so
/// the crests also drift apart as they travel outwards.
pub(super) const RIPPLE_PROFILE: &[(f32, f32)] = &[
    (0.50, 0.0),
    (0.56, 0.22),
    (0.62, 0.0),
    (0.70, 0.0),
    (0.77, 0.5),
    (0.84, 0.0),
    (0.88, 0.0),
    (0.95, 1.0),
    (1.0, 0.0),
];

/// `(radius, opacity)` loops of the foam-patch mesh: densest in the middle, gone at the rim.
pub(super) const FOAM_PROFILE: &[(f32, f32)] = &[(0.0, 1.0), (0.4, 0.85), (0.75, 0.35), (1.0, 0.0)];

/// Flat mesh in the `XY` plane (facing `+Z`, like [`Annulus`]) built from concentric loops at
/// the `(radius, opacity)` pairs of `profile`. The opacity rides in the vertex colour alpha, so
/// one shared material draws soft-edged bands.
pub(super) fn radial_profile_mesh(profile: &[(f32, f32)], segments: u32) -> Mesh {
    let segments = segments.max(3);
    let per_loop = segments + 1;
    let vertex_count = profile.len() * per_loop as usize;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut colors = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);
    for &(radius, opacity) in profile {
        for seg in 0..per_loop {
            let angle = seg as f32 / segments as f32 * std::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            positions.push([radius * cos, radius * sin, 0.0]);
            colors.push([1.0, 1.0, 1.0, opacity]);
            uvs.push([0.5 + 0.5 * radius * cos, 0.5 - 0.5 * radius * sin]);
        }
    }
    let loops = u32::try_from(profile.len()).unwrap_or(1);
    let mut indices = Vec::with_capacity((loops.saturating_sub(1) * segments * 6) as usize);
    for ring in 0..loops.saturating_sub(1) {
        for seg in 0..segments {
            let inner = ring * per_loop + seg;
            let outer = inner + per_loop;
            indices.extend_from_slice(&[inner, outer, outer + 1, inner, outer + 1, inner + 1]);
        }
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0.0, 0.0, 1.0]; vertex_count])
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_attribute(Mesh::ATTRIBUTE_COLOR, colors)
    .with_inserted_indices(Indices::U32(indices))
}

/// Unit circular disc in the `XY` plane (facing `+Z`, UV `0..1`) used by [`super::WaterSplashMaterial`]
/// for ripples and organic lacy foam.
pub(super) fn splash_disc_mesh(segments: u32) -> Mesh {
    let segments = segments.max(12);
    let vertex_count = segments as usize + 2;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut normals = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);
    positions.push([0.0, 0.0, 0.0]);
    normals.push([0.0, 0.0, 1.0]);
    uvs.push([0.5, 0.5]);
    for seg in 0..=segments {
        let angle = seg as f32 / segments as f32 * std::f32::consts::TAU;
        let (sin, cos) = angle.sin_cos();
        positions.push([cos, sin, 0.0]);
        normals.push([0.0, 0.0, 1.0]);
        uvs.push([0.5 + 0.5 * cos, 0.5 - 0.5 * sin]);
    }
    let mut indices = Vec::with_capacity(segments as usize * 3);
    for seg in 0..segments {
        indices.extend_from_slice(&[0, seg + 1, seg + 2]);
    }
    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices))
}

/// Hollow outward-flaring 3D liquid splash crown skirt in local `+Z`-up space (matching the
/// surface-normal alignment `Quat::from_rotation_arc(Vec3::Z, up)`): radius grows from `0.36` at
/// the waterline (`z = 0`, `uv.y = 0`) to `1.0` at the tearing upper rim (`z = 1`, `uv.y = 1`).
pub(super) fn splash_crown_mesh(segments: u32, rings: u32) -> Mesh {
    let segments = segments.max(12);
    let rings = rings.max(2);
    let cols = segments + 1;
    let vertex_count = (rings + 1) as usize * cols as usize;
    let mut positions = Vec::with_capacity(vertex_count);
    let mut normals = Vec::with_capacity(vertex_count);
    let mut uvs = Vec::with_capacity(vertex_count);

    for r in 0..=rings {
        let v = r as f32 / rings as f32;
        // Concave tulip flare: narrow base at the impact cavity, flaring outward toward the lip.
        let radius = 0.36 + 0.64 * v.powf(1.35);
        let z = v;
        let dr_dz = 0.64 * 1.35 * v.max(0.05).powf(0.35);
        for seg in 0..=segments {
            let u = seg as f32 / segments as f32;
            let angle = u * std::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            positions.push([radius * cos, radius * sin, z]);
            let n = Vec3::new(cos, sin, -dr_dz * 0.45).normalize_or(Vec3::new(cos, sin, 0.0));
            normals.push(n.to_array());
            uvs.push([u, v]);
        }
    }

    let mut indices = Vec::with_capacity((rings * segments * 6) as usize);
    for r in 0..rings {
        for seg in 0..segments {
            let a = r * cols + seg;
            let b = a + cols;
            indices.extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
        }
    }

    Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::RENDER_WORLD,
    )
    .with_inserted_attribute(Mesh::ATTRIBUTE_POSITION, positions)
    .with_inserted_attribute(Mesh::ATTRIBUTE_NORMAL, normals)
    .with_inserted_attribute(Mesh::ATTRIBUTE_UV_0, uvs)
    .with_inserted_indices(Indices::U32(indices))
}

/// Clamps a water splash's horizontal radius against nearby dry shoreline edges using `clip` so
/// ripples and foam do not protrude far across dry concrete curbs or pool rims.
#[must_use]
pub(super) fn shoreline_safe_radius(clip: &ClipMap, pos_bevy: Vec3, desired_radius: f32) -> f32 {
    if !pos_bevy.is_finite() || !desired_radius.is_finite() || desired_radius <= 8.0 {
        return desired_radius;
    }
    let et_origin = bevy_to_et_pos(pos_bevy) - glam::Vec3::Z * 3.0;
    if clip.point_contents(et_origin, 0) & CONTENTS_WATER == 0 {
        return desired_radius;
    }
    const DIRS: [glam::Vec3; 4] = [
        glam::Vec3::X,
        glam::Vec3::NEG_X,
        glam::Vec3::Y,
        glam::Vec3::NEG_Y,
    ];
    let mut best = desired_radius;
    for dir in DIRS {
        // Probe midpoint and outer edge; if either leaves water, tighten conservatively.
        if clip.point_contents(et_origin + dir * desired_radius, 0) & CONTENTS_WATER == 0 {
            let mid = desired_radius * 0.55;
            if clip.point_contents(et_origin + dir * mid, 0) & CONTENTS_WATER == 0 {
                best = best.min((desired_radius * 0.42).max(8.0));
            } else {
                best = best.min((desired_radius * 0.72).max(10.0));
            }
        }
    }
    best
}

/// Resolves the map's linear water-body absorption tint from `waterfogvars` (with a cool natural
/// alpine fallback when a map defines no water fog).
#[must_use]
pub(super) fn map_water_body_tint(fog: Option<&GlobalFogState>) -> Vec3 {
    let Some(spec) = fog.and_then(|f| f.water.as_ref()) else {
        return DEFAULT_WATER_BODY_TINT;
    };
    if !spec.color.is_finite() {
        return DEFAULT_WATER_BODY_TINT;
    }
    let lin = Color::srgb(
        spec.color.x.clamp(0.0, 1.0),
        spec.color.y.clamp(0.0, 1.0),
        spec.color.z.clamp(0.0, 1.0),
    )
    .to_linear();
    // Keep water tint rich without collapsing to pitch black in murky tunnels.
    Vec3::new(lin.red, lin.green, lin.blue).clamp(Vec3::splat(0.04), Vec3::splat(0.65))
}

/// Scale and alpha of a `style` splash at normalized age `t` (`0..=1`). Rings grow from 30 % to
/// full radius while fading out. Ripples and foam fade in over their first moments instead of
/// popping, run out fast and slow down as they spread, and thin away well before they stop:
/// ripples start near the body and reach their full radius, foam only swells a little around
/// where it formed.
#[must_use]
pub(super) fn splash_style_curve(
    style: SplashStyle,
    t: f32,
    radius: f32,
    alpha: f32,
) -> (f32, f32) {
    let t = sanitize_unit(t, 1.0);
    let radius = if radius.is_finite() {
        radius.max(0.0)
    } else {
        1.0
    };
    let alpha = sanitize_unit(alpha, 0.0);
    let (start, fade_power) = match style {
        SplashStyle::Ring => return (radius * (0.3 + 0.7 * t), alpha * (1.0 - t)),
        SplashStyle::Ripples => (0.15, 1.5),
        SplashStyle::Foam => (0.55, 2.0),
    };
    let spread = 1.0 - (1.0 - t) * (1.0 - t);
    let fade_in = (t / 0.1).min(1.0);
    (
        radius * (start + (1.0 - start) * spread),
        alpha * fade_in * (1.0 - t).powf(fade_power),
    )
}

/// Scale `(xy_radius, z_height)` of a 3D liquid splash crown at normalized age `t` (`0..=1`):
/// launches steeply upward and flares outward before collapsing back into the surface.
#[must_use]
pub(super) fn crown_scale_curve(t: f32, radius: f32, height: f32) -> (f32, f32) {
    let t = sanitize_unit(t, 1.0);
    let r = if radius.is_finite() {
        radius.max(1.0)
    } else {
        8.0
    };
    let h = if height.is_finite() {
        height.max(1.0)
    } else {
        10.0
    };
    let spread = 1.0 - (1.0 - t) * (1.0 - t);
    let xy = r * (0.42 + 0.72 * spread);
    // Asymmetric ballistic arc: shoots up fast (peaking ~t = 0.34), then subsides.
    let rise = (t / 0.34).min(1.0);
    let rise_ease = 1.0 - (1.0 - rise) * (1.0 - rise);
    let fall = ((t - 0.34) / 0.66).clamp(0.0, 1.0);
    let arch = rise_ease * (1.0 - 0.58 * fall * fall);
    (xy, (h * arch).max(0.5))
}

#[inline]
pub(super) fn sanitize_unit(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}
