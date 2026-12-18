//! Compile TrenchBroom planes into collision brushes and their matching render surfaces.

use etgold_bsp::egw::EgwInlineBrushFace;
use etgold_bsp::{
    EgwBrushFace, EgwBrushPlane, EgwCollisionBrush, EgwSurfaceTable, MAX_EGW_PLANES_PER_BRUSH,
    MAX_EGW_SHADER_NAME_LEN,
};
use etgold_physics::{
    CONTENTS_PLAYERCLIP, CONTENTS_SOLID, CONTENTS_WATER, SURF_LADDER, SURF_NODRAW, SURF_SLICK,
};
use glam::Vec3;

use crate::trenchbroom::MapBrush;

pub(super) fn is_origin_brush(brush: &MapBrush) -> bool {
    !brush.planes.is_empty()
        && brush.planes.iter().all(|p| {
            p.shader
                .trim()
                .rsplit('/')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("origin"))
        })
}

fn is_liquid_shader(shader: &str) -> bool {
    shader.starts_with("textures/liquids/")
        || shader.starts_with("textures/liquids_sd/")
        || shader.starts_with("liquids/")
        || shader.starts_with("liquids_sd/")
}

fn is_tool_shader(shader: &str, leaf: &str) -> bool {
    shader.is_empty()
        || shader.starts_with("common/")
        || shader.starts_with("textures/common/")
        || shader.starts_with("col_")
        || shader == "noshader"
        || [
            "caulk", "nodraw", "clip", "trigger", "hint", "skip", "origin",
        ]
        .iter()
        .any(|k| leaf.contains(k))
}

fn valid_shader_path(shader: &str) -> bool {
    shader.len() <= MAX_EGW_SHADER_NAME_LEN
        && !shader.starts_with('/')
        && !shader.contains('\\')
        && !shader.contains("..")
        && !shader.ends_with('/')
        && !shader.contains(char::is_whitespace)
}

pub(super) fn compile_brush(
    brush: &MapBrush,
    origin_offset: Vec3,
    model: Option<usize>,
    brush_index: usize,
    table: &mut EgwSurfaceTable,
) -> EgwCollisionBrush {
    let shifted_mins = brush.mins - origin_offset;
    let shifted_maxs = brush.maxs - origin_offset;
    let mut planes = Vec::with_capacity(brush.planes.len());
    let mut all_nodraw = !brush.planes.is_empty();
    let mut all_clip = !brush.planes.is_empty();
    let mut any_ladder = false;
    let mut any_water = false;
    for (index, p) in brush.planes.iter().enumerate() {
        let shader = p.shader.trim();
        let lower = shader.to_ascii_lowercase();
        let leaf = lower.rsplit('/').next().unwrap_or_default();
        let tool = is_tool_shader(&lower, leaf);
        let ladder = matches!(
            lower.as_str(),
            "common/ladder"
                | "textures/common/ladder"
                | "common/clip_ladder"
                | "textures/common/clip_ladder"
        );
        // Common water is visible but has no authored texture projection.
        let common_water = matches!(lower.as_str(), "common/water" | "textures/common/water");
        let nodraw = tool && !common_water;
        all_nodraw &= nodraw;
        all_clip &= matches!(leaf, "clip" | "playerclip");
        any_ladder |= ladder;
        any_water |= common_water || is_liquid_shader(&lower);

        // Honour explicit slick faces without inferring movement from a texture name.
        let mut flags = p.surface_flags & SURF_SLICK;
        if nodraw {
            flags |= SURF_NODRAW;
        }
        if ladder {
            flags |= SURF_LADDER;
        }
        planes.push(EgwBrushPlane {
            normal: p.normal.to_array(),
            dist: p.dist - p.normal.dot(origin_offset),
            surface_flags: flags,
        });

        let (Some(tex), Ok(brush), Ok(plane)) =
            (p.tex, u32::try_from(brush_index), u32::try_from(index))
        else {
            continue;
        };
        if tool || !valid_shader_path(shader) {
            continue;
        }
        let shader = shader.to_owned();
        let mut s = tex.s;
        let mut t = tex.t;
        if let Some(model) = model {
            let Ok(model) = u32::try_from(model) else {
                continue;
            };
            // Preserve world-aligned projections when moving the brush to the model's pivot.
            if origin_offset != Vec3::ZERO {
                s[3] += Vec3::new(s[0], s[1], s[2]).dot(origin_offset);
                t[3] += Vec3::new(t[0], t[1], t[2]).dot(origin_offset);
            }
            table.inline_faces.push(EgwInlineBrushFace {
                model,
                brush,
                plane,
                shader,
                s,
                t,
            });
        } else {
            table.faces.push(EgwBrushFace {
                brush,
                plane,
                shader,
                s,
                t,
            });
        }
    }

    let contents = if any_water {
        CONTENTS_WATER
    } else if any_ladder || all_clip {
        CONTENTS_PLAYERCLIP
    } else {
        CONTENTS_SOLID
    };
    // Axial bevels (q3map `AddBrushBevels`): tangent planes at the exact vertex bounds so box
    // traces do not snag beyond the corners of rotated / sloped brushes.
    if shifted_mins.is_finite() && shifted_maxs.is_finite() {
        for (axis, dist) in [
            (Vec3::X, shifted_maxs.x),
            (Vec3::NEG_X, -shifted_mins.x),
            (Vec3::Y, shifted_maxs.y),
            (Vec3::NEG_Y, -shifted_mins.y),
            (Vec3::Z, shifted_maxs.z),
            (Vec3::NEG_Z, -shifted_mins.z),
        ] {
            let present = brush.planes.iter().any(|p| p.normal.dot(axis) >= 0.99999);
            if !present && planes.len() < MAX_EGW_PLANES_PER_BRUSH {
                planes.push(EgwBrushPlane {
                    normal: axis.to_array(),
                    dist,
                    surface_flags: if all_nodraw { SURF_NODRAW } else { 0 },
                });
            }
        }
    }
    EgwCollisionBrush {
        mins: shifted_mins.to_array(),
        maxs: shifted_maxs.to_array(),
        contents,
        planes,
    }
}
