use std::time::Duration;

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_physics::{ClipMap, MASK_SOLID};

use super::fade::*;
use super::sources::*;
use super::spawn::*;
use super::update::*;
use crate::render::et_to_bevy_pos;
use crate::render::fog::MapCollision;
use crate::render::image_quality::{RenderCvarState, linear_to_srgb_u8_exact};
use crate::vfx::ActiveSmokePlume;

fn flare_view_cone_weight(to_flare: Vec3, forward: Vec3, fov_x: f32, fov_y: f32) -> f32 {
    let (cos_inner, cos_outer) = view_cone_cos_bounds(fov_x, fov_y);
    cone_weight_from_cos(
        to_flare.normalize_or_zero(),
        forward.normalize_or_zero(),
        cos_inner,
        cos_outer,
    )
}

#[test]
fn flare_fades_out_when_occluded_and_back_in() {
    let mut fade = FlareFade::default();
    // r_flareFade 7: fully visible after 1/7 s.
    for _ in 0..10 {
        fade.step_toward(1.0, 1.0 / 60.0, 7.0);
    }
    assert!(fade.visible);
    assert!((fade.intensity - 1.0).abs() < 1e-6);

    // Acceptance: corona sprites fade out when occluded (not pop).
    fade.step_toward(0.0, 1.0 / 60.0, 7.0);
    assert!(fade.intensity > 0.8 && fade.intensity < 1.0);
    for _ in 0..9 {
        fade.step_toward(0.0, 1.0 / 60.0, 7.0);
    }
    assert_eq!(fade.intensity, 0.0);
    assert!(!fade.visible);

    fade.step_toward(1.0, 0.05, 7.0);
    assert!((fade.intensity - 0.35).abs() < 1e-5);
    fade.reset();
    assert_eq!(fade, FlareFade::default());
}

#[test]
fn flare_size_is_screen_constant() {
    let fov = 90.0_f32.to_radians();
    let near = flare_world_half_size(100.0, 40.0, 1.0, fov);
    let far = flare_world_half_size(1000.0, 40.0, 1.0, fov);
    // Linear in depth (constant screen size) plus ET's 8 px / depth term.
    assert!((near - 2.0 * (6.25 + 8.0)).abs() < 1e-3);
    assert!((far - 2.0 * (62.5 + 8.0)).abs() < 1e-2);
}

#[test]
fn corona_anchors_onto_its_lamp_fixture_not_the_bracket() {
    // Stock Gold Rush wall lantern: `bel_lamp_2k_gm` (modelscale 0.5) hanging from a
    // `bel_lamp_arm_gm` bracket (yaw 90), with the corona 6 units in front of the lantern.
    let origin = Vec3::new(100.0, 200.0, 300.0);
    let lamp = fixture_world_bounds(
        origin,
        Vec3::ZERO,
        Vec3::splat(0.5),
        Vec3::new(-9.1, -9.4, 0.1),
        Vec3::new(9.3, 9.3, 34.8),
    )
    .expect("lantern is a fixture");
    let arm = fixture_world_bounds(
        origin,
        Vec3::new(0.0, 90.0, 0.0),
        Vec3::ONE,
        Vec3::new(-1.5, -2.9, -3.1),
        Vec3::new(1.4, 26.1, 13.4),
    )
    .expect("bracket is small enough to be a candidate");
    let corona = origin + Vec3::new(6.0, 0.0, 7.0);
    let anchor = corona_fixture_anchor(corona, &[arm, lamp]).expect("anchored");
    // Moved onto the lantern's vertical axis, keeping the mapper's height.
    assert!((anchor - (origin + Vec3::new(0.0, 0.0, 7.0))).length() < 0.2);
    // The bracket alone never drags the glow along the arm.
    assert_eq!(corona_fixture_anchor(corona, &[arm]), None);

    // Coronas away from any fixture keep their origin, and big props are not fixtures.
    assert_eq!(
        corona_fixture_anchor(origin + Vec3::new(40.0, 0.0, 7.0), &[arm, lamp]),
        None
    );
    assert_eq!(
        fixture_world_bounds(
            origin,
            Vec3::ZERO,
            Vec3::ONE,
            Vec3::splat(-64.0),
            Vec3::splat(64.0)
        ),
        None
    );
    assert_eq!(
        fixture_world_bounds(
            Vec3::splat(f32::NAN),
            Vec3::ZERO,
            Vec3::ONE,
            Vec3::splat(-4.0),
            Vec3::splat(4.0)
        ),
        None
    );
}

#[test]
fn billboard_size_is_screen_constant_up_close_and_world_capped_far_away() {
    let fov = 90.0_f32.to_radians();
    let near = flare_billboard_half_size(100.0, 40.0, 2.0, fov);
    let screen = flare_world_half_size(100.0, 40.0, 2.0, fov) * CORONA_HALO_EXPANSION;
    assert!((near - screen).abs() < 1e-4);
    // Far lamps stop growing in world space, so their glow shrinks with perspective.
    let far = flare_billboard_half_size(2000.0, 40.0, 2.0, fov);
    assert!((far - 2.0 * CORONA_MAX_WORLD_HALF_PER_SCALE).abs() < 1e-4);
    assert_eq!(far, flare_billboard_half_size(4000.0, 40.0, 2.0, fov));
}

#[test]
fn flare_colours_are_decoded_from_display_space() {
    assert!((flare_linear_color(Vec3::ONE) - Vec3::ONE).length() < 1e-4);
    assert_eq!(flare_linear_color(Vec3::ZERO), Vec3::ZERO);
    // Gold Rush lamp amber stays warm instead of washing out to near-white.
    let amber = flare_linear_color(Vec3::new(1.0, 0.858_824, 0.713_726));
    assert!(
        (amber - Vec3::new(1.0, 0.708, 0.468)).length() < 0.01,
        "{amber}"
    );
    assert_eq!(flare_linear_color(Vec3::splat(f32::NAN)), Vec3::ZERO);
}

#[test]
fn coronas_and_flare_surfaces_are_extracted() {
    let ents = etgold_bsp::parse_entities(
        "{\n\"classname\" \"corona\"\n\"origin\" \"10 20 30\"\n\"_color\" \"1 0.5 0\"\n\"scale\" \"2\"\n}\n\
         {\n\"classname\" \"corona\"\n\"origin\" \"0 0 0\"\n\"targetname\" \"lamp\"\n}\n\
         {\n\"classname\" \"corona\"\n\"origin\" \"5 5 5\"\n}\n",
    )
    .expect("entities");
    let colors: Vec<Vec3> = ents.iter().map(corona_color).collect();
    assert!((colors[0] - Vec3::new(1.0, 128.0 / 255.0, 0.0)).length() < 0.01);
    assert_eq!(colors[2], Vec3::ONE);
}

#[derive(Resource, Default, Debug)]
struct FlareChurn {
    billboard: bool,
    transform: bool,
    material_handle: bool,
    materials: bool,
}

#[test]
fn steady_state_flares_write_nothing_and_share_full_intensity_material() {
    // a stationary view of fully faded-in flares mutates no component or asset, and
    // same-colour flares draw with one shared material.
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<MapCollision>()
        .init_resource::<Assets<StandardMaterial>>()
        .init_resource::<FlareChurn>()
        .add_systems(
            Update,
            (
                update_flares_system,
                |flares: Query<(
                    Ref<FlareBillboard>,
                    Ref<Transform>,
                    Ref<MeshMaterial3d<StandardMaterial>>,
                )>,
                 materials: Res<Assets<StandardMaterial>>,
                 mut churn: ResMut<FlareChurn>| {
                    *churn = FlareChurn {
                        billboard: flares.iter().any(|f| f.0.is_changed()),
                        transform: flares.iter().any(|f| f.1.is_changed()),
                        material_handle: flares.iter().any(|f| f.2.is_changed()),
                        materials: materials.is_changed(),
                    };
                },
            )
                .chain(),
        );
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
        Projection::Perspective(PerspectiveProjection::default()),
    ));
    let (shared, privates) = {
        let mut mats = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
        let shared = mats.add(StandardMaterial::default());
        let privates = [
            mats.add(StandardMaterial::default()),
            mats.add(StandardMaterial::default()),
        ];
        (shared, privates)
    };
    let flares: Vec<Entity> = privates
        .iter()
        .enumerate()
        .map(|(i, private)| {
            app.world_mut()
                .spawn((
                    FlareBillboard {
                        source: FlareSource {
                            origin: Vec3::new(i as f32 * 20.0, 400.0, 0.0),
                            color: Vec3::ONE,
                            scale: 1.0,
                            kind: FlareKind::Corona,
                        },
                        fade: FlareFade::default(),
                        material: private.clone(),
                        applied: 0.0,
                        shared: Some(shared.clone()),
                        last_trace: None,
                    },
                    MeshMaterial3d(private.clone()),
                    Transform::default(),
                    Visibility::Hidden,
                ))
                .id()
        })
        .collect();

    // Fade in (r_flareFade 7: fully visible after ~1/7 s).
    for _ in 0..20 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
        app.update();
    }
    for &flare in &flares {
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<StandardMaterial>>(flare)
                .unwrap()
                .0,
            shared,
            "fully faded-in flares batch on the shared material"
        );
        assert_eq!(
            *app.world().get::<Visibility>(flare).unwrap(),
            Visibility::Inherited
        );
    }

    for _ in 0..3 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs_f32(1.0 / 60.0));
        app.update();
        let churn = app.world().resource::<FlareChurn>();
        assert!(
            !churn.billboard && !churn.transform && !churn.material_handle && !churn.materials,
            "{churn:?}"
        );
    }

    // Culled flares reset their fade once, then stay untouched.
    app.world_mut().resource_mut::<RenderCvarState>().coronas = 0;
    app.update();
    assert!(app.world().resource::<FlareChurn>().billboard);
    app.update();
    let churn = app.world().resource::<FlareChurn>();
    assert!(!churn.billboard && !churn.materials, "{churn:?}");
}

#[test]
fn active_smoke_plume_occludes_flares_and_fades_them_out() {
    use std::time::Duration;

    use crate::vfx::{COVERT_SMOKE_CORE_OPACITY, SmokeKind};

    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<MapCollision>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_systems(Update, update_flares_system);

    let mat = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());

    // Camera at origin looking down -Z (ET +Y = (0, 1, 0), Bevy -Z = (0, 0, -1)).
    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
        Projection::Perspective(PerspectiveProjection::default()),
    ));

    // Corona directly ahead at ET (0, 400, 0) -> Bevy (0, 0, -400).
    let flare_entity = app
        .world_mut()
        .spawn((
            FlareBillboard {
                source: FlareSource {
                    origin: Vec3::new(0.0, 400.0, 0.0),
                    color: Vec3::ONE,
                    scale: 1.0,
                    kind: FlareKind::Corona,
                },
                fade: FlareFade {
                    visible: true,
                    intensity: 1.0,
                },
                material: mat,
                applied: 1.0,
                shared: None,
                last_trace: None,
            },
            Transform::default(),
            Visibility::Inherited,
        ))
        .id();

    // Spawn a Covert Ops smoke plume right on the sightline at Bevy (0, 0, -200).
    let smoke_entity = app
        .world_mut()
        .spawn(ActiveSmokePlume {
            kind: SmokeKind::CovertSmoke,
            center: Vec3::new(0.0, 0.0, -200.0),
            occlusion_radius: 100.0,
            core_opacity: COVERT_SMOKE_CORE_OPACITY,
            elapsed_sec: 4.0,
            duration_sec: 15.0,
        })
        .id();

    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.5));
    app.update();

    let flare = app
        .world()
        .get::<FlareBillboard>(flare_entity)
        .expect("flare");
    assert!(!flare.fade.visible, "smoke must occlude flare sightline");
    assert_eq!(flare.fade.intensity, 0.0);
    assert_eq!(
        *app.world().get::<Visibility>(flare_entity).expect("vis"),
        Visibility::Hidden
    );

    // Removing the smoke plume lets the flare fade back in.
    app.world_mut().despawn(smoke_entity);
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.5));
    app.update();

    let flare = app
        .world()
        .get::<FlareBillboard>(flare_entity)
        .expect("flare");
    assert!(flare.fade.visible);
    assert!(flare.fade.intensity > 0.5);
}

fn box_clip(mins: glam::Vec3, maxs: glam::Vec3) -> ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspModel, BspNode,
        BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let mut planes = vec![BspPlane {
        normal: glam::Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    for (normal, dist) in [
        (glam::Vec3::X, maxs.x),
        (-glam::Vec3::X, -mins.x),
        (glam::Vec3::Y, maxs.y),
        (-glam::Vec3::Y, -mins.y),
        (glam::Vec3::Z, maxs.z),
        (-glam::Vec3::Z, -mins.z),
    ] {
        brush_sides.push(BspBrushSide {
            plane_num: planes.len() as i32,
            shader_num: 0,
        });
        planes.push(BspPlane { normal, dist });
    }
    let leaf = |cluster: i32, lmins: [i32; 3], lmaxs: [i32; 3]| BspLeaf {
        cluster,
        area: 0,
        mins: lmins,
        maxs: lmaxs,
        first_leaf_face: 0,
        num_leaf_faces: 0,
        first_leaf_brush: 0,
        num_leaf_brushes: 1,
    };
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: vec![BspShader {
            name: "textures/common/solid".to_owned(),
            surface_flags: 0,
            content_flags: etgold_physics::CONTENTS_SOLID as i32,
        }],
        planes,
        nodes: vec![BspNode {
            plane: 0,
            children: [-1, -2],
            mins: [-4096; 3],
            maxs: [4096; 3],
        }],
        leaves: vec![
            leaf(0, [0, -4096, -4096], [4096; 3]),
            leaf(1, [-4096; 3], [0, 4096, 4096]),
        ],
        leaf_faces: Vec::new(),
        leaf_brushes: vec![0],
        models: vec![BspModel {
            mins: glam::Vec3::splat(-4096.0),
            maxs: glam::Vec3::splat(4096.0),
            first_face: 0,
            num_faces: 0,
            first_brush: 0,
            num_brushes: 1,
        }],
        brushes: vec![BspBrush {
            first_side: 0,
            num_sides: 6,
            shader_num: 0,
        }],
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    ClipMap::from_bsp(&bsp)
}

#[test]
fn multipoint_probe_clears_lamp_hood_and_blocks_behind_wall() {
    let eye = Vec3::new(0.0, 0.0, 64.0);
    let source = FlareSource {
        origin: Vec3::new(0.0, 200.0, 64.0),
        color: Vec3::ONE,
        scale: 1.0,
        kind: FlareKind::Corona,
    };

    // Thin streetlamp post/hood centered directly on the corona origin: a single point trace
    // hits it (self-occlusion), but the multi-point clearance cluster sees around the fixture.
    let post_clip = box_clip(
        glam::Vec3::new(-2.0, 198.0, 62.0),
        glam::Vec3::new(2.0, 202.0, 70.0),
    );
    assert!(
        post_clip
            .box_trace(eye, source.origin, Vec3::ZERO, Vec3::ZERO, 0, MASK_SOLID)
            .fraction
            < 1.0,
        "single-point ray should hit the lamp fixture"
    );
    assert_eq!(
        flare_visibility_fraction(&post_clip, eye, source),
        1.0,
        "multi-point clearance cluster must keep streetlamp visible past its own hood/post"
    );

    // Full solid wall between viewer and lamp blocks every probe.
    let wall_clip = box_clip(
        glam::Vec3::new(-128.0, 96.0, 0.0),
        glam::Vec3::new(128.0, 104.0, 128.0),
    );
    assert_eq!(
        flare_visibility_fraction(&wall_clip, eye, source),
        0.0,
        "solid wall must still occlude the flare completely"
    );
}

#[test]
fn view_cone_weight_covers_screen_corners_and_fades_smoothly() {
    let fov_y = 73.7_f32.to_radians();
    let fov_x = 2.0 * ((fov_y * 0.5).tan() * (16.0 / 9.0)).atan();
    // Screen corner lies outside horizontal half-FOV but inside viewport diagonal.
    let corner_dir = Vec3::new((fov_x * 0.5).tan() * 0.98, 1.0, (fov_y * 0.5).tan() * 0.98);
    assert_eq!(
        flare_view_cone_weight(corner_dir, Vec3::Y, fov_x, fov_y),
        1.0,
        "new diagonal cone must keep screen-corner lights at full weight"
    );

    // Just past the screen corner: smooth feather between 0 and 1.
    let diag = (fov_x * 0.5).tan().hypot((fov_y * 0.5).tan()).atan();
    let mid_margin = diag + VIEW_CONE_MARGIN_RAD * 0.5;
    let margin_dir = Vec3::new(mid_margin.sin(), mid_margin.cos(), 0.0);
    let w = flare_view_cone_weight(margin_dir, Vec3::Y, fov_x, fov_y);
    assert!(w > 0.1 && w < 0.9, "expected smooth feather, got {w}");

    // Behind camera: zero weight, and `update_flares_system` fades instead of hard-resetting.
    assert_eq!(
        flare_view_cone_weight(Vec3::NEG_Y, Vec3::Y, fov_x, fov_y),
        0.0
    );
    let mut fade = FlareFade {
        visible: true,
        intensity: 1.0,
    };
    fade.step_toward(0.0, 1.0 / 60.0, 7.0);
    assert!(
        fade.intensity > 0.8 && fade.intensity < 1.0,
        "turning away must fade smoothly rather than hard-resetting to 0"
    );
}

#[test]
fn simulated_corona_profile_has_bright_core_smooth_halo_and_zero_edge() {
    let center = corona_halo_radiance(0.0, 0.0);
    let mid_core = corona_halo_radiance(0.15, 0.0);
    let near_halo = corona_halo_radiance(0.30, 0.0);
    let outer_halo = corona_halo_radiance(0.50, 0.0);
    let far_halo = corona_halo_radiance(0.80, 0.0);
    let edge = corona_halo_radiance(1.0, 0.0);
    let corner = corona_halo_radiance(0.85, 0.85);
    assert!((center - 1.0).abs() < 1e-5, "hot core center = {center}");
    assert!(mid_core > near_halo && near_halo > outer_halo && outer_halo > far_halo);
    assert!(
        mid_core < center && mid_core > 0.02,
        "tight inner core = {mid_core}"
    );
    assert!(
        outer_halo < 5e-4 && far_halo < 1e-5,
        "outer halo must stay tightly suppressed to prevent night-plaster haze (#4): \
         r=0.50 -> {outer_halo}, r=0.80 -> {far_halo}"
    );
    // Added linear radiance at r = 0.50 must encode to < 2/255 sRGB on dark plaster.
    assert!(
        linear_to_srgb_u8_exact(outer_halo * CORONA_HDR_GAIN) <= 1,
        "outer halo sRGB code on black should be negligible"
    );
    assert_eq!(edge, 0.0, "quad edge must be exact zero");
    assert_eq!(corner, 0.0, "quad corner must be exact zero");

    let img = simulated_corona_image();
    assert_eq!(img.asset_usage, RenderAssetUsages::RENDER_WORLD);
    assert!(img.texture_descriptor.mip_level_count > 1);
}

#[test]
fn dynamic_corona_follows_parent_as_root_shares_materials_and_despawns_with_parent() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<MapCollision>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_systems(Update, update_flares_system);

    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
        Projection::Perspective(PerspectiveProjection::default()),
    ));

    let parent_a = app
        .world_mut()
        .spawn(GlobalTransform::from(Transform::from_translation(
            et_to_bevy_pos(Vec3::new(0.0, 300.0, 0.0)),
        )))
        .id();
    let parent_b = app
        .world_mut()
        .spawn(GlobalTransform::from(Transform::from_translation(
            et_to_bevy_pos(Vec3::new(20.0, 300.0, 0.0)),
        )))
        .id();

    let mut cache = FlareMaterials::default();
    let (corona_a, corona_b) = {
        let tex = Handle::default();
        let quad = Handle::default();
        let bundle_a = {
            let mut mats = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
            corona_billboard_bundle(
                parent_a,
                Vec3::new(1.0, 0.9, 0.8),
                1.0,
                quad.clone(),
                &tex,
                &mut cache,
                &mut mats,
            )
        };
        let bundle_b = {
            let mut mats = app.world_mut().resource_mut::<Assets<StandardMaterial>>();
            corona_billboard_bundle(
                parent_b,
                Vec3::new(1.0, 0.9, 0.8),
                1.0,
                quad,
                &tex,
                &mut cache,
                &mut mats,
            )
        };
        let a = app.world_mut().spawn(bundle_a).id();
        let b = app.world_mut().spawn(bundle_b).id();
        (a, b)
    };

    // Both dynamic coronas are root entities (no `ChildOf`) and share one full-intensity mat.
    assert!(app.world().get::<ChildOf>(corona_a).is_none());
    assert!(app.world().get::<ChildOf>(corona_b).is_none());
    assert_eq!(cache.shared.len(), 1);
    assert_eq!(
        app.world().resource::<Assets<StandardMaterial>>().len(),
        1,
        "no per-entity private fading materials allocated upfront"
    );

    // One partial fade frame lazily allocates private fading materials.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_secs_f32(0.05));
    app.update();
    assert_ne!(
        app.world()
            .get::<FlareBillboard>(corona_a)
            .unwrap()
            .material,
        Handle::default()
    );

    // Reaching full intensity returns both coronas to the shared handle and drops privates.
    for _ in 0..10 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs_f32(0.05));
        app.update();
    }
    assert_eq!(
        app.world()
            .get::<FlareBillboard>(corona_a)
            .unwrap()
            .material,
        Handle::default()
    );
    assert_eq!(
        app.world()
            .get::<MeshMaterial3d<StandardMaterial>>(corona_a)
            .unwrap()
            .0,
        app.world()
            .get::<MeshMaterial3d<StandardMaterial>>(corona_b)
            .unwrap()
            .0
    );

    // Despawning parent_a automatically reaps corona_a on the next flare update.
    app.world_mut().despawn(parent_a);
    app.update();
    assert!(app.world().get_entity(corona_a).is_err());
    assert!(app.world().get_entity(corona_b).is_ok());
}

fn empty_clip_map() -> ClipMap {
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
    };
    let bsp = BspMap {
        header: BspHeader {
            magic: BSP_MAGIC,
            version: BSP_VERSION,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; LUMP_COUNT],
        },
        entities: Vec::new(),
        shaders: Vec::new(),
        planes: Vec::new(),
        nodes: Vec::new(),
        leaves: Vec::new(),
        leaf_faces: Vec::new(),
        leaf_brushes: Vec::new(),
        models: Vec::new(),
        brushes: Vec::new(),
        brush_sides: Vec::new(),
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };
    ClipMap::from_bsp(&bsp)
}

#[test]
fn flare_occlusion_traces_are_round_robin_budgeted_across_frames() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .insert_resource(MapCollision {
            clip: Some(empty_clip_map().into()),
        })
        .init_resource::<Assets<StandardMaterial>>()
        .add_systems(Update, update_flares_system);

    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
        Projection::Perspective(PerspectiveProjection::default()),
    ));

    let shared = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let count = MAX_FLARE_TRACES_PER_FRAME * 3;
    let entities: Vec<Entity> = (0..count)
        .map(|i| {
            app.world_mut()
                .spawn((
                    FlareBillboard {
                        source: FlareSource {
                            origin: Vec3::new((i as f32 - 12.0) * 8.0, 400.0, 0.0),
                            color: Vec3::ONE,
                            scale: 1.0,
                            kind: FlareKind::Corona,
                        },
                        fade: FlareFade::default(),
                        material: Handle::default(),
                        applied: 0.0,
                        shared: Some(shared.clone()),
                        last_trace: None,
                    },
                    MeshMaterial3d(shared.clone()),
                    Transform::default(),
                    Visibility::Hidden,
                ))
                .id()
        })
        .collect();

    let traced_count = |world: &World| {
        entities
            .iter()
            .filter(|&&e| world.get::<FlareBillboard>(e).unwrap().last_trace.is_some())
            .count()
    };

    // Frame 1 traces at most MAX_FLARE_TRACES_PER_FRAME flares.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(1.0 / 60.0));
    app.update();
    assert_eq!(traced_count(app.world()), MAX_FLARE_TRACES_PER_FRAME);

    // Frame 2 advances the round-robin cursor to trace the next slice.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(1.0 / 60.0));
    app.update();
    assert_eq!(traced_count(app.world()), MAX_FLARE_TRACES_PER_FRAME * 2);

    // Frame 3 finishes tracing all 3*N flares without starving any entity.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(1.0 / 60.0));
    app.update();
    assert_eq!(traced_count(app.world()), count);
}

#[test]
fn fading_flares_share_quantized_palette_without_per_flare_material_churn() {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<MapCollision>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_systems(Update, update_flares_system);

    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
        Projection::Perspective(PerspectiveProjection::default()),
    ));

    let shared = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());
    let entities: Vec<Entity> = (0..12)
        .map(|i| {
            app.world_mut()
                .spawn((
                    FlareBillboard {
                        source: FlareSource {
                            origin: Vec3::new((i as f32 - 6.0) * 16.0, 400.0, 0.0),
                            color: Vec3::new(1.0, 0.85, 0.7),
                            scale: 1.0,
                            kind: FlareKind::Corona,
                        },
                        fade: FlareFade::default(),
                        material: Handle::default(),
                        applied: 0.0,
                        shared: Some(shared.clone()),
                        last_trace: None,
                    },
                    MeshMaterial3d(shared.clone()),
                    Transform::default(),
                    Visibility::Hidden,
                ))
                .id()
        })
        .collect();

    // Partial fade step: all 12 flares share ONE quantized palette material handle.
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.05));
    app.update();
    let first_handle = app
        .world()
        .get::<MeshMaterial3d<StandardMaterial>>(entities[0])
        .unwrap()
        .0
        .clone();
    assert_ne!(first_handle, shared);
    for &e in &entities[1..] {
        assert_eq!(
            app.world()
                .get::<MeshMaterial3d<StandardMaterial>>(e)
                .unwrap()
                .0,
            first_handle,
            "same-colour fading flares must share one quantized palette material"
        );
    }
    assert_eq!(
        app.world().resource::<Assets<StandardMaterial>>().len(),
        2,
        "1 shared full material + 1 shared fading palette step for all 12 flares"
    );

    // Complete a full fade-in cycle to warm the palette, then reset and fade in again:
    // zero additional materials should be allocated on subsequent fade cycles.
    for _ in 0..8 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.02));
        app.update();
    }
    let warmed_count = app.world().resource::<Assets<StandardMaterial>>().len();
    assert!(warmed_count <= usize::from(FLARE_FADE_STEPS));

    for &e in &entities {
        app.world_mut()
            .get_mut::<FlareBillboard>(e)
            .unwrap()
            .fade
            .reset();
    }
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.05));
    app.update();
    for _ in 0..8 {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_secs_f32(0.02));
        app.update();
    }
    assert_eq!(
        app.world().resource::<Assets<StandardMaterial>>().len(),
        warmed_count,
        "repeated fades reuse the warmed quantized palette with zero new allocations"
    );
}

#[test]
fn sorted_smoke_burning_tank_column_occludes_corona_behind_it() {
    use crate::vfx::sorted_smoke::{
        SmokeAtlas, SmokeParticle, SortedSmokeEmitterKind, SortedSmokePool,
    };

    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<RenderCvarState>()
        .init_resource::<MapCollision>()
        .init_resource::<SortedSmokePool>()
        .init_resource::<Assets<StandardMaterial>>()
        .add_systems(Update, update_flares_system);

    let mat = app
        .world_mut()
        .resource_mut::<Assets<StandardMaterial>>()
        .add(StandardMaterial::default());

    app.world_mut().spawn((
        Camera3d::default(),
        GlobalTransform::from(Transform::from_translation(Vec3::ZERO)),
        Projection::Perspective(PerspectiveProjection::default()),
    ));

    // Lamp corona behind the smoke column at ET (0, 400, 0) -> Bevy (0, 0, -400).
    let behind_flare = app
        .world_mut()
        .spawn((
            FlareBillboard {
                source: FlareSource {
                    origin: Vec3::new(0.0, 400.0, 0.0),
                    color: Vec3::ONE,
                    scale: 1.0,
                    kind: FlareKind::Corona,
                },
                fade: FlareFade {
                    visible: true,
                    intensity: 1.0,
                },
                material: mat.clone(),
                applied: 1.0,
                shared: None,
                last_trace: None,
            },
            Transform::default(),
            Visibility::Inherited,
        ))
        .id();

    // Lamp corona in front of the smoke column at ET (0, 100, 0) -> Bevy (0, 0, -100).
    let front_flare = app
        .world_mut()
        .spawn((
            FlareBillboard {
                source: FlareSource {
                    origin: Vec3::new(0.0, 100.0, 0.0),
                    color: Vec3::ONE,
                    scale: 1.0,
                    kind: FlareKind::Corona,
                },
                fade: FlareFade {
                    visible: true,
                    intensity: 1.0,
                },
                material: mat,
                applied: 1.0,
                shared: None,
                last_trace: None,
            },
            Transform::default(),
            Visibility::Inherited,
        ))
        .id();

    // Populate a burning-tank smoke column at Bevy (0, 0, -220) without any `ActiveSmokePlume`.
    {
        let mut pool = app.world_mut().resource_mut::<SortedSmokePool>();
        for i in 0..6 {
            pool.push_particle(SmokeParticle {
                spawn_id: i + 1,
                atlas: SmokeAtlas::Wispy,
                kind: SortedSmokeEmitterKind::BurningTank,
                emitter: None,
                pos: Vec3::new((i as f32 - 2.5) * 2.0, (i as f32 - 2.5) * 2.0, -220.0),
                vel: Vec3::ZERO,
                accel: Vec3::ZERO,
                drag: 0.0,
                drag_first: false,
                age: 1.5,
                lifetime: 4.0,
                start_size: 40.0,
                end_size: 94.0,
                scale: 1.0,
                roll_phase: 0.0,
                spin_rate: 0.0,
                spin_start_age: 0.0,
                frame_offset: 0.0,
                base_color: Vec4::ONE,
                light_rgb: Vec3::ONE,
                fade_start: 0.0,
                soft_fade_dist: 0.0,
                stretch: 1.0,
                end_stretch: 1.0,
                align_dir: Vec3::ZERO,
                staged: None,
            });
        }
    }

    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(Duration::from_secs_f32(0.5));
    app.update();

    let behind = app
        .world()
        .get::<FlareBillboard>(behind_flare)
        .expect("behind flare");
    assert_eq!(
        behind.fade.intensity, 0.0,
        "burning-tank smoke puffs must occlude corona behind them"
    );
    assert_eq!(
        *app.world().get::<Visibility>(behind_flare).expect("vis"),
        Visibility::Hidden
    );

    let front = app
        .world()
        .get::<FlareBillboard>(front_flare)
        .expect("front flare");
    assert!(
        front.fade.intensity > 0.99,
        "corona in front of the smoke column must stay visible"
    );
}
