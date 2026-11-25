//! Strict `.dm_84` replay coverage audit (#112).
//!
//! Pushes a recorded demo headlessly through `etgold-net` (`DemoReader`) and the production
//! `etgold-cgame` runtime (`CGameRuntime` in demo-playback mode, one frame per snapshot) and
//! reports everything the client may silently drop:
//!
//! - **unknown** (strict failures): unparseable server messages / unknown `svc_*` opcodes (the
//!   reader truncates the demo there), `EV_*` / `entityType_t` / `weapon_t` values outside the
//!   reference tables, configstring indices with no `CS_*` name, cgame errors or panics, and stock
//!   shader / model / sound / skin / character lookups that do not resolve in the user's pk3s.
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
//! Shared by `examples/dm84_audit/main.rs` and `tests/dm84_audit.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use etgold_bsp::BspMap;
use etgold_cgame::events::{EntityEvent, et_events_base};
use etgold_cgame::{
    CGameAudioEvent, CGameFrameInput, CGameModule, CGameOutput, CGameRenderEvent, CGameRuntime,
    ClientEngineApi, ConfigstringDecoder, DecodedConfigstring, RecordingEngineApi, WeaponId,
};
use etgold_cvar::CmdArgs;
use etgold_net::{
    ClientEvent, DemoReader, EntityState, MAX_PS_EVENTS, ProtocolProfile, Snapshot,
    read_demo_messages,
};
use etgold_physics::ClipMap;
use etgold_vfs::{Vfs, VfsConfig};

/// ET:Legacy `entityType_t` (`q_shared.h`) below `ET_EVENTS`.
pub const ENTITY_TYPES: &[(i32, &str)] = &[
    (0, "ET_GENERAL"),
    (1, "ET_PLAYER"),
    (2, "ET_ITEM"),
    (3, "ET_MISSILE"),
    (4, "ET_MOVER"),
    (5, "ET_BEAM"),
    (6, "ET_PORTAL"),
    (7, "ET_SPEAKER"),
    (9, "ET_TELEPORT_TRIGGER"),
    (10, "ET_INVISIBLE"),
    (12, "ET_OID_TRIGGER"),
    (13, "ET_EXPLOSIVE_INDICATOR"),
    (14, "ET_EXPLOSIVE"),
    (16, "ET_ALARMBOX"),
    (17, "ET_CORONA"),
    (18, "ET_TRAP"),
    (19, "ET_GAMEMODEL"),
    (21, "ET_FLAMEBARREL"),
    (25, "ET_RAMJET"),
    (26, "ET_FLAMETHROWER_CHUNK"),
    (28, "ET_PROP"),
    (30, "ET_CAMERA"),
    (32, "ET_CONSTRUCTIBLE_INDICATOR"),
    (33, "ET_CONSTRUCTIBLE"),
    (34, "ET_CONSTRUCTIBLE_MARKER"),
    (37, "ET_BEAM_2"),
    (38, "ET_TANK_INDICATOR"),
    (39, "ET_TANK_INDICATOR_DEAD"),
    (41, "ET_CORPSE"),
    (42, "ET_SMOKER"),
    (43, "ET_TEMPHEAD"),
    (44, "ET_MG42_BARREL"),
    (45, "ET_TEMPLEGS"),
    (46, "ET_TRIGGER_MULTIPLE"),
    (47, "ET_TRIGGER_FLAGONLY"),
    (48, "ET_TRIGGER_FLAGONLY_MULTIPLE"),
    (49, "ET_GAMEMANAGER"),
    (50, "ET_AAGUN"),
    (51, "ET_CABINET_H"),
    (52, "ET_CABINET_A"),
    (53, "ET_HEALER"),
    (54, "ET_SUPPLIER"),
    (57, "ET_EBS_FIRETEAM"),
    (58, "ET_EBS_SHOUTCAST"),
    (59, "ET_COMMANDMAP_MARKER"),
    (60, "ET_WOLF_OBJECTIVE"),
    // ET:Legacy only; for `etmain` 61 is `ET_EVENTS`.
    (61, "ET_AIRSTRIKE_PLANE"),
];

/// Server commands consumed below the cgame (`CL_GetServerCommand`, `etgold_net`), never
/// expected as cgame literals.
const ENGINE_COMMANDS: &[&str] = &["disconnect", "bcs0", "bcs1", "bcs2"];

fn entity_type_name(e_type: i32) -> Option<&'static str> {
    ENTITY_TYPES
        .iter()
        .find(|(v, _)| *v == e_type)
        .map(|(_, n)| *n)
}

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
    /// Wire dialect of the demo.
    pub profile: ProtocolProfile,
    /// ET install for asset lookups and the BSP clipmap (`None` skips asset checks).
    pub et_dir: Option<PathBuf>,
    /// Lower-case asset paths known to be missing from stock data.
    pub allow_missing: BTreeSet<String>,
    /// Source trees scanned for handler references.
    pub source_roots: Vec<PathBuf>,
    /// Drive the cgame runtime (otherwise only the net layer and the tables are audited).
    pub run_cgame: bool,
}

impl AuditOptions {
    /// Defaults: cgame on, source roots of this workspace, no asset checks.
    pub fn new(profile: ProtocolProfile) -> Self {
        Self {
            profile,
            et_dir: None,
            allow_missing: BTreeSet::new(),
            source_roots: default_source_roots(),
            run_cgame: true,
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

/// Audit results.
#[derive(Debug, Default, Clone)]
pub struct AuditReport {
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
    pub weapons: BTreeMap<&'static str, usize>,
    pub unknown_weapons: BTreeSet<i32>,
    pub render_events: BTreeMap<String, usize>,
    pub audio_events: BTreeMap<String, usize>,
    pub vfx: BTreeMap<String, usize>,
    pub decals: BTreeMap<String, usize>,
    pub cgame_errors: Vec<String>,
    pub assets_checked: usize,
    pub missing_assets: BTreeSet<String>,
    pub allowed_missing_assets: BTreeSet<String>,
    pub asset_check_skipped: Option<String>,
}

impl AuditReport {
    /// Strict failures (`--strict`).
    pub fn unknown_failures(&self) -> Vec<String> {
        let mut f = Vec::new();
        if let Some(e) = &self.parse_error {
            f.push(format!("unknown svc op / unparseable message: {e}"));
        }
        if !self.unknown_events.is_empty() {
            f.push(format!("unknown EV_* values: {:?}", self.unknown_events));
        }
        if !self.unknown_entity_types.is_empty() {
            f.push(format!(
                "unknown entityType_t values: {:?}",
                self.unknown_entity_types
            ));
        }
        if !self.unknown_weapons.is_empty() {
            f.push(format!(
                "unknown weapon_t values: {:?}",
                self.unknown_weapons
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
    prev_ps_seq: Option<i32>,
    prev_entity_events: HashMap<i32, (i32, i32)>,
    seen_entity_types: BTreeSet<i32>,
    seen_commands: BTreeSet<String>,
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
        let fs_game = sys
            .get("fs_game")
            .filter(|s| !s.is_empty())
            .unwrap_or("etmain")
            .to_owned();
        self.mount_assets(&fs_game);
        let map = gs
            .server_info()
            .get("mapname")
            .unwrap_or_default()
            .to_owned();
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
        self.prev_ps_seq = None;
        self.prev_entity_events.clear();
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

    fn event(&mut self, raw: i32) {
        match EntityEvent::from_raw_for_profile(raw, self.opts.profile) {
            EntityEvent::Unknown(v) => {
                self.report.unknown_events.insert(v);
            }
            ev => {
                if let Some(name) = ev.reference_name() {
                    count(&mut self.report.events, name);
                }
            }
        }
    }

    fn weapon(&mut self, w: i32) {
        match WeaponId::from_i32(w) {
            Some(id) => count(&mut self.report.weapons, id.reference_name()),
            None => {
                self.report.unknown_weapons.insert(w);
            }
        }
    }

    fn entity(&mut self, e: &EntityState) {
        let base = et_events_base(self.opts.profile);
        let prev = self
            .prev_entity_events
            .insert(e.number, (e.e_type, e.event));
        if e.e_type >= base {
            if prev != Some((e.e_type, e.event)) {
                self.event(e.e_type - base);
            }
            return;
        }
        match entity_type_name(e.e_type) {
            Some(name) if !(e.e_type == 61 && self.opts.profile == ProtocolProfile::Et260b) => {
                count(&mut self.report.entity_types, name);
                self.seen_entity_types.insert(e.e_type);
            }
            _ => {
                self.report.unknown_entity_types.insert(e.e_type);
            }
        }
        if e.event != 0 && prev.is_none_or(|(_, ev)| ev != e.event) {
            self.event(e.event);
        }
        // `weapon` is only a weapon_t on players, corpses and missiles.
        if matches!(e.e_type, 1 | 3 | 41) && e.weapon != 0 {
            self.weapon(e.weapon);
        }
    }

    fn snapshot(&mut self, snap: Snapshot) {
        count(&mut self.report.svc, "svc_snapshot");
        if !snap.valid {
            self.report.invalid_snapshots += 1;
            return;
        }
        let ps = &snap.player_state;
        if let Some(prev) = self.prev_ps_seq {
            let first = prev.max(ps.event_sequence - MAX_PS_EVENTS as i32);
            for seq in first..ps.event_sequence {
                let raw = ps.events[(seq as usize) & (MAX_PS_EVENTS - 1)];
                self.event(raw);
            }
        }
        self.prev_ps_seq = Some(ps.event_sequence);
        if ps.weapon != 0 {
            self.weapon(ps.weapon);
        }
        for e in &snap.entities {
            self.entity(e);
        }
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
                    self.asset_refs.insert(("model", p.clone()));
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
                | CGameAudioEvent::Looping { sound_path, .. } => {
                    self.asset_refs.insert(("sound", sound_path.clone()));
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
        // Handler references.
        for head in &self.seen_commands {
            if ENGINE_COMMANDS.contains(&head.as_str()) {
                continue;
            }
            if !self.sources.contains(&format!("\"{head}\"")) {
                self.report
                    .unreferenced_server_commands
                    .insert(head.clone());
            }
        }
        for t in &self.seen_entity_types {
            if let Some(name) = entity_type_name(*t)
                && !contains_ident(&self.sources, name)
            {
                self.report.unreferenced_entity_types.insert(name);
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
    let mut reader = DemoReader::from_records(records, opts.profile, 2)
        .map_err(|e| format!("demo unreadable: {e}"))?;
    let info = reader.info().clone();
    let mut a = Auditor {
        opts,
        report: AuditReport {
            records_total,
            records_played: info.messages,
            duration_ms: info.duration_ms(),
            ..AuditReport::default()
        },
        cs_table: cs_table(),
        sources: load_sources(&opts.source_roots),
        runtime: CGameRuntime::default(),
        engine: RecordingEngineApi::default(),
        assets: None,
        fs_game: None,
        asset_refs: BTreeSet::new(),
        prev_ps_seq: None,
        prev_entity_events: HashMap::new(),
        seen_entity_types: BTreeSet::new(),
        seen_commands: BTreeSet::new(),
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
