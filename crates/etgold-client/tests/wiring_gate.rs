//! Producer -> consumer wiring gate (#112).
//!
//! A static source scan (the client is a Bevy binary crate, so its types cannot be imported
//! here, and a reflection registry would need edits to every module). It fails when:
//!
//! - a `CGameRenderEvent`, `CGameAudioEvent`, `VfxKind` or `DecalKind` variant defined in
//!   `etgold-cgame/src/engine_api.rs` is never named in `etgold-client` code (as `Enum::Variant`,
//!   through a `use Enum as Alias` alias, or bare in a file that glob-imports `Enum::*`), i.e. it
//!   can only be swallowed by a `_ =>` arm;
//! - a `CGameOutput` field is never read (`.field`) by the client;
//! - a `#[derive(Message)]` type defined in the client has no `MessageReader<..Type>` /
//!   `Messages<Type>` consumer (missing writers are reported, not fatal).
//!
//! Comments, string literals and everything after a file's first `#[cfg(test)]` line are
//! ignored so tests and docs cannot satisfy the gate. Deliberately unconsumed items go in
//! [`ALLOW`] with a reason.
//!
//! Also checks that every command bound by the stock `default.cfg` resolves to a command the
//! client (or cvar / cgame layer) knows (needs the user's ET install; skipped otherwise).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// `(item, reason)` pairs exempt from the gate.
const ALLOW: &[(&str, &str)] = &[(
    "CGameOutput::lights",
    "combat dynamic lights are spawned by the VFX layer (vfx/particles.rs) from the same \
     muzzle-flash/explosion vfx events; routing CGameOutput.lights too would double-light",
)];

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

fn strip_tests(text: &str) -> &str {
    let mut off = 0;
    for line in text.split_inclusive('\n') {
        if line.trim() == "#[cfg(test)]" {
            return &text[..off];
        }
        off += line.len();
    }
    text
}

/// Split Rust source into code (comments removed, string / char literal contents blanked) and
/// the list of string literal contents.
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
            let mut depth = 0;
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
            code.push(' ');
        } else if c == b'r'
            && (b.get(i + 1) == Some(&b'"') || b.get(i + 1) == Some(&b'#'))
            && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_'))
        {
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&b'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&b'"') {
                code.push('r');
                i += 1;
                continue;
            }
            let start = j + 1;
            let mut k = start;
            loop {
                if k >= b.len() {
                    break;
                }
                if b[k] == b'"'
                    && b[k + 1..]
                        .iter()
                        .take(hashes)
                        .filter(|&&h| h == b'#')
                        .count()
                        == hashes
                {
                    break;
                }
                k += 1;
            }
            strings.push(src[start..k.min(b.len())].to_owned());
            code.push_str("\"\"");
            i = (k + 1 + hashes).min(b.len());
        } else if c == b'"' {
            let start = i + 1;
            let mut k = start;
            while k < b.len() && b[k] != b'"' {
                if b[k] == b'\\' {
                    k += 1;
                }
                k += 1;
            }
            strings.push(src[start..k.min(b.len())].to_owned());
            code.push_str("\"\"");
            i = k + 1;
        } else if c == b'\'' {
            // Char literal ('x', '\n', '\'', '\u{..}') vs lifetime ('a).
            if b.get(i + 1) == Some(&b'\\') {
                // Skip the backslash and the escaped character itself (`'\''`).
                let mut k = i + 3;
                while k < b.len() && b[k] != b'\'' {
                    k += 1;
                }
                code.push_str("' '");
                i = k + 1;
            } else if b.get(i + 2) == Some(&b'\'') {
                code.push_str("' '");
                i += 3;
            } else {
                code.push('\'');
                i += 1;
            }
        } else {
            // Copy one UTF-8 character.
            let ch = src[i..].chars().next().unwrap_or(' ');
            code.push(ch);
            i += ch.len_utf8();
        }
    }
    (code, strings)
}

struct SourceFile {
    path: PathBuf,
    /// Code with all whitespace removed.
    compact: String,
    code: String,
    strings: Vec<String>,
}

fn load(dir: &Path) -> Vec<SourceFile> {
    let mut files = Vec::new();
    rs_files(dir, &mut files);
    files
        .into_iter()
        .map(|path| {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let (code, strings) = lex(strip_tests(&text));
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

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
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
    ALLOW.iter().any(|(i, _)| *i == item)
}

fn engine_api() -> String {
    let path = workspace().join("crates/etgold-cgame/src/engine_api.rs");
    let text = std::fs::read_to_string(&path).expect("read engine_api.rs");
    lex(strip_tests(&text)).0
}

fn client_files() -> Vec<SourceFile> {
    load(&workspace().join("crates/etgold-client/src"))
}

/// The variant is named in `file`: qualified, via an alias, or bare after a glob import.
fn names_variant(file: &SourceFile, enum_name: &str, variant: &str) -> bool {
    if has_token(&file.compact, &format!("{enum_name}::{variant}")) {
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

#[test]
fn every_cgame_event_variant_has_a_client_consumer() {
    let api = engine_api();
    let client = client_files();
    assert!(!client.is_empty(), "no client sources found");
    let mut report = BTreeMap::new();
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
            let consumers: Vec<String> = client
                .iter()
                .filter(|f| names_variant(f, enum_name, &v))
                .map(|f| {
                    f.path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            if consumers.is_empty() && !allowed(&item) {
                missing.push(item.clone());
            }
            report.insert(item, consumers);
        }
    }
    for (item, files) in &report {
        println!("{item}: {files:?}");
    }
    assert!(
        missing.is_empty(),
        "cgame emits variants that no etgold-client code consumes (silently dropped by `_ =>` \
         arms): {missing:?}. Wire a consumer or add an ALLOW entry with a reason."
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
fn every_client_message_type_has_a_reader() {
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
            // Next `struct Name` / `enum Name` after the attribute(s), in compact code.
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
    }
    let unread: Vec<&String> = messages
        .keys()
        .filter(|m| !readers.contains(*m) && !allowed(m))
        .collect();
    let unwritten: Vec<&String> = messages.keys().filter(|m| !writers.contains(*m)).collect();
    if !unwritten.is_empty() {
        println!(
            "note: messages without a MessageWriter<..> producer (may use write_message): {unwritten:?}"
        );
    }
    assert!(
        unread.is_empty(),
        "client Message types with no MessageReader / Messages consumer: {unread:?}"
    );
}

/// Issue #112 scope: stock `default.cfg` binds (movement, sprint, crouch, prone, lean,
/// `+activate`, reload, alt-fire / zoom, weapon banks, limbo, command map, quickchat, vote,
/// scoreboard, console) must resolve to commands the client implements.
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
            "\n==== SKIP stock_default_cfg_binds_resolve_to_known_commands: no default.cfg under {} ====\n",
            et_dir.display()
        );
        return;
    };

    let mut known = BTreeSet::new();
    for dir in [
        "etgold-client/src",
        "etgold-cgame/src",
        "etgold-cvar/src",
        "etgold-net/src",
    ] {
        for f in load(&workspace().join("crates").join(dir)) {
            for s in f.strings {
                for tok in s.split([' ', ';', '\n', '\t']).filter(|t| !t.is_empty()) {
                    known.insert(tok.trim_start_matches('+').to_ascii_lowercase());
                }
            }
        }
    }
    let mut checked = 0;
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
            let name = head.trim_start_matches(['+', '-']).to_ascii_lowercase();
            checked += 1;
            if !known.contains(&name) && !allowed(head) {
                missing.insert(format!("{head} (bind {})", args.argv(1)));
            }
        }
    }
    println!("default.cfg: {checked} bound commands checked");
    assert!(checked > 20, "parsed only {checked} binds from default.cfg");
    assert!(
        missing.is_empty(),
        "default.cfg binds commands the client does not implement: {missing:?}"
    );
}
