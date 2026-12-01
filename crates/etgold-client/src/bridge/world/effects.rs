//! `CG_Beam` / `CG_Beam_2` ribbons, `CG_Spotlight` cones and `ET_CORONA` colour helpers.

use bevy::asset::RenderAssetUsages;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use etgold_net::EntityState;

use super::assets::LiveVisualRef;
use super::configstrings::game_shader;
use super::model_rotation;
use super::sync::FrameView;
use super::sync::SyncedEntity;
use super::sync::VisualExtras;
use super::{ET_BEAM, ET_BEAM_2};
use crate::bridge::ClientGameSession;
use crate::render::et_to_bevy_pos;
use crate::render::lighting::multiply_srgb_colors;
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx};
use etgold_cgame::beam_endpoints_at;

/// `cgs.media.ropeShader`: `ET_BEAM` shader when `legsAnim == 1` (`CG_Beam`).
const BEAM_ROPE_SHADER: &str = "textures/props/cable_m01";
/// `cgs.media.railCoreShader`: default `ET_BEAM` shader (`CG_Beam`).
const BEAM_RAIL_CORE_SHADER: &str = "railCore";
/// Shader name for `ET_BEAM_2` (`cgs.gameShaders[modelindex2]`) or `ET_BEAM` (`ropeShader` when
/// `legsAnim == 1`, otherwise `railCoreShader`).
pub(super) fn beam_shader_name<'a>(
    session: &'a ClientGameSession,
    e_type: i32,
    state: Option<&EntityState>,
) -> Option<&'a str> {
    if e_type == ET_BEAM_2 {
        state.and_then(|s| game_shader(session, s.modelindex2))
    } else if e_type == ET_BEAM {
        Some(if state.is_some_and(|s| s.legs_anim == 1) {
            BEAM_ROPE_SHADER
        } else {
            BEAM_RAIL_CORE_SHADER
        })
    } else {
        None
    }
}

/// `CG_Beam` / `CG_Beam_2` vertex tint from `s1->angles2` (`0..=1` RGB); defaults to white when
/// unset (`Vec3::ZERO`).
pub(super) fn beam_color_rgb(angles2: glam::Vec3) -> [u8; 3] {
    if angles2 == glam::Vec3::ZERO {
        [255, 255, 255]
    } else {
        [
            (angles2.x.clamp(0.0, 1.0) * 255.0).round() as u8,
            (angles2.y.clamp(0.0, 1.0) * 255.0).round() as u8,
            (angles2.z.clamp(0.0, 1.0) * 255.0).round() as u8,
        ]
    }
}

/// Quantize `DoRailCore`'s lengthwise UV repeat (`len / tile_period`) to a power-of-two bucket in
/// `1..=64` so beams share a tiny set of ribbon meshes without respawning as lengths vary.
pub(super) fn beam_tile_u_bucket(len: f32, tile_period: f32) -> u16 {
    let raw = (len / tile_period.max(1.0)).clamp(1.0, 64.0);
    let pow2 = 1_u16 << (raw.log2().round() as u32).min(6);
    pow2.clamp(1, 64)
}

/// Crossed-quad unit beam mesh spanning `[-1, +1]` in width (`X` and `Z`) and `[-0.5, +0.5]` along
/// `Y`, emitting both front and back faces (`+Z`, `-Z`, `+X`, `-X`) with outward normals so Q3
/// shaders with default backface culling stay visible from every angle. UV matches
/// `RB_SurfaceRailCore` (`DoRailCore`): `u` runs `0..tile_u` along the beam length (`Y`) and `v`
/// runs `0..1` across the ribbon width.
pub(super) fn beam_ribbon_mesh(tile_u: u16) -> Mesh {
    let tu = f32::from(tile_u.max(1));
    let positions: Vec<[f32; 3]> = vec![
        // +Z quad
        [-1.0, -0.5, 0.0],
        [1.0, -0.5, 0.0],
        [1.0, 0.5, 0.0],
        [-1.0, 0.5, 0.0],
        // -Z quad
        [1.0, -0.5, 0.0],
        [-1.0, -0.5, 0.0],
        [-1.0, 0.5, 0.0],
        [1.0, 0.5, 0.0],
        // +X quad
        [0.0, -0.5, 1.0],
        [0.0, -0.5, -1.0],
        [0.0, 0.5, -1.0],
        [0.0, 0.5, 1.0],
        // -X quad
        [0.0, -0.5, -1.0],
        [0.0, -0.5, 1.0],
        [0.0, 0.5, 1.0],
        [0.0, 0.5, -1.0],
    ];
    let normals: Vec<[f32; 3]> = vec![
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, -1.0],
        [0.0, 0.0, -1.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
        [-1.0, 0.0, 0.0],
    ];
    let uvs: Vec<[f32; 2]> = [[0.0, 0.0], [0.0, 1.0], [tu, 1.0], [tu, 0.0]].repeat(4);
    let indices: Vec<u32> = (0_u32..4)
        .flat_map(|q| {
            let b = q * 4;
            [b, b + 1, b + 2, b, b + 2, b + 3]
        })
        .collect();
    let colors = vec![[1.0_f32; 4]; positions.len()];
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD,
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

/// Clones `base` and modulates its `base_color` by `q_rgb` (`CG_Beam` / `CG_Beam_2` `shaderRGBA`),
/// preserving any Q3 shader animation registration.
pub(super) fn tint_beam_material(
    base: &ModelMaterial,
    q_rgb: [u8; 3],
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> ModelMaterial {
    let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
    let tint = Color::srgb(r, g, b);
    match base {
        ModelMaterial::Enhanced(h) => {
            let Some(mut cloned) = ctx.q3_materials.get(h).cloned() else {
                return base.clone();
            };
            cloned.base.base_color = multiply_srgb_colors(cloned.base.base_color, tint);
            let handle = ctx.q3_materials.add(cloned);
            ctx.material_animations.clone_entry(h, &handle);
            ModelMaterial::Enhanced(handle)
        }
        ModelMaterial::Standard(h) => {
            let Some(mut cloned) = ctx.materials.get(h).cloned() else {
                return base.clone();
            };
            cloned.base_color = multiply_srgb_colors(cloned.base_color, tint);
            ModelMaterial::Standard(ctx.materials.add(cloned))
        }
    }
}

/// Upper cap on concurrent dynamic `SpotLight` emitters spawned for `ET_EF_SPOTLIGHT` (#366).
pub(super) const MAX_DYNAMIC_SPOTLIGHTS: usize = 8;

/// Upper cap on cached quantized beam / spotlight cone [`StandardMaterial`]s (#372).
pub(super) const MAX_CACHED_EFFECT_MATERIALS: usize = 64;

/// Quantizes an RGB8 colour to 5 bits per channel (`0..=248`) so animated beam and spotlight cone
/// colour jitter shares cached [`StandardMaterial`] handles (#372).
#[inline]
pub(super) const fn quantize_rgb5(rgb: [u8; 3]) -> [u8; 3] {
    [rgb[0] & !0x7, rgb[1] & !0x7, rgb[2] & !0x7]
}

/// Unpack a Q3 packed RGB integer (`dl_intensity` / `constant_light`) into `[r, g, b]`,
/// falling back to `default` when zero.
#[must_use]
pub(super) fn unpack_packed_rgb(packed: i32, default: [u8; 3]) -> [u8; 3] {
    if packed == 0 {
        return default;
    }
    let u = packed as u32;
    let r = (u & 0xFF) as u8;
    let g = ((u >> 8) & 0xFF) as u8;
    let b = ((u >> 16) & 0xFF) as u8;
    if r == 0 && g == 0 && b == 0 {
        default
    } else {
        [r, g, b]
    }
}

/// `CG_Beam` (`ET_BEAM`) / `CG_Beam_2` (`ET_BEAM_2`): a ribbon between the beam's endpoints.
pub(super) fn beam_visual<'a>(
    view: &FrameView<'a>,
    e: &SyncedEntity<'_>,
    x: &mut VisualExtras,
) -> Option<(LiveVisualRef<'a>, Quat)> {
    let state = e.state;
    let (start_et, end_et) = match state {
        Some(s) => beam_endpoints_at(
            s,
            view.cg_time_ms,
            view.session.cgame.interpolator.splines(),
        ),
        None => (e.origin, e.origin + glam::Vec3::X * 32.0),
    };
    let start = et_to_bevy_pos(start_et);
    let end = et_to_bevy_pos(end_et);
    let delta = end - start;
    let len = delta.length();
    if len < 0.5 {
        return None;
    }
    // `CG_Beam_2`: `frame = 2` (`spanWidth = 2`), `radius = 8` UV tile; `CG_Beam`: `frame = 0`
    // (`spanWidth = 1`), `256`-unit UV tile.
    let (radius, tile_period) = if e.e_type == ET_BEAM_2 {
        (2.0_f32, 8.0_f32)
    } else {
        (1.0_f32, 256.0_f32)
    };
    x.translation = Some((start + end) * 0.5);
    x.scale = Vec3::new(radius, len, radius);
    Some((
        LiveVisualRef::Beam {
            shader: beam_shader_name(view.session, e.e_type, state),
            color_rgb: state.map_or([255, 255, 255], |s| beam_color_rgb(s.angles2)),
            tile_u: beam_tile_u_bucket(len, tile_period),
        },
        Quat::from_rotation_arc(Vec3::Y, delta / len),
    ))
}

/// `CG_Spotlight` (`ET_EF_SPOTLIGHT`): a light cone aimed at `origin2`, optionally casting a
/// dynamic spotlight.
pub(super) fn spotlight_visual(
    e: &SyncedEntity<'_>,
    emit_light: bool,
) -> (LiveVisualRef<'static>, Quat) {
    let state = e.state;
    let color_rgb = unpack_packed_rgb(
        state.map_or(0, |s| s.dl_intensity | s.constant_light),
        [255, 245, 210],
    );
    let radius = state
        .map(|s| s.frame as f32)
        .filter(|&r| r >= 8.0)
        .unwrap_or(48.0)
        .clamp(16.0, 256.0);
    let length = state
        .map(|s| s.density as f32)
        .filter(|&l| l >= 32.0)
        .unwrap_or(512.0)
        .clamp(64.0, 2048.0);
    let dir = state
        .filter(|s| (s.origin2 - e.origin).length_squared() > 1.0)
        .map(|s| (et_to_bevy_pos(s.origin2) - e.translation).normalize_or_zero())
        .filter(|dir| dir.length_squared() > 1e-4);
    let rot = dir.map_or_else(
        || model_rotation(e.angles_deg),
        |dir| Quat::from_rotation_arc(Vec3::X, dir),
    );
    (
        LiveVisualRef::Spotlight {
            color_rgb,
            radius_q: radius.round() as u16,
            length_q: length.round() as u16,
            emit_light,
        },
        rot,
    )
}

/// `CG_Corona` (`ET_CORONA`): an additive glow sized by `density`.
pub(super) fn corona_visual(
    e: &SyncedEntity<'_>,
    x: &mut VisualExtras,
) -> (LiveVisualRef<'static>, Quat) {
    let raw_scale = e.state.map_or(255, |s| s.density);
    x.scale = Vec3::splat(if raw_scale == 0 {
        1.0
    } else {
        ((raw_scale & 0x3FF) as f32 / 255.0).clamp(0.15, 4.0)
    });
    let color_rgb = unpack_packed_rgb(e.state.map_or(0, |s| s.dl_intensity), [255, 240, 210]);
    (LiveVisualRef::Corona { color_rgb }, Quat::IDENTITY)
}
