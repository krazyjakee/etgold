//! Bevy 0.20 renderer for Native drivable multi-crew vehicles (`ET_VEHICLE`, issue #58 / plan §7b).
//!
//! Spawns articulated Bevy entity hierarchies for Battle Tanks (hull, tracks, slewing turret,
//! elevating main cannon barrel, independently aimed top-mounted MG) and Transport Trucks (cab,
//! open cargo bed with benches, 4 spinning wheels with steerable front axle), switching to a
//! darkened wreck material when destroyed.
//!
//! All coordinates arrive in native id Tech 3 Z-up (`glam::Vec3`) and are converted to Bevy Y-up
//! strictly at this boundary via [`crate::render::coords`].

use std::collections::{HashMap, HashSet};

use bevy::prelude::*;
use etgold_net::{ET_VEHICLE, VehicleNetState};
use etgold_physics::{
    TANK_SPEC, TRANSPORT_TRUCK_SPEC, VehicleType, angle_vectors, shortest_deg_delta,
};

use crate::bridge::ClientGameSession;
use crate::render::coords::et_to_bevy_pos;

/// Convert id Tech 3 Euler angles `[pitch, yaw, roll]` (degrees) into a Bevy Y-up [`Quat`] for a
/// mesh whose local axes follow `et_to_bevy_pos` (`+X` forward, `+Y` up, `+Z` right).
#[must_use]
pub fn et_model_angles_to_bevy_quat(angles_deg: glam::Vec3) -> Quat {
    let (fwd_et, right_et, up_et) = angle_vectors(angles_deg);
    let bevy_fwd = et_to_bevy_pos(fwd_et);
    let bevy_up = et_to_bevy_pos(up_et);
    let bevy_right = et_to_bevy_pos(right_et);
    Quat::from_mat3(&Mat3::from_cols(bevy_fwd, bevy_up, bevy_right)).normalize()
}

/// Pure articulated Bevy transforms derived from a [`VehicleNetState`] snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleArticulationTransforms {
    /// World transform of the vehicle hull root in Bevy Y-up space.
    pub hull: Transform,
    /// Local transform of the Tank main turret relative to the hull root.
    pub turret_local: Transform,
    /// Local transform of the Tank main cannon barrel relative to the turret.
    pub barrel_local: Transform,
    /// Local transform of the Tank top-mounted MG relative to the turret.
    pub top_mg_local: Transform,
    /// Local wheel rotations `[FL, FR, RL, RR]` in Bevy Y-up space (steer + spin).
    pub wheel_rotations: [Quat; 4],
}

/// Compute exact Bevy Y-up transforms for every articulated part of `net`.
#[must_use]
pub fn vehicle_part_transforms(net: &VehicleNetState) -> VehicleArticulationTransforms {
    let hull = Transform {
        translation: et_to_bevy_pos(net.origin),
        rotation: et_model_angles_to_bevy_quat(net.hull_angles),
        scale: Vec3::ONE,
    };

    let rel_turret_yaw = shortest_deg_delta(net.hull_angles.y, net.turret_yaw);
    let turret_local = Transform {
        translation: et_to_bevy_pos(TANK_SPEC.turret_pivot_local),
        rotation: Quat::from_rotation_y(rel_turret_yaw.to_radians()),
        scale: Vec3::ONE,
    };

    // In id Tech 3, negative pitch aims UP; in Bevy model space (+X forward, +Y up, +Z right),
    // rotating +theta around +Z pitches +X upward toward +Y.
    let barrel_local = Transform {
        translation: Vec3::ZERO,
        rotation: Quat::from_rotation_z((-net.turret_pitch).to_radians()),
        scale: Vec3::ONE,
    };

    let rel_mg_yaw = shortest_deg_delta(net.turret_yaw, net.top_mg_yaw);
    let top_mg_local = Transform {
        translation: et_to_bevy_pos(TANK_SPEC.top_mg_pivot_offset),
        rotation: Quat::from_rotation_y(rel_mg_yaw.to_radians())
            * Quat::from_rotation_z((-net.top_mg_pitch).to_radians()),
        scale: Vec3::ONE,
    };

    let spin = Quat::from_rotation_z((-net.wheel_spin_deg).to_radians());
    let steer = Quat::from_rotation_y(net.steer_angle_deg.to_radians());
    let front_rot = steer * spin;
    let wheel_rotations = [front_rot, front_rot, spin, spin];

    VehicleArticulationTransforms {
        hull,
        turret_local,
        barrel_local,
        top_mg_local,
        wheel_rotations,
    }
}

/// Marker component attached to the spawned Bevy root entity of a live `ET_VEHICLE`.
#[derive(Component, Debug, Clone, Copy)]
pub struct VehicleVisualRoot {
    /// Networked entity index (`EntityState::number`).
    pub entity_num: i32,
    /// Archetype used when building this visual hierarchy.
    pub vehicle_type: VehicleType,
    /// Last synced destroyed/wreck state (triggers material swap on change).
    pub destroyed: bool,
    /// Last synced team affiliation (triggers paint tint swap on change).
    pub team_num: i32,
}

/// Tracks child entity handles for one spawned Bevy vehicle hierarchy.
#[derive(Debug, Clone)]
struct SpawnedVehicleRig {
    root: Entity,
    vehicle_type: VehicleType,
    turret: Option<Entity>,
    barrel: Option<Entity>,
    top_mg: Option<Entity>,
    wheels: [Option<Entity>; 4],
    hull_mesh_entities: Vec<Entity>,
    destroyed: bool,
    team_num: i32,
}

/// Cached primitive meshes and materials shared by spawned Native vehicle visuals.
#[derive(Resource, Default)]
pub struct VehicleVisualAssets {
    initialized: bool,
    mat_neutral: Handle<StandardMaterial>,
    mat_axis: Handle<StandardMaterial>,
    mat_allies: Handle<StandardMaterial>,
    mat_wreck: Handle<StandardMaterial>,
    mat_dark: Handle<StandardMaterial>,
    mat_wood: Handle<StandardMaterial>,
    tank_hull_mesh: Handle<Mesh>,
    tank_tread_mesh: Handle<Mesh>,
    tank_turret_mesh: Handle<Mesh>,
    tank_barrel_mesh: Handle<Mesh>,
    tank_mg_mesh: Handle<Mesh>,
    truck_cab_mesh: Handle<Mesh>,
    truck_bed_mesh: Handle<Mesh>,
    truck_wheel_mesh: Handle<Mesh>,
    spawned: HashMap<i32, SpawnedVehicleRig>,
}

impl VehicleVisualAssets {
    fn ensure_initialized(
        &mut self,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.mat_neutral = materials.add(StandardMaterial {
            base_color: Color::srgb(0.36, 0.38, 0.32),
            metallic: 0.3,
            perceptual_roughness: 0.72,
            ..default()
        });
        self.mat_axis = materials.add(StandardMaterial {
            base_color: Color::srgb(0.34, 0.36, 0.38),
            metallic: 0.35,
            perceptual_roughness: 0.68,
            ..default()
        });
        self.mat_allies = materials.add(StandardMaterial {
            base_color: Color::srgb(0.28, 0.35, 0.24),
            metallic: 0.30,
            perceptual_roughness: 0.74,
            ..default()
        });
        self.mat_wreck = materials.add(StandardMaterial {
            base_color: Color::srgb(0.11, 0.10, 0.10),
            metallic: 0.15,
            perceptual_roughness: 0.94,
            ..default()
        });
        self.mat_dark = materials.add(StandardMaterial {
            base_color: Color::srgb(0.16, 0.17, 0.18),
            metallic: 0.55,
            perceptual_roughness: 0.55,
            ..default()
        });
        self.mat_wood = materials.add(StandardMaterial {
            base_color: Color::srgb(0.42, 0.32, 0.21),
            metallic: 0.05,
            perceptual_roughness: 0.88,
            ..default()
        });

        // Dimensions match TANK_SPEC / TRANSPORT_TRUCK_SPEC in Bevy Y-up (+X length, +Y height, +Z width).
        self.tank_hull_mesh = meshes.add(Cuboid::new(186.0, 44.0, 76.0));
        self.tank_tread_mesh = meshes.add(Cuboid::new(184.0, 38.0, 18.0));
        self.tank_turret_mesh = meshes.add(Cuboid::new(82.0, 30.0, 68.0));
        self.tank_barrel_mesh = meshes.add(Cuboid::new(92.0, 9.0, 9.0));
        self.tank_mg_mesh = meshes.add(Cuboid::new(42.0, 6.0, 6.0));

        self.truck_cab_mesh = meshes.add(Cuboid::new(82.0, 50.0, 72.0));
        self.truck_bed_mesh = meshes.add(Cuboid::new(124.0, 28.0, 82.0));
        let r = TRANSPORT_TRUCK_SPEC.wheel_radius;
        self.truck_wheel_mesh = meshes.add(Cuboid::new(r * 2.0, r * 2.0, 15.0));
    }

    fn body_material(&self, team_num: i32, destroyed: bool) -> Handle<StandardMaterial> {
        if destroyed {
            self.mat_wreck.clone()
        } else {
            match team_num {
                1 => self.mat_axis.clone(),
                2 => self.mat_allies.clone(),
                _ => self.mat_neutral.clone(),
            }
        }
    }
}

/// Synchronize live `ET_VEHICLE` snapshot entities into articulated Bevy 3D vehicle rigs.
#[allow(clippy::too_many_arguments)]
pub fn sync_vehicle_entities_system(
    mut commands: Commands,
    session: Option<Res<ClientGameSession>>,
    mut assets: ResMut<VehicleVisualAssets>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
    mut transforms: Query<&mut Transform>,
    mut mat_handles: Query<&mut MeshMaterial3d<StandardMaterial>>,
) {
    let Some(session) = session else {
        return;
    };
    let Some(snap) = session.cgame.interpolator.snap() else {
        return;
    };

    let mut seen = HashSet::new();
    for es in &snap.entities {
        if es.e_type != ET_VEHICLE {
            continue;
        }
        let Some(net) = VehicleNetState::from_entity_state(es) else {
            continue;
        };
        let Some(vtype) = VehicleType::from_wire_u8(net.vehicle_type_id) else {
            continue;
        };
        seen.insert(net.entity_num);
        assets.ensure_initialized(&mut meshes, &mut materials);

        let needs_respawn = assets
            .spawned
            .get(&net.entity_num)
            .is_some_and(|rig| rig.vehicle_type != vtype);
        if needs_respawn && let Some(old) = assets.spawned.remove(&net.entity_num) {
            commands.entity(old.root).despawn();
        }

        let xforms = vehicle_part_transforms(&net);
        if let Some(rig) = assets.spawned.get_mut(&net.entity_num) {
            if let Ok(mut tf) = transforms.get_mut(rig.root) {
                *tf = xforms.hull;
            }
            if let Some(turret) = rig.turret
                && let Ok(mut tf) = transforms.get_mut(turret)
            {
                *tf = xforms.turret_local;
            }
            if let Some(barrel) = rig.barrel
                && let Ok(mut tf) = transforms.get_mut(barrel)
            {
                *tf = xforms.barrel_local;
            }
            if let Some(top_mg) = rig.top_mg
                && let Ok(mut tf) = transforms.get_mut(top_mg)
            {
                *tf = xforms.top_mg_local;
            }
            for (i, wheel_opt) in rig.wheels.iter().enumerate() {
                if let Some(wheel) = wheel_opt
                    && let Ok(mut tf) = transforms.get_mut(*wheel)
                {
                    tf.rotation = xforms.wheel_rotations[i];
                }
            }
            if rig.destroyed != net.destroyed || rig.team_num != net.team_num {
                let body_mat = assets.body_material(net.team_num, net.destroyed);
                for &part in &rig.hull_mesh_entities {
                    if let Ok(mut mh) = mat_handles.get_mut(part) {
                        mh.0 = body_mat.clone();
                    }
                }
                rig.destroyed = net.destroyed;
                rig.team_num = net.team_num;
            }
        } else {
            let rig = spawn_vehicle_rig(&mut commands, &assets, &net, vtype, &xforms);
            assets.spawned.insert(net.entity_num, rig);
        }
    }

    // Despawn rigs for vehicles no longer present in the snapshot.
    let stale: Vec<i32> = assets
        .spawned
        .keys()
        .copied()
        .filter(|id| !seen.contains(id))
        .collect();
    for id in stale {
        if let Some(rig) = assets.spawned.remove(&id) {
            commands.entity(rig.root).despawn();
        }
    }
}

fn spawn_vehicle_rig(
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
                turret: Some(turret),
                barrel: Some(barrel),
                top_mg: Some(top_mg),
                wheels: [None; 4],
                hull_mesh_entities,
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
                turret: None,
                barrel: None,
                top_mg: None,
                wheels,
                hull_mesh_entities,
                destroyed: net.destroyed,
                team_num: net.team_num,
            }
        }
    }
}

/// Bevy plugin wiring Native drivable vehicle rendering into `EtRenderPlugin`.
#[derive(Debug, Default, Clone, Copy)]
pub struct VehicleRenderPlugin;

impl Plugin for VehicleRenderPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<VehicleVisualAssets>()
            .add_systems(Update, sync_vehicle_entities_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_angles_and_vehicle_articulation_preserve_yup_axes() {
        let q_zero = et_model_angles_to_bevy_quat(glam::Vec3::ZERO);
        assert!((q_zero * Vec3::X - Vec3::X).length() < 1e-5);
        assert!((q_zero * Vec3::Y - Vec3::Y).length() < 1e-5);
        assert!((q_zero * Vec3::Z - Vec3::Z).length() < 1e-5);

        // +90 deg yaw (ET North = +Y) maps local +X nose to Bevy -Z.
        let q_north = et_model_angles_to_bevy_quat(glam::Vec3::new(0.0, 90.0, 0.0));
        assert!((q_north * Vec3::X - Vec3::NEG_Z).length() < 1e-5);

        let net = VehicleNetState {
            entity_num: 512,
            vehicle_type_id: VehicleType::Tank.to_wire_u8(),
            origin: glam::Vec3::new(100.0, 200.0, 32.0),
            hull_angles: glam::Vec3::new(0.0, 90.0, 0.0),
            turret_yaw: 180.0,
            turret_pitch: -15.0,
            top_mg_yaw: 270.0,
            top_mg_pitch: -30.0,
            wheel_spin_deg: 45.0,
            steer_angle_deg: 15.0,
            ..Default::default()
        };
        let xforms = vehicle_part_transforms(&net);
        assert_eq!(xforms.hull.translation, Vec3::new(100.0, 32.0, -200.0));
        assert!((xforms.turret_local.rotation * Vec3::X - Vec3::NEG_Z).length() < 1e-4);
        assert!((xforms.barrel_local.rotation * Vec3::X).y > 0.2);
    }
}
