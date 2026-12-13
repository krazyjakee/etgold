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
//! Shared by `examples/dm84_audit/main.rs` and `tests/integration/dm84_audit.rs`.

#[path = "cs_table.rs"]
mod cs_table;
#[path = "report.rs"]
mod report;
#[path = "source_scan.rs"]
mod source_scan;

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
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

use self::cs_table::{ENGINE_COMMANDS, HOST_COMMANDS, cs_name, cs_table};
use self::report::Assets;
pub use self::report::{AuditOptions, AuditReport};
use self::source_scan::contains_ident;
pub use self::source_scan::{load_sources, scan_noop_entity_events};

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
