use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use etgold_bsp::{
    BSP_MAGIC, BSP_VERSION, BspBrush, BspBrushSide, BspHeader, BspLeaf, BspMap, BspModel, BspNode,
    BspPlane, BspShader, BspVisData, LUMP_COUNT, LightGrid, LumpDirEntry,
};
use etgold_net::{
    ET_VEHICLE, EntityState, FRAGMENT_SIZE, InlineAreaMask, MsgReader, MsgWriter, PlayerState,
    ProtocolProfile, Snapshot, TrajectoryType, parse_packet_entities, write_snapshot,
};
use etgold_physics::{
    CONTENTS_SOLID, CONTENTS_TRANSLUCENT, CollisionWorld, EntityFlags, IbspCollisionWorld,
    LinkedEntity, SURF_GLASS, TraceResult,
};
use glam::Vec3;

use super::los::TEMPORAL_LOS_TTL_TICKS;
use super::{
    AssembledSnapshotEntities, COARSE_SOUND_QUANT_STEP, ClientInterestState, DEFAULT_CELL_SIZE,
    DEFAULT_MTU_PAYLOAD_LIMIT, DEFAULT_MTU_TRAILER_RESERVE, DEFAULT_SNAPSHOT_MTU_BUDGET,
    DynamicMtuBudget, EntityTeam, InterestEngine, InterestWorkerPool, ObserverChaseCamera,
    ObserverView, SpatialGrid, TrackedEntity, evaluate_interest_parallel,
    evaluate_observer_interest, is_enemy_visible, quantize_out_of_sight_sound_origin,
    remaining_mtu_budget, select_entities_for_observer, select_entities_with_dynamic_mtu,
};

const PLAYER_MINS: Vec3 = Vec3::new(-15.0, -15.0, -24.0);
const PLAYER_MAXS: Vec3 = Vec3::new(15.0, 15.0, 48.0);

fn make_entity(
    number: i32,
    pos: Vec3,
    team: EntityTeam,
    is_player: bool,
    wire_bytes: usize,
) -> TrackedEntity {
    let mut state = EntityState {
        number,
        ..EntityState::default()
    };
    state.pos.tr_base = pos;
    TrackedEntity {
        state,
        team,
        is_player,
        mins: PLAYER_MINS,
        maxs: PLAYER_MAXS,
        estimated_wire_bytes: wire_bytes,
        is_vehicle: false,
        vehicle_exposed_occupants: ([0; 8], 0),
        single_client: None,
        broadcast: false,
        full_rate: false,
        enemy_reveal: None,
    }
}

fn make_axial_box_brush(
    planes: &mut Vec<BspPlane>,
    brush_sides: &mut Vec<BspBrushSide>,
    brushes: &mut Vec<BspBrush>,
    mins: Vec3,
    maxs: Vec3,
    shader_num: i32,
) -> i32 {
    let first_side = brush_sides.len() as i32;
    let faces = [
        (Vec3::X, maxs.x),
        (-Vec3::X, -mins.x),
        (Vec3::Y, maxs.y),
        (-Vec3::Y, -mins.y),
        (Vec3::Z, maxs.z),
        (-Vec3::Z, -mins.z),
    ];
    for (normal, dist) in faces {
        let plane_num = planes.len() as i32;
        planes.push(BspPlane { normal, dist });
        brush_sides.push(BspBrushSide {
            plane_num,
            shader_num,
        });
    }
    let brush_idx = brushes.len() as i32;
    brushes.push(BspBrush {
        first_side,
        num_sides: 6,
        shader_num,
    });
    brush_idx
}

fn make_box_brushes_world(box_defs: &[(Vec3, Vec3, u32, u32)]) -> IbspCollisionWorld {
    let mut shaders = Vec::with_capacity(box_defs.len());
    let mut planes = vec![BspPlane {
        normal: Vec3::X,
        dist: 0.0,
    }];
    let mut brush_sides = Vec::new();
    let mut brushes = Vec::new();
    let mut leaf_brushes = Vec::new();

    for (i, &(mins, maxs, surface_flags, content_flags)) in box_defs.iter().enumerate() {
        shaders.push(BspShader {
            name: format!("textures/test/brush_{i}"),
            surface_flags: surface_flags as i32,
            content_flags: content_flags as i32,
        });
        let brush = make_axial_box_brush(
            &mut planes,
            &mut brush_sides,
            &mut brushes,
            mins,
            maxs,
            i as i32,
        );
        leaf_brushes.push(brush);
    }

    let nodes = vec![BspNode {
        plane: 0,
        children: [-1, -2],
        mins: [-1024, -1024, -1024],
        maxs: [1024, 1024, 1024],
    }];
    let num_lb = leaf_brushes.len() as i32;
    let leaves = vec![
        BspLeaf {
            cluster: 0,
            area: 0,
            mins: [0, -1024, -1024],
            maxs: [1024, 1024, 1024],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: num_lb,
        },
        BspLeaf {
            cluster: 0,
            area: 0,
            mins: [-1024, -1024, -1024],
            maxs: [0, 1024, 1024],
            first_leaf_face: 0,
            num_leaf_faces: 0,
            first_leaf_brush: 0,
            num_leaf_brushes: num_lb,
        },
    ];
    let models = vec![BspModel {
        mins: Vec3::new(-1024.0, -1024.0, -1024.0),
        maxs: Vec3::new(1024.0, 1024.0, 1024.0),
        first_face: 0,
        num_faces: 0,
        first_brush: 0,
        num_brushes: num_lb,
    }];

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
        shaders,
        planes,
        nodes,
        leaves,
        leaf_faces: Vec::new(),
        leaf_brushes,
        models,
        brushes,
        brush_sides,
        draw_verts: Vec::new(),
        draw_indexes: Vec::new(),
        fogs: Vec::new(),
        faces: Vec::new(),
        lightmaps: Vec::new(),
        light_grid: LightGrid::empty(),
        vis_data: BspVisData::default(),
    };

    IbspCollisionWorld::from_bsp(&bsp, "")
}

fn make_wall_world() -> IbspCollisionWorld {
    make_box_brushes_world(&[(
        Vec3::new(-32.0, -512.0, -512.0),
        Vec3::new(32.0, 512.0, 512.0),
        0,
        CONTENTS_SOLID,
    )])
}

struct InstrumentedWorld<'a> {
    inner: &'a IbspCollisionWorld,
    trace_count: AtomicUsize,
    panic_origin: Option<Vec3>,
}

impl<'a> InstrumentedWorld<'a> {
    fn new(inner: &'a IbspCollisionWorld) -> Self {
        Self {
            inner,
            trace_count: AtomicUsize::new(0),
            panic_origin: None,
        }
    }

    fn with_panic_at(inner: &'a IbspCollisionWorld, panic_origin: Vec3) -> Self {
        Self {
            inner,
            trace_count: AtomicUsize::new(0),
            panic_origin: Some(panic_origin),
        }
    }

    fn take_trace_count(&self) -> usize {
        self.trace_count.swap(0, Ordering::SeqCst)
    }
}

impl CollisionWorld for InstrumentedWorld<'_> {
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        if let Some(target) = self.panic_origin {
            assert!(
                !(start.distance_squared(target) <= 4.0 && end.z < 30.0),
                "injected worker panic at {target:?}"
            );
        }
        self.trace_count.fetch_add(1, Ordering::Relaxed);
        self.inner
            .box_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
    ) -> TraceResult {
        self.inner
            .capsule_trace(start, end, mins, maxs, model_idx, content_mask)
    }

    fn transformed_box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.inner.transformed_box_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    fn transformed_capsule_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        model_idx: usize,
        content_mask: u32,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> TraceResult {
        self.inner.transformed_capsule_trace(
            start,
            end,
            mins,
            maxs,
            model_idx,
            content_mask,
            origin,
            angles_deg,
        )
    }

    fn point_contents(&self, point: Vec3, model_idx: usize) -> u32 {
        self.inner.point_contents(point, model_idx)
    }

    fn transformed_point_contents(
        &self,
        point: Vec3,
        model_idx: usize,
        origin: Vec3,
        angles_deg: Vec3,
    ) -> u32 {
        self.inner
            .transformed_point_contents(point, model_idx, origin, angles_deg)
    }

    fn num_inline_models(&self) -> usize {
        self.inner.num_inline_models()
    }

    fn inline_model_bounds(&self, model_idx: usize) -> Option<(Vec3, Vec3)> {
        self.inner.inline_model_bounds(model_idx)
    }

    fn entity_string(&self) -> &str {
        self.inner.entity_string()
    }

    fn point_leafnum(&self, point: Vec3) -> usize {
        self.inner.point_leafnum(point)
    }

    fn box_leafnums(&self, mins: Vec3, maxs: Vec3, max_leaves: usize) -> Vec<usize> {
        self.inner.box_leafnums(mins, maxs, max_leaves)
    }

    fn leaf_cluster(&self, leaf_num: usize) -> i32 {
        self.inner.leaf_cluster(leaf_num)
    }

    fn leaf_area(&self, leaf_num: usize) -> i32 {
        self.inner.leaf_area(leaf_num)
    }

    fn num_clusters(&self) -> usize {
        self.inner.num_clusters()
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.inner.in_pvs(p1, p2)
    }

    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        self.inner.in_pvs_ignore_portals(p1, p2)
    }

    fn cluster_pvs(&self, cluster: i32) -> Option<&[u8]> {
        self.inner.cluster_pvs(cluster)
    }

    fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.inner.areas_connected(area1, area2)
    }

    fn write_area_bits(&self, area: i32, out: &mut [u8]) -> usize {
        self.inner.write_area_bits(area, out)
    }

    fn link_entity(&mut self, _entity: LinkedEntity) {}

    fn unlink_entity(&mut self, _entity_num: i32) {}

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        self.inner.entities_in_box(mins, maxs, max_count)
    }

    fn trace_world_and_entities(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.inner.trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }

    fn point_contents_world_and_entities(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        self.inner
            .point_contents_world_and_entities(point, pass_entity_num)
    }
}

#[test]
fn spatial_grid_radius_query_is_exact_and_deterministic() {
    let entities = vec![
        make_entity(
            1,
            Vec3::new(100.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ),
        make_entity(
            2,
            Vec3::new(600.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ),
        make_entity(
            3,
            Vec3::new(2000.0, 2000.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ),
        make_entity(
            4,
            Vec3::new(f32::NAN, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ),
        make_entity(5, Vec3::new(-400.0, 300.0, 0.0), EntityTeam::Axis, true, 32),
    ];

    let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
    grid.rebuild(&entities);
    assert_eq!(grid.len(), 4);

    let mut hits = Vec::new();
    grid.query_radius(Vec3::ZERO, 650.0, &mut hits);
    assert_eq!(hits, vec![0, 1, 4]);

    grid.query_radius(Vec3::ZERO, 100_000.0, &mut hits);
    assert_eq!(hits, vec![0, 1, 2, 4]);

    grid.query_radius(Vec3::splat(f32::NAN), 500.0, &mut hits);
    assert!(hits.is_empty());
}

#[test]
fn priority_accumulator_emits_near_every_tick_and_throttles_far() {
    let world = IbspCollisionWorld::empty();
    let mut train =
        make_entity(30, Vec3::X * 8000., EntityTeam::Neutral, false, 32).with_broadcast();
    train.full_rate = true;
    let entities = vec![
        train,
        make_entity(10, Vec3::new(400.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
        make_entity(
            20,
            Vec3::new(4000.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ),
    ];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 5000.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut state = ClientInterestState::new();

    let mut near_count = 0usize;
    let mut far_count = 0usize;
    for _ in 0..20 {
        let (selected, _) =
            select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);
        assert!(selected.iter().any(|e| e.number == 30));
        if selected.iter().any(|e| e.number == 10) {
            near_count += 1;
        }
        if selected.iter().any(|e| e.number == 20) {
            far_count += 1;
        }
    }

    assert_eq!(near_count, 20);
    assert!((2..=5).contains(&far_count), "far_count was {far_count}");
}

#[test]
fn enemy_secret_entities_reach_own_team_spectators_and_listed_enemies_only() {
    let world = IbspCollisionWorld::empty();
    // An unspotted Axis landmine (`G_LandmineSnapshotCallback`) revealed to client 7 only.
    let entities = vec![
        make_entity(700, Vec3::new(64.0, 0.0, 0.0), EntityTeam::Axis, false, 32)
            .with_enemy_secret(vec![7]),
    ];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let sees = |client_num: i32, team: EntityTeam| {
        let observer = ObserverView {
            client_num,
            eye_origin: Vec3::ZERO,
            chase_camera: None,
            velocity: Vec3::ZERO,
            team,
            view_distance: 5000.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut state = ClientInterestState::new();
        let (selected, _) =
            select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);
        selected.iter().any(|e| e.number == 700)
    };
    assert!(sees(1, EntityTeam::Axis), "own team");
    assert!(sees(2, EntityTeam::Neutral), "spectator");
    assert!(!sees(3, EntityTeam::Allies), "unspotted enemy");
    assert!(sees(7, EntityTeam::Allies), "revealed enemy");
}

#[test]
fn mtu_byte_budget_caps_emitted_entities_and_prioritizes_threats() {
    let world = IbspCollisionWorld::empty();
    let mut entities = Vec::new();
    for i in 1..=10 {
        entities.push(make_entity(
            i,
            Vec3::new(300.0 + (i as f32) * 10.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ));
    }
    entities.push(make_entity(
        100,
        Vec3::new(500.0, 50.0, 0.0),
        EntityTeam::Axis,
        true,
        32,
    ));
    entities.push(make_entity(
        101,
        Vec3::new(520.0, -50.0, 0.0),
        EntityTeam::Axis,
        true,
        32,
    ));

    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: 160,
    };
    let mut state = ClientInterestState::new();

    let (selected, visible_enemies) =
        select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);

    assert_eq!(selected.len(), 5);
    assert_eq!(visible_enemies, vec![100, 101]);
    assert!(selected.iter().any(|e| e.number == 100));
    assert!(selected.iter().any(|e| e.number == 101));
    assert!(selected.windows(2).all(|w| w[0].number < w[1].number));
}

#[test]
fn hidden_enemy_behind_solid_bsp_wall_is_never_emitted_while_open_enemy_and_allies_are() {
    let world = make_wall_world();

    let hidden_enemy = make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
    let open_enemy = make_entity(
        11,
        Vec3::new(-200.0, 200.0, 0.0),
        EntityTeam::Axis,
        true,
        32,
    );
    let wall_ally = make_entity(
        12,
        Vec3::new(200.0, 40.0, 0.0),
        EntityTeam::Allies,
        true,
        32,
    );
    let wall_prop = make_entity(
        13,
        Vec3::new(200.0, -40.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    );

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::new(320.0, 0.0, 0.0),
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };

    assert!(!is_enemy_visible(&world, &observer, &hidden_enemy));
    assert!(is_enemy_visible(&world, &observer, &open_enemy));
    assert!(is_enemy_visible(&world, &observer, &wall_ally));
    assert!(is_enemy_visible(&world, &observer, &wall_prop));

    let entities = vec![hidden_enemy, open_enemy, wall_ally, wall_prop];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let mut state = ClientInterestState::new();

    let (selected, visible_enemies) =
        select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);

    let emitted_nums: Vec<i32> = selected.iter().map(|e| e.number).collect();
    assert!(!emitted_nums.contains(&10), "hidden enemy leaked!");
    assert!(emitted_nums.contains(&11), "open enemy missing");
    assert!(emitted_nums.contains(&12), "ally missing");
    assert!(emitted_nums.contains(&13), "neutral prop missing");
    assert_eq!(visible_enemies, vec![11]);
    assert!(!state.visible_enemies.contains(&10));
    assert!(state.visible_enemies.contains(&11));
}

#[test]
fn coarse_sound_quantization_snaps_to_step_and_handles_non_finite() {
    let q = quantize_out_of_sight_sound_origin(Vec3::new(195.0, -70.0, 63.0));
    assert_eq!(q, Vec3::new(256.0, -128.0, 0.0));
    assert_eq!(q.x % COARSE_SOUND_QUANT_STEP, 0.0);
    assert_eq!(q.y % COARSE_SOUND_QUANT_STEP, 0.0);
    assert_eq!(q.z % COARSE_SOUND_QUANT_STEP, 0.0);

    let bad = quantize_out_of_sight_sound_origin(Vec3::new(f32::NAN, 10.0, 20.0));
    assert_eq!(bad, Vec3::ZERO);
}

#[test]
fn parallel_batch_evaluation_matches_sequential_across_128_observers() {
    let world = make_wall_world();

    let mut entities = Vec::with_capacity(128);
    for i in 0..128_i32 {
        let side = if (i % 4) < 2 { -1.0 } else { 1.0 };
        let team = if i % 2 == 0 {
            EntityTeam::Allies
        } else {
            EntityTeam::Axis
        };
        let pos = Vec3::new(
            side * (120.0 + ((i / 2) % 8) as f32 * 40.0),
            (((i / 16) as f32) - 4.0) * 60.0,
            0.0,
        );
        entities.push(make_entity(i, pos, team, true, 32));
    }

    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);

    let observers: Vec<ObserverView> = entities
        .iter()
        .map(|e| ObserverView {
            client_num: e.state.number,
            eye_origin: e.world_origin() + Vec3::new(0.0, 0.0, 40.0),
            chase_camera: None,
            velocity: Vec3::new(100.0, 0.0, 0.0),
            team: e.team,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        })
        .collect();

    let mut seq_states = vec![ClientInterestState::new(); observers.len()];
    let mut par_states = vec![ClientInterestState::new(); observers.len()];

    let seq_results =
        evaluate_interest_parallel(&world, &grid, &entities, &observers, &mut seq_states, 1);
    let par_results =
        evaluate_interest_parallel(&world, &grid, &entities, &observers, &mut par_states, 4);

    assert_eq!(seq_results.len(), 128);
    assert_eq!(par_results.len(), 128);
    for idx in 0..128 {
        assert_eq!(seq_results[idx].0, par_results[idx].0);
        assert_eq!(seq_results[idx].1, par_results[idx].1);
        assert_eq!(
            seq_states[idx].visible_enemies,
            par_states[idx].visible_enemies
        );
    }
}

#[test]
fn carry_forward_prevents_entity_blinking_and_emits_zero_wire_bits() {
    let world = make_wall_world();

    let old_10 = make_entity(
        10,
        Vec3::new(-180.0, 100.0, 0.0),
        EntityTeam::Allies,
        true,
        32,
    )
    .state;
    let old_20 = make_entity(
        20,
        Vec3::new(-4000.0, 0.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    )
    .state;
    let old_30 = make_entity(
        30,
        Vec3::new(-180.0, -100.0, 0.0),
        EntityTeam::Axis,
        true,
        32,
    )
    .state;

    let old_snap = Snapshot {
        server_time: 1000,
        message_num: 10,
        delta_num: -1,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0]),
        player_state: PlayerState::default(),
        entities: vec![old_10, old_20, old_30],
        server_command_num: 0,
        valid: true,
    };

    let cur_entities = vec![
        make_entity(
            10,
            Vec3::new(-160.0, 120.0, 0.0),
            EntityTeam::Allies,
            true,
            32,
        ),
        make_entity(
            20,
            Vec3::new(-4005.0, 0.0, 0.0),
            EntityTeam::Neutral,
            false,
            32,
        ),
        make_entity(30, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
    ];

    let mut grid = SpatialGrid::default();
    grid.rebuild(&cur_entities);
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 5000.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut state = ClientInterestState::new();

    let result = evaluate_observer_interest(&world, &grid, &cur_entities, &observer, &mut state);
    assert_eq!(result.updated_entities.len(), 1);
    assert_eq!(result.updated_entities[0].number, 10);
    assert_eq!(result.relevant_entity_nums, vec![10, 20]);

    let assembled = result.assemble_snapshot_entities(Some(&old_snap), 256, Some(&mut state));
    assert_eq!(assembled.updated_count, 1);
    assert_eq!(assembled.carried_forward_count, 1);
    assert_eq!(assembled.removed_count, 1);
    assert_eq!(
        assembled
            .entities
            .iter()
            .map(|e| e.number)
            .collect::<Vec<_>>(),
        vec![10, 20]
    );
    assert_eq!(assembled.entities[1], old_20);
    assert!(assembled.visible_enemies.is_empty());

    let baselines = BTreeMap::new();
    let profile = ProtocolProfile::EtLegacy;
    let new_snap = Snapshot {
        server_time: 1050,
        message_num: 11,
        delta_num: 10,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0]),
        player_state: PlayerState::default(),
        entities: assembled.entities.clone(),
        server_command_num: 0,
        valid: true,
    };
    let mut w_carry = MsgWriter::new(FRAGMENT_SIZE);
    write_snapshot(
        &mut w_carry,
        &new_snap,
        Some(&old_snap),
        &baselines,
        profile,
    )
    .expect("write carry-forward snapshot");

    let old_without_20 = Snapshot {
        entities: vec![old_10, old_30],
        ..old_snap.clone()
    };
    let new_without_20 = Snapshot {
        entities: vec![assembled.entities[0]],
        ..new_snap.clone()
    };
    let mut w_ref = MsgWriter::new(FRAGMENT_SIZE);
    write_snapshot(
        &mut w_ref,
        &new_without_20,
        Some(&old_without_20),
        &baselines,
        profile,
    )
    .expect("write reference snapshot");
    assert_eq!(
        w_carry.bit_pos(),
        w_ref.bit_pos(),
        "carried-forward unchanged entity must consume 0 wire bits"
    );
}

#[test]
fn head_and_feet_direct_los_detects_peeking_over_sill_and_under_gap() {
    let sill_world = make_box_brushes_world(&[
        (
            Vec3::new(-16.0, -512.0, -512.0),
            Vec3::new(16.0, 512.0, 36.0),
            0,
            CONTENTS_SOLID,
        ),
        (
            Vec3::new(-16.0, -512.0, 54.0),
            Vec3::new(16.0, 512.0, 512.0),
            0,
            CONTENTS_SOLID,
        ),
    ]);
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 44.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let head_peeker = make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
    assert!(
        is_enemy_visible(&sill_world, &observer, &head_peeker),
        "enemy peeking unpadded head through window slot must be visible"
    );

    let gap_world = make_box_brushes_world(&[(
        Vec3::new(-16.0, -512.0, -12.0),
        Vec3::new(16.0, 512.0, 512.0),
        0,
        CONTENTS_SOLID,
    )]);
    let low_observer = ObserverView {
        eye_origin: Vec3::new(-200.0, 0.0, -20.0),
        ..observer
    };
    assert!(
        is_enemy_visible(&gap_world, &low_observer, &head_peeker),
        "enemy visible by unpadded feet under wall gap must be visible"
    );
}

#[test]
fn translucent_glass_allows_los_while_opaque_wall_behind_glass_still_blocks() {
    let glass_world = make_box_brushes_world(&[(
        Vec3::new(-8.0, -512.0, -512.0),
        Vec3::new(8.0, 512.0, 512.0),
        SURF_GLASS,
        CONTENTS_SOLID | CONTENTS_TRANSLUCENT,
    )]);
    let surf_glass_world = make_box_brushes_world(&[(
        Vec3::new(-8.0, -512.0, -512.0),
        Vec3::new(8.0, 512.0, 512.0),
        SURF_GLASS,
        CONTENTS_SOLID,
    )]);
    let glass_plus_wall = make_box_brushes_world(&[
        (
            Vec3::new(-8.0, -512.0, -512.0),
            Vec3::new(8.0, 512.0, 512.0),
            SURF_GLASS,
            CONTENTS_SOLID | CONTENTS_TRANSLUCENT,
        ),
        (
            Vec3::new(80.0, -512.0, -512.0),
            Vec3::new(112.0, 512.0, 512.0),
            0,
            CONTENTS_SOLID,
        ),
    ]);

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let enemy = make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);

    assert!(
        is_enemy_visible(&glass_world, &observer, &enemy),
        "enemy behind translucent glass must be visible"
    );
    assert!(
        is_enemy_visible(&surf_glass_world, &observer, &enemy),
        "enemy behind SURF_GLASS surface must be visible"
    );
    assert!(
        !is_enemy_visible(&glass_plus_wall, &observer, &enemy),
        "opaque wall behind glass must still occlude enemy"
    );
}

#[test]
fn visible_enemies_records_only_emitted_enemies_sorted_for_binary_search() {
    let world = IbspCollisionWorld::empty();
    let entities = vec![
        make_entity(30, Vec3::new(400.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
        make_entity(10, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
        make_entity(20, Vec3::new(300.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
    ];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: 64,
    };
    let mut state = ClientInterestState::new();

    let (selected, visible_enemies) =
        select_entities_for_observer(&world, &grid, &entities, &observer, &mut state);

    assert_eq!(selected.len(), 2);
    assert_eq!(visible_enemies, vec![10, 20]);
    assert_eq!(state.visible_enemies(), &[10, 20]);
    assert!(state.visible_enemies().binary_search(&10).is_ok());
    assert!(state.visible_enemies().binary_search(&20).is_ok());
    assert!(
        state.visible_enemies().binary_search(&30).is_err(),
        "budget-dropped enemy must not be recorded in visible_enemies"
    );
    assert!(state.is_enemy_emitted(10));
    assert!(!state.is_enemy_emitted(30));
}

#[test]
fn los_raycast_budget_stays_within_twelve_rays_and_exploits_symmetry() {
    let wall_world = make_wall_world();
    let counted = InstrumentedWorld::new(&wall_world);

    let entities = vec![
        make_entity(0, Vec3::new(-200.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
        {
            let mut e = make_entity(1, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
            e.state.pos.tr_delta = Vec3::new(0.0, 250.0, 0.0);
            e
        },
    ];
    let observers = vec![ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::new(0.0, 250.0, 0.0),
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    }];
    let mut states = vec![ClientInterestState::new()];
    let mut engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
    engine.rebuild_grid(&entities);

    let results = engine.evaluate_batch(&counted, &entities, &observers, &mut states);
    let total_traces = counted.take_trace_count();
    assert!(results[0].visible_enemies.is_empty());
    assert!(
        total_traces <= 27,
        "expected <= 27 total traces including O(N) precompute, got {total_traces}"
    );

    let empty_world = IbspCollisionWorld::empty();
    let counted_open = InstrumentedWorld::new(&empty_world);
    let open_entities = vec![
        make_entity(0, Vec3::new(-100.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
        make_entity(1, Vec3::new(100.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
    ];
    let open_observers = vec![
        ObserverView {
            client_num: 0,
            eye_origin: Vec3::new(-100.0, 0.0, 40.0),
            chase_camera: None,
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        },
        ObserverView {
            client_num: 1,
            eye_origin: Vec3::new(100.0, 0.0, 40.0),
            chase_camera: None,
            velocity: Vec3::ZERO,
            team: EntityTeam::Axis,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        },
    ];
    let mut open_states = vec![ClientInterestState::new(); 2];
    engine.rebuild_grid(&open_entities);
    let open_res = engine.evaluate_batch(
        &counted_open,
        &open_entities,
        &open_observers,
        &mut open_states,
    );
    let open_traces = counted_open.take_trace_count();
    assert_eq!(open_res[0].visible_enemies, vec![1]);
    assert_eq!(open_res[1].visible_enemies, vec![0]);
    assert_eq!(
        // Four cardinal peek clamps per observer. A clear eye ray skips all target clamps.
        open_traces,
        4 * open_observers.len() + 1,
        "symmetric eye-to-eye cache should use exactly 1 ray for both observers"
    );
}

#[test]
fn temporal_los_cache_skips_redundant_traces_and_invalidates_on_move_teleport_and_expiry() {
    let wall_world = make_wall_world();
    let counted = InstrumentedWorld::new(&wall_world);

    let mut entities = vec![make_entity(
        10,
        Vec3::new(200.0, 0.0, 0.0),
        EntityTeam::Axis,
        true,
        32,
    )];
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let mut state = ClientInterestState::new();

    let (_, vis1) = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
    let traces_t1 = counted.take_trace_count();
    assert!(vis1.is_empty());
    assert!(traces_t1 > 0);
    assert_eq!(state.los_cache_len(), 1);

    let (_, vis2) = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
    let traces_t2 = counted.take_trace_count();
    assert!(vis2.is_empty());
    assert_eq!(
        traces_t2, 0,
        "stationary occluded pair must hit temporal LOS cache with 0 traces"
    );

    entities[0].state.pos.tr_base = Vec3::new(200.0, 24.0, 0.0);
    grid.rebuild(&entities);
    let (_, vis3) = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
    let traces_t3 = counted.take_trace_count();
    assert!(vis3.is_empty());
    assert!(
        traces_t3 > 0,
        "movement past threshold must invalidate temporal LOS cache"
    );

    entities[0].state.pos.tr_base = Vec3::new(-120.0, 40.0, 0.0);
    grid.rebuild(&entities);
    let (_, vis4) = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
    let _ = counted.take_trace_count();
    assert_eq!(
        vis4,
        vec![10],
        "teleport to open air must immediately invalidate cache and reveal enemy"
    );
    assert_eq!(state.los_cache_len(), 0);

    entities[0].state.pos.tr_base = Vec3::new(200.0, 0.0, 0.0);
    grid.rebuild(&entities);
    let _ = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
    assert!(counted.take_trace_count() > 0);

    for _ in 1..TEMPORAL_LOS_TTL_TICKS {
        let _ = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
        assert_eq!(counted.take_trace_count(), 0);
    }
    let _ = select_entities_for_observer(&counted, &grid, &entities, &observer, &mut state);
    assert!(
        counted.take_trace_count() > 0,
        "temporal LOS cache must expire and re-trace at TEMPORAL_LOS_TTL_TICKS"
    );
}

#[test]
fn persistent_worker_pool_reuses_threads_and_preserves_index_alignment_on_panic() {
    let pool = InterestWorkerPool::new(4);
    assert_eq!(pool.max_threads(), 4);
    assert_eq!(pool.background_worker_count(), 3);
    drop(pool);

    let wall_world = make_wall_world();
    let mut entities = Vec::with_capacity(17);
    for i in 0..16_i32 {
        let team = if i % 2 == 0 {
            EntityTeam::Allies
        } else {
            EntityTeam::Axis
        };
        let pos = Vec3::new(-180.0 - (i as f32) * 10.0, (i as f32 - 8.0) * 30.0, 0.0);
        entities.push(make_entity(i, pos, team, true, 32));
    }
    entities.push(make_entity(
        100,
        Vec3::new(200.0, 0.0, 0.0),
        EntityTeam::Allies,
        true,
        32,
    ));
    let observers: Vec<ObserverView> = entities[..16]
        .iter()
        .map(|e| ObserverView {
            client_num: e.state.number,
            eye_origin: e.world_origin() + Vec3::new(0.0, 0.0, 40.0),
            chase_camera: None,
            velocity: Vec3::ZERO,
            team: e.team,
            view_distance: 2048.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        })
        .collect();

    let panic_eye = observers[5].eye_origin;
    let panic_world = InstrumentedWorld::with_panic_at(&wall_world, panic_eye);

    let mut seq_engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
    seq_engine.rebuild_grid(&entities);
    let mut seq_states = vec![ClientInterestState::new(); observers.len()];
    let seq_results =
        seq_engine.evaluate_batch(&wall_world, &entities, &observers, &mut seq_states);

    let mut par_engine = InterestEngine::new(DEFAULT_CELL_SIZE, 4);
    par_engine.rebuild_grid(&entities);
    let mut par_states = vec![ClientInterestState::new(); observers.len()];
    let par_results =
        par_engine.evaluate_batch(&panic_world, &entities, &observers, &mut par_states);

    assert_eq!(par_results.len(), 16);
    assert!(par_results[5].updated_entities.is_empty());
    assert!(par_results[5].visible_enemies.is_empty());
    for idx in 0..16 {
        if idx == 5 {
            continue;
        }
        assert_eq!(
            par_results[idx].updated_entities, seq_results[idx].updated_entities,
            "observer index {idx} shifted or corrupted after worker panic"
        );
        assert_eq!(
            par_results[idx].visible_enemies, seq_results[idx].visible_enemies,
            "observer index {idx} visible_enemies mismatch after worker panic"
        );
    }

    let mut fresh_states = vec![ClientInterestState::new(); observers.len()];
    let next_tick =
        par_engine.evaluate_batch(&wall_world, &entities, &observers, &mut fresh_states);
    assert_eq!(next_tick.len(), 16);
    for idx in 0..16 {
        assert_eq!(
            next_tick[idx].updated_entities,
            seq_results[idx].updated_entities
        );
    }
}

#[test]
fn csr_spatial_grid_reuses_storage_and_provides_o1_exposed_occupant_lookup() {
    let wall_world = make_wall_world();

    let vehicle = make_entity(
        512,
        Vec3::new(-150.0, 50.0, 0.0),
        EntityTeam::Axis,
        false,
        32,
    )
    .with_vehicle(vec![42]);
    let gunner = make_entity(42, Vec3::new(200.0, 0.0, 0.0), EntityTeam::Axis, true, 32);

    let entities = vec![vehicle, gunner];
    let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
    grid.rebuild(&entities);
    assert_eq!(grid.entity_index(512), Some(0));
    assert_eq!(grid.entity_index(42), Some(1));
    assert_eq!(grid.entity_index(999), None);

    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut state = ClientInterestState::new();
    let (selected, visible_enemies) =
        select_entities_for_observer(&wall_world, &grid, &entities, &observer, &mut state);

    assert!(selected.iter().any(|e| e.number == 512));
    assert!(selected.iter().any(|e| e.number == 42));
    assert_eq!(visible_enemies, vec![42, 512]);

    grid.rebuild(&entities[..1]);
    assert_eq!(grid.entity_index(512), Some(0));
    assert_eq!(grid.entity_index(42), None);
}

#[test]
fn dynamic_mtu_budget_packs_with_real_msg_writer_delta_size_and_carries_forward() {
    let world = IbspCollisionWorld::empty();
    let profile = ProtocolProfile::EtLegacy;
    let baselines = BTreeMap::new();

    let mut live_writer = MsgWriter::new(FRAGMENT_SIZE);
    for _ in 0..100 {
        live_writer.write_byte(0xAA).expect("write header bytes");
    }
    let rem = remaining_mtu_budget(
        &live_writer,
        DEFAULT_MTU_PAYLOAD_LIMIT,
        DEFAULT_MTU_TRAILER_RESERVE,
    );
    assert_eq!(
        rem,
        DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - live_writer.len()
    );

    let ent_10 = make_entity(
        10,
        Vec3::new(100.0, 0.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    );
    let ent_20_old = make_entity(
        20,
        Vec3::new(200.0, 0.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    );
    let old_snap = Snapshot {
        server_time: 1000,
        message_num: 1,
        delta_num: -1,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0]),
        player_state: PlayerState::default(),
        entities: vec![ent_10.state, ent_20_old.state],
        server_command_num: 0,
        valid: true,
    };

    let mut ent_20_new = ent_20_old.clone();
    ent_20_new.state.pos.tr_base = Vec3::new(250.5, -120.25, 33.75);
    ent_20_new.state.origin = Vec3::new(250.5, -120.25, 33.75);
    ent_20_new.state.angles = Vec3::new(10.0, 90.0, 0.0);
    ent_20_new.state.weapon = 7;
    ent_20_new.state.frame = 12;
    ent_20_new.state.powerups = 4;

    let mut ent_30 = make_entity(30, Vec3::new(150.0, 0.0, 0.0), EntityTeam::Axis, true, 32);
    ent_30.state.e_type = 1;

    let entities = vec![ent_10.clone(), ent_20_new, ent_30.clone()];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };

    let budget = DynamicMtuBudget {
        old_snap: Some(&old_snap),
        baselines: &baselines,
        profile,
        remaining_bytes: 20,
        max_entities: 256,
    };
    let mut state = ClientInterestState::new();
    let assembled =
        select_entities_with_dynamic_mtu(&world, &grid, &entities, &observer, &mut state, &budget);

    assert!(assembled.wire_bytes_used <= 20);
    assert_eq!(
        assembled
            .entities
            .iter()
            .map(|e| e.number)
            .collect::<Vec<_>>(),
        vec![10, 20, 30]
    );
    assert_eq!(assembled.updated_count, 2);
    assert_eq!(assembled.carried_forward_count, 1);
    assert_eq!(assembled.entities[1], ent_20_old.state);
    assert_eq!(assembled.visible_enemies, vec![30]);
    assert_eq!(state.visible_enemies(), &[30]);

    let new_snap = Snapshot {
        server_time: 1050,
        message_num: 2,
        delta_num: 1,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0]),
        player_state: PlayerState::default(),
        entities: assembled.entities.clone(),
        server_command_num: 0,
        valid: true,
    };
    let mut snap_writer = MsgWriter::new(FRAGMENT_SIZE);
    write_snapshot(
        &mut snap_writer,
        &new_snap,
        Some(&old_snap),
        &baselines,
        profile,
    )
    .expect("write dynamic MTU snapshot");
    assert!(snap_writer.len() < FRAGMENT_SIZE);

    let mut reader = MsgReader::new(snap_writer.as_bytes());
    let _svc_op = reader.read_byte().expect("svc_snapshot");
    let _server_time = reader.read_long().expect("server_time");
    let _delta_byte = reader.read_byte().expect("delta_byte");
    let _snap_flags = reader.read_byte().expect("snap_flags");
    let area_len = usize::from(reader.read_byte().expect("area_len"));
    for _ in 0..area_len {
        let _ = reader.read_byte().expect("area_byte");
    }
    let _ps =
        etgold_net::read_delta_playerstate(&mut reader, Some(&old_snap.player_state), profile)
            .expect("read playerstate");
    let decoded_ents =
        parse_packet_entities(&mut reader, Some(&old_snap.entities), &baselines, profile)
            .expect("parse packet entities");
    assert_eq!(decoded_ents, assembled.entities);
}

#[test]
fn out_of_sight_sound_routing_preserves_visible_and_quantizes_occluded() {
    let world = make_wall_world();
    let visible_vehicle = make_entity(
        512,
        Vec3::new(-120.0, 33.5, 10.0),
        EntityTeam::Axis,
        false,
        32,
    )
    .with_vehicle(Vec::new());
    let hidden_vehicle = make_entity(
        513,
        Vec3::new(195.0, -70.0, 63.0),
        EntityTeam::Axis,
        false,
        32,
    )
    .with_vehicle(Vec::new());

    let entities = vec![visible_vehicle, hidden_vehicle];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut state = ClientInterestState::new();
    let result = evaluate_observer_interest(&world, &grid, &entities, &observer, &mut state);

    let vis_sound = result.route_sound_origin(512, Vec3::new(-120.0, 33.5, 10.0));
    assert!(vis_sound.in_line_of_sight);
    assert_eq!(vis_sound.origin, Vec3::new(-120.0, 33.5, 10.0));

    let hidden_sound = result.route_sound_origin(513, Vec3::new(195.0, -70.0, 63.0));
    assert!(!hidden_sound.in_line_of_sight);
    assert_eq!(hidden_sound.origin, Vec3::new(256.0, -128.0, 0.0));
}

#[test]
fn evaluate_batch_with_mtu_into_reuses_recycled_entity_vec_capacity() {
    let world = IbspCollisionWorld::empty();
    let baselines = BTreeMap::new();
    let entities = vec![
        make_entity(10, Vec3::new(100.0, 0.0, 0.0), EntityTeam::Allies, true, 32),
        make_entity(20, Vec3::new(150.0, 0.0, 0.0), EntityTeam::Axis, true, 32),
    ];
    let mut engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
    engine.rebuild_grid(&entities);

    let observers = vec![ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    }];
    let budgets = vec![DynamicMtuBudget {
        old_snap: None,
        baselines: &baselines,
        profile: ProtocolProfile::EtGoldNative,
        remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE,
        max_entities: 256,
    }];
    let mut states = vec![ClientInterestState::new()];

    let recycled = Vec::with_capacity(64);
    let original_ptr = recycled.as_ptr();
    let mut out = vec![AssembledSnapshotEntities {
        entities: recycled,
        ..AssembledSnapshotEntities::default()
    }];

    engine.evaluate_batch_with_mtu_into(
        &world,
        &entities,
        &observers,
        &budgets,
        &mut states,
        &mut out,
    );

    assert_eq!(out[0].entities.len(), 2);
    assert_eq!(out[0].entities.as_ptr(), original_ptr);
    assert!(out[0].entities.capacity() >= 64);
}

#[test]
fn carried_moving_player_state_extrapolates_once_and_then_stays_identical() {
    use super::mtu::{CARRY_EXTRAPOLATE_MS, extrapolated_carry_state};
    use etgold_net::TrajectoryType;

    let mut state = EntityState {
        number: 3,
        ..EntityState::default()
    };
    state.pos.tr_type = TrajectoryType::Interpolate;
    state.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
    state.pos.tr_base = Vec3::new(100.0, 0.0, 0.0);
    state.pos.tr_delta = Vec3::new(320.0, 0.0, 0.0);

    let carried = extrapolated_carry_state(&state, 1000).expect("moving player extrapolates");
    assert_eq!(carried.pos.tr_type, TrajectoryType::LinearStop);
    assert_eq!(carried.pos.tr_type_raw, TrajectoryType::LinearStop.as_i32());
    assert_eq!(carried.pos.tr_time, 1000);
    assert_eq!(carried.pos.tr_duration, CARRY_EXTRAPOLATE_MS);
    assert_eq!(carried.pos.tr_base, state.pos.tr_base);
    // Already converted: later carries stay byte-identical.
    assert!(extrapolated_carry_state(&carried, 1050).is_none());

    // `g_smoothClients` 50 ms window is extended but keeps the game's own `trTime`.
    let mut smooth = state;
    smooth.pos.tr_type = TrajectoryType::LinearStop;
    smooth.pos.tr_type_raw = TrajectoryType::LinearStop.as_i32();
    smooth.pos.tr_time = 950;
    smooth.pos.tr_duration = 50;
    let extended = extrapolated_carry_state(&smooth, 1000).expect("short window extends");
    assert_eq!(extended.pos.tr_time, 950);
    assert_eq!(extended.pos.tr_duration, CARRY_EXTRAPOLATE_MS);

    // Stationary players are carried unchanged.
    let mut idle = state;
    idle.pos.tr_delta = Vec3::ZERO;
    assert!(extrapolated_carry_state(&idle, 1000).is_none());
}

#[test]
fn pending_carry_reserves_space_before_fresh_updates() {
    let world = IbspCollisionWorld::empty();
    let baselines = BTreeMap::new();
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut entities = [
        make_entity(10, Vec3::X * 100.0, EntityTeam::Neutral, false, 32),
        make_entity(20, Vec3::X * 200.0, EntityTeam::Neutral, false, 32),
    ];
    let acked = Snapshot {
        entities: entities.iter().map(|e| e.state).collect(),
        valid: true,
        ..Default::default()
    };
    let mut budget = DynamicMtuBudget {
        old_snap: Some(&acked),
        baselines: &baselines,
        profile: ProtocolProfile::EtGoldNative,
        remaining_bytes: 1000,
        max_entities: 256,
    };
    let mut state = ClientInterestState::new();
    let mut grid = SpatialGrid::default();
    entities[0].state.pos.tr_base.x += 50.0;
    grid.rebuild(&entities);
    let first =
        select_entities_with_dynamic_mtu(&world, &grid, &entities, &observer, &mut state, &budget);
    let sent = entities[0].state;
    assert_eq!(first.entities[0], sent);
    assert!(first.wire_bytes_used > 0);

    // Keep the ACK fixed. The new state of #10 is too expensive to send, so we owe
    // the previous delta even though #20's small update would fit on its own.
    budget.remaining_bytes = first.wire_bytes_used;
    entities[0].state.origin = Vec3::new(145.5, 37.25, 16.125);
    entities[1].state.pos.tr_base.x = 150.0;
    entities[1].full_rate = true;
    grid.rebuild(&entities);
    let second =
        select_entities_with_dynamic_mtu(&world, &grid, &entities, &observer, &mut state, &budget);
    assert_eq!(second.entities[0], sent);
    assert!(
        second.wire_bytes_used <= budget.remaining_bytes,
        "{} bytes used with a {} byte budget",
        second.wire_bytes_used,
        budget.remaining_bytes
    );
    assert_eq!(second.entities[1], acked.entities[1]);

    // The reserved space becomes available as soon as the delta is acknowledged.
    let caught_up = Snapshot {
        entities: second.entities,
        ..acked.clone()
    };
    budget.old_snap = Some(&caught_up);
    let third =
        select_entities_with_dynamic_mtu(&world, &grid, &entities, &observer, &mut state, &budget);
    assert_eq!(third.entities[1], entities[1].state);
}

#[test]
fn dense_updates_with_a_three_tick_ack_delay_stay_unfragmented() {
    let world = IbspCollisionWorld::empty();
    let baselines = BTreeMap::new();
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let mut entities: Vec<_> = (1..=96)
        .map(|n| {
            let mut entity = make_entity(n, Vec3::X * 100.0, EntityTeam::Neutral, false, 32);
            entity.full_rate = true;
            entity
        })
        .collect();
    let acked = Snapshot {
        server_time: 1000,
        message_num: 1,
        entities: entities.iter().map(|e| e.state).collect(),
        valid: true,
        ..Default::default()
    };
    let budget = DynamicMtuBudget {
        old_snap: Some(&acked),
        baselines: &baselines,
        profile: ProtocolProfile::EtGoldNative,
        remaining_bytes: 1160,
        max_entities: 256,
    };
    let mut state = ClientInterestState::new();
    let mut grid = SpatialGrid::default();
    let mut first_group = Vec::new();
    for tick in 1..=3 {
        // At 20 Hz the client may still acknowledge the same base after 150 ms.
        // Introduce another 32 changes ahead of the previous group in priority order.
        let start = 96 - 32 * tick;
        for entity in &mut entities[start..start + 32] {
            entity.state.pos.tr_base = Vec3::new(175.125, 9.75, 38.25);
            entity.state.origin = entity.state.pos.tr_base;
            entity.state.angles.y = 95.75;
        }
        grid.rebuild(&entities);
        let frame = select_entities_with_dynamic_mtu(
            &world, &grid, &entities, &observer, &mut state, &budget,
        );
        assert!(frame.wire_bytes_used <= budget.remaining_bytes);
        assert_eq!(frame.entities.len(), entities.len());
        if tick == 1 {
            first_group.extend_from_slice(&frame.entities[64..]);
            assert_ne!(first_group, &acked.entities[64..]);
        } else {
            assert_eq!(first_group, &frame.entities[64..]);
        }
        let snap = Snapshot {
            message_num: 1 + tick as i32,
            server_time: 1000 + 50 * tick as i32,
            delta_num: acked.message_num,
            entities: frame.entities,
            valid: true,
            ..Default::default()
        };
        let mut writer = MsgWriter::new(FRAGMENT_SIZE);
        write_snapshot(&mut writer, &snap, Some(&acked), &baselines, budget.profile)
            .expect("one datagram");
        assert!(writer.len() < FRAGMENT_SIZE);
    }
}

#[test]
fn throttled_entity_carries_latest_sent_state_instead_of_older_acked_base() {
    let world = IbspCollisionWorld::empty();
    let baselines = BTreeMap::new();
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let acked = make_entity(
        10,
        Vec3::new(100.0, 0.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    );
    // The client's delta base still predates the last update it was sent (one round trip).
    let old_snap = Snapshot {
        server_time: 1000,
        message_num: 1,
        delta_num: -1,
        snap_flags: 0,
        area_mask: InlineAreaMask::from_slice(&[0]),
        player_state: PlayerState::default(),
        entities: vec![acked.state],
        server_command_num: 0,
        valid: true,
    };
    let roomy = DynamicMtuBudget {
        old_snap: Some(&old_snap),
        baselines: &baselines,
        profile: ProtocolProfile::EtGoldNative,
        remaining_bytes: 1000,
        max_entities: 256,
    };
    let mut state = ClientInterestState::new();

    let sent = make_entity(
        10,
        Vec3::new(150.0, 0.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    );
    let mut grid = SpatialGrid::default();
    grid.rebuild(std::slice::from_ref(&sent));
    let first = select_entities_with_dynamic_mtu(
        &world,
        &grid,
        std::slice::from_ref(&sent),
        &observer,
        &mut state,
        &roomy,
    );
    assert_eq!(first.entities, vec![sent.state]);

    // No room for a fresh update: the entity must keep the state it was last sent rather than
    // roll back to the acknowledged one.
    let moved = make_entity(
        10,
        Vec3::new(200.0, 0.0, 0.0),
        EntityTeam::Neutral,
        false,
        32,
    );
    grid.rebuild(std::slice::from_ref(&moved));
    let starved = DynamicMtuBudget {
        remaining_bytes: 0,
        ..roomy
    };
    let second = select_entities_with_dynamic_mtu(
        &world,
        &grid,
        std::slice::from_ref(&moved),
        &observer,
        &mut state,
        &starved,
    );
    assert_eq!(second.entities, vec![sent.state]);
    assert_eq!(second.updated_count, 1);

    // Once acknowledged, the same state is a plain 0-bit carry again.
    let acked_snap = Snapshot {
        server_time: 1050,
        message_num: 2,
        entities: vec![sent.state],
        ..old_snap.clone()
    };
    let caught_up = DynamicMtuBudget {
        old_snap: Some(&acked_snap),
        ..starved
    };
    let third = select_entities_with_dynamic_mtu(
        &world,
        &grid,
        std::slice::from_ref(&moved),
        &observer,
        &mut state,
        &caught_up,
    );
    assert_eq!(third.entities, vec![sent.state]);
    assert_eq!(third.updated_count, 0);
    assert_eq!(third.carried_forward_count, 1);
}

#[test]
fn far_noise_cues_reach_native_clients_past_view_distance_only() {
    use etgold_net::far_noise::{FarNoise, FarNoiseKind};

    let world = IbspCollisionWorld::empty();
    let baselines = BTreeMap::new();
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::ZERO,
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let cue = |number: i32, source: i32| {
        let state = FarNoise {
            kind: FarNoiseKind::Gunfire,
            origin: Vec3::new(9000.0, 0.0, 0.0),
            intensity: 3,
            source: Some(source),
            weapon: 3,
            vehicle_def_wire_id: 0,
        }
        .to_entity_state(number);
        TrackedEntity::new(state, EntityTeam::Axis, false, Vec3::ZERO, Vec3::ZERO).with_broadcast()
    };
    // A distant enemy's burst, and a burst the observer fired itself.
    let entities = vec![cue(700, 5), cue(701, 0)];
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);

    let select = |profile: ProtocolProfile| {
        let budget = DynamicMtuBudget {
            old_snap: None,
            baselines: &baselines,
            profile,
            remaining_bytes: 1000,
            max_entities: 256,
        };
        let mut state = ClientInterestState::new();
        select_entities_with_dynamic_mtu(&world, &grid, &entities, &observer, &mut state, &budget)
            .entities
            .iter()
            .map(|e| e.number)
            .collect::<Vec<_>>()
    };
    assert_eq!(select(ProtocolProfile::EtGoldNative), vec![700]);
    assert!(select(ProtocolProfile::EtLegacy).is_empty());
    assert!(select(ProtocolProfile::Et260b).is_empty());
}

#[test]
fn chase_camera_sees_enemy_over_wall_without_leaking_back_via_symmetric_cache() {
    // Mid-height wall (`z = -512..=110`) hides an on-foot enemy from a low seat eye (`z = 80`),
    // while an elevated third-person tank chase camera (`z = 190`) looks straight over the wall.
    let low_wall_world = make_box_brushes_world(&[(
        Vec3::new(-16.0, -512.0, -512.0),
        Vec3::new(16.0, 512.0, 110.0),
        0,
        CONTENTS_SOLID,
    )]);
    let tall_wall_world = make_box_brushes_world(&[(
        Vec3::new(-16.0, -512.0, -512.0),
        Vec3::new(16.0, 512.0, 420.0),
        0,
        CONTENTS_SOLID,
    )]);

    let tank_driver = make_entity(
        0,
        Vec3::new(-200.0, 0.0, 32.0),
        EntityTeam::Allies,
        true,
        32,
    );
    let foot_enemy = make_entity(1, Vec3::new(200.0, 0.0, 32.0), EntityTeam::Axis, true, 32);
    let entities = vec![tank_driver, foot_enemy.clone()];

    let chase_cam = ObserverChaseCamera {
        eye_origin: Vec3::new(-460.0, 0.0, 190.0),
        pivot_origin: Some(Vec3::new(-200.0, 0.0, 142.0)),
    };
    let tank_1p_only = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(-200.0, 0.0, 80.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Allies,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let tank_with_chase = ObserverView {
        chase_camera: Some(chase_cam),
        ..tank_1p_only
    };
    let foot_observer = ObserverView {
        client_num: 1,
        eye_origin: Vec3::new(200.0, 0.0, 70.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Axis,
        view_distance: 2048.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };

    assert!(
        !is_enemy_visible(&low_wall_world, &tank_1p_only, &foot_enemy),
        "low seat eye alone is blocked by the 110u wall"
    );
    assert!(
        is_enemy_visible(&low_wall_world, &tank_with_chase, &foot_enemy),
        "third-person chase camera must see enemy over the 110u wall"
    );
    assert!(
        !is_enemy_visible(&tall_wall_world, &tank_with_chase, &foot_enemy),
        "tall wall blocking both seat eye and chase camera must still occlude enemy"
    );

    let mut engine = InterestEngine::new(DEFAULT_CELL_SIZE, 1);
    engine.rebuild_grid(&entities);
    let observers = vec![tank_with_chase, foot_observer];
    let mut states = vec![ClientInterestState::new(); 2];
    let results = engine.evaluate_batch(&low_wall_world, &entities, &observers, &mut states);
    assert_eq!(
        results[0].visible_enemies,
        vec![1],
        "tank driver sees enemy over wall via chase camera"
    );
    assert!(
        results[1].visible_enemies.is_empty(),
        "on-foot enemy must NOT gain reverse sightline to tank occupant via symmetric ray cache"
    );

    // Orbiting the chase camera around a tall corner wall invalidates the temporal occluded cache
    // immediately even when the primary seat eye has not moved.
    let corner_wall = make_box_brushes_world(&[(
        Vec3::new(-16.0, -512.0, -512.0),
        Vec3::new(16.0, 120.0, 420.0),
        0,
        CONTENTS_SOLID,
    )]);
    let mut corner_state = ClientInterestState::new();
    let mut grid = SpatialGrid::default();
    grid.rebuild(&entities);
    let occluded_obs = ObserverView {
        chase_camera: Some(ObserverChaseCamera {
            eye_origin: Vec3::new(-460.0, -60.0, 160.0),
            pivot_origin: Some(Vec3::new(-200.0, 0.0, 142.0)),
        }),
        ..tank_1p_only
    };
    let (_, vis_before) = select_entities_for_observer(
        &corner_wall,
        &grid,
        &entities,
        &occluded_obs,
        &mut corner_state,
    );
    assert!(vis_before.is_empty());
    assert_eq!(corner_state.los_cache_len(), 1);

    let orbited_obs = ObserverView {
        chase_camera: Some(ObserverChaseCamera {
            eye_origin: Vec3::new(-200.0, 260.0, 160.0),
            pivot_origin: Some(Vec3::new(-200.0, 0.0, 142.0)),
        }),
        ..tank_1p_only
    };
    let (_, vis_after) = select_entities_for_observer(
        &corner_wall,
        &grid,
        &entities,
        &orbited_obs,
        &mut corner_state,
    );
    assert_eq!(
        vis_after,
        vec![1],
        "orbiting chase camera around corner must immediately invalidate temporal occluded cache"
    );
}

fn ping_pong_y(tick: i32, half_period: i32, step_u: f32) -> (f32, f32) {
    let period = half_period * 2;
    let phase = tick.rem_euclid(period);
    if phase < half_period {
        (phase as f32 * step_u, step_u / 0.05)
    } else {
        ((period - phase) as f32 * step_u, -step_u / 0.05)
    }
}

fn make_moving_tracked(
    number: i32,
    pos: Vec3,
    vel: Vec3,
    team: EntityTeam,
    is_vehicle: bool,
    e_flags: i32,
) -> TrackedEntity {
    let mut state = EntityState {
        number,
        e_type: if is_vehicle { ET_VEHICLE } else { 1 },
        e_flags,
        ..EntityState::default()
    };
    state.pos.tr_type = TrajectoryType::Interpolate;
    state.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
    state.pos.tr_base = pos;
    state.pos.tr_delta = vel;
    let tracked = TrackedEntity::new(state, team, !is_vehicle, PLAYER_MINS, PLAYER_MAXS);
    if is_vehicle {
        tracked.with_vehicle(Vec::new())
    } else {
        tracked
    }
}

#[test]
fn sparse_interp_delay_tracks_distant_throttled_entities_and_keeps_close_at_zero() {
    let world = IbspCollisionWorld::empty();
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(0.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Axis,
        view_distance: 6000.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let baselines = BTreeMap::new();
    let mut grid = SpatialGrid::default();
    let mut state = ClientInterestState::new();
    let mut prev_snap: Option<Snapshot> = None;

    for tick in 1..=80_i32 {
        let (close_y, close_vy) = ping_pong_y(tick, 15, 16.0);
        let (far_y, far_vy) = ping_pong_y(tick, 40, 16.0);
        let (veh_y, veh_vy) = ping_pong_y(tick, 40, 12.0);
        let entities = vec![
            make_moving_tracked(
                10,
                Vec3::new(400.0, close_y, 0.0),
                Vec3::new(0.0, close_vy, 0.0),
                EntityTeam::Allies,
                false,
                0,
            ),
            make_moving_tracked(
                11,
                Vec3::new(3200.0, far_y, 0.0),
                Vec3::new(0.0, far_vy, 0.0),
                EntityTeam::Allies,
                false,
                0,
            ),
            make_moving_tracked(
                512,
                Vec3::new(3400.0, veh_y, 0.0),
                Vec3::new(0.0, veh_vy, 0.0),
                EntityTeam::Allies,
                true,
                0,
            ),
        ];
        grid.rebuild(&entities);
        let budget = DynamicMtuBudget {
            old_snap: prev_snap.as_ref(),
            baselines: &baselines,
            profile: ProtocolProfile::EtGoldNative,
            remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
            max_entities: usize::MAX,
        };
        let assembled = select_entities_with_dynamic_mtu(
            &world, &grid, &entities, &observer, &mut state, &budget,
        );
        prev_snap = Some(Snapshot {
            server_time: tick * 50,
            message_num: tick,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities,
            server_command_num: 0,
            valid: true,
        });
    }

    assert_eq!(
        state.sparse_interp_delay_ms(10),
        0,
        "unthrottled close player must keep zero extra delay"
    );
    let far_player_delay = state.sparse_interp_delay_ms(11);
    let far_vehicle_delay = state.sparse_interp_delay_ms(512);
    assert!(
        (95..=105).contains(&far_player_delay),
        "distant 3-tick throttled player delay should converge near 100 ms, got {far_player_delay}"
    );
    assert!(
        (95..=105).contains(&far_vehicle_delay),
        "distant throttled vehicle delay should converge near 100 ms, got {far_vehicle_delay}"
    );

    let mut collected = Vec::new();
    state.collect_sparse_interp_delays(&mut collected);
    assert_eq!(
        collected,
        vec![(11, far_player_delay), (512, far_vehicle_delay)]
    );

    // Flipping `EF_TELEPORT_BIT` resets the client track and therefore its server-tracked delay.
    let tp_bit = EntityFlags::TELEPORT_BIT.bits() as i32;
    let mut reset_observed = false;
    for tick in 81..=84_i32 {
        let (far_y, far_vy) = ping_pong_y(tick, 40, 16.0);
        let entities = vec![
            make_moving_tracked(
                11,
                Vec3::new(3200.0, far_y, 0.0),
                Vec3::new(0.0, far_vy, 0.0),
                EntityTeam::Allies,
                false,
                tp_bit,
            ),
            // Move vehicle outside `view_distance` so it is pruned from the snapshot.
            make_moving_tracked(
                512,
                Vec3::new(9000.0, 0.0, 0.0),
                Vec3::ZERO,
                EntityTeam::Allies,
                true,
                0,
            ),
        ];
        grid.rebuild(&entities);
        let budget = DynamicMtuBudget {
            old_snap: prev_snap.as_ref(),
            baselines: &baselines,
            profile: ProtocolProfile::EtGoldNative,
            remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
            max_entities: usize::MAX,
        };
        let assembled = select_entities_with_dynamic_mtu(
            &world, &grid, &entities, &observer, &mut state, &budget,
        );
        prev_snap = Some(Snapshot {
            server_time: tick * 50,
            message_num: tick,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities,
            server_command_num: 0,
            valid: true,
        });
        if state.sparse_interp_delay_ms(11) == 0 {
            reset_observed = true;
            break;
        }
    }
    assert!(
        reset_observed,
        "EF_TELEPORT_BIT flip must reset sparse delay to 0"
    );
    assert_eq!(
        state.sparse_interp_delay_ms(512),
        0,
        "entity dropped from snapshot must clear its sparse delay"
    );
}

#[test]
fn sparse_interp_delay_is_zero_for_classic_profiles_and_clamped_at_150ms() {
    let world = IbspCollisionWorld::empty();
    let observer = ObserverView {
        client_num: 0,
        eye_origin: Vec3::new(0.0, 0.0, 40.0),
        chase_camera: None,
        velocity: Vec3::ZERO,
        team: EntityTeam::Axis,
        view_distance: 6000.0,
        byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
    };
    let baselines = BTreeMap::new();
    let mut grid = SpatialGrid::default();

    // Classic profiles (`Et260b` / `EtLegacy`) never run `RemoteMotionTracks` and must keep 0 ms.
    for profile in [ProtocolProfile::Et260b, ProtocolProfile::EtLegacy] {
        let mut state = ClientInterestState::new();
        let mut prev_snap: Option<Snapshot> = None;
        for tick in 1..=80_i32 {
            let (far_y, far_vy) = ping_pong_y(tick, 40, 16.0);
            let entities = vec![make_moving_tracked(
                11,
                Vec3::new(3200.0, far_y, 0.0),
                Vec3::new(0.0, far_vy, 0.0),
                EntityTeam::Allies,
                false,
                0,
            )];
            grid.rebuild(&entities);
            let budget = DynamicMtuBudget {
                old_snap: prev_snap.as_ref(),
                baselines: &baselines,
                profile,
                remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT - DEFAULT_MTU_TRAILER_RESERVE - 128,
                max_entities: 256,
            };
            let assembled = select_entities_with_dynamic_mtu(
                &world, &grid, &entities, &observer, &mut state, &budget,
            );
            prev_snap = Some(Snapshot {
                server_time: tick * 50,
                message_num: tick,
                delta_num: -1,
                snap_flags: 0,
                area_mask: InlineAreaMask::from_slice(&[0]),
                player_state: PlayerState::default(),
                entities: assembled.entities,
                server_command_num: 0,
                valid: true,
            });
        }
        assert_eq!(
            state.sparse_interp_delay_ms(11),
            0,
            "Classic profile {profile:?} must keep zero sparse delay"
        );
        let mut collected = Vec::new();
        state.collect_sparse_interp_delays(&mut collected);
        assert!(collected.is_empty());
    }

    // Tight MTU budget starving 8 distant players past 4-tick gaps must remain capped at 150 ms.
    let mut state = ClientInterestState::new();
    let mut prev_snap: Option<Snapshot> = None;
    let mut max_seen_delay = 0;
    for tick in 1..=120_i32 {
        let (far_y, far_vy) = ping_pong_y(tick, 40, 16.0);
        let entities: Vec<TrackedEntity> = (11..=22_i32)
            .map(|num| {
                make_moving_tracked(
                    num,
                    Vec3::new(3200.0 + (num as f32) * 10.0, far_y, 0.0),
                    Vec3::new(0.0, far_vy, 0.0),
                    EntityTeam::Allies,
                    false,
                    0,
                )
            })
            .collect();
        grid.rebuild(&entities);
        let budget = DynamicMtuBudget {
            old_snap: prev_snap.as_ref(),
            baselines: &baselines,
            profile: ProtocolProfile::EtGoldNative,
            remaining_bytes: 20,
            max_entities: usize::MAX,
        };
        let assembled = select_entities_with_dynamic_mtu(
            &world, &grid, &entities, &observer, &mut state, &budget,
        );
        prev_snap = Some(Snapshot {
            server_time: tick * 50,
            message_num: tick,
            delta_num: -1,
            snap_flags: 0,
            area_mask: InlineAreaMask::from_slice(&[0]),
            player_state: PlayerState::default(),
            entities: assembled.entities,
            server_command_num: 0,
            valid: true,
        });
        for num in 11..=22_i32 {
            let delay = state.sparse_interp_delay_ms(num);
            assert!(
                (0..=ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS).contains(&delay),
                "sparse delay {delay} exceeded [0, 150] cap for entity {num}"
            );
            max_seen_delay = max_seen_delay.max(delay);
        }
    }
    assert!(
        max_seen_delay > 100 && max_seen_delay <= ClientInterestState::MAX_SPARSE_INTERP_DELAY_MS,
        "MTU-deferred distant entities should exceed 100 ms and clamp at 150 ms, got \
         {max_seen_delay}"
    );
}
