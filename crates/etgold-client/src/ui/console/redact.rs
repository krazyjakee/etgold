//! Redaction of sensitive cvar values (passwords, keys) in echoed / saved command lines.

use bevy::prelude::*;
use etgold_cvar::CmdArgs;

pub(super) fn is_sensitive_cvar(name: &str) -> bool {
    name.eq_ignore_ascii_case("rconPassword") || name.eq_ignore_ascii_case("password")
}

fn split_command_segments(input: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut in_quotes = false;
    let mut start = 0;
    for (idx, ch) in input.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ';' | '\r' | '\n' if !in_quotes => {
                segments.push(&input[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    segments.push(&input[start..]);
    segments
}

fn redact_single_command(segment: &str) -> Option<String> {
    let trimmed = segment.trim();
    let (prefix, body) = match trimmed.chars().next() {
        Some(c @ ('/' | '\\')) => (
            &trimmed[..c.len_utf8()],
            trimmed[c.len_utf8()..].trim_start(),
        ),
        _ => ("", trimmed),
    };
    let args = CmdArgs::tokenize(body);
    if args.is_empty() {
        return None;
    }
    let cmd = args.argv(0);
    if cmd.eq_ignore_ascii_case("auth")
        && args.argc() >= 3
        && args.argv(1).eq_ignore_ascii_case("login")
    {
        return Some(format!("{prefix}{cmd} {} <redacted>", args.argv(1)));
    }
    if is_sensitive_cvar(cmd) && args.argc() >= 2 {
        return Some(format!("{prefix}{cmd} <redacted>"));
    }
    let is_cvar_mutator = ["set", "seta", "setu", "sets", "setl", "toggle", "cycle"]
        .iter()
        .any(|k| cmd.eq_ignore_ascii_case(k));
    if is_cvar_mutator && args.argc() >= 3 && is_sensitive_cvar(args.argv(1)) {
        return Some(format!("{prefix}{cmd} {} <redacted>", args.argv(1)));
    }
    if cmd.eq_ignore_ascii_case("connect") && args.argc() >= 2 {
        let target = args.argv(1);
        if target
            .get(..5)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("et://"))
            && let Some((host, pass)) = target[5..].split_once('/')
            && !pass.is_empty()
        {
            return Some(format!("{prefix}{cmd} {}{host}/<redacted>", &target[..5]));
        }
    }
    None
}

/// Detects console commands carrying plaintext credentials (`auth login ...`,
/// `rconPassword <val>`, `password <val>`, `set/seta/setu/sets/setl rconPassword|password <val>`,
/// and `connect et://.../password`) and returns a redacted display form when sensitive.
#[must_use]
pub fn redact_sensitive_command(line: &str) -> Option<String> {
    let segments = split_command_segments(line);
    let mut any_sensitive = false;
    let mut out = Vec::with_capacity(segments.len());
    for seg in segments {
        if let Some(redacted) = redact_single_command(seg) {
            any_sensitive = true;
            out.push(redacted);
        } else {
            out.push(seg.trim().to_owned());
        }
    }
    any_sensitive.then(|| out.join("; "))
}
