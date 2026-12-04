use bevy_egui::egui;
use etgold_cgame::{
    Team as CgTeam, TerritoryLinkView, TerritoryMapOverlay, TerritoryPreset, TerritoryRegionView,
};
use glam::Vec2;

use super::super::MapCoords;
use super::super::projection::MapProjection;
use super::icons::{PULSE_RING_MAX, objective_pulse_ring};
use super::territory::{
    MAX_TERRITORY_INDEX_SLOTS, TERRITORY_FORWARD_SPAWN_ID_BASE, TERRITORY_RALLY_SPAWN_ID_BASE,
    TerritoryMapHitKind, TerritoryOverlayPaintStats, format_territory_target_tooltip,
    hit_territory_target, paint_territory_overlay, territory_target_deployable,
};
use super::textures::{
    CIRCLE_SEGMENTS, MapPaintScratch, MapShape, MapTextures, disc_fits_unscissored,
    fits_unscissored, paint_map_background, vec,
};

/// Compass map radius in pixels (~99 px minimap).
const COMPASS_R: f32 = 49.5;
/// Anti-aliasing slack for the containment checks.
const TOL: f32 = 1.0;

#[test]
fn map_shape_fit_helpers() {
    let center = egui::pos2(100.0, 100.0);
    let radius = 50.0;
    let circle = MapShape::Circle { center, radius };
    assert!(circle.contains_disc(center, 50.0));
    assert!(!circle.contains_disc(center + egui::vec2(45.0, 0.0), 6.0));
    assert!(circle.contains_disc(center + egui::vec2(40.0, 0.0), 9.0));
    let small = egui::vec2(20.0, 20.0);
    let inner_box = egui::Rect::from_center_size(center, small);
    let rim_box = egui::Rect::from_center_size(center + egui::vec2(30.0, 30.0), small);
    assert!(circle.contains_rect(inner_box));
    assert!(!circle.contains_rect(rim_box));
    let expected = egui::Rect::from_center_size(center, egui::Vec2::splat(100.0));
    assert_eq!(circle.bounds(), expected);

    let square = MapShape::Rect(expected);
    assert!(square.contains_disc(center + egui::vec2(40.0, 40.0), 10.0));
    assert!(!square.contains_disc(center + egui::vec2(45.0, 0.0), 6.0));
    assert!(square.contains_rect(rim_box));
    assert_eq!(square.bounds(), expected);

    // Round views cannot be scissored, so the whole box must fit; rect views are scissored.
    assert!(!fits_unscissored(circle, rim_box));
    assert!(fits_unscissored(
        square,
        rim_box.translate(egui::vec2(500.0, 0.0))
    ));
    assert!(!disc_fits_unscissored(
        circle,
        center + egui::vec2(48.0, 0.0),
        3.0
    ));

    // Degenerate shapes produce no clip region, so nothing is painted.
    let dot = MapShape::Circle {
        center,
        radius: 0.0,
    };
    assert!(dot.convex_clip().is_none());
    assert!(circle.convex_clip().is_some());
    assert!(square.convex_clip().is_some());
}

#[test]
fn pulse_ring_never_exceeds_its_max() {
    for i in 0..2000 {
        let t = f64::from(i) * 0.005;
        for urgent in [false, true] {
            let (r, _) = objective_pulse_ring(t, urgent);
            assert!(r <= PULSE_RING_MAX + 1e-5, "t {t} r {r}");
        }
    }
}

fn region(index: usize, center: Vec2, half: f32) -> TerritoryRegionView {
    TerritoryRegionView {
        index,
        id: format!("r{index}"),
        name: format!("Region {index}"),
        owner: [CgTeam::Axis, CgTeam::Allies, CgTeam::Free][index % 3],
        capturing_team: CgTeam::Axis,
        progress_pct: 40,
        is_hq_team: index.is_multiple_of(7).then_some(CgTeam::Axis),
        cut_off: index % 4 == 1,
        contested: index % 3 == 2,
        has_forward_spawn: index.is_multiple_of(2),
        has_rally_point: index % 2 == 1,
        attackable_by_axis: true,
        attackable_by_allies: true,
        center: center.extend(0.0),
        half_extents_xy: [half, half],
        points_axis: 1,
        points_allies: 1,
        points_total: 3,
        inactive: false,
    }
}

fn link(from: usize, to: usize) -> TerritoryLinkView {
    TerritoryLinkView { from, to }
}

/// Iron-Valley-scale lattice: 5x5 regions 4000 units apart and 3000-11800 units across, on
/// a map three times the size of a stock one.
fn iron_valley_overlay() -> TerritoryMapOverlay {
    let mut regions = Vec::new();
    let mut links = Vec::new();
    for i in 0..25 {
        let grid = Vec2::new((i % 5) as f32 - 2.0, (i / 5) as f32 - 2.0);
        let half = 1500.0 + 1100.0 * (i % 5) as f32;
        regions.push(region(i, grid * 4000.0, half));
        if i % 5 != 4 {
            links.push(link(i, i + 1));
        }
        if i < 20 {
            links.push(link(i, i + 5));
        }
    }
    TerritoryMapOverlay {
        mode: TerritoryPreset::Frontline,
        regions,
        links,
        active_front_index: Some(12),
        ..Default::default()
    }
}

fn compass_shapes() -> [MapShape; 2] {
    let center = egui::pos2(120.0, 120.0);
    let radius = COMPASS_R;
    let rect = egui::Rect::from_center_size(center, egui::Vec2::splat(radius * 2.0));
    [MapShape::Circle { center, radius }, MapShape::Rect(rect)]
}

/// `CG_DrawAutoMap` projection at the default `cg_automapZoom` (regions ~90-350 px wide).
fn compass_projection(shape: MapShape, player: Vec2, yaw: f32) -> MapProjection {
    let (mins, maxs) = (Some("-12288 12288"), Some("12288 -12288"));
    let coords = MapCoords::from_worldspawn(mins, maxs).unwrap();
    let center = vec(shape.center());
    let size = Vec2::splat(COMPASS_R * 2.0);
    MapProjection::automap(&coords, center, size, player, 5.159, yaw, false)
}

/// Paints the overlay on an unclipped layer painter, exactly like the compass does.
fn paint_on_layer(
    ctx: &egui::Context,
    shape: MapShape,
    proj: &MapProjection,
    overlay: &TerritoryMapOverlay,
    now_secs: f64,
) -> (Vec<egui::epaint::ClippedShape>, TerritoryOverlayPaintStats) {
    let mut stats = TerritoryOverlayPaintStats::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let painter = ui.ctx().layer_painter(egui::LayerId::background());
        stats = paint_territory_overlay(&painter, shape, proj, overlay, now_secs, true);
    });
    output.textures_delta.clear();
    (output.shapes, stats)
}

fn point_inside(shape: MapShape, p: egui::Pos2) -> bool {
    match shape {
        MapShape::Circle { center, radius } => p.distance(center) <= radius + TOL,
        MapShape::Rect(r) => r.expand(TOL).contains(p),
    }
}

/// Geometry (fills, outlines, links) must be inside the shape itself; decorations (discs,
/// boxes, text) only on round views, since rect views are scissored.
fn assert_shape_inside(shape: MapShape, s: &egui::Shape) {
    let round = matches!(shape, MapShape::Circle { .. });
    let corners = |r: egui::Rect| [r.min, r.max, r.left_bottom(), r.right_top()];
    match s {
        egui::Shape::Vec(v) => {
            for s in v {
                assert_shape_inside(shape, s);
            }
        }
        egui::Shape::Path(path) => {
            for &p in &path.points {
                assert!(point_inside(shape, p), "path {p:?} escapes");
            }
        }
        egui::Shape::LineSegment { points, .. } => {
            for &p in points {
                assert!(point_inside(shape, p), "line {p:?} escapes");
            }
        }
        egui::Shape::Circle(c) if round => {
            let reach = c.radius + c.stroke.width * 0.5 - TOL;
            assert!(shape.contains_disc(c.center, reach), "disc {c:?}");
        }
        egui::Shape::Rect(r) if round => {
            for p in corners(r.rect) {
                assert!(point_inside(shape, p), "box {r:?}");
            }
        }
        egui::Shape::Text(t) if round => {
            let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
            for p in corners(rect) {
                assert!(point_inside(shape, p), "text {rect:?}");
            }
        }
        _ => {}
    }
}

#[test]
fn territory_overlay_never_leaves_the_compass() {
    let overlay = iron_valley_overlay();
    let ctx = egui::Context::default();
    let players = [
        Vec2::ZERO,
        Vec2::new(1700.0, -900.0),
        Vec2::new(-2300.0, 2100.0),
    ];
    let mut fills = 0usize;
    for shape in compass_shapes() {
        let bounds = shape.bounds().expand(0.01);
        let mut painted = 0usize;
        for yaw in [0.0_f32, 33.0, 90.0, 200.0, 315.0] {
            for player in players {
                let proj = compass_projection(shape, player, yaw);
                for t in [0.3, 1.1] {
                    let (shapes, stats) = paint_on_layer(&ctx, shape, &proj, &overlay, t);
                    painted += stats.regions_painted;
                    for clipped in &shapes {
                        let scissor = clipped.clip_rect;
                        assert!(bounds.contains_rect(scissor), "scissor {scissor:?}");
                        assert_shape_inside(shape, &clipped.shape);
                        if let egui::Shape::Path(path) = &clipped.shape
                            && path.fill != egui::Color32::TRANSPARENT
                        {
                            fills += 1;
                        }
                    }
                }
            }
        }
        assert!(painted > 0, "no region markers painted on {shape:?}");
    }
    assert!(fills > 0, "no region footprints painted");
}

#[test]
fn territory_overlay_scratch_reuses_buffers_and_handles_sparse_indices() {
    let mut overlay = iron_valley_overlay();
    // Add a region above `MAX_TERRITORY_INDEX_SLOTS` and link to it to verify the safe
    // fallback path never panics or OOMs on untrusted / sparse indices.
    overlay
        .regions
        .push(region(500, Vec2::new(0.0, 0.0), 1500.0));
    overlay.links.push(link(12, 500));

    let ctx = egui::Context::default();
    let shape = compass_shapes()[0];
    let proj = compass_projection(shape, Vec2::ZERO, 0.0);
    let mut scratch = MapPaintScratch::default();

    for frame in 0..2 {
        let mut stats = TerritoryOverlayPaintStats::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::background());
            stats = scratch.paint_territory_overlay(
                &painter,
                shape,
                &proj,
                overlay.as_overlay_ref(),
                0.5 + f64::from(frame) * 0.1,
                true,
            );
        });
        output.textures_delta.clear();
        assert!(stats.regions_painted > 0);
        assert!(stats.links_painted > 0);
    }
    assert!(scratch.territory_region_slots.len() <= MAX_TERRITORY_INDEX_SLOTS);
    assert!(scratch.territory_clipped.capacity() >= 3);
}

#[test]
fn compass_circle_outline_and_mesh_cache_reuse_across_frames() {
    let ctx = egui::Context::default();
    let shape = compass_shapes()[0];
    let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
    let proj0 = compass_projection(shape, Vec2::ZERO, 0.0);
    let proj1 = compass_projection(shape, Vec2::ZERO, 45.0);
    let textures = MapTextures {
        levelshot: Some(egui::TextureId::Managed(7)),
        ..Default::default()
    };
    let mut scratch = MapPaintScratch::default();

    let paint = |scratch: &mut MapPaintScratch, proj: &MapProjection, s: MapShape| {
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.ctx().layer_painter(egui::LayerId::background());
            paint_map_background(&painter, s, proj, Some(&coords), &textures, 1.0, scratch);
        });
        output.textures_delta.clear();
        output.shapes.len()
    };

    // Frame 1 builds the 64-vertex circle outline and levelshot mesh once.
    assert_eq!(paint(&mut scratch, &proj0, shape), 2);
    assert_eq!(scratch.bg_outline_rebuilds, 1);
    assert_eq!(scratch.bg_tex_mesh_rebuilds, 1);
    assert_eq!(scratch.bg_outline.len(), CIRCLE_SEGMENTS);

    // Frame 2 with identical pose reuses both cached meshes without rebuilding.
    assert_eq!(paint(&mut scratch, &proj0, shape), 2);
    assert_eq!(scratch.bg_outline_rebuilds, 1);
    assert_eq!(scratch.bg_tex_mesh_rebuilds, 1);

    // Frame 3 rotating the compass keeps the 64-vertex circle outline cached and only updates
    // the textured mesh in place.
    assert_eq!(paint(&mut scratch, &proj1, shape), 2);
    assert_eq!(scratch.bg_outline_rebuilds, 1);
    assert_eq!(scratch.bg_tex_mesh_rebuilds, 2);

    // Frame 4 changing radius invalidates both outline and mesh caches.
    let bigger = MapShape::Circle {
        center: shape.center(),
        radius: COMPASS_R + 10.0,
    };
    assert_eq!(paint(&mut scratch, &proj1, bigger), 2);
    assert_eq!(scratch.bg_outline_rebuilds, 2);
    assert_eq!(scratch.bg_tex_mesh_rebuilds, 3);
}

#[test]
fn inactive_regions_paint_muted_without_links_or_hit_targets() {
    let mut live = region(1, Vec2::new(-1000.0, 0.0), 500.0);
    live.owner = CgTeam::Axis;
    live.cut_off = false;
    let mut radar = region(3, Vec2::new(1000.0, 0.0), 500.0);
    radar.inactive = true;
    let overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: vec![live, radar],
        links: vec![link(1, 3)],
        ..Default::default()
    };

    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(352.0, 352.0));
    let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
    let proj = MapProjection::full_map(&coords, Vec2::ZERO, Vec2::splat(352.0));
    let mut scratch = MapPaintScratch::default();
    let mut stats = TerritoryOverlayPaintStats::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let painter = ui.ctx().layer_painter(egui::LayerId::background());
        stats = scratch.paint_territory_overlay(
            &painter,
            MapShape::Rect(rect),
            &proj,
            overlay.as_overlay_ref(),
            0.5,
            true,
        );
    });
    output.textures_delta.clear();

    assert_eq!(stats.regions_painted, 2);
    assert_eq!(stats.inactive_regions, 1);
    assert_eq!(stats.links_painted, 0);
    assert!(
        scratch
            .territory_targets
            .iter()
            .all(|t| t.region_index != 3)
    );
}

#[test]
fn limbo_territory_node_and_pip_hit_testing_rejects_cutoff_and_formats_tooltip() {
    use etgold_cgame::CapturePointView;
    use glam::Vec3;

    let overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: vec![
            TerritoryRegionView {
                index: 0,
                id: "millford".to_owned(),
                name: "Millford Crossing".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                progress_pct: 100,
                is_hq_team: None,
                cut_off: false,
                contested: false,
                has_forward_spawn: true,
                has_rally_point: true,
                attackable_by_axis: false,
                attackable_by_allies: true,
                center: Vec3::new(-1000.0, 0.0, 0.0),
                half_extents_xy: [500.0, 500.0],
                points_axis: 1,
                points_allies: 1,
                points_total: 2,
                inactive: false,
            },
            TerritoryRegionView {
                index: 1,
                id: "outpost".to_owned(),
                name: "Isolated Outpost".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                progress_pct: 100,
                is_hq_team: None,
                cut_off: true,
                contested: false,
                has_forward_spawn: true,
                has_rally_point: false,
                attackable_by_axis: false,
                attackable_by_allies: true,
                center: Vec3::new(1000.0, 0.0, 0.0),
                half_extents_xy: [500.0, 500.0],
                points_axis: 1,
                points_allies: 0,
                points_total: 1,
                inactive: false,
            },
        ],
        capture_points: vec![
            CapturePointView {
                region_index: 0,
                point_index: 0,
                name: "A".to_owned(),
                owner: CgTeam::Axis,
                capturing_team: CgTeam::Axis,
                base_progress_pct: 100.0,
                rate_pct_per_sec: 0.0,
                stamp_ms: 0,
                origin: Vec3::new(-1100.0, 0.0, 0.0),
                radius: 256.0,
            },
            CapturePointView {
                region_index: 0,
                point_index: 1,
                name: "B".to_owned(),
                owner: CgTeam::Allies,
                capturing_team: CgTeam::Allies,
                base_progress_pct: 100.0,
                rate_pct_per_sec: 0.0,
                stamp_ms: 0,
                origin: Vec3::new(-900.0, 0.0, 0.0),
                radius: 256.0,
            },
        ],
        ..Default::default()
    };

    let ctx = egui::Context::default();
    let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(352.0, 352.0));
    let coords = MapCoords::from_worldspawn(Some("-4096 4096"), Some("4096 -4096")).unwrap();
    let proj = MapProjection::full_map(&coords, Vec2::ZERO, Vec2::splat(352.0));
    let mut scratch = MapPaintScratch::default();
    let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let painter = ui.ctx().layer_painter(egui::LayerId::background());
        let _ = scratch.paint_territory_overlay(
            &painter,
            MapShape::Rect(rect),
            &proj,
            overlay.as_overlay_ref(),
            0.5,
            true,
        );
    });
    output.textures_delta.clear();

    // Expect 2 sectors + 2 forward spawns + 1 rally point = 5 interactive targets.
    assert_eq!(scratch.territory_targets.len(), 5);

    let fwd = scratch
        .territory_targets
        .iter()
        .copied()
        .find(|t| t.region_index == 0 && t.kind == TerritoryMapHitKind::ForwardSpawn)
        .expect("millford fwd pip");
    let rally = scratch
        .territory_targets
        .iter()
        .copied()
        .find(|t| t.region_index == 0 && t.kind == TerritoryMapHitKind::RallyPoint)
        .expect("millford rally pip");
    let cut_sector = scratch
        .territory_targets
        .iter()
        .copied()
        .find(|t| t.region_index == 1 && t.kind == TerritoryMapHitKind::Sector)
        .expect("outpost cut-off sector");

    // Hit-testing prioritizes [FWD] and [RALLY] pips over the parent sector center.
    assert_eq!(
        hit_territory_target(&scratch.territory_targets, fwd.pos),
        Some(fwd)
    );
    assert_eq!(
        hit_territory_target(&scratch.territory_targets, rally.pos),
        Some(rally)
    );
    assert_eq!(
        territory_target_deployable(fwd, CgTeam::Axis),
        Ok(TERRITORY_FORWARD_SPAWN_ID_BASE)
    );
    assert_eq!(
        territory_target_deployable(rally, CgTeam::Axis),
        Ok(TERRITORY_RALLY_SPAWN_ID_BASE)
    );
    // Cut-off sector is rejected for deployment with an explanatory tooltip.
    assert!(territory_target_deployable(cut_sector, CgTeam::Axis).is_err());

    let fwd_tip = format_territory_target_tooltip(overlay.as_overlay_ref(), fwd, CgTeam::Axis);
    assert!(fwd_tip.contains("Millford Crossing [FWD SPAWN]"));
    assert!(fwd_tip.contains("Supply: SUPPLIED"));
    assert!(fwd_tip.contains("Points: A: Axis, B: Allies"));
    assert!(fwd_tip.contains("Click to deploy at Forward Spawn"));

    let cut_tip =
        format_territory_target_tooltip(overlay.as_overlay_ref(), cut_sector, CgTeam::Axis);
    assert!(cut_tip.contains("Supply: CUT OFF"));
    assert!(cut_tip.contains("Unavailable: Cut off from HQ supply"));

    // Clicking anywhere inside an active sector's footprint selects that sector.
    let off_center = super::textures::pos(proj.world_to_screen(Vec2::new(-1350.0, 320.0)));
    let area_hit =
        super::limbo::hit_territory_footprint(overlay.as_overlay_ref(), &proj, off_center)
            .expect("off-center click inside millford footprint");
    assert_eq!(area_hit.region_index, 0);
    assert_eq!(area_hit.kind, TerritoryMapHitKind::Sector);
    assert_eq!(area_hit.spawn_id, 1);
}
