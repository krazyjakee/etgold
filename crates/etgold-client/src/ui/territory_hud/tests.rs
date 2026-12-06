use etgold_cgame::{TerritoryLinkView, TerritoryMapOverlay, TerritoryRegionView};
use glam::Vec3;

use crate::ui::compass::active_capture_zone_bar_rect_stacked;

use super::*;

fn region(
    index: usize,
    name: &str,
    owner: CgTeam,
    hq: Option<CgTeam>,
    contested: bool,
    cut_off: bool,
) -> TerritoryRegionView {
    TerritoryRegionView {
        index,
        id: format!("r{index}"),
        name: name.to_owned(),
        owner,
        capturing_team: owner,
        progress_pct: 100,
        is_hq_team: hq,
        cut_off,
        contested,
        has_forward_spawn: false,
        has_rally_point: false,
        attackable_by_axis: owner != CgTeam::Axis,
        attackable_by_allies: owner != CgTeam::Allies,
        center: Vec3::ZERO,
        half_extents_xy: [500.0, 500.0],
        points_axis: u8::from(owner == CgTeam::Axis),
        points_allies: u8::from(owner == CgTeam::Allies),
        points_total: 1,
        inactive: false,
    }
}

#[test]
fn cg_draw2d_zero_suppresses_territory_status_strip() {
    let mut layout = HudLayout::default();
    let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(1920.0, 1080.0));
    let vs = VirtualScreen::new(1920.0, 1080.0, 1.0);
    assert!(territory_status_strip_rect(content, &vs, &layout).is_some());
    assert!(should_draw_territory_status(
        true, true, false, false, true, true, true
    ));
    assert!(!should_draw_territory_status(
        true, true, false, false, true, false, true
    ));

    layout.draw_2d = false;
    assert!(territory_status_strip_rect(content, &vs, &layout).is_none());
    assert!(territory_status_occupied_rect(content, &vs, &layout, true).is_none());
}

#[test]
fn territory_status_and_capture_zone_bar_never_overlap_across_scales_and_aspects() {
    let layout = HudLayout::default();
    for (w, h) in [
        (640.0, 480.0),
        (1280.0, 720.0),
        (1920.0, 1080.0),
        (3440.0, 1440.0),
        (3840.0, 2160.0),
    ] {
        for scale in [0.75_f32, 1.0, 1.25, 1.5, 2.0] {
            let content = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(w, h));
            let vs = VirtualScreen::new(w, h, scale);
            for has_dom in [false, true] {
                let occupied = territory_status_occupied_rect(content, &vs, &layout, has_dom)
                    .expect("territory_status registered in stock layout");
                let cap_bar = active_capture_zone_bar_rect_stacked(content, &vs, Some(occupied));
                assert!(
                    cap_bar.top() >= occupied.bottom() + 3.5,
                    "overlap at {w}x{h} s={scale} dom={has_dom}: {occupied:?} vs {cap_bar:?}"
                );
                assert!(
                    !occupied.intersects(cap_bar),
                    "rects intersect at {w}x{h} scale={scale} dom={has_dom}"
                );
            }
        }
    }
}

#[test]
fn mode_specific_territory_frontline_and_conquest_formatting() {
    // Territory mode with dominance hold and cut-off / contested flags.
    let ter_overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Territory,
        regions: vec![
            region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false, false),
            region(1, "Depot", CgTeam::Axis, None, false, false),
            region(2, "Millford", CgTeam::Axis, None, true, false),
            region(3, "Bridge", CgTeam::Allies, None, false, true),
            region(4, "Town", CgTeam::Free, None, false, false),
            region(
                5,
                "Allies HQ",
                CgTeam::Allies,
                Some(CgTeam::Allies),
                false,
                false,
            ),
        ],
        hold_team: Some(CgTeam::Axis),
        hold_progress_pct: 65,
        ..Default::default()
    };
    let mut pips = Vec::new();
    let ter = build_territory_status_into(ter_overlay.as_overlay_ref(), &mut pips);
    assert_eq!(mode_header_label(ter.mode), "TERRITORY");
    assert_eq!(ter.axis_sectors, 2);
    assert_eq!(ter.allies_sectors, 1);
    assert_eq!(ter.neutral_sectors, 1);
    assert_eq!(ter.total_sectors, 4);
    assert_eq!(pips.len(), 4);
    assert!(pips[1].contested);
    assert!(pips[2].cut_off);
    assert!(ter.shows_dominance_bar());
    assert_eq!(format_side_counter(ter, CgTeam::Axis), "2");
    assert_eq!(format_side_counter(ter, CgTeam::Allies), "1");
    assert_eq!(
        format_dominance_hold_label(CgTeam::Axis, 65, None),
        "AXIS DOMINANCE HOLD · 65%"
    );
    assert_eq!(
        format_dominance_hold_label(CgTeam::Allies, 30, Some(41_200)),
        "ALLIES WIN IN 0:42 · DOMINANCE"
    );

    // Frontline mode: pips follow chain order from Axis HQ with active_front highlighted.
    let fl_overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Frontline,
        regions: vec![
            region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false, false),
            region(1, "Sector C", CgTeam::Allies, None, false, false),
            region(2, "Sector A", CgTeam::Axis, None, false, false),
            region(3, "Sector B", CgTeam::Free, None, true, false),
            region(
                4,
                "Allies HQ",
                CgTeam::Allies,
                Some(CgTeam::Allies),
                false,
                false,
            ),
        ],
        links: vec![
            TerritoryLinkView { from: 0, to: 2 },
            TerritoryLinkView { from: 2, to: 3 },
            TerritoryLinkView { from: 1, to: 3 },
            TerritoryLinkView { from: 1, to: 4 },
        ],
        active_front_index: Some(3),
        ..Default::default()
    };
    let fl = build_territory_status_into(fl_overlay.as_overlay_ref(), &mut pips);
    assert_eq!(mode_header_label(fl.mode), "FRONTLINE");
    let chain_indices: Vec<usize> = pips.iter().map(|p| p.region_index).collect();
    assert_eq!(chain_indices, vec![2, 3, 1]);
    assert!(!pips[0].is_active_front);
    assert!(pips[1].is_active_front);
    assert!(!pips[2].is_active_front);

    // Conquest mode: ticket counters + bleed cue on trailing team.
    let conq_overlay = TerritoryMapOverlay {
        mode: TerritoryPreset::Conquest,
        regions: vec![
            region(0, "Axis HQ", CgTeam::Axis, Some(CgTeam::Axis), false, false),
            region(1, "North", CgTeam::Axis, None, false, false),
            region(2, "Mid", CgTeam::Axis, None, false, false),
            region(3, "South", CgTeam::Allies, None, false, false),
            region(
                4,
                "Allies HQ",
                CgTeam::Allies,
                Some(CgTeam::Allies),
                false,
                false,
            ),
        ],
        axis_tickets: 310,
        allies_tickets: 245,
        ..Default::default()
    };
    let conq = build_territory_status_into(conq_overlay.as_overlay_ref(), &mut pips);
    assert_eq!(mode_header_label(conq.mode), "CONQUEST");
    assert!(!conq.axis_bleeding);
    assert!(conq.allies_bleeding);
    assert_eq!(format_side_counter(conq, CgTeam::Axis), "310");
    assert_eq!(format_side_counter(conq, CgTeam::Allies), "▼ 245");
}
