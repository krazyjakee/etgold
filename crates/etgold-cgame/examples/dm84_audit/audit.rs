//! Strict `.dm_84` replay coverage audit (#112).
//!
//! Pushes a recorded demo headlessly through `etgold-net` (`DemoReader`) and the production
//! `etgold-cgame` runtime (`CGameRuntime` in demo-playback mode, one frame per snapshot) and
//! reports everything the client may silently drop:
//!
//! - **unknown** (strict failures): unparseable server messages / unknown `svc_*` opcodes (the
//!   reader truncates the demo there), wire `EV_*` / `entityType_t` / `weapon_t` /
//!   `meansOfDeath_t` values the server's game module ([`GameProfile`]) has no internal mapping
//!   for, configstring indices with no `CS_*` name, cgame errors or panics, and stock shader /
//!   model / sound / skin / character lookups that do not resolve in the user's pk3s.
//! - **coverage gaps** (`--strict-coverage` failures): server command heads and `ET_*` entity
//!   types that no source file in `etgold-cgame` / `etgold-client` / `etgold-net` references,
//!   and configstrings the cgame decoder leaves as `DecodedConfigstring::Other`.
//!
//! "Referenced" is a static source scan: a server command counts as handled when its head
//! appears as a quoted string literal (`"tinfo"`) and an entity type when its `ET_*` name
//! appears as an identifier, in non-test code (everything after a file's first `#[cfg(test)]`
//! line is ignored). This is deliberately conservative: it finds commands / types with *no*
//! handler at all, the `_ => {}` drops that hide unwired features.
//!
//! The game module is detected from the demo's gamestate exactly as the client does it
//! (`gamename`, else `fs_game`, with `mod_version` selecting that mod's numbering), so a demo
//! recorded on ETPro, Jaymod, silEnT, N!tmod, ETJump or No Quarter is checked against that
//! mod's tables at that version; the wire walk itself is
//! [`etgold_cgame::compat::SnapshotWalker`], the same code the live client's compat log runs.
//!
//! Shared by `examples/dm84_audit/main.rs` and `tests/dm84_audit.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use etgold_bsp::BspMap;
use etgold_cgame::compat::{SnapshotWalker, WireItem, WireWeapon, entity_type_name};
use etgold_cgame::{
    CGameAudioEvent, CGameFrameInput, CGameModule, CGameOutput, CGameRenderEvent, CGameRuntime,
    ClientEngineApi, ConfigstringDecoder, DecodedConfigstring, GameDialect, GameProfile,
    RecordingEngineApi, WireLayout,
};
use etgold_cvar::CmdArgs;
use etgold_net::{ClientEvent, DemoReader, ProtocolProfile, Snapshot, read_demo_messages};
use etgold_physics::ClipMap;
use etgold_vfs::{Vfs, VfsConfig};

/// Server commands consumed below the cgame (`CL_GetServerCommand`, `etgold_net`), never
/// expected as cgame handlers.
const ENGINE_COMMANDS: &[&str] = &["disconnect", "bcs0", "bcs1", "bcs2", "map_restart"];

/// Server commands handled above the cgame in `etgold-client` (UI, debriefing, music, fireteam
/// requests, stats panels). Kept in sync with `etgold-client/src/bridge/cgame_cmds.rs`.
const HOST_COMMANDS: &[&str] = &[
    "ws",
    "wstats",
    "gstats",
    "sgstats",
    "wbstats",
    "bstats",
    "bstatsb",
    "astats",
    "astatsb",
    "sc",
    "mu_start",
    "mu_play",
    "mu_stop",
    "mu_fade",
    "snd_fade",
    "rockandroll",
    "imws",
    "imwa",
    "impkd",
    "impkd0",
    "impkd1",
    "impkd2",
    "impkd3",
    "impt",
    "immaplist",
    "immaphistory",
    "imvotetally",
    "aftc",
    "aftj",
    "aft",
    "mvallies",
    "mvaxis",
    "mvnone",
    "mvsdk",
    "mvdel",
    "mvnew",
    "mvswap",
];

/// `(first index, count, name)` of every named configstring slot.
fn cs_table() -> Vec<(u16, u16, &'static str)> {
    use etgold_cgame::objectives::*;
    let mut t = vec![
        (CS_SERVERINFO, 1, "CS_SERVERINFO"),
        (CS_SYSTEMINFO, 1, "CS_SYSTEMINFO"),
        (CS_MUSIC, 1, "CS_MUSIC"),
        (CS_MESSAGE, 1, "CS_MESSAGE"),
        (CS_MOTD, 1, "CS_MOTD"),
        (CS_WARMUP, 1, "CS_WARMUP"),
        (CS_VOTE_TIME, 1, "CS_VOTE_TIME"),
        (CS_VOTE_STRING, 1, "CS_VOTE_STRING"),
        (CS_VOTE_YES, 1, "CS_VOTE_YES"),
        (CS_VOTE_NO, 1, "CS_VOTE_NO"),
        (CS_GAME_VERSION, 1, "CS_GAME_VERSION"),
        (CS_LEVEL_START_TIME, 1, "CS_LEVEL_START_TIME"),
        (CS_INTERMISSION, 1, "CS_INTERMISSION"),
        (CS_MULTI_INFO, 1, "CS_MULTI_INFO"),
        (CS_MULTI_MAPWINNER, 1, "CS_MULTI_MAPWINNER"),
        (CS_MULTI_OBJECTIVE, 1, "CS_MULTI_OBJECTIVE"),
        (CS_SCREENFADE, 1, "CS_SCREENFADE"),
        (CS_FOGVARS, 1, "CS_FOGVARS"),
        (CS_SKYBOXORG, 1, "CS_SKYBOXORG"),
        (CS_TARGETEFFECT, 1, "CS_TARGETEFFECT"),
        (CS_WOLFINFO, 1, "CS_WOLFINFO"),
        (CS_FIRSTBLOOD, 1, "CS_FIRSTBLOOD"),
        (CS_ROUNDSCORES1, 1, "CS_ROUNDSCORES1"),
        (CS_ROUNDSCORES2, 1, "CS_ROUNDSCORES2"),
        (CS_MAIN_AXIS_OBJECTIVE, 1, "CS_MAIN_AXIS_OBJECTIVE"),
        (CS_MAIN_ALLIES_OBJECTIVE, 1, "CS_MAIN_ALLIES_OBJECTIVE"),
        (CS_MUSIC_QUEUE, 1, "CS_MUSIC_QUEUE"),
        (CS_SCRIPT_MOVER_NAMES, 1, "CS_SCRIPT_MOVER_NAMES"),
        (CS_CONSTRUCTION_NAMES, 1, "CS_CONSTRUCTION_NAMES"),
        (CS_VERSIONINFO, 1, "CS_VERSIONINFO"),
        (CS_REINFSEEDS, 1, "CS_REINFSEEDS"),
        (CS_SERVERTOGGLES, 1, "CS_SERVERTOGGLES"),
        (CS_GLOBALFOGVARS, 1, "CS_GLOBALFOGVARS"),
        (CS_AXIS_MAPS_XP, 1, "CS_AXIS_MAPS_XP"),
        (CS_ALLIED_MAPS_XP, 1, "CS_ALLIED_MAPS_XP"),
        (CS_INTERMISSION_START_TIME, 1, "CS_INTERMISSION_START_TIME"),
        (CS_ENDGAME_STATS, 1, "CS_ENDGAME_STATS"),
        (CS_CHARGETIMES, 1, "CS_CHARGETIMES"),
        (CS_FILTERCAMS, 1, "CS_FILTERCAMS"),
        (CS_MODINFO, 1, "CS_MODINFO"),
        (CS_SVCVAR, 1, "CS_SVCVAR"),
        (CS_CONFIGNAME, 1, "CS_CONFIGNAME"),
        (CS_TEAMRESTRICTIONS, 1, "CS_TEAMRESTRICTIONS"),
        (CS_UPGRADERANGE, 1, "CS_UPGRADERANGE"),
        (CS_ETPRO_FORCECVAR, 1, "CS_ETPRO_FORCECVAR"),
        (CS_ETPRO_CLASSLIMITS, 1, "CS_ETPRO_CLASSLIMITS"),
        (CS_MODELS, MAX_MODELS, "CS_MODELS"),
        (CS_SOUNDS, MAX_SOUNDS, "CS_SOUNDS"),
        (CS_SHADERS, MAX_CS_SHADERS, "CS_SHADERS"),
        (CS_SHADERSTATE, 1, "CS_SHADERSTATE"),
        (CS_SKINS, MAX_CS_SKINS, "CS_SKINS"),
        (CS_CHARACTERS, MAX_CHARACTERS, "CS_CHARACTERS"),
        (CS_PLAYERS, MAX_CLIENTS, "CS_PLAYERS"),
        (
            CS_MULTI_SPAWNTARGETS,
            MAX_MULTI_SPAWNTARGETS,
            "CS_MULTI_SPAWNTARGETS",
        ),
        (CS_OID_TRIGGERS, MAX_OID_TRIGGERS, "CS_OID_TRIGGERS"),
        (CS_OID_DATA, MAX_OID_TRIGGERS, "CS_OID_DATA"),
        (CS_DLIGHTS, MAX_DLIGHT_CONFIGSTRINGS, "CS_DLIGHTS"),
        (CS_SPLINES, MAX_SPLINE_CONFIGSTRINGS, "CS_SPLINES"),
        (CS_TAGCONNECTS, MAX_TAGCONNECTS, "CS_TAGCONNECTS"),
        (CS_FIRETEAMS, MAX_FIRETEAMS, "CS_FIRETEAMS"),
        (CS_CUSTMOTD, MAX_MOTDLINES, "CS_CUSTMOTD"),
        (CS_STRINGS, MAX_CSSTRINGS, "CS_STRINGS"),
        (CS_CUSTOM_START, MAX_CUSTOM_CS, "CS_CUSTOM"),
        (CS_PLAYERS_EXT, MAX_CLIENTS, "CS_PLAYERS_EXT"),
    ];
    t.sort_by_key(|e| e.0);
    t
}

fn cs_name(table: &[(u16, u16, &'static str)], index: u16) -> Option<&'static str> {
    table
        .iter()
        .find(|(start, count, _)| index >= *start && index < start + count)
        .map(|(_, _, n)| *n)
}

/// Audit configuration.
#[derive(Debug, Clone)]
pub struct AuditOptions {
    /// Wire dialect of the demo (ignored when [`Self::auto_profile`] is `true`).
    pub profile: ProtocolProfile,
    /// Auto-detect the wire protocol profile from the demo's gamestate (`DemoReader::detect_profile`).
    pub auto_profile: bool,
    /// Game module whose tables the demo is checked against; `None` detects it from each
    /// gamestate like the client does.
    pub game: Option<GameProfile>,
    /// ET install for asset lookups and the BSP clipmap (`None` skips asset checks).
    pub et_dir: Option<PathBuf>,
    /// Lower-case asset paths known to be missing from stock data.
    pub allow_missing: BTreeSet<String>,
    /// Source trees scanned for handler references.
    pub source_roots: Vec<PathBuf>,
    /// Drive the cgame runtime (otherwise only the net layer and the tables are audited).
    pub run_cgame: bool,
    /// Print sample payloads / counts for unknown configstrings, events, weapons, and commands.
    pub dump_unknowns: bool,
}

impl AuditOptions {
    /// Defaults: fixed wire `profile`, cgame on, source roots of this workspace, no asset checks.
    pub fn new(profile: ProtocolProfile) -> Self {
        Self {
            profile,
            auto_profile: false,
            game: None,
            et_dir: None,
            allow_missing: BTreeSet::new(),
            source_roots: default_source_roots(),
            run_cgame: true,
            dump_unknowns: false,
        }
    }

    /// Auto-detect wire profile from the demo gamestate (`--profile auto`).
    pub fn auto() -> Self {
        Self {
            auto_profile: true,
            ..Self::new(ProtocolProfile::EtLegacy)
        }
    }
}

/// `etgold-cgame`, `etgold-client` and `etgold-net` sources of this workspace.
pub fn default_source_roots() -> Vec<PathBuf> {
    let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    [
        "crates/etgold-cgame/src",
        "crates/etgold-client/src",
        "crates/etgold-net/src",
    ]
    .iter()
    .map(|p| ws.join(p))
    .filter(|p| p.is_dir())
    .collect()
}

/// Concatenated non-test source text under `roots`.
pub fn load_sources(roots: &[PathBuf]) -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs")
                && let Ok(text) = std::fs::read_to_string(&p)
            {
                let end = text
                    .lines()
                    .scan(0usize, |off, line| {
                        let start = *off;
                        *off += line.len() + 1;
                        Some((start, line))
                    })
                    .find(|(_, l)| l.trim() == "#[cfg(test)]")
                    .map_or(text.len(), |(s, _)| s);
                out.push_str(&text[..end]);
                out.push('\n');
            }
        }
    }
    let mut out = String::new();
    for r in roots {
        walk(r, &mut out);
    }
    out
}

fn contains_ident(text: &str, ident: &str) -> bool {
    text.match_indices(ident).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + ident.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        boundary(before) && boundary(after)
    })
}

/// Strips everything starting from the first `#[cfg(test)]` line.
fn strip_test_module(src: &str) -> &str {
    let mut off = 0;
    for line in src.split_inclusive('\n') {
        if line.trim() == "#[cfg(test)]" {
            return &src[..off];
        }
        off += line.len();
    }
    src
}

/// Removes line comments, nested block comments, and string/char literal bodies from Rust source.
fn strip_comments_and_strings(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let mut depth = 0;
            while i < b.len() {
                if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    i += 2;
                } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            out.push(' ');
        } else if c == b'r'
            && (b.get(i + 1) == Some(&b'"') || b.get(i + 1) == Some(&b'#'))
            && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
        {
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&b'"') {
                out.push('r');
                i += 1;
                continue;
            }
            let mut k = j + 1;
            while k < b.len() {
                if b[k] == b'"'
                    && b[k + 1..]
                        .iter()
                        .take(hashes)
                        .filter(|&&h| h == b'#')
                        .count()
                        == hashes
                {
                    break;
                }
                k += 1;
            }
            out.push_str("\"\"");
            i = (k + 1 + hashes).min(b.len());
        } else if c == b'"' {
            let mut k = i + 1;
            while k < b.len() && b[k] != b'"' {
                if b[k] == b'\\' {
                    k += 1;
                }
                k += 1;
            }
            out.push_str("\"\"");
            i = (k + 1).min(b.len());
        } else if c == b'\'' {
            if b.get(i + 1) == Some(&b'\\') {
                let mut k = i + 3;
                while k < b.len() && b[k] != b'\'' {
                    k += 1;
                }
                out.push_str("' '");
                i = (k + 1).min(b.len());
            } else if b.get(i + 2) == Some(&b'\'') {
                out.push_str("' '");
                i = (i + 3).min(b.len());
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Extracts `EntityEvent::<Variant>` variant names from a match arm pattern (ignoring any `if` guard).
fn extract_entity_event_variants(pattern: &str) -> Vec<String> {
    // Strip top-level `if <guard>` suffix if present.
    let mut paren = 0i32;
    let mut pat_end = pattern.len();
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'i' if paren == 0
                && bytes.get(i + 1) == Some(&b'f')
                && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
                && bytes
                    .get(i + 2)
                    .is_some_and(|c| !(c.is_ascii_alphanumeric() || *c == b'_')) =>
            {
                pat_end = i;
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let pat = &pattern[..pat_end];
    let needle = "EntityEvent::";
    let mut variants = Vec::new();
    for (idx, _) in pat.match_indices(needle) {
        if idx > 0 {
            let prev = pat.as_bytes()[idx - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                continue;
            }
        }
        let rest = &pat[idx + needle.len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() && name.chars().next().is_some_and(char::is_uppercase) {
            variants.push(name);
        }
    }
    variants
}

/// Statically scans non-test Rust source (e.g. `crates/etgold-cgame/src/events.rs`) for
/// `EntityEvent::*` match arms whose body is an empty no-op (`{}` or `()`) and that have no
/// non-empty handler arm elsewhere in the file.
///
/// `EntityEvent::None` (`EV_NONE`), `EntityEvent::Unknown` (caught separately by
/// [`AuditReport::unknown_events`]), `EntityEvent::MortarImpact` / `EntityEvent::MortarMiss`
/// (HUD-only mortar markers whose blast/sound arrive via `EV_MISSILE_MISS`, `#406`), and
/// `EntityEvent::BodyDp` / `EntityEvent::LoseHat` / `EntityEvent::OilSlickRemove` /
/// `EntityEvent::Pain` (handled outside `EventDispatcher` or silent/VFX-free in ET:Legacy
/// `cg_event.c`) are exempt.
pub fn scan_noop_entity_events(src: &str) -> BTreeSet<String> {
    let code = strip_comments_and_strings(strip_test_module(src));
    let bytes = code.as_bytes();
    let mut handled = BTreeSet::new();
    let mut noop = BTreeSet::new();

    for (arrow, _) in code.match_indices("=>") {
        // Scan backwards to find the start of the match arm pattern.
        let mut pat_start = arrow;
        let mut paren = 0i32;
        while pat_start > 0 {
            let ch = bytes[pat_start - 1];
            match ch {
                b')' => paren += 1,
                b'(' => paren -= 1,
                b'{' | b'}' | b';' => break,
                b',' if paren == 0 => break,
                _ => {}
            }
            pat_start -= 1;
        }
        let variants = extract_entity_event_variants(&code[pat_start..arrow]);
        if variants.is_empty() {
            continue;
        }

        // Inspect the arm body immediately after `=>`.
        let after = code[arrow + 2..].trim_start();
        let is_noop = if let Some(rest) = after.strip_prefix('{') {
            let mut depth = 1i32;
            let mut close = None;
            for (k, ch) in rest.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            close.is_some_and(|end| rest[..end].trim().is_empty())
        } else if let Some(rest) = after.strip_prefix("()") {
            let next = rest.trim_start().as_bytes().first().copied();
            matches!(next, None | Some(b',' | b'}'))
        } else {
            false
        };

        for v in variants {
            if is_noop {
                noop.insert(v);
            } else {
                handled.insert(v);
            }
        }
    }

    noop.into_iter()
        .filter(|v| {
            !matches!(
                v.as_str(),
                "None"
                    | "Unknown"
                    | "MortarImpact"
                    | "MortarMiss"
                    | "BodyDp"
                    | "LoseHat"
                    | "OilSlickRemove"
                    | "Pain"
            ) && !handled.contains(v)
        })
        .collect()
}

/// Audit results.
#[derive(Debug, Default, Clone)]
pub struct AuditReport {
    /// Wire protocol profile used to parse the demo (`Et260b` / `EtLegacy` / `EtGoldNative`).
    pub wire_profile: ProtocolProfile,
    /// Game module the wire values were checked against (of the last gamestate).
    pub game: GameProfile,
    /// Revision of that module's numbering, from `mod_version`.
    pub layout: WireLayout,
    /// `CS_SERVERINFO` `gamename` / `mod_version` and `CS_SYSTEMINFO` `fs_game`.
    pub gamename: String,
    pub fs_game: String,
    pub mod_version: String,
    pub map: String,
    pub duration_ms: i32,
    pub records_total: usize,
    pub records_played: usize,
    /// Set when a message failed to parse (unknown `svc_*` opcode or corrupt bitstream).
    pub parse_error: Option<String>,
    pub svc: BTreeMap<&'static str, usize>,
    pub invalid_snapshots: usize,
    pub server_commands: BTreeMap<String, usize>,
    pub unreferenced_server_commands: BTreeSet<String>,
    pub configstrings: BTreeMap<&'static str, usize>,
    pub unhandled_configstrings: BTreeMap<&'static str, usize>,
    pub unknown_configstrings: BTreeSet<u16>,
    pub entity_types: BTreeMap<&'static str, usize>,
    pub unknown_entity_types: BTreeSet<i32>,
    pub unreferenced_entity_types: BTreeSet<&'static str>,
    pub events: BTreeMap<&'static str, usize>,
    pub unknown_events: BTreeSet<i32>,
    /// `EntityEvent::*` variants matched into empty `{}` / `()` no-op arms in `events.rs`.
    pub noop_entity_events: BTreeSet<String>,
    pub weapons: BTreeMap<&'static str, usize>,
    /// Mod weapons by internal slot (`WP_MOD_*` / `WP_NQ_*`).
    pub mod_weapons: BTreeMap<i32, usize>,
    pub unknown_weapons: BTreeSet<i32>,
    pub unknown_means_of_death: BTreeSet<i32>,
    pub render_events: BTreeMap<String, usize>,
    pub audio_events: BTreeMap<String, usize>,
    pub vfx: BTreeMap<String, usize>,
    pub decals: BTreeMap<String, usize>,
    pub cgame_errors: Vec<String>,
    pub assets_checked: usize,
    pub missing_assets: BTreeSet<String>,
    pub allowed_missing_assets: BTreeSet<String>,
    pub asset_check_skipped: Option<String>,
    /// Suspected silent enum-shift or distribution anomalies (e.g. zero footsteps with frequent
    /// rare events over a long match).
    pub anomalies: Vec<String>,
    /// Sample payloads and occurrence counts collected for `--dump-unknowns`.
    pub unknown_configstring_samples: BTreeMap<u16, String>,
    pub unhandled_command_samples: BTreeMap<String, String>,
    pub unknown_event_counts: BTreeMap<i32, usize>,
    pub unknown_weapon_counts: BTreeMap<i32, usize>,
    pub unknown_entity_type_counts: BTreeMap<i32, usize>,
    pub unknown_mod_counts: BTreeMap<i32, usize>,
    pub dump_unknowns: bool,
}

impl AuditReport {
    /// Strict failures (`--strict`).
    pub fn unknown_failures(&self) -> Vec<String> {
        let mut f = Vec::new();
        if let Some(e) = &self.parse_error {
            f.push(format!("unknown svc op / unparseable message: {e}"));
        }
        if !self.unknown_events.is_empty() {
            f.push(format!(
                "unknown EV_* values (wire): {:?}",
                self.unknown_events
            ));
        }
        if !self.noop_entity_events.is_empty() {
            f.push(format!(
                "dropped no-op EntityEvent arms in events.rs: {:?}",
                self.noop_entity_events
            ));
        }
        if !self.unknown_entity_types.is_empty() {
            f.push(format!(
                "unknown entityType_t values (wire): {:?}",
                self.unknown_entity_types
            ));
        }
        if !self.unknown_weapons.is_empty() {
            f.push(format!(
                "unknown weapon_t values (wire): {:?}",
                self.unknown_weapons
            ));
        }
        if !self.unknown_means_of_death.is_empty() {
            f.push(format!(
                "unknown meansOfDeath_t values (wire): {:?}",
                self.unknown_means_of_death
            ));
        }
        if !self.unknown_configstrings.is_empty() {
            f.push(format!(
                "configstring indices with no CS_* slot: {:?}",
                self.unknown_configstrings
            ));
        }
        if !self.cgame_errors.is_empty() {
            f.push(format!(
                "{} cgame errors / panics, first: {:?}",
                self.cgame_errors.len(),
                &self.cgame_errors[..self.cgame_errors.len().min(5)]
            ));
        }
        if !self.missing_assets.is_empty() {
            f.push(format!(
                "{} missing stock assets: {:?}",
                self.missing_assets.len(),
                self.missing_assets
            ));
        }
        f
    }

    /// Coverage gaps (`--strict-coverage`).
    pub fn coverage_gaps(&self) -> Vec<String> {
        let mut g = Vec::new();
        if !self.unreferenced_server_commands.is_empty() {
            g.push(format!(
                "server commands with no handler literal: {:?}",
                self.unreferenced_server_commands
            ));
        }
        if !self.unreferenced_entity_types.is_empty() {
            g.push(format!(
                "entity types never referenced by name: {:?}",
                self.unreferenced_entity_types
            ));
        }
        if !self.unhandled_configstrings.is_empty() {
            g.push(format!(
                "configstrings decoded as Other: {:?}",
                self.unhandled_configstrings
            ));
        }
        g
    }

    /// Plain-text report.
    pub fn render(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "wire={:?} game={} gamename={:?} fs_game={:?} mod_version={:?} numbering={:?}",
            self.wire_profile,
            self.game.canonical_name(),
            self.gamename,
            self.fs_game,
            self.mod_version,
            GameDialect::new(self.game, self.layout)
                .layout_label()
                .unwrap_or("only one known")
        );
        let _ = writeln!(
            s,
            "map={} duration={}s records={}/{} invalid_snapshots={}",
            self.map,
            self.duration_ms / 1000,
            self.records_played,
            self.records_total,
            self.invalid_snapshots
        );
        let _ = writeln!(s, "svc: {:?}", self.svc);
        let _ = writeln!(s, "server commands: {:?}", self.server_commands);
        let _ = writeln!(s, "configstrings: {:?}", self.configstrings);
        let _ = writeln!(s, "entity types: {:?}", self.entity_types);
        let _ = writeln!(s, "events: {:?}", self.events);
        let _ = writeln!(s, "weapons: {:?}", self.weapons);
        let _ = writeln!(s, "mod weapons (internal slot): {:?}", self.mod_weapons);
        let _ = writeln!(s, "cgame render: {:?}", self.render_events);
        let _ = writeln!(s, "cgame audio: {:?}", self.audio_events);
        let _ = writeln!(s, "cgame vfx: {:?}", self.vfx);
        let _ = writeln!(s, "cgame decals: {:?}", self.decals);
        match &self.asset_check_skipped {
            Some(why) => {
                let _ = writeln!(s, "assets: NOT CHECKED ({why})");
            }
            None => {
                let _ = writeln!(
                    s,
                    "assets: checked={} missing={} allowlisted={}",
                    self.assets_checked,
                    self.missing_assets.len(),
                    self.allowed_missing_assets.len()
                );
            }
        }
        let fails = self.unknown_failures();
        let _ = writeln!(s, "UNKNOWN ({}):", fails.len());
        for f in &fails {
            let _ = writeln!(s, "  - {f}");
        }
        let gaps = self.coverage_gaps();
        let _ = writeln!(s, "COVERAGE GAPS ({}):", gaps.len());
        for g in &gaps {
            let _ = writeln!(s, "  - {g}");
        }
        if !self.anomalies.is_empty() {
            let _ = writeln!(s, "ANOMALIES ({}):", self.anomalies.len());
            for a in &self.anomalies {
                let _ = writeln!(s, "  - {a}");
            }
        }
        if self.dump_unknowns {
            let _ = writeln!(s, "UNKNOWN SAMPLES:");
            if !self.unknown_configstring_samples.is_empty() {
                for (idx, val) in &self.unknown_configstring_samples {
                    let preview: String = val.chars().take(120).collect();
                    let _ = writeln!(s, "  CS[{idx}] = {preview:?}");
                }
            }
            if !self.unknown_event_counts.is_empty() {
                let _ = writeln!(
                    s,
                    "  unknown events (wire -> count): {:?}",
                    self.unknown_event_counts
                );
            }
            if !self.unknown_weapon_counts.is_empty() {
                let _ = writeln!(
                    s,
                    "  unknown weapons (wire -> count): {:?}",
                    self.unknown_weapon_counts
                );
            }
            if !self.unknown_entity_type_counts.is_empty() {
                let _ = writeln!(
                    s,
                    "  unknown entity types (wire -> count): {:?}",
                    self.unknown_entity_type_counts
                );
            }
            if !self.unknown_mod_counts.is_empty() {
                let _ = writeln!(
                    s,
                    "  unknown MODs (wire -> count): {:?}",
                    self.unknown_mod_counts
                );
            }
            for head in &self.unreferenced_server_commands {
                if let Some(sample) = self.unhandled_command_samples.get(head) {
                    let preview: String = sample.chars().take(120).collect();
                    let _ = writeln!(s, "  cmd[{head}] = {preview:?}");
                }
            }
        }
        s
    }
}

/// Lazily mounted VFS plus shader-script names for asset lookups.
struct Assets {
    vfs: Vfs,
    shader_names: Option<BTreeSet<String>>,
}

impl Assets {
    fn shader_names(&mut self) -> &BTreeSet<String> {
        let vfs = &self.vfs;
        self.shader_names.get_or_insert_with(|| {
            let mut names = BTreeSet::new();
            for file in vfs
                .list_files("scripts", Some("shader"))
                .unwrap_or_default()
            {
                let Ok(text) = vfs.read_string(&file) else {
                    continue;
                };
                let mut depth = 0i32;
                let mut prev: Option<String> = None;
                for line in text.lines() {
                    let line = line.split("//").next().unwrap_or_default();
                    for tok in line.split_whitespace() {
                        match tok {
                            "{" => {
                                if depth == 0
                                    && let Some(name) = prev.take()
                                {
                                    names.insert(name.to_ascii_lowercase());
                                }
                                depth += 1;
                            }
                            "}" => depth = (depth - 1).max(0),
                            t => prev = Some(t.to_owned()),
                        }
                    }
                }
            }
            names
        })
    }

    fn any_exists(&self, base: &str, exts: &[&str]) -> bool {
        exts.iter().any(|e| self.vfs.exists(&format!("{base}.{e}")))
    }

    /// `Some(true/false)` for checkable paths, `None` for skipped ones.
    fn lookup(&mut self, kind: &str, raw: &str) -> Option<bool> {
        let path = raw
            .trim()
            .trim_start_matches(['/', '\\'])
            .replace('\\', "/")
            .to_ascii_lowercase();
        if path.is_empty() || path.starts_with('*') || path.starts_with('$') {
            return None;
        }
        let (base, ext) = match path.rsplit_once('.') {
            Some((b, e)) if !e.contains('/') => (b.to_owned(), Some(e.to_owned())),
            _ => (path.clone(), None),
        };
        let found = match (kind, ext.as_deref()) {
            ("shader", _) => {
                self.shader_names().contains(&path)
                    || self.any_exists(&base, &["tga", "jpg"])
                    || self.vfs.exists(&path)
            }
            (_, Some("md3" | "mdc")) => self.any_exists(&base, &["md3", "mdc"]),
            (_, Some("wav" | "ogg")) => self.any_exists(&base, &["wav", "ogg"]),
            (_, Some("tga" | "jpg")) => self.any_exists(&base, &["tga", "jpg"]),
            (_, Some(_)) => self.vfs.exists(&path),
            // Sound scripts / model names without an extension are not file lookups.
            (_, None) => return None,
        };
        Some(found)
    }
}

/// Audit one `.dm_84` file.
pub fn audit_demo_file(path: &Path, opts: &AuditOptions) -> Result<AuditReport, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    audit_demo_bytes(&bytes, opts)
}

fn count<K: Ord>(map: &mut BTreeMap<K, usize>, key: K) {
    *map.entry(key).or_default() += 1;
}

fn variant_name(debug: &str) -> String {
    debug
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .next()
        .unwrap_or_default()
        .to_owned()
}

struct Auditor<'a> {
    opts: &'a AuditOptions,
    report: AuditReport,
    cs_table: Vec<(u16, u16, &'static str)>,
    sources: String,
    runtime: CGameRuntime,
    engine: RecordingEngineApi,
    assets: Option<Assets>,
    fs_game: Option<String>,
    asset_refs: BTreeSet<(&'static str, String)>,
    /// Game module of the current gamestate, and the revision of its numbering.
    game: GameProfile,
    layout: WireLayout,
    walker: SnapshotWalker,
    /// Internal `entityType_t` values seen.
    seen_entity_types: BTreeSet<i32>,
    seen_commands: BTreeSet<String>,
    command_samples: BTreeMap<String, String>,
    wire_profile: ProtocolProfile,
}

impl Auditor<'_> {
    fn cgame<T>(
        &mut self,
        what: &str,
        f: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Option<T> {
        if !self.opts.run_cgame {
            return None;
        }
        match catch_unwind(AssertUnwindSafe(|| f(self))) {
            Ok(Ok(v)) => Some(v),
            Ok(Err(e)) => {
                self.report.cgame_errors.push(format!("{what}: {e}"));
                None
            }
            Err(panic) => {
                let msg = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_default();
                self.report
                    .cgame_errors
                    .push(format!("{what}: PANIC {msg}"));
                None
            }
        }
    }

    fn configstring(&mut self, index: u16, value: &str) {
        let Some(name) = cs_name(&self.cs_table, index) else {
            self.report.unknown_configstrings.insert(index);
            self.report
                .unknown_configstring_samples
                .entry(index)
                .or_insert_with(|| value.to_owned());
            return;
        };
        count(&mut self.report.configstrings, name);
        if matches!(
            ConfigstringDecoder::decode(index, value),
            DecodedConfigstring::Other { .. }
        ) && !value.is_empty()
        {
            count(&mut self.report.unhandled_configstrings, name);
        }
        let kind = match name {
            "CS_MODELS" => "model",
            "CS_SOUNDS" => "sound",
            "CS_SHADERS" => "shader",
            "CS_SKINS" => "skin",
            "CS_CHARACTERS" => "character",
            _ => return,
        };
        if !value.is_empty() {
            self.asset_refs.insert((kind, value.to_owned()));
        }
    }

    fn mount_assets(&mut self, fs_game: &str) {
        if self.fs_game.as_deref() == Some(fs_game) {
            return;
        }
        self.fs_game = Some(fs_game.to_owned());
        let Some(et_dir) = &self.opts.et_dir else {
            self.report.asset_check_skipped =
                Some("no ET install (--et-dir / ETGOLD_ET_DIR)".into());
            return;
        };
        match Vfs::mount(VfsConfig::new(et_dir, et_dir, fs_game)) {
            Ok(vfs) => {
                // Like the client (`audio::runtime::load_weapon_scripts`): the mounted
                // `weapons/*.weap` sounds replace the stock fallbacks, so only paths the
                // client really requests are checked.
                self.runtime
                    .load_weapon_scripts(|path| vfs.read_string(path).ok());
                self.assets = Some(Assets {
                    vfs,
                    shader_names: None,
                });
            }
            Err(e) => {
                self.report.asset_check_skipped =
                    Some(format!("mount {} ({fs_game}): {e}", et_dir.display()));
            }
        }
    }

    fn gamestate(&mut self, gs: &etgold_net::Gamestate) {
        count(&mut self.report.svc, "svc_gamestate");
        for (idx, val) in &gs.configstrings {
            self.configstring(*idx, val);
        }
        let sys = gs.system_info();
        let server = gs.server_info();
        let gamename = server.get("gamename").unwrap_or_default().trim().to_owned();
        let wire_fs_game = sys.get("fs_game").unwrap_or_default().trim().to_owned();
        let native = sys
            .get("etgold_profile")
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("native"));
        self.game = match self.opts.game {
            Some(game) => game,
            None if native => GameProfile::Legacy,
            // A gamestate that names no game module (synthetic demos): the wire dialect's base.
            None if gamename.is_empty() && wire_fs_game.is_empty() => match self.wire_profile {
                ProtocolProfile::Et260b => GameProfile::Etmain,
                ProtocolProfile::EtLegacy | ProtocolProfile::EtGoldNative => GameProfile::Legacy,
            },
            None => GameProfile::detect(Some(gamename.as_str()), Some(wire_fs_game.as_str())),
        };
        self.report.game = self.game;
        self.report.mod_version = server.get("mod_version").unwrap_or_default().to_owned();
        self.layout = WireLayout::for_version(self.game, Some(self.report.mod_version.as_str()));
        self.report.layout = self.layout;
        self.report.gamename = gamename;
        let fs_game = if wire_fs_game.is_empty() {
            "etmain".to_owned()
        } else {
            wire_fs_game.clone()
        };
        self.report.fs_game = wire_fs_game;
        self.mount_assets(&fs_game);
        let map = server.get("mapname").unwrap_or_default().to_owned();
        let clipmap = self
            .assets
            .as_ref()
            .and_then(|a| BspMap::load_from_vfs(&a.vfs, &map).ok())
            .map(|bsp| ClipMap::from_bsp(&bsp));
        if self.assets.is_some() && clipmap.is_none() {
            self.report
                .missing_assets
                .insert(format!("bsp maps/{map}.bsp"));
        }
        self.engine.clipmap = clipmap.unwrap_or_else(ClipMap::empty);
        self.engine
            .set_cvar("pmove_fixed", sys.get("pmove_fixed").unwrap_or("0"));
        self.engine
            .set_cvar("pmove_msec", sys.get("pmove_msec").unwrap_or("8"));
        self.engine.configstrings = gs.configstrings.clone();
        self.report.map = map;
        self.walker.reset();
        let gs = gs.clone();
        self.cgame("gamestate", |a| {
            a.runtime.init(&mut a.engine).map_err(|e| e.to_string())?;
            a.runtime.set_demo_playback(true);
            a.runtime.on_gamestate(&gs).map_err(|e| e.to_string())
        });
    }

    fn server_command(&mut self, command: &str) {
        count(&mut self.report.svc, "svc_serverCommand");
        let args = CmdArgs::tokenize(command);
        let head = args.argv(0).to_owned();
        if head.is_empty() {
            return;
        }
        if head == "cs"
            && let Ok(idx) = args.argv(1).parse::<u16>()
        {
            self.configstring(idx, &args.args_from(2));
        }
        count(&mut self.report.server_commands, head.clone());
        self.command_samples
            .entry(head.clone())
            .or_insert_with(|| command.to_owned());
        self.seen_commands.insert(head);
        let command = command.to_owned();
        if let Some(out) = self.cgame("server command", |a| {
            a.runtime
                .on_server_command(&command)
                .map_err(|e| format!("{command:?}: {e}"))
        }) {
            self.output(&out);
        }
    }

    /// One wire value of a snapshot, as [`SnapshotWalker`] classified it for [`Self::game`].
    fn wire_item(&mut self, item: WireItem) {
        match item {
            WireItem::Event { wire, decoded } => match decoded.reference_name() {
                Some(name) => count(&mut self.report.events, name),
                None => {
                    self.report.unknown_events.insert(wire);
                    count(&mut self.report.unknown_event_counts, wire);
                }
            },
            WireItem::Weapon { wire, class } => match class {
                WireWeapon::Known(id) => count(&mut self.report.weapons, id.reference_name()),
                WireWeapon::ModSlot(slot) => count(&mut self.report.mod_weapons, slot),
                WireWeapon::Unmapped => {
                    self.report.unknown_weapons.insert(wire);
                    count(&mut self.report.unknown_weapon_counts, wire);
                }
            },
            WireItem::EntityType { wire, name } => match name {
                Some(name) => {
                    count(&mut self.report.entity_types, name);
                    self.seen_entity_types.insert(
                        GameDialect::new(self.game, self.layout).entity_type_from_wire(wire),
                    );
                }
                None => {
                    self.report.unknown_entity_types.insert(wire);
                    count(&mut self.report.unknown_entity_type_counts, wire);
                }
            },
            WireItem::MeansOfDeath { wire, internal } => {
                if internal.is_none() {
                    self.report.unknown_means_of_death.insert(wire);
                    count(&mut self.report.unknown_mod_counts, wire);
                }
            }
        }
    }

    fn snapshot(&mut self, snap: Arc<Snapshot>) {
        count(&mut self.report.svc, "svc_snapshot");
        if !snap.valid {
            self.report.invalid_snapshots += 1;
            return;
        }
        let game = GameDialect::new(self.game, self.layout);
        let mut walker = std::mem::take(&mut self.walker);
        walker.walk(&snap, game, |item| self.wire_item(item));
        self.walker = walker;
        let time = snap.server_time;
        if let Some(out) = self.cgame("snapshot", |a| {
            a.runtime.on_snapshot(snap).map_err(|e| e.to_string())?;
            a.engine.time_ms = time;
            let input = CGameFrameInput {
                cg_time_ms: time,
                ..CGameFrameInput::default()
            };
            let out = a
                .runtime
                .frame(&mut a.engine, input)
                .map_err(|e| e.to_string());
            a.engine.submitted_outputs.clear();
            a.engine.sent_commands.clear();
            out
        }) {
            self.output(&out);
        }
    }

    fn output(&mut self, out: &CGameOutput) {
        // Variant names come from `Debug` so new variants are counted without code changes.
        for r in &out.render {
            match r {
                CGameRenderEvent::EntitySync {
                    model_path: Some(p),
                    ..
                }
                | CGameRenderEvent::ViewModelUpdate { model_path: p, .. } => {
                    self.asset_refs.insert(("model", p.to_string()));
                }
                _ => {}
            }
            count(
                &mut self.report.render_events,
                variant_name(&format!("{r:?}")),
            );
        }
        for a in &out.audio {
            match a {
                CGameAudioEvent::Spatial { sound_path, .. }
                | CGameAudioEvent::Global { sound_path, .. }
                | CGameAudioEvent::Looping { sound_path, .. }
                | CGameAudioEvent::ChannelSound { sound_path, .. }
                    if !sound_path.is_empty() =>
                {
                    self.asset_refs.insert(("sound", sound_path.to_string()));
                }
                _ => {}
            }
            count(
                &mut self.report.audio_events,
                variant_name(&format!("{a:?}")),
            );
        }
        for v in &out.vfx {
            count(&mut self.report.vfx, variant_name(&format!("{:?}", v.kind)));
        }
        for d in &out.decals {
            count(
                &mut self.report.decals,
                variant_name(&format!("{:?}", d.kind)),
            );
        }
        for r in &out.shader_remaps {
            self.asset_refs.insert(("shader", r.new_shader.clone()));
        }
    }

    fn finish(mut self) -> AuditReport {
        // Handler references: when cgame ran, use the runtime's actual unhandled command log so
        // short command names (`b`, `c`, `tc`) never hide behind unrelated string literals in
        // other source files.
        if self.opts.run_cgame {
            for head in self.runtime.compat.unhandled_server_commands.keys() {
                if ENGINE_COMMANDS.contains(&head.as_str())
                    || HOST_COMMANDS.contains(&head.as_str())
                {
                    continue;
                }
                if let Some(sample) = self.command_samples.get(head) {
                    self.report
                        .unhandled_command_samples
                        .insert(head.clone(), sample.clone());
                }
                self.report
                    .unreferenced_server_commands
                    .insert(head.clone());
            }
        } else {
            for head in &self.seen_commands {
                if ENGINE_COMMANDS.contains(&head.as_str())
                    || HOST_COMMANDS.contains(&head.as_str())
                {
                    continue;
                }
                if !self.sources.contains(&format!("\"{head}\"")) {
                    if let Some(sample) = self.command_samples.get(head) {
                        self.report
                            .unhandled_command_samples
                            .insert(head.clone(), sample.clone());
                    }
                    self.report
                        .unreferenced_server_commands
                        .insert(head.clone());
                }
            }
        }
        // Detect silent event-enum permutations / shifts over long demos.
        let snapshots = self.report.svc.get("svc_snapshot").copied().unwrap_or(0);
        let footsteps = self.report.events.get("EV_FOOTSTEP").copied().unwrap_or(0);
        if snapshots >= 1000 && footsteps == 0 {
            const RARE_EVENTS: &[&str] = &[
                "EV_DISGUISE_SOUND",
                "EV_CONCUSSIVE",
                "EV_POPUPBOOK",
                "EV_GIVEPAGE",
                "EV_SPIT_HIT",
                "EV_SPIT_MISS",
                "EV_FLAKGUN1",
                "EV_FLAKGUN2",
                "EV_FLAKGUN3",
                "EV_FLAKGUN4",
            ];
            let hot_rare: Vec<(&str, usize)> = RARE_EVENTS
                .iter()
                .filter_map(|&name| {
                    self.report
                        .events
                        .get(name)
                        .copied()
                        .filter(|&n| n > 100)
                        .map(|n| (name, n))
                })
                .collect();
            if !hot_rare.is_empty() {
                self.report.anomalies.push(format!(
                    "suspected event enum shift: 0 EV_FOOTSTEP across {snapshots} snapshots while rare events fired frequently: {hot_rare:?}"
                ));
            }
        }
        for t in &self.seen_entity_types {
            if let Some(name) = entity_type_name(*t)
                && !contains_ident(&self.sources, name)
            {
                self.report.unreferenced_entity_types.insert(name);
            }
        }
        // Static scan of `events.rs` for dropped no-op `EntityEvent::* => {}` arms (#133).
        for root in &self.opts.source_roots {
            let events_rs = root.join("events.rs");
            if events_rs.is_file()
                && let Ok(text) = std::fs::read_to_string(&events_rs)
            {
                self.report
                    .noop_entity_events
                    .extend(scan_noop_entity_events(&text));
            }
        }
        // Asset lookups.
        if let Some(assets) = self.assets.as_mut() {
            for (kind, path) in &self.asset_refs {
                if let Some(found) = assets.lookup(kind, path) {
                    self.report.assets_checked += 1;
                    if !found {
                        let key = path.trim().to_ascii_lowercase();
                        if self.opts.allow_missing.contains(&key) {
                            self.report
                                .allowed_missing_assets
                                .insert(format!("{kind} {path}"));
                        } else {
                            self.report.missing_assets.insert(format!("{kind} {path}"));
                        }
                    }
                }
            }
        } else if self.report.asset_check_skipped.is_none() {
            self.report.asset_check_skipped = Some("no gamestate".into());
        }
        self.report
    }
}

/// Audit demo bytes.
pub fn audit_demo_bytes(bytes: &[u8], opts: &AuditOptions) -> Result<AuditReport, String> {
    let records = read_demo_messages(bytes);
    let records_total = records.len();
    let wire_profile = if opts.auto_profile {
        DemoReader::detect_profile(&records)
    } else {
        opts.profile
    };
    let mut reader = DemoReader::from_records(records, wire_profile, 2)
        .map_err(|e| format!("demo unreadable: {e}"))?;
    let info = reader.info().clone();
    let mut a = Auditor {
        opts,
        report: AuditReport {
            wire_profile,
            records_total,
            records_played: info.messages,
            duration_ms: info.duration_ms(),
            dump_unknowns: opts.dump_unknowns,
            ..AuditReport::default()
        },
        cs_table: cs_table(),
        sources: load_sources(&opts.source_roots),
        runtime: CGameRuntime::default(),
        engine: RecordingEngineApi::default(),
        assets: None,
        fs_game: None,
        asset_refs: BTreeSet::new(),
        game: GameProfile::default(),
        layout: WireLayout::default(),
        walker: SnapshotWalker::default(),
        seen_entity_types: BTreeSet::new(),
        seen_commands: BTreeSet::new(),
        command_samples: BTreeMap::new(),
        wire_profile,
    };
    if info.messages < records_total {
        a.report.parse_error = Some(format!(
            "message {} of {records_total} failed to parse; the reader truncated the demo there",
            info.messages + 1
        ));
    }
    loop {
        let events = match reader.read_message() {
            Ok(Some(events)) => events,
            Ok(None) => break,
            Err(e) => {
                a.report.parse_error.get_or_insert(format!("read: {e}"));
                break;
            }
        };
        for ev in events {
            match ev {
                ClientEvent::Gamestate(gs) => a.gamestate(&gs),
                ClientEvent::ServerCommand { command, .. } => a.server_command(&command),
                ClientEvent::Snapshot(snap) => a.snapshot(snap),
                ClientEvent::Download(_) => count(&mut a.report.svc, "svc_download"),
                _ => count(&mut a.report.svc, "other"),
            }
        }
    }
    Ok(a.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_events_rs_has_no_noop_entity_event_arms() {
        let events_rs = default_source_roots()
            .into_iter()
            .map(|r| r.join("events.rs"))
            .find(|p| p.is_file())
            .expect("crates/etgold-cgame/src/events.rs should exist");
        let text = std::fs::read_to_string(&events_rs).expect("read events.rs");
        let noops = scan_noop_entity_events(&text);
        assert!(
            noops.is_empty(),
            "events.rs must not contain dropped no-op EntityEvent arms: {noops:?}"
        );
    }

    #[test]
    fn synthetic_noop_entity_event_arm_is_flagged() {
        let synthetic = r#"
fn note_entity_event(ev: EntityEvent) {
    match ev {
        EntityEvent::Shake => { record_shake(); }
        _ => {}
    }
}

fn emit_event(ev: EntityEvent) {
    match ev {
        EntityEvent::None => {}
        EntityEvent::FireWeapon => { emit_fire(); }
        EntityEvent::Shake => {
            // handled in note_entity_event
        }
        EntityEvent::Foo => {}
        EntityEvent::Bar | EntityEvent::Baz => { /* silently dropped */ }
        EntityEvent::Qux => (),
        EntityEvent::Unknown(_) => {}
    }
}

#[cfg(test)]
mod tests {
    fn ignore_in_tests(ev: EntityEvent) {
        match ev {
            EntityEvent::TestOnly => {}
            _ => {}
        }
    }
}
"#;
        let noops = scan_noop_entity_events(synthetic);
        assert_eq!(
            noops,
            BTreeSet::from([
                "Bar".to_owned(),
                "Baz".to_owned(),
                "Foo".to_owned(),
                "Qux".to_owned(),
            ])
        );

        let report = AuditReport {
            noop_entity_events: noops,
            ..AuditReport::default()
        };
        let failures = report.unknown_failures();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("Foo"), "failure: {}", failures[0]);
    }
}
