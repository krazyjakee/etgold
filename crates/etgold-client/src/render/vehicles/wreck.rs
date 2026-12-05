//! Dramatic exploded-vehicle wreck visuals: charred armor shards, twisted ribs, glowing molten
//! breach core, blown-off turret & collapsed wheel poses, roaring fire emitters, billowing black
//! smoke columns, and flickering firelight attached to destroyed `ET_VEHICLE` rigs.

use bevy::asset::RenderAssetUsages;
use bevy::light::NotShadowCaster;
use bevy::mesh::{Indices, PrimitiveTopology};
use bevy::prelude::*;
use bevy_hanabi::{EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings};
use etgold_physics::DynamicVehicleSpec;

use crate::render::coords::et_to_bevy_pos;
use crate::vfx::particle_lighting::{LitParticleEmitter, LitParticleKind};
use crate::vfx::particles::{SmokeKind, VfxEffectPresets, VfxQuality};
use crate::vfx::smoke::smoke_fairness_spec;
use crate::vfx::soft_particles::{SoftDepthParticle, SoftParticleDepth};
use crate::vfx::sorted_smoke::SortedSmokeEmitter;
use crate::vfx::sprites::VfxSpriteTextures;

/// Shared procedural meshes and PBR materials used to dress exploded vehicle wrecks.
#[derive(Debug, Clone, Default)]
pub(super) struct VehicleWreckKit {
    /// Irregular jagged torn-steel armor shard mesh (unit scale, Y-up).
    pub(super) shard_plate_mesh: Handle<Mesh>,
    /// Twisted structural steel beam / rib mesh (unit length along +Y).
    pub(super) bent_rib_mesh: Handle<Mesh>,
    /// Craggy faceted mound for glowing molten slag & charred debris piles.
    pub(super) ember_slag_mesh: Handle<Mesh>,
    /// Matte soot-blackened steel material.
    pub(super) mat_charred: Handle<StandardMaterial>,
    /// Heat-oxidized scorched iron/rust material.
    pub(super) mat_burnt_rust: Handle<StandardMaterial>,
    /// Scorched steel with dull cherry-red hot edges near the breach.
    pub(super) mat_hot_steel: Handle<StandardMaterial>,
    /// Incandescent orange-red molten ember core inside the ruptured hull.
    pub(super) mat_ember_core: Handle<StandardMaterial>,
}

impl VehicleWreckKit {
    pub(super) fn build(
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> Self {
        Self {
            shard_plate_mesh: meshes.add(build_torn_plate_mesh()),
            bent_rib_mesh: meshes.add(Cuboid::new(0.14, 1.0, 0.16)),
            ember_slag_mesh: meshes.add(build_ember_slag_mesh()),
            mat_charred: materials.add(StandardMaterial {
                base_color: Color::srgb(0.05, 0.048, 0.046),
                metallic: 0.12,
                perceptual_roughness: 0.96,
                reflectance: 0.05,
                ..default()
            }),
            mat_burnt_rust: materials.add(StandardMaterial {
                base_color: Color::srgb(0.15, 0.068, 0.036),
                metallic: 0.22,
                perceptual_roughness: 0.91,
                reflectance: 0.08,
                ..default()
            }),
            mat_hot_steel: materials.add(StandardMaterial {
                base_color: Color::srgb(0.08, 0.04, 0.03),
                emissive: LinearRgba::rgb(1.8, 0.28, 0.03),
                metallic: 0.18,
                perceptual_roughness: 0.92,
                reflectance: 0.06,
                ..default()
            }),
            mat_ember_core: materials.add(StandardMaterial {
                base_color: Color::srgb(0.16, 0.03, 0.01),
                emissive: LinearRgba::rgb(8.0, 1.65, 0.14),
                metallic: 0.0,
                perceptual_roughness: 0.88,
                ..default()
            }),
        }
    }
}

/// Flickering dynamic firelight attached to a burning destroyed vehicle wreck.
#[derive(Component, Debug, Clone, Copy)]
pub struct WreckFireLight {
    /// Base lumen intensity modulated by multi-frequency flicker.
    pub base_intensity: f32,
    /// Per-wreck phase offset (radians) so multiple wrecks never flicker in lockstep.
    pub phase: f32,
}

/// Animates [`WreckFireLight`] intensities each frame for organic roaring flames.
pub fn tick_wreck_fire_lights_system(
    time: Res<Time>,
    mut lights: Query<(&mut PointLight, &WreckFireLight)>,
) {
    let t = time.elapsed_secs();
    for (mut light, flicker) in &mut lights {
        let p = t + flicker.phase;
        let wave = 0.80
            + 0.16 * (p * 7.3).sin()
            + 0.11 * (p * 15.7 + 1.1).sin()
            + 0.07 * (p * 29.1 + 2.4).cos();
        light.intensity = flicker.base_intensity * wave.clamp(0.48, 1.24);
    }
}

/// Fast deterministic per-wreck pseudo-random float in `[-1.0, 1.0]` from `(entity_num, salt)`.
#[inline]
fn wreck_signed(entity_num: i32, salt: u32) -> f32 {
    let mut x = (entity_num as u32)
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(salt.wrapping_mul(0x85EB_CA6B));
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    ((x & 0x00FF_FFFF) as f32 / (1u32 << 23) as f32) - 1.0
}

/// Applies a dramatic collapsed-suspension slump and asymmetric list to a destroyed vehicle hull
/// [`Transform`] in Bevy Y-up space.
#[must_use]
pub(super) fn apply_wreck_hull_slump(
    mut hull: Transform,
    entity_num: i32,
    spec: &DynamicVehicleSpec,
) -> Transform {
    let drop = (spec.ground_clearance * 0.42).clamp(3.0, 9.0);
    let side = if wreck_signed(entity_num, 1) >= 0.0 {
        1.0
    } else {
        -1.0
    };
    let roll_deg = side * (6.0 + 3.5 * wreck_signed(entity_num, 2).abs());
    let pitch_deg = 3.5 + 3.0 * wreck_signed(entity_num, 3);
    hull.translation.y -= drop;
    hull.rotation = (hull.rotation
        * Quat::from_rotation_x(roll_deg.to_radians())
        * Quat::from_rotation_z(pitch_deg.to_radians()))
    .normalize();
    hull
}

/// Computes a dramatic blown-off / dislodged turret pose in hull-local Bevy Y-up space.
///
/// - Full turreted tanks (`full_turret == true`, e.g. Churchill): turret pops sideways/aft off the
///   turret ring and cants steeply so the burning breach beneath is clearly visible.
/// - Casemate / limited-arc gun mounts (`full_turret == false`, e.g. Jagdpanther): cannon barrel
///   slumps nose-down and twisted off-axis.
#[must_use]
pub(super) fn wreck_turret_transform(
    entity_num: i32,
    pivot_bevy: Vec3,
    full_turret: bool,
) -> Transform {
    let side = if wreck_signed(entity_num, 11) >= 0.0 {
        1.0
    } else {
        -1.0
    };
    if full_turret {
        let shift = Vec3::new(
            -22.0 + 8.0 * wreck_signed(entity_num, 12),
            -4.5 + 3.0 * wreck_signed(entity_num, 13),
            side * (16.0 + 7.0 * wreck_signed(entity_num, 14).abs()),
        );
        let yaw = (side * (42.0 + 28.0 * wreck_signed(entity_num, 15).abs())).to_radians();
        let roll = (side * (22.0 + 10.0 * wreck_signed(entity_num, 16).abs())).to_radians();
        let pitch = (-16.0 - 8.0 * wreck_signed(entity_num, 17).abs()).to_radians();
        Transform {
            translation: pivot_bevy + shift,
            rotation: (Quat::from_rotation_y(yaw)
                * Quat::from_rotation_x(roll)
                * Quat::from_rotation_z(pitch))
            .normalize(),
            scale: Vec3::ONE,
        }
    } else {
        let yaw = (side * (11.0 + 7.0 * wreck_signed(entity_num, 18).abs())).to_radians();
        let pitch = (-20.0 - 7.0 * wreck_signed(entity_num, 19).abs()).to_radians();
        let roll = (side * 8.0).to_radians();
        Transform {
            translation: pivot_bevy + Vec3::new(0.0, -3.5, 0.0),
            rotation: (Quat::from_rotation_y(yaw)
                * Quat::from_rotation_z(pitch)
                * Quat::from_rotation_x(roll))
            .normalize(),
            scale: Vec3::ONE,
        }
    }
}

/// Computes a collapsed / broken-axle wheel pose for a destroyed wheeled vehicle, returning `None`
/// for the one wheel blown clean off the hub on 4+ wheel vehicles.
#[must_use]
pub(super) fn wreck_wheel_transform(
    entity_num: i32,
    wheel_idx: usize,
    wheel_count: usize,
    pivot_bevy: Vec3,
) -> Option<Transform> {
    if wheel_count >= 4 {
        let blown_wheel = usize::from(wreck_signed(entity_num, 21) < 0.0); // FL (0) or FR (1)
        if wheel_idx == blown_wheel {
            return None;
        }
    }
    let s1 = wreck_signed(entity_num, 30 + wheel_idx as u32 * 3);
    let s2 = wreck_signed(entity_num, 31 + wheel_idx as u32 * 3);
    let s3 = wreck_signed(entity_num, 32 + wheel_idx as u32 * 3);
    let camber = (if s1 >= 0.0 { 1.0 } else { -1.0 } * (18.0 + 11.0 * s1.abs())).to_radians();
    let steer = (s2 * 32.0).to_radians();
    let tilt = (s3 * 12.0).to_radians();
    Some(Transform {
        translation: pivot_bevy + Vec3::new(s3 * 2.5, 2.5, s1 * 2.0),
        rotation: (Quat::from_rotation_y(steer)
            * Quat::from_rotation_x(camber)
            * Quat::from_rotation_z(tilt))
        .normalize(),
        scale: Vec3::ONE,
    })
}

/// Attaches dramatic 3D wreck dressing (jagged torn armor shards, twisted structural ribs, glowing
/// molten ember breach core, roaring fire emitters, towering black smoke plume, and flickering
/// firelight) as children of a destroyed vehicle `root`.
///
/// Because every entity is parented via `ChildOf(root)`, respawning the vehicle automatically
/// cleans up every piece of wreck geometry, fire, smoke, and light with zero leaks.
#[allow(clippy::too_many_arguments)]
pub(super) fn attach_vehicle_wreck_dressing(
    commands: &mut Commands,
    root: Entity,
    entity_num: i32,
    spec: &DynamicVehicleSpec,
    kit: &VehicleWreckKit,
    vfx_presets: Option<&VfxEffectPresets>,
    vfx_quality: VfxQuality,
    soft_depth: Option<&SoftParticleDepth>,
) {
    let ext = (spec.hull_maxs - spec.hull_mins).max(glam::Vec3::splat(32.0));
    let hull_len = ext.x;
    let hull_w = ext.y;
    let is_tracked_tank = spec.turret_slew_deg_per_sec > 0.0 || spec.main_cannon_damage > 0;

    // Primary ruptured fire breach (turret ring on tanks, engine hood on trucks/cars) and
    // secondary burning cavity (rear engine deck on tanks, cab/bed on trucks/cars).
    let primary_et = if is_tracked_tank {
        glam::Vec3::new(
            spec.turret_pivot_local
                .x
                .clamp(spec.hull_mins.x * 0.5, spec.hull_maxs.x * 0.5),
            0.0,
            (spec.deck_height - 2.0).max(spec.ground_clearance + 10.0),
        )
    } else {
        glam::Vec3::new(
            spec.hull_maxs.x * 0.44,
            0.0,
            (spec.deck_height - 1.0).max(spec.ground_clearance + 10.0),
        )
    };
    let secondary_et = if is_tracked_tank {
        glam::Vec3::new(
            spec.hull_mins.x * 0.48,
            0.0,
            (spec.deck_height - 3.0).max(spec.ground_clearance + 8.0),
        )
    } else {
        glam::Vec3::new(
            spec.hull_mins.x * 0.18,
            0.0,
            (spec.deck_height - 3.0).max(spec.ground_clearance + 8.0),
        )
    };
    let primary_bevy = et_to_bevy_pos(primary_et);
    let secondary_bevy = et_to_bevy_pos(secondary_et);

    let breach_r = (hull_w * 0.28).clamp(12.0, 34.0);
    let plate_scale = (hull_w / 100.0).clamp(0.55, 1.45);

    // 1. Glowing molten ember slag mounds inside the blown-open breach & engine cavity.
    for (idx, (center, r_mul)) in [
        (primary_bevy + Vec3::new(0.0, 2.0, 0.0), 1.0_f32),
        (
            primary_bevy + Vec3::new(breach_r * 0.35, 3.0, -breach_r * 0.25),
            0.72,
        ),
        (secondary_bevy + Vec3::new(0.0, 2.0, 0.0), 0.78),
    ]
    .into_iter()
    .enumerate()
    {
        let yaw = wreck_signed(entity_num, 50 + idx as u32) * std::f32::consts::PI;
        let sx = breach_r * 1.15 * r_mul;
        let sy = (breach_r * 0.42 * r_mul).clamp(5.0, 14.0);
        let sz = breach_r * 0.95 * r_mul;
        commands.spawn((
            Mesh3d(kit.ember_slag_mesh.clone()),
            MeshMaterial3d(kit.mat_ember_core.clone()),
            Transform {
                translation: center,
                rotation: Quat::from_rotation_y(yaw),
                scale: Vec3::new(sx, sy, sz),
            },
            NotShadowCaster,
            ChildOf(root),
        ));
    }

    // 2. Jagged torn & peeled-back blackened armor / sheet-metal shards around the breach.
    const SHARD_COUNT: usize = 7;
    for i in 0..SHARD_COUNT {
        let frac = i as f32 / SHARD_COUNT as f32;
        let angle = frac * std::f32::consts::TAU + wreck_signed(entity_num, 70 + i as u32) * 0.32;
        let dist = breach_r * (0.72 + 0.38 * wreck_signed(entity_num, 80 + i as u32).abs());
        let pos = primary_bevy
            + Vec3::new(
                angle.cos() * dist,
                3.5 + 4.5 * wreck_signed(entity_num, 90 + i as u32).abs(),
                angle.sin() * dist,
            );
        // Peel upward and outward away from the blast center.
        let outward_tilt = (0.42 + 0.48 * wreck_signed(entity_num, 100 + i as u32).abs()).min(1.1);
        let twist = wreck_signed(entity_num, 110 + i as u32) * 0.45;
        let rot = (Quat::from_rotation_y(-angle)
            * Quat::from_rotation_z(-outward_tilt)
            * Quat::from_rotation_x(twist))
        .normalize();
        let w = (22.0 + 16.0 * wreck_signed(entity_num, 120 + i as u32).abs()) * plate_scale;
        let h = (26.0 + 20.0 * wreck_signed(entity_num, 130 + i as u32).abs()) * plate_scale;
        let thick = (2.4 + 1.8 * plate_scale).clamp(2.0, 5.5);
        let mat = match i % 3 {
            0 => kit.mat_charred.clone(),
            1 => kit.mat_burnt_rust.clone(),
            _ => kit.mat_hot_steel.clone(),
        };
        commands.spawn((
            Mesh3d(kit.shard_plate_mesh.clone()),
            MeshMaterial3d(mat),
            Transform {
                translation: pos,
                rotation: rot,
                scale: Vec3::new(thick, h, w),
            },
            ChildOf(root),
        ));
    }

    // 3. Twisted blackened structural ribs / beams jutting out of the ruptured hull & deck.
    const RIB_COUNT: usize = 5;
    for i in 0..RIB_COUNT {
        let base = if i < 3 { primary_bevy } else { secondary_bevy };
        let s1 = wreck_signed(entity_num, 150 + i as u32);
        let s2 = wreck_signed(entity_num, 160 + i as u32);
        let s3 = wreck_signed(entity_num, 170 + i as u32);
        let pos = base
            + Vec3::new(
                s1 * breach_r * 0.75,
                4.0 + s2.abs() * 6.0,
                s3 * breach_r * 0.75,
            );
        let rot = Quat::from_euler(
            EulerRot::YXZ,
            s1 * std::f32::consts::PI,
            0.35 + s2.abs() * 0.75,
            s3 * 0.85,
        );
        let len = (32.0 + 24.0 * s2.abs()) * plate_scale;
        let width = (14.0 + 6.0 * s3.abs()) * plate_scale;
        let mat = if i.is_multiple_of(2) {
            kit.mat_charred.clone()
        } else {
            kit.mat_burnt_rust.clone()
        };
        commands.spawn((
            Mesh3d(kit.bent_rib_mesh.clone()),
            MeshMaterial3d(mat),
            Transform {
                translation: pos,
                rotation: rot,
                scale: Vec3::new(width, len, width),
            },
            ChildOf(root),
        ));
    }

    // 4. Scattered charred wreckage debris resting beside the hull on the ground.
    for i in 0..3usize {
        let s1 = wreck_signed(entity_num, 190 + i as u32);
        let s2 = wreck_signed(entity_num, 200 + i as u32);
        let side = if i.is_multiple_of(2) { 1.0 } else { -1.0 };
        let pos_et = glam::Vec3::new(
            s1 * hull_len * 0.42,
            side * (hull_w * 0.58 + 14.0 + s2.abs() * 22.0),
            4.5,
        );
        let rot = Quat::from_euler(
            EulerRot::YXZ,
            s2 * std::f32::consts::PI,
            1.28 + s1 * 0.22,
            s2 * 0.35,
        );
        let sz = (18.0 + 14.0 * s1.abs()) * plate_scale;
        commands.spawn((
            Mesh3d(kit.shard_plate_mesh.clone()),
            MeshMaterial3d(if i == 1 {
                kit.mat_burnt_rust.clone()
            } else {
                kit.mat_charred.clone()
            }),
            Transform {
                translation: et_to_bevy_pos(pos_et),
                rotation: rot,
                scale: Vec3::new(3.0 * plate_scale, sz, sz * 0.85),
            },
            NotShadowCaster,
            ChildOf(root),
        ));
    }

    // 5. Flickering warm fiery PointLight illuminating the charred hull and surrounding ground.
    let base_intensity = if is_tracked_tank {
        420_000.0
    } else {
        280_000.0
    };
    let light_range = if is_tracked_tank { 520.0 } else { 380.0 };
    commands.spawn((
        PointLight {
            color: Color::srgb(1.0, 0.38, 0.07),
            intensity: base_intensity,
            range: light_range,
            shadow_maps_enabled: false,
            ..default()
        },
        WreckFireLight {
            base_intensity,
            phase: wreck_signed(entity_num, 220) * std::f32::consts::TAU,
        },
        Transform::from_translation(primary_bevy + Vec3::new(0.0, 26.0, 0.0)),
        ChildOf(root),
    ));

    // 6. Persistent roaring fire emitters (`presets.fx.fire`) and towering dark smoke column
    //    (`SortedSmokeEmitter::burning_tank`).
    if let Some(presets) = vfx_presets {
        let depth_mat = soft_depth.and_then(SoftParticleDepth::material);
        let (fire_fx, use_soft) = if depth_mat.is_some() {
            (presets.fx.fire_soft_depth.clone(), true)
        } else {
            (presets.fx.fire.clone(), false)
        };
        let fire_material =
            VfxSpriteTextures::material(&presets.sprites.flame_fire, depth_mat.as_ref());
        let primary_fire_size = (26.0 * plate_scale).clamp(15.0, 34.0);
        let secondary_fire_size = (18.0 * plate_scale).clamp(11.0, 24.0);

        for (offset, size, rate) in [
            (
                primary_bevy + Vec3::new(0.0, 6.0, 0.0),
                primary_fire_size,
                44.0_f32,
            ),
            (
                secondary_bevy + Vec3::new(0.0, 4.0, 0.0),
                secondary_fire_size,
                28.0_f32,
            ),
        ] {
            let mut ec = commands.spawn((
                ParticleEffect::new(fire_fx.clone()),
                fire_material.clone(),
                EffectSpawner::new(&SpawnerSettings::rate(rate.into())),
                EffectProperties::default().with_properties([
                    ("size".to_owned(), size.into()),
                    ("drift".to_owned(), Vec3::new(0.0, 32.0, 0.0).into()),
                ]),
                Transform::from_translation(offset),
                Visibility::Inherited,
                ChildOf(root),
            ));
            if use_soft {
                ec.insert(SoftDepthParticle);
            }
        }

        // Tall, dense dark soot smoke column rising high above the burning wreck.
        let mut smoke_spec = smoke_fairness_spec(vfx_quality, SmokeKind::BurningTank);
        smoke_spec.spawn_rate *= 1.35;
        smoke_spec.particle_size *= plate_scale.clamp(0.75, 1.25);
        let mut smoke = SortedSmokeEmitter::burning_tank(smoke_spec);
        smoke.tint = Vec4::new(0.32, 0.30, 0.28, 1.0);
        smoke.drift = Vec3::new(0.0, 24.0, 0.0);
        commands.spawn((
            smoke,
            LitParticleEmitter::new(LitParticleKind::ExplosionSmoke),
            Transform::from_translation(primary_bevy + Vec3::new(0.0, 18.0, 0.0)),
            Visibility::Inherited,
            ChildOf(root),
        ));
    }
}

/// Builds an explicit flat-shaded Bevy [`Mesh`] from indexed triangles (`positions`, `uvs`,
/// `tri_indices`) by duplicating each triangle's 3 vertices with their face normal.
fn build_flat_mesh(src_pos: &[[f32; 3]], src_uv: &[[f32; 2]], tri_indices: &[u32]) -> Mesh {
    let mut positions = Vec::with_capacity(tri_indices.len());
    let mut normals = Vec::with_capacity(tri_indices.len());
    let mut uvs = Vec::with_capacity(tri_indices.len());
    let mut indices = Vec::with_capacity(tri_indices.len());
    for tri in tri_indices.as_chunks::<3>().0 {
        let a = Vec3::from_array(src_pos[tri[0] as usize]);
        let b = Vec3::from_array(src_pos[tri[1] as usize]);
        let c = Vec3::from_array(src_pos[tri[2] as usize]);
        let n = (b - a).cross(c - a).normalize_or(Vec3::Y).to_array();
        for &idx in tri {
            let i = idx as usize;
            indices.push(positions.len() as u32);
            positions.push(src_pos[i]);
            normals.push(n);
            uvs.push(src_uv.get(i).copied().unwrap_or([0.0, 0.0]));
        }
    }
    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    mesh.insert_indices(Indices::U32(indices));
    mesh
}

/// Builds a jagged, asymmetric torn armor-plate shard mesh (unit thickness along X, unit height
/// along Y, unit width along Z) with crisp faceted normals.
fn build_torn_plate_mesh() -> Mesh {
    // 6-point jagged silhouette in the YZ plane, extruded across X = -0.5..+0.5 with a slight bend.
    let profile: [(f32, f32, f32); 6] = [
        (0.0, -0.45, -0.46),
        (0.04, 0.12, -0.50),
        (0.16, 0.54, -0.18),
        (0.22, 0.32, 0.12),
        (0.18, 0.62, 0.42),
        (0.02, -0.42, 0.48),
    ];
    let n = profile.len();
    let mut positions: Vec<[f32; 3]> = Vec::with_capacity(n * 2);
    let mut uvs: Vec<[f32; 2]> = Vec::with_capacity(n * 2);
    for &(bend, y, z) in &profile {
        positions.push([-0.5 + bend, y, z]);
        uvs.push([z + 0.5, y + 0.5]);
    }
    for &(bend, y, z) in &profile {
        positions.push([0.5 + bend, y, z]);
        uvs.push([z + 0.5, y + 0.5]);
    }
    let mut indices: Vec<u32> = Vec::new();
    // Front and back fan faces.
    for i in 1..(n - 1) {
        indices.extend_from_slice(&[0, i as u32, (i + 1) as u32]);
        indices.extend_from_slice(&[n as u32, (n + i + 1) as u32, (n + i) as u32]);
    }
    // Perimeter rim quads.
    for i in 0..n {
        let next = (i + 1) % n;
        let f0 = i as u32;
        let f1 = next as u32;
        let b0 = (n + i) as u32;
        let b1 = (n + next) as u32;
        indices.extend_from_slice(&[f0, b0, b1, f0, b1, f1]);
    }
    build_flat_mesh(&positions, &uvs, &indices)
}

/// Builds a rugged, irregular faceted slag mound mesh for the molten ember firebox core.
fn build_ember_slag_mesh() -> Mesh {
    let base = Sphere::new(0.5)
        .mesh()
        .ico(1)
        .expect("ico(1) ember slag mesh");
    let Some(bevy::mesh::VertexAttributeValues::Float32x3(raw_pos)) =
        base.attribute(Mesh::ATTRIBUTE_POSITION)
    else {
        return base;
    };
    let positions: Vec<[f32; 3]> = raw_pos
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let v = Vec3::from_array(*p);
            let crag = 0.78
                + 0.36
                    * ((v.x * 11.3 + v.z * 7.9 + idx as f32 * 0.7).sin()
                        * (v.y * 9.7 - v.z * 5.3).cos())
                    .abs();
            // Flatten bottom slightly so the slag mound sits naturally in the hull cavity.
            let y = if v.y < 0.0 { v.y * 0.45 } else { v.y * crag };
            [v.x * crag, y, v.z * crag]
        })
        .collect();
    let uvs: Vec<[f32; 2]> = positions.iter().map(|p| [p[0] + 0.5, p[2] + 0.5]).collect();
    let tri_indices: Vec<u32> = match base.indices() {
        Some(Indices::U32(v)) => v.clone(),
        Some(Indices::U16(v)) => v.iter().map(|&i| u32::from(i)).collect(),
        None => (0..positions.len() as u32).collect(),
    };
    build_flat_mesh(&positions, &uvs, &tri_indices)
}
