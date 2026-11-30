//! UI localisation (#107), after ET:Legacy `src/qcommon/i18n.c` (`I18N_LoadCatalog`,
//! `I18N_Translate`) and `options_system_language.menu` (`cl_lang`).
//!
//! - Catalogs are gettext `.po` files at `locale/client/<lang>.po`, read from
//!   `fs_homepath/<fs_game>/` first and then the VFS; `de_DE` falls back to `de`. A few
//!   catalogs ship built into the client (`assets/locale/client/`).
//! - [`tr`] / [`trn`] look a string up in the active catalog and fall back to the English
//!   `msgid`. They are free functions over a global catalog so any UI file can call them
//!   without new system parameters.
//! - Changing `cl_lang` reloads the catalog on the next frame: menu labels switch live.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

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

// ---------------------------------------------------------------------------------------------
// Plural-Forms expressions
// ---------------------------------------------------------------------------------------------

/// A parsed gettext `plural=` C expression over `n`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluralExpr {
    /// The `n` variable.
    N,
    /// An integer literal.
    Num(u64),
    /// `!e`.
    Not(Box<PluralExpr>),
    /// A binary operator.
    Binary(&'static str, Box<PluralExpr>, Box<PluralExpr>),
    /// `c ? a : b`.
    Ternary(Box<PluralExpr>, Box<PluralExpr>, Box<PluralExpr>),
}

impl PluralExpr {
    /// Parses a gettext plural expression such as `(n != 1)` or
    /// `n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2`.
    pub fn parse(src: &str) -> Result<Self, String> {
        let tokens = tokenize_plural(src)?;
        let mut parser = PluralParser { tokens, pos: 0 };
        let expr = parser.ternary()?;
        if parser.pos != parser.tokens.len() {
            return Err(format!("unexpected '{}'", parser.tokens[parser.pos]));
        }
        Ok(expr)
    }

    /// Evaluates the expression for `n`.
    #[must_use]
    pub fn eval(&self, n: u64) -> u64 {
        match self {
            Self::N => n,
            Self::Num(v) => *v,
            Self::Not(e) => u64::from(e.eval(n) == 0),
            Self::Ternary(c, a, b) => {
                if c.eval(n) != 0 {
                    a.eval(n)
                } else {
                    b.eval(n)
                }
            }
            Self::Binary(op, a, b) => {
                let (a, b) = (a.eval(n), b.eval(n));
                match *op {
                    "||" => u64::from(a != 0 || b != 0),
                    "&&" => u64::from(a != 0 && b != 0),
                    "==" => u64::from(a == b),
                    "!=" => u64::from(a != b),
                    "<" => u64::from(a < b),
                    ">" => u64::from(a > b),
                    "<=" => u64::from(a <= b),
                    ">=" => u64::from(a >= b),
                    "+" => a.wrapping_add(b),
                    "-" => a.wrapping_sub(b),
                    "*" => a.wrapping_mul(b),
                    "/" => a.checked_div(b).unwrap_or(0),
                    "%" => a.checked_rem(b).unwrap_or(0),
                    _ => 0,
                }
            }
        }
    }
}

fn tokenize_plural(src: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
        } else {
            let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
            if ["||", "&&", "==", "!=", "<=", ">="].contains(&two.as_str()) {
                tokens.push(two);
                i += 2;
            } else if "n?:!<>+-*/%()".contains(c) {
                tokens.push(c.to_string());
                i += 1;
            } else {
                return Err(format!("unexpected character '{c}'"));
            }
        }
    }
    Ok(tokens)
}

struct PluralParser {
    tokens: Vec<String>,
    pos: usize,
}

impl PluralParser {
    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.pos).map(String::as_str)
    }

    fn eat(&mut self, tok: &str) -> bool {
        if self.peek() == Some(tok) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn ternary(&mut self) -> Result<PluralExpr, String> {
        let cond = self.binary(0)?;
        if !self.eat("?") {
            return Ok(cond);
        }
        let a = self.ternary()?;
        if !self.eat(":") {
            return Err("expected ':'".to_owned());
        }
        let b = self.ternary()?;
        Ok(PluralExpr::Ternary(
            Box::new(cond),
            Box::new(a),
            Box::new(b),
        ))
    }

    /// Precedence climbing over the binary operator levels (lowest first).
    fn binary(&mut self, level: usize) -> Result<PluralExpr, String> {
        const LEVELS: &[&[&str]] = &[
            &["||"],
            &["&&"],
            &["==", "!="],
            &["<", ">", "<=", ">="],
            &["+", "-"],
            &["*", "/", "%"],
        ];
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut lhs = self.binary(level + 1)?;
        while let Some(op) = self
            .peek()
            .and_then(|t| ops.iter().find(|o| **o == t).copied())
        {
            self.pos += 1;
            let rhs = self.binary(level + 1)?;
            lhs = PluralExpr::Binary(op, Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<PluralExpr, String> {
        if self.eat("!") {
            return Ok(PluralExpr::Not(Box::new(self.unary()?)));
        }
        if self.eat("(") {
            let e = self.ternary()?;
            if !self.eat(")") {
                return Err("expected ')'".to_owned());
            }
            return Ok(e);
        }
        if self.eat("n") {
            return Ok(PluralExpr::N);
        }
        match self.peek() {
            Some(t) if t.chars().all(|c| c.is_ascii_digit()) => {
                let v = t.parse().map_err(|_| format!("bad number '{t}'"))?;
                self.pos += 1;
                Ok(PluralExpr::Num(v))
            }
            Some(t) => Err(format!("unexpected '{t}'")),
            None => Err("unexpected end of expression".to_owned()),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// .po catalogs
// ---------------------------------------------------------------------------------------------

/// A loaded gettext catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    /// Language the catalog was loaded for.
    pub language: String,
    /// `msgid` (prefixed by `msgctxt` + `\u{4}` when present) to `msgstr[]`.
    entries: HashMap<String, Vec<String>>,
    /// `nplurals` from the `Plural-Forms` header.
    nplurals: usize,
    /// `plural=` expression; `n != 1` when absent.
    plural: Option<PluralExpr>,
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
            nplurals: 2,
            plural: None,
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
        if id.is_empty() {
            // The header entry.
            if let Some((_, header)) = done.strs.first() {
                self.apply_header(header);
            }
            return;
        }
        if done.fuzzy {
            return;
        }
        let mut strs = done.strs;
        strs.sort_by_key(|(i, _)| *i);
        let strs: Vec<String> = strs.into_iter().map(|(_, s)| s).collect();
        if strs.iter().all(String::is_empty) {
            return;
        }
        let key = match done.context {
            Some(ctx) => format!("{ctx}\u{4}{id}"),
            None => id,
        };
        self.entries.insert(key, strs);
    }

    fn apply_header(&mut self, header: &str) {
        for line in header.lines() {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if !name.trim().eq_ignore_ascii_case("Plural-Forms") {
                continue;
            }
            for part in value.split(';') {
                let Some((k, v)) = part.split_once('=') else {
                    continue;
                };
                match k.trim() {
                    "nplurals" => self.nplurals = v.trim().parse().unwrap_or(2).max(1),
                    "plural" => self.plural = PluralExpr::parse(v.trim()).ok(),
                    _ => {}
                }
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

    /// Plural form index for `n` (`plural=` expression, clamped to `nplurals`).
    #[must_use]
    pub fn plural_index(&self, n: u64) -> usize {
        let index = match &self.plural {
            Some(expr) => expr.eval(n),
            None => u64::from(n != 1),
        };
        usize::try_from(index)
            .unwrap_or(0)
            .min(self.nplurals.saturating_sub(1))
    }

    /// Translation of `msgid`, if any.
    #[must_use]
    pub fn translate(&self, msgid: &str) -> Option<&str> {
        self.entries
            .get(msgid)
            .and_then(|s| s.first())
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Plural translation of `msgid` for `n` (`ngettext`).
    #[must_use]
    pub fn translate_plural(&self, msgid: &str, n: u64) -> Option<&str> {
        let forms = self.entries.get(msgid)?;
        forms
            .get(self.plural_index(n))
            .map(String::as_str)
            .filter(|s| !s.is_empty())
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

// ---------------------------------------------------------------------------------------------
// Global lookup
// ---------------------------------------------------------------------------------------------

static ACTIVE: RwLock<Option<Catalog>> = RwLock::new(None);

/// Installs `catalog` as the active translation table (`None` = English).
pub fn set_catalog(catalog: Option<Catalog>) {
    if let Ok(mut active) = ACTIVE.write() {
        *active = catalog;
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

/// Translates a UI string (`I18N_Translate`, `__()`), falling back to `msgid`.
#[must_use]
pub fn tr(msgid: &str) -> String {
    let Ok(active) = ACTIVE.read() else {
        return msgid.to_owned();
    };
    let Some(catalog) = active.as_ref() else {
        return msgid.to_owned();
    };
    if let Some(text) = catalog.translate(msgid) {
        return text.to_owned();
    }
    drop(active);
    record_missing(msgid);
    msgid.to_owned()
}

/// [`tr`] then substitutes each `%s` in order with `args`.
#[must_use]
pub fn tr_fmt(msgid: &str, args: &[&str]) -> String {
    substitute(&tr(msgid), args)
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

/// Plural-aware translation (`ngettext`); English falls back to `singular` for `n == 1`.
#[must_use]
pub fn trn(singular: &str, plural: &str, n: u64) -> String {
    let fallback = || if n == 1 { singular } else { plural }.to_owned();
    let Ok(active) = ACTIVE.read() else {
        return fallback();
    };
    let Some(catalog) = active.as_ref() else {
        return fallback();
    };
    if let Some(text) = catalog.translate_plural(singular, n) {
        return text.to_owned();
    }
    drop(active);
    record_missing(singular);
    fallback()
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

// ---------------------------------------------------------------------------------------------
// Bevy
// ---------------------------------------------------------------------------------------------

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
        let back = c.entries.get("menu\u{4}Back").and_then(|s| s.first());
        assert_eq!(back.map(String::as_str), Some("Zurück"), "pgettext key");
        assert_eq!(c.len(), 4);
        assert_eq!(unescape_po(r"a\101\\b\x"), "aA\\bx");
    }

    #[test]
    fn po_plurals() {
        let c = Catalog::parse("de", PO).unwrap();
        assert_eq!(c.translate_plural("%d player", 1), Some("%d Spieler"));
        assert_eq!(c.translate_plural("%d player", 0), Some("%d Spielerinnen"));
        assert_eq!(c.translate_plural("%d player", 5), Some("%d Spielerinnen"));

        // Polish three-form rule.
        let pl = "msgid \"\"\nmsgstr \"Plural-Forms: nplurals=3; plural=(n==1 ? 0 : n%10>=2 && \
                  n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2);\\n\"\n\n\
                  msgid \"file\"\nmsgid_plural \"files\"\n\
                  msgstr[0] \"plik\"\nmsgstr[1] \"pliki\"\nmsgstr[2] \"plików\"\n";
        let c = Catalog::parse("pl", pl).unwrap();
        let forms: Vec<_> = [1, 2, 4, 5, 12, 22, 25, 101]
            .iter()
            .map(|&n| c.plural_index(n))
            .collect();
        assert_eq!(forms, vec![0, 1, 1, 2, 2, 1, 2, 2]);
        assert_eq!(c.translate_plural("file", 22), Some("pliki"));
        assert_eq!(PluralExpr::parse("n > 1").unwrap().eval(2), 1);
        assert_eq!(PluralExpr::parse("!(n % 10)").unwrap().eval(20), 1);
        assert!(PluralExpr::parse("n ? 1").is_err());
        assert!(PluralExpr::parse("n $ 2").is_err());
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
        assert_eq!(trn("1 thing", "many things", 3), "many things");
        assert_eq!(substitute("%s of %s (%s)", &["1", "%s"]), "1 of %s (%s)");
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
}
