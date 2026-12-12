//! Static workspace source scanning for handler references and dropped no-op `EntityEvent` arms.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// `etgold-cgame`, `etgold-client` and `etgold-net` sources of this workspace.
pub fn default_source_roots() -> Vec<PathBuf> {
    let ws = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    [
        "crates/etgold-cgame/src",
        "crates/etgold-client/src",
        "crates/etgold-net/src",
    ]
    .iter()
    .map(|p| ws.join(p))
    .filter(|p| p.is_dir())
    .collect()
}

/// Concatenated non-test source text under `roots`.
pub fn load_sources(roots: &[PathBuf]) -> String {
    fn walk(dir: &Path, out: &mut String) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "rs")
                && let Ok(text) = std::fs::read_to_string(&p)
            {
                let end = text
                    .lines()
                    .scan(0usize, |off, line| {
                        let start = *off;
                        *off += line.len() + 1;
                        Some((start, line))
                    })
                    .find(|(_, l)| l.trim() == "#[cfg(test)]")
                    .map_or(text.len(), |(s, _)| s);
                out.push_str(&text[..end]);
                out.push('\n');
            }
        }
    }
    let mut out = String::new();
    for r in roots {
        walk(r, &mut out);
    }
    out
}

pub(super) fn contains_ident(text: &str, ident: &str) -> bool {
    text.match_indices(ident).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + ident.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        boundary(before) && boundary(after)
    })
}

/// Strips everything starting from the first `#[cfg(test)]` line.
fn strip_test_module(src: &str) -> &str {
    let mut off = 0;
    for line in src.split_inclusive('\n') {
        if line.trim() == "#[cfg(test)]" {
            return &src[..off];
        }
        off += line.len();
    }
    src
}

/// Removes line comments, nested block comments, and string/char literal bodies from Rust source.
fn strip_comments_and_strings(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = String::with_capacity(src.len());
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
            out.push(' ');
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
                out.push('r');
                i += 1;
                continue;
            }
            let mut k = j + 1;
            while k < b.len() {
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
            out.push_str("\"\"");
            i = (k + 1 + hashes).min(b.len());
        } else if c == b'"' {
            let mut k = i + 1;
            while k < b.len() && b[k] != b'"' {
                if b[k] == b'\\' {
                    k += 1;
                }
                k += 1;
            }
            out.push_str("\"\"");
            i = (k + 1).min(b.len());
        } else if c == b'\'' {
            if b.get(i + 1) == Some(&b'\\') {
                let mut k = i + 3;
                while k < b.len() && b[k] != b'\'' {
                    k += 1;
                }
                out.push_str("' '");
                i = (k + 1).min(b.len());
            } else if b.get(i + 2) == Some(&b'\'') {
                out.push_str("' '");
                i = (i + 3).min(b.len());
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// Extracts `EntityEvent::<Variant>` variant names from a match arm pattern (ignoring any `if` guard).
fn extract_entity_event_variants(pattern: &str) -> Vec<String> {
    // Strip top-level `if <guard>` suffix if present.
    let mut paren = 0i32;
    let mut pat_end = pattern.len();
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'i' if paren == 0
                && bytes.get(i + 1) == Some(&b'f')
                && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_'))
                && bytes
                    .get(i + 2)
                    .is_some_and(|c| !(c.is_ascii_alphanumeric() || *c == b'_')) =>
            {
                pat_end = i;
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let pat = &pattern[..pat_end];
    let needle = "EntityEvent::";
    let mut variants = Vec::new();
    for (idx, _) in pat.match_indices(needle) {
        if idx > 0 {
            let prev = pat.as_bytes()[idx - 1];
            if prev.is_ascii_alphanumeric() || prev == b'_' {
                continue;
            }
        }
        let rest = &pat[idx + needle.len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() && name.chars().next().is_some_and(char::is_uppercase) {
            variants.push(name);
        }
    }
    variants
}

/// Statically scans non-test Rust source (e.g. `crates/etgold-cgame/src/events.rs`) for
/// `EntityEvent::*` match arms whose body is an empty no-op (`{}` or `()`) and that have no
/// non-empty handler arm elsewhere in the file.
///
/// `EntityEvent::None` (`EV_NONE`), `EntityEvent::Unknown` (caught separately by
/// [`super::AuditReport::unknown_events`]), `EntityEvent::MortarImpact` /
/// `EntityEvent::MortarMiss` (HUD-only mortar markers whose blast/sound arrive via
/// `EV_MISSILE_MISS`, `#406`), and `EntityEvent::BodyDp` / `EntityEvent::LoseHat` /
/// `EntityEvent::OilSlickRemove` / `EntityEvent::Pain` (handled outside `EventDispatcher` or
/// silent/VFX-free in ET:Legacy `cg_event.c`) are exempt.
pub fn scan_noop_entity_events(src: &str) -> BTreeSet<String> {
    let code = strip_comments_and_strings(strip_test_module(src));
    let bytes = code.as_bytes();
    let mut handled = BTreeSet::new();
    let mut noop = BTreeSet::new();

    for (arrow, _) in code.match_indices("=>") {
        // Scan backwards to find the start of the match arm pattern.
        let mut pat_start = arrow;
        let mut paren = 0i32;
        while pat_start > 0 {
            let ch = bytes[pat_start - 1];
            match ch {
                b')' => paren += 1,
                b'(' => paren -= 1,
                b'{' | b'}' | b';' => break,
                b',' if paren == 0 => break,
                _ => {}
            }
            pat_start -= 1;
        }
        let variants = extract_entity_event_variants(&code[pat_start..arrow]);
        if variants.is_empty() {
            continue;
        }

        // Inspect the arm body immediately after `=>`.
        let after = code[arrow + 2..].trim_start();
        let is_noop = if let Some(rest) = after.strip_prefix('{') {
            let mut depth = 1i32;
            let mut close = None;
            for (k, ch) in rest.char_indices() {
                match ch {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            close = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            close.is_some_and(|end| rest[..end].trim().is_empty())
        } else if let Some(rest) = after.strip_prefix("()") {
            let next = rest.trim_start().as_bytes().first().copied();
            matches!(next, None | Some(b',' | b'}'))
        } else {
            false
        };

        for v in variants {
            if is_noop {
                noop.insert(v);
            } else {
                handled.insert(v);
            }
        }
    }

    noop.into_iter()
        .filter(|v| {
            !matches!(
                v.as_str(),
                "None"
                    | "Unknown"
                    | "MortarImpact"
                    | "MortarMiss"
                    | "BodyDp"
                    | "LoseHat"
                    | "OilSlickRemove"
                    | "Pain"
            ) && !handled.contains(v)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::AuditReport;
    use super::*;

    #[test]
    fn workspace_events_rs_has_no_noop_entity_event_arms() {
        let events_rs = default_source_roots()
            .into_iter()
            .map(|r| r.join("events.rs"))
            .find(|p| p.is_file())
            .expect("crates/etgold-cgame/src/events.rs should exist");
        let text = std::fs::read_to_string(&events_rs).expect("read events.rs");
        let noops = scan_noop_entity_events(&text);
        assert!(
            noops.is_empty(),
            "events.rs must not contain dropped no-op EntityEvent arms: {noops:?}"
        );
    }

    #[test]
    fn synthetic_noop_entity_event_arm_is_flagged() {
        let synthetic = r#"
fn note_entity_event(ev: EntityEvent) {
    match ev {
        EntityEvent::Shake => { record_shake(); }
        _ => {}
    }
}

fn emit_event(ev: EntityEvent) {
    match ev {
        EntityEvent::None => {}
        EntityEvent::FireWeapon => { emit_fire(); }
        EntityEvent::Shake => {
            // handled in note_entity_event
        }
        EntityEvent::Foo => {}
        EntityEvent::Bar | EntityEvent::Baz => { /* silently dropped */ }
        EntityEvent::Qux => (),
        EntityEvent::Unknown(_) => {}
    }
}

#[cfg(test)]
mod tests {
    fn ignore_in_tests(ev: EntityEvent) {
        match ev {
            EntityEvent::TestOnly => {}
            _ => {}
        }
    }
}
"#;
        let noops = scan_noop_entity_events(synthetic);
        assert_eq!(
            noops,
            BTreeSet::from([
                "Bar".to_owned(),
                "Baz".to_owned(),
                "Foo".to_owned(),
                "Qux".to_owned(),
            ])
        );

        let report = AuditReport {
            noop_entity_events: noops,
            ..AuditReport::default()
        };
        let failures = report.unknown_failures();
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("Foo"), "failure: {}", failures[0]);
    }
}
