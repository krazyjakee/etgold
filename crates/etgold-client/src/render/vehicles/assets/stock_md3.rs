use std::collections::HashMap;

use bevy::prelude::*;
use etgold_models::{EvaluatedMesh, Md3Model};
use etgold_physics::{DynamicVehicleSpec, VehicleType};

use crate::render::coords::et_to_bevy_pos;
use crate::render::material::plain_q3_material;
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_static_mesh_to_bevy_mesh, md3_parts_q3_custom,
    model_material_q3,
};
use crate::render::vehicles::articulation::ResolvedVehicleRenderPaths;
use crate::render::vehicles::blitz_cab::{append_blitz_cab_interior, build_blitz_cab_liner};

// Original W:ET tank & truck `.md3` asset paths (`pak0.pk3`).
const CHURCHILL_HULL_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill.md3";
const CHURCHILL_TURRET_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill_turret.md3";
const CHURCHILL_BROKEN_ALLIES: &str = "models/mapobjects/tanks_sd/churchhill_broken.md3";
const CHURCHILL_HULL_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_oasis.md3";
const CHURCHILL_TURRET_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_turret_oasis.md3";
const CHURCHILL_BROKEN_AXIS: &str = "models/mapobjects/tanks_sd/churchhill_broken_oasis.md3";

const TANK_MG_BASE_MODEL: &str = "models/mapobjects/tanks_sd/mg42nestbase.md3";
const TANK_MG_NEST_MODEL: &str = "models/mapobjects/tanks_sd/mg42nest.md3";
const TANK_MG_AXIS_GUN_MODEL: &str = "models/mapobjects/tanks_sd/mg42.md3";
const TANK_MG_ALLIES_GUN_MODEL: &str = "models/multiplayer/browning/thirdperson.md3";

const TRACK_SHADER_FWD: &str = "models/mapobjects/tanks_sd/bits_forward";
const TRACK_SHADER_BACK: &str = "models/mapobjects/tanks_sd/bits_backward";
const WHEEL_SHADER_FWD: &str = "models/mapobjects/tanks_sd/wheel_forward";
const WHEEL_SHADER_BACK: &str = "models/mapobjects/tanks_sd/wheel_backward";

const BLITZ_BODY_MODEL: &str = "models/mapobjects/blitz_sd/blitzbody.md3";
const BLITZ_DAMAGED_MODEL: &str = "models/mapobjects/blitz_sd/blitzbody_damaged.MD3";
const BLITZ_WHEELS_FRONT_MODEL: &str = "models/mapobjects/blitz_sd/blitzwheelsf.md3";
const BLITZ_WHEELS_BACK_MODEL: &str = "models/mapobjects/blitz_sd/blitzwheelsb.md3";

/// Churchill hull `.md3` bottom sits at `z = -19.9`; lifting by `+20` plants the treads on `z = 0`.
const CHURCHILL_GROUND_OFFSET_ET: glam::Vec3 = glam::Vec3::new(0.0, 0.0, 20.0);
/// Fallback `tag_turret` on `churchhill.md3` when the tag entry is missing.
const CHURCHILL_TAG_TURRET_FALLBACK: glam::Vec3 = glam::Vec3::new(0.05, 0.45, 48.0);
/// Fallback `tag_player` on `churchhill_turret.md3`.
const CHURCHILL_TAG_PLAYER_FALLBACK: glam::Vec3 = glam::Vec3::new(-9.41, 16.81, 3.75);
/// Fallback `tag_mg42nest` on `mg42nestbase.md3`.
const MG42_NEST_TAG_FALLBACK: glam::Vec3 = glam::Vec3::new(0.03, -1.17, 27.98);
/// Fallback `tag_mg42` on `mg42nest.md3`.
const MG42_GUN_TAG_FALLBACK: glam::Vec3 = glam::Vec3::new(35.42, -3.19, 21.66);

/// `blitzbody.md3` spans `x = -1..281` (origin at rear bumper); `-140` centers it on the hull.
pub(in crate::render::vehicles) const BLITZ_CENTER_OFFSET_ET: glam::Vec3 =
    glam::Vec3::new(-140.0, 0.0, 0.0);
const BLITZ_TAG_WFRONT_FALLBACK: glam::Vec3 = glam::Vec3::new(239.5, 0.8, 20.62);
const BLITZ_TAG_WBACK_FALLBACK: glam::Vec3 = glam::Vec3::new(68.66, 0.81, 20.62);

/// Cached original W:ET `.md3` parts for one `(VehicleType, team_num, destroyed)` variant.
#[derive(Debug, Clone)]
pub(in crate::render::vehicles) struct StockMd3VehicleModel {
    pub(in crate::render::vehicles) hull_parts: Vec<StockSurfacePart>,
    pub(in crate::render::vehicles) hull_offset_bevy: Vec3,
    pub(in crate::render::vehicles) turret_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(in crate::render::vehicles) turret_pivot_bevy: Vec3,
    pub(in crate::render::vehicles) mg_base_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(in crate::render::vehicles) mg_base_offset_bevy: Vec3,
    pub(in crate::render::vehicles) mg_nest_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(in crate::render::vehicles) mg_nest_pivot_bevy: Vec3,
    pub(in crate::render::vehicles) mg_gun_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    pub(in crate::render::vehicles) mg_gun_pivot_bevy: Vec3,
    /// `true` when the MG base and nest attach directly to the hull root rather than the turret
    /// (e.g. Jagdpanther casemate whose `tag_player` is on the hull roof hatch).
    pub(in crate::render::vehicles) mg_on_hull: bool,
    /// `true` when the turret is a full 360° rotating turret (Churchill) vs a limited-arc
    /// casemate gun mount (Jagdpanther); drives blown-off turret vs slumped-barrel wreck posing.
    pub(in crate::render::vehicles) full_turret: bool,
    /// `[FL, FR, RL, RR]` split wheel meshes & pivots (Opel Blitz).
    pub(in crate::render::vehicles) wheels: [Option<StockWheelPart>; 4],
}

#[derive(Debug, Clone)]
pub(in crate::render::vehicles) struct StockSurfacePart {
    pub(in crate::render::vehicles) mesh: Handle<Mesh>,
    pub(in crate::render::vehicles) material: ModelMaterial,
    /// Optional animated track/cogwheel state `(left_side, forward_mat, backward_mat)`.
    pub(in crate::render::vehicles) track_anim: Option<(bool, ModelMaterial, ModelMaterial)>,
    /// Whether this hull surface casts CSM shadows (`false` for small cogwheels).
    pub(in crate::render::vehicles) casts_shadow: bool,
}

#[derive(Debug, Clone)]
pub(in crate::render::vehicles) struct StockWheelPart {
    pub(in crate::render::vehicles) pivot_bevy: Vec3,
    pub(in crate::render::vehicles) surfaces: Vec<(Handle<Mesh>, ModelMaterial)>,
}

/// Wreck look for a textured vehicle material: heavily charred, soot-blackened and matte.
pub(super) fn scorch_textured_material(mat: &mut StandardMaterial) {
    let c = mat.base_color.to_linear();
    mat.base_color = Color::linear_rgba(
        c.red * 0.13 + 0.004,
        c.green * 0.115 + 0.003,
        c.blue * 0.105 + 0.003,
        c.alpha,
    );
    mat.metallic = 0.0;
    mat.perceptual_roughness = mat.perceptual_roughness.max(0.94);
    mat.reflectance = mat.reflectance.min(0.08);
}

/// Clones a Q3 / standard [`ModelMaterial`] and scorches it into charred matte soot for destroyed
/// `.md3` vehicle wrecks without mutating the intact cached template.
fn scorch_model_material(mat: &ModelMaterial, ctx: &mut Q3ModelAssetCtx<'_>) -> ModelMaterial {
    match mat {
        ModelMaterial::Standard(h) => {
            if let Some(mut m) = ctx.materials.get(h).cloned() {
                scorch_textured_material(&mut m);
                ModelMaterial::Standard(ctx.materials.add(m))
            } else {
                mat.clone()
            }
        }
        ModelMaterial::Enhanced(h) => {
            if let Some(mut m) = ctx.q3_materials.get(h).cloned() {
                scorch_textured_material(&mut m.base);
                ModelMaterial::Enhanced(ctx.q3_materials.add(m))
            } else {
                mat.clone()
            }
        }
    }
}

impl StockMd3VehicleModel {
    pub(in crate::render::vehicles) fn load_for_paths(
        paths: &ResolvedVehicleRenderPaths<'_>,
        spec: &DynamicVehicleSpec,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let vfs = ctx.vfs?;
        if let Some(legacy) = paths.legacy_stock_type {
            return match legacy {
                VehicleType::Tank => Self::load_churchill(
                    vfs,
                    is_axis,
                    destroyed,
                    paths.stock_rig_hull,
                    paths.stock_rig_turret,
                    ctx,
                ),
                VehicleType::TransportTruck => {
                    Self::load_blitz(vfs, destroyed, paths.stock_rig_hull, ctx)
                }
            };
        }
        let hull_path = paths.custom_md3_hull?;
        Self::load_custom_md3(
            vfs,
            hull_path,
            paths.custom_md3_turret,
            spec,
            is_axis,
            destroyed,
            ctx,
        )
    }

    fn load_custom_md3(
        vfs: &etgold_vfs::Vfs,
        hull_path: &str,
        turret_path: Option<&str>,
        spec: &DynamicVehicleSpec,
        is_axis: bool,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_md3 = Md3Model::load_from_vfs(vfs, hull_path).ok()?;
        let raw_hull_parts: Vec<_> = md3_parts_q3_custom(&hull_md3, 0, None, None, ctx);
        let hull_parts: Vec<StockSurfacePart> = raw_hull_parts
            .into_iter()
            .map(|(_, mesh, material)| {
                let material = if destroyed {
                    scorch_model_material(&material, ctx)
                } else {
                    material
                };
                StockSurfacePart {
                    mesh,
                    material,
                    track_anim: None,
                    casts_shadow: true,
                }
            })
            .collect();
        if hull_parts.is_empty() {
            return None;
        }
        let tag_turret = hull_md3
            .tag("tag_turret", 0)
            .map_or(spec.turret_pivot_local, |t| t.origin);
        let turret_pivot_bevy = et_to_bevy_pos(tag_turret);
        let turret_md3 = turret_path.and_then(|tp| Md3Model::load_from_vfs(vfs, tp).ok());
        let raw_turret_parts: Vec<_> = turret_md3
            .as_ref()
            .map(|m| md3_parts_q3_custom(m, 0, None, None, ctx))
            .unwrap_or_default();
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = raw_turret_parts
            .into_iter()
            .map(|(_, mesh, mat)| {
                let mat = if destroyed {
                    scorch_model_material(&mat, ctx)
                } else {
                    mat
                };
                (mesh, mat)
            })
            .collect();
        // Top MG nest (`mg42nestbase` + `mg42nest` + `mg42` / `browning`): prefer `tag_player` on
        // the turret when present, else `tag_player` on the hull (casemate tank destroyer like the
        // stock W:ET Jagdpanther whose cupola sits on the roof hatch instead of the front gun
        // mantlet), falling back to `[weapons.top_mg] pivot_offset`.
        let mg = if !destroyed && spec.top_mg_damage > 0 {
            StockMgNest::load(vfs, is_axis, ctx)
        } else {
            StockMgNest::default()
        };
        let turret_tag_player = turret_md3
            .as_ref()
            .and_then(|m| m.tag("tag_player", 0))
            .map(|t| t.origin);
        let hull_tag_player = hull_md3.tag("tag_player", 0).map(|t| t.origin);
        let spec_mg_on_hull = spec
            .seats
            .iter()
            .find(|s| s.role == etgold_physics::SeatRole::Gunner)
            .is_some_and(|s| !s.attached_to_turret);
        let (mg_on_hull, mg_base_et, mg_nest_pivot_et) = if let Some(tp) = turret_tag_player {
            (false, tp, tp + mg.nest_tag)
        } else if let Some(tp) = hull_tag_player {
            (true, tp, tp + mg.nest_tag)
        } else {
            let pivot = spec.top_mg_pivot_offset;
            (
                spec_mg_on_hull || turret_parts.is_empty(),
                pivot - mg.nest_tag,
                pivot,
            )
        };
        tracing::info!(
            %hull_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            mg_surfs = mg.gun_parts.len(),
            mg_on_hull,
            "loaded custom .md3 vehicle model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: Vec3::ZERO,
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts: mg.base_parts,
            mg_base_offset_bevy: et_to_bevy_pos(mg_base_et),
            mg_nest_parts: mg.nest_parts,
            mg_nest_pivot_bevy: et_to_bevy_pos(mg_nest_pivot_et),
            mg_gun_parts: mg.gun_parts,
            mg_gun_pivot_bevy: et_to_bevy_pos(mg.gun_tag),
            mg_on_hull,
            full_turret: !spec_mg_on_hull && spec.turret_slew_deg_per_sec > 0.0,
            wheels: [None, None, None, None],
        })
    }

    /// Articulated stock Churchill; `hull_override` / `turret_override` are the definition's team
    /// (or wreck) `.md3` paths (identical to the stock ones for the built-in `tank`).
    fn load_churchill(
        vfs: &etgold_vfs::Vfs,
        is_axis: bool,
        destroyed: bool,
        hull_override: Option<&str>,
        turret_override: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let hull_path = hull_override.unwrap_or(match (is_axis, destroyed) {
            (true, false) => CHURCHILL_HULL_AXIS,
            (true, true) => CHURCHILL_BROKEN_AXIS,
            (false, false) => CHURCHILL_HULL_ALLIES,
            (false, true) => CHURCHILL_BROKEN_ALLIES,
        });
        let hull_md3 = Md3Model::load_from_vfs(vfs, hull_path)
            .or_else(|_| {
                Md3Model::load_from_vfs(
                    vfs,
                    if destroyed {
                        CHURCHILL_BROKEN_ALLIES
                    } else {
                        CHURCHILL_HULL_ALLIES
                    },
                )
            })
            .ok()?;

        let tag_turret = hull_md3
            .tag("tag_turret", 0)
            .map_or(CHURCHILL_TAG_TURRET_FALLBACK, |t| t.origin);
        let turret_pivot_bevy = et_to_bevy_pos(tag_turret + CHURCHILL_GROUND_OFFSET_ET);

        let track_fwd = model_material_q3(ctx, TRACK_SHADER_FWD);
        let track_back = model_material_q3(ctx, TRACK_SHADER_BACK);
        let wheel_fwd = model_material_q3(ctx, WHEEL_SHADER_FWD);
        let wheel_back = model_material_q3(ctx, WHEEL_SHADER_BACK);

        let raw_hull_parts = md3_parts_q3_custom(&hull_md3, 0, None, None, ctx);
        let mut hull_parts = Vec::new();
        for (surf_idx, mesh, material) in raw_hull_parts {
            let sname = hull_md3
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str())
                .to_ascii_lowercase();
            let track_anim = if !destroyed && sname.contains("tracks") {
                let left = sname.ends_with("-l") || sname.contains("left");
                track_fwd
                    .clone()
                    .zip(track_back.clone())
                    .map(|(f, b)| (left, f, b))
            } else if !destroyed && sname.contains("cogwheels") {
                let left = sname.ends_with("-l") || sname.contains("left");
                wheel_fwd
                    .clone()
                    .zip(wheel_back.clone())
                    .map(|(f, b)| (left, f, b))
            } else {
                None
            };
            let material = if destroyed {
                scorch_model_material(&material, ctx)
            } else {
                material
            };
            let casts_shadow = !sname.contains("cogwheels");
            hull_parts.push(StockSurfacePart {
                mesh,
                material,
                track_anim,
                casts_shadow,
            });
        }
        if hull_parts.is_empty() {
            return None;
        }

        let turret_path = turret_override.unwrap_or(if is_axis {
            CHURCHILL_TURRET_AXIS
        } else {
            CHURCHILL_TURRET_ALLIES
        });
        let turret_md3 = Md3Model::load_from_vfs(vfs, turret_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, CHURCHILL_TURRET_ALLIES))
            .ok();
        let raw_turret_parts: Vec<_> = turret_md3
            .as_ref()
            .map(|m| md3_parts_q3_custom(m, 0, None, None, ctx))
            .unwrap_or_default();
        let turret_parts: Vec<(Handle<Mesh>, ModelMaterial)> = raw_turret_parts
            .into_iter()
            .map(|(_, mesh, mat)| {
                let mat = if destroyed {
                    scorch_model_material(&mat, ctx)
                } else {
                    mat
                };
                (mesh, mat)
            })
            .collect();

        // Destroyed Churchill wreck displays the scorched broken hull with its charred turret
        // blown askew off the turret ring (no active MG nest).
        if destroyed {
            tracing::info!(
                %hull_path,
                parts = hull_parts.len(),
                turret_surfs = turret_parts.len(),
                "loaded scorched W:ET tank wreck"
            );
            return Some(Self {
                hull_parts,
                hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
                turret_parts,
                turret_pivot_bevy,
                mg_base_parts: Vec::new(),
                mg_base_offset_bevy: Vec3::ZERO,
                mg_nest_parts: Vec::new(),
                mg_nest_pivot_bevy: Vec3::ZERO,
                mg_gun_parts: Vec::new(),
                mg_gun_pivot_bevy: Vec3::ZERO,
                mg_on_hull: false,
                full_turret: true,
                wheels: [None, None, None, None],
            });
        }

        let tag_player = turret_md3
            .as_ref()
            .and_then(|m| m.tag("tag_player", 0))
            .map_or(CHURCHILL_TAG_PLAYER_FALLBACK, |t| t.origin);

        // Top-mounted MG nest (`mg42nestbase` + `mg42nest` + `mg42` / `browning`).
        let mg = StockMgNest::load(vfs, is_axis, ctx);

        tracing::info!(
            %hull_path,
            %turret_path,
            gun_path = mg.gun_path,
            hull_surfs = hull_parts.len(),
            turret_surfs = turret_parts.len(),
            "loaded original W:ET Churchill tank model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(CHURCHILL_GROUND_OFFSET_ET),
            turret_parts,
            turret_pivot_bevy,
            mg_base_parts: mg.base_parts,
            mg_base_offset_bevy: et_to_bevy_pos(tag_player),
            mg_nest_parts: mg.nest_parts,
            mg_nest_pivot_bevy: et_to_bevy_pos(tag_player + mg.nest_tag),
            mg_gun_parts: mg.gun_parts,
            mg_gun_pivot_bevy: et_to_bevy_pos(mg.gun_tag),
            mg_on_hull: false,
            full_turret: true,
            wheels: [None, None, None, None],
        })
    }

    /// Articulated stock Opel Blitz; `body_override` is the definition's team (or wreck) body
    /// `.md3` (e.g. the flatbed `blitzbody2.md3` of the Allied truck).
    fn load_blitz(
        vfs: &etgold_vfs::Vfs,
        destroyed: bool,
        body_override: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let body_path = body_override.unwrap_or(if destroyed {
            BLITZ_DAMAGED_MODEL
        } else {
            BLITZ_BODY_MODEL
        });
        let body_md3 = Md3Model::load_from_vfs(vfs, body_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, BLITZ_BODY_MODEL))
            .ok()?;

        // Original `blitz_sd_windows` is an opaque envmap+diffuse shader because 2003 W:ET never
        // had a seated driver or cab interior. Swap it to translucent tinted automotive glass on
        // intact trucks (and omit shattered glass on destroyed wrecks), then add the cab interior
        // (`blitz_cab_interior.glb`: liner, dash, gauges, steering wheel, controls, bench seat) so
        // a seated driver is clearly visible through the windshield and side windows.
        let glass_mat = (!destroyed).then(|| {
            ModelMaterial::Enhanced(ctx.q3_materials.add(plain_q3_material(
                StandardMaterial {
                    // Subtle WWII automotive glass tint with restrained specular reflectance so
                    // HDR sky IBL doesn't wash out the cab interior or seated driver while still
                    // catching a crisp grazing glass sheen from outside and inside.
                    base_color: Color::srgba(0.32, 0.44, 0.48, 0.13),
                    perceptual_roughness: 0.10,
                    metallic: 0.0,
                    reflectance: 0.18,
                    alpha_mode: AlphaMode::Blend,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                },
                ctx.settings,
            )))
        });

        let mut hull_parts: Vec<StockSurfacePart> = Vec::new();
        let mut window_parts: Vec<StockSurfacePart> = Vec::new();
        let mut cab_liner_eval: Option<EvaluatedMesh> = None;

        let raw_body_parts = md3_parts_q3_custom(&body_md3, 0, None, None, ctx);
        for (surf_idx, mesh, material) in raw_body_parts {
            let surf_name = body_md3
                .surfaces
                .get(surf_idx)
                .map_or("", |s| s.name.as_str());
            if surf_name.eq_ignore_ascii_case("windows") {
                if let Some(glass) = &glass_mat {
                    window_parts.push(StockSurfacePart {
                        mesh,
                        material: glass.clone(),
                        track_anim: None,
                        casts_shadow: false,
                    });
                }
                continue;
            }
            if destroyed
                && surf_name.eq_ignore_ascii_case("cab")
                && let Ok(eval) = body_md3.evaluate_surface(surf_idx, 0, 0, 0.0)
            {
                cab_liner_eval = build_blitz_cab_liner(&eval);
            }
            let material = if destroyed {
                scorch_model_material(&material, ctx)
            } else {
                material
            };
            hull_parts.push(StockSurfacePart {
                mesh,
                material,
                track_anim: None,
                casts_shadow: true,
            });
        }
        if hull_parts.is_empty() {
            return None;
        }

        append_blitz_cab_interior(&mut hull_parts, cab_liner_eval.as_ref(), destroyed, ctx);
        hull_parts.extend(window_parts);

        let tag_wfront = body_md3
            .tag("tag_wfront", 0)
            .map_or(BLITZ_TAG_WFRONT_FALLBACK, |t| t.origin);
        let tag_wback = body_md3
            .tag("tag_wback", 0)
            .map_or(BLITZ_TAG_WBACK_FALLBACK, |t| t.origin);

        let (fl, fr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_FRONT_MODEL,
            tag_wfront + BLITZ_CENTER_OFFSET_ET,
            destroyed,
            ctx,
        );
        let (rl, rr) = load_split_wheel_axle(
            vfs,
            BLITZ_WHEELS_BACK_MODEL,
            tag_wback + BLITZ_CENTER_OFFSET_ET,
            destroyed,
            ctx,
        );

        tracing::info!(
            %body_path,
            hull_surfs = hull_parts.len(),
            "loaded original W:ET Opel Blitz truck model"
        );
        Some(Self {
            hull_parts,
            hull_offset_bevy: et_to_bevy_pos(BLITZ_CENTER_OFFSET_ET),
            turret_parts: Vec::new(),
            turret_pivot_bevy: Vec3::ZERO,
            mg_base_parts: Vec::new(),
            mg_base_offset_bevy: Vec3::ZERO,
            mg_nest_parts: Vec::new(),
            mg_nest_pivot_bevy: Vec3::ZERO,
            mg_gun_parts: Vec::new(),
            mg_gun_pivot_bevy: Vec3::ZERO,
            mg_on_hull: false,
            full_turret: false,
            wheels: [fl, fr, rl, rr],
        })
    }
}

/// Stock W:ET top-MG nest parts (`mg42nestbase` + `mg42nest` + `mg42` / `browning`).
#[derive(Default)]
struct StockMgNest {
    base_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// `tag_mg42nest` on the base: nest yaw pivot relative to the base origin (ET Z-up).
    nest_tag: glam::Vec3,
    nest_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    /// `tag_mg42` on the nest: gun pitch pivot relative to the nest pivot (ET Z-up).
    gun_tag: glam::Vec3,
    gun_parts: Vec<(Handle<Mesh>, ModelMaterial)>,
    gun_path: &'static str,
}

impl StockMgNest {
    fn load(vfs: &etgold_vfs::Vfs, is_axis: bool, ctx: &mut Q3ModelAssetCtx<'_>) -> Self {
        let base_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_BASE_MODEL).ok();
        let nest_tag = base_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42nest", 0))
            .map_or(MG42_NEST_TAG_FALLBACK, |t| t.origin);
        let base_parts = md3_mesh_parts(base_md3.as_ref(), ctx);

        let nest_md3 = Md3Model::load_from_vfs(vfs, TANK_MG_NEST_MODEL).ok();
        let gun_tag = nest_md3
            .as_ref()
            .and_then(|m| m.tag("tag_mg42", 0))
            .map_or(MG42_GUN_TAG_FALLBACK, |t| t.origin);
        let nest_parts = md3_mesh_parts(nest_md3.as_ref(), ctx);

        let gun_path = if is_axis {
            TANK_MG_AXIS_GUN_MODEL
        } else {
            TANK_MG_ALLIES_GUN_MODEL
        };
        let gun_md3 = Md3Model::load_from_vfs(vfs, gun_path)
            .or_else(|_| Md3Model::load_from_vfs(vfs, TANK_MG_AXIS_GUN_MODEL))
            .ok();
        let gun_parts = md3_mesh_parts(gun_md3.as_ref(), ctx);

        Self {
            base_parts,
            nest_tag,
            nest_parts,
            gun_tag,
            gun_parts,
            gun_path,
        }
    }
}

/// Frame-0 meshes and Q3 materials of an optional `.md3`.
fn md3_mesh_parts(
    md3: Option<&Md3Model>,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Vec<(Handle<Mesh>, ModelMaterial)> {
    md3.map(|m| {
        md3_parts_q3_custom(m, 0, None, None, ctx)
            .into_iter()
            .map(|(_, mesh, mat)| (mesh, mat))
            .collect()
    })
    .unwrap_or_default()
}

/// Split a dual-wheel Opel Blitz axle `.md3` (`blitzwheelsf.md3` / `blitzwheelsb.md3`) across
/// `et_y = 0` into independent left (`y > 0`) and right (`y <= 0`) wheel meshes re-centered on
/// their respective wheel hubs so front wheels can steer and spin independently.
fn load_split_wheel_axle(
    vfs: &etgold_vfs::Vfs,
    path: &str,
    axle_origin_et: glam::Vec3,
    destroyed: bool,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> (Option<StockWheelPart>, Option<StockWheelPart>) {
    let Ok(md3) = Md3Model::load_from_vfs(vfs, path) else {
        return (None, None);
    };
    let mut left_surfs: Vec<(EvaluatedMesh, ModelMaterial)> = Vec::new();
    let mut right_surfs: Vec<(EvaluatedMesh, ModelMaterial)> = Vec::new();

    for idx in 0..md3.surfaces.len() {
        let Ok(eval) = md3.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let Some(shader) = md3.resolve_shader(idx, None) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, shader) else {
            continue;
        };
        let material = if destroyed {
            scorch_model_material(&material, ctx)
        } else {
            material
        };
        let (l_mesh, r_mesh) = split_evaluated_mesh_by_y(&eval);
        if !l_mesh.indices.is_empty() {
            left_surfs.push((l_mesh, material.clone()));
        }
        if !r_mesh.indices.is_empty() {
            right_surfs.push((r_mesh, material));
        }
    }

    let build_side = |surfs: Vec<(EvaluatedMesh, ModelMaterial)>,
                      ctx: &mut Q3ModelAssetCtx<'_>|
     -> Option<StockWheelPart> {
        if surfs.is_empty() {
            return None;
        }
        let mut lo = glam::Vec3::splat(f32::INFINITY);
        let mut hi = glam::Vec3::splat(f32::NEG_INFINITY);
        for (eval, _) in &surfs {
            for &p in &eval.positions {
                lo = lo.min(p);
                hi = hi.max(p);
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            return None;
        }
        let center = (lo + hi) * 0.5;
        let surfaces = surfs
            .into_iter()
            .map(|(mut eval, mat)| {
                for p in &mut eval.positions {
                    *p -= center;
                }
                let needs_tangents = mat.needs_tangents(ctx.materials, ctx.q3_materials);
                let mesh = evaluated_static_mesh_to_bevy_mesh(&eval, needs_tangents);
                (ctx.meshes.add(mesh), mat)
            })
            .collect();
        Some(StockWheelPart {
            pivot_bevy: et_to_bevy_pos(axle_origin_et + center),
            surfaces,
        })
    };

    let left = build_side(left_surfs, ctx);
    let right = build_side(right_surfs, ctx);
    (left, right)
}

/// Partition an evaluated ET-space mesh into `y > 0` (left) and `y <= 0` (right) triangles.
fn split_evaluated_mesh_by_y(eval: &EvaluatedMesh) -> (EvaluatedMesh, EvaluatedMesh) {
    let mut left = EvaluatedMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    let mut right = EvaluatedMesh {
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
    };
    let mut l_map: HashMap<u32, u32> = HashMap::new();
    let mut r_map: HashMap<u32, u32> = HashMap::new();

    for tri in eval.indices.as_chunks::<3>().0 {
        let i0 = tri[0] as usize;
        let i1 = tri[1] as usize;
        let i2 = tri[2] as usize;
        if i0 >= eval.positions.len() || i1 >= eval.positions.len() || i2 >= eval.positions.len() {
            continue;
        }
        let avg_y = (eval.positions[i0].y + eval.positions[i1].y + eval.positions[i2].y) / 3.0;
        let (dst, map) = if avg_y > 0.0 {
            (&mut left, &mut l_map)
        } else {
            (&mut right, &mut r_map)
        };
        for &src in tri {
            let new_idx = *map.entry(src).or_insert_with(|| {
                let id = dst.positions.len() as u32;
                let s = src as usize;
                dst.positions.push(eval.positions[s]);
                dst.normals
                    .push(eval.normals.get(s).copied().unwrap_or(glam::Vec3::Z));
                dst.uvs.push(eval.uvs.get(s).copied().unwrap_or_default());
                id
            });
            dst.indices.push(new_idx);
        }
    }

    (left, right)
}
