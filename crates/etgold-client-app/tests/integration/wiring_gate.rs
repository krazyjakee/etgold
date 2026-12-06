//! Producer -> consumer wiring gate (#112, hardened in #130).
//!
//! Static source and integration gate verifying that client/cgame wiring cannot silently rot:
//!
//! - every `CGameRenderEvent`, `CGameAudioEvent`, `VfxKind`, and `DecalKind` variant defined in
//!   `etgold-cgame/src/engine_api.rs` (and `engine_api/`) has BOTH a producer in
//!   `etgold-cgame/src/` AND a consumer in `etgold-client/src/`;
//! - every `CGameOutput` field is read (`.field`) by the client;
//! - every `#[derive(Message)]` type defined in the client has BOTH a consumer
//!   (`MessageReader<..>` / `Messages<..>`) AND a producer (`MessageWriter<..>` / `Messages<..>` /
//!   `write_message(...)`);
//! - every cvar registered in `etgold-client/src/`, the cgame's `CGAME_CVARS` /
//!   `SHOUTCAST_CVARS` and `etgold-net` has a non-Settings-UI engine reader across
//!   `etgold-client`, `etgold-cgame`, `etgold-net`, or `etgold-cvar`: its name must be passed to
//!   a cvar-read call (`get_i32(..)`, `cvars.get(..)`, `get_cvar(..)`), to a reader helper that
//!   forwards it to one, or sit in a table a `for` loop passes to one (#259); and no two
//!   registrations of a cvar disagree on its default;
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
        "Cvar::password",
        "USERINFO cvar serialized to the server via CvarRegistry::userinfo_string()",
    ),
    (
        "Cvar::etVersion",
        "USERINFO ROM cvar serialized to the server via CvarRegistry::userinfo_string()",
    ),
    (
        "Cvar::sv_master1",
        "read as format!(\"sv_master{i}\") by etgold-net BrowserConfig::from_cvars",
    ),
    (
        "Cvar::sv_master2",
        "read as format!(\"sv_master{i}\") by etgold-net BrowserConfig::from_cvars",
    ),
    (
        "Cvar::cg_shoutcasterHud",
        "registered from etgold-cgame SHOUTCAST_CVARS for etconfig.cfg round-trip; ET:Legacy's \
         shoutcaster HUD-name selection is not implemented yet (found by the #259 reader gate)",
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

fn is_test_source(path: &Path, root: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().any(|c| c.as_os_str() == "tests")
        || path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "tests.rs" || n.ends_with("_tests.rs"))
}

fn load(dir: &Path) -> Vec<SourceFile> {
    let mut files = Vec::new();
    collect_files_with_ext(dir, "rs", &mut files);
    files
        .into_iter()
        .filter(|path| !is_test_source(path, dir))
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            source_file(path, &text)
        })
        .collect()
}

fn source_file(path: PathBuf, text: &str) -> SourceFile {
    let stripped = strip_tests(text);
    let (code, strings) = lex(&stripped);
    let compact = code.chars().filter(|c| !c.is_whitespace()).collect();
    SourceFile {
        path,
        compact,
        code,
        strings,
    }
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

/// `engine_api.rs` plus its `engine_api/` submodules, concatenated.
fn engine_api() -> String {
    let src = workspace().join("crates/etgold-cgame/src");
    let mut paths = vec![src.join("engine_api.rs")];
    collect_files_with_ext(&src.join("engine_api"), "rs", &mut paths);
    paths.retain(|path| !is_test_source(path, &src));
    let text: String = paths
        .iter()
        .map(|path| std::fs::read_to_string(path).expect("read engine_api source"))
        .collect::<Vec<_>>()
        .join("\n");
    lex(&strip_tests(&text)).0
}

fn client_files() -> Vec<SourceFile> {
    let mut files = Vec::new();
    let crates_dir = workspace().join("crates");
    if let Ok(entries) = std::fs::read_dir(&crates_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(|n| n == "etgold-client" || n.starts_with("etgold-client-"))
            {
                let src = entry.path().join("src");
                if src.is_dir() {
                    files.extend(load(&src));
                }
            }
        }
    }
    files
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
        .filter(|f| {
            !f.path.ends_with("engine_api.rs")
                && !f.path.components().any(|c| c.as_os_str() == "engine_api")
        })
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
    let mut registered: BTreeMap<String, String> = BTreeMap::new();
    for reg in audited_cvar_registrations() {
        registered.entry(reg.name).or_insert(reg.file);
    }
    assert!(
        registered.len() >= 150,
        "expected >= 150 registered client cvars, parsed only {}",
        registered.len()
    );
    for name in [
        "cg_fov",
        "cg_thirdPerson",
        "cl_timeout",
        "cl_packetdup",
        "password",
    ] {
        assert!(
            registered.contains_key(name),
            "CGAME_CVARS / etgold-net cvar {name} is not audited"
        );
    }

    let settings_dir = workspace().join("crates/etgold-client/src/ui/settings");
    let settings_module = settings_dir.with_extension("rs");
    let mut engine_files = client_files();
    engine_files.retain(|f| f.path != settings_module && !f.path.starts_with(&settings_dir));
    engine_files.extend(load(&workspace().join("crates/etgold-cgame/src")));
    engine_files.extend(load(&workspace().join("crates/etgold-net/src")));
    engine_files.extend(load(&workspace().join("crates/etgold-cvar/src")));
    let engine_readers = collect_cvar_reads(&engine_files);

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

/// The same cvar registered in two places with different defaults: whichever `Startup` system
/// runs first wins (the `cg_autoAction` `"4"` vs `"0"` race).
#[test]
fn cvar_registrations_agree_on_defaults() {
    let mut defaults: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for reg in audited_cvar_registrations() {
        if let Some(default) = reg.default {
            defaults
                .entry(reg.name.to_ascii_lowercase())
                .or_default()
                .entry(normalize_number(&default))
                .or_default()
                .push(reg.file);
        }
    }
    assert!(
        defaults.get("cg_autoaction").is_some_and(|d| d.len() == 1),
        "cg_autoAction registrations: {:?}",
        defaults.get("cg_autoaction")
    );
    let conflicts: Vec<String> = defaults
        .iter()
        .filter(|(name, values)| values.len() > 1 && !allowed(&format!("CvarDefault::{name}")))
        .map(|(name, values)| format!("{name}: {values:?}"))
        .collect();
    assert!(
        conflicts.is_empty(),
        "cvars registered with conflicting defaults (first registration wins): {conflicts:?}"
    );
}

/// Self-test of the cvar reader analysis: only names passed to a cvar read count.
#[test]
fn cvar_reader_analysis_ignores_mentions_and_follows_helpers() {
    let file = source_file(
        PathBuf::from("synthetic.rs"),
        r##"
const NET_CVAR: &str = "net_const";
const TABLE_CVARS: &[(&str, &str)] = &[("table_a", "1"), ("table_b", "2")];
fn helper(reg: &CvarRegistry, name: &str) -> f32 {
    reg.get_f32(name).unwrap_or(0.0)
}
fn read(cvars: &CvarStore, map: &HashMap<String, i32>) {
    info!("cvar mention_log changed");
    let _ = map.get("mention_map");
    let _ = cvars.0.set("mention_set", "1");
    let _ = cvars.0.get_i32("direct");
    let _ = cvars.0.get("direct_get");
    let _ = helper(&cvars.0, "via_helper");
    let _ = cvars.0.get_str(NET_CVAR);
    let f = |n: &str| cvars.0.get_f32(n);
    let _ = f("via_closure");
    for (name, _) in TABLE_CVARS {
        let _ = cvars.0.get_str(name);
    }
    for name in ["inline_a", "inline_b"] {
        let _ = cvars.0.get_bool(name);
    }
    match name {
        "mention_match" => {}
        _ => {}
    }
}
"##,
    );
    let reads = collect_cvar_reads(&[file]);
    for name in [
        "direct",
        "direct_get",
        "via_helper",
        "net_const",
        "via_closure",
        "table_a",
        "table_b",
        "inline_a",
        "inline_b",
    ] {
        assert!(reads.contains(name), "{name} is read: {reads:?}");
    }
    for name in ["mention_log", "mention_map", "mention_set", "mention_match"] {
        assert!(!reads.contains(name), "{name} is only mentioned: {reads:?}");
    }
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
                || active.contains("cargo test")
                || active.contains("cargo nextest")
                || active.contains("cargo clippy")
                || active.contains("--example")
                || active.starts_with("cp ")
                || active.starts_with("echo ")
                || active.starts_with("die ")
                || active.starts_with("[[ ")
                || active.starts_with("if [[ ")
                || active.starts_with("BINARY=")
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

// Token-level cvar reader analysis (#259): a cvar counts as read only when its name (a string
// literal, or a `const NAME: &str` naming it) is passed as an argument to a cvar-read call
// (`.get*(..)`, `get_cvar(..)`, ...) or to a reader helper that forwards its argument to one,
// or sits in a const table that an audited table reader passes to one.

/// Lexical token of [`SourceFile::code`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    /// String literal index into [`SourceFile::strings`].
    Str(usize),
    Punct(char),
}

fn tokenize(code: &str) -> Vec<Tok> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if let Some((idx, consumed)) = parse_str_placeholder(&code[i..]) {
            out.push(Tok::Str(idx));
            i += consumed;
        } else if is_ident(c) {
            let start = i;
            while i < b.len() && is_ident(b[i]) {
                i += 1;
            }
            out.push(Tok::Ident(code[start..i].to_owned()));
        } else {
            let ch = code[i..].chars().next().unwrap_or(' ');
            out.push(Tok::Punct(ch));
            i += ch.len_utf8();
        }
    }
    out
}

/// `CvarRegistry` / `ClientEngineApi` methods that read a cvar by name (`get` is shared with
/// maps and slices, so it only counts on a cvar-registry receiver, see [`is_cvar_receiver`]).
const CVAR_READ_METHODS: &[&str] = &[
    "get_str",
    "get_string",
    "get_f32",
    "get_i32",
    "get_u32",
    "get_usize",
    "get_bool",
    "get_cvar",
    "variable",
];

fn is_punct(t: Option<&Tok>, c: char) -> bool {
    t == Some(&Tok::Punct(c))
}

fn ident_at(toks: &[Tok], j: usize) -> Option<&str> {
    match toks.get(j) {
        Some(Tok::Ident(name)) => Some(name.as_str()),
        _ => None,
    }
}

/// `<receiver>.get(` where the receiver names a cvar registry (`cvars`, `reg`, `registry`,
/// `cvars.0`, `self.cvars`, ...).
fn is_cvar_receiver(toks: &[Tok], dot: usize) -> bool {
    let Some(mut r) = dot.checked_sub(1) else {
        return false;
    };
    // `cvars.0.get(` (`CvarStore`).
    if ident_at(toks, r) == Some("0") && is_punct(toks.get(r.wrapping_sub(1)), '.') {
        let Some(prev) = r.checked_sub(2) else {
            return false;
        };
        r = prev;
    }
    ident_at(toks, r).is_some_and(|name| {
        let lower = name.to_ascii_lowercase();
        lower.contains("cvar") || matches!(lower.as_str(), "reg" | "registry" | "cv")
    })
}

/// File-level context for bare `get(name)` calls: the cgame's `get: &dyn Fn(&str) -> ..`
/// cvar getter parameter (`CG_UpdateCvars`).
fn has_fn_str_getter(toks: &[Tok]) -> bool {
    (0..toks.len()).any(|j| {
        ident_at(toks, j) == Some("get")
            && is_punct(toks.get(j + 1), ':')
            && (j + 2..(j + 8).min(toks.len())).any(|k| {
                ident_at(toks, k) == Some("Fn")
                    && is_punct(toks.get(k + 1), '(')
                    && is_punct(toks.get(k + 2), '&')
                    && ident_at(toks, k + 3) == Some("str")
            })
    })
}

/// Reader functions known while scanning one file.
struct Readers<'a> {
    /// Free-function reader helpers (any file).
    global: &'a BTreeSet<String>,
    /// Closure reader helpers of this file.
    local: &'a BTreeSet<String>,
    /// This file has a `get: &dyn Fn(&str)` cvar getter.
    fn_getter: bool,
}

impl Readers<'_> {
    /// Whether `toks[j]` (followed by `(`) calls a cvar reader.
    fn is_reader_call(&self, toks: &[Tok], j: usize) -> bool {
        let Some(name) = ident_at(toks, j) else {
            return false;
        };
        if !is_punct(toks.get(j + 1), '(') {
            return false;
        }
        if CVAR_READ_METHODS.contains(&name) {
            return true;
        }
        if is_punct(toks.get(j.wrapping_sub(1)), '.') {
            return name == "get" && is_cvar_receiver(toks, j - 1);
        }
        self.local.contains(name) || self.global.contains(name) || (name == "get" && self.fn_getter)
    }
}

/// Start of the (possibly `a::b::`-qualified, `&`-borrowed) argument expression ending at token
/// `k`, if it is a whole argument (`(` or `,` before it, `,` or `)` after it).
fn whole_argument_start(toks: &[Tok], k: usize) -> Option<usize> {
    if !(is_punct(toks.get(k + 1), ',') || is_punct(toks.get(k + 1), ')')) {
        return None;
    }
    let mut s = k;
    while s >= 3
        && is_punct(toks.get(s - 1), ':')
        && is_punct(toks.get(s - 2), ':')
        && matches!(toks.get(s - 3), Some(Tok::Ident(_)))
    {
        s -= 3;
    }
    if s >= 1 && is_punct(toks.get(s - 1), '&') {
        s -= 1;
    }
    (s >= 1 && (is_punct(toks.get(s - 1), '(') || is_punct(toks.get(s - 1), ','))).then_some(s)
}

/// Token index of the callee of the call whose argument list holds the argument at `s`.
fn enclosing_callee(toks: &[Tok], s: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut j = s;
    while j > 0 {
        j -= 1;
        match &toks[j] {
            Tok::Punct(')' | ']' | '}') => depth += 1,
            Tok::Punct('[' | '{') => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
            }
            Tok::Punct('(') => {
                if depth == 0 {
                    let callee = j.checked_sub(1)?;
                    return matches!(toks.get(callee), Some(Tok::Ident(_))).then_some(callee);
                }
                depth -= 1;
            }
            Tok::Punct(';') if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// Token index just past the balanced group opening at `open` (`(`, `[` or `{`).
fn group_end(toks: &[Tok], open: usize) -> usize {
    let mut depth = 0i32;
    for (j, t) in toks.iter().enumerate().skip(open) {
        match t {
            Tok::Punct('(' | '[' | '{') => depth += 1,
            Tok::Punct(')' | ']' | '}') => {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
            _ => {}
        }
    }
    toks.len()
}

/// A free function or closure that may forward one of its parameters to a cvar reader.
struct HelperDef {
    name: String,
    params: BTreeSet<String>,
    body: std::ops::Range<usize>,
    closure: bool,
}

/// `fn name(params) { body }` and `let name = [move] |params| body;` definitions.
fn helper_definitions(toks: &[Tok]) -> Vec<HelperDef> {
    let idents = |range: std::ops::Range<usize>| -> BTreeSet<String> {
        toks[range]
            .iter()
            .filter_map(|t| match t {
                Tok::Ident(n) => Some(n.clone()),
                _ => None,
            })
            .collect()
    };
    let mut defs = Vec::new();
    for j in 0..toks.len() {
        let (Some(kw), Some(name)) = (ident_at(toks, j), ident_at(toks, j + 1)) else {
            continue;
        };
        if kw == "fn" {
            let Some(open) = (j + 2..toks.len()).find(|&k| is_punct(toks.get(k), '(')) else {
                continue;
            };
            let params_end = group_end(toks, open);
            let Some(body) = (params_end..toks.len())
                .find(|&k| is_punct(toks.get(k), '{') || is_punct(toks.get(k), ';'))
            else {
                continue;
            };
            if is_punct(toks.get(body), '{') {
                defs.push(HelperDef {
                    name: name.to_owned(),
                    params: idents(open..params_end),
                    body: body..group_end(toks, body),
                    closure: false,
                });
            }
        } else if kw == "let" && is_punct(toks.get(j + 2), '=') {
            let mut k = j + 3;
            if ident_at(toks, k) == Some("move") {
                k += 1;
            }
            if !is_punct(toks.get(k), '|') {
                continue;
            }
            let Some(close) = (k + 1..toks.len()).find(|&m| is_punct(toks.get(m), '|')) else {
                continue;
            };
            let mut depth = 0i32;
            let mut end = close + 1;
            while end < toks.len() {
                match &toks[end] {
                    Tok::Punct('(' | '[' | '{') => depth += 1,
                    Tok::Punct(')' | ']' | '}') => {
                        depth -= 1;
                        if depth < 0 {
                            break;
                        }
                    }
                    Tok::Punct(';') if depth == 0 => break,
                    _ => {}
                }
                end += 1;
            }
            defs.push(HelperDef {
                name: name.to_owned(),
                params: idents(k + 1..close),
                body: close + 1..end,
                closure: true,
            });
        }
    }
    defs
}

/// Whether `body` passes one of `params` straight to a cvar reader as a whole argument
/// (`get_f32(name)`, `read_bool(reg, name, dst)`).
fn forwards_to_reader(
    toks: &[Tok],
    params: &BTreeSet<String>,
    body: &std::ops::Range<usize>,
    readers: &Readers<'_>,
) -> bool {
    let end = body.end.min(toks.len());
    (body.start..end).any(|j| {
        if !readers.is_reader_call(toks, j) {
            return false;
        }
        let close = group_end(toks, j + 1).saturating_sub(1);
        let mut depth = 0i32;
        let mut arg_start = true;
        for a in j + 2..close {
            match &toks[a] {
                Tok::Punct('(' | '[' | '{') => depth += 1,
                Tok::Punct(')' | ']' | '}') => depth -= 1,
                Tok::Punct(',') if depth == 0 => {
                    arg_start = true;
                    continue;
                }
                Tok::Punct('&' | '*') if arg_start => continue,
                Tok::Ident(arg)
                    if arg_start
                        && depth == 0
                        && params.contains(arg)
                        && (a + 1 == close || is_punct(toks.get(a + 1), ',')) =>
                {
                    return true;
                }
                _ => {}
            }
            arg_start = false;
        }
        false
    })
}

/// Strings of `const NAME: <ty> = [&][ .. ];` tables (cvar name lists / tuple tables).
fn const_tables(file: &SourceFile, toks: &[Tok], out: &mut BTreeMap<String, Vec<String>>) {
    for j in 0..toks.len() {
        let (Some("const"), Some(name)) = (ident_at(toks, j), ident_at(toks, j + 1)) else {
            continue;
        };
        let Some(eq) = (j + 2..toks.len()).find(|&k| is_punct(toks.get(k), '=')) else {
            continue;
        };
        let open = if is_punct(toks.get(eq + 1), '&') {
            eq + 2
        } else {
            eq + 1
        };
        if !is_punct(toks.get(open), '[') {
            continue;
        }
        let strings = toks[open..group_end(toks, open)]
            .iter()
            .filter_map(|t| match t {
                Tok::Str(idx) => Some(file.strings[*idx].clone()),
                _ => None,
            })
            .collect();
        out.insert(name.to_owned(), strings);
    }
}

/// Audited table readers: `for <pattern> in <table> { .. reader(<pattern ident>) .. }` where
/// `<table>` is an inline array or a const table. Every string of the table counts as read.
fn table_loop_reads(
    file: &SourceFile,
    toks: &[Tok],
    readers: &Readers<'_>,
    tables: &BTreeMap<String, Vec<String>>,
    out: &mut BTreeSet<String>,
) {
    for j in 0..toks.len() {
        if ident_at(toks, j) != Some("for") {
            continue;
        }
        let Some(in_kw) =
            (j + 1..toks.len().min(j + 24)).find(|&k| ident_at(toks, k) == Some("in"))
        else {
            continue;
        };
        let params: BTreeSet<String> = (j + 1..in_kw)
            .filter_map(|k| ident_at(toks, k).map(str::to_owned))
            .collect();
        // The loop body is the first `{` outside the iterator expression's brackets.
        let mut depth = 0i32;
        let mut body_open = None;
        for (k, t) in toks.iter().enumerate().skip(in_kw + 1) {
            match t {
                Tok::Punct('(' | '[') => depth += 1,
                Tok::Punct(')' | ']') => depth -= 1,
                Tok::Punct('{') if depth == 0 => {
                    body_open = Some(k);
                    break;
                }
                Tok::Punct(';') if depth == 0 => break,
                _ => {}
            }
        }
        let Some(open) = body_open else {
            continue;
        };
        let body = open..group_end(toks, open);
        if !forwards_to_reader(toks, &params, &body, readers) {
            continue;
        }
        for t in &toks[in_kw + 1..open] {
            match t {
                Tok::Str(idx) => {
                    out.insert(file.strings[*idx].to_ascii_lowercase());
                }
                Tok::Ident(id) => {
                    for name in tables.get(id).into_iter().flatten() {
                        out.insert(name.to_ascii_lowercase());
                    }
                }
                Tok::Punct(_) => {}
            }
        }
    }
}

/// `const NAME: <ty> = "value";` string constants.
fn string_consts(file: &SourceFile, toks: &[Tok], out: &mut BTreeMap<String, String>) {
    for j in 0..toks.len() {
        let (Some("const"), Some(name)) = (ident_at(toks, j), ident_at(toks, j + 1)) else {
            continue;
        };
        if !is_punct(toks.get(j + 2), ':') {
            continue;
        }
        let Some(eq) = (j + 3..toks.len().min(j + 12)).find(|&k| is_punct(toks.get(k), '=')) else {
            continue;
        };
        if let (Some(Tok::Str(idx)), true) = (toks.get(eq + 1), is_punct(toks.get(eq + 2), ';')) {
            out.insert(name.to_owned(), file.strings[*idx].clone());
        }
    }
}

/// The string a token stands for: a literal, or a `const NAME: &str` from `consts`.
fn token_string(file: &SourceFile, tok: &Tok, consts: &BTreeMap<String, String>) -> Option<String> {
    match tok {
        Tok::Str(idx) => Some(file.strings[*idx].clone()),
        Tok::Ident(id) => consts.get(id).cloned(),
        Tok::Punct(_) => None,
    }
}

/// Lowercase cvar names passed as an argument to a cvar-read call in `files`: a
/// `CvarRegistry` / `get_cvar` read, or a reader helper (free function or closure) that forwards
/// that parameter to one. Strings elsewhere (help text, logs, registration calls, match arms)
/// do not count.
fn collect_cvar_reads(files: &[SourceFile]) -> BTreeSet<String> {
    let toks: Vec<Vec<Tok>> = files.iter().map(|f| tokenize(&f.code)).collect();
    let mut consts = BTreeMap::new();
    let mut tables = BTreeMap::new();
    for (f, t) in files.iter().zip(&toks) {
        string_consts(f, t, &mut consts);
        const_tables(f, t, &mut tables);
    }
    let defs: Vec<Vec<HelperDef>> = toks.iter().map(|t| helper_definitions(t)).collect();
    let fn_getter: Vec<bool> = toks.iter().map(|t| has_fn_str_getter(t)).collect();

    // Reader helpers to a fixpoint: free functions are shared, closures stay in their file.
    let mut global = BTreeSet::new();
    let mut local: Vec<BTreeSet<String>> = vec![BTreeSet::new(); files.len()];
    loop {
        let mut found: Vec<(usize, String, bool)> = Vec::new();
        for (fi, t) in toks.iter().enumerate() {
            let readers = Readers {
                global: &global,
                local: &local[fi],
                fn_getter: fn_getter[fi],
            };
            for def in &defs[fi] {
                let known = if def.closure {
                    local[fi].contains(&def.name)
                } else {
                    global.contains(&def.name)
                };
                if !known && forwards_to_reader(t, &def.params, &def.body, &readers) {
                    found.push((fi, def.name.clone(), def.closure));
                }
            }
        }
        if found.is_empty() {
            break;
        }
        for (fi, name, closure) in found {
            if closure {
                local[fi].insert(name);
            } else {
                global.insert(name);
            }
        }
    }

    let mut reads = BTreeSet::new();
    for (fi, (f, t)) in files.iter().zip(&toks).enumerate() {
        let readers = Readers {
            global: &global,
            local: &local[fi],
            fn_getter: fn_getter[fi],
        };
        for k in 0..t.len() {
            let Some(name) = token_string(f, &t[k], &consts) else {
                continue;
            };
            let Some(s) = whole_argument_start(t, k) else {
                continue;
            };
            if enclosing_callee(t, s).is_some_and(|c| readers.is_reader_call(t, c)) {
                reads.insert(name.to_ascii_lowercase());
            }
        }
        table_loop_reads(f, t, &readers, &tables, &mut reads);
    }
    reads
}

/// One cvar registration site: name, literal default (if any) and file.
#[derive(Debug, Clone)]
struct CvarRegistration {
    name: String,
    default: Option<String>,
    file: String,
}

/// Default argument text: a string literal / string const, or a numeric literal
/// (`register_i32(name, 4, ..)`, `register_f32(name, 0.45, ..)`, `register_bool(.., true, ..)`).
fn default_arg(
    file: &SourceFile,
    toks: &[Tok],
    k: usize,
    consts: &BTreeMap<String, String>,
) -> Option<String> {
    let whole = |end: usize| is_punct(toks.get(end), ',') || is_punct(toks.get(end), ')');
    if let Some(v) = token_string(file, toks.get(k)?, consts)
        && whole(k + 1)
    {
        return Some(v);
    }
    // `-1`, `0.45` (`0` `.` `45`), `true`.
    let (neg, k) = if is_punct(toks.get(k), '-') {
        ("-", k + 1)
    } else {
        ("", k)
    };
    let int = ident_at(toks, k)?;
    if int == "true" || int == "false" {
        return whole(k + 1).then(|| if int == "true" { "1" } else { "0" }.to_owned());
    }
    if !int.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    if is_punct(toks.get(k + 1), '.')
        && let Some(frac) = ident_at(toks, k + 2)
        && frac.bytes().all(|c| c.is_ascii_digit())
        && whole(k + 3)
    {
        return Some(normalize_number(&format!("{neg}{int}.{frac}")));
    }
    whole(k + 1).then(|| format!("{neg}{int}"))
}

/// `"0.50"` and `"0.5"` (or `"1.0"` and `"1"`) are the same default.
fn normalize_number(v: &str) -> String {
    match v.trim().parse::<f64>() {
        Ok(n) if n.is_finite() => format!("{n}"),
        _ => v.to_owned(),
    }
}

/// Every cvar registration in `files`: `.register*("name", default, ..)` calls (names may be
/// string consts), and `const *CVARS*` tables (`("name", "default", ..)` tuples or
/// `cvar("name", "default")` entries) in files that register from a table variable or with
/// `table_files_always` (the cgame's `CGAME_CVARS` / `SHOUTCAST_CVARS`, registered by the client).
fn collect_cvar_registrations(
    files: &[SourceFile],
    table_files_always: bool,
) -> Vec<CvarRegistration> {
    let toks: Vec<Vec<Tok>> = files.iter().map(|f| tokenize(&f.code)).collect();
    let mut consts = BTreeMap::new();
    for (f, t) in files.iter().zip(&toks) {
        string_consts(f, t, &mut consts);
    }
    let mut out = Vec::new();
    for (f, t) in files.iter().zip(&toks) {
        let rel = f
            .path
            .strip_prefix(workspace())
            .unwrap_or(&f.path)
            .display()
            .to_string();
        let mut push = |name: String, default: Option<String>| {
            out.push(CvarRegistration {
                name,
                default,
                file: rel.clone(),
            });
        };
        let mut registers_from_var = false;
        for j in 0..t.len() {
            let Some(method) = ident_at(t, j) else {
                continue;
            };
            if !method.starts_with("register")
                || !is_punct(t.get(j.wrapping_sub(1)), '.')
                || !is_punct(t.get(j + 1), '(')
            {
                continue;
            }
            let a = j + 2;
            match t.get(a).and_then(|tok| token_string(f, tok, &consts)) {
                Some(name) if is_punct(t.get(a + 1), ',') => {
                    let default = default_arg(f, t, a + 2, &consts);
                    push(name, default);
                }
                _ => {
                    let a = if is_punct(t.get(a), '*') { a + 1 } else { a };
                    if ident_at(t, a) == Some("name") && is_punct(t.get(a + 1), ',') {
                        registers_from_var = true;
                    }
                }
            }
        }
        if !(registers_from_var || table_files_always) {
            continue;
        }
        for (start, end) in cvar_table_token_ranges(t) {
            for k in start..end {
                // `("name", "default", ..)` / `cvar("name", "default")`.
                if is_punct(t.get(k), '(')
                    && let Some(Tok::Str(idx)) = t.get(k + 1)
                    && is_punct(t.get(k + 2), ',')
                {
                    let default = default_arg(f, t, k + 3, &consts);
                    push(f.strings[*idx].clone(), default);
                }
            }
        }
    }
    out
}

/// Token ranges of `const *CVARS*: .. = [&][ .. ];` tables.
fn cvar_table_token_ranges(toks: &[Tok]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    for j in 0..toks.len() {
        let (Some("const"), Some(name)) = (ident_at(toks, j), ident_at(toks, j + 1)) else {
            continue;
        };
        if !name.contains("CVARS") {
            continue;
        }
        let Some(eq) = (j + 2..toks.len()).find(|&k| is_punct(toks.get(k), '=')) else {
            continue;
        };
        let open = if is_punct(toks.get(eq + 1), '&') {
            eq + 2
        } else {
            eq + 1
        };
        if is_punct(toks.get(open), '[') {
            ranges.push((open, group_end(toks, open)));
        }
    }
    ranges
}

/// Registrations audited by the wiring gate: the client, the cgame's `CGAME_CVARS` /
/// `SHOUTCAST_CVARS` tables (registered by the client), and `etgold-net` (`register_net_cvars`,
/// `cl_guid`, systeminfo status cvars).
fn audited_cvar_registrations() -> Vec<CvarRegistration> {
    let mut regs = collect_cvar_registrations(&client_files(), false);
    regs.extend(collect_cvar_registrations(&cgame_files(), true));
    regs.extend(collect_cvar_registrations(
        &load(&workspace().join("crates/etgold-net/src")),
        false,
    ));
    regs
}
