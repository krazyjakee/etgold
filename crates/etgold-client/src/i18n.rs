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

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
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

/// Folder of the client catalogs (`locale/client`).
pub const LOCALE_DIR: &str = "locale/client";
/// Default `cl_lang`.
pub const DEFAULT_LANGUAGE: &str = "en";
/// Upper bound on gettext plural form indices accepted from untrusted `.po` files.
const MAX_PLURAL_FORMS: usize = 16;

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

/// `.po` parse failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("line {line}: {message}")]
pub struct PoError {
    /// 1-based line number.
    pub line: usize,
    /// What went wrong.
    pub message: String,
}

/// A loaded gettext catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    /// Language the catalog was loaded for.
    pub language: String,
    /// `msgid` (prefixed by `msgctxt` + `\u{4}` when present) to its first `msgstr`.
    entries: HashMap<String, Arc<str>>,
    /// Plural entries keyed by `msgid` (prefixed by `msgctxt` + `\u{4}` when present) to
    /// `(msgid_plural, msgstr[0..n])`.
    plurals: HashMap<String, (Arc<str>, Vec<Arc<str>>)>,
}

#[derive(Debug, Default)]
struct PoEntry {
    context: Option<String>,
    id: Option<String>,
    id_plural: Option<String>,
    strs: Vec<(usize, String)>,
    fuzzy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    None,
    Context,
    Id,
    IdPlural,
    Str(usize),
}

/// Decodes the C escapes gettext allows inside a quoted string.
#[must_use]
pub fn unescape_po(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('a') => out.push('\u{7}'),
            Some('b') => out.push('\u{8}'),
            Some('f') => out.push('\u{c}'),
            Some('v') => out.push('\u{b}'),
            Some(d @ '0'..='7') => {
                let mut value = d.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match chars.peek().and_then(|c| c.to_digit(8)) {
                        Some(v) => {
                            value = value * 8 + v;
                            chars.next();
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(value).unwrap_or('?'));
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Parses a `"..."` token, returning its unescaped content.
fn parse_quoted(raw: &str, line: usize) -> Result<String, PoError> {
    let raw = raw.trim();
    let inner = raw
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .filter(|_| raw.len() >= 2)
        .ok_or_else(|| PoError {
            line,
            message: format!("expected a quoted string, got `{raw}`"),
        })?;
    Ok(unescape_po(inner))
}

impl Catalog {
    /// An empty catalog (every lookup falls back to English).
    #[must_use]
    pub fn empty(language: &str) -> Self {
        Self {
            language: language.to_owned(),
            entries: HashMap::new(),
            plurals: HashMap::new(),
        }
    }

    /// Parses `.po` text. Fuzzy and untranslated entries are skipped.
    pub fn parse(language: &str, text: &str) -> Result<Self, PoError> {
        let mut catalog = Self::empty(language);
        let mut entry = PoEntry::default();
        let mut field = Field::None;
        let mut last_line = 0;
        for (idx, raw_line) in text.lines().enumerate() {
            let line_no = idx + 1;
            last_line = line_no;
            let line = raw_line.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(comment) = line.strip_prefix('#') {
                if comment.starts_with(',') && comment.contains("fuzzy") {
                    catalog.flush(&mut entry);
                    entry.fuzzy = true;
                }
                // `#~` obsolete entries are ignored along with other comments.
                continue;
            }
            if line.starts_with('"') {
                let value = parse_quoted(line, line_no)?;
                let target = match field {
                    Field::None => {
                        return Err(PoError {
                            line: line_no,
                            message: "string continuation without a keyword".to_owned(),
                        });
                    }
                    Field::Context => entry.context.get_or_insert_with(String::new),
                    Field::Id => entry.id.get_or_insert_with(String::new),
                    Field::IdPlural => entry.id_plural.get_or_insert_with(String::new),
                    Field::Str(i) => match entry.strs.iter_mut().find(|(n, _)| *n == i) {
                        Some((_, s)) => s,
                        None => continue,
                    },
                };
                target.push_str(&value);
                continue;
            }
            let (keyword, rest) =
                line.split_once(|c: char| c.is_whitespace())
                    .ok_or_else(|| PoError {
                        line: line_no,
                        message: format!("unexpected `{line}`"),
                    })?;
            let value = parse_quoted(rest, line_no)?;
            match keyword {
                "msgctxt" => {
                    catalog.flush(&mut entry);
                    entry.context = Some(value);
                    field = Field::Context;
                }
                "msgid" => {
                    if entry.id.is_some() {
                        catalog.flush(&mut entry);
                    }
                    entry.id = Some(value);
                    field = Field::Id;
                }
                "msgid_plural" => {
                    entry.id_plural = Some(value);
                    field = Field::IdPlural;
                }
                "msgstr" => {
                    entry.strs.push((0, value));
                    field = Field::Str(0);
                }
                kw => {
                    let index = kw
                        .strip_prefix("msgstr[")
                        .and_then(|r| r.strip_suffix(']'))
                        .and_then(|n| n.parse::<usize>().ok())
                        .ok_or_else(|| PoError {
                            line: line_no,
                            message: format!("unknown keyword `{kw}`"),
                        })?;
                    if index >= MAX_PLURAL_FORMS {
                        return Err(PoError {
                            line: line_no,
                            message: format!(
                                "plural index {index} exceeds maximum ({MAX_PLURAL_FORMS})"
                            ),
                        });
                    }
                    entry.strs.push((index, value));
                    field = Field::Str(index);
                }
            }
        }
        if entry.id.is_some() && entry.strs.is_empty() {
            return Err(PoError {
                line: last_line,
                message: "msgid without msgstr".to_owned(),
            });
        }
        catalog.flush(&mut entry);
        Ok(catalog)
    }

    fn flush(&mut self, entry: &mut PoEntry) {
        let done = std::mem::take(entry);
        let Some(id) = done.id else {
            return;
        };
        // An empty msgid is the header entry.
        if id.is_empty() || done.fuzzy {
            return;
        }
        let mut strs = done.strs;
        strs.sort_by_key(|(i, _)| *i);
        let Some((_, first)) = strs.first() else {
            return;
        };
        if first.is_empty() {
            return;
        }
        let key = match done.context {
            Some(ctx) => format!("{ctx}\u{4}{id}"),
            None => id,
        };
        self.entries.insert(key.clone(), Arc::from(first.as_str()));
        if let Some(plural_id) = done.id_plural {
            let mut forms = Vec::new();
            for (idx, text) in strs {
                if forms.len() <= idx {
                    forms.resize_with(idx + 1, || Arc::from(""));
                }
                forms[idx] = Arc::from(text);
            }
            if forms.iter().any(|s| !s.is_empty()) {
                self.plurals.insert(key, (Arc::from(plural_id), forms));
            }
        }
    }

    /// Number of translated entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the catalog has no translations.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterator over translated singular keys (`msgid`, prefixed by `msgctxt\u{4}` when present).
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Iterator over translated plural entries as `(msgid, msgid_plural, forms)`.
    pub fn plural_entries(&self) -> impl Iterator<Item = (&str, &str, &[Arc<str>])> {
        self.plurals
            .iter()
            .map(|(k, (p, forms))| (k.as_str(), p.as_ref(), forms.as_slice()))
    }

    /// Translation of `msgid`, if any.
    #[must_use]
    pub fn translate(&self, msgid: &str) -> Option<&str> {
        self.entries.get(msgid).map(Arc::as_ref)
    }

    /// Shared `Arc<str>` translation of `msgid`, if any (zero heap allocation on hit).
    #[must_use]
    pub fn translate_arc(&self, msgid: &str) -> Option<Arc<str>> {
        self.entries.get(msgid).map(Arc::clone)
    }

    /// Plural translation of `(msgid, msgid_plural)` for `count`, if present and non-empty.
    #[must_use]
    pub fn translate_plural(&self, msgid: &str, msgid_plural: &str, count: usize) -> Option<&str> {
        let (stored_plural, forms) = self.plurals.get(msgid)?;
        if stored_plural.as_ref() != msgid_plural {
            return None;
        }
        let idx = plural_index(&self.language, count);
        forms
            .get(idx)
            .filter(|s| !s.is_empty())
            .or_else(|| forms.last().filter(|s| !s.is_empty()))
            .or_else(|| forms.first().filter(|s| !s.is_empty()))
            .map(Arc::as_ref)
    }

    /// Shared `Arc<str>` plural translation of `(msgid, msgid_plural)` for `count`
    /// (zero heap allocation on hit).
    #[must_use]
    pub fn translate_plural_arc(
        &self,
        msgid: &str,
        msgid_plural: &str,
        count: usize,
    ) -> Option<Arc<str>> {
        let (stored_plural, forms) = self.plurals.get(msgid)?;
        if stored_plural.as_ref() != msgid_plural {
            return None;
        }
        let idx = plural_index(&self.language, count);
        forms
            .get(idx)
            .filter(|s| !s.is_empty())
            .or_else(|| forms.last().filter(|s| !s.is_empty()))
            .or_else(|| forms.first().filter(|s| !s.is_empty()))
            .map(Arc::clone)
    }
}

/// Selects the gettext plural form index for `language` and `count`.
#[must_use]
pub fn plural_index(language: &str, count: usize) -> usize {
    let base = language_candidates(language).pop().unwrap_or_default();
    if base.eq_ignore_ascii_case("fr") {
        usize::from(count > 1)
    } else if base.eq_ignore_ascii_case("pl") {
        if count == 1 {
            0
        } else if (2..=4).contains(&(count % 10)) && !(12..=14).contains(&(count % 100)) {
            1
        } else {
            2
        }
    } else if base.eq_ignore_ascii_case("ru") {
        if count % 10 == 1 && count % 100 != 11 {
            0
        } else if (2..=4).contains(&(count % 10)) && !(12..=14).contains(&(count % 100)) {
            1
        } else {
            2
        }
    } else if base.eq_ignore_ascii_case("cs") {
        if count == 1 {
            0
        } else if (2..=4).contains(&count) {
            1
        } else {
            2
        }
    } else {
        usize::from(count != 1)
    }
}

/// Whether `lang` needs no catalog (`I18N_LanguageIsEnglish`).
#[must_use]
pub fn is_english(lang: &str) -> bool {
    let lang = lang.trim();
    lang.is_empty()
        || lang.eq_ignore_ascii_case("en")
        || lang
            .get(..3)
            .is_some_and(|p| p.eq_ignore_ascii_case("en_") || p.eq_ignore_ascii_case("en-"))
}

/// Catalog names to try for `lang`: the exact name, then the part before `_`, `-` or `.`
/// (`de_DE.UTF-8` -> `de_DE.UTF-8`, `de`).
#[must_use]
pub fn language_candidates(lang: &str) -> Vec<String> {
    let lang = lang.trim();
    let mut out = Vec::new();
    if lang.is_empty() {
        return out;
    }
    out.push(lang.to_owned());
    if let Some(cut) = lang.find(['_', '-', '.']) {
        let base = &lang[..cut];
        if !base.is_empty() && !base.eq_ignore_ascii_case(lang) {
            out.push(base.to_owned());
        }
    }
    out
}

/// Loads the catalog for `lang`: `read("locale/client/<candidate>.po")` (home path / VFS) first,
/// then the built-in catalogs. `None` for English or when nothing is found.
pub fn load_catalog(lang: &str, read: impl Fn(&str) -> Option<String>) -> Option<Catalog> {
    if is_english(lang) {
        return None;
    }
    for candidate in language_candidates(lang) {
        if !candidate
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'))
        {
            continue;
        }
        let text = read(&format!("{LOCALE_DIR}/{candidate}.po")).or_else(|| {
            BUILTIN_CATALOGS
                .iter()
                .find(|(l, _)| l.eq_ignore_ascii_case(&candidate))
                .map(|(_, t)| (*t).to_owned())
        });
        if let Some(text) = text {
            match Catalog::parse(lang, &text) {
                Ok(catalog) => return Some(catalog),
                Err(err) => warn!("{LOCALE_DIR}/{candidate}.po: {err}"),
            }
        }
    }
    None
}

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

#[cfg(test)]
mod tests {
    use super::*;

    const PO: &str = r#"# German test catalog
msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"
"Plural-Forms: nplurals=2; plural=(n != 1);\n"

#: ui/browser.rs:1
msgid "QUIT TO DESKTOP"
msgstr "ZUM DESKTOP"

msgid "Say \"hi\"\tnow"
msgstr ""
"Sag \"hallo\"\t"
"jetzt\n"

#, fuzzy
msgid "Fuzzy"
msgstr "Unscharf"

msgid "Untranslated"
msgstr ""

msgctxt "menu"
msgid "Back"
msgstr "Zurück"

msgid "%d player"
msgid_plural "%d players"
msgstr[0] "%d Spieler"
msgstr[1] "%d Spielerinnen"
"#;

    #[test]
    fn po_entries_escapes_and_flags() {
        let c = Catalog::parse("de", PO).unwrap();
        assert_eq!(c.translate("QUIT TO DESKTOP"), Some("ZUM DESKTOP"));
        assert_eq!(
            c.translate("Say \"hi\"\tnow"),
            Some("Sag \"hallo\"\tjetzt\n")
        );
        assert_eq!(c.translate("Fuzzy"), None, "fuzzy entries are skipped");
        assert_eq!(c.translate("Untranslated"), None);
        assert_eq!(
            c.translate("Back"),
            None,
            "context entries need the context"
        );
        let back = c.entries.get("menu\u{4}Back").map(Arc::as_ref);
        assert_eq!(back, Some("Zurück"), "pgettext key");
        assert_eq!(c.len(), 4);
        assert_eq!(unescape_po(r"a\101\\b\x"), "aA\\bx");
    }

    #[test]
    fn po_errors_report_lines() {
        let err = Catalog::parse("x", "msgid \"a\"\nmsgstr unquoted\n").unwrap_err();
        assert_eq!(err.line, 2);
        let err = Catalog::parse("x", "\"orphan\"\n").unwrap_err();
        assert_eq!(err.line, 1);
        assert!(Catalog::parse("x", "msgid \"a\"\n").is_err());
        assert!(Catalog::parse("x", "msgfoo \"a\"\n").is_err());
    }

    #[test]
    fn language_fallbacks() {
        assert!(is_english("en") && is_english("en_GB") && is_english(""));
        assert!(!is_english("de") && !is_english("eng"));
        assert_eq!(
            language_candidates("de_DE.UTF-8"),
            vec!["de_DE.UTF-8", "de"]
        );
        assert_eq!(language_candidates("fr"), vec!["fr"]);
        assert_eq!(language_name("de_AT"), "Deutsch");
        assert_eq!(language_name("xx"), "xx");

        // VFS / home path first, then the base language, then the built-ins.
        let vfs_po = "msgid \"Credits\"\nmsgstr \"Mitwirkende (VFS)\"\n";
        let read = |p: &str| (p == "locale/client/de.po").then(|| vfs_po.to_owned());
        let c = load_catalog("de_DE", read).unwrap();
        assert_eq!(c.translate("Credits"), Some("Mitwirkende (VFS)"));
        let c = load_catalog("fr_FR", |_| None).unwrap();
        assert!(!c.is_empty(), "built-in French catalog");
        assert!(load_catalog("en_US", |_| None).is_none());
        assert!(load_catalog("../../etc", |_| None).is_none());
    }

    #[test]
    fn builtin_catalogs_parse() {
        for (lang, text) in BUILTIN_CATALOGS {
            let c = Catalog::parse(lang, text).unwrap();
            assert!(c.translate("CREDITS").is_some(), "{lang}");
        }
    }

    #[test]
    fn global_lookup_falls_back_to_english() {
        // A msgid no other test uses, so parallel tests can't interfere.
        let key = "i18n-global-test-msgid";
        assert_eq!(tr(key), key);
        assert!(matches!(tr_cow(key), Cow::Borrowed(s) if s == key));
        assert!(matches!(tr_shared(key), TrStr::Borrowed(s) if s == key));
        assert_eq!(substitute("%s of %s (%s)", &["1", "%s"]), "1 of %s (%s)");
    }

    #[test]
    fn tr_cow_tr_shared_and_catalog_generation_track_active_catalog() {
        let _lock = GLOBAL_CATALOG_TEST_LOCK.lock().unwrap();
        struct ResetCatalogGuard;
        impl Drop for ResetCatalogGuard {
            fn drop(&mut self) {
                set_catalog(None);
            }
        }

        let key = "i18n-fast-path-unique-key";
        let miss = "i18n-fast-path-unique-miss";
        let _guard = ResetCatalogGuard;
        set_catalog(None);

        let gen0 = catalog_generation();
        assert!(matches!(tr_cow(key), Cow::Borrowed(s) if s == key));
        assert!(matches!(tr_shared(key), TrStr::Borrowed(s) if s == key));
        assert_eq!(with_tr(key, str::len), key.len());

        let po = format!("msgid \"{key}\"\nmsgstr \"Schnellpfad %s\"\n");
        let cat = Catalog::parse("de", &po).unwrap();
        set_catalog(Some(cat));

        let gen1 = catalog_generation();
        assert!(gen1 > gen0);
        assert!(matches!(tr_cow(key), Cow::Owned(ref s) if s == "Schnellpfad %s"));
        assert!(matches!(tr_cow(miss), Cow::Borrowed(s) if s == miss));
        assert!(matches!(tr_shared(key), TrStr::Shared(ref s) if &**s == "Schnellpfad %s"));
        assert!(matches!(tr_shared(miss), TrStr::Borrowed(s) if s == miss));
        assert_eq!(tr_fmt(key, &["42"]), "Schnellpfad 42");

        set_catalog(None);
        assert!(catalog_generation() > gen1);
        assert!(matches!(tr_cow(key), Cow::Borrowed(s) if s == key));
    }

    #[test]
    fn cl_lang_debug_appends_each_missing_msgid_once() {
        let dir = std::env::temp_dir().join(format!("etgold-langdebug-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut reg = CvarRegistry::new();
        register_i18n_cvars(&mut reg);
        reg.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
        reg.register("fs_game", "etmain", CvarFlags::INIT).unwrap();
        reg.set("fs_homepath", dir.to_str().unwrap()).unwrap();
        assert_eq!(
            missing_translation_log_path(&reg, "de"),
            None,
            "cl_langDebug 0"
        );
        reg.set("cl_langDebug", "1").unwrap();
        assert_eq!(missing_translation_log_path(&reg, "en"), None, "English");
        assert_eq!(missing_translation_log_path(&reg, "../x"), None);
        let path = missing_translation_log_path(&reg, "de").unwrap();
        assert_eq!(path, dir.join("etmain/missing_translations_de.txt"));

        let mut log = MissingTranslationLog::new(path.clone());
        assert!(log.record("QUIT TO DESKTOP").unwrap());
        assert!(!log.record("QUIT TO DESKTOP").unwrap(), "deduplicated");
        assert!(!log.record("").unwrap());
        assert!(log.record("Say \"hi\"").unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "TRANSLATE(\"QUIT TO DESKTOP\");\nTRANSLATE(\"Say \"hi\"\");\n"
        );
        // A new session appends (`FS_APPEND`).
        assert!(
            MissingTranslationLog::new(path.clone())
                .record("Back")
                .unwrap()
        );
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .ends_with("TRANSLATE(\"Back\");\n")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mod_locale_catalogs_are_ignored_and_lang_cvars_are_protected() {
        let root =
            std::env::temp_dir().join(format!("etgold-i18n-mod-isolation-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (base, home) = (root.join("base"), root.join("home"));
        std::fs::create_dir_all(base.join("etmain/locale/client")).unwrap();
        std::fs::create_dir_all(home.join("etmain/locale/client")).unwrap();
        std::fs::create_dir_all(home.join("jaymod/locale/client")).unwrap();

        std::fs::write(
            home.join("jaymod/locale/client/de.po"),
            "msgid \"CREDITS\"\nmsgstr \"MOD_CREDITS\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join("jaymod/locale/client/zz.po"),
            "msgid \"CREDITS\"\nmsgstr \"MOD_ONLY_LANG\"\n",
        )
        .unwrap();
        std::fs::write(
            base.join("etmain/locale/client/it.po"),
            "msgid \"CREDITS\"\nmsgstr \"Riconoscimenti\"\n",
        )
        .unwrap();

        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "jaymod")).unwrap();
        let langs = available_languages(Some(&vfs));
        assert!(langs.iter().any(|l| l == "it"));
        assert!(!langs.iter().any(|l| l == "zz"));

        let mut reg = CvarRegistry::new();
        register_i18n_cvars(&mut reg);
        assert!(
            reg.get("cl_lang")
                .is_some_and(|c| c.flags().contains(CvarFlags::PROTECTED))
        );
        assert!(
            reg.get("cl_langDebug")
                .is_some_and(|c| c.flags().contains(CvarFlags::PROTECTED))
        );
        reg.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
        reg.register("fs_game", "jaymod", CvarFlags::INIT).unwrap();
        reg.set("fs_homepath", home.to_str().unwrap()).unwrap();

        assert_eq!(
            read_base_locale_file(&reg, Some(&vfs), "locale/client/de.po"),
            None
        );
        assert!(
            read_base_locale_file(&reg, Some(&vfs), "locale/client/it.po")
                .is_some_and(|s| s.contains("Riconoscimenti"))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    static GLOBAL_CATALOG_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn plural_rules_and_catalog_lookup() {
        // German/English/Spanish: singular only for 1.
        assert_eq!(plural_index("de", 0), 1);
        assert_eq!(plural_index("de", 1), 0);
        assert_eq!(plural_index("de", 2), 1);
        assert_eq!(plural_index("es", 0), 1);
        assert_eq!(plural_index("es", 1), 0);

        // French: 0 and 1 use form 0, 2+ use form 1.
        assert_eq!(plural_index("fr", 0), 0);
        assert_eq!(plural_index("fr", 1), 0);
        assert_eq!(plural_index("fr", 2), 1);
        assert_eq!(plural_index("fr_FR", 0), 0);

        // Polish: 1 -> 0; 2..=4, 22..=24 -> 1; 0, 5..=21, 25 -> 2.
        assert_eq!(plural_index("pl", 1), 0);
        assert_eq!(plural_index("pl", 2), 1);
        assert_eq!(plural_index("pl", 4), 1);
        assert_eq!(plural_index("pl", 22), 1);
        assert_eq!(plural_index("pl", 0), 2);
        assert_eq!(plural_index("pl", 5), 2);
        assert_eq!(plural_index("pl", 12), 2);
        assert_eq!(plural_index("pl", 14), 2);
        assert_eq!(plural_index("pl", 25), 2);

        // Direct catalog plural lookup (Polish 3 forms).
        let pl_po = r#"
msgid "%s player"
msgid_plural "%s players"
msgstr[0] "%s gracz"
msgstr[1] "%s graczy (2-4)"
msgstr[2] "%s graczy"
"#;
        let pl_cat = Catalog::parse("pl", pl_po).unwrap();
        assert_eq!(
            pl_cat.translate_plural("%s player", "%s players", 1),
            Some("%s gracz")
        );
        assert_eq!(
            pl_cat.translate_plural("%s player", "%s players", 3),
            Some("%s graczy (2-4)")
        );
        assert_eq!(
            pl_cat.translate_plural("%s player", "%s players", 5),
            Some("%s graczy")
        );
        assert_eq!(
            pl_cat.translate_plural("%s player", "wrong plural", 2),
            None
        );

        // Guard against untrusted huge plural indices.
        assert!(
            Catalog::parse(
                "x",
                "msgid \"a\"\nmsgid_plural \"b\"\nmsgstr[999999] \"oom\"\n"
            )
            .is_err()
        );

        // Global `tr_plural`, `tr_plural_fmt`, `tr_n`, `tr_plural_shared` using unique test keys.
        let _lock = GLOBAL_CATALOG_TEST_LOCK.lock().unwrap();
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                set_catalog(None);
            }
        }
        let _guard = ResetGuard;
        set_catalog(None);

        let sg = "i18n-plural-unique %s map";
        let pl = "i18n-plural-unique %s maps";
        assert_eq!(tr_plural(sg, pl, 1), sg);
        assert_eq!(tr_plural(sg, pl, 0), pl);
        assert_eq!(tr_n(sg, pl, 1), "i18n-plural-unique 1 map");
        assert_eq!(tr_n(sg, pl, 4), "i18n-plural-unique 4 maps");
        assert!(matches!(tr_plural_shared(sg, pl, 1), TrStr::Borrowed(s) if s == sg));
        assert!(matches!(tr_plural_shared(sg, pl, 2), TrStr::Borrowed(s) if s == pl));

        let de_po = format!(
            "msgid \"{sg}\"\nmsgid_plural \"{pl}\"\n\
             msgstr[0] \"%s Karte\"\nmsgstr[1] \"%s Karten\"\n"
        );
        set_catalog(Some(Catalog::parse("de", &de_po).unwrap()));
        assert_eq!(tr_plural(sg, pl, 1), "%s Karte");
        assert_eq!(tr_plural(sg, pl, 0), "%s Karten");
        assert_eq!(tr_n(sg, pl, 1), "1 Karte");
        assert_eq!(tr_n(sg, pl, 3), "3 Karten");
        assert_eq!(tr_plural_fmt(sg, pl, 2, &["2"]), "2 Karten");
        assert!(matches!(
            tr_plural_shared(sg, pl, 2),
            TrStr::Shared(ref s) if &**s == "%s Karten"
        ));
    }

    fn parse_pot_template(text: &str) -> (HashSet<String>, HashSet<(String, String)>) {
        let mut singular = HashSet::new();
        let mut plural = HashSet::new();
        let mut cur_id: Option<String> = None;
        let mut cur_plural: Option<String> = None;
        let mut field = Field::None;

        let flush = |id: &mut Option<String>,
                     pl: &mut Option<String>,
                     singular: &mut HashSet<String>,
                     plural: &mut HashSet<(String, String)>| {
            let Some(id_val) = id.take() else {
                *pl = None;
                return;
            };
            let pl_val = pl.take();
            if id_val.is_empty() {
                return;
            }
            if let Some(p) = pl_val {
                plural.insert((id_val, p));
            } else {
                singular.insert(id_val);
            }
        };

        for (idx, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('"') {
                let val = parse_quoted(line, idx + 1).expect("valid quoted pot string");
                match field {
                    Field::Id => cur_id.get_or_insert_with(String::new).push_str(&val),
                    Field::IdPlural => cur_plural.get_or_insert_with(String::new).push_str(&val),
                    _ => {}
                }
                continue;
            }
            let (kw, rest) = line
                .split_once(|c: char| c.is_whitespace())
                .expect("valid pot line");
            let val = parse_quoted(rest, idx + 1).expect("valid pot string");
            match kw {
                "msgid" => {
                    flush(&mut cur_id, &mut cur_plural, &mut singular, &mut plural);
                    cur_id = Some(val);
                    field = Field::Id;
                }
                "msgid_plural" => {
                    cur_plural = Some(val);
                    field = Field::IdPlural;
                }
                _ => field = Field::None,
            }
        }
        flush(&mut cur_id, &mut cur_plural, &mut singular, &mut plural);
        (singular, plural)
    }

    #[test]
    fn builtin_catalogs_cover_pot_template_completely() {
        const POT: &str = include_str!("../assets/locale/client/etgold-client.pot");
        let (pot_singular, pot_plural) = parse_pot_template(POT);
        assert!(
            !pot_singular.is_empty(),
            "etgold-client.pot must contain extracted UI keys"
        );
        assert!(
            !pot_plural.is_empty(),
            "etgold-client.pot must contain extracted plural UI keys"
        );

        let expected_all: HashSet<String> = pot_singular
            .iter()
            .cloned()
            .chain(pot_plural.iter().map(|(s, _)| s.clone()))
            .collect();

        for (lang, text) in BUILTIN_CATALOGS {
            let cat = Catalog::parse(lang, text).unwrap_or_else(|e| panic!("{lang}.po: {e}"));
            let actual_keys: HashSet<String> = cat.keys().map(str::to_owned).collect();

            let missing: Vec<&String> = expected_all.difference(&actual_keys).collect();
            assert!(
                missing.is_empty(),
                "{lang}.po is missing {} keys from etgold-client.pot: {missing:?}",
                missing.len()
            );

            let stale: Vec<&String> = actual_keys.difference(&expected_all).collect();
            assert!(
                stale.is_empty(),
                "{lang}.po has {} stale keys not in etgold-client.pot: {stale:?}",
                stale.len()
            );

            let min_forms = if *lang == "pl" { 3 } else { 2 };
            for (sg, pl) in &pot_plural {
                let forms = cat
                    .plural_entries()
                    .find(|(k, p, _)| k == sg && p == pl)
                    .map(|(_, _, f)| f)
                    .unwrap_or_else(|| {
                        panic!("{lang}.po is missing plural entry ({sg:?}, {pl:?})")
                    });
                assert!(
                    forms.len() >= min_forms
                        && forms.iter().take(min_forms).all(|s| !s.is_empty()),
                    "{lang}.po plural entry ({sg:?}, {pl:?}) needs {min_forms} non-empty forms, \
                     got {forms:?}"
                );
            }
        }
    }
}
