use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_net::VehicleNetState;
use etgold_physics::{
    DynamicVehicleSpec, TRANSPORT_TRUCK_SPEC, VehicleDefId, VehicleType, shortest_deg_delta,
};

use super::super::articulation::{
    AnimatedTrackSurface, TrackMotion, VehicleArticulationTransforms, VehicleGlbLod,
    vehicle_part_transforms_for_spec,
};
use super::super::assets::{
    CustomCuboidMeshes, GlbLodBranch, GlbRigLods, RigGroup, SpawnedVehicleRig, SpawnedWheelNode,
    StockMd3VehicleModel, VehicleGlbModel, VehicleVisualAssets,
};
use super::sync::VehicleVisualRoot;
use crate::render::coords::et_to_bevy_pos;

/// Spawn an articulated rig from `.md3` vehicle models (stock Churchill/Blitz or custom `.md3`).
#[allow(clippy::too_many_arguments)]
pub(in crate::render::vehicles) fn spawn_stock_md3_vehicle_rig(
    commands: &mut Commands,
    model: &StockMd3VehicleModel,
    net: &VehicleNetState,
    def_id: VehicleDefId,
    vtype: VehicleType,
    xforms: &VehicleArticulationTransforms,
    respawn_on_damage: bool,
    respawn_on_team: bool,
) -> SpawnedVehicleRig {
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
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
        if !model.mg_on_hull && !model.mg_base_parts.is_empty() {
            let base_tf = Transform::from_translation(model.mg_base_offset_bevy);
            for (mesh, mat) in &model.mg_base_parts {
                mat.spawn_child(commands, mesh.clone(), base_tf, turret_ent, false, None);
            }
        }
        turret_ent
    });

    if model.mg_on_hull && !model.mg_base_parts.is_empty() {
        let base_tf = Transform::from_translation(model.mg_base_offset_bevy);
        for (mesh, mat) in &model.mg_base_parts {
            mat.spawn_child(commands, mesh.clone(), base_tf, root, false, None);
        }
    }

    let mut top_mg = None;
    let mut top_mg_gun = None;
    let mg_parent = if model.mg_on_hull { Some(root) } else { turret };
    if let Some(mg_parent_ent) = mg_parent
        && (!model.mg_nest_parts.is_empty() || !model.mg_gun_parts.is_empty())
    {
        let mg_base_yaw = if model.mg_on_hull {
            net.hull_angles.y
        } else {
            net.turret_yaw
        };
        let rel_mg_yaw = shortest_deg_delta(mg_base_yaw, net.top_mg_yaw);
        let nest_ent = commands
            .spawn((
                Transform {
                    translation: model.mg_nest_pivot_bevy,
                    rotation: Quat::from_rotation_y(rel_mg_yaw.to_radians()),
                    scale: Vec3::ONE,
                },
                Visibility::default(),
                ChildOf(mg_parent_ent),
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

    let mut wheels = Vec::new();
    for (i, wheel_def) in model.wheels.iter().enumerate() {
        let Some(wheel) = wheel_def else {
            continue;
        };
        let steerable = i < 2;
        let wheel_ent = commands
            .spawn((
                Transform {
                    translation: wheel.pivot_bevy,
                    rotation: if steerable {
                        xforms.wheel_steer_spin
                    } else {
                        xforms.wheel_spin
                    },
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
        wheels.push(SpawnedWheelNode {
            entity: wheel_ent,
            pivot_bevy: wheel.pivot_bevy,
            steerable,
        });
    }

    SpawnedVehicleRig {
        root,
        def_id,
        is_stock_md3: true,
        respawn_on_damage,
        respawn_on_team,
        glb_lods: None,
        turret,
        turret_pivot_bevy: model.turret_pivot_bevy,
        barrel: None,
        top_mg,
        top_mg_on_hull: model.mg_on_hull,
        top_mg_gun,
        wheels,
        hull_mesh_entities: Vec::new(),
        track_surfaces,
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}

/// Spawn one articulated LOD branch (`LOD0` or `LOD1`) of a glTF vehicle model under `root`, so
/// crossing `lod1_switch_dist` toggles `Visibility` instead of respawning.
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
    let turret = (has(RigGroup::Turret) || has(RigGroup::Barrel)).then(|| {
        commands
            .spawn((xforms.turret_local, Visibility::default()))
            .id()
    });
    let barrel = turret.filter(|_| has(RigGroup::Barrel)).map(|_| {
        commands
            .spawn((xforms.barrel_local, Visibility::default()))
            .id()
    });
    let top_mg = has(RigGroup::TopMg).then(|| {
        commands
            .spawn((xforms.top_mg_local, Visibility::default()))
            .id()
    });
    let mut wheel_slots: Vec<Option<Entity>> = vec![None; model.wheel_pivots.len()];
    let mut wheels = Vec::new();
    for (i, wdef) in model.wheel_pivots.iter().enumerate() {
        let Some(pivot) = wdef.pivot_bevy else {
            continue;
        };
        let rot = if wdef.steerable {
            xforms.wheel_steer_spin
        } else {
            xforms.wheel_spin
        };
        let ent = commands
            .spawn((
                Transform {
                    translation: pivot,
                    rotation: rot,
                    scale: Vec3::ONE,
                },
                Visibility::default(),
            ))
            .id();
        wheel_slots[i] = Some(ent);
        wheels.push(SpawnedWheelNode {
            entity: ent,
            pivot_bevy: pivot,
            steerable: wdef.steerable,
        });
    }
    let mut hull_mesh_entities = Vec::new();
    for part in &model.parts {
        let parent = match part.group {
            RigGroup::Hull | RigGroup::TrackLeft | RigGroup::TrackRight => Some(container),
            RigGroup::Turret => turret,
            RigGroup::Barrel => barrel,
            RigGroup::TopMg => top_mg,
            RigGroup::Wheel { index, .. } => wheel_slots.get(index).copied().flatten(),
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
        if let Some(barrel) = barrel {
            commands.entity(turret).add_child(barrel);
        }
        if let Some(top_mg) = top_mg {
            commands.entity(turret).add_child(top_mg);
        }
        commands.entity(container).add_child(turret);
    } else if let Some(top_mg) = top_mg {
        // Turretless vehicle with pedestal MG (e.g. armed scout jeep): attach directly to hull.
        commands.entity(container).add_child(top_mg);
    }
    for wheel in &wheels {
        commands.entity(container).add_child(wheel.entity);
    }
    GlbLodBranch {
        container,
        turret,
        barrel,
        top_mg,
        wheels,
        hull_mesh_entities,
    }
}

/// Spawn an articulated rig from a glTF vehicle model.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_glb_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    model: &VehicleGlbModel,
    net: &VehicleNetState,
    def_id: VehicleDefId,
    vtype: VehicleType,
    spec: &DynamicVehicleSpec,
    lod: VehicleGlbLod,
    respawn_on_damage: bool,
    respawn_on_team: bool,
) -> SpawnedVehicleRig {
    let xforms = vehicle_part_transforms_for_spec(net, spec);
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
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
        def_id,
        is_stock_md3: false,
        respawn_on_damage,
        respawn_on_team,
        glb_lods: Some(GlbRigLods {
            active: lod,
            branches,
        }),
        turret: None,
        turret_pivot_bevy: xforms.turret_local.translation,
        barrel: None,
        top_mg: None,
        top_mg_on_hull: false,
        top_mg_gun: None,
        wheels: Vec::new(),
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
    let def_id = VehicleDefId::from_vehicle_type(vtype);
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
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
                def_id,
                is_stock_md3: false,
                respawn_on_damage: false,
                respawn_on_team: false,
                glb_lods: None,
                turret: Some(turret),
                turret_pivot_bevy: xforms.turret_local.translation,
                barrel: Some(barrel),
                top_mg: Some(top_mg),
                top_mg_on_hull: false,
                top_mg_gun: None,
                wheels: Vec::new(),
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
                (et_to_bevy_pos(glam::Vec3::new(72.0, 38.0, r)), true),
                (et_to_bevy_pos(glam::Vec3::new(72.0, -38.0, r)), true),
                (et_to_bevy_pos(glam::Vec3::new(-64.0, 38.0, r)), false),
                (et_to_bevy_pos(glam::Vec3::new(-64.0, -38.0, r)), false),
            ];
            let mut wheels = Vec::with_capacity(4);
            let mut children = vec![cab, bed];
            for (pos, steerable) in wheel_offsets {
                let w = commands
                    .spawn((
                        Mesh3d(assets.truck_wheel_mesh.clone()),
                        MeshMaterial3d(assets.mat_dark.clone()),
                        Transform {
                            translation: pos,
                            rotation: if steerable {
                                xforms.wheel_steer_spin
                            } else {
                                xforms.wheel_spin
                            },
                            scale: Vec3::ONE,
                        },
                    ))
                    .id();
                wheels.push(SpawnedWheelNode {
                    entity: w,
                    pivot_bevy: pos,
                    steerable,
                });
                children.push(w);
            }
            for child in children {
                commands.entity(root).add_child(child);
            }

            SpawnedVehicleRig {
                root,
                def_id,
                is_stock_md3: false,
                respawn_on_damage: false,
                respawn_on_team: false,
                glb_lods: None,
                turret: None,
                turret_pivot_bevy: Vec3::ZERO,
                barrel: None,
                top_mg: None,
                top_mg_on_hull: false,
                top_mg_gun: None,
                wheels,
                hull_mesh_entities,
                track_surfaces: Vec::new(),
                last_hull_yaw: net.hull_angles.y,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
    }
}

/// Spawn a proportional primitive cuboid fallback rig for any custom [`DynamicVehicleSpec`] whose
/// `.glb` / `.md3` assets are missing from the VFS (graceful degradation without panicking).
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_custom_vehicle_rig(
    commands: &mut Commands,
    assets: &VehicleVisualAssets,
    cuboid: &CustomCuboidMeshes,
    net: &VehicleNetState,
    def_id: VehicleDefId,
    vtype: VehicleType,
    spec: &DynamicVehicleSpec,
    xforms: &VehicleArticulationTransforms,
) -> SpawnedVehicleRig {
    let body_mat = assets.body_material(net.team_num, net.destroyed);
    let root = commands
        .spawn((
            xforms.hull,
            Visibility::default(),
            VehicleVisualRoot {
                entity_num: net.entity_num,
                def_id,
                vehicle_type: vtype,
                destroyed: net.destroyed,
                team_num: net.team_num,
            },
        ))
        .id();

    let mut hull_mesh_entities = Vec::new();
    let hull_body = commands
        .spawn((
            Mesh3d(cuboid.hull.clone()),
            MeshMaterial3d(body_mat.clone()),
            Transform::from_translation(cuboid.hull_center_bevy),
        ))
        .id();
    hull_mesh_entities.push(hull_body);
    commands.entity(root).add_child(hull_body);

    let turret = cuboid.turret.as_ref().map(|t_mesh| {
        let ent = commands
            .spawn((
                Mesh3d(t_mesh.clone()),
                MeshMaterial3d(body_mat.clone()),
                xforms.turret_local,
            ))
            .id();
        hull_mesh_entities.push(ent);
        commands.entity(root).add_child(ent);
        ent
    });
    let barrel = turret.zip(cuboid.barrel.as_ref()).map(|(t_ent, b_mesh)| {
        let half_len = (spec.cannon_muzzle_offset.x.abs() * 0.5).clamp(18.0, 70.0);
        let ent = commands
            .spawn((xforms.barrel_local, Visibility::default()))
            .with_children(|parent| {
                parent.spawn((
                    Mesh3d(b_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(half_len, 4.0, 0.0)),
                    NotShadowCaster,
                ));
            })
            .id();
        commands.entity(t_ent).add_child(ent);
        ent
    });
    let mg_on_hull = spec
        .seats
        .iter()
        .find(|s| s.role == etgold_physics::SeatRole::Gunner)
        .is_some_and(|s| !s.attached_to_turret);
    let top_mg = (spec.top_mg_damage > 0).then(|| {
        let ent = commands
            .spawn((xforms.top_mg_local, Visibility::default()))
            .with_children(|parent| {
                parent.spawn((
                    Mesh3d(assets.tank_mg_mesh.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform::from_translation(Vec3::new(12.0, 2.0, 0.0)),
                    NotShadowCaster,
                ));
            })
            .id();
        if let Some(t_ent) = turret
            && !mg_on_hull
        {
            commands.entity(t_ent).add_child(ent);
        } else {
            commands.entity(root).add_child(ent);
        }
        ent
    });

    let mut wheels = Vec::new();
    if !spec.tracked {
        let r = spec.wheel_radius.clamp(6.0, 48.0);
        for probe in &spec.suspension_probes {
            let steerable = probe.x > 0.0 && spec.max_steer_angle_deg > 0.0;
            let pos = et_to_bevy_pos(glam::Vec3::new(probe.x, probe.y, r));
            let w = commands
                .spawn((
                    Mesh3d(cuboid.wheel.clone()),
                    MeshMaterial3d(assets.mat_dark.clone()),
                    Transform {
                        translation: pos,
                        rotation: if steerable {
                            xforms.wheel_steer_spin
                        } else {
                            xforms.wheel_spin
                        },
                        scale: Vec3::ONE,
                    },
                ))
                .id();
            commands.entity(root).add_child(w);
            wheels.push(SpawnedWheelNode {
                entity: w,
                pivot_bevy: pos,
                steerable,
            });
        }
    }

    SpawnedVehicleRig {
        root,
        def_id,
        is_stock_md3: false,
        respawn_on_damage: false,
        respawn_on_team: false,
        glb_lods: None,
        turret,
        turret_pivot_bevy: xforms.turret_local.translation,
        barrel,
        top_mg,
        top_mg_on_hull: mg_on_hull || turret.is_none(),
        top_mg_gun: None,
        wheels,
        hull_mesh_entities,
        track_surfaces: Vec::new(),
        last_hull_yaw: net.hull_angles.y,
        destroyed: net.destroyed,
        team_num: net.team_num,
    }
}
