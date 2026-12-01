//! Spawning the Bevy hierarchy of a live entity visual.

use std::f32::consts::FRAC_PI_2;
use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_cgame::Team as CgTeam;
use etgold_models::TagPose;
use etgold_physics::STAND_MAXS;

use super::LiveEntity;
use super::anim::{MdsModelInstance, ModelFrameLerp, VertexModelInstance};
use super::assets::{LiveAssets, LiveModelParts, LiveVisual, model_parts_q3};
use super::effects::{
    MAX_CACHED_EFFECT_MATERIALS, beam_ribbon_mesh, quantize_rgb5, tint_beam_material,
};
use super::items::{cabinet_assets, resolve_stand_tag};
use crate::render::bsp_loader::PvsCluster;
use crate::render::characters::player_capsule_material;
use crate::render::flares::{FLARE_TEXTURE, corona_billboard_bundle};
use crate::render::gamemodels::ModelLods;
use crate::render::lighting::LightgridLit;
use crate::render::missing_model::{MARKER_WIDTH, spawn_missing_model_marker};
use crate::render::models::{
    ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh, mds_parts_q3, model_material_q3,
    tag_pose_to_bevy,
};
use crate::render::seasonal_props::{SeasonalProp, prop_fit_transform, spawn_seasonal_prop};
use crate::render::weapons::WeaponAssetCache;
use crate::render::{
    CharacterCache, et_to_bevy_pos, spawn_player_character, tag_transform_to_bevy,
};

/// Player placeholder radius (bbox is 36 units wide).
const PLAYER_RADIUS: f32 = 15.0;
/// Capsule cylinder length so the total height is 72 units (`mins.z = -24`, `maxs.z = 48`).
const PLAYER_CAPSULE_LENGTH: f32 = 72.0 - 2.0 * PLAYER_RADIUS;
/// Capsule center above the entity origin (`(48 + -24) / 2`).
const PLAYER_CENTER_HEIGHT: f32 = 12.0;

/// [`player_capsule_material`] cache key of `team`.
pub(super) const fn team_key(team: CgTeam) -> &'static str {
    match team {
        CgTeam::Axis => "axis",
        CgTeam::Allies => "allies",
        CgTeam::Spectator => "spectator",
        CgTeam::Free => "free",
    }
}

fn team_color(team: CgTeam) -> Color {
    match team {
        CgTeam::Axis => Color::srgb(0.70, 0.16, 0.12),
        CgTeam::Allies => Color::srgb(0.18, 0.34, 0.72),
        CgTeam::Spectator | CgTeam::Free => Color::srgb(0.5, 0.5, 0.5),
    }
}

/// Team capsule used when a character file cannot be loaded.
pub(super) fn character_fallback_team(char_path: &str) -> CgTeam {
    if char_path.contains("/axis/") {
        CgTeam::Axis
    } else {
        CgTeam::Allies
    }
}

/// Spawns one child per surface of `surfaces` under `parent`; `true` if any receives lightgrid
/// lighting (its template is swapped for the shared lightgrid variant).
fn spawn_surfaces(
    commands: &mut Commands,
    ctx: &Q3ModelAssetCtx<'_>,
    parent: Entity,
    surfaces: &[(Handle<Mesh>, ModelMaterial)],
    local: Transform,
    shadow_caster: bool,
) -> bool {
    let mut any_lit = false;
    for (mesh, material) in surfaces {
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        any_lit |= lit;
        material.spawn_lightgrid_child(commands, mesh.clone(), local, parent, shadow_caster, lit);
    }
    any_lit
}

/// Spawns `parts` under `root` at `local`: one child per surface, or one level entity per LOD
/// driven by [`ModelLods`] (`render::gamemodels::update_model_lods_system`). Lit surfaces carry
/// their template and share one [`LightgridLit`] on `root`. A model that failed to load gets
/// the "ERROR" marker (#27). Returns `false` when the model loaded but has no drawable surface.
pub(super) fn spawn_model_children(
    commands: &mut Commands,
    root: Entity,
    ctx: &mut Q3ModelAssetCtx<'_>,
    parts: &LiveModelParts,
    local: Transform,
    root_scale: Vec3,
    shadow_caster: bool,
) -> bool {
    if parts.missing {
        spawn_missing_model_marker(commands, ctx, root, local, MARKER_WIDTH);
        return true;
    }
    let Some(first) = parts.lods.first().filter(|lod| !lod.is_empty()) else {
        return false;
    };
    let mut any_lit = false;
    if parts.lods.len() < 2 {
        any_lit = spawn_surfaces(commands, ctx, root, first, local, shadow_caster);
    } else {
        let mut levels = Vec::with_capacity(parts.lods.len());
        for (lod, meshes) in parts.lods.iter().enumerate() {
            let visibility = if lod == 0 {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
            let level = commands
                .spawn((Transform::IDENTITY, visibility, ChildOf(root)))
                .id();
            any_lit |= spawn_surfaces(commands, ctx, level, meshes, local, shadow_caster);
            levels.push(level);
        }
        commands.entity(root).insert(ModelLods {
            levels,
            radius: parts.radius * root_scale.abs().max_element(),
            active: 0,
        });
    }
    if any_lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    true
}

/// Spawns a cabinet stand and up to `stock` supply packs placed on the stand's resolved tags
/// (`CG_Cabinet`, #380). Always spawns the stand even when supply art is missing, and bounds
/// spawned packs to the available tag poses.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_cabinet_parts(
    commands: &mut Commands,
    root: Entity,
    ctx: &mut Q3ModelAssetCtx<'_>,
    stand_parts: &LiveModelParts,
    item_parts: &LiveModelParts,
    tag_poses: &[Transform],
    stock: usize,
    root_scale: Vec3,
    shadow_caster: bool,
) -> usize {
    spawn_model_children(
        commands,
        root,
        ctx,
        stand_parts,
        Transform::IDENTITY,
        root_scale,
        shadow_caster,
    );
    if item_parts.lods.first().is_none_or(Vec::is_empty) {
        return 0;
    }
    let count = stock.min(tag_poses.len());
    let mut spawned = 0;
    for &local in &tag_poses[..count] {
        let slot = commands
            .spawn((local, Visibility::Inherited, ChildOf(root)))
            .id();
        if spawn_model_children(
            commands,
            slot,
            ctx,
            item_parts,
            Transform::IDENTITY,
            root_scale,
            shadow_caster,
        ) {
            spawned += 1;
        }
    }
    spawned
}

/// Conservative Bevy Y-up [`Aabb`](bevy::camera::primitives::Aabb) enclosing every finite ET-space
/// `(mins, maxs)` frame box (`None` when all frames are missing or degenerate, #356).
pub(super) fn union_et_frame_bounds(
    frames: impl IntoIterator<Item = (glam::Vec3, glam::Vec3)>,
) -> Option<bevy::camera::primitives::Aabb> {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for (f_min, f_max) in frames {
        if !f_min.is_finite() || !f_max.is_finite() {
            continue;
        }
        let p0 = et_to_bevy_pos(f_min);
        let p1 = et_to_bevy_pos(f_max);
        min = min.min(p0.min(p1));
        max = max.max(p0.max(p1));
    }
    if min.is_finite() && max.is_finite() && (max - min).length_squared() > 1e-6 {
        Some(bevy::camera::primitives::Aabb::from_min_max(min, max))
    } else {
        None
    }
}

/// Exact Bevy-space [`Aabb`](bevy::camera::primitives::Aabb) from a mesh's `ATTRIBUTE_POSITION`
/// vertices, used as a fallback when model frame bounds are degenerate (#356).
fn bevy_mesh_aabb(mesh: &Mesh) -> Option<bevy::camera::primitives::Aabb> {
    let bevy::mesh::VertexAttributeValues::Float32x3(positions) =
        mesh.attribute(Mesh::ATTRIBUTE_POSITION)?
    else {
        return None;
    };
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for &[x, y, z] in positions {
        let p = Vec3::new(x, y, z);
        if p.is_finite() {
            min = min.min(p);
            max = max.max(p);
        }
    }
    if min.is_finite() && max.is_finite() {
        Some(bevy::camera::primitives::Aabb::from_min_max(min, max))
    } else {
        None
    }
}

/// Spawns per-entity meshes of a multi-frame vertex model under `root` and inserts its
/// [`VertexModelInstance`]; `false` (spawning nothing) for single-frame or missing models,
/// which share the cached [`LiveModelParts`] instead.
#[allow(clippy::too_many_arguments)]
fn spawn_animated_model(
    commands: &mut Commands,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    root: Entity,
    path: &str,
    skin: Option<&str>,
    shader: Option<&str>,
    shadow_caster: bool,
) -> bool {
    let Some(vfs) = ctx.vfs else {
        return false;
    };
    let Some(model) = weapons.model(vfs, path).filter(|m| m.frames.len() > 1) else {
        return false;
    };
    let frame_aabb = union_et_frame_bounds(model.frames.iter().map(|f| (f.mins, f.maxs)));
    let skin_map = skin.and_then(|s| weapons.skin(vfs, s));
    let mut surfaces = Vec::with_capacity(model.surfaces.len());
    let mut any_lit = false;
    for idx in 0..model.surfaces.len() {
        let Some(surface_shader) = model.resolve_shader(idx, skin_map.as_deref()) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, shader.unwrap_or(surface_shader)) else {
            continue;
        };
        let Ok(eval) = model.evaluate_surface(idx, 0, 0, 0.0) else {
            continue;
        };
        let bevy_mesh = evaluated_mesh_to_bevy_mesh(&eval);
        let aabb = frame_aabb.or_else(|| bevy_mesh_aabb(&bevy_mesh));
        let mesh = ctx.meshes.add(bevy_mesh);
        let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
        any_lit |= lit;
        let child = material.spawn_lightgrid_child(
            commands,
            mesh.clone(),
            Transform::IDENTITY,
            root,
            shadow_caster,
            lit,
        );
        if let Some(aabb) = aabb {
            commands
                .entity(child)
                .insert((aabb, bevy::camera::visibility::NoAutoAabb));
        }
        surfaces.push((idx, mesh));
    }
    if surfaces.is_empty() {
        return false;
    }
    if any_lit {
        commands.entity(root).insert(LightgridLit::new());
    }
    commands.entity(root).insert(VertexModelInstance {
        model,
        surfaces,
        lerp: ModelFrameLerp::default(),
        last: None,
        positions: Vec::new(),
        normals: Vec::new(),
    });
    true
}

/// Draws the festive prop standing in for the stock model at `path` (#23-#25), fitted to that
/// model's frame-0 bounds and placed at `local`, when seasonal swaps are on. Returns `false`
/// (spawning nothing) when there is no swap, so the caller draws the stock model.
#[allow(clippy::too_many_arguments)]
fn spawn_seasonal_swap(
    commands: &mut Commands,
    assets: &LiveAssets,
    weapons: &mut WeaponAssetCache,
    ctx: &mut Q3ModelAssetCtx<'_>,
    root: Entity,
    path: &str,
    local: Transform,
    shadow_caster: bool,
) -> bool {
    let (Some(set), Some(prop)) = (
        assets.seasonal_props.as_deref(),
        SeasonalProp::for_model_path(path),
    ) else {
        return false;
    };
    let Some(fit) = ctx
        .vfs
        .and_then(|vfs| weapons.model(vfs, path))
        .and_then(|model| prop_fit_transform(&model, prop))
    else {
        return false;
    };
    let local = local.mul_transform(fit);
    spawn_seasonal_prop(commands, ctx, root, set, prop, local, shadow_caster)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_visual(
    commands: &mut Commands,
    assets: &mut LiveAssets,
    ctx: &mut Q3ModelAssetCtx<'_>,
    cache: &mut CharacterCache,
    weapons: &mut WeaponAssetCache,
    visual: &LiveVisual,
    entity_num: i32,
    transform: Transform,
    pvs: PvsCluster,
    shadow_caster: bool,
) -> Entity {
    let root = commands
        .spawn((
            Name::new(format!("LiveEntity_{entity_num}")),
            LiveEntity { entity_num },
            transform,
            Visibility::Inherited,
            pvs,
            crate::render::multiview::dynamic_scene_layers(),
        ))
        .id();

    let mut visual = visual;
    let fallback;
    let mut fallback_from_character = false;
    if let LiveVisual::Character {
        path,
        rank,
        undressed,
    } = visual
    {
        if spawn_player_character(
            commands, ctx, cache, root, path, entity_num, *rank, *undressed,
        ) {
            return root;
        }
        fallback = LiveVisual::Player(character_fallback_team(path));
        fallback_from_character = ctx.vfs.is_some();
        visual = &fallback;
    }

    match visual {
        LiveVisual::Character { .. } => {}
        LiveVisual::Player(team) => {
            let mesh = assets
                .player_mesh
                .get_or_insert_with(|| {
                    ctx.meshes
                        .add(Capsule3d::new(PLAYER_RADIUS, PLAYER_CAPSULE_LENGTH))
                })
                .clone();
            // One shared material per team (#206), lit through the capsule's own template.
            let material = player_capsule_material(ctx, team_key(*team), team_color(*team));
            material.spawn_child(
                commands,
                mesh,
                Transform::from_xyz(0.0, PLAYER_CENTER_HEIGHT, 0.0),
                root,
                true,
                Some(LightgridLit::new()),
            );
            // The capsule stands in for a `.char` that failed to load (#27): flag it just above
            // the standing bbox top.
            if fallback_from_character {
                let head = glam::Vec3::new(0.0, 0.0, STAND_MAXS.z + 4.0);
                let above_head = Transform::from_translation(et_to_bevy_pos(head));
                spawn_missing_model_marker(commands, ctx, root, above_head, MARKER_WIDTH);
            }
        }
        LiveVisual::Missile { path, skin, shader } => {
            let spawned = path.as_deref().is_some_and(|p| {
                let local = Transform::IDENTITY;
                spawn_seasonal_swap(commands, assets, weapons, ctx, root, p, local, false) || {
                    let parts = model_parts_q3(assets, weapons, ctx, p, skin.as_deref(), *shader);
                    spawn_model_children(commands, root, ctx, &parts, local, transform.scale, false)
                }
            });
            if !spawned {
                let mesh = assets
                    .missile_mesh
                    .get_or_insert_with(|| ctx.meshes.add(Sphere::new(2.0)))
                    .clone();
                let material = assets
                    .missile_fallback_material
                    .get_or_insert_with(|| {
                        ctx.materials.add(StandardMaterial {
                            base_color: Color::srgb(0.2, 0.2, 0.2),
                            emissive: LinearRgba::rgb(0.6, 0.35, 0.1),
                            ..default()
                        })
                    })
                    .clone();
                commands.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(material),
                    Transform::IDENTITY,
                    NotShadowCaster,
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Model {
            path,
            skin,
            shader,
            animated,
        } => {
            let (skin, shader) = (skin.as_deref(), shader.as_deref());
            let local = Transform::IDENTITY;
            // Static frame-0 entities share cached LOD meshes (`model_parts_q3`) instead of
            // allocating per-entity vertex buffers; only actively animated models allocate a
            // `VertexModelInstance` (#356).
            if !spawn_seasonal_swap(
                commands,
                assets,
                weapons,
                ctx,
                root,
                path,
                local,
                shadow_caster,
            ) && !(*animated
                && spawn_animated_model(
                    commands,
                    weapons,
                    ctx,
                    root,
                    path,
                    skin,
                    shader,
                    shadow_caster,
                ))
            {
                let parts = model_parts_q3(assets, weapons, ctx, path, skin, shader);
                let local = Transform::IDENTITY;
                let scale = transform.scale;
                spawn_model_children(commands, root, ctx, &parts, local, scale, shadow_caster);
            }
        }
        LiveVisual::MdsModel(path) => {
            if let Some(vfs) = ctx.vfs
                && let Some(model) = assets.mds_model(vfs, path)
            {
                let frame_aabb =
                    union_et_frame_bounds(model.frames.iter().map(|f| (f.mins, f.maxs)));
                let parts = mds_parts_q3(&model, 0, None, ctx);
                let mut surfaces = Vec::with_capacity(parts.len());
                let mut any_lit = false;
                for (surf_idx, mesh, material) in parts {
                    let lit = material.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    any_lit |= lit;
                    let child = material.spawn_lightgrid_child(
                        commands,
                        mesh.clone(),
                        Transform::IDENTITY,
                        root,
                        shadow_caster,
                        lit,
                    );
                    // Conservative multi-frame union AABB + `NoAutoAabb` keeps skinned `.mds`
                    // models from sticking on stale frame-0 bounds across poses (#356).
                    if let Some(aabb) =
                        frame_aabb.or_else(|| ctx.meshes.get(&mesh).and_then(bevy_mesh_aabb))
                    {
                        commands
                            .entity(child)
                            .insert((aabb, bevy::camera::visibility::NoAutoAabb));
                    }
                    surfaces.push((surf_idx, mesh));
                }
                if any_lit {
                    commands.entity(root).insert(LightgridLit::new());
                }
                if !surfaces.is_empty() {
                    commands
                        .entity(root)
                        .insert(MdsModelInstance::new(model, surfaces));
                }
            } else if ctx.vfs.is_some() {
                let local = Transform::IDENTITY;
                spawn_missing_model_marker(commands, ctx, root, local, MARKER_WIDTH);
            }
        }
        LiveVisual::OnStand {
            model,
            stand,
            stand_frame,
        } => {
            // `CG_PositionEntityOnTag(&ent, &stand, "tag_stand" / "tag_stand<frame>")`.
            let local = ctx
                .vfs
                .and_then(|vfs| weapons.model(vfs, stand))
                .and_then(|m| resolve_stand_tag(&m, *stand_frame))
                .map_or(Transform::IDENTITY, |tag| tag_transform_to_bevy(&tag));
            if !spawn_seasonal_swap(
                commands,
                assets,
                weapons,
                ctx,
                root,
                model,
                local,
                shadow_caster,
            ) {
                let parts = model_parts_q3(assets, weapons, ctx, model, None, None);
                let scale = transform.scale;
                spawn_model_children(commands, root, ctx, &parts, local, scale, shadow_caster);
            }
        }
        LiveVisual::Cabinet { health, stock } => {
            let (stand_path, item_path, tag_names) = cabinet_assets(*health);
            let stand_parts = model_parts_q3(assets, weapons, ctx, stand_path, None, None);
            let count = usize::from(*stock).min(tag_names.len());
            let item_parts = if count > 0 {
                model_parts_q3(assets, weapons, ctx, item_path, None, None)
            } else {
                Arc::default()
            };
            let mut tag_poses = Vec::with_capacity(count);
            if count > 0
                && item_parts.lods.first().is_some_and(|lod| !lod.is_empty())
                && let Some(vfs) = ctx.vfs
            {
                for &tag_name in &tag_names[..count] {
                    if let Some((origin, axis)) =
                        assets.tag_pose(vfs, stand_path, (0, 0, 0.0), tag_name)
                    {
                        tag_poses.push(tag_pose_to_bevy(&TagPose { origin, axis }));
                    }
                }
            }
            spawn_cabinet_parts(
                commands,
                root,
                ctx,
                &stand_parts,
                &item_parts,
                &tag_poses,
                count,
                transform.scale,
                shadow_caster,
            );
        }
        LiveVisual::Beam {
            shader,
            color_rgb,
            tile_u,
        } => {
            let mesh = assets
                .beam_meshes
                .entry(*tile_u)
                .or_insert_with(|| ctx.meshes.add(beam_ribbon_mesh(*tile_u)))
                .clone();
            let q_rgb = quantize_rgb5(*color_rgb);
            if let Some(shader_name) = shader.as_deref()
                && ctx.vfs.is_some()
            {
                if let Some(base_mat) = model_material_q3(ctx, shader_name) {
                    let mat = if q_rgb == [248, 248, 248] {
                        base_mat
                    } else {
                        let key = (shader_name.to_ascii_lowercase(), q_rgb);
                        if let Some(existing) = assets.beam_tinted_materials.get(&key) {
                            existing.clone()
                        } else {
                            let tinted = tint_beam_material(&base_mat, q_rgb, ctx);
                            if assets.beam_tinted_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                                assets.beam_tinted_materials.clear();
                            }
                            assets.beam_tinted_materials.insert(key, tinted.clone());
                            tinted
                        }
                    };
                    let lit = mat.receives_lightgrid(ctx.materials, ctx.q3_materials);
                    if lit {
                        commands.entity(root).insert(LightgridLit::new());
                    }
                    mat.spawn_lightgrid_child(
                        commands,
                        mesh,
                        Transform::IDENTITY,
                        root,
                        false,
                        lit,
                    );
                }
            } else {
                let mat = if let Some(existing) = assets.beam_materials.get(&q_rgb) {
                    existing.clone()
                } else {
                    let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
                    let handle = ctx.materials.add(StandardMaterial {
                        base_color: Color::srgba(r, g, b, 0.85),
                        emissive: LinearRgba::rgb(r * 2.5, g * 2.5, b * 2.5),
                        alpha_mode: AlphaMode::Add,
                        unlit: true,
                        cull_mode: None,
                        double_sided: true,
                        ..default()
                    });
                    if assets.beam_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                        assets.beam_materials.clear();
                    }
                    assets.beam_materials.insert(q_rgb, handle.clone());
                    handle
                };
                commands.spawn((
                    Mesh3d(mesh),
                    MeshMaterial3d(mat),
                    Transform::IDENTITY,
                    NotShadowCaster,
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Spotlight {
            color_rgb,
            radius_q,
            length_q,
            emit_light,
        } => {
            let cone_mesh = assets
                .spotlight_cone_mesh
                .get_or_insert_with(|| {
                    ctx.meshes.add(Cone {
                        radius: 1.0,
                        height: 1.0,
                    })
                })
                .clone();
            let q_rgb = quantize_rgb5(*color_rgb);
            let [r, g, b] = q_rgb.map(|c| f32::from(c) / 255.0);
            let radius = f32::from(*radius_q).max(16.0);
            let length = f32::from(*length_q).max(64.0);
            let mat = if let Some(existing) = assets.spotlight_materials.get(&q_rgb) {
                existing.clone()
            } else {
                let handle = ctx.materials.add(StandardMaterial {
                    base_color: Color::srgba(r, g, b, 0.18),
                    emissive: LinearRgba::rgb(r * 0.65, g * 0.65, b * 0.65),
                    alpha_mode: AlphaMode::Add,
                    unlit: true,
                    cull_mode: None,
                    double_sided: true,
                    ..default()
                });
                if assets.spotlight_materials.len() >= MAX_CACHED_EFFECT_MATERIALS {
                    assets.spotlight_materials.clear();
                }
                assets.spotlight_materials.insert(q_rgb, handle.clone());
                handle
            };
            // `Cone` apex is at +Y/2 and base at -Y/2; rotate so apex sits at origin and cone
            // opens along entity local +X (model forward).
            let cone_tf = Transform::from_xyz(length * 0.5, 0.0, 0.0)
                .with_rotation(Quat::from_rotation_z(FRAC_PI_2))
                .with_scale(Vec3::new(radius, length, radius));
            commands.spawn((
                Mesh3d(cone_mesh),
                MeshMaterial3d(mat),
                cone_tf,
                NotShadowCaster,
                ChildOf(root),
            ));
            if *emit_light {
                // Bevy `SpotLight` shines down local -Z; rotate so -Z aligns with local +X.
                let half_angle = (radius / length).atan().clamp(0.12, 1.2);
                commands.spawn((
                    SpotLight {
                        color: Color::srgb(r, g, b),
                        intensity: (length * length * 120.0).clamp(4_000_000.0, 120_000_000.0),
                        range: length * 1.25,
                        inner_angle: half_angle * 0.6,
                        outer_angle: half_angle,
                        shadow_maps_enabled: false,
                        affects_lightmapped_mesh_diffuse: true,
                        ..default()
                    },
                    Transform::from_rotation(Quat::from_rotation_y(-FRAC_PI_2)),
                    ChildOf(root),
                ));
            }
        }
        LiveVisual::Corona { color_rgb } => {
            // `CG_Corona`: the shared flare pipeline (`render/flares.rs`) sizes, cone-tests,
            // traces (`MASK_SOLID` + smoke), fades (`r_flareFade`) and gates it with
            // `cg_coronas` / `cg_coronafardist` from `root`'s pose and scale (#286). Spawned as a
            // root entity with `FlareFollowsParent(root)` instead of `ChildOf(root)` so
            // `TransformSystems::Propagate` does not double-transform the billboard (#372).
            let quad = assets
                .corona_quad_mesh
                .get_or_insert_with(|| ctx.meshes.add(Rectangle::new(2.0, 2.0)))
                .clone();
            let tex = assets
                .corona_texture
                .get_or_insert_with(|| {
                    if let Some(vfs) = ctx.vfs {
                        ctx.textures
                            .load_diffuse(vfs, ctx.images, FLARE_TEXTURE, true)
                            .0
                    } else {
                        ctx.textures.missing_fallback(ctx.images)
                    }
                })
                .clone();
            let color = Vec3::from_array(color_rgb.map(|c| f32::from(c) / 255.0));
            commands.spawn(corona_billboard_bundle(
                root,
                color,
                1.0,
                quad,
                &tex,
                &mut assets.corona_materials,
                ctx.materials,
            ));
        }
    }
    root
}
