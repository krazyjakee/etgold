//! Producer -> consumer wiring gate (#112, hardened in #130).
//!
//! Static source and integration gate verifying that client/cgame wiring cannot silently rot:
//!
//! - every `CGameRenderEvent`, `CGameAudioEvent`, `VfxKind`, and `DecalKind` variant defined in
//!   `etgold-cgame/src/engine_api.rs` has BOTH a producer in `etgold-cgame/src/` AND a consumer in
//!   `etgold-client/src/`;
//! - every `CGameOutput` field is read (`.field`) by the client;
//! - every `#[derive(Message)]` type defined in the client has BOTH a consumer
//!   (`MessageReader<..>` / `Messages<..>`) AND a producer (`MessageWriter<..>` / `Messages<..>` /
//!   `write_message(...)`);
//! - every cvar registered in `etgold-client/src/` has a non-Settings-UI engine reader across
//!   `etgold-client`, `etgold-cgame`, `etgold-net`, or `etgold-cvar`;
//! - every command bound by `KeyBindTable::default_et()` (and stock `default.cfg` when ET data is
//!   present) resolves to a real registered command, `KBUTTON_NAMES` `+action`/`-action`, or
//!   `LocalCommandEvent` handler (not arbitrary log/tooltip strings);
//! - every system function consuming a `MessageReader<T>` in `crates/etgold-client/src/` is
//!   registered in an `.add_systems(...)` call;
//! - no integration test under `crates/*/tests/` or automated shell script under `scripts/`
//!   launches `etgold-client` without isolated `fs_homepath` or writes to `$HOME/.etgold`.
//!
//! Comments, string literals, and `#[cfg(test)]` items are stripped cleanly so tests and docs
//! cannot satisfy the gate. Deliberately exempt items go in [`ALLOW`] with a documented rationale.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// `(item, reason)` pairs explicitly exempt from the wiring gate.
const ALLOW: &[(&str, &str)] = &[
    (
        "CGameOutput::lights",
        "combat dynamic lights are spawned by the VFX layer (vfx/particles.rs) from the same \
         muzzle-flash/explosion vfx events; routing CGameOutput.lights too would double-light",
    ),
    (
        "MessageProducer::SpeakerScriptLoad",
        "load_map_audio_scripts automatically loads sound/maps/<map>.sps on every LoadMapRequest; \
         SpeakerScriptLoad is an optional explicit override hook",
    ),
    (
        "MessageProducer::VoteActionEvent",
        "keyboard vote keys flow through the Quake keybind table (F1/F2 -> vote yes/vote no); \
         VoteActionEvent is a programmatic UI/bridge dispatch hook covered by tests",
    ),
    (
        "Cvar::rate",
        "USERINFO cvar serialized to the server via CvarRegistry::userinfo_string()",
    ),
    (
        "Cvar::snaps",
        "USERINFO cvar serialized to the server via CvarRegistry::userinfo_string()",
    ),
    (
        "Cvar::cl_defaultProfile",
        "read-only compatibility cvar mirrored from profiles/defaultprofile.dat via force_set",
    ),
    (
        "Cvar::cl_demofilename",
        "read-only ROM status cvar maintained via force_set by net_features/demo_record.rs",
    ),
    (
        "Cvar::cl_demooffset",
        "read-only ROM status cvar maintained via force_set by net_features/demo_record.rs",
    ),
    (
        "Cvar::cl_demorecording",
        "read-only ROM status cvar maintained via force_set by net_features/demo_record.rs",
    ),
    (
        "Cvar::cl_freezeDemo",
        "status mirror cvar maintained via force_set by demo_play/mod.rs",
    ),
    (
        "Cvar::com_motdString",
        "read-only status mirror cvar maintained via force_set by motd.rs",
    ),
    (
        "Cvar::com_pid",
        "read-only ROM runtime process-id cvar for ET:Legacy console/script compatibility",
    ),
    (
        "Cvar::com_updateavailable",
        "read-only status mirror cvar maintained via force_set by diagnostics.rs",
    ),
    (
        "Cvar::cl_langDebug",
        "archived ET:Legacy i18n diagnostic compatibility cvar registered alongside cl_lang",
    ),
    (
        "Cvar::r_displayRefresh",
        "archived ET:Legacy video-mode compatibility cvar kept for etconfig.cfg round-trip parity",
    ),
    (
        "Bind::spawnmenu",
        "ET:Legacy-only default.cfg alias intentionally replaced by openlimbomenu (verified by \
         ui/settings.rs::keybind_categories_cover_every_default_bind_and_fix_broken_targets)",
    ),
    (
        "Bind::togglerecord",
        "ET:Legacy-only default.cfg alias intentionally replaced by autoRecord (verified by \
         ui/settings.rs::keybind_categories_cover_every_default_bind_and_fix_broken_targets)",
    ),
];

/// Interactive developer scripts exempt from mandatory `fs_homepath` isolation because developers
/// invoke them manually to play with their personal config/profiles.
const ALLOW_INTERACTIVE_SCRIPTS: &[&str] = &["scripts/run_dev.sh"];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn collect_files_with_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_files_with_ext(&p, ext, out);
        } else if p.extension().is_some_and(|e| e == ext) {
            out.push(p);
        }
    }
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Skip a raw string literal starting at `i` (where `b[i] == b'r'`). Returns end byte offset if
/// valid raw string, else `None`.
fn skip_raw_string(src: &str, i: usize) -> Option<(usize, usize)> {
    let b = src.as_bytes();
    if b.get(i) != Some(&b'r') {
        return None;
    }
    if i > 0 && is_ident(b[i - 1]) {
        return None;
    }
    let mut j = i + 1;
    let mut hashes = 0usize;
    while b.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if b.get(j) != Some(&b'"') {
        return None;
    }
    let content_start = j + 1;
    let mut k = content_start;
    while k < b.len() {
        if b[k] == b'"'
            && b[k + 1..]
                .iter()
                .take(hashes)
                .filter(|&&h| h == b'#')
                .count()
                == hashes
        {
            return Some((content_start, k));
        }
        k += 1;
    }
    Some((content_start, b.len()))
}

/// Skip a normal string literal starting at `i` (where `b[i] == b'"'`). Returns `(content_start,
/// content_end, next_i)`.
fn skip_normal_string(b: &[u8], i: usize) -> (usize, usize, usize) {
    let start = i + 1;
    let mut k = start;
    while k < b.len() && b[k] != b'"' {
        if b[k] == b'\\' {
            k += 1;
        }
        k += 1;
    }
    let end = k.min(b.len());
    let next = (k + 1).min(b.len());
    (start, end, next)
}

/// Skip a char literal starting at `i` (where `b[i] == b'\''`). Returns `Some(next_i)` if it is
/// a char literal, or `None` if it is a lifetime.
fn skip_char_literal(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i + 1) == Some(&b'\\') {
        let mut k = i + 3;
        while k < b.len() && b[k] != b'\'' {
            k += 1;
        }
        Some((k + 1).min(b.len()))
    } else if b.get(i + 2) == Some(&b'\'') {
        Some((i + 3).min(b.len()))
    } else {
        None
    }
}

/// Skip nested block comment starting at `i` (`/*`). Returns next byte offset.
fn skip_block_comment(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0usize;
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
    i
}

/// Remove every `#[cfg(test)]`-annotated item (balanced `{ ... }` block or `;`-terminated
/// statement) while preserving any non-test items that follow it in the same file.
fn strip_tests(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let start = i;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let start = i;
            i = skip_block_comment(b, i);
            out.push_str(&src[start..i]);
        } else if let Some((content_start, content_end)) = skip_raw_string(src, i) {
            let hashes = content_start - i - 2;
            let next = (content_end + 1 + hashes).min(b.len());
            out.push_str(&src[i..next]);
            i = next;
        } else if c == b'\''
            && let Some(next) = skip_char_literal(b, i)
        {
            out.push_str(&src[i..next]);
            i = next;
        } else if c == b'"' {
            let (_, _, next) = skip_normal_string(b, i);
            out.push_str(&src[i..next]);
            i = next;
        } else if src[i..].starts_with("#[cfg(test)]") {
            let mut j = i + "#[cfg(test)]".len();
            let mut depth = 0usize;
            let mut in_block = false;
            while j < b.len() {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'/') {
                    while j < b.len() && b[j] != b'\n' {
                        j += 1;
                    }
                    continue;
                }
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    j = skip_block_comment(b, j);
                    continue;
                }
                if let Some((cs, ce)) = skip_raw_string(src, j) {
                    let hashes = cs - j - 2;
                    j = (ce + 1 + hashes).min(b.len());
                    continue;
                }
                if b[j] == b'\''
                    && let Some(next) = skip_char_literal(b, j)
                {
                    j = next;
                    continue;
                }
                if b[j] == b'"' {
                    let (_, _, next) = skip_normal_string(b, j);
                    j = next;
                    continue;
                }
                match b[j] {
                    b'{' => {
                        depth += 1;
                        in_block = true;
                    }
                    b'}' => {
                        depth = depth.saturating_sub(1);
                        if in_block && depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    b';' if !in_block => {
                        j += 1;
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
            out.push('\n');
            i = j;
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Split Rust source into comment-free code (each string literal replaced with a unique
/// `__STR<idx>__` placeholder token, char literals blanked to `' '`) and the indexed list of
/// string literal contents.
fn lex(src: &str) -> (String, Vec<String>) {
    let b = src.as_bytes();
    let mut code = String::with_capacity(src.len());
    let mut strings = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(b, i);
            code.push(' ');
        } else if let Some((content_start, content_end)) = skip_raw_string(src, i) {
            let hashes = content_start - i - 2;
            let idx = strings.len();
            strings.push(src[content_start..content_end].to_owned());
            code.push_str(&format!(" __STR{idx}__ "));
            i = (content_end + 1 + hashes).min(b.len());
        } else if c == b'"' {
            let (start, end, next) = skip_normal_string(b, i);
            let idx = strings.len();
            strings.push(src[start..end].to_owned());
            code.push_str(&format!(" __STR{idx}__ "));
            i = next;
        } else if c == b'\'' {
            if let Some(next) = skip_char_literal(b, i) {
                code.push_str("' '");
                i = next;
            } else {
                code.push('\'');
                i += 1;
            }
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            code.push(ch);
            i += ch.len_utf8();
        }
    }
    (code, strings)
}

struct SourceFile {
    path: PathBuf,
    /// Code with all whitespace removed (string literals are `__STR<idx>__`).
    compact: String,
    code: String,
    strings: Vec<String>,
}

fn load(dir: &Path) -> Vec<SourceFile> {
    let mut files = Vec::new();
    collect_files_with_ext(dir, "rs", &mut files);
    files
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let stripped = strip_tests(&text);
            let (code, strings) = lex(&stripped);
            let compact = code.chars().filter(|c| !c.is_whitespace()).collect();
            SourceFile {
                path,
                compact,
                code,
                strings,
            }
        })
        .collect()
}

/// If `s` starts with `__STR<digits>__`, returns `(string_index, consumed_len)`.
fn parse_str_placeholder(s: &str) -> Option<(usize, usize)> {
    let rest = s.strip_prefix("__STR")?;
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 || !rest[digits_len..].starts_with("__") {
        return None;
    }
    let idx = rest[..digits_len].parse::<usize>().ok()?;
    Some((idx, 5 + digits_len + 2))
}

/// `needle` occurs with identifier boundaries on both sides.
fn has_token(hay: &str, needle: &str) -> bool {
    let b = hay.as_bytes();
    hay.match_indices(needle).any(|(i, _)| {
        let before = i.checked_sub(1).map(|j| b[j]);
        let after = b.get(i + needle.len()).copied();
        before.is_none_or(|c| !is_ident(c) || needle.starts_with(['.', ':']))
            && after.is_none_or(|c| !is_ident(c))
    })
}

/// Body text of `<kind> <name>` (between its outer braces) in `code`.
fn item_body<'a>(code: &'a str, kind: &str, name: &str) -> Option<&'a str> {
    let compact_pat = format!("{kind} {name}");
    let start = code
        .match_indices(&compact_pat)
        .find(|(i, _)| {
            let after = code.as_bytes().get(i + compact_pat.len()).copied();
            after.is_none_or(|c| !is_ident(c))
        })?
        .0;
    let open = start + code[start..].find('{')?;
    let mut depth = 0;
    for (k, ch) in code[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&code[open + 1..open + k]);
                }
            }
            _ => {}
        }
    }
    None
}

/// Top-level identifiers following `{` / `,` in an enum or struct body (variant or field names).
fn top_level_names(body: &str, skip_pub: bool) -> Vec<String> {
    let mut names = Vec::new();
    let (mut brace, mut bracket, mut paren, mut angle) = (0i32, 0i32, 0i32, 0i32);
    let mut expecting = true;
    let mut chars = body.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        match ch {
            '{' => brace += 1,
            '}' => brace -= 1,
            '[' => bracket += 1,
            ']' => bracket -= 1,
            '(' => paren += 1,
            ')' => paren -= 1,
            '<' => angle += 1,
            '>' => angle -= 1,
            ',' if brace == 0 && bracket == 0 && paren == 0 && angle <= 0 => {
                angle = 0;
                expecting = true;
            }
            c if expecting
                && brace == 0
                && bracket == 0
                && paren == 0
                && (c.is_alphabetic() || c == '_') =>
            {
                let mut end = i + c.len_utf8();
                while let Some(&(j, n)) = chars.peek() {
                    if n.is_alphanumeric() || n == '_' {
                        end = j + n.len_utf8();
                        chars.next();
                    } else {
                        break;
                    }
                }
                let word = &body[i..end];
                if skip_pub && (word == "pub" || word == "crate") {
                    continue;
                }
                names.push(word.to_owned());
                expecting = false;
            }
            _ => {}
        }
    }
    names
}

fn allowed(item: &str) -> bool {
    ALLOW.iter().any(|(i, _)| i.eq_ignore_ascii_case(item))
}

fn engine_api() -> String {
    let path = workspace().join("crates/etgold-cgame/src/engine_api.rs");
    let text = std::fs::read_to_string(&path).expect("read engine_api.rs");
    lex(&strip_tests(&text)).0
}

fn client_files() -> Vec<SourceFile> {
    load(&workspace().join("crates/etgold-client/src"))
}

fn cgame_files() -> Vec<SourceFile> {
    load(&workspace().join("crates/etgold-cgame/src"))
}

/// The variant is named in `file`: qualified, via an alias, or bare after a glob/brace import.
fn names_variant(file: &SourceFile, enum_name: &str, variant: &str) -> bool {
    // `compact` drops whitespace, so `let Enum::Variant { .. }` becomes `letEnum::Variant`;
    // check the whitespace-preserving code too.
    let qualified = format!("{enum_name}::{variant}");
    if has_token(&file.compact, &qualified) || has_token(&file.code, &qualified) {
        return true;
    }
    // `use ...::CGameRenderEvent as Re;`
    for (i, _) in file.compact.match_indices(&format!("{enum_name}as")) {
        let alias: String = file.compact[i + enum_name.len() + 2..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !alias.is_empty() && has_token(&file.compact, &format!("{alias}::{variant}")) {
            return true;
        }
    }
    // `use ...::CGameRenderEvent::*;` / `use VfxKind::{A, B}`
    if file.compact.contains(&format!("{enum_name}::*")) && has_token(&file.code, variant) {
        return true;
    }
    if let Some(i) = file.compact.find(&format!("{enum_name}::{{")) {
        let list = &file.compact[i..];
        let list = &list[..list.find('}').unwrap_or(list.len())];
        if list.split([',', '{']).any(|v| v == variant) && has_token(&file.code, variant) {
            return true;
        }
    }
    false
}

/// Returns the balanced interior slice after an opening delimiter (`open` at `start`), e.g.
/// `(...)` or `[...]`.
fn balanced_slice(s: &str, start: usize, open: u8, close: u8) -> Option<&str> {
    let b = s.as_bytes();
    if b.get(start) != Some(&open) {
        return None;
    }
    let mut depth = 0usize;
    for (off, &ch) in b[start..].iter().enumerate() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(&s[start + 1..start + off]);
            }
        }
    }
    None
}

/// Returns true if `const` at byte offset `i` in `compact` is a real keyword (either preceded by
/// a non-identifier char, or preceded by `pub` as in `pubconstFOO`).
fn is_const_boundary(compact: &str, i: usize) -> bool {
    let b = compact.as_bytes();
    if i == 0 || !is_ident(b[i - 1]) {
        return true;
    }
    i >= 3 && &compact[i - 3..i] == "pub" && (i == 3 || !is_ident(b[i - 4]))
}

/// Returns the byte ranges of `const ...CVARS... = &[...];` (or `[...]`) tables in `compact`.
fn cvar_table_ranges(compact: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for (i, _) in compact.match_indices("const") {
        if !is_const_boundary(compact, i) {
            continue;
        }
        let after_const = &compact[i + 5..];
        let name_len = after_const
            .bytes()
            .take_while(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
            .count();
        if name_len == 0 {
            continue;
        }
        let const_name = &after_const[..name_len];
        if !const_name.contains("CVARS") {
            continue;
        }
        let rest = &after_const[name_len..];
        let Some(eq_pos) = rest.find('=') else {
            continue;
        };
        let rhs_start = i + 5 + name_len + eq_pos + 1;
        let bracket_start = if compact[rhs_start..].starts_with("&[") {
            rhs_start + 1
        } else if compact[rhs_start..].starts_with('[') {
            rhs_start
        } else {
            continue;
        };
        if let Some(inner) = balanced_slice(compact, bracket_start, b'[', b']') {
            let end = bracket_start + 1 + inner.len() + 1;
            ranges.push((bracket_start, end));
        }
    }
    ranges
}

/// Collects every cvar name registered in `crates/etgold-client/src/` (both direct
/// `.register*("name", ...)` calls and `const ...CVARS...` tables passed to `.register(...)`).
fn collect_registered_client_cvars(client: &[SourceFile]) -> BTreeMap<String, String> {
    let mut registered = BTreeMap::new();
    for f in client {
        let rel = f
            .path
            .strip_prefix(workspace())
            .unwrap_or(&f.path)
            .display()
            .to_string();
        let mut registers_from_var = false;
        for (i, _) in f.compact.match_indices(".register") {
            let rest = &f.compact[i + 9..];
            let suffix_len = rest.bytes().take_while(|&c| is_ident(c)).count();
            let after_name = &rest[suffix_len..];
            let Some(args) = after_name.strip_prefix('(') else {
                continue;
            };
            if let Some((str_idx, _)) = parse_str_placeholder(args) {
                registered
                    .entry(f.strings[str_idx].clone())
                    .or_insert_with(|| rel.clone());
            } else if args.starts_with("name,") || args.starts_with("*name,") {
                registers_from_var = true;
            }
        }
        if registers_from_var {
            for (start, end) in cvar_table_ranges(&f.compact) {
                let table = &f.compact[start..end];
                for (k, _) in table.match_indices("(__STR") {
                    if let Some((str_idx, consumed)) = parse_str_placeholder(&table[k + 1..])
                        && table[k + 1 + consumed..].starts_with(',')
                    {
                        registered
                            .entry(f.strings[str_idx].clone())
                            .or_insert_with(|| rel.clone());
                    }
                }
            }
        }
    }
    registered
}

/// Returns true if the file performs any cvar read operation.
fn file_reads_cvars(compact: &str) -> bool {
    const READ_TOKENS: &[&str] = &[
        ".get(",
        ".get_str(",
        ".get_string(",
        ".get_f32(",
        ".get_i32(",
        ".get_u32(",
        ".get_usize(",
        ".get_bool(",
        ".variable(",
        ".userinfo_string(",
        ".snapshot(",
        ".is_modified(",
    ];
    READ_TOKENS.iter().any(|tok| compact.contains(tok))
}

/// Returns true if `__STR<idx>__` at byte offset `pos` in `compact` is the first argument of a
/// cvar registration or mutation call (`.register*(`, `.set*(`, `.force_set(`).
fn is_cvar_mutation_arg(compact: &str, pos: usize) -> bool {
    let before = &compact[..pos];
    let Some(before_paren) = before.strip_suffix('(') else {
        return false;
    };
    let ident_len = before_paren
        .bytes()
        .rev()
        .take_while(|&c| is_ident(c))
        .count();
    if ident_len == 0 {
        return false;
    }
    let method_start = before_paren.len() - ident_len;
    if method_start == 0 || before_paren.as_bytes()[method_start - 1] != b'.' {
        return false;
    }
    let method = &before_paren[method_start..];
    method.starts_with("register") || method.starts_with("set") || method == "force_set"
}

/// Harvests ONLY real command names backed by `CommandRegistry` registrations, `KBUTTON_NAMES`
/// `+action`/`-action` input handlers, or `LocalCommandEvent` match arms (never arbitrary log or
/// tooltip strings).
fn harvest_real_commands(client: &[SourceFile]) -> BTreeSet<String> {
    let mut known = BTreeSet::new();
    for f in client {
        let has_registry = has_token(&f.code, "CommandRegistry");
        if has_registry {
            for prefix in [
                "reg.add(",
                "reg.add_local(",
                "reg.add_with_completion(",
                "registry.add(",
                "registry.add_local(",
                "registry.add_with_completion(",
                "self.add(",
                "self.add_local(",
                "self.add_with_completion(",
            ] {
                for (i, _) in f.compact.match_indices(prefix) {
                    if i > 0 && is_ident(f.compact.as_bytes()[i - 1]) {
                        continue;
                    }
                    let rest = &f.compact[i + prefix.len()..];
                    if let Some((idx, _)) = parse_str_placeholder(rest) {
                        known.insert(f.strings[idx].to_ascii_lowercase());
                    }
                }
            }

            // Const command tables in CommandRegistry files:
            // `const FOO: &[(&str, ...)] = &[("cmd", ...)];` or `const FOO: &[&str] = &["cmd"];`
            for (i, _) in f.compact.match_indices("const") {
                if !is_const_boundary(&f.compact, i) {
                    continue;
                }
                let after = &f.compact[i + 5..];
                let Some(colon) = after.find(':') else {
                    continue;
                };
                let const_name = &after[..colon];
                if !const_name.contains("COMMANDS") {
                    continue;
                }
                let ty_and_rhs = &after[colon + 1..];
                let Some(eq_pos) = ty_and_rhs.find('=') else {
                    continue;
                };
                let ty = &ty_and_rhs[..eq_pos];
                let is_tuple_str = ty.starts_with("&[(&str");
                let is_plain_str = ty == "&[&str]";
                if !is_tuple_str && !is_plain_str {
                    continue;
                }
                let rhs_start = i + 5 + colon + 1 + eq_pos + 1;
                let bracket_start = if f.compact[rhs_start..].starts_with("&[") {
                    rhs_start + 1
                } else if f.compact[rhs_start..].starts_with('[') {
                    rhs_start
                } else {
                    continue;
                };
                let Some(inner) = balanced_slice(&f.compact, bracket_start, b'[', b']') else {
                    continue;
                };
                if is_tuple_str {
                    for (k, _) in inner.match_indices("(__STR") {
                        if let Some((idx, _)) = parse_str_placeholder(&inner[k + 1..]) {
                            known.insert(f.strings[idx].to_ascii_lowercase());
                        }
                    }
                } else {
                    for (k, _) in inner.match_indices("__STR") {
                        if let Some((idx, _)) = parse_str_placeholder(&inner[k..]) {
                            known.insert(f.strings[idx].to_ascii_lowercase());
                        }
                    }
                }
            }
        }

        // `+action` / `-action` input buttons (`KBUTTON_NAMES`).
        if let Some(pos) = f.compact.find("constKBUTTON_NAMES:")
            && let Some(eq_rel) = f.compact[pos..].find('=')
        {
            let rhs = pos + eq_rel + 1;
            let bracket = if f.compact[rhs..].starts_with("&[") {
                rhs + 1
            } else {
                rhs
            };
            if let Some(inner) = balanced_slice(&f.compact, bracket, b'[', b']') {
                for (k, _) in inner.match_indices("__STR") {
                    if let Some((idx, _)) = parse_str_placeholder(&inner[k..]) {
                        let act = f.strings[idx].to_ascii_lowercase();
                        known.insert(format!("+{act}"));
                        known.insert(format!("-{act}"));
                        known.insert(act);
                    }
                }
            }
        }

        // `LocalCommandEvent` match arms: `"cmd" =>` or `"cmd" |` or `"cmd" if`.
        if has_token(&f.code, "LocalCommandEvent") {
            for (k, _) in f.compact.match_indices("__STR") {
                let Some((idx, consumed)) = parse_str_placeholder(&f.compact[k..]) else {
                    continue;
                };
                let after = &f.compact[k + consumed..];
                if after.starts_with("=>") || after.starts_with('|') || after.starts_with("if") {
                    let cmd = &f.strings[idx];
                    if !cmd.is_empty()
                        && cmd
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'+' | b'-'))
                    {
                        known.insert(cmd.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    known
}

#[test]
fn every_cgame_event_variant_has_a_client_consumer() {
    let api = engine_api();
    let client = client_files();
    assert!(!client.is_empty(), "no client sources found");
    let mut missing = Vec::new();
    for enum_name in [
        "CGameRenderEvent",
        "CGameAudioEvent",
        "VfxKind",
        "DecalKind",
    ] {
        let body = item_body(&api, "enum", enum_name)
            .unwrap_or_else(|| panic!("enum {enum_name} not found in engine_api.rs"));
        let variants = top_level_names(body, false);
        assert!(!variants.is_empty(), "no variants parsed for {enum_name}");
        for v in variants {
            let item = format!("{enum_name}::{v}");
            let has_consumer = client.iter().any(|f| names_variant(f, enum_name, &v));
            if !has_consumer && !allowed(&item) {
                missing.push(item);
            }
        }
    }
    assert!(
        missing.is_empty(),
        "cgame emits variants that no etgold-client code consumes (silently dropped by `_ =>` \
         arms): {missing:?}. Wire a consumer or add an ALLOW entry with a reason."
    );
}

#[test]
fn every_cgame_event_variant_has_a_cgame_producer() {
    let api = engine_api();
    let cgame = cgame_files();
    assert!(!cgame.is_empty(), "no cgame sources found");
    let producers_files: Vec<&SourceFile> = cgame
        .iter()
        .filter(|f| f.path.file_name().is_none_or(|n| n != "engine_api.rs"))
        .collect();
    let mut missing = Vec::new();
    for enum_name in [
        "CGameRenderEvent",
        "CGameAudioEvent",
        "VfxKind",
        "DecalKind",
    ] {
        let body = item_body(&api, "enum", enum_name)
            .unwrap_or_else(|| panic!("enum {enum_name} not found in engine_api.rs"));
        let variants = top_level_names(body, false);
        assert!(!variants.is_empty(), "no variants parsed for {enum_name}");
        for v in variants {
            let item = format!("{enum_name}::{v}");
            let has_producer = producers_files
                .iter()
                .any(|f| names_variant(f, enum_name, &v));
            if !has_producer && !allowed(&item) && !allowed(&format!("CGameProducer::{item}")) {
                missing.push(item);
            }
        }
    }
    assert!(
        missing.is_empty(),
        "cgame defines event variants with 0 producers in etgold-cgame/src/: {missing:?}. \
         Emit them in cgame or add a documented ALLOW entry."
    );
}

#[test]
fn every_cgame_output_field_is_read_by_the_client() {
    let api = engine_api();
    let body = item_body(&api, "struct", "CGameOutput").expect("struct CGameOutput");
    let fields = top_level_names(body, true);
    assert!(fields.len() >= 10, "parsed CGameOutput fields: {fields:?}");
    let client = client_files();
    let missing: Vec<String> = fields
        .iter()
        .filter(|f| {
            let pat = format!(".{f}");
            !client.iter().any(|file| has_token(&file.compact, &pat))
                && !allowed(&format!("CGameOutput::{f}"))
        })
        .cloned()
        .collect();
    assert!(
        missing.is_empty(),
        "CGameOutput fields never read by etgold-client: {missing:?}"
    );
}

/// Generic arguments of every `Wrapper<...>` occurrence (whitespace-free code).
fn generic_args<'a>(compact: &'a str, wrapper: &str) -> Vec<&'a str> {
    let pat = format!("{wrapper}<");
    let mut out = Vec::new();
    for (i, _) in compact.match_indices(&pat) {
        if i > 0 && is_ident(compact.as_bytes()[i - 1]) {
            continue;
        }
        let start = i + pat.len();
        let mut depth = 1;
        for (k, ch) in compact[start..].char_indices() {
            match ch {
                '<' => depth += 1,
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        out.push(&compact[start..start + k]);
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    out
}

fn last_type_ident(args: &str) -> &str {
    let last = args.rsplit(',').next().unwrap_or(args);
    last.rsplit("::").next().unwrap_or(last)
}

#[test]
fn every_client_message_type_has_a_reader_and_producer() {
    let client = client_files();
    let mut messages = BTreeMap::new();
    for f in &client {
        for (i, _) in f.compact.match_indices("#[derive(") {
            let attr = &f.compact[i..];
            let Some(end) = attr.find(")]") else { continue };
            let derives = &attr[9..end];
            if !derives
                .split(',')
                .any(|d| d.rsplit("::").next() == Some("Message"))
            {
                continue;
            }
            let rest = &attr[end..];
            let pos = ["struct", "enum"]
                .iter()
                .filter_map(|kw| rest.find(kw).map(|p| (p, kw.len())))
                .min();
            if let Some((p, len)) = pos {
                let name: String = rest[p + len..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                messages.insert(name, f.path.clone());
            }
        }
    }
    assert!(!messages.is_empty(), "no #[derive(Message)] types found");

    let mut readers = BTreeSet::new();
    let mut writers = BTreeSet::new();
    for f in &client {
        for args in generic_args(&f.compact, "MessageReader") {
            readers.insert(last_type_ident(args).to_owned());
        }
        for args in generic_args(&f.compact, "Messages") {
            readers.insert(last_type_ident(args).to_owned());
            writers.insert(last_type_ident(args).to_owned());
        }
        for args in generic_args(&f.compact, "MessageWriter") {
            writers.insert(last_type_ident(args).to_owned());
        }
        // Also recognize `commands.write_message(Type...)` / `world.write_message(path::Type...)`.
        for (i, _) in f.compact.match_indices("write_message(") {
            let rest = &f.compact[i + "write_message(".len()..];
            let head: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
                .collect();
            let ident = head.rsplit("::").next().unwrap_or(&head);
            if ident.starts_with(|c: char| c.is_ascii_uppercase()) {
                writers.insert(ident.to_owned());
            }
        }
    }
    let unread: Vec<&String> = messages
        .keys()
        .filter(|m| !readers.contains(*m) && !allowed(m))
        .collect();
    let unwritten: Vec<&String> = messages
        .keys()
        .filter(|m| {
            !writers.contains(*m) && !allowed(m) && !allowed(&format!("MessageProducer::{m}"))
        })
        .collect();
    assert!(
        unread.is_empty(),
        "client Message types with no MessageReader / Messages consumer: {unread:?}"
    );
    assert!(
        unwritten.is_empty(),
        "client Message types with 0 producers (no MessageWriter / Messages / write_message): \
         {unwritten:?}. Wire a producer or add a documented ALLOW entry."
    );
}

#[test]
fn every_registered_client_cvar_has_an_engine_reader() {
    let client = client_files();
    let registered = collect_registered_client_cvars(&client);
    assert!(
        registered.len() >= 150,
        "expected >= 150 registered client cvars, parsed only {}",
        registered.len()
    );

    let mut engine_files = Vec::new();
    for f in client {
        let is_settings_ui = f
            .path
            .ends_with(Path::new("crates/etgold-client/src/ui/settings.rs"));
        if !is_settings_ui {
            engine_files.push(f);
        }
    }
    engine_files.extend(load(&workspace().join("crates/etgold-cgame/src")));
    engine_files.extend(load(&workspace().join("crates/etgold-net/src")));
    engine_files.extend(load(&workspace().join("crates/etgold-cvar/src")));

    let mut engine_readers = BTreeSet::new();
    for f in &engine_files {
        if !file_reads_cvars(&f.compact) {
            continue;
        }
        let registers_from_var =
            f.compact.contains(".register(name,") || f.compact.contains(".register(*name,");
        let skip_ranges = if registers_from_var {
            cvar_table_ranges(&f.compact)
        } else {
            Vec::new()
        };
        for (pos, _) in f.compact.match_indices("__STR") {
            let Some((idx, _)) = parse_str_placeholder(&f.compact[pos..]) else {
                continue;
            };
            if is_cvar_mutation_arg(&f.compact, pos) {
                continue;
            }
            if skip_ranges.iter().any(|&(s, e)| pos >= s && pos < e) {
                continue;
            }
            engine_readers.insert(f.strings[idx].to_ascii_lowercase());
        }
    }

    let missing: Vec<String> = registered
        .iter()
        .filter(|(name, _)| {
            !engine_readers.contains(&name.to_ascii_lowercase())
                && !allowed(&format!("Cvar::{name}"))
        })
        .map(|(name, file)| format!("{name} ({file})"))
        .collect();
    assert!(
        missing.is_empty(),
        "registered client cvars with 0 non-Settings-UI engine readers (placebo cvars): \
         {missing:?}. Wire an engine reader or add a documented ALLOW entry."
    );
}

#[test]
fn default_binds_resolve_to_registered_commands() {
    let client = client_files();
    let known = harvest_real_commands(&client);
    assert!(
        known.len() >= 100,
        "harvested unexpectedly few real commands: {}",
        known.len()
    );

    let binds = etgold_client::input::KeyBindTable::default_et();
    let mut checked = 0usize;
    let mut missing = BTreeSet::new();
    for (key, line) in binds.sorted_entries() {
        for cmd in line.split(';') {
            let Some(head) = cmd.split_whitespace().next().map(|h| h.trim_matches('"')) else {
                continue;
            };
            let low = head.to_ascii_lowercase();
            checked += 1;
            if !known.contains(&low) && !allowed(&format!("Bind::{low}")) {
                missing.insert(format!("{head} (bind {key:?})"));
            }
        }
    }
    assert!(checked >= 30, "checked only {checked} default_et() binds");
    assert!(
        missing.is_empty(),
        "KeyBindTable::default_et() binds commands without a real handler: {missing:?}"
    );
}

/// Issue #112 / #130: stock `default.cfg` binds must resolve to real registered commands,
/// `KBUTTON_NAMES` `+action`/`-action` handlers, or `LocalCommandEvent` match arms (not arbitrary
/// words harvested from logs/tooltips).
#[test]
fn stock_default_cfg_binds_resolve_to_known_commands() {
    let et_dir = std::env::var("ETGOLD_ET_DIR").map_or_else(
        |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
        PathBuf::from,
    );
    let required = matches!(std::env::var("ETGOLD_REQUIRE_LIVE").as_deref(), Ok("1"));
    let cfg = ["legacy", "etmain"].iter().find_map(|m| {
        etgold_vfs::Vfs::mount(etgold_vfs::VfsConfig::new(&et_dir, &et_dir, *m))
            .ok()
            .and_then(|vfs| vfs.read_string("default.cfg").ok())
    });
    let Some(cfg) = cfg else {
        assert!(
            !required,
            "ETGOLD_REQUIRE_LIVE=1 but no default.cfg under {}",
            et_dir.display()
        );
        eprintln!(
            "\n==== SKIP stock_default_cfg_binds_resolve_to_known_commands: \
             no default.cfg under {} ====\n",
            et_dir.display()
        );
        return;
    };

    let client = client_files();
    let known = harvest_real_commands(&client);
    let mut checked = 0usize;
    let mut missing = BTreeSet::new();
    for line in cfg.lines() {
        let args = etgold_cvar::CmdArgs::tokenize(line);
        if !args.argv(0).eq_ignore_ascii_case("bind") || args.argc() < 3 {
            continue;
        }
        for cmd in args.args_from(2).split(';') {
            let Some(head) = cmd.split_whitespace().next().map(|h| h.trim_matches('"')) else {
                continue;
            };
            let low = head.to_ascii_lowercase();
            checked += 1;
            if !known.contains(&low) && !allowed(head) && !allowed(&format!("Bind::{low}")) {
                missing.insert(format!("{head} (bind {})", args.argv(1)));
            }
        }
    }
    assert!(checked > 20, "parsed only {checked} binds from default.cfg");
    assert!(
        missing.is_empty(),
        "default.cfg binds commands without a real registered handler: {missing:?}"
    );
}

#[test]
fn every_message_reader_system_is_registered() {
    let client = client_files();
    let mut add_systems_blobs = Vec::new();
    for f in &client {
        for (i, _) in f.compact.match_indices(".add_systems(") {
            if let Some(inner) = balanced_slice(&f.compact, i + ".add_systems".len(), b'(', b')') {
                add_systems_blobs.push(inner);
            }
        }
    }
    assert!(
        !add_systems_blobs.is_empty(),
        "no .add_systems(...) registrations found in etgold-client"
    );

    let mut total = 0usize;
    let mut unregistered = Vec::new();
    for f in &client {
        let b = f.code.as_bytes();
        for (i, _) in f.code.match_indices("fn ") {
            if i > 0 && is_ident(b[i - 1]) {
                continue;
            }
            let after_fn = &f.code[i + 3..];
            let name_len = after_fn.bytes().take_while(|&c| is_ident(c)).count();
            if name_len == 0 {
                continue;
            }
            let fn_name = &after_fn[..name_len];
            let after_name = &after_fn[name_len..];
            let trimmed = after_name.trim_start();
            // Skip optional generic parameter list `<...>` before `(`.
            let paren_rel = if trimmed.starts_with('<') {
                let Some(gen_inner) = balanced_slice(trimmed, 0, b'<', b'>') else {
                    continue;
                };
                let after_gen = trimmed[gen_inner.len() + 2..].trim_start();
                if !after_gen.starts_with('(') {
                    continue;
                }
                (after_gen.as_ptr() as usize) - (f.code.as_ptr() as usize)
            } else if trimmed.starts_with('(') {
                (trimmed.as_ptr() as usize) - (f.code.as_ptr() as usize)
            } else {
                continue;
            };
            let Some(params) = balanced_slice(&f.code, paren_rel, b'(', b')') else {
                continue;
            };
            if !params.contains("MessageReader<") {
                continue;
            }
            total += 1;
            let registered = add_systems_blobs
                .iter()
                .any(|blob| has_token(blob, fn_name));
            if !registered && !allowed(&format!("MessageReaderSystem::{fn_name}")) {
                let rel = f
                    .path
                    .strip_prefix(workspace())
                    .unwrap_or(&f.path)
                    .display()
                    .to_string();
                unregistered.push(format!("{fn_name} ({rel})"));
            }
        }
    }
    assert!(
        total >= 30,
        "expected >= 30 MessageReader systems, found only {total}"
    );
    assert!(
        unregistered.is_empty(),
        "system functions consuming MessageReader<T> are never registered in .add_systems(...): \
         {unregistered:?}"
    );
}

#[test]
fn tests_and_scripts_isolate_fs_homepath() {
    let root = workspace();
    let mut violations = Vec::new();

    // 1. Check all integration tests under `crates/*/tests/`.
    let crates_dir = root.join("crates");
    let mut test_files = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&crates_dir) {
        for entry in rd.flatten() {
            let tests_dir = entry.path().join("tests");
            if tests_dir.is_dir() {
                collect_files_with_ext(&tests_dir, "rs", &mut test_files);
            }
        }
    }
    for path in test_files {
        if path.file_name().is_some_and(|n| n == "wiring_gate.rs") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let (code, strings) = lex(&raw);
        let rel = path.strip_prefix(&root).unwrap_or(&path).display();
        for s in &strings {
            if s.contains("/.etgold") || s == ".etgold" {
                violations.push(format!(
                    "{rel}: references real user .etgold directory ({s:?})"
                ));
            }
        }
        let spawns_client = code.contains("Command::new")
            && strings
                .iter()
                .any(|s| s == "etgold-client" || s.ends_with("/etgold-client"));
        let sets_homepath = strings.iter().any(|s| s.contains("fs_homepath"));
        if spawns_client && !sets_homepath {
            violations.push(format!(
                "{rel}: spawns etgold-client without passing isolated fs_homepath"
            ));
        }
    }

    // 2. Check all shell scripts under `scripts/`.
    let mut script_files = Vec::new();
    collect_files_with_ext(&root.join("scripts"), "sh", &mut script_files);
    for path in script_files {
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        if ALLOW_INTERACTIVE_SCRIPTS.iter().any(|&a| a == rel) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut launches_client = false;
        let mut has_homepath = false;
        for (idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // Strip inline `# ...` comments outside quotes simply by checking before ` #`.
            let active = trimmed.split(" #").next().unwrap_or(trimmed);
            if active.contains("fs_homepath") {
                has_homepath = true;
            }
            // Flag references to the user's home `.etgold` directory (e.g. `~/.etgold`,
            // `$HOME/.etgold`), without false-positiving on reverse-DNS AppStream IDs like
            // `com.cattrall.etgold.metainfo.xml`.
            let touches_home_etgold = active.contains("/.etgold")
                || active.contains("~/.etgold")
                || active.contains("\".etgold")
                || active.contains("'.etgold");
            if touches_home_etgold {
                violations.push(format!(
                    "{rel}:{}: touches user .etgold path: {active}",
                    idx + 1
                ));
            }
            let mentions_client =
                active.contains("$ETGOLD_BIN") || active.contains("etgold-client");
            let is_non_launch = active.contains("cargo build")
                || active.contains("--example")
                || active.starts_with("cp ")
                || active.starts_with("echo ")
                || active.starts_with("die ")
                || active.starts_with("[[ ")
                || active.starts_with("ETGOLD_BIN=")
                || active.starts_with("CARGO_FLAGS=");
            if mentions_client && !is_non_launch {
                launches_client = true;
            }
        }
        if launches_client && !has_homepath {
            violations.push(format!(
                "{rel}: launches etgold-client without isolated +set fs_homepath"
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "fs_homepath isolation violations found:\n{}",
        violations.join("\n")
    );
}
