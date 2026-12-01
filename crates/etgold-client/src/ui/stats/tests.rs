use super::*;

/// Captured from etlded (`weaponstats` reply): MP40 (WS 4) and grenade (WS 11) used,
/// Battle Sense + Light Weapons points.
const WS_LINE: &str =
    "ws 3 1 2064 40 160 7 4 11 0 3 1 0 0 1450 980 25 0 2 3 0 1 0 87.5 17 12 30";

#[test]
fn ws_line_parses_per_weapon_accuracy_and_headshots() {
    let args = CmdArgs::tokenize(WS_LINE);
    let ps = PlayerStats::parse(&args, 1);
    assert_eq!(ps.client, 3);
    assert_eq!(ps.rounds, 1);
    assert_eq!(ps.weapons.len(), 2);
    let mp40 = ps.weapons[0];
    assert_eq!(mp40.name(), "MP 40");
    assert_eq!(
        (
            mp40.hits,
            mp40.shots,
            mp40.kills,
            mp40.deaths,
            mp40.headshots
        ),
        (40, 160, 7, 4, 11)
    );
    assert!((mp40.accuracy() - 25.0).abs() < 1e-4);
    let nade = ps.weapons[1];
    assert_eq!(nade.name(), "Grenade");
    assert_eq!((nade.kills, nade.deaths), (1, 0));
    let extra = ps.extra.unwrap();
    assert_eq!(extra.damage_given, 1450);
    assert_eq!(extra.team_kills, 1);
    assert!((extra.playtime_pct - 87.5).abs() < 1e-4);
    assert_eq!(ps.skills, vec![(0, 12), (4, 30)]);
    assert_eq!(ps.xp(), 42);
    assert_eq!(ps.rating, None);
    // Only headshot-capable weapons count towards overall accuracy / headshot ratio.
    assert!((ps.accuracy() - 25.0).abs() < 1e-4);
    assert!((ps.headshot_pct() - 27.5).abs() < 1e-4);
    assert_eq!(ps.kills(), 8);
}

#[test]
fn statsdump_matches_overlay_accuracy() {
    let ps = PlayerStats::parse(&CmdArgs::tokenize(WS_LINE), 1);
    let lines = ps.dump_lines("^1Bob", "Corporal");
    assert!(lines.iter().any(|l| l.contains("Overall stats for: ^3Bob")));
    assert!(lines.iter().any(|l| l.contains("Accuracy:  ^7 25.0%")));
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("^3MP 40     : ^7 25.0 ^5  40/160"))
    );
    assert!(lines.iter().any(|l| l.contains("Rank: ^7Corporal (42 XP)")));
}

#[test]
fn empty_and_rated_stats() {
    let ps = PlayerStats::parse(&CmdArgs::tokenize("gstats 5 0 0 0"), 1);
    assert!(ps.weapons.is_empty() && ps.extra.is_none() && ps.skills.is_empty());
    assert!(
        ps.dump_lines("x", "Private")
            .iter()
            .any(|l| l.contains("No weapon info"))
    );
    let rated = PlayerStats::parse(&CmdArgs::tokenize("gstats 5 0 0 0 23.50 -0.25"), 1);
    assert_eq!(rated.rating, Some((23.5, -0.25)));
}

#[test]
fn topshots_parse_until_terminator() {
    let shots = parse_topshots(&CmdArgs::tokenize(
        "wbstats 5 2 30 100 4 1 9 23 7 10 20 2 0 5 0",
    ));
    assert_eq!(shots.len(), 2);
    assert_eq!(shots[0].weapon, 4);
    assert_eq!(shots[0].client, 2);
    assert!((shots[0].accuracy() - 30.0).abs() < 1e-4);
    assert_eq!(shots[1].weapon, 22);
    assert_eq!(shots[1].headshots, 5);
    assert!(parse_topshots(&CmdArgs::tokenize("wbstats 0")).is_empty());
}

#[test]
fn vanilla_ws_uses_etmain_table_and_three_damage_fields() {
    // vanilla `G_createStats`: MP40 (WS 3) and syringe (WS 14), then damage given /
    // received / team damage, then Battle Sense + Light Weapons points.
    let line = "ws 3 1 16392 40 160 7 4 11 5 5 0 0 0 1450 980 25 17 12 30";
    let ps = PlayerStats::parse_for(&CmdArgs::tokenize(line), 1, false);
    assert_eq!(ps.weapons.len(), 2);
    let mp40 = ps.weapons[0];
    assert_eq!(mp40.name(), "MP-40");
    assert_eq!((mp40.hits, mp40.shots, mp40.headshots), (40, 160, 11));
    assert!(mp40.has_headshots());
    let syringe = ps.weapons[1];
    assert_eq!(syringe.name(), "Syringe");
    assert!(syringe.is_syringe());
    let extra = ps.extra.unwrap();
    assert_eq!(
        (
            extra.damage_given,
            extra.damage_received,
            extra.team_damage_given
        ),
        (1450, 980, 25)
    );
    assert_eq!(extra.gibs, 0);
    assert_eq!(ps.skills, vec![(0, 12), (4, 30)]);
    assert_eq!(ps.rating, None);

    // No weapon rows: the server still sends the three damage fields.
    let idle = PlayerStats::parse_for(&CmdArgs::tokenize("gstats 2 0 0 0 0 0 1 40"), 1, false);
    assert!(idle.weapons.is_empty() && idle.extra.is_none());
    assert_eq!(idle.skills, vec![(0, 40)]);
}

#[test]
fn atof_matches_c() {
    assert!((atof("87.5") - 87.5).abs() < 1e-6);
    assert!((atof("-0.25x") + 0.25).abs() < 1e-6);
    assert_eq!(atof("abc"), 0.0);
}
