use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_net::VehicleNetState;
use etgold_physics::{TRANSPORT_TRUCK_SPEC, VehicleType, shortest_deg_delta};

use super::super::articulation::{
    AnimatedTrackSurface, TrackMotion, VehicleArticulationTransforms, VehicleGlbLod,
};
use super::super::assets::{
    GlbLodBranch, GlbRigLods, RigGroup, SpawnedVehicleRig, StockMd3VehicleModel, VehicleGlbModel,
    VehicleVisualAssets,
};
use super::sync::VehicleVisualRoot;
use crate::render::coords::et_to_bevy_pos;

/// Spawn an articulated rig from the original W:ET `.md3` vehicle models (`pak0.pk3`).
pub(in crate::render::vehicles) fn spawn_stock_md3_vehicle_rig(
    commands: &mut Commands,
    model: &StockMd3VehicleModel,
    net: &VehicleNetState,
    vtype: VehicleType,
    xforms: &VehicleArticulationTransforms,
) -> SpawnedVehicleRig {
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();

    let hull_local = Transform::from_translation(model.hull_offset_bevy);
    let mut track_surfaces = Vec::new();
    for part in &model.hull_parts {
        let child = part.material.spawn_child(
            commands,
            part.mesh.clone(),
            hull_local,
            root,
            part.casts_shadow,
            None,
        );
        if let Some((left_side, ref fwd, ref back)) = part.track_anim {
            track_surfaces.push(AnimatedTrackSurface {
                entity: child,
                left_side,
                idle: part.material.clone(),
                forward: fwd.clone(),
                backward: back.clone(),
                current: TrackMotion::Idle,
            });
        }
    }

    let turret = (!model.turret_parts.is_empty()).then(|| {
        let turret_ent = commands
            .spawn((
                Transform {
                    translation: model.turret_pivot_bevy,
                    rotation: xforms.turret_local.rotation,
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(root),
            ))
            .id();
        for (mesh, mat) in &model.turret_parts {
            mat.spawn_child(
                commands,
                mesh.clone(),
                Transform::IDENTITY,
                turret_ent,
                true,
                None,
            );
        }
        // Stationary MG42 nest base attached to turret `tag_player` (too small for CSM shadows).
        if !model.mg_base_parts.is_empty() {
            let base_tf = Transform::from_translation(model.mg_base_offset_bevy);
            for (mesh, mat) in &model.mg_base_parts {
                mat.spawn_child(commands, mesh.clone(), base_tf, turret_ent, false, None);
            }
        }
        turret_ent
    });

    let mut top_mg = None;
    let mut top_mg_gun = None;
    if let Some(turret_ent) = turret
        && (!model.mg_nest_parts.is_empty() || !model.mg_gun_parts.is_empty())
    {
        let rel_mg_yaw = shortest_deg_delta(net.turret_yaw, net.top_mg_yaw);
        let nest_ent = commands
            .spawn((
                Transform {
                    translation: model.mg_nest_pivot_bevy,
                    rotation: Quat::from_rotation_y(rel_mg_yaw.to_radians()),
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(turret_ent),
            ))
            .id();
        for (mesh, mat) in &model.mg_nest_parts {
            mat.spawn_child(
                commands,
                mesh.clone(),
                Transform::IDENTITY,
                nest_ent,
                false,
                None,
            );
        }
        if !model.mg_gun_parts.is_empty() {
            let gun_ent = commands
                .spawn((
                    Transform {
                        translation: model.mg_gun_pivot_bevy,
                        rotation: Quat::from_rotation_z((-net.top_mg_pitch).to_radians()),
                        scale: Vec3::ONE,
                    },
                    Visibility::default(),
                    ChildOf(nest_ent),
                ))
                .id();
            for (mesh, mat) in &model.mg_gun_parts {
                mat.spawn_child(
                    commands,
                    mesh.clone(),
                    Transform::IDENTITY,
                    gun_ent,
                    false,
                    None,
                );
            }
            top_mg_gun = Some(gun_ent);
        }
        top_mg = Some(nest_ent);
    }

    let mut wheels = [None; 4];
    let mut wheel_pivots = [Vec3::ZERO; 4];
    for (i, wheel_def) in model.wheels.iter().enumerate() {
        let Some(wheel) = wheel_def else {
            continue;
        };
        wheel_pivots[i] = wheel.pivot_bevy;
        let wheel_ent = commands
            .spawn((
                Transform {
                    translation: wheel.pivot_bevy,
                    rotation: xforms.wheel_rotations[i],
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(root),
            ))
            .id();
        for (mesh, mat) in &wheel.surfaces {
            mat.spawn_child(
                commands,
                mesh.clone(),
                Transform::IDENTITY,
                wheel_ent,
                true,
                None,
            );
        }
        wheels[i] = Some(wheel_ent);
    }

    SpawnedVehicleRig {
        root,
        vehicle_type: vtype,
        is_stock_md3: true,
        glb_lods: None,
        turret,
        turret_pivot_bevy: model.turret_pivot_bevy,
        barrel: None,
        top_mg,
        top_mg_gun,
        wheels,
        wheel_pivots,
        hull_mesh_entities: Vec::new(),
        track_surfaces,
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

/// Spawn one articulated LOD branch (`LOD0` or `LOD1`) of a fallback glTF vehicle model under
/// `root`, so crossing `lod1_switch_dist` toggles `Visibility` instead of respawning.
pub(super) fn spawn_glb_lod_branch(
    commands: &mut Commands,
    body_mat: &Handle<StandardMaterial>,
    model: &VehicleGlbModel,
    xforms: &VehicleArticulationTransforms,
    root: Entity,
    visible: bool,
) -> GlbLodBranch {
    let container = commands
        .spawn((
            Transform::IDENTITY,
            if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            },
            ChildOf(root),
        ))
        .id();
    let has = |g: RigGroup| model.parts.iter().any(|p| p.group == g);
    let turret =
        (has(RigGroup::Turret) || has(RigGroup::Barrel) || has(RigGroup::TopMg)).then(|| {
            commands
                .spawn((xforms.turret_local, Visibility::default()))
                .id()
        });
    let barrel = turret.filter(|_| has(RigGroup::Barrel)).map(|_| {
        commands
            .spawn((xforms.barrel_local, Visibility::default()))
            .id()
    });
    let top_mg = turret.filter(|_| has(RigGroup::TopMg)).map(|_| {
        commands
            .spawn((xforms.top_mg_local, Visibility::default()))
            .id()
    });
    let mut wheels = [None; 4];
    let wheel_pivots = model.wheel_pivots.map(Option::unwrap_or_default);
    for (i, slot) in wheels.iter_mut().enumerate() {
        if let Some(pivot) = model.wheel_pivots[i] {
            *slot = Some(
                commands
                    .spawn((
                        Transform {
                            translation: pivot,
                            rotation: xforms.wheel_rotations[i],
                            scale: Vec3::ONE,
                        },
                        Visibility::default(),
                    ))
                    .id(),
            );
        }
    }
    let mut hull_mesh_entities = Vec::new();
    for part in &model.parts {
        let parent = match part.group {
            RigGroup::Hull => Some(container),
            RigGroup::Turret => turret,
            RigGroup::Barrel => barrel,
            RigGroup::TopMg => top_mg,
            RigGroup::Wheel(i) => wheels[i],
        };
        let Some(parent) = parent else {
            continue;
        };
        let material = if part.body {
            body_mat.clone()
        } else {
            part.material.clone()
        };
        let mut ec = commands.spawn((Mesh3d(part.mesh.clone()), MeshMaterial3d(material)));
        // Thin cannon barrels and top MGs skip CSM shadow passes.
        if matches!(part.group, RigGroup::Barrel | RigGroup::TopMg) {
            ec.insert(NotShadowCaster);
        }
        let child = ec.id();
        if part.body {
            hull_mesh_entities.push(child);
        }
        commands.entity(parent).add_child(child);
    }
    if let Some(turret) = turret {
        for child in [barrel, top_mg].into_iter().flatten() {
            commands.entity(turret).add_child(child);
        }
        commands.entity(container).add_child(turret);
    }
    for wheel in wheels.iter().flatten() {
        commands.entity(container).add_child(*wheel);
    }
    GlbLodBranch {
        container,
        turret,
        barrel,
        top_mg,
        wheels,
        wheel_pivots,
        hull_mesh_entities,
    }
}

/// Spawn an articulated rig from the fallback glTF vehicle model.
pub(super) fn spawn_glb_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    model: &VehicleGlbModel,
    net: &VehicleNetState,
    vtype: VehicleType,
    lod: VehicleGlbLod,
) -> SpawnedVehicleRig {
    let xforms = super::super::articulation::vehicle_part_transforms(net);
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();
    let branch = spawn_glb_lod_branch(commands, &body_mat, model, &xforms, root, true);
    let mut branches = [None, None];
    branches[GlbRigLods::slot(lod)] = Some(branch);
    SpawnedVehicleRig {
        root,
        vehicle_type: vtype,
        is_stock_md3: false,
        glb_lods: Some(GlbRigLods {
            active: lod,
            branches,
        }),
        turret: None,
        turret_pivot_bevy: xforms.turret_local.translation,
        barrel: None,
        top_mg: None,
        top_mg_gun: None,
        wheels: [None; 4],
        wheel_pivots: [Vec3::ZERO; 4],
        hull_mesh_entities: Vec::new(),
        track_surfaces: Vec::new(),
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

pub(in crate::render::vehicles) fn spawn_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    net: &VehicleNetState,
    vtype: VehicleType,
    xforms: &VehicleArticulationTransforms,
) -> SpawnedVehicleRig {
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();

    let mut hull_mesh_entities = Vec::new();
    match vtype {
        VehicleType::Tank => {
            let hull_body = commands
                .spawn((
                    Mesh3d(assets.tank_hull_mesh.clone()),
                    MeshMaterial3d(body_mat.clone()),
                    Transform::from_translation(Vec3::new(0.0, 34.0, 0.0)),
                ))
                .id();
            hull_mesh_entities.push(hull_body);

            let tread_l = commands
                .spawn((
                    Mesh3d(assets.tank_tread_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(0.0, 19.0, -47.0)),
                ))
                .id();
            let tread_r = commands
                .spawn((
                    Mesh3d(assets.tank_tread_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(0.0, 19.0, 47.0)),
                ))
                .id();

            let turret = commands
                .spawn((
                    Mesh3d(assets.tank_turret_mesh.clone()),
                    MeshMaterial3d(body_mat),
                    xforms.turret_local,
                ))
                .id();
            hull_mesh_entities.push(turret);

            let barrel = commands
                .spawn((xforms.barrel_local, Visibility::default()))
                .with_children(|parent| {
                    parent.spawn((
                        Mesh3d(assets.tank_barrel_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform::from_translation(Vec3::new(78.0, 10.0, 0.0)),
                        NotShadowCaster,
                    ));
                })
                .id();

            let top_mg = commands
                .spawn((xforms.top_mg_local, Visibility::default()))
                .with_children(|parent| {
                    parent.spawn((
                        Mesh3d(assets.tank_mg_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform::from_translation(Vec3::new(14.0, 2.0, 0.0)),
                        NotShadowCaster,
                    ));
                })
                .id();

            commands.entity(turret).add_child(barrel);
            commands.entity(turret).add_child(top_mg);
            for child in [hull_body, tread_l, tread_r, turret] {
                commands.entity(root).add_child(child);
            }

            SpawnedVehicleRig {
                root,
                vehicle_type: vtype,
                is_stock_md3: false,
                glb_lods: None,
                turret: Some(turret),
                turret_pivot_bevy: xforms.turret_local.translation,
                barrel: Some(barrel),
                top_mg: Some(top_mg),
                top_mg_gun: None,
                wheels: [None; 4],
                wheel_pivots: [Vec3::ZERO; 4],
                hull_mesh_entities,
                track_surfaces: Vec::new(),
                last_hull_yaw: net.hull_angles.y,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
        VehicleType::TransportTruck => {
            let cab = commands
                .spawn((
                    Mesh3d(assets.truck_cab_mesh.clone()),
                    MeshMaterial3d(body_mat),
                    Transform::from_translation(Vec3::new(62.0, 50.0, 0.0)),
                ))
                .id();
            hull_mesh_entities.push(cab);

            let bed = commands
                .spawn((
                    Mesh3d(assets.truck_bed_mesh.clone()),
                    MeshMaterial3d(assets.mat_wood.clone()),
                    Transform::from_translation(Vec3::new(-44.0, 44.0, 0.0)),
                ))
                .id();

            let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
            let wheel_offsets = [
                et_to_bevy_pos(glam::Vec3::new(72.0, 38.0, r)),
                et_to_bevy_pos(glam::Vec3::new(72.0, -38.0, r)),
                et_to_bevy_pos(glam::Vec3::new(-64.0, 38.0, r)),
                et_to_bevy_pos(glam::Vec3::new(-64.0, -38.0, r)),
            ];
            let mut wheels = [None; 4];
            let mut children = vec![cab, bed];
            for (i, pos) in wheel_offsets.into_iter().enumerate() {
                let w = commands
                    .spawn((
                        Mesh3d(assets.truck_wheel_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform {
                            translation: pos,
                            rotation: xforms.wheel_rotations[i],
                            scale: Vec3::ONE,
                        },
                    ))
                    .id();
                wheels[i] = Some(w);
                children.push(w);
            }
            for child in children {
                commands.entity(root).add_child(child);
            }

            SpawnedVehicleRig {
                root,
                vehicle_type: vtype,
                is_stock_md3: false,
                glb_lods: None,
                turret: None,
                turret_pivot_bevy: Vec3::ZERO,
                barrel: None,
                top_mg: None,
                top_mg_gun: None,
                wheels,
                wheel_pivots: wheel_offsets,
                hull_mesh_entities,
                track_surfaces: Vec::new(),
                last_hull_yaw: net.hull_angles.y,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
    }
}
