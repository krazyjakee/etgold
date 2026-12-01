//! `.etgfx`: etgold-only, shader-style presentation scripts shipped by server pk3s (#30).
//!
//! Server packs put `scripts/*.etgfx` next to stock-compatible content. ET:Legacy ignores unknown
//! files in pk3s, so stock clients keep working without the extras while etgold gets:
//!
//! - `effect <name> { ... }`: data-driven particle bursts ([`EffectDef`]);
//! - `on <event> [filter] { spawn <effect>; suppress <stock> }`: bindings from cgame
//!   presentation events to effects ([`Binding`]);
//! - `atmosphere { maps <globs>; unlessMapHas; effect "<ET atmosphere>" }`: weather overrides
//!   ([`AtmosphereDef`]).
//!
//! This module holds the tokenizer, parser, typed IR and the Bevy-free loader/merge. Running the
//! effects, bindings and atmosphere is the client's job (#31, #32, #33). The full grammar
//! reference lives in `docs/modding/etgfx.md`.
//!
//! All content is untrusted: inputs are size-capped, every collection is bounded, numbers are
//! clamped, unknown blocks and keywords are skipped with one deduplicated `tracing::warn!`, and
//! malformed blocks are dropped. Nothing here panics on bad input. Positions and directions stay
//! in id Tech 3 Z-up space.

mod glob;
mod lexer;
mod parse;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::fmt;

use etgold_vfs::Vfs;
use glam::Vec3;

use crate::engine_api::{DecalKind, VfxKind};

pub use glob::map_glob_match;
pub use parse::parse_etgfx;

/// VFS directory scanned for `.etgfx` scripts.
pub const ETGFX_DIR: &str = "scripts";
/// File extension of `.etgfx` scripts (without the dot).
pub const ETGFX_EXT: &str = "etgfx";

/// Largest accepted `.etgfx` file in bytes; larger files are skipped whole.
pub const MAX_ETGFX_FILE_BYTES: usize = 256 * 1024;
/// Total `.etgfx` source bytes accepted per load; lower-priority files past it are skipped.
pub const MAX_ETGFX_TOTAL_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of `.etgfx` files read per load (highest priority first).
pub const MAX_ETGFX_FILES: usize = 64;
/// Maximum distinct effects in a merged set (and per file).
pub const MAX_EFFECTS: usize = 256;
/// Maximum bindings per event in a merged set (and per file).
pub const MAX_BINDINGS_PER_EVENT: usize = 32;
/// Maximum atmosphere blocks in a merged set (and per file).
pub const MAX_ATMOSPHERES: usize = 64;
/// Maximum colour gradient keys per effect; extra keys are ignored.
pub const MAX_COLOR_KEYS: usize = 16;
/// Maximum particles per burst (`count` upper clamp, before quality scaling).
pub const MAX_PARTICLES_PER_EFFECT: u32 = 1024;
/// Maximum `spawn` targets per binding.
pub const MAX_SPAWNS_PER_BINDING: usize = 8;
/// Maximum map globs per atmosphere block.
pub const MAX_MAP_GLOBS: usize = 32;
/// Maximum length of an effect name, sprite shader, filter or map glob (`MAX_QPATH - 1`).
pub const MAX_NAME_LEN: usize = 63;
/// Maximum length of an atmosphere `effect` string (`MAX_TOKEN_CHARS - 1`).
pub const MAX_ATMOSPHERE_LEN: usize = 1023;
/// Maximum distinct diagnostics kept (and logged) per load.
pub const MAX_DIAGNOSTICS: usize = 256;

/// Particle lifetime clamp in seconds.
pub const LIFETIME_RANGE: (f32, f32) = (0.01, 30.0);
/// Particle size clamp in world units.
pub const SIZE_RANGE: (f32, f32) = (0.0, 1024.0);
/// Particle speed clamp in units per second.
pub const SPEED_RANGE: (f32, f32) = (0.0, 8192.0);
/// `gravity` clamp in units per second squared (signed, +Z up).
pub const GRAVITY_RANGE: (f32, f32) = (-8192.0, 8192.0);
/// `drag` clamp (linear velocity damping per second).
pub const DRAG_RANGE: (f32, f32) = (0.0, 100.0);
/// `radius` (spawn volume) clamp in world units.
pub const RADIUS_RANGE: (f32, f32) = (0.0, 1024.0);
/// Cone half-angle clamp in degrees.
pub const CONE_ANGLE_RANGE: (f32, f32) = (0.0, 180.0);

/// Inclusive `f32` range (`min <= max` is guaranteed by the parser).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RangeF32 {
    pub min: f32,
    pub max: f32,
}

impl RangeF32 {
    /// A range holding a single value.
    #[must_use]
    pub const fn splat(v: f32) -> Self {
        Self { min: v, max: v }
    }
}

/// Inclusive `u32` range (`min <= max` is guaranteed by the parser).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeU32 {
    pub min: u32,
    pub max: u32,
}

/// Particle size keyed at birth, half life and death (world units, linearly interpolated).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SizeOverLife {
    pub start: f32,
    pub mid: f32,
    pub end: f32,
}

/// One colour gradient key: normalized age `t` and linear RGBA, all in `0.0..=1.0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorKey {
    pub t: f32,
    pub rgba: [f32; 4],
}

/// Initial particle velocity distribution (id Tech 3 Z-up).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum VelocityShape {
    /// Uniformly random direction.
    Sphere { speed: RangeF32 },
    /// Random direction within `half_angle_deg` of the event direction (surface normal, hit
    /// direction; `+Z` when the event has none).
    Cone {
        half_angle_deg: f32,
        speed: RangeF32,
    },
    /// Fixed world-space direction (unit length).
    Direction { dir: Vec3, speed: RangeF32 },
}

impl VelocityShape {
    /// Speed range of this shape.
    #[must_use]
    pub fn speed(&self) -> RangeF32 {
        match *self {
            Self::Sphere { speed } | Self::Cone { speed, .. } | Self::Direction { speed, .. } => {
                speed
            }
        }
    }
}

/// Sprite compositing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    /// Standard alpha blending (`blend alpha`, default).
    #[default]
    Alpha,
    /// Additive (`blend add`).
    Add,
    /// Premultiplied alpha (`blend premultiplied`).
    Premultiplied,
    /// Multiplicative / filter (`blend multiply`).
    Multiply,
}

/// Sprite orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Orientation {
    /// Camera-facing billboard (`orient billboard`, default).
    #[default]
    Billboard,
    /// Stretched/aligned along the particle velocity (`orient velocity`).
    AlongVelocity,
}

/// A parsed `effect <name> { ... }` block.
#[derive(Debug, Clone, PartialEq)]
pub struct EffectDef {
    /// Normalized name (lowercase, `/` separators) used for lookups and `spawn`.
    pub name: String,
    /// VFS path of the defining script (diagnostics).
    pub source: String,
    /// Particles per burst, before particle-quality scaling.
    pub count: RangeU32,
    /// Particle lifetime in seconds.
    pub lifetime: RangeF32,
    /// Sprite shader name (resolved like any shader); `None` = built-in soft dot.
    pub sprite: Option<String>,
    pub size: SizeOverLife,
    /// Colour gradient, sorted by `t`, never empty (at most [`MAX_COLOR_KEYS`]).
    pub gradient: Vec<ColorKey>,
    pub velocity: VelocityShape,
    /// Constant Z acceleration in units/s² (negative falls).
    pub gravity: f32,
    /// Linear velocity damping per second.
    pub drag: f32,
    pub blend: BlendMode,
    pub orient: Orientation,
    /// Particles spawn uniformly inside a sphere of this radius around the origin.
    pub spawn_radius: f32,
}

impl EffectDef {
    /// Default gradient when an effect declares no `color` keys: opaque white fading out.
    pub const DEFAULT_GRADIENT: [ColorKey; 2] = [
        ColorKey {
            t: 0.0,
            rgba: [1.0, 1.0, 1.0, 1.0],
        },
        ColorKey {
            t: 1.0,
            rgba: [1.0, 1.0, 1.0, 0.0],
        },
    ];

    /// An effect with every keyword at its default.
    #[must_use]
    pub fn with_defaults(name: String, source: String) -> Self {
        Self {
            name,
            source,
            count: RangeU32 { min: 16, max: 16 },
            lifetime: RangeF32::splat(1.0),
            sprite: None,
            size: SizeOverLife {
                start: 2.0,
                mid: 2.0,
                end: 2.0,
            },
            gradient: Vec::new(),
            velocity: VelocityShape::Sphere {
                speed: RangeF32 {
                    min: 50.0,
                    max: 100.0,
                },
            },
            gravity: 0.0,
            drag: 0.0,
            blend: BlendMode::Alpha,
            orient: Orientation::Billboard,
            spawn_radius: 0.0,
        }
    }
}

/// cgame presentation events a binding can hook (`on <event>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EtgfxEvent {
    /// `item_pickup`: `EV_ITEM_PICKUP(_QUIET)` / `EV_GLOBAL_ITEM_PICKUP`. Filter: `health`,
    /// `ammo`, `weapon`, or an item classname.
    ItemPickup,
    /// `explosion`: missile / explosion events. Filter: weapon name (`grenade`, `dynamite`, ...).
    Explosion,
    /// `gib`: `EV_GIB_PLAYER`.
    Gib,
    /// `blood`: blood impacts.
    Blood,
    /// `death`: obituary / death events.
    Death,
    /// `spawn`: player (re)spawn.
    Spawn,
}

impl EtgfxEvent {
    /// Number of events (length of [`Self::ALL`]).
    pub const COUNT: usize = 6;
    /// Every event, in index order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::ItemPickup,
        Self::Explosion,
        Self::Gib,
        Self::Blood,
        Self::Death,
        Self::Spawn,
    ];

    /// Script keyword.
    #[must_use]
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::ItemPickup => "item_pickup",
            Self::Explosion => "explosion",
            Self::Gib => "gib",
            Self::Blood => "blood",
            Self::Death => "death",
            Self::Spawn => "spawn",
        }
    }

    /// Parses a script keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_keyword(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|e| e.keyword().eq_ignore_ascii_case(word))
    }

    const fn index(self) -> usize {
        self as usize
    }

    /// The binding event (and implied category filter) a stock cgame [`VfxKind`] maps to, for
    /// sources that already flow through `CGameVfxEvent`. Pickups carry their category as the
    /// filter (`health` / `ammo`). Other events (death, spawn, gib models) come from their own
    /// cgame outputs and return `None` here.
    #[must_use]
    pub fn from_vfx_kind(kind: VfxKind) -> Option<(Self, Option<&'static str>)> {
        match kind {
            VfxKind::HealthPickup => Some((Self::ItemPickup, Some("health"))),
            VfxKind::AmmoPickup => Some((Self::ItemPickup, Some("ammo"))),
            VfxKind::Explosion | VfxKind::MortarBlast => Some((Self::Explosion, None)),
            VfxKind::Gibs => Some((Self::Gib, None)),
            VfxKind::BloodImpact => Some((Self::Blood, None)),
            _ => None,
        }
    }
}

impl fmt::Display for EtgfxEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.keyword())
    }
}

/// Stock presentation a binding can hide while it is active (`suppress <stock>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StockEffect {
    /// `blood`: blood puffs and blood splatter decals.
    Blood,
    /// `gibs`: the gib burst (and, client side, the gib models).
    Gibs,
    /// `explosion`: explosion fireballs and mortar blasts.
    Explosion,
    /// `smoke`: smoke plumes.
    Smoke,
    /// `sparks`: impact sparks.
    Sparks,
    /// `splash`: water splashes.
    Splash,
}

impl StockEffect {
    /// Every stock effect.
    pub const ALL: [Self; 6] = [
        Self::Blood,
        Self::Gibs,
        Self::Explosion,
        Self::Smoke,
        Self::Sparks,
        Self::Splash,
    ];

    /// Script keyword.
    #[must_use]
    pub const fn keyword(self) -> &'static str {
        match self {
            Self::Blood => "blood",
            Self::Gibs => "gibs",
            Self::Explosion => "explosion",
            Self::Smoke => "smoke",
            Self::Sparks => "sparks",
            Self::Splash => "splash",
        }
    }

    /// Parses a script keyword (ASCII case-insensitive).
    #[must_use]
    pub fn from_keyword(word: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|e| e.keyword().eq_ignore_ascii_case(word))
    }

    /// Whether this stock effect covers a cgame [`VfxKind`].
    #[must_use]
    pub fn covers_vfx(self, kind: VfxKind) -> bool {
        matches!(
            (self, kind),
            (Self::Blood, VfxKind::BloodImpact)
                | (Self::Gibs, VfxKind::Gibs)
                | (Self::Explosion, VfxKind::Explosion | VfxKind::MortarBlast)
                | (Self::Smoke, VfxKind::SmokePlume)
                | (Self::Sparks, VfxKind::ImpactSparks)
                | (Self::Splash, VfxKind::WaterSplash)
        )
    }

    /// Whether this stock effect covers a cgame [`DecalKind`].
    #[must_use]
    pub fn covers_decal(self, kind: DecalKind) -> bool {
        matches!((self, kind), (Self::Blood, DecalKind::BloodSplatter))
    }
}

impl fmt::Display for StockEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.keyword())
    }
}

/// A parsed `on <event> [filter] { ... }` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Binding {
    pub event: EtgfxEvent,
    /// Lowercased filter; `None` matches every occurrence of the event.
    pub filter: Option<String>,
    /// Normalized effect names to spawn (deduplicated, at most [`MAX_SPAWNS_PER_BINDING`]).
    /// After a merge every name resolves through [`EtgfxSet::effect`].
    pub spawns: Vec<String>,
    /// Stock effects hidden while this binding fires (deduplicated).
    pub suppress: Vec<StockEffect>,
    /// VFS path of the defining script (diagnostics).
    pub source: String,
}

impl Binding {
    /// Whether this binding's filter accepts an event described by `filters` (any match,
    /// ASCII case-insensitive). Unfiltered bindings accept everything.
    #[must_use]
    pub fn matches<S: AsRef<str>>(&self, filters: &[S]) -> bool {
        self.filter.as_deref().is_none_or(|f| {
            filters
                .iter()
                .any(|cand| cand.as_ref().eq_ignore_ascii_case(f))
        })
    }

    /// Whether this binding hides `stock` while active.
    #[must_use]
    pub fn suppresses(&self, stock: StockEffect) -> bool {
        self.suppress.contains(&stock)
    }
}

/// A parsed `atmosphere { ... }` block.
#[derive(Debug, Clone, PartialEq)]
pub struct AtmosphereDef {
    /// Lowercased map-name globs (`*`, `?`); never empty (defaults to `*`).
    pub maps: Vec<String>,
    /// Apply only when the map has no worldspawn `atmosphere` of its own.
    pub unless_map_has: bool,
    /// Raw ET atmosphere string (`T=SNOW,B=5 10,...`), parsed later by the weather code.
    pub effect: String,
    /// VFS path of the defining script (diagnostics).
    pub source: String,
}

impl AtmosphereDef {
    /// Whether any `maps` glob matches `map` (bare name, `maps/<name>.bsp` also accepted).
    #[must_use]
    pub fn matches_map(&self, map: &str) -> bool {
        let map = normalize_map_name(map);
        self.maps.iter().any(|g| map_glob_match(g, &map))
    }

    /// Whether this block applies to `map` given whether the map has its own atmosphere.
    #[must_use]
    pub fn applies_to(&self, map: &str, map_has_atmosphere: bool) -> bool {
        !(self.unless_map_has && map_has_atmosphere) && self.matches_map(map)
    }
}

/// The blocks parsed from one `.etgfx` file, in file order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EtgfxFile {
    pub effects: Vec<EffectDef>,
    pub bindings: Vec<Binding>,
    pub atmospheres: Vec<AtmosphereDef>,
}

/// Deduplicated `.etgfx` warnings for one load.
///
/// Each distinct problem (keyed by kind + keyword/name, not by line) is logged once through
/// `tracing::warn!` and kept in [`Self::messages`]; at most [`MAX_DIAGNOSTICS`] are kept.
#[derive(Debug, Default)]
pub struct EtgfxDiagnostics {
    seen: HashSet<String>,
    messages: Vec<String>,
    dropped: usize,
}

impl EtgfxDiagnostics {
    /// Creates an empty diagnostics sink.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Warnings recorded so far (first occurrence of each).
    #[must_use]
    pub fn messages(&self) -> &[String] {
        &self.messages
    }

    /// Warnings not recorded because [`MAX_DIAGNOSTICS`] was reached.
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Records `message` once per `key`.
    pub(crate) fn warn(&mut self, key: &str, message: impl FnOnce() -> String) {
        if self.seen.len() >= MAX_DIAGNOSTICS {
            self.dropped = self.dropped.saturating_add(1);
            return;
        }
        // Keys embed untrusted words; bound their size.
        let key = truncate_chars(key, 96);
        if !self.seen.insert(key.to_owned()) {
            return;
        }
        let message = message();
        tracing::warn!(target: "etgfx", "{message}");
        self.messages.push(message);
    }
}

/// The merged `.etgfx` content of a pak set.
///
/// Build with [`Self::from_sources`] (ordered sources) or [`Self::load_from_vfs`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EtgfxSet {
    /// Sorted by normalized name.
    effects: Vec<EffectDef>,
    /// Per [`EtgfxEvent`] index, highest priority first.
    bindings: [Vec<Binding>; EtgfxEvent::COUNT],
    /// Highest priority first.
    atmospheres: Vec<AtmosphereDef>,
}

impl EtgfxSet {
    /// Parses and merges `(source_path, text)` pairs given in **VFS search order, lowest
    /// priority first** (the order later sources override earlier ones).
    ///
    /// See [`Self::from_sources_with_diagnostics`] for the merge rules.
    #[must_use]
    pub fn from_sources<I, P, T>(sources: I) -> Self
    where
        I: IntoIterator<Item = (P, T)>,
        P: AsRef<str>,
        T: AsRef<str>,
    {
        Self::from_sources_with_diagnostics(sources, &mut EtgfxDiagnostics::new())
    }

    /// Like [`Self::from_sources`], recording warnings into `diag`.
    ///
    /// Merge rules (higher priority = later in `sources`; inside one file, later blocks are
    /// higher priority than earlier ones for effects and bindings):
    /// - **effects**: one definition per normalized name; the highest-priority one wins.
    /// - **bindings**: per event, one binding per `(event, filter)` key; the highest-priority
    ///   one replaces lower ones wholesale (spawns and suppressions). Different filters (and the
    ///   unfiltered binding) accumulate and all fire.
    /// - **atmospheres**: kept in priority order (higher-priority files first, file order inside
    ///   a file); [`Self::atmosphere_for_map`] returns the first that applies.
    /// - `spawn` names that resolve to no effect are dropped with a warning.
    /// - caps ([`MAX_ETGFX_FILES`], [`MAX_ETGFX_TOTAL_BYTES`], [`MAX_EFFECTS`], ...) keep the
    ///   highest-priority content.
    #[must_use]
    pub fn from_sources_with_diagnostics<I, P, T>(sources: I, diag: &mut EtgfxDiagnostics) -> Self
    where
        I: IntoIterator<Item = (P, T)>,
        P: AsRef<str>,
        T: AsRef<str>,
    {
        let sources: Vec<(P, T)> = sources.into_iter().collect();
        let mut merger = Merger::default();
        for (path, text) in sources.iter().rev() {
            if !merger.accept_file(path.as_ref(), text.as_ref().len(), diag) {
                continue;
            }
            merger.add_file(parse_etgfx(path.as_ref(), text.as_ref(), diag));
        }
        merger.finish(diag)
    }

    /// Enumerates `scripts/*.etgfx` from `vfs` in search order and merges them
    /// ([`Self::from_sources`] rules).
    ///
    /// Pure filtering is the VFS's job: under `sv_pure 1`,
    /// [`Vfs::list_files_in_search_order`] lists only server-listed paks (no loose files) and
    /// [`Vfs::read_bytes`] refuses anything else, so the server owns the content. Unpure, local
    /// paks and loose `etmain/scripts/*.etgfx` contribute too (ET's trust model). `dlcache`
    /// quarantine and per-map pak scoping apply as for every other asset. Each path is listed
    /// once at its highest-precedence copy, so a pak shipping the same file name replaces the
    /// lower copy wholesale.
    ///
    /// Call again whenever the pak set changes (connect, map change, finished download).
    #[must_use]
    pub fn load_from_vfs(vfs: &Vfs) -> Self {
        Self::load_from_vfs_with_diagnostics(vfs, &mut EtgfxDiagnostics::new())
    }

    /// Like [`Self::load_from_vfs`], recording warnings into `diag`.
    #[must_use]
    pub fn load_from_vfs_with_diagnostics(vfs: &Vfs, diag: &mut EtgfxDiagnostics) -> Self {
        let paths = match vfs.list_files_in_search_order(ETGFX_DIR, Some(ETGFX_EXT)) {
            Ok(paths) => paths,
            Err(err) => {
                tracing::warn!(target: "etgfx", error = %err, "failed to enumerate scripts/*.etgfx");
                return Self::default();
            }
        };
        let mut merger = Merger::default();
        // Highest priority first, one file in memory at a time.
        for path in &paths {
            if merger.files >= MAX_ETGFX_FILES || merger.bytes >= MAX_ETGFX_TOTAL_BYTES {
                diag.warn("cap:budget", || {
                    format!(".etgfx file/size budget reached; skipping {path} and lower")
                });
                break;
            }
            let bytes = match vfs.read_bytes(path) {
                Ok(bytes) => bytes,
                Err(err) => {
                    diag.warn(&format!("read:{path}"), || {
                        format!("{path}: unreadable .etgfx script skipped: {err}")
                    });
                    continue;
                }
            };
            if !merger.accept_file(path, bytes.len(), diag) {
                continue;
            }
            let text = String::from_utf8_lossy(&bytes);
            merger.add_file(parse_etgfx(path, &text, diag));
        }
        merger.finish(diag)
    }

    /// Whether the set holds no content at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
            && self.atmospheres.is_empty()
            && self.bindings.iter().all(Vec::is_empty)
    }

    /// Looks up an effect by name (case-insensitive, `\` or `/` separators).
    #[must_use]
    pub fn effect(&self, name: &str) -> Option<&EffectDef> {
        let key = normalize_effect_name(name);
        self.effects
            .binary_search_by(|e| e.name.as_str().cmp(&key))
            .ok()
            .map(|i| &self.effects[i])
    }

    /// Every effect, sorted by normalized name.
    #[must_use]
    pub fn effects(&self) -> &[EffectDef] {
        &self.effects
    }

    /// Every binding for `event`, highest priority first.
    #[must_use]
    pub fn bindings(&self, event: EtgfxEvent) -> &[Binding] {
        &self.bindings[event.index()]
    }

    /// Bindings that fire for one occurrence of `event` described by `filters` (e.g.
    /// `["health", "item_health_large"]` for a health pickup): the unfiltered binding plus every
    /// binding whose filter equals one of `filters`.
    pub fn matching_bindings<'a, S: AsRef<str>>(
        &'a self,
        event: EtgfxEvent,
        filters: &'a [S],
    ) -> impl Iterator<Item = &'a Binding> + 'a {
        self.bindings[event.index()]
            .iter()
            .filter(move |b| b.matches(filters))
    }

    /// Whether any binding firing for this event occurrence suppresses `stock`.
    #[must_use]
    pub fn suppresses<S: AsRef<str>>(
        &self,
        event: EtgfxEvent,
        filters: &[S],
        stock: StockEffect,
    ) -> bool {
        self.matching_bindings(event, filters)
            .any(|b| b.suppresses(stock))
    }

    /// Every atmosphere block, highest priority first.
    #[must_use]
    pub fn atmospheres(&self) -> &[AtmosphereDef] {
        &self.atmospheres
    }

    /// The atmosphere override for `map`: the highest-priority block whose `maps` match and
    /// which is not disabled by `unlessMapHas` (when `map_has_atmosphere`). `None` = keep the
    /// map's own weather.
    #[must_use]
    pub fn atmosphere_for_map(
        &self,
        map: &str,
        map_has_atmosphere: bool,
    ) -> Option<&AtmosphereDef> {
        self.atmospheres
            .iter()
            .find(|a| a.applies_to(map, map_has_atmosphere))
    }
}

/// Accumulates files from **highest to lowest priority** with first-wins insertion.
#[derive(Default)]
struct Merger {
    files: usize,
    bytes: usize,
    effects: Vec<EffectDef>,
    bindings: [Vec<Binding>; EtgfxEvent::COUNT],
    atmospheres: Vec<AtmosphereDef>,
}

impl Merger {
    /// Applies the file-count / size budgets; returns whether the file may be parsed.
    fn accept_file(&mut self, path: &str, len: usize, diag: &mut EtgfxDiagnostics) -> bool {
        if self.files >= MAX_ETGFX_FILES {
            diag.warn("cap:files", || {
                format!("more than {MAX_ETGFX_FILES} .etgfx scripts; skipping {path} and lower")
            });
            return false;
        }
        if len > MAX_ETGFX_FILE_BYTES {
            diag.warn(&format!("cap:file:{path}"), || {
                format!(
                    "{path}: {len} bytes exceeds the {MAX_ETGFX_FILE_BYTES}-byte limit; skipped"
                )
            });
            return false;
        }
        if self.bytes.saturating_add(len) > MAX_ETGFX_TOTAL_BYTES {
            diag.warn("cap:total", || {
                format!(
                    "total .etgfx source exceeds {MAX_ETGFX_TOTAL_BYTES} bytes; skipping {path} \
                     and lower-priority scripts"
                )
            });
            self.bytes = MAX_ETGFX_TOTAL_BYTES;
            return false;
        }
        self.files += 1;
        self.bytes += len;
        true
    }

    /// Adds one file that has lower priority than everything added so far.
    fn add_file(&mut self, file: EtgfxFile) {
        // Later blocks in a file win, so walk each list backwards with first-wins insertion.
        for effect in file.effects.into_iter().rev() {
            if self.effects.len() < MAX_EFFECTS
                && !self.effects.iter().any(|e| e.name == effect.name)
            {
                self.effects.push(effect);
            }
        }
        for binding in file.bindings.into_iter().rev() {
            let list = &mut self.bindings[binding.event.index()];
            if list.len() < MAX_BINDINGS_PER_EVENT
                && !list.iter().any(|b| b.filter == binding.filter)
            {
                list.push(binding);
            }
        }
        let room = MAX_ATMOSPHERES.saturating_sub(self.atmospheres.len());
        self.atmospheres
            .extend(file.atmospheres.into_iter().take(room));
    }

    fn finish(mut self, diag: &mut EtgfxDiagnostics) -> EtgfxSet {
        self.effects.sort_by(|a, b| a.name.cmp(&b.name));
        let effects = self.effects;
        let known = |name: &str| {
            effects
                .binary_search_by(|e| e.name.as_str().cmp(name))
                .is_ok()
        };
        for list in &mut self.bindings {
            for binding in list.iter_mut() {
                binding.spawns.retain(|name| {
                    let ok = known(name);
                    if !ok {
                        diag.warn(&format!("missing-effect:{name}"), || {
                            format!(
                                "{}: `on {}` spawns unknown effect `{name}`; ignored",
                                binding.source, binding.event
                            )
                        });
                    }
                    ok
                });
            }
        }
        EtgfxSet {
            effects,
            bindings: self.bindings,
            atmospheres: self.atmospheres,
        }
    }
}

/// Normalizes an effect name: trimmed, lowercase, `/` separators, no leading slash.
#[must_use]
pub fn normalize_effect_name(name: &str) -> String {
    name.trim()
        .trim_start_matches(['/', '\\'])
        .chars()
        .map(|c| {
            if c == '\\' {
                '/'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

/// Normalizes a map name for glob matching: lowercase, without `maps/` and `.bsp`.
fn normalize_map_name(map: &str) -> String {
    let lower = map.trim().replace('\\', "/").to_ascii_lowercase();
    let stem = lower.strip_prefix("maps/").unwrap_or(&lower);
    stem.strip_suffix(".bsp").unwrap_or(stem).to_owned()
}

/// Longest prefix of `s` with at most `max` characters.
fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}
