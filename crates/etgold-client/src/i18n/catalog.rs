//! Gettext catalog parsing, translation lookup and language selection.

use std::collections::HashMap;
use std::sync::Arc;

/// Upper bound on gettext plural form indices accepted from untrusted `.po` files.
const MAX_PLURAL_FORMS: usize = 16;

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
        let translation = Arc::from(first.as_str());
        if let Some(plural_id) = done.id_plural {
            let mut forms: Vec<Arc<str>> = Vec::new();
            for (idx, text) in strs {
                if forms.len() <= idx {
                    forms.resize_with(idx + 1, || Arc::from(""));
                }
                forms[idx] = Arc::from(text);
            }
            if forms.iter().any(|s| !s.is_empty()) {
                self.plurals
                    .insert(key.clone(), (Arc::from(plural_id), forms));
            }
        }
        self.entries.insert(key, translation);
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
        self.plural_form(msgid, msgid_plural, count)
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
        self.plural_form(msgid, msgid_plural, count).cloned()
    }

    fn plural_form(&self, msgid: &str, msgid_plural: &str, count: usize) -> Option<&Arc<str>> {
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
    }
}

/// Selects the gettext plural form index for `language` and `count`.
#[must_use]
pub fn plural_index(language: &str, count: usize) -> usize {
    let base = base_language(language);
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
    let base = base_language(lang);
    if base != lang {
        out.push(base.to_owned());
    }
    out
}

fn base_language(lang: &str) -> &str {
    let lang = lang.trim();
    match lang.split_once(['_', '-', '.']) {
        Some((base, _)) if !base.is_empty() => base,
        _ => lang,
    }
}

/// Display name for a language code (`de` -> `Deutsch`), else the code itself.
#[must_use]
pub fn language_name(code: &str) -> String {
    let base = base_language(code);
    LANGUAGE_NAMES
        .iter()
        .find(|(c, _)| c.eq_ignore_ascii_case(code) || c.eq_ignore_ascii_case(base))
        .map_or_else(|| code.to_owned(), |(_, n)| (*n).to_owned())
}

#[cfg(test)]
use std::collections::HashSet;

#[cfg(test)]
pub(super) fn parse_pot_template(text: &str) -> (HashSet<String>, HashSet<(String, String)>) {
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
