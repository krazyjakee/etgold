use std::fmt::Write as _;

use glam::Vec3;

use super::*;
use crate::engine_api::{DecalKind, VfxKind};

const ISSUE_EXAMPLE: &str = r#"
// scripts/xmas.etgfx
effect xmas/present_burst
{
    count 60 120                 // min max, scaled by particle quality
    lifetime 0.6 1.4
    sprite gfx/xmas/confetti     // shader name, resolved like any shader
    size 1.5 3.0 0               // start mid end
    color 0.0  1 0.1 0.1 1       // gradient key: t r g b a (repeatable)
    color 1.0  1 1   1   0
    velocity sphere 80 200
    gravity -300
    drag 1.5
    blend add
}

effect xmas/tinsel { count 20; velocity cone 30 100 150; orient velocity }

on item_pickup health
{
    spawn xmas/present_burst
}

on gib
{
    spawn xmas/tinsel
    suppress blood
}

atmosphere
{
    maps *
    unlessMapHas
    effect "T=SNOW,B=5 10,C=0.5,G=0.3 2,BV=50 50,GV=20 30,W=1 2,D=2000"
}
"#;

fn parse(text: &str) -> (EtgfxFile, EtgfxDiagnostics) {
    let mut diag = EtgfxDiagnostics::new();
    let file = parse_etgfx("scripts/test.etgfx", text, &mut diag);
    (file, diag)
}

fn has_msg(diag: &EtgfxDiagnostics, needle: &str) -> bool {
    diag.messages().iter().any(|m| m.contains(needle))
}

#[test]
fn parses_issue_example() {
    let (file, diag) = parse(ISSUE_EXAMPLE);
    assert!(diag.messages().is_empty(), "{:?}", diag.messages());
    assert_eq!(file.effects.len(), 2);

    let fx = &file.effects[0];
    assert_eq!(fx.name, "xmas/present_burst");
    assert_eq!(fx.source, "scripts/test.etgfx");
    assert_eq!(fx.count, RangeU32 { min: 60, max: 120 });
    assert_eq!(fx.lifetime, RangeF32 { min: 0.6, max: 1.4 });
    assert_eq!(fx.sprite.as_deref(), Some("gfx/xmas/confetti"));
    assert_eq!(
        fx.size,
        SizeOverLife {
            start: 1.5,
            mid: 3.0,
            end: 0.0
        }
    );
    assert_eq!(fx.gradient.len(), 2);
    assert_eq!(fx.gradient[0].rgba, [1.0, 0.1, 0.1, 1.0]);
    assert_eq!(fx.gradient[1].t, 1.0);
    assert_eq!(
        fx.velocity,
        VelocityShape::Sphere {
            speed: RangeF32 {
                min: 80.0,
                max: 200.0
            }
        }
    );
    assert_eq!(fx.gravity, -300.0);
    assert_eq!(fx.drag, 1.5);
    assert_eq!(fx.blend, BlendMode::Add);
    assert_eq!(fx.orient, Orientation::Billboard);

    let tinsel = &file.effects[1];
    assert_eq!(tinsel.count, RangeU32 { min: 20, max: 20 });
    assert_eq!(tinsel.orient, Orientation::AlongVelocity);
    assert_eq!(tinsel.gradient, EffectDef::DEFAULT_GRADIENT.to_vec());
    assert!(matches!(
        tinsel.velocity,
        VelocityShape::Cone { half_angle_deg, speed } if half_angle_deg == 30.0
            && speed == RangeF32 { min: 100.0, max: 150.0 }
    ));

    assert_eq!(file.bindings.len(), 2);
    assert_eq!(file.bindings[0].event, EtgfxEvent::ItemPickup);
    assert_eq!(file.bindings[0].filter.as_deref(), Some("health"));
    assert_eq!(file.bindings[0].spawns, ["xmas/present_burst"]);
    assert_eq!(file.bindings[1].event, EtgfxEvent::Gib);
    assert_eq!(file.bindings[1].filter, None);
    assert_eq!(file.bindings[1].suppress, [StockEffect::Blood]);

    assert_eq!(file.atmospheres.len(), 1);
    let atmo = &file.atmospheres[0];
    assert_eq!(atmo.maps, ["*"]);
    assert!(atmo.unless_map_has);
    assert_eq!(
        atmo.effect,
        "T=SNOW,B=5 10,C=0.5,G=0.3 2,BV=50 50,GV=20 30,W=1 2,D=2000"
    );
}

#[test]
fn effect_keyword_forms_and_defaults() {
    let (file, diag) = parse(
        "effect A\\B {}\n\
         effect dir {\n velocity direction 0 0 -5 40\n size 4\n color 0.5 1 1 1\n \
         color 0.0 0 0 0 0\n blend premultiplied\n radius 12\n}\n\
         effect two { size 2 6\n count 9 3\n lifetime 2 1 }\n",
    );
    assert!(diag.messages().is_empty(), "{:?}", diag.messages());
    let a = &file.effects[0];
    assert_eq!(a.name, "a/b");
    let defaults = EffectDef::with_defaults(a.name.clone(), a.source.clone());
    assert_eq!(a.count, defaults.count);
    assert_eq!(a.velocity, defaults.velocity);
    assert_eq!(a.blend, BlendMode::Alpha);
    assert_eq!(a.sprite, None);

    let d = &file.effects[1];
    assert_eq!(
        d.velocity,
        VelocityShape::Direction {
            dir: Vec3::NEG_Z,
            speed: RangeF32::splat(40.0)
        }
    );
    assert_eq!(d.size.mid, 4.0);
    // Sorted by t; missing alpha defaults to 1.
    assert_eq!(d.gradient[0].t, 0.0);
    assert_eq!(d.gradient[1].rgba, [1.0, 1.0, 1.0, 1.0]);
    assert_eq!(d.blend, BlendMode::Premultiplied);
    assert_eq!(d.spawn_radius, 12.0);

    let t = &file.effects[2];
    assert_eq!(t.size.mid, 4.0);
    assert_eq!(t.count, RangeU32 { min: 3, max: 9 });
    assert_eq!(t.lifetime, RangeF32 { min: 1.0, max: 2.0 });
}

#[test]
fn clamps_numeric_ranges() {
    let (file, _) = parse(
        "effect c {\n count 0 99999\n lifetime -1 1e9\n color 5 2 -1 0.5\n gravity -1e30\n \
         drag -4\n velocity cone 400 -5 1e9\n}\n",
    );
    let fx = &file.effects[0];
    assert_eq!(
        fx.count,
        RangeU32 {
            min: 1,
            max: MAX_PARTICLES_PER_EFFECT
        }
    );
    assert_eq!(
        fx.lifetime,
        RangeF32 {
            min: LIFETIME_RANGE.0,
            max: LIFETIME_RANGE.1
        }
    );
    assert_eq!(fx.gradient[0].t, 1.0);
    assert_eq!(fx.gradient[0].rgba, [1.0, 0.0, 0.5, 1.0]);
    assert_eq!(fx.gravity, GRAVITY_RANGE.0);
    assert_eq!(fx.drag, 0.0);
    assert_eq!(
        fx.velocity,
        VelocityShape::Cone {
            half_angle_deg: 180.0,
            speed: RangeF32 {
                min: 0.0,
                max: SPEED_RANGE.1
            }
        }
    );
}

#[test]
fn malformed_blocks_are_dropped_without_losing_neighbours() {
    let (file, diag) = parse(
        "effect bad { count lots }\n\
         effect good { count 5 }\n\
         effect { count 1 }\n\
         effect nan { gravity NaN }\n\
         on { spawn good }\n\
         atmosphere { maps oasis }\n\
         effect headless\n\
         effect after { drag 1 }\n\
         on gib { suppress blood }\n\
         effect tail { count 3\n",
    );
    let names: Vec<&str> = file.effects.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["good", "after"]);
    assert_eq!(file.bindings.len(), 1);
    assert!(file.atmospheres.is_empty());
    assert!(has_msg(&diag, "malformed `effect bad`"));
    assert!(has_msg(&diag, "`effect` needs a name"));
    assert!(has_msg(&diag, "without `effect`"));
    assert!(has_msg(&diag, "without a `{ ... }` body"));
    assert!(has_msg(&diag, "missing its closing"));
}

#[test]
fn garbage_never_panics() {
    for text in [
        "",
        "}}}}{{{{",
        "\"",
        "/*",
        "effect",
        "effect x {",
        "on item_pickup { spawn",
        "atmosphere { effect \"",
        "effect x { velocity }",
        "effect x { velocity cone }",
        "effect x { color 1 }",
        ";;;;",
        "\u{0}\u{1}\u{ff}é{}",
    ] {
        let (_file, _diag) = parse(text);
    }
}

#[test]
fn unknown_keywords_and_blocks_are_skipped_and_warned_once() {
    let (file, diag) = parse(
        "material foo { stage { map x } }\n\
         effect a {\n sparkle 1 2\n sparkle 3\n count 4\n emitter { rate 5 }\n \
         blend holographic\n velocity vortex 1 2\n}\n\
         on teleport { spawn a }\n\
         on gib { spawn a\n suppress confetti blood\n shake 2 }\n\
         atmosphere { effect \"T=RAIN\"; lightning on }\n",
    );
    assert_eq!(file.effects.len(), 1);
    let a = &file.effects[0];
    assert_eq!(a.count.min, 4);
    assert_eq!(a.blend, BlendMode::Alpha, "unknown blend keeps the default");
    assert!(matches!(a.velocity, VelocityShape::Sphere { .. }));
    assert_eq!(file.bindings.len(), 1);
    assert_eq!(file.bindings[0].suppress, [StockEffect::Blood]);
    assert_eq!(file.atmospheres.len(), 1);
    assert_eq!(file.atmospheres[0].effect, "T=RAIN");

    let sparkle = diag
        .messages()
        .iter()
        .filter(|m| m.contains("`sparkle`"))
        .count();
    assert_eq!(sparkle, 1, "warned once: {:?}", diag.messages());
    for needle in [
        "unknown block `material`",
        "nested block",
        "`holographic`",
        "`vortex`",
        "on teleport",
        "`confetti`",
        "`shake`",
        "`lightning`",
    ] {
        assert!(
            has_msg(&diag, needle),
            "missing {needle}: {:?}",
            diag.messages()
        );
    }
}

#[test]
fn caps_are_enforced() {
    // Oversized file.
    let big = " ".repeat(MAX_ETGFX_FILE_BYTES + 1);
    let (file, diag) = parse(&big);
    assert_eq!(file, EtgfxFile::default());
    assert!(has_msg(&diag, "exceeds"));

    // Effects, spawns, bindings per event, atmospheres, map globs.
    let mut text = String::new();
    for i in 0..MAX_EFFECTS + 5 {
        let _ = writeln!(text, "effect e{i} {{ count 1 }}");
    }
    text.push_str("on gib { spawn");
    for i in 0..MAX_SPAWNS_PER_BINDING + 3 {
        let _ = write!(text, " e{i}");
    }
    text.push_str(" }\n");
    for i in 0..MAX_BINDINGS_PER_EVENT + 3 {
        let _ = writeln!(text, "on item_pickup f{i} {{ spawn e0 }}");
    }
    for _ in 0..MAX_ATMOSPHERES + 3 {
        text.push_str("atmosphere { maps a b c d e f g h i j k l m n o p q; effect T=SNOW }\n");
    }
    let (file, diag) = parse(&text);
    assert_eq!(file.effects.len(), MAX_EFFECTS);
    assert_eq!(file.bindings[0].spawns.len(), MAX_SPAWNS_PER_BINDING);
    let pickups = file
        .bindings
        .iter()
        .filter(|b| b.event == EtgfxEvent::ItemPickup)
        .count();
    assert_eq!(pickups, MAX_BINDINGS_PER_EVENT);
    assert_eq!(file.atmospheres.len(), MAX_ATMOSPHERES);
    assert!(file.atmospheres[0].maps.len() <= MAX_MAP_GLOBS);
    assert!(has_msg(&diag, "more than"));

    // Colour keys.
    let mut text = String::from("effect colors {\n");
    for _ in 0..MAX_COLOR_KEYS + 4 {
        text.push_str(" color 0 1 1 1 1\n");
    }
    text.push('}');
    let (file, _) = parse(&text);
    assert_eq!(file.effects[0].gradient.len(), MAX_COLOR_KEYS);

    // Over-long names / strings are malformed.
    let long = "x".repeat(MAX_NAME_LEN + 1);
    let atmo = "y".repeat(MAX_ATMOSPHERE_LEN + 1);
    let (file, _) = parse(&format!(
        "effect {long} {{}}\neffect s {{ sprite {long} }}\natmosphere {{ effect \"{atmo}\" }}\n"
    ));
    assert!(file.effects.is_empty());
    assert!(file.atmospheres.is_empty());
}

#[test]
fn merged_set_caps_keep_highest_priority_files() {
    let low: String = (0..MAX_EFFECTS)
        .map(|i| format!("effect low{i} {{}}\n"))
        .collect();
    let set = EtgfxSet::from_sources([
        ("scripts/low.etgfx", low.as_str()),
        ("scripts/high.etgfx", "effect high {}"),
    ]);
    assert_eq!(set.effects().len(), MAX_EFFECTS);
    assert!(set.effect("high").is_some());

    let mut diag = EtgfxDiagnostics::new();
    let many: Vec<(String, String)> = (0..MAX_ETGFX_FILES + 2)
        .map(|i| (format!("scripts/f{i}.etgfx"), format!("effect f{i} {{}}")))
        .collect();
    let set = EtgfxSet::from_sources_with_diagnostics(many, &mut diag);
    assert_eq!(set.effects().len(), MAX_ETGFX_FILES);
    assert!(
        set.effect("f0").is_none(),
        "lowest-priority files are the ones skipped"
    );
    assert!(set.effect(&format!("f{}", MAX_ETGFX_FILES + 1)).is_some());
    assert!(has_msg(&diag, "more than"));
}

#[test]
fn later_sources_override_earlier_ones() {
    let stock = r#"
        effect shared/burst { count 10 }
        effect only/low { count 1 }
        on item_pickup health { spawn shared/burst }
        on item_pickup ammo { spawn only/low }
        on gib { suppress blood }
        atmosphere { maps oasis; effect "T=RAIN" }
        atmosphere { maps *; effect "T=LOW" }
    "#;
    let server = r#"
        effect SHARED\BURST { count 99 }
        on item_pickup HEALTH { spawn only/low; suppress sparks }
        on item_pickup { spawn shared/burst }
        atmosphere { maps fuel*; unlessMapHas; effect "T=SNOW" }
    "#;
    let set = EtgfxSet::from_sources([
        ("scripts/a_stock.etgfx", stock),
        ("scripts/z_server.etgfx", server),
    ]);

    assert_eq!(set.effects().len(), 2);
    let burst = set.effect("Shared/Burst").expect("override present");
    assert_eq!(burst.count.min, 99);
    assert_eq!(burst.source, "scripts/z_server.etgfx");

    // Same (event, filter) replaced wholesale; other filters accumulate.
    let pickups = set.bindings(EtgfxEvent::ItemPickup);
    assert_eq!(pickups.len(), 3);
    let health: Vec<&Binding> = set
        .matching_bindings(EtgfxEvent::ItemPickup, &["health", "item_health_large"])
        .collect();
    assert_eq!(health.len(), 2, "filtered + unfiltered");
    let filtered = health.iter().find(|b| b.filter.is_some()).unwrap();
    assert_eq!(filtered.spawns, ["only/low"]);
    assert_eq!(filtered.source, "scripts/z_server.etgfx");
    assert!(set.suppresses(EtgfxEvent::ItemPickup, &["health"], StockEffect::Sparks));
    assert!(!set.suppresses(EtgfxEvent::ItemPickup, &["ammo"], StockEffect::Sparks));
    assert_eq!(
        set.matching_bindings(EtgfxEvent::ItemPickup, &["weapon"])
            .count(),
        1
    );
    assert!(set.suppresses::<&str>(EtgfxEvent::Gib, &[], StockEffect::Blood));

    // Atmospheres: server file first, then stock in file order.
    assert_eq!(set.atmospheres().len(), 3);
    assert_eq!(
        set.atmosphere_for_map("fueldump", false).unwrap().effect,
        "T=SNOW"
    );
    // unlessMapHas: the server block does not apply, the next applicable one does.
    assert_eq!(
        set.atmosphere_for_map("fueldump", true).unwrap().effect,
        "T=LOW"
    );
    assert_eq!(
        set.atmosphere_for_map("maps/OASIS.bsp", true)
            .unwrap()
            .effect,
        "T=RAIN"
    );
}

#[test]
fn later_definition_in_one_file_wins() {
    let set = EtgfxSet::from_sources([(
        "scripts/x.etgfx",
        "effect a { count 1 }\neffect a { count 2 }\non gib { spawn a }\non gib { suppress gibs }",
    )]);
    assert_eq!(set.effect("a").unwrap().count.min, 2);
    let gib = set.bindings(EtgfxEvent::Gib);
    assert_eq!(gib.len(), 1);
    assert!(gib[0].spawns.is_empty());
    assert_eq!(gib[0].suppress, [StockEffect::Gibs]);
}

#[test]
fn unknown_spawn_targets_are_dropped_at_merge() {
    let mut diag = EtgfxDiagnostics::new();
    let set = EtgfxSet::from_sources_with_diagnostics(
        [(
            "scripts/x.etgfx",
            "effect real {}\non death { spawn real missing }",
        )],
        &mut diag,
    );
    assert_eq!(set.bindings(EtgfxEvent::Death)[0].spawns, ["real"]);
    assert!(has_msg(&diag, "unknown effect `missing`"));
}

#[test]
fn event_and_stock_mappings_line_up_with_cgame() {
    assert_eq!(
        EtgfxEvent::from_vfx_kind(VfxKind::HealthPickup),
        Some((EtgfxEvent::ItemPickup, Some("health")))
    );
    assert_eq!(
        EtgfxEvent::from_vfx_kind(VfxKind::MortarBlast),
        Some((EtgfxEvent::Explosion, None))
    );
    assert_eq!(EtgfxEvent::from_vfx_kind(VfxKind::BrassEject), None);
    for e in EtgfxEvent::ALL {
        assert_eq!(EtgfxEvent::from_keyword(e.keyword()), Some(e));
        assert_eq!(
            e.index(),
            EtgfxEvent::ALL.iter().position(|x| *x == e).unwrap()
        );
    }
    for s in StockEffect::ALL {
        assert_eq!(
            StockEffect::from_keyword(&s.keyword().to_uppercase()),
            Some(s)
        );
    }
    assert!(StockEffect::Blood.covers_vfx(VfxKind::BloodImpact));
    assert!(StockEffect::Blood.covers_decal(DecalKind::BloodSplatter));
    assert!(StockEffect::Explosion.covers_vfx(VfxKind::MortarBlast));
    assert!(!StockEffect::Gibs.covers_vfx(VfxKind::BloodImpact));
}

#[test]
fn loads_from_vfs_in_search_order() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("etgold-etgfx-{}-{nanos}", std::process::id()));
    let base = root.join("base");
    let home = root.join("home");
    let write = |dir: &std::path::Path, name: &str, text: &str| {
        let scripts = dir.join("etmain/scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(scripts.join(name), text).unwrap();
    };
    // Loose home files outrank loose base files; same file name replaces wholesale.
    write(
        &base,
        "a.etgfx",
        "effect shared { count 1 }\neffect base_only {}",
    );
    write(&base, "same.etgfx", "effect from_base_same {}");
    write(&home, "b.etgfx", "effect shared { count 7 }");
    write(&home, "same.etgfx", "effect from_home_same {}");
    write(&base, "ignored.shader", "textures/x\n{\n}\n");

    let vfs = etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain"))
        .expect("mount vfs");
    let set = EtgfxSet::load_from_vfs(&vfs);
    let _ = std::fs::remove_dir_all(&root);

    assert_eq!(set.effect("shared").unwrap().count.min, 7);
    assert!(set.effect("base_only").is_some());
    assert!(set.effect("from_home_same").is_some());
    assert!(set.effect("from_base_same").is_none());
}

/// The shipped Christmas pack script (#34) parses cleanly and binds what its README promises.
#[test]
fn christmas_pack_script_parses_cleanly() {
    let text = include_str!("../../../../mods/xmas/src/scripts/xmas.etgfx");
    let mut diag = EtgfxDiagnostics::new();
    let set = EtgfxSet::from_sources_with_diagnostics([("scripts/xmas.etgfx", text)], &mut diag);
    assert!(diag.messages().is_empty(), "{:?}", diag.messages());
    assert_eq!(set.effects().len(), 8);
    assert!(set.suppresses(EtgfxEvent::Gib, &[] as &[&str], StockEffect::Blood));
    assert!(set.suppresses(EtgfxEvent::Blood, &[] as &[&str], StockEffect::Blood));
    assert_eq!(
        set.matching_bindings(EtgfxEvent::ItemPickup, &["health"])
            .count(),
        1
    );
    assert_eq!(
        set.matching_bindings(EtgfxEvent::Explosion, &["dynamite"])
            .count(),
        1
    );
    assert!(set.atmosphere_for_map("fueldump", false).is_some());
    assert!(set.atmosphere_for_map("radar", true).is_none());
}
