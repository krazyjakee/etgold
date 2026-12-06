use std::collections::HashMap;

use bevy::prelude::*;
use etgold_physics::{DynamicVehicleSpec, VehicleDefinition, VehicleRenderDef};

use super::stock_md3::scorch_textured_material;
use crate::render::coords::et_to_bevy_pos;
use crate::render::egw_world::read_glb_scene;
use crate::render::material::{Q3EnhancedMaterial, plain_q3_material};
use crate::render::models::{
    Q3ModelAssetCtx, build_glb_standard_material, decode_glb_texture,
    glb_primitive_to_bevy_mesh_with_tangents,
};
use crate::render::vehicles::articulation::VehicleGlbLod;

/// Articulation group a glTF vehicle primitive belongs to (by its node name).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::render::vehicles) enum RigGroup {
    Hull,
    Turret,
    Barrel,
    TopMg,
    TrackLeft,
    TrackRight,
    Wheel { index: usize, steerable: bool },
}

/// Classify a glTF node name against a [`VehicleRenderDef`]'s declared articulation node names
/// (falling back to canonical `"turret"`, `"barrel"`, `"top_mg_mount"`, `"wheel_fl/fr/rl/rr"`).
pub(in crate::render::vehicles) fn classify_glb_node(
    node_name: &str,
    render: &VehicleRenderDef,
) -> RigGroup {
    let turret_name = render.turret_node.as_deref().unwrap_or("turret");
    if node_name.eq_ignore_ascii_case(turret_name) {
        return RigGroup::Turret;
    }
    let barrel_name = render.barrel_node.as_deref().unwrap_or("barrel");
    if node_name.eq_ignore_ascii_case(barrel_name) {
        return RigGroup::Barrel;
    }
    let top_mg_name = render.top_mg_node.as_deref().unwrap_or("top_mg_mount");
    if node_name.eq_ignore_ascii_case(top_mg_name) {
        return RigGroup::TopMg;
    }
    if !render.wheel_nodes.is_empty() {
        if let Some(index) = render
            .wheel_nodes
            .iter()
            .position(|w| w.eq_ignore_ascii_case(node_name))
        {
            let steerable = render
                .steerable_wheel_nodes
                .iter()
                .any(|s| s.eq_ignore_ascii_case(node_name));
            return RigGroup::Wheel { index, steerable };
        }
    } else {
        match node_name.to_ascii_lowercase().as_str() {
            "wheel_fl" => {
                return RigGroup::Wheel {
                    index: 0,
                    steerable: true,
                };
            }
            "wheel_fr" => {
                return RigGroup::Wheel {
                    index: 1,
                    steerable: true,
                };
            }
            "wheel_rl" => {
                return RigGroup::Wheel {
                    index: 2,
                    steerable: false,
                };
            }
            "wheel_rr" => {
                return RigGroup::Wheel {
                    index: 3,
                    steerable: false,
                };
            }
            _ => {}
        }
    }
    if render
        .track_nodes
        .iter()
        .any(|t| t.eq_ignore_ascii_case(node_name))
    {
        let lower = node_name.to_ascii_lowercase();
        let left_side = lower.contains("left") || lower.ends_with("_l") || lower.ends_with("-l");
        return if left_side {
            RigGroup::TrackLeft
        } else {
            RigGroup::TrackRight
        };
    }
    RigGroup::Hull
}

/// One mesh of a glTF vehicle model, re-centred on its articulation pivot.
#[derive(Debug, Clone)]
pub(in crate::render::vehicles) struct GlbRigPart {
    pub(in crate::render::vehicles) group: RigGroup,
    pub(in crate::render::vehicles) mesh: Handle<Mesh>,
    pub(in crate::render::vehicles) material: Handle<Q3EnhancedMaterial>,
    /// Painted body panel (team tint / wreck swap).
    pub(in crate::render::vehicles) body: bool,
}

/// One articulated wheel hub extracted from a glTF vehicle model.
#[derive(Debug, Clone, Copy, Default)]
pub(in crate::render::vehicles) struct GlbWheelPivot {
    pub(in crate::render::vehicles) pivot_bevy: Option<Vec3>,
    pub(in crate::render::vehicles) steerable: bool,
}

/// A glTF vehicle model split into articulated parts.
#[derive(Debug, Clone, Default)]
pub(in crate::render::vehicles) struct VehicleGlbModel {
    pub(in crate::render::vehicles) parts: Vec<GlbRigPart>,
    /// Wheel pivots (Bevy Y-up, model space) indexed by `RigGroup::Wheel { index, .. }`.
    pub(in crate::render::vehicles) wheel_pivots: Vec<GlbWheelPivot>,
}

/// Stock texture for a glTF material named with a Q3 shader / texture path (`textures/...`,
/// `models/...`): the shader's first image stage, else the name itself as a texture path.
fn vehicle_q3_named_texture(
    m: &etgold_models::GlbMaterial,
    ctx: &mut Q3ModelAssetCtx<'_>,
) -> Option<Handle<Image>> {
    let name = m
        .name
        .as_deref()
        .map(str::trim)
        .filter(|n| crate::render::egw_world::stock::is_q3_material_name(n))?;
    let vfs = ctx.vfs?;
    let path = ctx
        .shaders
        .and_then(|shaders| crate::render::egw_world::stock::shader_image_path(shaders, name))
        .unwrap_or_else(|| name.to_owned());
    ctx.textures.load_diffuse_if_present(
        vfs,
        ctx.images,
        &path,
        false,
        crate::render::image_quality::TextureLoadFlags::default(),
    )
}

impl VehicleGlbModel {
    /// Load a glTF vehicle model. Materials named with a stock Q3 texture path or carrying
    /// embedded textures (or non-opaque alpha) build glTF-correct PBR materials (linear
    /// `baseColorFactor` x texture), scorched at load time when `destroyed`; plain untextured
    /// opaque materials keep the legacy factor-only look and `_body` / `_armor` team swap.
    pub(in crate::render::vehicles) fn load_for_def(
        vfs: &etgold_vfs::Vfs,
        path: &str,
        def: &VehicleDefinition,
        spec: &DynamicVehicleSpec,
        lod: VehicleGlbLod,
        destroyed: bool,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<Self> {
        let scene = read_glb_scene(vfs, path)?;
        let mut decoded = HashMap::new();
        let mut mats: Vec<(Handle<Q3EnhancedMaterial>, bool, bool, bool)> =
            Vec::with_capacity(scene.materials.len());
        for m in &scene.materials {
            let q3_texture = vehicle_q3_named_texture(m, ctx);
            let has_embedded_texture = [
                m.base_color_texture,
                m.metallic_roughness_texture,
                m.normal_texture,
                m.occlusion_texture,
                m.emissive_texture,
            ]
            .iter()
            .any(Option::is_some);
            let full_pbr = q3_texture.is_some()
                || has_embedded_texture
                || m.alpha_mode != etgold_models::GlbAlphaMode::Opaque;
            if !full_pbr {
                let body = m
                    .name
                    .as_deref()
                    .is_some_and(|n| n.ends_with("_armor") || n.ends_with("_body"));
                let (mut std_mat, _) = build_glb_standard_material(m, |_, _| None);
                if destroyed && !body {
                    scorch_textured_material(&mut std_mat);
                }
                let q3_mat = ctx
                    .q3_materials
                    .add(plain_q3_material(std_mat, ctx.settings));
                mats.push((q3_mat, body, false, false));
                continue;
            }
            let (mut std_mat, has_normal) = build_glb_standard_material(m, |tex_ref, role| {
                decode_glb_texture(&scene, tex_ref, role, &mut decoded, ctx)
            });
            if let Some(texture) = q3_texture {
                std_mat.base_color_texture = Some(texture);
            }
            let is_glass = std_mat.alpha_mode == AlphaMode::Blend;
            if !is_glass && destroyed {
                scorch_textured_material(&mut std_mat);
            }
            let q3_mat = ctx
                .q3_materials
                .add(plain_q3_material(std_mat, ctx.settings));
            mats.push((q3_mat, false, has_normal, is_glass));
        }
        let default_mat = ctx.q3_materials.add(plain_q3_material(
            StandardMaterial {
                perceptual_roughness: 0.85,
                reflectance: 0.12,
                ..default()
            },
            ctx.settings,
        ));
        let mg_on_turret = spec.turret_slew_deg_per_sec > 0.0
            && spec
                .seats
                .iter()
                .find(|s| s.role == etgold_physics::SeatRole::Gunner)
                .is_none_or(|s| s.attached_to_turret);
        let turret_pivot = spec.turret_pivot_local;
        let mg_pivot = if mg_on_turret {
            turret_pivot + spec.top_mg_pivot_offset
        } else {
            spec.top_mg_pivot_offset
        };
        let mut model = Self::default();
        for prim in &scene.primitives {
            let group = classify_glb_node(prim.node_name.as_deref().unwrap_or(""), &def.render);
            let pivot = match group {
                RigGroup::Hull | RigGroup::TrackLeft | RigGroup::TrackRight => glam::Vec3::ZERO,
                RigGroup::Turret | RigGroup::Barrel => turret_pivot,
                RigGroup::TopMg => mg_pivot,
                RigGroup::Wheel { index, steerable } => {
                    let (lo, hi) = prim.positions.iter().fold(
                        (glam::Vec3::splat(f32::MAX), glam::Vec3::splat(f32::MIN)),
                        |(lo, hi), p| (lo.min(*p), hi.max(*p)),
                    );
                    let center = if lo.is_finite() && hi.is_finite() {
                        (lo + hi) * 0.5
                    } else {
                        glam::Vec3::ZERO
                    };
                    if model.wheel_pivots.len() <= index {
                        model
                            .wheel_pivots
                            .resize(index + 1, GlbWheelPivot::default());
                    }
                    model.wheel_pivots[index] = GlbWheelPivot {
                        pivot_bevy: Some(et_to_bevy_pos(center)),
                        steerable,
                    };
                    center
                }
            };
            let mut local = prim.clone();
            for p in &mut local.positions {
                *p -= pivot;
            }
            let (material, body, has_normal, is_glass) = prim
                .material
                .and_then(|i| mats.get(i).cloned())
                .unwrap_or_else(|| (default_mat.clone(), false, false, false));
            // Omit windshields / glass panes on destroyed wrecks so windows read as blown out.
            if destroyed && is_glass {
                continue;
            }
            let mesh = ctx
                .meshes
                .add(glb_primitive_to_bevy_mesh_with_tangents(&local, has_normal));
            model.parts.push(GlbRigPart {
                group,
                mesh,
                material,
                body,
            });
        }
        tracing::info!(
            %path,
            vehicle = %def.name,
            ?lod,
            parts = model.parts.len(),
            wheels = model.wheel_pivots.len(),
            "loaded glTF vehicle model"
        );
        (!model.parts.is_empty()).then_some(model)
    }
}
