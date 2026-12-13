//! Audit configuration, VFS asset lookup helper, and plain-text report formatting.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::PathBuf;

use etgold_cgame::{GameDialect, GameProfile, WireLayout};
use etgold_net::ProtocolProfile;
use etgold_vfs::Vfs;

use super::source_scan::default_source_roots;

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
pub(super) struct Assets {
    pub(super) vfs: Vfs,
    pub(super) shader_names: Option<BTreeSet<String>>,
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
    pub(super) fn lookup(&mut self, kind: &str, raw: &str) -> Option<bool> {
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
