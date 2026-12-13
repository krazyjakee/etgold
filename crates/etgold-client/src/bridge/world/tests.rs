use super::airstrike::*;
use super::anim::*;
use super::assets::*;
use super::brushes::*;
use super::camera::*;
use super::characters::*;
use super::devtools::*;
use super::effects::*;
use super::items::*;
use super::lights::*;
use super::missiles::*;
use super::motion::*;
use super::mounted::*;
use super::pvs::*;
use super::spawn::*;
use super::tags::*;
use super::*;
use etgold_cgame::bg_public::{
    EF_AAGUN_ACTIVE, EF_MG42_ACTIVE, EF_MOUNTEDTANK, PW_OPS_CLASS_1, PW_OPS_DISGUISED,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::core_pipeline::prepass::PreviousViewData;
use bevy::light::NotShadowCaster;
use bevy::math::Affine3A;
use bevy::pbr::PreviousGlobalTransform;
use bevy::prelude::*;
use etgold_cgame::{
    CGameRenderEvent, EF_TAGCONNECT, InterpolatedEntity, ItemType, Team as CgTeam, WeaponId,
    angles_to_axis,
};
use etgold_models::{Md3Model, TagPose, WeaponFile};
use etgold_net::{ENTITYNUM_NONE, EntityState, TrajectoryType};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::gamemodels::ModelLods;
use crate::render::lighting::LightgridLit;
use crate::render::material::{Q3EnhancedMaterial, Q3MaterialAnimations};
use crate::render::models::{ModelMaterial, Q3ModelAssetCtx, evaluated_mesh_to_bevy_mesh};
use crate::render::presets::RenderSettings;
use crate::render::visual_lab::VisualLabConfig;
use crate::render::visual_lab::camera::{TELEPORT_RESET_DISTANCE_UNITS, affine_is_finite};
use crate::render::{InlineBrushModel, TextureCache, et_to_bevy_pos};

#[test]
fn brush_poses_drive_placed_parts_once_and_spawn_extra_instances() {
    let pose = |x: f32| Transform::from_xyz(x, 0.0, 0.0);
    // `*3` is BSP-placed; entities 40 and 12 share it, entity 7 draws unplaced `*9`.
    let mut poses = vec![
        (3, 40, pose(40.0)),
        (9, 7, pose(7.0)),
        (3, 12, pose(12.0)),
        (3, 12, pose(12.0)),
    ];
    let placed: HashSet<usize> = [3].into();
    let mut placed_poses = HashMap::new();
    let extra = assign_brush_poses(&mut poses, &placed, &mut placed_poses);
    // The lowest entity number keeps the pre-spawned parts.
    assert_eq!(placed_poses.get(&3), Some(&pose(12.0)));
    let mut extra_keys: Vec<(usize, i32)> =
        poses[..extra].iter().map(|(m, e, _)| (*m, *e)).collect();
    extra_keys.sort_unstable();
    assert_eq!(extra_keys, vec![(3, 40), (9, 7)]);
}

#[test]
fn live_brush_instances_spawn_per_entity_and_despawn_when_gone() {
    use crate::render::SubmodelMeshPart;
    let mut app = App::new();
    app.init_resource::<Assets<Mesh>>();
    let mut loaded = LoadedMapAssets::default();
    loaded.inline_models.insert(
        5,
        vec![SubmodelMeshPart {
            mesh: Handle::default(),
            material: Handle::default(),
            lightmap: None,
            lightmap_uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            deform: None,
            deform_aabb: None,
            casts_shadows: true,
            shadow_only_material: None,
            is_liquid_submodel: false,
            light_beams: Vec::new(),
        }],
    );
    app.insert_resource(loaded);

    #[derive(Resource, Default)]
    struct Extra(Vec<(usize, i32, Transform)>);
    #[derive(Resource, Default)]
    struct WorldRes(LiveWorld);
    fn run(
        mut commands: Commands,
        mut meshes: ResMut<Assets<Mesh>>,
        loaded: Res<LoadedMapAssets>,
        extra: Res<Extra>,
        mut world: ResMut<WorldRes>,
        mut q: LiveBrushInstanceQuery<'_, '_>,
    ) {
        sync_live_brush_instances(
            &mut commands,
            &mut meshes,
            Some(&loaded),
            &mut world.0,
            &extra.0,
            &mut q,
        );
    }
    app.init_resource::<WorldRes>()
        .insert_resource(Extra(vec![
            (5, 20, Transform::from_xyz(1.0, 0.0, 0.0)),
            (5, 21, Transform::from_xyz(2.0, 0.0, 0.0)),
        ]))
        .add_systems(Update, run);
    app.update();
    let count = |app: &mut App| {
        app.world_mut()
            .query::<&LiveBrushInstance>()
            .iter(app.world())
            .count()
    };
    assert_eq!(count(&mut app), 2, "one instance per entity sharing *5");

    app.world_mut().resource_mut::<Extra>().0 = vec![(5, 21, Transform::from_xyz(3.0, 0.0, 0.0))];
    app.update();
    app.update();
    assert_eq!(count(&mut app), 1);
    let moved = app
        .world_mut()
        .query::<(&LiveBrushInstance, &Transform)>()
        .iter(app.world())
        .map(|(b, t)| (b.entity_num, t.translation.x))
        .collect::<Vec<_>>();
    assert_eq!(moved, vec![(21, 3.0)]);
}

#[test]
fn model_rotation_keeps_et_forward_on_the_view_direction() {
    let forward_et = glam::Vec3::new(0.0, 1.0, 0.0); // yaw 90 faces +Y (north)
    let q = model_rotation(glam::Vec3::new(0.0, 90.0, 0.0));
    let model_forward = q * Vec3::X;
    let expected = et_to_bevy_pos(forward_et);
    assert!((model_forward - expected).length() < 1e-5);
}

#[test]
fn server_models_accept_md3_mdc_and_mds() {
    assert!(is_vertex_model_path("models/mapobjects/tree.MD3"));
    assert!(is_vertex_model_path("models/mapobjects/flag.mdc"));
    assert!(!is_vertex_model_path("models/players/body.mds"));
    assert!(is_mds_model_path("models/players/body.mds"));
    assert!(is_renderable_model_path("models/players/body.mds"));
    assert!(is_renderable_model_path("models/mapobjects/tree.MD3"));
    assert_eq!(
        character_fallback_team("characters/temperate/axis/medic.char"),
        CgTeam::Axis
    );
}

#[test]
fn entity_types_map_to_cg_add_centity_visuals() {
    use EntityVisualKind as K;
    assert_eq!(entity_visual_kind(ET_PLAYER), K::Character);
    assert_eq!(entity_visual_kind(ET_CORPSE), K::Character);
    assert_eq!(entity_visual_kind(ET_ITEM), K::Item);
    assert_eq!(entity_visual_kind(ET_MISSILE), K::Missile);
    assert_eq!(entity_visual_kind(ET_FLAMEBARREL), K::Missile);
    assert_eq!(entity_visual_kind(ET_MG42_BARREL), K::Model);
    assert_eq!(entity_visual_kind(ET_AAGUN), K::Model);
    assert_eq!(entity_visual_kind(ET_EXPLOSIVE), K::Model);
    assert_eq!(entity_visual_kind(ET_GAMEMODEL), K::Model);
    assert_eq!(entity_visual_kind(ET_CONSTRUCTIBLE), K::Constructible);
    assert_eq!(entity_visual_kind(ET_CABINET_H), K::Cabinet(true));
    assert_eq!(entity_visual_kind(ET_CABINET_A), K::Cabinet(false));
    assert_eq!(entity_visual_kind(ET_BEAM), K::Beam);
    assert_eq!(entity_visual_kind(ET_BEAM_2), K::Beam);
    assert_eq!(
        entity_visual_kind(ET_FLAMETHROWER_CHUNK),
        K::FlamethrowerChunk
    );
    assert_eq!(entity_visual_kind(ET_EF_SPOTLIGHT), K::Spotlight);
    assert_eq!(entity_visual_kind(ET_SMOKER), K::Smoke);
    assert_eq!(entity_visual_kind(ET_FIRE_COLUMN_SMOKE), K::Smoke);
    assert_eq!(entity_visual_kind(ET_CORONA), K::Corona);
    // ET_SPEAKER, triggers, invisible remain Hidden.
    for hidden in [7, 9, 10, 46] {
        assert_eq!(entity_visual_kind(hidden), K::Hidden, "e_type {hidden}");
    }
}

#[test]
fn characters_follow_team_class_disguise_and_corpse_state() {
    assert_eq!(
        player_character(CgTeam::Axis, 1, 0),
        Some("characters/temperate/axis/medic.char")
    );
    assert_eq!(player_character(CgTeam::Spectator, 0, 0), None);
    // Allied covert ops disguised as an Axis engineer.
    let disguise = (1 << PW_OPS_DISGUISED) | (2 << PW_OPS_CLASS_1);
    assert_eq!(
        player_character(CgTeam::Allies, 4, disguise),
        Some("characters/temperate/axis/engineer.char")
    );
    assert_eq!(
        corpse_character(1, 3),
        Some("characters/temperate/axis/fieldops.char")
    );
    assert_eq!(
        corpse_character(6, 0),
        Some("characters/temperate/allied/soldier.char")
    );
}

#[test]
fn static_character_files_match_the_models_crate_table() {
    // The allocation-free table must agree with `etgold_models::character_file`.
    for axis in [false, true] {
        for class in 0..8 {
            assert_eq!(
                character_file(axis, class),
                etgold_models::character_file(axis, class).as_deref(),
                "axis {axis} class {class}"
            );
        }
    }
}

#[test]
fn landmines_follow_cg_missile_marker_flag_and_trap_awareness_rules() {
    use LandmineLook as L;
    let allies = |battle_sense| LandmineViewer {
        team: CgTeam::Allies as i32,
        battle_sense,
        ..LandmineViewer::default()
    };
    let (axis, allied) = (CgTeam::Axis as i32, CgTeam::Allies as i32);
    // Unarmed (being planted) mines are plain models for everyone.
    assert_eq!(
        landmine_look(0, axis, false, false, 9e3, &allies(0)),
        L::Mine
    );
    // Triggered (stepped-on) mines are always visible as plain models so they can be defused.
    assert_eq!(
        landmine_look(2, axis, false, false, 10.0, &allies(0)),
        L::Mine
    );
    // Armed friendly mines show the team marker flag instead of the buried mine.
    assert_eq!(
        landmine_look(1, allied, false, false, 9e3, &allies(0)),
        L::Flag
    );
    // Armed enemy mines: hidden, spotted -> flag, the planter's own -> construction ghost.
    assert_eq!(
        landmine_look(1, axis, false, false, 10.0, &allies(0)),
        L::Hidden
    );
    assert_eq!(
        landmine_look(1, axis, true, false, 9e3, &allies(0)),
        L::Flag
    );
    assert_eq!(
        landmine_look(1, axis, false, true, 9e3, &allies(0)),
        L::Ghost
    );
    // Battle Sense 4 trap awareness: a ghost within 256 units only.
    assert_eq!(
        landmine_look(1, axis, false, false, 200.0, &allies(4)),
        L::Ghost
    );
    assert_eq!(
        landmine_look(1, axis, false, false, 300.0, &allies(4)),
        L::Hidden
    );
    assert_eq!(
        landmine_look(1, axis, false, false, 100.0, &allies(3)),
        L::Hidden
    );
    // Vanilla spectators see what the followed player's team sees (free-floating: spotted
    // mines of both teams); ET:Legacy hides mines from non-shoutcaster spectators.
    let free_spec = LandmineViewer {
        team: CgTeam::Spectator as i32,
        ..LandmineViewer::default()
    };
    assert_eq!(
        landmine_look(1, axis, true, false, 9e3, &free_spec),
        L::Flag
    );
    assert_eq!(
        landmine_look(1, axis, false, false, 9e3, &free_spec),
        L::Hidden
    );
    let legacy_spec = LandmineViewer {
        spectator_hidden: true,
        ..free_spec
    };
    assert_eq!(
        landmine_look(1, axis, true, false, 9e3, &legacy_spec),
        L::Hidden
    );
    let caster = LandmineViewer {
        shoutcaster: true,
        ..legacy_spec
    };
    assert_eq!(landmine_look(1, axis, false, false, 9e3, &caster), L::Mine);
    assert_eq!(landmine_look(1, axis, true, false, 9e3, &caster), L::Flag);
    // `modModels[1]` is the Axis marker, `[0]` the Allied one.
    assert_eq!(mine_flag_slot(axis), 1);
    assert_eq!(mine_flag_slot(allied), 0);
    assert!((BATTLE_SENSE_MINE_REVEAL_DIST - 256.0).abs() < f32::EPSILON);
}

#[test]
fn constructibles_draw_the_next_stage_as_a_blueprint_only_while_building() {
    let mut s = EntityState {
        modelindex: 3,
        modelindex2: 4,
        ..EntityState::default()
    };
    assert_eq!(
        constructible_stages(&s),
        [Some((3, false)), Some((4, false))]
    );
    s.powerups = STATE_UNDERCONSTRUCTION;
    assert_eq!(
        constructible_stages(&s),
        [Some((3, false)), Some((4, true))]
    );
    // An unbuilt crate (`modelindex 0`) only shows the blueprint, never an opaque copy.
    s.modelindex = 0;
    assert_eq!(constructible_stages(&s), [None, Some((4, true))]);
}

#[test]
fn airstrike_planes_draw_their_pre_roll_and_fade_in() {
    assert!(!airstrike_plane_drawn(-2));
    assert!(airstrike_plane_drawn(-1));
    assert!(airstrike_plane_drawn(0));
    assert_eq!(airstrike_fade_in_alpha(0), 0.0);
    assert_eq!(airstrike_fade_in_alpha(-50), 0.0);
    let mid = airstrike_fade_in_alpha(AIRSTRIKE_FADE_IN_MS / 2);
    assert!((mid - 0.5).abs() < 1e-6);
    assert_eq!(airstrike_fade_in_alpha(AIRSTRIKE_FADE_IN_MS), 1.0);
    assert_eq!(airstrike_fade_in_alpha(i32::MAX), 1.0);
}

#[test]
fn freed_airstrike_planes_climb_away_and_fade_out() {
    let flight = AirstrikeFlight {
        first_seen_ms: 0,
        last_ms: 6000,
        origin: glam::Vec3::new(100.0, 200.0, 1500.0),
        velocity: glam::Vec3::new(1500.0, 0.0, 0.0),
        angles: glam::Vec3::new(0.0, 0.0, 0.0),
        scale: Vec3::ONE,
        anim: FrameAnim::Fixed(0),
    };
    // Continuous hand-off: same pose and full size at t = 0.
    let (o, a, k) = airstrike_flyout_pose(&flight, 0.0).unwrap();
    assert_eq!(o, flight.origin);
    assert_eq!(a, glam::Vec3::ZERO);
    assert_eq!(k, 1.0);
    // Keeps its heading at no less than its run speed, climbing nose up.
    let mut prev = flight.origin;
    for i in 1..=13 {
        let (o, a, _) = airstrike_flyout_pose(&flight, i as f32).unwrap();
        assert!(o.x - prev.x >= 1500.0 - 1e-2 && o.y == flight.origin.y);
        assert!(o.z > prev.z && a.x < 0.0);
        prev = o;
    }
    let (_, _, k) = airstrike_flyout_pose(&flight, AIRSTRIKE_FLYOUT_FADE_SECS).unwrap();
    assert_eq!(k, 1.0);
    let (_, _, k) = airstrike_flyout_pose(&flight, AIRSTRIKE_FLYOUT_SECS - 0.01).unwrap();
    assert!(k < 0.01);
    assert!(airstrike_flyout_pose(&flight, AIRSTRIKE_FLYOUT_SECS).is_none());
    assert!(airstrike_flyout_pose(&flight, f32::NAN).is_none());
    let parked = AirstrikeFlight {
        velocity: glam::Vec3::ZERO,
        ..flight
    };
    assert!(airstrike_flyout_pose(&parked, 1.0).is_none());
}

#[test]
fn airstrike_planes_render_on_legacy_with_worldspawn_overrides() {
    assert_eq!(
        entity_visual_kind(ET_AIRSTRIKE_PLANE),
        EntityVisualKind::AirstrikePlane
    );
    assert_eq!(entity_type_name(ET_AIRSTRIKE_PLANE), "ET_AIRSTRIKE_PLANE");
    assert_eq!(entity_type_name(62), "ET_EVENT");
    let (axis, scale) = airstrike_plane(None, true);
    assert_eq!(axis, "models/mapobjects/etl_plane/junker88.md3");
    assert_eq!(scale, glam::Vec3::ZERO);
    assert_eq!(
        airstrike_plane(None, false).0,
        "models/mapobjects/etl_plane/b-25.md3"
    );
}

#[test]
fn looping_models_follow_cg_mover_and_gamemodel_lerp_frames() {
    // `torsoAnim` loop: frames 10..14 at 100 ms, shown 1 frame ahead (`s->frame`).
    let s = EntityState {
        legs_anim: 10,
        torso_anim: 4,
        weapon: 100,
        frame: 1,
        ..EntityState::default()
    };
    let anim = FrameAnim::for_entity(ET_MOVER, &s);
    assert_eq!(
        anim,
        FrameAnim::Loop {
            first: 10,
            count: 4,
            frame_ms: 100,
            offset: 1,
            stop_at_end: false,
            hold_last: false,
            restart_token: 0,
        }
    );
    let mut lerp = ModelFrameLerp::default();
    assert_eq!(lerp.advance(anim, 1000), (11, 12, 1.0));
    let (old, frame, back) = lerp.advance(anim, 1050);
    assert_eq!((old, frame), (11, 12));
    assert!((back - 0.5).abs() < 1e-4);
    // The offset frame wraps back to `legsAnim` (`ent.frame -= torsoAnim`)...
    assert_eq!(lerp.advance(anim, 1200).1, 10);
    // ...and the loop itself restarts at `legsAnim`.
    assert_eq!(lerp.advance(anim, 1300).1, 11);
    // Without `torsoAnim` the networked frame is drawn as is (`CG_General`).
    let fixed = EntityState {
        frame: 7,
        ..EntityState::default()
    };
    assert_eq!(
        FrameAnim::for_entity(ET_GENERAL, &fixed),
        FrameAnim::Fixed(7)
    );
    assert_eq!(lerp.advance(FrameAnim::Fixed(7), 2000), (7, 7, 0.0));
    // `ET_GAMEMODEL` `clientNum` holds the last frame, `teamNum == 1` stops at the end.
    let hold = FrameAnim::for_entity(
        ET_GAMEMODEL,
        &EntityState {
            client_num: 1,
            frame: 0,
            ..s
        },
    );
    let mut lerp = ModelFrameLerp::default();
    lerp.advance(hold, 0);
    assert_eq!(
        lerp.advance(hold, 5000).1,
        13,
        "held on the last loop frame"
    );
}

/// A one-triangle, two-frame `.md3` whose vertices move `+64` on X in frame 1.
fn two_frame_model() -> Md3Model {
    let frame = etgold_models::Md3Frame {
        mins: glam::Vec3::ZERO,
        maxs: glam::Vec3::ONE,
        local_origin: glam::Vec3::ZERO,
        radius: 1.0,
        name: String::new(),
    };
    let v = |x: i16| etgold_models::Md3Vertex {
        xyz: [x, 0, 0],
        normal_encoded: 0,
    };
    let frame0 = [v(0), v(64), v(128)];
    let frame1 = [v(64 * 64), v(64 * 65), v(64 * 66)];
    Md3Model {
        name: "test".to_owned(),
        flags: 0,
        num_tags: 0,
        frames: vec![frame.clone(), frame],
        tag_names: Vec::new(),
        tag_poses: Vec::new(),
        surfaces: vec![etgold_models::Md3Surface {
            name: "s".to_owned(),
            flags: 0,
            num_frames: 2,
            num_verts: 3,
            shaders: Vec::new(),
            triangles: vec![[0, 1, 2]],
            uvs: vec![[0.0, 0.0]; 3],
            vertices: frame0.into_iter().chain(frame1).collect(),
        }],
    }
}

#[test]
fn animated_vertex_models_relerp_their_own_buffers_in_place() {
    use bevy::mesh::VertexAttributeValues;

    let model = Arc::new(two_frame_model());
    let mut meshes = Assets::<Mesh>::default();
    let eval = model.evaluate_surface(0, 0, 0, 0.0).unwrap();
    let mesh = meshes.add(evaluated_mesh_to_bevy_mesh(&eval));
    let mut inst = VertexModelInstance {
        model,
        surfaces: vec![(0, mesh.clone())],
        lerp: ModelFrameLerp::default(),
        last: None,
        positions: Vec::new(),
        normals: Vec::new(),
    };
    let first_x = |meshes: &Assets<Mesh>| match meshes
        .get(&mesh)
        .unwrap()
        .attribute(Mesh::ATTRIBUTE_POSITION)
    {
        Some(VertexAttributeValues::Float32x3(p)) => p[0][0],
        _ => panic!("positions"),
    };
    assert_eq!(
        inst.animate(FrameAnim::Fixed(1), 0, &mut meshes),
        (1, 1, 0.0)
    );
    assert!((first_x(&meshes) - 64.0).abs() < 1e-3);
    // Half way between frame 0 and 1 (`backlerp` 0.5).
    let anim = FrameAnim::Loop {
        first: 0,
        count: 2,
        frame_ms: 100,
        offset: 0,
        stop_at_end: false,
        hold_last: false,
        restart_token: 0,
    };
    inst.animate(anim, 1000, &mut meshes);
    let (old, frame, back) = inst.animate(anim, 1050, &mut meshes);
    assert_eq!((old, frame), (0, 1));
    assert!((back - 0.5).abs() < 1e-4);
    assert!(
        (first_x(&meshes) - 32.0).abs() < 1e-3,
        "{}",
        first_x(&meshes)
    );
}

#[test]
fn dynamite_pulses_red_when_armed_and_fades_yellow_when_not() {
    let unarmed = dynamite_light(5, glam::Vec3::ZERO, 0, 1000, 1000);
    assert_eq!(unarmed.color, [1.0, 1.0, 0.0]);
    assert!((unarmed.intensity - 1.0).abs() < 1e-4);
    assert_eq!(
        unarmed.key, -6,
        "never collides with entity-number dlight keys"
    );
    assert!(dynamite_light(5, glam::Vec3::ZERO, 0, 1000, 20_000).intensity == 0.0);
    let armed = dynamite_light(5, glam::Vec3::ZERO, 10_000, 0, 25_000);
    assert_eq!(armed.color, [1.0, 0.0, 0.0]);
    assert!((0.0..=1.0).contains(&armed.intensity));
    assert!((armed.radius - 320.0).abs() < f32::EPSILON);
}

#[test]
fn disguise_and_custom_character_helpers() {
    let mut ps_powerups = [0; 16];
    ps_powerups[PW_OPS_DISGUISED] = 1;
    ps_powerups[PW_OPS_CLASS_1 + 1] = 1;
    let bits = playerstate_powerup_bits(&ps_powerups);
    assert_eq!(bits, (1 << PW_OPS_DISGUISED) | (2 << PW_OPS_CLASS_1));
    // The local third-person body wears its own disguise (Allied as Axis engineer).
    assert_eq!(
        player_character(CgTeam::Allies, 4, bits),
        Some("characters/temperate/axis/engineer.char")
    );
    assert_eq!(uniform_team(CgTeam::Allies, bits), CgTeam::Axis as i32);
    assert_eq!(uniform_team(CgTeam::Axis, 0), CgTeam::Axis as i32);
}

#[test]
fn unpack_entity_bbox_decodes_packed_solid_and_player_defaults() {
    let mut st = EntityState {
        e_type: ET_MOVER,
        solid: 16 | (24 << 8) | ((48 + 32) << 16),
        ..Default::default()
    };
    let (mins, maxs) = unpack_entity_bbox(&st, None);
    assert_eq!(mins, glam::Vec3::new(-16.0, -16.0, -24.0));
    assert_eq!(maxs, glam::Vec3::new(16.0, 16.0, 48.0));

    st.e_type = ET_PLAYER;
    st.solid = 0;
    let (pmins, pmaxs) = unpack_entity_bbox(&st, None);
    assert_eq!(pmins, glam::Vec3::new(-18.0, -18.0, -24.0));
    assert_eq!(pmaxs, glam::Vec3::new(18.0, 18.0, 48.0));
}

#[test]
fn build_inspected_entities_populates_live_entities_sorted_by_num() {
    let mut frame = LiveFrame {
        active: true,
        ..Default::default()
    };
    frame.output.render.push(CGameRenderEvent::EntitySync {
        entity_num: 42,
        origin: glam::Vec3::new(100.0, 200.0, 30.0),
        angles_deg: glam::Vec3::new(0.0, 90.0, 0.0),
        inline_model: Some(3),
        model_path: None,
        weapon: None,
        e_type: ET_MOVER,
    });
    frame.output.render.push(CGameRenderEvent::EntitySync {
        entity_num: 2,
        origin: glam::Vec3::new(10.0, 20.0, 30.0),
        angles_deg: glam::Vec3::ZERO,
        inline_model: None,
        model_path: Some("models/weapons2/mp40/mp40.md3".into()),
        weapon: None,
        e_type: ET_PLAYER,
    });
    let session = ClientGameSession::default();
    let list = build_inspected_entities(&frame, &session);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].entity_num, 2);
    assert_eq!(list[0].entity_type, "ET_PLAYER");
    assert_eq!(list[0].model_info, "models/weapons2/mp40/mp40.md3");
    assert_eq!(list[1].entity_num, 42);
    assert_eq!(list[1].entity_type, "ET_MOVER");
    assert_eq!(list[1].model_info, "*3");
}

#[test]
fn tag_connected_entities_ride_their_parent_and_hide_without_one() {
    let sync = |entity_num: i32, origin: glam::Vec3, yaw: f32| CGameRenderEvent::EntitySync {
        entity_num,
        origin,
        angles_deg: glam::Vec3::new(0.0, yaw, 0.0),
        inline_model: None,
        model_path: None,
        weapon: None,
        e_type: ET_GENERAL,
    };
    let interp = |number: i32, e_flags: i32| InterpolatedEntity {
        number,
        e_type: ET_GENERAL,
        e_flags,
        origin: glam::Vec3::ZERO,
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: 0,
        team_num: 0,
        teleported: false,
        state: EntityState {
            number,
            ..EntityState::default()
        },
    };
    // Tank 100 (yaw 90) carries turret 101, which carries barrel 102 (multi-level);
    // 103 rides a parent that left the snapshot, 104 a client, 105 / 106 each other.
    let render = vec![
        sync(100, glam::Vec3::new(500.0, 0.0, 0.0), 90.0),
        sync(101, glam::Vec3::ZERO, 10.0),
        sync(102, glam::Vec3::ZERO, 0.0),
        sync(103, glam::Vec3::new(7.0, 7.0, 7.0), 0.0),
        sync(104, glam::Vec3::ZERO, 0.0),
        sync(105, glam::Vec3::ZERO, 0.0),
        sync(106, glam::Vec3::ZERO, 0.0),
        sync(107, glam::Vec3::new(1.0, 2.0, 3.0), 0.0),
    ];
    let entities: Vec<_> = (100..=107)
        .map(|n| interp(n, if n == 100 { 0 } else { EF_TAGCONNECT }))
        .collect();
    let mut session = ClientGameSession::default();
    let state = &mut session.cgame.state;
    let connects = [
        (101, 100),
        (102, 101),
        (103, 900),
        (104, 3),
        (105, 106),
        (106, 105),
    ];
    for (child, parent) in connects {
        state.tag_parents.insert(child, parent);
        state.tag_names.insert(child, "tag_turret".to_owned());
    }
    let interp_index = entities
        .iter()
        .enumerate()
        .map(|(i, e)| (e.number, i))
        .collect();
    let syncs = render
        .iter()
        .enumerate()
        .filter_map(|(i, ev)| match ev {
            CGameRenderEvent::EntitySync { entity_num, .. } => Some((*entity_num, i)),
            _ => None,
        })
        .collect();
    let ctx = TagAttachCtx {
        render: &render,
        session: &session,
        interp: &entities,
        interp_index: &interp_index,
        syncs: &syncs,
        vfs: None,
        frames: &HashMap::new(),
    };
    let mut assets = LiveAssets::default();
    let mut out = HashMap::new();
    let mut resolve = |n| resolve_tag_attachment(&ctx, &mut assets, &mut out, n, 0);

    // Without the parent model's tag the rider sits on the parent origin and turns with it.
    let (origin, angles) = resolve(101).expect("turret rides the tank");
    assert!((origin - glam::Vec3::new(500.0, 0.0, 0.0)).length() < 1e-3);
    assert!((angles.y - 100.0).abs() < 1e-3, "{angles:?}");
    let (origin, angles) = resolve(102).expect("barrel rides the turret");
    assert!((origin - glam::Vec3::new(500.0, 0.0, 0.0)).length() < 1e-3);
    assert!((angles.y - 100.0).abs() < 1e-3, "{angles:?}");
    assert_eq!(resolve(103), None, "parent outside the snapshot: not drawn");
    assert_eq!(resolve(104), None, "client parents are not tag parents");
    assert_eq!(resolve(105), None, "cycles are not drawn");
    // Not tag connected: its own networked pose.
    assert_eq!(
        resolve(107),
        Some((glam::Vec3::new(1.0, 2.0, 3.0), glam::Vec3::ZERO))
    );
}

#[test]
fn live_models_spawn_lod_levels_sharing_one_root_lightgrid() {
    use bevy::ecs::world::CommandQueue;

    use crate::render::lighting::LightgridTemplate;

    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let lit = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
    let glow = ModelMaterial::Standard(std_mats.add(StandardMaterial {
        unlit: true,
        ..default()
    }));
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: None,
        settings: &settings,
        material_cache: None,
    };
    let parts = LiveModelParts {
        lods: vec![
            vec![(mesh.clone(), lit.clone()), (mesh.clone(), glow)],
            vec![(mesh, lit)],
        ],
        radius: 10.0,
        missing: false,
    };

    let mut world = World::new();
    let mut queue = CommandQueue::default();
    let (root, bare) = {
        let mut commands = Commands::new(&mut queue, &world);
        let root = commands.spawn(Transform::IDENTITY).id();
        let local = Transform::IDENTITY;
        let scale = Vec3::splat(2.0);
        let ok = spawn_model_children(&mut commands, root, &mut ctx, &parts, local, scale, false);
        assert!(ok);
        let bare = commands.spawn(Transform::IDENTITY).id();
        let empty = LiveModelParts::default();
        let none = spawn_model_children(&mut commands, bare, &mut ctx, &empty, local, scale, true);
        assert!(!none, "no drawable surface");
        (root, bare)
    };
    queue.apply(&mut world);

    let lods = world
        .get::<ModelLods>(root)
        .expect("multi-LOD root")
        .clone();
    assert_eq!(lods.levels.len(), 2);
    assert!(
        (lods.radius - 20.0).abs() < 1e-5,
        "radius scales with the entity"
    );
    assert_eq!(
        world.get::<Visibility>(lods.levels[0]),
        Some(&Visibility::Inherited)
    );
    assert_eq!(
        world.get::<Visibility>(lods.levels[1]),
        Some(&Visibility::Hidden)
    );
    assert!(
        world.get::<LightgridLit>(root).is_some(),
        "one lightgrid sample per root"
    );
    assert!(world.get::<LightgridLit>(bare).is_none());

    let mut surfaces = world.query::<(&Mesh3d, Has<LightgridTemplate>, Has<NotShadowCaster>)>();
    let surfaces: Vec<_> = surfaces.iter(&world).map(|(_, t, n)| (t, n)).collect();
    assert_eq!(surfaces.len(), 3);
    assert_eq!(surfaces.iter().filter(|(template, _)| *template).count(), 2);
    assert!(surfaces.iter().all(|(_, no_shadow)| *no_shadow));
    assert_eq!(team_key(CgTeam::Axis), "axis");
    assert_eq!(team_key(CgTeam::Allies), "allies");
}

#[derive(Resource, Default)]
struct TestRender(Vec<CGameRenderEvent>);

#[derive(Resource, Default)]
struct TestDlightPool(HashMap<i32, Entity>);

fn test_dlight_system(
    mut commands: Commands,
    render: Res<TestRender>,
    mut pool: ResMut<TestDlightPool>,
    mut lights: ScriptedDlightQuery<'_, '_>,
    mut seen: Local<HashSet<i32>>,
) {
    let frame_lights: Vec<_> = scripted_frame_lights(&render.0).collect();
    sync_scripted_dlights(
        &mut commands,
        &frame_lights,
        glam::Vec3::ZERO,
        &mut pool.0,
        &mut lights,
        &mut seen,
    );
}

fn test_fade_system(
    mut commands: Commands,
    render: Res<TestRender>,
    mut overlay: ScreenFadeQuery<'_, '_>,
) {
    let alpha = frame_screen_fade(&render.0);
    sync_screen_fade(&mut commands, &mut overlay, alpha);
}

#[test]
fn scripted_dlights_are_pooled_per_entity_and_removed_when_off() {
    let mut app = App::new();
    app.init_resource::<TestRender>()
        .init_resource::<TestDlightPool>()
        .add_systems(Update, test_dlight_system);
    let light = |entity_num, intensity| CGameRenderEvent::ScriptedLight {
        entity_num,
        origin: glam::Vec3::new(1.0, 2.0, 3.0),
        color: [1.0, 0.5, 0.0],
        intensity,
        radius: 256.0,
    };
    let lights = |app: &mut App| {
        let mut q = app
            .world_mut()
            .query::<(&ScriptedDlight, &PointLight, &Transform)>();
        let mut out: Vec<_> = q
            .iter(app.world())
            .map(|(d, l, t)| (d.entity_num, l.intensity, l.range, t.translation))
            .collect();
        out.sort_by_key(|l| l.0);
        out
    };

    app.world_mut().resource_mut::<TestRender>().0 = vec![light(70, 1.0), light(71, 0.5)];
    app.update();
    assert_eq!(lights(&mut app).len(), 2);

    // The style animates: the same pooled light is updated in place.
    app.world_mut().resource_mut::<TestRender>().0 = vec![light(70, 0.25)];
    app.update();
    let now = lights(&mut app);
    assert_eq!(now.len(), 1, "entity 71 switched off");
    let (num, intensity, range, translation) = now[0];
    assert_eq!(num, 70);
    assert!((intensity - 0.25 * SCRIPTED_DLIGHT_LUMENS).abs() < 1e-3);
    assert_eq!(range, 256.0);
    assert_eq!(translation, et_to_bevy_pos(glam::Vec3::new(1.0, 2.0, 3.0)));

    // Map change / disconnect: no cgame frame emits the light any more.
    app.world_mut().resource_mut::<TestRender>().0.clear();
    app.update();
    assert!(lights(&mut app).is_empty());
}

#[test]
fn scripted_dlights_cap_and_prioritize_closest_brightest() {
    let mut app = App::new();
    app.init_resource::<TestRender>()
        .init_resource::<TestDlightPool>()
        .add_systems(Update, test_dlight_system);

    // Emit 24 lights: 8 very distant dim lights (1..=8) + 16 nearby bright lights (100..116).
    let mut events = Vec::new();
    for i in 1..=8 {
        events.push(CGameRenderEvent::ScriptedLight {
            entity_num: i,
            origin: glam::Vec3::new(10_000.0 + i as f32 * 100.0, 0.0, 0.0),
            color: [1.0, 1.0, 1.0],
            intensity: 0.2,
            radius: 200.0,
        });
    }
    for i in 100..116 {
        events.push(CGameRenderEvent::ScriptedLight {
            entity_num: i,
            origin: glam::Vec3::new((i - 100) as f32 * 10.0, 0.0, 0.0),
            color: [1.0, 0.8, 0.4],
            intensity: 1.0,
            radius: 320.0,
        });
    }
    app.world_mut().resource_mut::<TestRender>().0 = events;
    app.update();

    let mut q = app.world_mut().query::<&ScriptedDlight>();
    let mut kept: Vec<i32> = q.iter(app.world()).map(|d| d.entity_num).collect();
    kept.sort_unstable();
    assert_eq!(kept.len(), MAX_SCRIPTED_DLIGHTS);
    assert_eq!(kept, (100..116).collect::<Vec<_>>());
}

#[test]
fn live_assets_quantizes_effect_colors_and_clears_caches_on_map_and_epoch_change() {
    assert_eq!(quantize_rgb5([255, 131, 7]), [248, 128, 0]);
    let mut assets = LiveAssets::default();
    assets.beam_materials.insert([248, 0, 0], Handle::default());
    assets
        .spotlight_materials
        .insert([248, 248, 0], Handle::default());
    assets.corona_texture = Some(Handle::default());
    assets.map_id = 1;

    // Disconnecting (`sync_map(None)`) clears map-scoped models and effect material caches.
    assets.sync_map(None);
    assert!(assets.beam_materials.is_empty());
    assert!(assets.spotlight_materials.is_empty());
    assert_eq!(assets.map_id, 0);

    // `vid_restart` (`sync_texture_epoch`) clears cached GPU textures and materials.
    assets.beam_materials.insert([0, 248, 0], Handle::default());
    assets.corona_texture = Some(Handle::default());
    assets.sync_texture_epoch(1);
    assert!(assets.beam_materials.is_empty());
    assert!(assets.corona_texture.is_none());
}

#[test]
fn screen_fade_overlay_follows_the_cgame_alpha() {
    let mut app = App::new();
    app.init_resource::<TestRender>()
        .add_systems(Update, test_fade_system);
    let overlay = |app: &mut App| {
        let mut q = app
            .world_mut()
            .query_filtered::<(&BackgroundColor, &Visibility), With<ScreenFadeOverlay>>();
        q.iter(app.world())
            .map(|(bg, vis)| (bg.0.to_srgba().alpha, *vis))
            .collect::<Vec<_>>()
    };

    app.update();
    assert!(
        overlay(&mut app).is_empty(),
        "nothing spawned without a fade"
    );

    app.world_mut().resource_mut::<TestRender>().0 =
        vec![CGameRenderEvent::ScreenFade { alpha: 0.4 }];
    app.update();
    app.update();
    let state = overlay(&mut app);
    assert_eq!(state.len(), 1);
    assert!((state[0].0 - 0.4).abs() < 1e-4, "{state:?}");
    assert_eq!(state[0].1, Visibility::Inherited);

    app.world_mut().resource_mut::<TestRender>().0.clear();
    app.update();
    assert_eq!(overlay(&mut app)[0].1, Visibility::Hidden);
}

#[test]
fn local_body_only_in_third_person_and_scaled_models() {
    let cam = |third_person| CGameRenderEvent::CameraUpdate {
        origin: glam::Vec3::ZERO,
        angles_deg: glam::Vec3::ZERO,
        fov_x_deg: 90.0,
        fov_y_deg: 73.0,
        leanf: 0.0,
        scoped: false,
        binoculars: false,
        zoom_sensitivity: 1.0,
        third_person,
    };
    assert!(frame_third_person(&[cam(false), cam(true)]));
    assert!(!frame_third_person(&[cam(true), cam(false)]));
    assert!(!frame_third_person(&[]));
    assert_eq!(entity_model_scale(glam::Vec3::ZERO), Vec3::ONE);
    assert_eq!(
        entity_model_scale(glam::Vec3::new(2.0, 3.0, 4.0)),
        Vec3::new(2.0, 4.0, 3.0)
    );
    // Brush / model poses at rest keep their world-space geometry.
    assert!(model_rotation(glam::Vec3::ZERO).angle_between(Quat::IDENTITY) < 1e-5);
}

#[test]
fn stationary_mg_clips_close_geometry_only_in_first_person() {
    use crate::render::viewmodel::LIVE_CAMERA_NEAR;

    assert_eq!(live_camera_near(EF_MG42_ACTIVE, false), 3.0);
    assert_eq!(live_camera_near(EF_MG42_ACTIVE, true), LIVE_CAMERA_NEAR);
    assert_eq!(live_camera_near(EF_MOUNTEDTANK, false), LIVE_CAMERA_NEAR);
    assert_eq!(live_camera_near(0, false), LIVE_CAMERA_NEAR);
}

#[test]
fn projection_prefers_cgame_fov_y() {
    assert!((projection_fov_y_rad(90.0, 73.74, 16.0 / 9.0).to_degrees() - 73.74).abs() < 1e-4);
    let fallback = projection_fov_y_rad(90.0, 0.0, 4.0 / 3.0).to_degrees();
    assert!((fallback - 73.74).abs() < 0.01);
}

#[test]
fn horizontal_fov_converts_to_vertical() {
    let fov_y = vertical_fov_rad(90.0, 4.0 / 3.0);
    assert!((fov_y.to_degrees() - 73.74).abs() < 0.01);
}

#[test]
fn mine_flag_rotation_stands_upright_along_ground_normal() {
    use crate::render::et_to_bevy_normal;

    // Flat ground encodes `vectoangles((0, 0, 1)) = (-90 / 270, yaw, 0)`.
    // `model_rotation` laid the flag sideways; `mine_flag_rotation` stands local +Y upright.
    let flat_rot = mine_flag_rotation(glam::Vec3::new(270.0, 0.0, 0.0));
    let flat_up = flat_rot * Vec3::Y;
    assert!(
        (flat_up - Vec3::Y).length() < 1e-4,
        "flat flag up must point +Y, got {flat_up:?}"
    );
    // Yaw rotates the flag's forward (+X in model space) around the vertical pole.
    let north_rot = mine_flag_rotation(glam::Vec3::new(270.0, 90.0, 0.0));
    assert!(((north_rot * Vec3::Y) - Vec3::Y).length() < 1e-4);
    assert!(((north_rot * Vec3::X) - Vec3::NEG_Z).length() < 1e-4);

    // 30-degree slope facing +X: `groundNormal = (0.5, 0, cos 30°)` -> pitch = -60° (300°).
    let slope_angles = glam::Vec3::new(300.0, 0.0, 0.0);
    let slope_normal = angles_to_axis(slope_angles).x_axis.normalize();
    let slope_axis = mine_flag_axis(slope_angles);
    assert!((slope_axis.determinant() - 1.0).abs() < 1e-4);
    assert!((slope_axis.z_axis - slope_normal).length() < 1e-4);
    let slope_up = mine_flag_rotation(slope_angles) * Vec3::Y;
    assert!((slope_up - et_to_bevy_normal(slope_normal)).length() < 1e-4);

    // Vertical wall normal `(1, 0, 0)` (pitch = 0, yaw = 0) stays finite and orthonormal.
    let wall_axis = mine_flag_axis(glam::Vec3::ZERO);
    assert!((wall_axis.determinant() - 1.0).abs() < 1e-4);
    assert!((wall_axis.z_axis - glam::Vec3::X).length() < 1e-4);
}

#[test]
fn mounted_tank_player_stays_visible_and_resolves_tag_attachments() {
    use etgold_models::{TAG_MAGIC_WET, TAG_VERSION};

    let sync =
        |entity_num: i32, e_type: i32, origin: glam::Vec3, yaw: f32| CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg: glam::Vec3::new(0.0, yaw, 0.0),
            inline_model: (e_type == ET_MOVER).then_some(1),
            model_path: None,
            weapon: None,
            e_type,
        };
    let interp = |number: i32, e_type: i32, e_flags: i32, modelindex2: i32, density: i32| {
        InterpolatedEntity {
            number,
            e_type,
            e_flags,
            origin: glam::Vec3::ZERO,
            angles: glam::Vec3::ZERO,
            velocity: glam::Vec3::ZERO,
            inline_model_index: (e_type == ET_MOVER).then_some(1),
            model_index: 0,
            weapon: 0,
            client_num: if e_type == ET_PLAYER { number } else { 0 },
            team_num: 0,
            teleported: false,
            state: EntityState {
                number,
                e_type,
                e_flags,
                modelindex2,
                density,
                solid: if e_type == ET_MOVER { SOLID_BMODEL } else { 0 },
                ..EntityState::default()
            },
        }
    };

    // Write a tiny `.tag` fixture with `tag_player` at `(0, 0, 64)` in an isolated temp VFS.
    let root = std::env::temp_dir().join(format!("etgold_tank_tag_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let tag_rel = "models/mapobjects/tanks_sd/test_tank.tag";
    let tag_full = root.join("etmain").join(tag_rel);
    std::fs::create_dir_all(tag_full.parent().expect("parent")).expect("mkdir");
    let mut bytes = Vec::new();
    bytes.extend_from_slice(TAG_MAGIC_WET);
    bytes.extend_from_slice(&TAG_VERSION.to_le_bytes());
    bytes.extend_from_slice(&1_i32.to_le_bytes());
    bytes.extend_from_slice(&(16_i32 + 112_i32).to_le_bytes());
    let mut name = [0_u8; 64];
    name[..10].copy_from_slice(b"tag_player");
    bytes.extend_from_slice(&name);
    for v in [0.0_f32, 0.0, 64.0] {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    for v in [1.0_f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(&tag_full, &bytes).expect("write .tag");
    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
        .expect("mount temp VFS");

    // Player 3 rides tank 120 (ET_MOVER with `density & 2` + `.tag` in `modelindex2`);
    // Player 4 rides tank 121 (no model/tag -> must keep own networked pose, not vanish or
    // collapse into tank origin); Player 5 rides out-of-snapshot tank 900 -> stays visible.
    let render = vec![
        sync(120, ET_MOVER, glam::Vec3::new(100.0, 200.0, 10.0), 90.0),
        sync(121, ET_MOVER, glam::Vec3::new(300.0, 400.0, 10.0), 0.0),
        sync(3, ET_PLAYER, glam::Vec3::new(1.0, 2.0, 3.0), 45.0),
        sync(4, ET_PLAYER, glam::Vec3::new(300.0, 400.0, 74.0), 30.0),
        sync(5, ET_PLAYER, glam::Vec3::new(500.0, 600.0, 74.0), 15.0),
    ];
    let entities = vec![
        interp(120, ET_MOVER, 0, 7, 2),
        interp(121, ET_MOVER, 0, 0, 0),
        interp(3, ET_PLAYER, EF_TAGCONNECT, 0, 0),
        interp(4, ET_PLAYER, EF_TAGCONNECT, 0, 0),
        interp(5, ET_PLAYER, EF_TAGCONNECT, 0, 0),
    ];
    let mut session = ClientGameSession::default();
    session
        .cgame
        .state
        .set_model_path(7, Some(tag_rel.to_owned()));
    for (child, parent) in [(3, 120), (4, 121), (5, 900)] {
        session.cgame.state.tag_parents.insert(child, parent);
        session
            .cgame
            .state
            .tag_names
            .insert(child, "tag_player".to_owned());
    }
    let interp_index = entities
        .iter()
        .enumerate()
        .map(|(i, e)| (e.number, i))
        .collect();
    let syncs = render
        .iter()
        .enumerate()
        .filter_map(|(i, ev)| match ev {
            CGameRenderEvent::EntitySync { entity_num, .. } => Some((*entity_num, i)),
            _ => None,
        })
        .collect();
    let ctx = TagAttachCtx {
        render: &render,
        session: &session,
        interp: &entities,
        interp_index: &interp_index,
        syncs: &syncs,
        vfs: Some(&vfs),
        frames: &HashMap::new(),
    };
    let mut assets = LiveAssets::default();
    let mut out = HashMap::new();

    // Player 3 resolves onto tank 120's `mountedMG42Player` (`tag_player` + `mg42nestbase`
    // `tag_mg42nest` + rotated `mg42nest` `tag_playerpo`, ~31 units above `tag_player`) even
    // with `density & 2`.
    let expected_p3 = glam::Vec3::new(100.0, 200.0, 74.0)
        + angles_to_axis(glam::Vec3::new(0.0, 90.0, 0.0)) * MOUNTED_MG42_NEST_FALLBACK_ORIGIN
        + angles_to_axis(glam::Vec3::new(0.0, 45.0, 0.0)) * MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN;
    let (p3_origin, p3_angles) =
        resolve_tag_attachment(&ctx, &mut assets, &mut out, 3, 0).expect("player 3 visible");
    assert!(
        (p3_origin - expected_p3).length() < 1e-3,
        "got {p3_origin:?}, expected {expected_p3:?}"
    );
    assert!((p3_origin.z - 104.953_125).abs() < 1e-3);
    assert!((p3_angles.y - 45.0).abs() < 1e-3);

    // First-person `EF_MOUNTEDTANK` camera anchor matches `mountedMG42Player.origin` too.
    let cam_origin = resolve_mounted_tank_tag_origin(
        &ctx,
        &mut assets,
        &mut out,
        3,
        glam::Vec3::new(-10.0, 45.0, 0.0),
    )
    .expect("mounted tank camera origin");
    assert!(
        (cam_origin - expected_p3).length() < 1e-3,
        "got {cam_origin:?}, expected {expected_p3:?}"
    );

    // Player 4 keeps its networked `tag_player` pose instead of sinking into tank 121's origin.
    let (p4_origin, _) =
        resolve_tag_attachment(&ctx, &mut assets, &mut out, 4, 0).expect("player 4 visible");
    assert!((p4_origin - glam::Vec3::new(300.0, 400.0, 74.0)).length() < 1e-3);

    // Player 5 stays visible at its networked pose even when tank 900 is absent from snapshot.
    let (p5_origin, _) =
        resolve_tag_attachment(&ctx, &mut assets, &mut out, 5, 0).expect("player 5 visible");
    assert!((p5_origin - glam::Vec3::new(500.0, 600.0, 74.0)).length() < 1e-3);

    // When VFS carries `mg42nestbase` / `mg42nest` tag data, `mounted_tank_player_origin`
    // evaluates both tags in sequence rather than the fallback offsets.
    let write_single_tag = |rel: &str, tag_name: &str, origin: [f32; 3]| {
        let mut buf = Vec::new();
        buf.extend_from_slice(TAG_MAGIC_WET);
        buf.extend_from_slice(&TAG_VERSION.to_le_bytes());
        buf.extend_from_slice(&1_i32.to_le_bytes());
        buf.extend_from_slice(&(16_i32 + 112_i32).to_le_bytes());
        let mut tname = [0_u8; 64];
        tname[..tag_name.len()].copy_from_slice(tag_name.as_bytes());
        buf.extend_from_slice(&tname);
        for v in origin {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for v in [1.0_f32, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0] {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        std::fs::write(root.join("etmain").join(rel), &buf).expect("write sibling .tag");
    };
    write_single_tag(
        "models/mapobjects/tanks_sd/mg42nestbase.tag",
        "tag_mg42nest",
        [0.0, 0.0, 28.0],
    );
    write_single_tag(
        "models/mapobjects/tanks_sd/mg42nest.tag",
        "tag_playerpo",
        [4.0, 0.0, 3.0],
    );
    let vfs_with_nest = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&root, "", "etmain"))
        .expect("remount temp VFS");
    let mut nest_assets = LiveAssets::default();
    let chained = mounted_tank_player_origin(
        Some(&vfs_with_nest),
        &mut nest_assets,
        (
            glam::Vec3::new(10.0, 20.0, 30.0),
            glam::Vec3::new(0.0, 90.0, 0.0),
        ),
        (glam::Vec3::new(0.0, 0.0, 50.0), glam::Mat3::IDENTITY),
        glam::Vec3::new(0.0, 0.0, 0.0),
    );
    // Tank at (10,20,30) yaw 90 + tag_player (0,0,50) + tag_mg42nest (0,0,28) +
    // player aiming yaw 0 so tag_playerpo (4,0,3) shifts +4 X, +3 Z -> (14, 20, 111).
    assert!(
        (chained - glam::Vec3::new(14.0, 20.0, 111.0)).length() < 1e-3,
        "got {chained:?}"
    );

    // PVS cluster union keeps both rider and parent clusters.
    let merged = merge_pvs_clusters(
        PvsCluster::from_clusters(vec![2, 5]),
        PvsCluster::from_clusters(vec![1, 5, 9]),
    );
    assert_eq!(merged.clusters, vec![1, 2, 5, 9]);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn union_frame_bounds_and_static_model_promotion() {
    // Multi-frame ET Z-up bounds convert to conservative Bevy Y-up AABB (with -Y flip)
    // and exceed the old hardcoded [-96, 96] box for large animated props/vehicles.
    let aabb = union_et_frame_bounds([
        (
            glam::Vec3::new(-200.0, -50.0, 0.0),
            glam::Vec3::new(200.0, 120.0, 80.0),
        ),
        (
            glam::Vec3::new(-180.0, -150.0, -10.0),
            glam::Vec3::new(240.0, 90.0, 160.0),
        ),
        (glam::Vec3::NAN, glam::Vec3::splat(999.0)),
    ])
    .expect("finite multi-frame union AABB");
    // ET X -> Bevy X: [-200, 240], ET Z -> Bevy Y: [-10, 160], ET Y -> Bevy -Z: [-120, 150].
    assert!((Vec3::from(aabb.min()) - Vec3::new(-200.0, -10.0, -120.0)).length() < 1e-4);
    assert!((Vec3::from(aabb.max()) - Vec3::new(240.0, 160.0, 150.0)).length() < 1e-4);

    // Degenerate or empty frame bounds return `None` to fall back to frame-0 mesh bounds.
    assert!(union_et_frame_bounds([]).is_none());
    assert!(union_et_frame_bounds([(glam::Vec3::ZERO, glam::Vec3::ZERO)]).is_none());

    // Static frame-0 `LiveVisual::Model` promotes when animation begins, without thrashing
    // back to static if an animated instance later pauses on frame 0.
    let static_vis = LiveVisual::Model {
        path: "models/props/flag.md3".to_owned(),
        skin: None,
        shader: None,
        animated: false,
    };
    let animated_vis = LiveVisual::Model {
        path: "models/props/flag.md3".to_owned(),
        skin: None,
        shader: None,
        animated: true,
    };
    let ref_static = LiveVisualRef::model("models/props/flag.md3");
    let ref_animated = LiveVisualRef::Model {
        path: "models/props/flag.md3",
        skin: None,
        shader: None,
        animated: true,
    };
    assert!(static_vis.matches(&ref_static));
    assert!(!static_vis.matches(&ref_animated));
    assert!(animated_vis.matches(&ref_animated));
    assert!(animated_vis.matches(&ref_static));
}

#[test]
fn dynamic_motion_vectors_snaps_teleports_non_finite_and_preserves_smooth_motion() {
    use crate::render::presets::VisualPreset;

    let mut app = App::new();
    app.insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
        .init_resource::<LoadedMapAssets>()
        .init_resource::<VisualLabConfig>()
        .add_systems(PostUpdate, sync_dynamic_motion_vectors_system);

    // LiveEntity root with a child Mesh3d (simulates character/vehicle/projectile rig).
    let live_root = app
        .world_mut()
        .spawn((LiveEntity { entity_num: 7 }, GlobalTransform::IDENTITY))
        .id();
    let initial_prev = Affine3A::from_translation(Vec3::new(0.0, 0.0, 0.0));
    let smooth_cur = GlobalTransform::from_translation(Vec3::new(40.0, 0.0, 0.0));
    let live_mesh = app
        .world_mut()
        .spawn((
            Mesh3d::default(),
            smooth_cur,
            PreviousGlobalTransform(initial_prev),
            ChildOf(live_root),
        ))
        .id();

    // InlineBrushModel mover Mesh3d with non-finite PreviousGlobalTransform.
    let mover_cur = GlobalTransform::from_translation(Vec3::new(10.0, 20.0, 30.0));
    let mover_mesh = app
        .world_mut()
        .spawn((
            InlineBrushModel { model_index: 1 },
            Visibility::Inherited,
            Mesh3d::default(),
            mover_cur,
            PreviousGlobalTransform(Affine3A::from_translation(Vec3::NAN)),
        ))
        .id();

    // Newly spawned LiveEntity mesh without `PreviousGlobalTransform`.
    let fresh_root = app
        .world_mut()
        .spawn((LiveEntity { entity_num: 8 }, GlobalTransform::IDENTITY))
        .id();
    let fresh_cur = GlobalTransform::from_translation(Vec3::new(5.0, 6.0, 7.0));
    let fresh_mesh = app
        .world_mut()
        .spawn((Mesh3d::default(), fresh_cur, ChildOf(fresh_root)))
        .id();

    // FirstPersonViewModel child mesh + main camera with `PreviousViewData`.
    let cam_prev = GlobalTransform::from_translation(Vec3::new(100.0, 50.0, 0.0));
    let cam_cur = GlobalTransform::from_translation(Vec3::new(110.0, 50.0, 0.0));
    let prev_view = PreviousViewData {
        view_from_world: Mat4::from(cam_prev.affine().inverse()),
        clip_from_world: Mat4::IDENTITY,
        unjittered_clip_from_world: Mat4::IDENTITY,
        clip_from_view: Mat4::IDENTITY,
        world_from_clip: Mat4::IDENTITY,
        view_from_clip: Mat4::IDENTITY,
    };
    app.world_mut()
        .spawn((Camera3d::default(), cam_cur, prev_view));
    let vm_root = app
        .world_mut()
        .spawn((FirstPersonViewModel, GlobalTransform::IDENTITY))
        .id();
    let vm_cur = GlobalTransform::from_translation(Vec3::new(112.0, 49.0, -2.0));
    let vm_mesh = app
        .world_mut()
        .spawn((
            Mesh3d::default(),
            vm_cur,
            PreviousGlobalTransform(Affine3A::from_translation(Vec3::new(-999.0, 0.0, 0.0))),
            ChildOf(vm_root),
        ))
        .id();

    // Disabled by default: system must be a complete no-op.
    app.update();
    assert_eq!(
        app.world()
            .get::<PreviousGlobalTransform>(live_mesh)
            .unwrap()
            .0,
        initial_prev
    );
    assert!(
        app.world()
            .get::<PreviousGlobalTransform>(fresh_mesh)
            .is_none()
    );

    // Enable `r_expMotionVectors`: first tick initializes newly spawned entities and snaps
    // non-finite `PreviousGlobalTransform` & viewmodel coherence.
    {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = true;
        cfg.motion_vectors = true;
    }
    app.update();
    // `live_root` was added on tick 1, so tick 2 tests steady-state smooth vs teleport.
    assert_eq!(
        app.world()
            .get::<PreviousGlobalTransform>(mover_mesh)
            .unwrap()
            .0,
        mover_cur.affine()
    );
    assert_eq!(
        app.world()
            .get::<PreviousGlobalTransform>(fresh_mesh)
            .unwrap()
            .0,
        fresh_cur.affine()
    );
    // Viewmodel `PreviousGlobalTransform` equals `cam_prev * cam_cur^-1 * vm_cur` (-10 X).
    let expected_vm_prev = cam_prev.affine() * cam_cur.affine().inverse() * vm_cur.affine();
    let actual_vm_prev = app
        .world()
        .get::<PreviousGlobalTransform>(vm_mesh)
        .unwrap()
        .0;
    assert!(
        (Vec3::from(actual_vm_prev.translation) - Vec3::from(expected_vm_prev.translation))
            .length()
            < 1e-4
    );

    // Tick 2: smooth motion (< 128 Quake units) preserves `PreviousGlobalTransform` untouched!
    let prev_smooth = Affine3A::from_translation(Vec3::new(40.0, 0.0, 0.0));
    let next_smooth = GlobalTransform::from_translation(Vec3::new(90.0, 0.0, 0.0));
    app.world_mut()
        .entity_mut(live_mesh)
        .insert((next_smooth, PreviousGlobalTransform(prev_smooth)));
    app.update();
    assert_eq!(
        app.world()
            .get::<PreviousGlobalTransform>(live_mesh)
            .unwrap()
            .0,
        prev_smooth
    );

    // Tick 3: teleport (> 128 Quake units jump) snaps `PreviousGlobalTransform` to current!
    let teleported_cur = GlobalTransform::from_translation(Vec3::new(
        90.0 + TELEPORT_RESET_DISTANCE_UNITS + 32.0,
        0.0,
        0.0,
    ));
    app.world_mut()
        .entity_mut(live_mesh)
        .insert((teleported_cur, PreviousGlobalTransform(prev_smooth)));
    app.update();
    assert_eq!(
        app.world()
            .get::<PreviousGlobalTransform>(live_mesh)
            .unwrap()
            .0,
        teleported_cur.affine()
    );

    // Tick 4: Classic preset disables dynamic motion-vector system cleanly (no-op).
    app.world_mut()
        .resource_mut::<RenderSettings>()
        .set_preset(VisualPreset::Classic);
    let nan_prev = Affine3A::from_translation(Vec3::NAN);
    app.world_mut()
        .entity_mut(mover_mesh)
        .insert(PreviousGlobalTransform(nan_prev));
    app.update();
    assert!(!affine_is_finite(
        &app.world()
            .get::<PreviousGlobalTransform>(mover_mesh)
            .unwrap()
            .0
    ));
}

#[test]
fn health_and_ammo_cabinets_track_stock_tags_and_missing_item_art() {
    use bevy::ecs::world::CommandQueue;

    // Verify full, partial, empty, refill, infinite-stock, and untrusted values.
    assert_eq!(cabinet_stock_count(100, 100), MAX_CABINET_TAGS);
    assert_eq!(cabinet_stock_count(50, 100), 3);
    assert_eq!(cabinet_stock_count(1, 100), 1);
    assert_eq!(cabinet_stock_count(0, 100), 0);
    assert_eq!(cabinet_stock_count(0, 0), 0);
    assert_eq!(cabinet_stock_count(50, 0), 0);
    assert_eq!(cabinet_stock_count(250, 100), MAX_CABINET_TAGS);
    assert_eq!(cabinet_stock_count(-5, 100), 0);
    assert_eq!(cabinet_stock_count(10, -5), 0);
    assert_eq!(
        cabinet_stock_count(CABINET_INFINITE_STOCK, CABINET_INFINITE_STOCK),
        MAX_CABINET_TAGS
    );
    assert_eq!(
        cabinet_stock_count(CABINET_INFINITE_STOCK, 20),
        MAX_CABINET_TAGS
    );
    assert_eq!(cabinet_stock_count(CABINET_INFINITE_STOCK, 0), 0);

    // Refill sequence: empty -> partial -> full.
    assert_eq!(cabinet_stock_count(0, 60), 0);
    assert_eq!(cabinet_stock_count(20, 60), 2);
    assert_eq!(cabinet_stock_count(60, 60), 6);

    // Both cabinet types expose exact ET:Legacy stand/item paths and 6 tags.
    let (h_stand, h_item, h_tags) = cabinet_assets(true);
    assert_eq!(h_stand, "models/mapobjects/supplystands/stand_health.md3");
    assert_eq!(h_item, "models/multiplayer/supplies/healthbox_wm.md3");
    assert_eq!(h_tags.len(), MAX_CABINET_TAGS);
    assert_eq!(h_tags[0], "tag_Medikit_01");
    assert_eq!(h_tags[5], "tag_Medikit_06");

    let (a_stand, a_item, a_tags) = cabinet_assets(false);
    assert_eq!(a_stand, "models/mapobjects/supplystands/stand_ammo.md3");
    assert_eq!(a_item, "models/multiplayer/supplies/ammobox_wm.md3");
    assert_eq!(a_tags.len(), MAX_CABINET_TAGS);
    assert_eq!(a_tags[0], "tag_ammo01");
    assert_eq!(a_tags[5], "tag_ammo06");

    // Visual reconciliation detects stock depletion/refill and cabinet type switches.
    let full_health = LiveVisual::Cabinet {
        health: true,
        stock: 6,
        stand: true,
    };
    assert!(full_health.matches(&LiveVisualRef::Cabinet {
        health: true,
        stock: 6,
        stand: true,
    }));
    assert!(!full_health.matches(&LiveVisualRef::Cabinet {
        health: true,
        stock: 3,
        stand: true,
    }));
    assert!(!full_health.matches(&LiveVisualRef::Cabinet {
        health: false,
        stock: 6,
        stand: true,
    }));
    // A native cabinet whose stand is baked into the static world (packs only) is distinct.
    assert!(!full_health.matches(&LiveVisualRef::Cabinet {
        health: true,
        stock: 6,
        stand: false,
    }));

    // Spawning verifies full, partial, empty, refill, tag-count bounding, and missing item art.
    let mut meshes = Assets::<Mesh>::default();
    let mut std_mats = Assets::<StandardMaterial>::default();
    let mut q3_mats = Assets::<Q3EnhancedMaterial>::default();
    let mut anims = Q3MaterialAnimations::default();
    let mut images = Assets::<Image>::default();
    let mut textures = TextureCache::default();
    let settings = RenderSettings::default();
    let mesh = meshes.add(Cuboid::new(1.0, 1.0, 1.0));
    let mat = ModelMaterial::Standard(std_mats.add(StandardMaterial::default()));
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut meshes,
        materials: &mut std_mats,
        q3_materials: &mut q3_mats,
        material_animations: &mut anims,
        images: &mut images,
        textures: &mut textures,
        vfs: None,
        shaders: None,
        settings: &settings,
        material_cache: None,
    };
    let stand_parts = LiveModelParts {
        lods: vec![vec![(mesh.clone(), mat.clone())]],
        radius: 16.0,
        missing: false,
    };
    let item_parts = LiveModelParts {
        lods: vec![vec![(mesh, mat)]],
        radius: 6.0,
        missing: false,
    };
    let missing_parts = LiveModelParts::default();
    let six_tags: Vec<Transform> = (0..MAX_CABINET_TAGS)
        .map(|i| Transform::from_xyz(i as f32 * 8.0, 12.0, 0.0))
        .collect();
    let two_tags = &six_tags[..2];

    let mut ecs = World::new();
    let mut queue = CommandQueue::default();
    let (full_root, partial_root, empty_root, bounded_root, missing_item_root) = {
        let mut commands = Commands::new(&mut queue, &ecs);
        let mut spawn_case =
            |commands: &mut Commands, item: &LiveModelParts, tags: &[Transform], stock: usize| {
                let root = commands.spawn(Transform::IDENTITY).id();
                let packs = spawn_cabinet_parts(
                    commands,
                    root,
                    &mut ctx,
                    &stand_parts,
                    item,
                    tags,
                    stock,
                    Vec3::ONE,
                    true,
                );
                (root, packs)
            };
        let (full_root, full_packs) = spawn_case(&mut commands, &item_parts, &six_tags, 6);
        assert_eq!(full_packs, 6);
        let (partial_root, partial_packs) = spawn_case(&mut commands, &item_parts, &six_tags, 3);
        assert_eq!(partial_packs, 3);
        let (empty_root, empty_packs) = spawn_case(&mut commands, &item_parts, &six_tags, 0);
        assert_eq!(empty_packs, 0);
        let (bounded_root, bounded_packs) = spawn_case(&mut commands, &item_parts, two_tags, 6);
        assert_eq!(bounded_packs, 2, "stock bounded to available tags");
        let (missing_item_root, missing_packs) =
            spawn_case(&mut commands, &missing_parts, &six_tags, 6);
        assert_eq!(missing_packs, 0, "missing supply art spawns zero packs");
        (
            full_root,
            partial_root,
            empty_root,
            bounded_root,
            missing_item_root,
        )
    };
    queue.apply(&mut ecs);

    let count_meshes = |ecs: &mut World, root: Entity| -> usize {
        let mut stack = vec![root];
        let mut total = 0;
        while let Some(e) = stack.pop() {
            if ecs.get::<Mesh3d>(e).is_some() {
                total += 1;
            }
            if let Some(children) = ecs.get::<Children>(e) {
                stack.extend_from_slice(children);
            }
        }
        total
    };
    // Stand (1 mesh) + N supply pack meshes.
    assert_eq!(count_meshes(&mut ecs, full_root), 1 + 6);
    assert_eq!(count_meshes(&mut ecs, partial_root), 1 + 3);
    assert_eq!(count_meshes(&mut ecs, empty_root), 1);
    assert_eq!(count_meshes(&mut ecs, bounded_root), 1 + 2);
    assert_eq!(
        count_meshes(&mut ecs, missing_item_root),
        1,
        "stand remains visible when supply item art is missing"
    );
}

#[test]
fn capture_flag_trap_animations_track_states_and_pvs_entry() {
    let trap_state = |team_num: i32, frame: i32| EntityState {
        e_type: ET_TRAP,
        team_num,
        frame,
        ..EntityState::default()
    };

    // Neutral (state 0): fixed on frame 0.
    let neutral = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 0));
    let mut lerp = ModelFrameLerp::default();
    assert_eq!(lerp.advance(neutral, 1000), (0, 0, 0.0));
    assert_eq!(lerp.advance(neutral, 2000), (0, 0, 0.0));

    // Axis flag rising (state 1): plays frames 0..=14 and holds frame 14 on same lerp.
    let axis_raise = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 1));
    assert_eq!(lerp.advance(axis_raise, 2000), (0, 1, 1.0));
    assert_eq!(lerp.advance(axis_raise, 2000 + 14 * 66), (14, 14, 0.0));
    assert_eq!(lerp.advance(axis_raise, 5000), (14, 14, 0.0));

    // Axis flag raised loop (state 3): resets to frame 20 and loops 20..231.
    let axis_raised = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 3));
    assert_eq!(lerp.advance(axis_raised, 5000), (20, 21, 1.0));
    assert_eq!(lerp.advance(axis_raised, 5000 + 210 * 66), (230, 20, 1.0));
    assert_eq!(lerp.advance(axis_raised, 5000 + 211 * 66), (20, 21, 1.0));

    // Team switch Axis -> Allies (state 5): resets to 235 and holds 249.
    let switch_to_allies = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 5));
    assert_eq!(lerp.advance(switch_to_allies, 20_000), (235, 236, 1.0));
    assert_eq!(
        lerp.advance(switch_to_allies, 20_000 + 14 * 66),
        (249, 249, 0.0)
    );

    // Allies raised loop (state 4): resets to 255 and loops 255..466.
    let allies_raised = FrameAnim::for_entity(ET_TRAP, &trap_state(1, 4));
    assert_eq!(lerp.advance(allies_raised, 25_000), (255, 256, 1.0));
    assert_eq!(
        lerp.advance(allies_raised, 25_000 + 210 * 66),
        (465, 255, 1.0)
    );

    // Captured flag entering PVS mid-state starts immediately in its raised loop.
    let mut pvs_axis = ModelFrameLerp::default();
    assert_eq!(pvs_axis.advance(axis_raised, 90_000), (20, 21, 1.0));
    let mut pvs_allies = ModelFrameLerp::default();
    assert_eq!(pvs_allies.advance(allies_raised, 90_000), (255, 256, 1.0));

    // Out-of-bounds frame or non-flag teamNum degrades safely without panicking.
    assert_eq!(
        FrameAnim::for_entity(ET_TRAP, &trap_state(1, -1)),
        FrameAnim::Fixed(0)
    );
    assert_eq!(
        FrameAnim::for_entity(ET_TRAP, &trap_state(1, 99)),
        FrameAnim::Fixed(0)
    );
    assert_eq!(
        FrameAnim::for_entity(ET_TRAP, &trap_state(0, 5)),
        FrameAnim::Fixed(5)
    );
}

#[test]
fn brush_movers_and_breakables_resolve_one_visual_model_while_constructibles_keep_two_stages() {
    let mut session = ClientGameSession::default();
    session.cgame.state.set_model_path(
        7,
        Some("models/mapobjects/tanks_sd/jagdtiger.md3".to_owned()),
    );
    session
        .cgame
        .state
        .set_model_path(8, Some("models/mapobjects/missing_prop.md3".to_owned()));
    session
        .cgame
        .state
        .set_model_path(9, Some("models/mapobjects/tanks_sd/tank.tag".to_owned()));

    let available = |path: &str| path != "models/mapobjects/missing_prop.md3";

    // 1. Mover with inline brush + visible secondary MD3 draws ONLY the MD3.
    let mover_visible_md3 = EntityState {
        e_type: ET_MOVER,
        solid: SOLID_BMODEL,
        modelindex: 3,
        modelindex2: 7,
        density: 0,
        ..EntityState::default()
    };
    assert_eq!(
        resolve_entity_render_model(
            &session,
            ET_MOVER,
            Some(&mover_visible_md3),
            Some(3),
            None,
            available,
        ),
        EntityRenderModel::External("models/mapobjects/tanks_sd/jagdtiger.md3"),
    );

    // 2. Mover with `density & 2` hides secondary MD3 and draws ONLY the inline brush.
    let mover_hidden_secondary = EntityState {
        density: 2,
        ..mover_visible_md3
    };
    assert_eq!(
        resolve_entity_render_model(
            &session,
            ET_MOVER,
            Some(&mover_hidden_secondary),
            Some(3),
            None,
            available,
        ),
        EntityRenderModel::InlineBrush(3),
    );

    // 3. Breakable (`ET_EXPLOSIVE`) with secondary MD3 draws ONLY the MD3 (ignores density&2).
    let explosive_md3 = EntityState {
        e_type: ET_EXPLOSIVE,
        solid: SOLID_BMODEL,
        modelindex: 4,
        modelindex2: 7,
        density: 2,
        ..EntityState::default()
    };
    assert_eq!(
        resolve_entity_render_model(
            &session,
            ET_EXPLOSIVE,
            Some(&explosive_md3),
            Some(4),
            None,
            available,
        ),
        EntityRenderModel::External("models/mapobjects/tanks_sd/jagdtiger.md3"),
    );

    // 4. Missing secondary art (unloaded MD3 or `.tag` or unmapped index) falls back to brush,
    // or to `None` when no inline brush exists.
    let missing_secondary = EntityState {
        modelindex2: 8,
        ..mover_visible_md3
    };
    assert_eq!(
        resolve_entity_render_model(
            &session,
            ET_MOVER,
            Some(&missing_secondary),
            Some(3),
            None,
            available,
        ),
        EntityRenderModel::InlineBrush(3),
    );
    assert_eq!(
        resolve_entity_render_model(
            &session,
            ET_MOVER,
            Some(&missing_secondary),
            None,
            None,
            available,
        ),
        EntityRenderModel::None,
    );
    let tag_secondary = EntityState {
        modelindex2: 9,
        ..mover_visible_md3
    };
    assert_eq!(
        resolve_entity_render_model(
            &session,
            ET_MOVER,
            Some(&tag_secondary),
            Some(3),
            None,
            available,
        ),
        EntityRenderModel::InlineBrush(3),
    );

    // 5. Intentional two-stage constructibles keep both inline stages independently drawn.
    let constructible = EntityState {
        e_type: ET_CONSTRUCTIBLE,
        solid: SOLID_BMODEL,
        modelindex: 5,
        modelindex2: 6,
        powerups: STATE_UNDERCONSTRUCTION,
        ..EntityState::default()
    };
    assert_eq!(
        entity_visual_kind(ET_CONSTRUCTIBLE),
        EntityVisualKind::Constructible
    );
    assert_eq!(
        constructible_stages(&constructible),
        [Some((5, false)), Some((6, true))]
    );
}

#[test]
fn scripted_mover_animation_restarts_stops_cleanly_and_handles_visibility_gaps() {
    // 1. Loop-to-loop frame range change resets immediately to the new clip's first frame.
    let clip_a = FrameAnim::for_entity(
        ET_MOVER,
        &EntityState {
            legs_anim: 0,
            torso_anim: 10,
            weapon: 100,
            frame: 0,
            anim_movetype: 1,
            ..EntityState::default()
        },
    );
    let clip_b = FrameAnim::for_entity(
        ET_MOVER,
        &EntityState {
            legs_anim: 20,
            torso_anim: 6,
            weapon: 100,
            frame: 0,
            anim_movetype: 1,
            ..EntityState::default()
        },
    );
    let mut lerp = ModelFrameLerp::default();
    assert_eq!(lerp.advance(clip_a, 1000), (0, 1, 1.0));
    assert_eq!(lerp.advance(clip_a, 1450), (4, 5, 0.5));
    assert_eq!(
        lerp.advance(clip_b, 1500),
        (20, 21, 1.0),
        "changing frame range resets cleanly to the new range"
    );

    // 2. Unchanged loop stays continuous, while bumping `anim_movetype` restarts same range.
    assert_eq!(lerp.advance(clip_b, 1750), (22, 23, 0.5));
    let clip_b_restarted = FrameAnim::for_entity(
        ET_MOVER,
        &EntityState {
            legs_anim: 20,
            torso_anim: 6,
            weapon: 100,
            frame: 0,
            anim_movetype: 2,
            ..EntityState::default()
        },
    );
    assert_eq!(
        lerp.advance(clip_b_restarted, 1800),
        (20, 21, 1.0),
        "animMovetype change restarts the same range from frame 20"
    );
    assert_eq!(lerp.advance(clip_b_restarted, 1850), (20, 21, 0.5));

    // 3. Zero-offset `stop_at_end` clip (`ET_GAMEMODEL` with `team_num == 1`) reaches and
    // holds its terminal pose without wrapping back to `first`.
    let stop_zero_offset = FrameAnim::for_entity(
        ET_GAMEMODEL,
        &EntityState {
            legs_anim: 10,
            torso_anim: 4,
            weapon: 100,
            frame: 0,
            team_num: 1,
            anim_movetype: 1,
            ..EntityState::default()
        },
    );
    let mut stop_lerp = ModelFrameLerp::default();
    assert_eq!(stop_lerp.advance(stop_zero_offset, 0), (10, 11, 1.0));
    assert_eq!(stop_lerp.advance(stop_zero_offset, 200), (12, 13, 1.0));
    assert_eq!(stop_lerp.advance(stop_zero_offset, 250), (12, 13, 0.5));
    assert_eq!(
        stop_lerp.advance(stop_zero_offset, 300),
        (13, 13, 0.0),
        "hits terminal frame 13"
    );
    assert_eq!(
        stop_lerp.advance(stop_zero_offset, 9000),
        (13, 13, 0.0),
        "holds terminal pose without wrapping"
    );

    // 4. Returning after a long visibility gap: looping clips stay cleanly in-phase,
    // stop-at-end clips snap to terminal pose without spinning.
    let mut gap_loop = ModelFrameLerp::default();
    assert_eq!(gap_loop.advance(clip_b, 0), (20, 21, 1.0));
    let (old, frame, back) = gap_loop.advance(clip_b, 60_250);
    // Period = 600 ms -> 60_250 mod 600 = 250 ms -> halfway between frame 22 and 23.
    assert_eq!((old, frame), (22, 23));
    assert!((back - 0.5).abs() < 1e-4, "got backlerp {back}");

    let mut gap_stop = ModelFrameLerp::default();
    assert_eq!(gap_stop.advance(stop_zero_offset, 0), (10, 11, 1.0));
    assert_eq!(gap_stop.advance(stop_zero_offset, 120_000), (13, 13, 0.0));
}

#[test]
fn airborne_mortar_and_rifle_grenades_align_with_trajectory_while_planted_items_keep_angles() {
    use crate::render::et_to_bevy_normal;

    let airborne_state = |weapon: i32, tr_time: i32, tr_base: glam::Vec3, tr_delta: glam::Vec3| {
        let mut s = EntityState {
            e_type: ET_MISSILE,
            weapon,
            ..EntityState::default()
        };
        s.pos.tr_type = TrajectoryType::Gravity;
        s.pos.tr_time = tr_time;
        s.pos.tr_base = tr_base;
        s.pos.tr_delta = tr_delta;
        s
    };

    // 1. Ascending and descending mortar shells align model +X with ET travel direction.
    let mortar_state = airborne_state(
        WeaponId::MortarSet.as_i32(),
        1000,
        glam::Vec3::ZERO,
        glam::Vec3::new(300.0, 0.0, 700.0),
    );
    let asc_vel = glam::Vec3::new(300.0, 0.0, 700.0);
    let asc_rot = missile_model_rotation(
        WeaponId::MortarSet.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::new(30.0, 0.0, 70.0),
        asc_vel,
        Some(&mortar_state),
        1100,
        None,
    );
    let asc_fwd = asc_rot * Vec3::X;
    assert!(
        (asc_fwd - et_to_bevy_normal(asc_vel)).length() < 1e-4,
        "ascending mortar forward {asc_fwd:?} != {:?}",
        et_to_bevy_normal(asc_vel)
    );
    assert!(asc_fwd.y > 0.5, "ascending mortar must point upward");

    let desc_vel = glam::Vec3::new(300.0, 0.0, -700.0);
    let desc_rot = missile_model_rotation(
        WeaponId::MapMortar.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::new(600.0, 0.0, 100.0),
        desc_vel,
        Some(&mortar_state),
        3000,
        None,
    );
    let desc_fwd = desc_rot * Vec3::X;
    assert!(
        (desc_fwd - et_to_bevy_normal(desc_vel)).length() < 1e-4,
        "descending mortar forward {desc_fwd:?} != {:?}",
        et_to_bevy_normal(desc_vel)
    );
    assert!(desc_fwd.y < -0.5, "descending mortar must point downward");

    // Near-zero velocity & delta fallback on mortar: uses valid angles or +Z up when unset.
    let zero_mortar = airborne_state(
        WeaponId::Mortar2Set.as_i32(),
        1000,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
    );
    let unset_rot = missile_model_rotation(
        WeaponId::Mortar2Set.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        Some(&zero_mortar),
        1000,
        None,
    );
    assert!(((unset_rot * Vec3::X) - Vec3::Y).length() < 1e-4);

    // 2. Rifle grenade flight and bounce: aligns on launch, curves with gravity, snaps on
    // bounce.
    let mut rg_state = RifleGrenadeDirState::default();
    let rg_launch = airborne_state(
        WeaponId::M7.as_i32(),
        2000,
        glam::Vec3::ZERO,
        glam::Vec3::new(500.0, 0.0, 250.0),
    );
    let launch_vel = glam::Vec3::new(500.0, 0.0, 250.0);
    let launch_rot = missile_model_rotation(
        WeaponId::M7.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        launch_vel,
        Some(&rg_launch),
        2000,
        Some(&mut rg_state),
    );
    assert!(((launch_rot * Vec3::X) - et_to_bevy_normal(launch_vel)).length() < 1e-4);

    // Mid-flight downward curve smoothly pitches below the launch angle.
    let fall_vel = glam::Vec3::new(500.0, 0.0, -350.0);
    let mid_rot = missile_model_rotation(
        WeaponId::M7.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::new(200.0, 0.0, 50.0),
        fall_vel,
        Some(&rg_launch),
        2200,
        Some(&mut rg_state),
    );
    let mid_fwd = mid_rot * Vec3::X;
    assert!(
        mid_fwd.y < (launch_rot * Vec3::X).y,
        "gravity must pitch rifle grenade nose downward"
    );

    // Bounce: new `pos.tr_time` snaps immediately to the reflected velocity direction.
    let bounce_vel = glam::Vec3::new(-200.0, 300.0, 180.0);
    let rg_bounce = airborne_state(
        WeaponId::M7.as_i32(),
        2500,
        glam::Vec3::new(300.0, 0.0, 10.0),
        bounce_vel,
    );
    let bounce_rot = missile_model_rotation(
        WeaponId::M7.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::new(300.0, 0.0, 10.0),
        bounce_vel,
        Some(&rg_bounce),
        2500,
        Some(&mut rg_state),
    );
    assert!(
        ((bounce_rot * Vec3::X) - et_to_bevy_normal(bounce_vel)).length() < 1e-4,
        "bounce must snap rifle grenade orientation to reflected velocity"
    );

    // 3. Stationary planted dynamite and landmines keep their existing `model_rotation` path.
    let planted_angles = glam::Vec3::new(0.0, 135.0, 0.0);
    let mut dyno_state = EntityState {
        e_type: ET_MISSILE,
        weapon: WeaponId::Dynamite.as_i32(),
        ..EntityState::default()
    };
    dyno_state.pos.tr_type = TrajectoryType::Stationary;
    let dyno_rot = missile_model_rotation(
        WeaponId::Dynamite.as_i32(),
        planted_angles,
        glam::Vec3::new(10.0, 20.0, 0.0),
        glam::Vec3::ZERO,
        Some(&dyno_state),
        4000,
        None,
    );
    assert!(dyno_rot.angle_between(model_rotation(planted_angles)) < 1e-5);

    let mine_angles = glam::Vec3::new(270.0, 45.0, 0.0);
    let mut mine_state = EntityState {
        e_type: ET_MISSILE,
        weapon: WeaponId::Landmine.as_i32(),
        ..EntityState::default()
    };
    mine_state.pos.tr_type = TrajectoryType::Stationary;
    let mine_rot = missile_model_rotation(
        WeaponId::Landmine.as_i32(),
        mine_angles,
        glam::Vec3::new(10.0, 20.0, 0.0),
        glam::Vec3::ZERO,
        Some(&mine_state),
        4000,
        None,
    );
    assert!(mine_rot.angle_between(model_rotation(mine_angles)) < 1e-5);

    // 4. Stationary landmines with zero `angles_deg` (the real ET server state for both
    // thrown and `misc_landmine` entities) stand model `+X` straight up (`+Y` in Bevy),
    // matching `CG_Missile`'s `ent.axis[0][2] = 1` + `RotateAroundDirection(axis, s.time)`.
    let mut thrown_mine = EntityState {
        e_type: ET_MISSILE,
        weapon: WeaponId::Landmine.as_i32(),
        time: 90,
        ..EntityState::default()
    };
    thrown_mine.pos.tr_type = TrajectoryType::Stationary;
    let thrown_rot = missile_model_rotation(
        WeaponId::Landmine.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::new(10.0, 20.0, 0.0),
        glam::Vec3::ZERO,
        Some(&thrown_mine),
        4000,
        None,
    );
    assert!(
        ((thrown_rot * Vec3::X) - Vec3::Y).length() < 1e-4,
        "stationary zero-angle landmine must point model +X straight up, got {:?}",
        thrown_rot * Vec3::X
    );

    // Map `misc_landmine` sends `pos.tr_delta = (0, 0, 1)` with zero `angles_deg`.
    let mut map_mine = thrown_mine;
    map_mine.pos.tr_delta = glam::Vec3::Z;
    let map_rot = missile_model_rotation(
        WeaponId::Landmine.as_i32(),
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        Some(&map_mine),
        4000,
        None,
    );
    assert!(((map_rot * Vec3::X) - Vec3::Y).length() < 1e-4);

    // Airborne rocket with zero `angles_deg` aligns model `+X` along `pos.tr_delta`.
    let rocket_vel = glam::Vec3::new(0.0, 900.0, 0.0);
    let rocket_state = airborne_state(5, 1000, glam::Vec3::ZERO, rocket_vel);
    let rocket_rot = missile_model_rotation(
        5,
        glam::Vec3::ZERO,
        glam::Vec3::ZERO,
        rocket_vel,
        Some(&rocket_state),
        1200,
        None,
    );
    assert!(((rocket_rot * Vec3::X) - et_to_bevy_normal(rocket_vel)).length() < 1e-4);
}

#[test]
fn r_dynamiclight_zero_preserves_dynamite_glow_while_suppressing_normal_dlights() {
    let render = vec![CGameRenderEvent::ScriptedLight {
        entity_num: 12,
        origin: glam::Vec3::new(10.0, 20.0, 30.0),
        color: [1.0, 0.8, 0.4],
        intensity: 0.9,
        radius: 250.0,
    }];
    let dynamite = vec![
        (55, glam::Vec3::new(100.0, 0.0, 0.0), 10_000), // armed -> red
        (56, glam::Vec3::new(200.0, 0.0, 0.0), 0),      // unarmed -> yellow
    ];
    let mut seen = HashMap::new();
    let mut out = Vec::new();

    // `r_dynamiclight 0`: suppresses ordinary scripted dlights, preserves both dynamite glows.
    collect_frame_lights(&render, &dynamite, &mut seen, 11_000, false, &mut out);
    assert_eq!(out.len(), 2);
    assert!(out.iter().all(|l| l.key < 0), "only dynamite lights remain");
    assert_eq!(out[0].color, [1.0, 0.0, 0.0]);
    assert_eq!(out[1].color, [1.0, 1.0, 0.0]);

    // `r_dynamiclight 1`: includes both ordinary scripted dlights and dynamite glows.
    collect_frame_lights(&render, &dynamite, &mut seen, 11_000, true, &mut out);
    assert_eq!(out.len(), 3);
    assert_eq!(out[0].key, 12);
}

#[test]
fn missile_team_skins_and_disguised_satchel_exemption() {
    let satchel = WeaponFile {
        missile_axis_skin: Some("models/multiplayer/satchel/satchel_axis.skin".into()),
        missile_allied_skin: Some("models/multiplayer/satchel/satchel_allied.skin".into()),
        ..WeaponFile::default()
    };

    assert_eq!(
        missile_team_skin(CgTeam::Axis as i32, &satchel),
        Some("models/multiplayer/satchel/satchel_axis.skin")
    );
    assert_eq!(
        missile_team_skin(CgTeam::Allies as i32, &satchel),
        Some("models/multiplayer/satchel/satchel_allied.skin")
    );
    assert_eq!(missile_team_skin(CgTeam::Spectator as i32, &satchel), None);

    // `LiveVisual::matches` distinguishes missiles whose team skins differ.
    let axis_vis = LiveVisual::Missile {
        path: Some("satchel.md3".into()),
        skin: Some("satchel_axis.skin".into()),
        shader: None,
    };
    let allied_ref = LiveVisualRef::Missile {
        path: Some("satchel.md3"),
        skin: Some("satchel_allied.skin"),
        shader: None,
    };
    assert!(!axis_vis.matches(&allied_ref));

    // Disguised Covert Ops holding `WP_SATCHEL` keeps their true team skin in 3P, whereas
    // any other weapon flips to the disguised uniform team.
    let disguised = 1 << PW_OPS_DISGUISED;
    assert_eq!(
        held_weapon_skin_team(CgTeam::Allies, WeaponId::Satchel.as_i32(), disguised),
        CgTeam::Allies as i32
    );
    assert_eq!(
        held_weapon_skin_team(CgTeam::Axis, WeaponId::Satchel.as_i32(), disguised),
        CgTeam::Axis as i32
    );
    assert_eq!(
        held_weapon_skin_team(CgTeam::Allies, 10, disguised),
        CgTeam::Axis as i32
    );
    assert_eq!(
        held_weapon_skin_team(CgTeam::Axis, 10, disguised),
        CgTeam::Allies as i32
    );
}

#[test]
fn dropped_item_stand_tag_spinning_and_modelindex2_weapon_rules() {
    // `tag_stand{frame}` resolution with fallback to `tag_stand`.
    assert_eq!(stand_tag_name(0), "tag_stand");
    assert_eq!(stand_tag_name(2), "tag_stand2");
    let stand_model = Md3Model {
        name: "stand".to_owned(),
        flags: 0,
        num_tags: 2,
        frames: vec![etgold_models::Md3Frame {
            mins: glam::Vec3::ZERO,
            maxs: glam::Vec3::ONE,
            local_origin: glam::Vec3::ZERO,
            radius: 1.0,
            name: String::new(),
        }],
        tag_names: vec!["tag_stand".to_owned(), "tag_stand2".to_owned()],
        tag_poses: vec![
            TagPose {
                origin: glam::Vec3::new(1.0, 0.0, 0.0),
                axis: glam::Mat3::IDENTITY,
            },
            TagPose {
                origin: glam::Vec3::new(5.0, 0.0, 0.0),
                axis: glam::Mat3::IDENTITY,
            },
        ],
        surfaces: Vec::new(),
    };
    let t0 = resolve_stand_tag(&stand_model, 0).expect("tag_stand");
    assert!((t0.origin.x - 1.0).abs() < 1e-4);
    let t2 = resolve_stand_tag(&stand_model, 2).expect("tag_stand2");
    assert!((t2.origin.x - 5.0).abs() < 1e-4);
    let fallback = resolve_stand_tag(&stand_model, 9).expect("fallback to tag_stand");
    assert!((fallback.origin.x - 1.0).abs() < 1e-4);

    // `ItemType::Weapon` with `modelindex2 != 0` overrides only the model path while
    // preserving 1.5x scale, stand placement, and `droppedAnglesHack`.
    let with_stand = WeaponFile {
        stand_model: Some("models/weapons2/mp40/mp40_stand.mdc".into()),
        pickup_model: Some("models/weapons2/mp40/ss_mp40.md3".into()),
        ..WeaponFile::default()
    };
    let mut spin_cache = None;
    let pres = resolve_item_presentation(
        ItemType::Weapon,
        Some("default.md3"),
        Some("models/custom/alt_mp40.md3"),
        Some(&with_stand),
        EF_SPINNING,
        ENTITYNUM_NONE,
        2,
        glam::Vec3::ZERO,
        1024,
        Some(&mut spin_cache),
    )
    .expect("weapon item");
    assert_eq!(pres.model, "models/custom/alt_mp40.md3");
    assert_eq!(pres.stand, Some("models/weapons2/mp40/mp40_stand.mdc"));
    assert_eq!(pres.stand_frame, 2);
    assert_eq!(pres.scale, Vec3::splat(1.5));
    assert!((pres.angles_deg.y - auto_angles_slow(1024).y).abs() < 1e-4);

    // Once landed (`ground_entity_num != ENTITYNUM_NONE`), tossed weapon keeps its last yaw.
    let landed = resolve_item_presentation(
        ItemType::Weapon,
        Some("default.md3"),
        Some("models/custom/alt_mp40.md3"),
        Some(&with_stand),
        EF_SPINNING,
        0,
        2,
        glam::Vec3::ZERO,
        2048,
        Some(&mut spin_cache),
    )
    .expect("landed weapon item");
    assert!((landed.angles_deg.y - auto_angles_slow(1024).y).abs() < 1e-4);

    // Standless weapon with `droppedAnglesHack` and `modelindex2 != 0` still gets +90 roll
    // and 1.5x scale.
    let hacked = WeaponFile {
        dropped_angles_hack: true,
        ..WeaponFile::default()
    };
    let flat = resolve_item_presentation(
        ItemType::Weapon,
        None,
        Some("models/custom/kar98.md3"),
        Some(&hacked),
        0,
        0,
        0,
        glam::Vec3::new(0.0, 45.0, 0.0),
        0,
        None,
    )
    .expect("standless weapon");
    assert_eq!(flat.model, "models/custom/kar98.md3");
    assert_eq!(flat.stand, None);
    assert_eq!(flat.scale, Vec3::splat(1.5));
    assert!((flat.angles_deg.z - 90.0).abs() < 1e-4);

    // Non-weapon `EF_SPINNING` item always rotates with `auto_angles_slow` at 1.0x scale.
    let spinning_item = resolve_item_presentation(
        ItemType::Team,
        Some("models/multiplayer/secretdocs/secretdocs.md3"),
        None,
        None,
        EF_SPINNING,
        0,
        0,
        glam::Vec3::ZERO,
        2048,
        None,
    )
    .expect("spinning objective");
    assert_eq!(spinning_item.scale, Vec3::ONE);
    assert!((spinning_item.angles_deg.y - auto_angles_slow(2048).y).abs() < 1e-4);
}

#[test]
fn spectator_barrel_tracking_uses_ps_client_num_and_mounted_flashes_attach() {
    // Spectating a mounted MG42 / AA gunner (local_client_num != ps.client_num)
    // tracks `ps.viewangles` whenever `other_entity_num == ps.client_num && viewlocked != 0`.
    let lerp = glam::Vec3::new(0.0, 10.0, 0.0);
    let view = glam::Vec3::new(-5.0, 135.0, 0.0);
    assert_eq!(
        mounted_barrel_render_angles(ET_MG42_BARREL, 7, lerp, 7, 1, view),
        view,
        "spectated MG42 gunner must track ps.viewangles"
    );
    assert_eq!(
        mounted_barrel_render_angles(ET_AAGUN, 7, lerp, 7, 1, view),
        view,
        "spectated AA gunner must track ps.viewangles"
    );
    assert_eq!(
        mounted_barrel_render_angles(ET_MG42_BARREL, 7, lerp, 7, 0, view),
        lerp,
        "un-viewlocked barrel stays on lerpAngles"
    );
    assert_eq!(
        mounted_barrel_render_angles(ET_MG42_BARREL, 8, lerp, 7, 1, view),
        lerp,
        "other gunner's barrel stays on lerpAngles"
    );

    // `ET_MG42_BARREL` attaches `mg42muzzleflash` + `MuzzleAnchor` at +40 forward
    // (scale 0.45 in 1P, 0.9 in 3P) owned by its gunner (or barrel when unmanned).
    let mg_1p = mounted_flash_spec(80, ET_MG42_BARREL, 0, 7, 0, 7, false).expect("1P MG42");
    assert_eq!((mg_1p.anchor_entity, mg_1p.shooter_entity), (7, 7));
    assert_eq!(mg_1p.local_pos_et, glam::Vec3::new(40.0, 0.0, 0.0));
    assert!((mg_1p.scale - 0.45).abs() < 1e-4);

    let mg_3p = mounted_flash_spec(80, ET_MG42_BARREL, 0, 7, 0, 2, false).expect("3P MG42");
    assert_eq!(mg_3p.anchor_entity, 7);
    assert!((mg_3p.scale - 0.9).abs() < 1e-4);

    let mg_unmanned =
        mounted_flash_spec(80, ET_MG42_BARREL, 0, -1, 0, 2, false).expect("unmanned MG42");
    assert_eq!(mg_unmanned.anchor_entity, 80);

    // 3P mounted tank gunner (`EF_MOUNTEDTANK`) attaches 0.85-scale flash + anchor, while
    // local 1P tank gunner uses `viewmodel.rs` instead.
    let tank_3p =
        mounted_flash_spec(4, ET_PLAYER, EF_MOUNTEDTANK, 0, 0, 2, false).expect("3P tank MG");
    assert_eq!(tank_3p.anchor_entity, 4);
    assert!((tank_3p.scale - 0.85).abs() < 1e-4);
    assert!(mounted_flash_spec(2, ET_PLAYER, EF_MOUNTEDTANK, 0, 0, 2, false).is_none());
    assert!(mounted_flash_spec(2, ET_PLAYER, EF_MOUNTEDTANK, 0, 0, 2, true).is_some());
    // AA gun: the flash follows the barrel that just fired (`modelindex2` already advanced).
    let aa = mounted_flash_spec(90, ET_AAGUN, 0, 7, 1, 2, false).expect("AA gun");
    assert_eq!(aa.local_pos_et, glam::Vec3::new(64.0, -20.0, 40.0));
    let aa = mounted_flash_spec(90, ET_AAGUN, 0, 7, 0, 2, false).expect("AA gun");
    assert_eq!(aa.local_pos_et, glam::Vec3::new(64.0, 20.0, 20.0));
}

#[test]
fn mounted_gunners_clamp_behind_their_gun() {
    let gun = |number: i32, e_type: i32, gunner: i32| InterpolatedEntity {
        number,
        e_type,
        e_flags: 0,
        origin: glam::Vec3::new(100.0, 200.0, 64.0),
        angles: glam::Vec3::ZERO,
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: 0,
        team_num: 0,
        teleported: false,
        state: EntityState {
            number,
            other_entity_num: gunner,
            ..EntityState::default()
        },
    };
    let ents = [gun(80, ET_MG42_BARREL, 7), gun(81, ET_AAGUN, 8)];
    let origin = glam::Vec3::new(50.0, 50.0, 24.0);
    let yaw90 = glam::Vec3::new(10.0, 90.0, 0.0);
    // `CG_Player`: 36 units behind the MG42 along the aim, keeping the player's height.
    let mg = mounted_gunner_origin(7, EF_MG42_ACTIVE, origin, yaw90, &ents);
    let fwd = angles_to_axis(yaw90).x_axis;
    let expected = glam::Vec3::new(100.0 - 36.0 * fwd.x, 200.0 - 36.0 * fwd.y, 24.0);
    assert!((mg - expected).length() < 1e-3, "{mg}");
    // 40 units behind the AA gun.
    let a = mounted_gunner_origin(8, EF_AAGUN_ACTIVE, origin, yaw90, &ents);
    let expected = glam::Vec3::new(100.0 - 40.0 * fwd.x, 200.0 - 40.0 * fwd.y, 24.0);
    assert!((a - expected).length() < 1e-3, "{a}");
    // Not mounted, on a tank, or no matching gun: networked origin.
    assert_eq!(mounted_gunner_origin(7, 0, origin, yaw90, &ents), origin);
    let tank = EF_MG42_ACTIVE | EF_MOUNTEDTANK;
    assert_eq!(mounted_gunner_origin(7, tank, origin, yaw90, &ents), origin);
    assert_eq!(
        mounted_gunner_origin(9, EF_MG42_ACTIVE, origin, yaw90, &ents),
        origin
    );
}

#[test]
fn tank_bits_chain_follows_cg_attach_bits_to_tank() {
    let tags = TankBitsTags::fallback(false);
    let tank = (
        glam::Vec3::new(10.0, 20.0, 30.0),
        glam::Vec3::new(0.0, 90.0, 0.0),
    );
    let tag_player = (glam::Vec3::new(0.0, 0.0, 50.0), glam::Mat3::IDENTITY);
    // Unmanned: the nest faces the tank's forward (+Y here) with a level gun.
    let aim_down = glam::Vec3::new(-30.0, 0.0, 0.0);
    let idle = tank_bits_poses(tank, tag_player, aim_down, false, &tags);
    let tank_fwd = angles_to_axis(tank.1).x_axis;
    assert!((idle.gun.1.x_axis - tank_fwd).length() < 1e-4);
    assert!((idle.base.0 - glam::Vec3::new(10.0, 20.0, 80.0)).length() < 1e-4);
    // Manned: the nest yaws to the gunner's world yaw and the gun pitches with the aim; the
    // flash sits on the gun's `tag_flash` along the aim.
    let aim = glam::Vec3::new(-20.0, 0.0, 0.0);
    let manned = tank_bits_poses(tank, tag_player, aim, true, &tags);
    let aim_fwd = angles_to_axis(aim).x_axis;
    assert!(
        (manned.gun.1.x_axis - aim_fwd).length() < 1e-4,
        "{:?}",
        manned.gun.1
    );
    let flash = manned.gun.0 + aim_fwd * MOUNTED_MG42_FLASH_TAG_FALLBACK_ORIGIN.x;
    assert!((manned.flash.0 - flash).length() < 1e-3);
    // The gunner stands on `tag_playerpo` of the nest.
    let upper_axis = angles_to_axis(glam::Vec3::new(0.0, 0.0, 0.0));
    let expected_player = manned.upper.0 + upper_axis * MOUNTED_MG42_PLAYERPO_FALLBACK_ORIGIN;
    assert!((manned.player - expected_player).length() < 1e-3);
}

#[test]
fn dropped_ammo_pack_with_density_2_uses_mod_model_0_shader() {
    // `CG_Item` (`cg_ents.c:922-928`) applies `modModels[0]` to dropped `WP_AMMO`
    // pickups with `density == 2` when `modelindex2 == 0`.
    let mut ammo = WeaponFile::default();
    ammo.mod_models[0] = Some("models/multiplayer/ammopack/ammopack_2".to_owned());

    assert_eq!(
        dropped_item_custom_shader(ItemType::Weapon, WeaponId::AmmoPack, 0, 2, Some(&ammo)),
        Some("models/multiplayer/ammopack/ammopack_2")
    );
    assert_eq!(
        dropped_item_custom_shader(ItemType::Weapon, WeaponId::AmmoPack, 0, 1, Some(&ammo)),
        None
    );
    assert_eq!(
        dropped_item_custom_shader(ItemType::Weapon, WeaponId::AmmoPack, 5, 2, Some(&ammo)),
        None
    );
    assert_eq!(
        dropped_item_custom_shader(ItemType::Weapon, WeaponId::Medpack, 0, 2, Some(&ammo)),
        None
    );
}

#[test]
fn beam_helpers_match_cg_beam_2_and_do_rail_core() {
    // `angles2` color tint (`0..=1` RGB), defaulting to white when unset.
    assert_eq!(beam_color_rgb(glam::Vec3::ZERO), [255, 255, 255]);
    assert_eq!(beam_color_rgb(glam::Vec3::ONE), [255, 255, 255]);
    assert_eq!(
        beam_color_rgb(glam::Vec3::new(0.5, 0.25, 1.0)),
        [128, 64, 255]
    );

    // Power-of-two UV tiling buckets for `ET_BEAM_2` (8-unit period) and `ET_BEAM` (256-unit).
    assert_eq!(beam_tile_u_bucket(8.0, 8.0), 1);
    assert_eq!(beam_tile_u_bucket(64.0, 8.0), 8);
    assert_eq!(beam_tile_u_bucket(200.0, 8.0), 32);
    assert_eq!(beam_tile_u_bucket(1024.0, 8.0), 64);
    assert_eq!(beam_tile_u_bucket(200.0, 256.0), 1);
    assert_eq!(beam_tile_u_bucket(512.0, 256.0), 2);

    // Crossed-quad ribbon mesh carries 4 outward-facing quads (16 verts, 24 indices) with
    // `ATTRIBUTE_COLOR` for shared `q3_enhanced.wgsl` pipelines.
    let mesh = beam_ribbon_mesh(16);
    assert_eq!(mesh.count_vertices(), 16);
    assert!(mesh.attribute(Mesh::ATTRIBUTE_COLOR).is_some());
    assert_eq!(mesh.indices().map(|i| i.len()), Some(24));
}
