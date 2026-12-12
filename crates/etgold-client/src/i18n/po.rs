//! Gettext `.po` catalog parser, plural-rule selector, and language fallback resolution.

use std::collections::HashMap;
use std::sync::Arc;

use tracing::warn;

use super::{BUILTIN_CATALOGS, LOCALE_DIR};

/// Upper bound on gettext plural form indices accepted from untrusted `.po` files.
const MAX_PLURAL_FORMS: usize = 16;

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
    pub(super) entries: HashMap<String, Arc<str>>,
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
pub(super) enum Field {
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
pub(super) fn parse_quoted(raw: &str, line: usize) -> Result<String, PoError> {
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
            let mut forms: Vec<Arc<str>> = Vec::new();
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
