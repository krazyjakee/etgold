use super::*;

/// Battery's `lighthouse_light` beam frusta (`*63`) in ET model space, one quad per wall.
fn lighthouse_frusta() -> (Vec<[f32; 3]>, Vec<usize>) {
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    for sign in [1.0_f32, -1.0] {
        let near = [[-6.0, -19.0], [8.0, -19.0], [8.0, 19.0], [-6.0, 19.0]];
        let far = [[-22.0, -37.0], [24.0, -37.0], [24.0, 35.0], [-22.0, 35.0]];
        for i in 0..4 {
            let j = (i + 1) % 4;
            let base = positions.len();
            for (x, yz) in [
                (19.0, near[i]),
                (19.0, near[j]),
                (468.0, far[j]),
                (468.0, far[i]),
            ] {
                positions.push([sign * x, yz[0], yz[1]]);
            }
            indices.extend([base, base + 1, base + 2, base, base + 2, base + 3]);
        }
    }
    (positions, indices)
}

#[test]
fn fits_one_cone_per_lighthouse_frustum_with_the_lamp_at_the_narrow_end() {
    let (positions, indices) = lighthouse_frusta();
    let cones = fit_beam_cones(&positions, &indices);
    assert_eq!(cones.len(), 2);
    for cone in &cones {
        // Lamp end 19 units from the hub, pointing straight out along +/-X.
        assert!((cone.origin.x.abs() - 19.0).abs() < 1e-3);
        assert!((cone.axis.x.abs() - 1.0).abs() < 1e-3);
        assert_eq!(cone.axis.x.signum(), cone.origin.x.signum());
        assert!((cone.length - 449.0).abs() < 1.0);
        assert!(cone.radius > 10.0 && cone.radius < 20.0);
        assert!(cone.tip_radius() > 25.0 && cone.tip_radius() < 43.0);
    }
    assert!(cones[0].axis.dot(cones[1].axis) < -0.99);
}

#[test]
fn rejects_shapes_that_are_not_beams() {
    // A cube is not elongated.
    let cube: Vec<[f32; 3]> = (0..8)
        .map(|i| {
            [
                if i & 1 == 0 { -8.0 } else { 8.0 },
                if i & 2 == 0 { -8.0 } else { 8.0 },
                if i & 4 == 0 { -8.0 } else { 8.0 },
            ]
        })
        .collect();
    let indices: Vec<usize> = vec![0, 1, 2, 1, 2, 3, 4, 5, 6, 5, 6, 7, 0, 1, 4, 1, 4, 5];
    assert!(fit_beam_cones(&cube, &indices).is_empty());
    // Non-finite and out-of-range input degrade to "no beam".
    assert!(fit_beam_cones(&[[f32::NAN, 0.0, 0.0]], &[0, 0, 0]).is_empty());
    assert!(fit_beam_cones(&[[0.0, 0.0, 0.0]], &[0, 1, 2]).is_empty());
}

#[test]
fn hull_is_closed_outward_and_encloses_the_cone() {
    let cone = BeamCone {
        origin: Vec3::new(19.0, 0.0, 0.0),
        axis: Vec3::X,
        length: 1800.0,
        radius: 15.0,
        slope: 0.04,
    };
    let mesh = beam_hull_mesh(&cone);
    let positions = mesh
        .attribute(Mesh::ATTRIBUTE_POSITION)
        .and_then(|v| v.as_float3())
        .unwrap();
    let indices: Vec<usize> = mesh.indices().unwrap().iter().collect();
    assert_eq!(indices.len(), HULL_SIDES * 12);
    let centre = cone.origin + cone.axis * (cone.length * 0.5);
    for tri in indices.as_chunks::<3>().0 {
        let [a, b, c] = tri.map(|i| Vec3::from_array(positions[i]));
        let normal = (b - a).cross(c - a);
        assert!(
            normal.dot((a + b + c) / 3.0 - centre) > 0.0,
            "outward winding"
        );
    }
    // Every rim vertex lies on or outside the cone's surface.
    for p in &positions[..2 * HULL_SIDES] {
        let d = Vec3::from_array(*p) - cone.origin;
        let t = d.dot(cone.axis);
        let radial = (d - cone.axis * t).length();
        assert!(radial >= cone.radius + cone.slope * t);
    }
}

#[test]
fn detects_stock_beam_shader_only() {
    let mut lib = etgold_shader::ShaderLibrary::new();
    lib.add_script(
        r"
            textures/sfx/beam_dusty2
            {
                cull none
                surfaceparm trans
                {
                    map textures/sfx/beam_1.tga
                    blendFunc add
                }
            }
            textures/sfx/beam_wall
            {
                {
                    map textures/sfx/beam_1.tga
                }
            }
            ",
    );
    assert!(is_light_beam_shader(
        lib.get("textures/sfx/beam_dusty2").unwrap()
    ));
    assert!(!is_light_beam_shader(
        lib.get("textures/sfx/beam_wall").unwrap()
    ));
}

#[test]
fn beam_fog_tag_round_trips_and_clamps_endpoints() {
    let tag = pack_beam_fog_tag(0.25, 0.75);
    let (lamp, tip) = unpack_beam_fog_tag(tag);
    assert!((lamp - 0.25).abs() < 1e-4, "lamp={lamp}");
    assert!((tip - 0.75).abs() < 1e-4, "tip={tip}");

    assert_eq!(
        unpack_beam_fog_tag(pack_beam_fog_tag(-1.0, 2.5)),
        (0.0, 1.0)
    );
    assert_eq!(
        unpack_beam_fog_tag(pack_beam_fog_tag(f32::NAN, f32::INFINITY)),
        (0.0, 0.0)
    );
    assert!(LIGHT_BEAM_SHADER_SOURCE.contains("mesh_functions::get_tag(in.instance_index)"));
    assert!(
        LIGHT_BEAM_SHADER_SOURCE
            .contains("mesh_functions::get_world_from_local(in.instance_index)")
    );
}

#[test]
fn camera_movement_and_beam_rotation_update_mesh_tag_without_mutating_material() {
    use super::super::fog::FogSpec;

    #[derive(Resource, Default)]
    struct MaterialMutated(bool);

    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>()
        .init_resource::<Assets<LightBeamMaterial>>()
        .init_resource::<MaterialMutated>()
        .insert_resource(GlobalFogState {
            map: FogSpec::from_fog_parms(&etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 2000.0,
            }),
            ..default()
        })
        .add_systems(
            Update,
            (
                update_light_beams_system,
                |mats: Res<Assets<LightBeamMaterial>>, mut flag: ResMut<MaterialMutated>| {
                    flag.0 = mats.is_changed();
                },
            )
                .chain(),
        );

    let cam = app
        .world_mut()
        .spawn((
            Camera3d::default(),
            GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 500.0)),
        ))
        .id();

    let cone = BeamCone {
        origin: Vec3::new(0.0, 0.0, 0.0),
        axis: Vec3::NEG_Z,
        length: 400.0,
        radius: 12.0,
        slope: 0.03,
    };
    let bundle = {
        let world = app.world_mut();
        let mut meshes = Assets::<Mesh>::default();
        let mut mats = world.resource_mut::<Assets<LightBeamMaterial>>();
        light_beam_bundle(cone, &Transform::IDENTITY, &mut meshes, &mut mats)
    };
    let beam = app.world_mut().spawn((bundle, Transform::IDENTITY)).id();

    // Frame 1 initializes fog_color on the material and packs fog alpha into MeshTag.
    app.update();
    let initial_tag = app.world().get::<MeshTag>(beam).expect("MeshTag").clone();
    let (lamp0, tip0) = unpack_beam_fog_tag(initial_tag.clone());
    assert!(lamp0 > 0.0 && tip0 > lamp0, "lamp0={lamp0}, tip0={tip0}");

    // Frame 2: moving the camera and spinning the beam updates MeshTag with zero material mutation.
    app.world_mut()
        .entity_mut(cam)
        .insert(GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 1100.0)));
    app.world_mut()
        .entity_mut(beam)
        .insert(Transform::from_rotation(Quat::from_rotation_y(0.6)));
    app.update();

    assert!(
        !app.world().resource::<MaterialMutated>().0,
        "moving camera and rotating beam must never call Assets<LightBeamMaterial>::get_mut"
    );
    let moved_tag = app.world().get::<MeshTag>(beam).expect("MeshTag").clone();
    assert_ne!(
        moved_tag, initial_tag,
        "per-instance MeshTag must reflect the new camera depth"
    );
}

#[test]
fn spotlight_bundle_is_subtle_aligned_and_reaches_battery_base() {
    let (positions, indices) = lighthouse_frusta();
    let cones = fit_beam_cones(&positions, &indices);
    assert_eq!(cones.len(), 2);

    let mut world = World::new();
    for cone in cones {
        let ent = world.spawn(light_beam_spotlight_bundle(cone, true)).id();
        let spot = world.get::<SpotLight>(ent).expect("SpotLight");
        let tf = world.get::<Transform>(ent).expect("Transform");
        let layers = world.get::<RenderLayers>(ent).expect("RenderLayers");

        // Must reach across the bay to the Battery base (~2000–4500u) and light baked walls.
        assert!(spot.range >= 5000.0 && spot.range <= SPOT_MAX_RANGE);
        assert!(spot.affects_lightmapped_mesh_diffuse);
        assert!(spot.shadow_maps_enabled);
        assert!(spot.shadow_map_near_z >= 32.0);
        assert!(spot.inner_angle >= SPOT_MIN_INNER_ANGLE);
        assert!(spot.outer_angle > spot.inner_angle);
        assert!(
            layers.intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER)),
            "shadow-casting beam spotlight must include SUN_SHADOW_CASTER_LAYER"
        );

        // Offset forward past the lighthouse lantern enclosure.
        let forward_shift = (tf.translation - cone.origin).dot(cone.axis);
        assert!(
            (forward_shift - SPOT_ORIGIN_OFFSET).abs() < 1e-2,
            "forward_shift={forward_shift}"
        );

        // Horizontal azimuth stays aligned with the beam while pitching gently downward.
        let dir = tf.forward().as_vec3();
        assert!(dir.y < -0.05 && dir.y > -0.20, "dir.y={}", dir.y);
        let dir_xz = Vec2::new(dir.x, dir.z).normalize();
        let axis_xz = Vec2::new(cone.axis.x, cone.axis.z).normalize();
        assert!(
            dir_xz.dot(axis_xz) > 0.999,
            "spotlight azimuth must match volumetric shaft"
        );

        // Subtle diffuse lift (~0.06..0.20 linear on diffuse_color) at 2500u under EV100=9.7.
        let d = 2500.0_f32;
        let rf = (d * d) / (spot.range * spot.range);
        let smooth = (1.0 - rf * rf).clamp(0.0, 1.0);
        let atten = (smooth * smooth) / (d * d);
        let exposure = 2.0_f32.powf(-9.7) / 1.2;
        let diffuse_lift = (spot.intensity / (4.0 * std::f32::consts::PI * std::f32::consts::PI))
            * atten
            * exposure;
        assert!(
            (0.08..0.30).contains(&diffuse_lift),
            "expected subtle diffuse lift at 2500u, got {diffuse_lift}"
        );
    }
}

#[test]
fn update_light_beams_syncs_spotlight_visibility_and_shadow_layers_with_settings() {
    let mut app = App::new();
    app.init_resource::<Assets<LightBeamMaterial>>()
        .init_resource::<GlobalFogState>()
        .insert_resource(RenderSettings::default())
        .add_systems(Update, update_light_beams_system);

    let cone = BeamCone {
        origin: Vec3::new(19.0, 0.0, 0.0),
        axis: Vec3::X,
        length: 449.0,
        radius: 14.0,
        slope: 0.04,
    };
    let spot_ent = app
        .world_mut()
        .spawn(light_beam_spotlight_bundle(cone, true))
        .id();

    app.update();
    assert_eq!(
        *app.world().get::<Visibility>(spot_ent).unwrap(),
        Visibility::Inherited
    );
    assert!(
        app.world()
            .get::<SpotLight>(spot_ent)
            .unwrap()
            .shadow_maps_enabled
    );
    assert!(
        app.world()
            .get::<RenderLayers>(spot_ent)
            .unwrap()
            .intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER))
    );

    // Disabling shadows via r_shadowQuality 0 drops shadow casting + SUN_SHADOW_CASTER_LAYER.
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .overrides
        .shadow_quality = Some(0);
    app.update();
    assert_eq!(
        *app.world().get::<Visibility>(spot_ent).unwrap(),
        Visibility::Inherited
    );
    assert!(
        !app.world()
            .get::<SpotLight>(spot_ent)
            .unwrap()
            .shadow_maps_enabled
    );
    assert!(
        !app.world()
            .get::<RenderLayers>(spot_ent)
            .unwrap()
            .intersects(&RenderLayers::layer(SUN_SHADOW_CASTER_LAYER))
    );

    // Switching to Classic hides the spotlight and keeps shadows off.
    app.world_mut().resource_mut::<RenderSettings>().preset = VisualPreset::Classic;
    app.update();
    assert_eq!(
        *app.world().get::<Visibility>(spot_ent).unwrap(),
        Visibility::Hidden
    );
    assert!(
        !app.world()
            .get::<SpotLight>(spot_ent)
            .unwrap()
            .shadow_maps_enabled
    );
}
