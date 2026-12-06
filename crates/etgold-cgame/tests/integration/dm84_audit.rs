//! Strict `.dm_84` replay audit: self-tests of the coverage oracle on synthetic demos,
//! plus the strict audit of real `etl.x86_64` + Omni-Bot reference demos.
//!
//! Real demos: `ETGOLD_AUDIT_DEMOS=<file-or-dir>[:<file-or-dir>...]` (record them with
//! `scripts/record_reference_demos.sh`). Skipped loudly when unset; `ETGOLD_REQUIRE_AUDIT=1`
//! makes it mandatory. `ETGOLD_AUDIT_ALLOW_MISSING=<file>` lists known-missing stock assets.

#[allow(dead_code)]
#[path = "../../examples/dm84_audit/audit.rs"]
mod audit;

use std::collections::BTreeMap;
use std::path::PathBuf;

use audit::{AuditOptions, audit_demo_bytes, audit_demo_file};
use etgold_net::{
    DemoWriter, EntityState, Gamestate, MAX_MSGLEN, MsgWriter, PlayerState, ProtocolProfile,
    Snapshot, SvcOp, write_snapshot,
};

const PROFILE: ProtocolProfile = ProtocolProfile::EtLegacy;
const FIRST_TIME: i32 = 50_000;
const FIRST_SEQ: i32 = 100;

fn gamestate(extra_cs: &[(u16, &str)]) -> Gamestate {
    let mut configstrings = BTreeMap::new();
    configstrings.insert(0, r"\mapname\oasis\sv_hostname\Audit".to_owned());
    configstrings.insert(1, r"\sv_serverid\5\sv_fps\20".to_owned());
    for (i, v) in extra_cs {
        configstrings.insert(*i, (*v).to_owned());
    }
    let mut baselines = BTreeMap::new();
    for n in [8u16, 9, 10] {
        baselines.insert(
            n,
            EntityState {
                number: i32::from(n),
                e_type: 1,
                ..EntityState::default()
            },
        );
    }
    Gamestate {
        server_command_sequence: 1,
        configstrings,
        baselines,
        client_num: 0,
        checksum_feed: 7,
    }
}

/// `entities(i)` builds snapshot `i`'s entities; `commands` adds `(snapshot, command)` pairs.
/// `trailing_garbage` appends a record with an invalid `svc_*` opcode.
fn build_demo(
    gs: &Gamestate,
    count: i32,
    entities: impl Fn(i32) -> Vec<EntityState>,
    commands: &[(i32, &str)],
    trailing_garbage: bool,
) -> Vec<u8> {
    let mut writer = DemoWriter::new(Vec::new());
    writer.write_header(gs, 0, FIRST_SEQ, PROFILE).unwrap();
    let mut cmd_seq = gs.server_command_sequence;
    let mut prev: Option<Snapshot> = None;
    for i in 0..count {
        let time = FIRST_TIME + i * 50;
        let snap = Snapshot {
            server_time: time,
            message_num: FIRST_SEQ + i,
            delta_num: if prev.is_some() {
                FIRST_SEQ + i - 1
            } else {
                -1
            },
            area_mask: etgold_net::InlineAreaMask::from_slice(&[0xff]),
            player_state: PlayerState {
                command_time: time,
                ..PlayerState::default()
            },
            entities: entities(i),
            valid: true,
            ..Snapshot::default()
        };
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.set_bitstream();
        w.write_long(0).unwrap();
        for (_, cmd) in commands.iter().filter(|(at, _)| *at == i) {
            cmd_seq += 1;
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(cmd_seq).unwrap();
            w.write_string(cmd).unwrap();
        }
        write_snapshot(&mut w, &snap, prev.as_ref(), &gs.baselines, PROFILE).unwrap();
        w.write_byte(SvcOp::Eof as u8).unwrap();
        writer
            .write_message(snap.message_num, &w.into_bytes())
            .unwrap();
        prev = Some(snap);
    }
    if trailing_garbage {
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.set_bitstream();
        w.write_long(0).unwrap();
        w.write_byte(42).unwrap(); // not an svc_ops_e value
        w.write_byte(SvcOp::Eof as u8).unwrap();
        writer
            .write_message(FIRST_SEQ + count, &w.into_bytes())
            .unwrap();
    }
    writer.finish().unwrap()
}

fn player(number: i32, weapon: i32) -> EntityState {
    EntityState {
        number,
        e_type: 1,
        weapon,
        ..EntityState::default()
    }
}

#[test]
fn clean_synthetic_demo_has_no_unknowns() {
    let gs = gamestate(&[]);
    let bytes = build_demo(
        &gs,
        60,
        |_| vec![player(8, 3), player(9, 8)],
        &[(10, "print \"hello\""), (11, r#"cs 3 "Welcome""#)],
        false,
    );
    let report = audit_demo_bytes(&bytes, &AuditOptions::new(PROFILE)).unwrap();
    println!("{}", report.render());
    assert_eq!(report.records_played, report.records_total);
    assert!(report.parse_error.is_none());
    assert!(
        report.unknown_failures().is_empty(),
        "{:?}",
        report.unknown_failures()
    );
    assert_eq!(report.svc.get("svc_snapshot"), Some(&60));
    assert_eq!(report.weapons.get("WP_MP40"), Some(&60));
    assert_eq!(report.server_commands.get("print"), Some(&1));
    assert!(
        !report.render_events.is_empty(),
        "cgame produced no render events"
    );
}

#[test]
fn strict_audit_flags_unknown_ops_events_entity_types_weapons_and_cs() {
    let base = etgold_cgame::events::et_events_base(PROFILE);
    let gs = gamestate(&[(50, "mystery"), (16, "spare")]);
    let bytes = build_demo(
        &gs,
        40,
        move |i| {
            let mut ents = vec![player(8, 99)];
            if i == 20 {
                // Temp entity carrying an event number past EV_MAX_EVENTS (eType is 8 bits).
                ents.push(EntityState {
                    number: 9,
                    e_type: base + 150,
                    ..EntityState::default()
                });
                // A gap in entityType_t (`ET_LANDMINE_HINT` was removed).
                ents.push(EntityState {
                    number: 10,
                    e_type: 55,
                    ..EntityState::default()
                });
            }
            ents
        },
        &[(5, "zz_never_handled_command 1 2")],
        true,
    );
    let report = audit_demo_bytes(&bytes, &AuditOptions::new(PROFILE)).unwrap();
    println!("{}", report.render());
    assert!(report.parse_error.is_some(), "invalid svc op not reported");
    assert_eq!(report.records_played + 1, report.records_total);
    assert!(
        report.unknown_events.contains(&150),
        "{:?}",
        report.unknown_events
    );
    assert!(report.unknown_entity_types.contains(&55));
    assert!(report.unknown_weapons.contains(&99));
    assert!(report.unknown_configstrings.contains(&50));
    assert!(report.unknown_configstrings.contains(&16));
    assert!(
        report
            .unreferenced_server_commands
            .contains("zz_never_handled_command")
    );
    assert!(report.unknown_failures().len() >= 5);
    assert!(!report.coverage_gaps().is_empty());
}

fn demo_paths() -> Vec<PathBuf> {
    let Ok(list) = std::env::var("ETGOLD_AUDIT_DEMOS") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for part in std::env::split_paths(&list) {
        if part.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(&part)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("dm_84"))
                })
                .collect();
            files.sort();
            out.extend(files);
        } else if part.is_file() {
            out.push(part);
        }
    }
    out
}

/// Strict replay audit of real reference demos (acceptance: 2+ minute `etl.x86_64` + Omni-Bot
/// match with zero unknown svc ops / EV_* / entityType_t and zero unexpected missing assets).
#[test]
fn strict_audit_of_reference_demos() {
    let demos = demo_paths();
    let required = matches!(std::env::var("ETGOLD_REQUIRE_AUDIT").as_deref(), Ok("1"));
    if demos.is_empty() {
        assert!(
            !required,
            "ETGOLD_REQUIRE_AUDIT=1 but ETGOLD_AUDIT_DEMOS has no .dm_84 files"
        );
        eprintln!(
            "\n==================== SKIP strict_audit_of_reference_demos ====================\n  \
             set ETGOLD_AUDIT_DEMOS=<dir or .dm_84 list> (scripts/record_reference_demos.sh)\n\
             ===========================================================================\n"
        );
        return;
    }
    let mut opts = AuditOptions::new(PROFILE);
    opts.et_dir = Some(std::env::var("ETGOLD_ET_DIR").map_or_else(
        |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
        PathBuf::from,
    ));
    if let Ok(file) = std::env::var("ETGOLD_AUDIT_ALLOW_MISSING") {
        let text = std::fs::read_to_string(&file).expect("read ETGOLD_AUDIT_ALLOW_MISSING");
        opts.allow_missing = text
            .lines()
            .map(|l| {
                l.split('#')
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase()
            })
            .filter(|l| !l.is_empty())
            .collect();
    }
    let strict_coverage = matches!(
        std::env::var("ETGOLD_AUDIT_STRICT_COVERAGE").as_deref(),
        Ok("1")
    );
    let mut total_ms = 0;
    let mut problems = Vec::new();
    for demo in &demos {
        let report = audit_demo_file(demo, &opts).unwrap_or_else(|e| panic!("{e}"));
        println!("==== {} ====\n{}", demo.display(), report.render());
        assert!(
            report.asset_check_skipped.is_none(),
            "{}: asset check skipped: {:?}",
            demo.display(),
            report.asset_check_skipped
        );
        total_ms += report.duration_ms;
        for f in report.unknown_failures() {
            problems.push(format!("{}: {f}", demo.display()));
        }
        if strict_coverage {
            for g in report.coverage_gaps() {
                problems.push(format!("{}: {g}", demo.display()));
            }
        }
    }
    assert!(
        total_ms >= 120_000,
        "reference demos cover only {total_ms} ms (need a 2+ minute match)"
    );
    assert!(
        problems.is_empty(),
        "strict audit failures:\n{}",
        problems.join("\n")
    );
}
