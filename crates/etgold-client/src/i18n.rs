//! UI localisation (#107), after ET:Legacy `src/qcommon/i18n.c` (`I18N_LoadCatalog`,
//! `I18N_Translate`) and `options_system_language.menu` (`cl_lang`).
//!
//! - Catalogs are gettext `.po` files at `locale/client/<lang>.po`, read from
//!   `fs_homepath/<fs_game>/` first and then the VFS; `de_DE` falls back to `de`. A few
//!   catalogs ship built into the client (`assets/locale/client/`).
//! - [`tr`] looks a string up in the active catalog and falls back to the English `msgid`. It
//!   is a free function over a global catalog so any UI file can call it without new system
//!   parameters. Plural entries (`msgid_plural` / `msgstr[N]`) are resolved via [`tr_plural`],
//!   [`tr_plural_fmt`], [`tr_n`], and [`tr_plural_shared`].
//! - Changing `cl_lang` reloads the catalog on the next frame: menu labels switch live.

mod po;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_vfs::Vfs;
use tracing::{info, warn};

use crate::bridge::ClientGameSession;
use crate::render::MapVfsResource;
use crate::ui::CvarStore;

pub use po::{
    Catalog, PoError, is_english, language_candidates, load_catalog, plural_index, unescape_po,
};

/// Folder of the client catalogs (`locale/client`).
pub const LOCALE_DIR: &str = "locale/client";
/// Default `cl_lang`.
pub const DEFAULT_LANGUAGE: &str = "en";

/// Catalogs compiled into the client: `(language, .po text)`.
pub const BUILTIN_CATALOGS: &[(&str, &str)] = &[
    ("de", include_str!("../assets/locale/client/de.po")),
    ("fr", include_str!("../assets/locale/client/fr.po")),
    ("es", include_str!("../assets/locale/client/es.po")),
    ("pl", include_str!("../assets/locale/client/pl.po")),
];

/// Human-readable names for the language selector.
pub const LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("en", "English"),
    ("de", "Deutsch"),
    ("fr", "Français"),
    ("es", "Español"),
    ("it", "Italiano"),
    ("nl", "Nederlands"),
    ("pl", "Polski"),
    ("pt", "Português"),
    ("ru", "Русский"),
    ("cs", "Čeština"),
    ("fi", "Suomi"),
    ("hu", "Magyar"),
    ("sv", "Svenska"),
    ("tr", "Türkçe"),
];

static ACTIVE: RwLock<Option<Catalog>> = RwLock::new(None);
/// Lock-free fast-path flag: `true` while a non-English [`Catalog`] is installed.
static HAS_ACTIVE_CATALOG: AtomicBool = AtomicBool::new(false);
/// Monotonically incremented whenever [`set_catalog`] installs or clears a catalog.
static CATALOG_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Monotonic generation counter bumped on every [`set_catalog`] call so UI panels can cache
/// translated labels and invalidate them in O(1).
#[must_use]
pub fn catalog_generation() -> u64 {
    CATALOG_GENERATION.load(Ordering::Acquire)
}

/// Installs `catalog` as the active translation table (`None` = English).
pub fn set_catalog(catalog: Option<Catalog>) {
    if let Ok(mut active) = ACTIVE.write() {
        let has_catalog = catalog.is_some();
        *active = catalog;
        HAS_ACTIVE_CATALOG.store(has_catalog, Ordering::Release);
        CATALOG_GENERATION.fetch_add(1, Ordering::Release);
    }
}

/// `cl_langDebug` missing-translation log (`I18N_RecordMissing`).
///
/// ET:Legacy appends a line on every lookup miss; the UI here is immediate-mode (every string
/// is looked up each frame), so each msgid is written once per log file instead.
#[derive(Debug)]
pub struct MissingTranslationLog {
    path: PathBuf,
    seen: HashSet<String>,
}

impl MissingTranslationLog {
    /// A log appending to `path` (`<fs_homepath>/<fs_game>/missing_translations_<lang>.txt`).
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            seen: HashSet::new(),
        }
    }

    /// File the log appends to.
    #[must_use]
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Appends `TRANSLATE("<msgid>");` the first time `msgid` is missed (`FS_APPEND`).
    /// Returns whether a line was written.
    pub fn record(&mut self, msgid: &str) -> std::io::Result<bool> {
        use std::io::Write;
        if msgid.is_empty() || self.seen.contains(msgid) {
            return Ok(false);
        }
        self.seen.insert(msgid.to_owned());
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "TRANSLATE(\"{msgid}\");")?;
        Ok(true)
    }
}

/// Set while a [`MissingTranslationLog`] is installed, so lookups stay lock-free otherwise.
static MISSING_ENABLED: AtomicBool = AtomicBool::new(false);
static MISSING_LOG: Mutex<Option<MissingTranslationLog>> = Mutex::new(None);

/// Installs (or with `None` removes) the `cl_langDebug` missing-translation log.
pub fn set_missing_translation_log(log: Option<MissingTranslationLog>) {
    if let Ok(mut current) = MISSING_LOG.lock() {
        MISSING_ENABLED.store(log.is_some(), Ordering::Relaxed);
        *current = log;
    }
}

/// `I18N_RecordMissing`: a loaded catalog lacks `msgid`.
fn record_missing(msgid: &str) {
    if !MISSING_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut log) = MISSING_LOG.lock()
        && let Some(log) = log.as_mut()
        && let Err(err) = log.record(msgid)
    {
        warn!(path = %log.path.display(), "cl_langDebug: {err}");
    }
}

/// `missing_translations_<lang>.txt` under `<fs_homepath>/<fs_game>/` for `cl_langDebug`;
/// `None` when disabled, for English, or without a home path.
#[must_use]
pub fn missing_translation_log_path(cvars: &CvarRegistry, lang: &str) -> Option<PathBuf> {
    if cvars.get_i32("cl_langDebug").unwrap_or(0) == 0
        || is_english(lang)
        || !lang
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'))
    {
        return None;
    }
    crate::cmd::home_game_dir(cvars).map(|dir| dir.join(format!("missing_translations_{lang}.txt")))
}

/// Borrowed or reference-counted translation result that avoids heap allocation on both
/// English fallbacks (`Borrowed`) and active-catalog hits (`Shared`).
#[derive(Debug, Clone)]
pub enum TrStr<'a> {
    /// Original `msgid` (English or untranslated fallback; zero heap allocation).
    Borrowed(&'a str),
    /// Shared translation from the active [`Catalog`] (refcount bump only; zero heap allocation).
    Shared(Arc<str>),
}

impl TrStr<'_> {
    /// Borrows the translated string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Shared(s) => s,
        }
    }
}

impl Deref for TrStr<'_> {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.as_str()
    }
}

impl AsRef<str> for TrStr<'_> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for TrStr<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for TrStr<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for TrStr<'_> {}

impl PartialEq<str> for TrStr<'_> {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for TrStr<'_> {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

/// Invokes `f` with the translated string for `msgid` without heap allocation on English,
/// active-catalog hits, or misses.
pub fn with_tr<R>(msgid: &str, f: impl FnOnce(&str) -> R) -> R {
    if !HAS_ACTIVE_CATALOG.load(Ordering::Acquire) {
        return f(msgid);
    }
    let Ok(active) = ACTIVE.read() else {
        return f(msgid);
    };
    let Some(catalog) = active.as_ref() else {
        drop(active);
        return f(msgid);
    };
    if let Some(text) = catalog.translate(msgid) {
        return f(text);
    }
    drop(active);
    record_missing(msgid);
    f(msgid)
}

/// Translates `msgid` without heap allocation in English or on missing entries (returns
/// `Cow::Borrowed(msgid)`, inferred as `Cow<'static, str>` for string literals).
#[must_use]
pub fn tr_cow(msgid: &str) -> Cow<'_, str> {
    if !HAS_ACTIVE_CATALOG.load(Ordering::Acquire) {
        return Cow::Borrowed(msgid);
    }
    let Ok(active) = ACTIVE.read() else {
        return Cow::Borrowed(msgid);
    };
    let Some(catalog) = active.as_ref() else {
        return Cow::Borrowed(msgid);
    };
    if let Some(text) = catalog.translate(msgid) {
        return Cow::Owned(text.to_owned());
    }
    drop(active);
    record_missing(msgid);
    Cow::Borrowed(msgid)
}

/// Translates `msgid` without heap allocation in English, on catalog hits (returns a shared
/// `Arc<str>` from the catalog), or on misses.
#[must_use]
pub fn tr_shared(msgid: &str) -> TrStr<'_> {
    if !HAS_ACTIVE_CATALOG.load(Ordering::Acquire) {
        return TrStr::Borrowed(msgid);
    }
    let Ok(active) = ACTIVE.read() else {
        return TrStr::Borrowed(msgid);
    };
    let Some(catalog) = active.as_ref() else {
        return TrStr::Borrowed(msgid);
    };
    if let Some(shared) = catalog.translate_arc(msgid) {
        return TrStr::Shared(shared);
    }
    drop(active);
    record_missing(msgid);
    TrStr::Borrowed(msgid)
}

/// Translates a UI string (`I18N_Translate`, `__()`), falling back to `msgid`.
#[must_use]
pub fn tr(msgid: &str) -> String {
    with_tr(msgid, str::to_owned)
}

/// [`tr`] then substitutes each `%s` in order with `args`.
#[must_use]
pub fn tr_fmt(msgid: &str, args: &[&str]) -> String {
    with_tr(msgid, |template| substitute(template, args))
}

/// Marks a string literal for static `.pot` extraction without translating at the definition
/// site (gettext `N_()` equivalent). Pass the returned slice to [`tr`] / [`tr_shared`] at render
/// time.
#[must_use]
#[inline]
pub const fn tr_noop(msgid: &'static str) -> &'static str {
    msgid
}

/// Invokes `f` with the plural-form translation of `(msgid, msgid_plural)` for `count` without
/// heap allocation on English, active-catalog hits, or misses.
pub fn with_tr_plural<R>(
    msgid: &str,
    msgid_plural: &str,
    count: usize,
    f: impl FnOnce(&str) -> R,
) -> R {
    let fallback = if count == 1 { msgid } else { msgid_plural };
    if !HAS_ACTIVE_CATALOG.load(Ordering::Acquire) {
        return f(fallback);
    }
    let Ok(active) = ACTIVE.read() else {
        return f(fallback);
    };
    let Some(catalog) = active.as_ref() else {
        drop(active);
        return f(fallback);
    };
    if let Some(text) = catalog.translate_plural(msgid, msgid_plural, count) {
        return f(text);
    }
    drop(active);
    record_missing(msgid);
    f(fallback)
}

/// Translates `(msgid, msgid_plural)` for `count` without heap allocation in English, on catalog
/// hits, or on misses.
#[must_use]
pub fn tr_plural_shared<'a>(msgid: &'a str, msgid_plural: &'a str, count: usize) -> TrStr<'a> {
    let fallback = if count == 1 { msgid } else { msgid_plural };
    if !HAS_ACTIVE_CATALOG.load(Ordering::Acquire) {
        return TrStr::Borrowed(fallback);
    }
    let Ok(active) = ACTIVE.read() else {
        return TrStr::Borrowed(fallback);
    };
    let Some(catalog) = active.as_ref() else {
        return TrStr::Borrowed(fallback);
    };
    if let Some(shared) = catalog.translate_plural_arc(msgid, msgid_plural, count) {
        return TrStr::Shared(shared);
    }
    drop(active);
    record_missing(msgid);
    TrStr::Borrowed(fallback)
}

/// Translates `(msgid, msgid_plural)` for `count` (`ngettext`), falling back to `msgid` when
/// `count == 1` or `msgid_plural` otherwise.
#[must_use]
pub fn tr_plural(msgid: &str, msgid_plural: &str, count: usize) -> String {
    with_tr_plural(msgid, msgid_plural, count, str::to_owned)
}

/// [`tr_plural`] then substitutes each `%s` in order with `args`.
#[must_use]
pub fn tr_plural_fmt(msgid: &str, msgid_plural: &str, count: usize, args: &[&str]) -> String {
    with_tr_plural(msgid, msgid_plural, count, |template| {
        substitute(template, args)
    })
}

/// Translates `(msgid, msgid_plural)` for `count` and substitutes the first `%s` with `count`.
#[must_use]
pub fn tr_n(msgid: &str, msgid_plural: &str, count: usize) -> String {
    let count_str = count.to_string();
    tr_plural_fmt(msgid, msgid_plural, count, &[&count_str])
}

/// Replaces successive `%s` markers in `template` with `args` (extra markers are kept).
#[must_use]
pub fn substitute(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    let mut args = args.iter();
    while let Some(pos) = rest.find("%s") {
        let Some(arg) = args.next() else {
            break;
        };
        out.push_str(&rest[..pos]);
        out.push_str(arg);
        rest = &rest[pos + 2..];
    }
    out.push_str(rest);
    out
}

/// Languages offered by the selector: English, the built-in catalogs and every
/// `locale/client/*.po` in base `etmain` layers (game mods cannot inject UI catalogs).
#[must_use]
pub fn available_languages(vfs: Option<&Vfs>) -> Vec<String> {
    let mut langs: Vec<String> = std::iter::once(DEFAULT_LANGUAGE.to_owned())
        .chain(BUILTIN_CATALOGS.iter().map(|(l, _)| (*l).to_owned()))
        .collect();
    if let Some(files) = vfs.and_then(|v| v.list_base_files(LOCALE_DIR, Some("po")).ok()) {
        for file in files {
            let name = file.rsplit('/').next().unwrap_or(&file);
            if let Some(stem) = name.strip_suffix(".po")
                && !langs.iter().any(|l| l.eq_ignore_ascii_case(stem))
            {
                langs.push(stem.to_owned());
            }
        }
    }
    langs
}

/// Display name for a language code (`de` -> `Deutsch`), else the code itself.
#[must_use]
pub fn language_name(code: &str) -> String {
    let base = language_candidates(code).pop().unwrap_or_default();
    LANGUAGE_NAMES
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(code) || c.eq_ignore_ascii_case(&base))
        .map_or_else(|| code.to_owned(), |(_, n)| (*n).to_owned())
}

/// Registers `cl_lang` and keeps the active catalog in sync with it.
pub struct EtI18nPlugin;

impl Plugin for EtI18nPlugin {
    fn build(&self, app: &mut App) {
        app.add_systems(Startup, register_i18n_cvars_system)
            .add_systems(Update, apply_language_system);
    }
}

/// Registers `cl_lang` / `cl_langDebug`.
pub fn register_i18n_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register(
        "cl_lang",
        DEFAULT_LANGUAGE,
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "cl_langDebug",
        "0",
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
}

/// Reads a client UI locale catalog from `<fs_homepath>/etmain/` first, then base `etmain` VFS
/// layers only so game mods cannot alter ETGold's menu translations.
fn read_base_locale_file(cvars: &CvarRegistry, vfs: Option<&Vfs>, path: &str) -> Option<String> {
    etgold_vfs::normalize_vfs_path(path).ok()?;
    let rel = path.replace('\\', "/");
    if let Some(dir) = crate::cmd::home_base_dir(cvars)
        && let Ok(bytes) = std::fs::read(dir.join(&rel))
    {
        return Some(String::from_utf8_lossy(&bytes).into_owned());
    }
    vfs.and_then(|v| v.read_base_string(&rel).ok())
}

fn register_i18n_cvars_system(mut cvars: ResMut<CvarStore>) {
    register_i18n_cvars(&mut cvars.0);
}

/// Reloads the catalog when `cl_lang` (or the mounted VFS) changes, and keeps the
/// `cl_langDebug` missing-translation log pointed at `<fs_game>/missing_translations_<lang>.txt`.
fn apply_language_system(
    cvars: Res<CvarStore>,
    session: Res<ClientGameSession>,
    vfs: Option<Res<MapVfsResource>>,
    mut last_cvar_gen: Local<Option<u64>>,
    mut applied: Local<Option<(String, bool)>>,
    mut debug_log: Local<Option<PathBuf>>,
) {
    let cvar_gen = cvars.0.generation();
    let has_vfs = session.vfs.is_some();
    let vfs_reloaded = vfs.as_ref().is_some_and(|v| v.is_changed());
    let vfs_presence_changed = applied.as_ref().is_some_and(|(_, prev)| *prev != has_vfs);
    if *last_cvar_gen == Some(cvar_gen) && !vfs_reloaded && !vfs_presence_changed {
        return;
    }
    *last_cvar_gen = Some(cvar_gen);

    let lang = cvars
        .0
        .get_str("cl_lang")
        .map_or(DEFAULT_LANGUAGE, str::trim);
    let log_path = missing_translation_log_path(&cvars.0, lang);
    if *debug_log != log_path {
        set_missing_translation_log(log_path.clone().map(MissingTranslationLog::new));
        if let Some(path) = &log_path {
            info!(path = %path.display(), "cl_langDebug: recording missing translations");
        }
        *debug_log = log_path;
    }
    if !vfs_reloaded
        && applied
            .as_ref()
            .is_some_and(|(prev_lang, prev_vfs)| prev_lang.as_str() == lang && *prev_vfs == has_vfs)
    {
        return;
    }
    let vfs = session.vfs.as_deref();
    let catalog = load_catalog(lang, |path| read_base_locale_file(&cvars.0, vfs, path));
    match &catalog {
        None if !is_english(lang) => {
            warn!(language = %lang, "no {LOCALE_DIR} catalog for cl_lang; using English");
        }
        Some(c) if c.is_empty() => warn!(language = %c.language, "UI catalog has no entries"),
        Some(c) => info!(language = %c.language, entries = c.len(), "UI language loaded"),
        None => {}
    }
    set_catalog(catalog);
    *applied = Some((lang.to_owned(), has_vfs));
}
