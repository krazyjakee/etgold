use super::huds_file::color_to_hex;
use super::plugin::hud_file_rel_path;
use super::*;
use crate::ui::crosshair::parse_et_color;

fn approx(a: VRect, b: VRect) -> bool {
    (a.x - b.x).abs() < 1e-3
        && (a.y - b.y).abs() < 1e-3
        && (a.w - b.w).abs() < 1e-3
        && (a.h - b.h).abs() < 1e-3
}

#[test]
fn stock_components_resolve_to_their_stock_rects() {
    let hud = HudProfile::stock();
    for &(name, rect, _) in STOCK_COMPONENTS {
        let a = hud.resolve(name).unwrap();
        assert!(approx(a.rect, rect), "{name}: {:?} != {rect:?}", a.rect);
    }
    let compass = hud.resolve("compass").unwrap();
    assert_eq!((compass.h, compass.v), (HAnchor::Right, VAnchor::Top));
    let bars = hud.resolve("healthbar").unwrap();
    assert_eq!((bars.h, bars.v), (HAnchor::Left, VAnchor::Bottom));
    let timer = hud.resolve("roundtimer").unwrap();
    assert_eq!((timer.h, timer.v), (HAnchor::Right, VAnchor::Top));
    // Parented component inherits the parent's screen anchors.
    let line = hud.resolve("objectiveline").unwrap();
    assert_eq!((line.h, line.v), (HAnchor::Right, VAnchor::Top));
}

#[test]
fn anchor_math_follows_et_legacy() {
    // Bottom-right anchored 20x10 box, 4 units from the corner.
    let mut c = HudComponent::from_absolute(VRect::new(616.0, 466.0, 20.0, 10.0), true);
    assert_eq!(c.anchor, AnchorPoint::BottomRight);
    assert!(approx(c.rect, VRect::new(-4.0, -4.0, 20.0, 10.0)));
    let parent = VRect::new(0.0, 0.0, 640.0, 480.0);
    assert!(approx(
        anchored_rect(&c, parent),
        VRect::new(616.0, 466.0, 20.0, 10.0)
    ));
    // Centered on a parent's bottom-middle point.
    c.anchor = AnchorPoint::TopMiddle;
    c.parent_anchor = AnchorPoint::BottomMiddle;
    c.rect = VRect::new(0.0, 2.0, 20.0, 10.0);
    let p = VRect::new(100.0, 100.0, 60.0, 40.0);
    assert!(approx(
        anchored_rect(&c, p),
        VRect::new(120.0, 142.0, 20.0, 10.0)
    ));
    // Rebase keeps the absolute rect.
    let abs = VRect::new(10.0, 20.0, 30.0, 40.0);
    c.rebase(abs, Some(p));
    assert!(approx(anchored_rect(&c, p), abs));
    assert_eq!(AnchorPoint::from_i32(4), Some(AnchorPoint::BottomRight));
    assert_eq!(AnchorPoint::from_i32(9), None);
    for p in AnchorPoint::ALL {
        let (h, v) = p.screen_anchors();
        assert_eq!(AnchorPoint::from_screen_anchors(h, v), p);
    }
}

#[test]
fn parent_cycles_do_not_hang() {
    let mut hud = HudProfile::stock();
    hud.components.get_mut("compass").unwrap().parent = Some("roundtimer".into());
    hud.components.get_mut("roundtimer").unwrap().parent = Some("compass".into());
    assert!(hud.resolve("compass").is_some());
}

#[test]
fn authored_nodes_follow_their_component() {
    let stock = VRect::new(504.0, 0.0, 132.0, 132.0);
    let placed = VRect::new(4.0, 4.0, 66.0, 66.0);
    let inner = VRect::new(508.0, 4.0, 124.0, 124.0);
    assert!(approx(
        map_authored(stock, placed, inner),
        VRect::new(6.0, 6.0, 62.0, 62.0)
    ));
    assert!(approx(map_authored(stock, stock, inner), inner));
}

#[test]
fn profile_json_round_trip() {
    let mut layout = HudLayout::default();
    assert!(layout.ensure_editable().is_some());
    {
        let c = layout.component_mut("compass").unwrap();
        c.rect = VRect::new(12.5, 7.0, 100.0, 100.0);
        c.anchor = AnchorPoint::TopLeft;
        c.parent_anchor = AnchorPoint::TopLeft;
        c.main_color = [1.0, 0.0, 0.0, 0.5019608];
    }
    layout.component_mut("xptext").unwrap().visible = false;
    let json = layout.to_json();
    assert!(json.contains("\"version\":\t9"));

    let mut fresh = HudLayout::default();
    assert_eq!(fresh.load_user_huds(&json), Ok(1));
    let hud = fresh.huds.last().unwrap();
    assert_eq!(hud.name, "custom1");
    assert!(!hud.builtin);
    let original = &layout.active_hud().components;
    assert_eq!(hud.components.len(), original.len());
    for (name, c) in &hud.components {
        let o = &original[name];
        assert!(approx(c.rect, o.rect), "{name}");
        assert_eq!(
            (c.anchor, c.parent_anchor, &c.parent, c.visible, c.style),
            (o.anchor, o.parent_anchor, &o.parent, o.visible, o.style),
            "{name}"
        );
        for (a, b) in c.main_color.iter().zip(o.main_color) {
            assert!((a - b).abs() <= 1.0 / 255.0, "{name}");
        }
    }
    assert!(fresh.select("custom1"));
    let compass = fresh.placement("compass").unwrap().anchor;
    assert!(approx(compass.rect, VRect::new(12.5, 7.0, 100.0, 100.0)));
    assert_eq!((compass.h, compass.v), (HAnchor::Left, VAnchor::Top));
    assert!(!fresh.draws("xptext"));
}

#[test]
fn parses_partial_et_legacy_huds_with_parents() {
    let text = r#"{ "version": 5, "huds": [ {
            "name": "Mine", "parent": "ETmain",
            "components": { "compass": { "rect": { "x": 49, "y": -19, "w": 84, "h": 84 },
                "style": 1102, "anchor": 6, "parent": { "anchor": 6, "component": null } },
                "healthbar": { "visible": false, "mainColor": "ff000080" } } } ] }"#;
    let huds = parse_huds_json(text, &[HudProfile::stock()]).unwrap();
    let hud = &huds[0];
    let compass = hud.resolve("compass").unwrap();
    assert!(approx(compass.rect, VRect::new(49.0, 377.0, 84.0, 84.0)));
    assert_eq!((compass.h, compass.v), (HAnchor::Left, VAnchor::Bottom));
    assert_eq!(hud.components["compass"].style, 1102);
    let hb = &hud.components["healthbar"];
    assert!(!hb.visible);
    assert!((hb.main_color[3] - 128.0 / 255.0).abs() < 1e-6);
    // Untouched components inherit from the parent HUD.
    assert_eq!(
        hud.components["xptext"],
        HudProfile::stock().components["xptext"]
    );
    assert!(parse_huds_json("{\"huds\": 3}", &[]).is_err());
    assert!(Json::parse("{\"a\": [1, 2,").is_err());
}

#[test]
fn json_strings_and_numbers_round_trip() {
    let v = Json::Obj(vec![
        ("s".into(), Json::Str("a\"b\\c\nd é".into())),
        ("n".into(), Json::Num(-0.25)),
        ("i".into(), Json::Num(504.0)),
        ("a".into(), Json::Arr(vec![Json::Null, Json::Bool(true)])),
    ]);
    assert_eq!(Json::parse(&v.pretty()).unwrap(), v);
    assert_eq!(Json::parse("\"\\u0041\"").unwrap(), Json::Str("A".into()));
    assert_eq!(color_to_hex([1.0, 0.5, 0.0, 1.0]), "ff7f00ff");
    assert_eq!(parse_et_color("#00ff00"), Some([0.0, 1.0, 0.0, 1.0]));
    assert_eq!(parse_et_color("zz"), None);
}

#[test]
fn alt_hud_selection_by_name_or_number() {
    let mut layout = HudLayout::default();
    assert!(layout.huds.len() >= 3, "built-in alternates parse");
    assert_eq!(select_hud_index(&layout.huds, "0"), Some(0));
    assert_eq!(select_hud_index(&layout.huds, "1"), Some(1));
    assert_eq!(select_hud_index(&layout.huds, "alternate hud 2"), Some(2));
    assert_eq!(select_hud_index(&layout.huds, ""), Some(0));
    assert_eq!(select_hud_index(&layout.huds, "nope"), None);
    // `cg_altHud 1` swaps the layout.
    let stock = layout.placement("compass").unwrap().anchor;
    assert!(layout.select("1"));
    let alt = layout.placement("compass").unwrap().anchor;
    assert_ne!(stock, alt);
    assert_eq!(alt.h, HAnchor::Left);
    // Alt HUD 1 hangs the round timer under the compass.
    let timer = layout.placement("roundtimer").unwrap().anchor;
    assert!(approx(timer.rect, VRect::new(4.0, 116.0, 110.0, 14.0)));
    assert!(!layout.select("missing"));
    assert_eq!(layout.active, 0);
    // Built-ins are read-only.
    assert!(layout.component_mut("compass").is_none());
}

#[test]
fn draw_2d_gates_hud_but_keeps_reticle() {
    assert_eq!(draw_2d_gate(true, true, false), (true, true));
    assert_eq!(draw_2d_gate(true, false, false), (false, true));
    assert_eq!(draw_2d_gate(true, false, true), (false, false));
    assert_eq!(draw_2d_gate(false, true, false), (false, false));
    let mut layout = HudLayout {
        draw_2d: false,
        ..HudLayout::default()
    };
    assert!(
        layout
            .place("compass", VRect::new(504.0, 0.0, 132.0, 132.0))
            .is_none()
    );
    assert!(!layout.draws("chat"));
    layout.draw_2d = true;
    assert!(
        layout
            .place("compass", VRect::new(504.0, 0.0, 132.0, 132.0))
            .is_some()
    );
}

#[test]
fn hud_file_paths() {
    assert_eq!(hud_file_rel_path(None), "huds/hud_v9.dat");
    assert_eq!(
        hud_file_rel_path(Some("player")),
        "profiles/player/huds/hud_v9.dat"
    );
}
