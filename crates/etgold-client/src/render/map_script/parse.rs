//! `maps/<map>.script` parser: `<scriptname> { <event> { <statements> } }` blocks.

use std::collections::HashMap;

/// One parsed statement inside a script event block (tokens already split, quotes stripped).
#[derive(Debug, Clone)]
pub(super) struct ScriptStmt {
    pub(super) tokens: Vec<String>,
}

/// All parsed event blocks for one `<scriptname>` section.
#[derive(Debug, Clone, Default)]
pub(super) struct ScriptEntityBlock {
    /// Event key (`"spawn"` or `"trigger:<action>"`, lowercased) -> statements.
    events: HashMap<String, Vec<ScriptStmt>>,
}

/// Parsed `maps/<map>.script` keyed by lowercase `scriptname`.
#[derive(Debug, Clone, Default)]
pub(super) struct ParsedMapScript {
    pub(super) blocks: HashMap<String, ScriptEntityBlock>,
}

impl ParsedMapScript {
    pub(super) fn parse(input: &str) -> Self {
        let mut blocks: HashMap<String, ScriptEntityBlock> = HashMap::new();
        let mut depth: usize = 0;
        let mut current_entity: Option<String> = None;
        let mut current_event: Option<String> = None;

        for_each_script_segment(input, |seg, brace| {
            if !seg.is_empty() {
                let toks = split_tokens(seg);
                if !toks.is_empty() {
                    match depth {
                        0 => {
                            current_entity = Some(toks[0].to_ascii_lowercase());
                            current_event = None;
                        }
                        1 => {
                            let head = toks[0].to_ascii_lowercase();
                            current_event = if head == "spawn" {
                                Some("spawn".to_owned())
                            } else if head == "trigger" && toks.len() >= 2 {
                                Some(format!("trigger:{}", toks[1].to_ascii_lowercase()))
                            } else {
                                // Other events (`death`, `built`, `destroyed`, `activate`,
                                // etc.) are never invoked during `spawn`.
                                None
                            };
                        }
                        _ => {
                            if let (Some(ent), Some(ev)) =
                                (current_entity.as_ref(), current_event.as_ref())
                            {
                                blocks
                                    .entry(ent.clone())
                                    .or_default()
                                    .events
                                    .entry(ev.clone())
                                    .or_default()
                                    .push(ScriptStmt { tokens: toks });
                            }
                        }
                    }
                }
            }
            if brace == Some(b'{') {
                depth = depth.saturating_add(1);
            } else if brace == Some(b'}') {
                depth = depth.saturating_sub(1);
                if depth <= 1 {
                    current_event = None;
                }
                if depth == 0 {
                    current_entity = None;
                }
            }
        });

        Self { blocks }
    }

    pub(super) fn get_event(&self, scriptname: &str, event: &str) -> Option<&[ScriptStmt]> {
        self.blocks
            .get(scriptname)
            .and_then(|b| b.events.get(event))
            .map(Vec::as_slice)
    }
}

/// Strips `//` line comments and `/* ... */` block comments while preserving newlines and strings.
pub(crate) fn strip_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            out.push(c);
            if c == '"' || c == '\n' {
                in_quotes = false;
            }
            continue;
        }
        if c == '"' {
            in_quotes = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for nc in chars.by_ref() {
                if nc == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(nc) = chars.next() {
                if nc == '\n' {
                    out.push('\n');
                } else if nc == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Scans comment-stripped W:ET `.script` text line by line, splitting each line at unquoted
/// `{` and `}` braces and invoking `on_segment(trimmed_segment, trailing_brace)`.
pub(crate) fn for_each_script_segment(input: &str, mut on_segment: impl FnMut(&str, Option<u8>)) {
    let cleaned = strip_comments(input);
    for raw_line in cleaned.lines() {
        let bytes = raw_line.as_bytes();
        let mut seg_start = 0usize;
        let mut in_quotes = false;
        let mut i = 0usize;
        while i <= bytes.len() {
            let b = bytes.get(i).copied();
            if b == Some(b'"') {
                in_quotes = !in_quotes;
                i += 1;
                continue;
            }
            let is_brace = !in_quotes && matches!(b, Some(b'{') | Some(b'}'));
            if is_brace || i == bytes.len() {
                let seg = raw_line[seg_start..i].trim();
                let brace = if is_brace { b } else { None };
                if !seg.is_empty() || brace.is_some() {
                    on_segment(seg, brace);
                }
                seg_start = i + 1;
            }
            i += 1;
        }
    }
}

/// Splits a statement line into whitespace-separated tokens, respecting `"quoted strings"`.
pub(crate) fn split_tokens(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = line.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut tok = String::new();
            for nc in chars.by_ref() {
                if nc == '"' {
                    break;
                }
                tok.push(nc);
            }
            tokens.push(tok);
        } else {
            let mut tok = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_whitespace() || nc == '"' {
                    break;
                }
                tok.push(nc);
                chars.next();
            }
            if !tok.is_empty() {
                tokens.push(tok);
            }
        }
    }
    tokens
}
