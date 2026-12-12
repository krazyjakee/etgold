//! Preprocessor directives (`#include`, `#define`, `#undef`, `#if`/`#ifdef`/`#ifndef`/`#elif`/
//! `#else`/`#endif`), macro expansion, and bounded preprocessing budgets for the BotLib PC lexer.

use std::collections::HashMap;

use super::{PcTokenEntry, lex_one_pc_token, lex_pc_raw_tokens, pc_token};

const PC_MAX_INCLUDE_DEPTH: usize = 16;
const PC_MAX_MACRO_DEPTH: usize = 16;
const PC_MAX_TOKENS: usize = 262_144;
/// Maximum `#include` files expanded for one `PC_LoadSource`. Depth alone does not bound work:
/// an untrusted file can include the same header many times per level, and include-only files
/// add no tokens so [`PC_MAX_TOKENS`] never stops them (N includes per file → N¹⁶ loads).
/// Generous so include-guarded headers pulled in repeatedly by real scripts still load.
const PC_MAX_TOTAL_INCLUDES: usize = 256;
/// Maximum tokens visited by `#define` expansion for one `PC_LoadSource`. Macros whose bodies
/// expand to nothing (or to other such macros) emit no tokens, so [`PC_MAX_TOKENS`] alone cannot
/// stop exponential expansion through [`PC_MAX_MACRO_DEPTH`] levels.
const PC_MAX_MACRO_EXPANSION_STEPS: usize = 4 * PC_MAX_TOKENS;

/// Preprocessing budgets shared by one top-level source and every file it `#include`s.
#[derive(Debug, Default)]
struct PcPreprocessBudget {
    /// `#include` files expanded so far, bounded by [`PC_MAX_TOTAL_INCLUDES`].
    includes: usize,
    /// Normalised names of the included files currently being preprocessed (cycle detection).
    include_stack: Vec<String>,
    /// Tokens visited by macro expansion so far, bounded by [`PC_MAX_MACRO_EXPANSION_STEPS`].
    macro_steps: usize,
    /// Whether an exhausted-budget warning has already been logged for this source.
    warned: bool,
}

impl PcPreprocessBudget {
    /// Logs a single warning per top-level source when a budget stops preprocessing.
    fn warn_once(&mut self, filename: &str, what: &str) {
        if !self.warned {
            self.warned = true;
            tracing::warn!(file = %filename, "PC source preprocessing truncated: {what}");
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PcCondFrame {
    parent_active: bool,
    branch_taken: bool,
    active: bool,
    seen_else: bool,
}

#[inline]
fn pc_cond_is_active(stack: &[PcCondFrame]) -> bool {
    stack.last().is_none_or(|f| f.active)
}

#[cfg(test)]
pub(in crate::game_abi) fn tokenize_pc_source(input: &str) -> Vec<PcTokenEntry> {
    preprocess_and_tokenize_pc_source("", input, &mut |_| None)
}

pub(in crate::game_abi) fn preprocess_and_tokenize_pc_source<F>(
    filename: &str,
    input: &str,
    read_include: &mut F,
) -> Vec<PcTokenEntry>
where
    F: FnMut(&str) -> Option<String>,
{
    let mut defines: HashMap<String, Vec<PcTokenEntry>> = HashMap::new();
    let mut out = Vec::new();
    let mut budget = PcPreprocessBudget::default();
    preprocess_pc_file(
        filename,
        input,
        &mut budget,
        &mut defines,
        read_include,
        &mut out,
    );
    out
}

fn read_pc_directive_line(bytes: &[u8], i: &mut usize, line: &mut i32) -> String {
    let len = bytes.len();
    let mut out = String::new();
    while *i < len {
        let b = bytes[*i];
        if b == b'\n' {
            *i += 1;
            *line += 1;
            break;
        }
        if b == b'\r' {
            *i += 1;
            continue;
        }
        // Backslash line continuation (`\` + `\n` or `\` + `\r\n`).
        if b == b'\\' {
            if *i + 1 < len && bytes[*i + 1] == b'\n' {
                *i += 2;
                *line += 1;
                out.push(' ');
                continue;
            }
            if *i + 2 < len && bytes[*i + 1] == b'\r' && bytes[*i + 2] == b'\n' {
                *i += 3;
                *line += 1;
                out.push(' ');
                continue;
            }
        }
        // Preserve quoted string contents verbatim so `//` inside `"..."` is not stripped.
        if b == b'"' {
            out.push('"');
            *i += 1;
            while *i < len && bytes[*i] != b'\n' {
                let ch = bytes[*i];
                out.push(ch as char);
                *i += 1;
                if ch == b'\\' && *i < len && bytes[*i] != b'\n' {
                    out.push(bytes[*i] as char);
                    *i += 1;
                } else if ch == b'"' {
                    break;
                }
            }
            continue;
        }
        // Line comment `//` ends directive content at the newline.
        if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'/' {
            *i += 2;
            while *i < len && bytes[*i] != b'\n' {
                *i += 1;
            }
            continue;
        }
        // Block comment `/* ... */` inside a directive line.
        if b == b'/' && *i + 1 < len && bytes[*i + 1] == b'*' {
            *i += 2;
            while *i + 1 < len && !(bytes[*i] == b'*' && bytes[*i + 1] == b'/') {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                *i += 1;
            }
            *i = (*i + 2).min(len);
            out.push(' ');
            continue;
        }
        out.push(b as char);
        *i += 1;
    }
    out
}

fn split_first_ident(input: &str) -> Option<(&str, &str)> {
    let trimmed = input.trim_start();
    let bytes = trimmed.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = 1usize;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    Some((&trimmed[..end], &trimmed[end..]))
}

fn parse_include_path(rest: &str) -> Option<String> {
    let trimmed = rest.trim();
    if let Some(after_quote) = trimmed.strip_prefix('"') {
        let end = after_quote.find('"')?;
        let path = after_quote[..end].trim();
        return (!path.is_empty()).then(|| path.to_owned());
    }
    if let Some(after_lt) = trimmed.strip_prefix('<') {
        let end = after_lt.find('>')?;
        let path = after_lt[..end].trim();
        return (!path.is_empty()).then(|| path.to_owned());
    }
    None
}

fn eval_pc_if_expr(expr: &str, defines: &HashMap<String, Vec<PcTokenEntry>>) -> bool {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(inner) = trimmed.strip_prefix('!') {
        return !eval_pc_if_expr(inner, defines);
    }
    if let Some(after_def) = trimmed.strip_prefix("defined") {
        let after = after_def.trim_start();
        let name = if let Some(paren) = after.strip_prefix('(') {
            paren.split_once(')').map_or("", |(n, _)| n.trim())
        } else {
            split_first_ident(after).map_or("", |(n, _)| n)
        };
        return !name.is_empty() && defines.contains_key(name);
    }
    let mut toks = Vec::new();
    lex_pc_raw_tokens(trimmed, 1, &mut toks);
    let Some(first) = toks.first() else {
        return false;
    };
    match first.token_type {
        pc_token::TT_NUMBER => first.intvalue != 0,
        pc_token::TT_NAME => defines.get(&first.text).is_some_and(|rep| {
            rep.first()
                .is_none_or(|tok| tok.token_type != pc_token::TT_NUMBER || tok.intvalue != 0)
        }),
        _ => false,
    }
}

fn emit_pc_token_with_macros(
    tok: PcTokenEntry,
    line: i32,
    defines: &HashMap<String, Vec<PcTokenEntry>>,
    expanding: &mut Vec<String>,
    macro_steps: &mut usize,
    out: &mut Vec<PcTokenEntry>,
) {
    if out.len() >= PC_MAX_TOKENS || *macro_steps >= PC_MAX_MACRO_EXPANSION_STEPS {
        return;
    }
    *macro_steps += 1;
    if tok.token_type == pc_token::TT_NAME
        && expanding.len() < PC_MAX_MACRO_DEPTH
        && !expanding.iter().any(|n| n == &tok.text)
        && let Some(replacement) = defines.get(&tok.text)
    {
        expanding.push(tok.text);
        for rep in replacement {
            let mut rep_tok = rep.clone();
            rep_tok.line = line;
            emit_pc_token_with_macros(rep_tok, line, defines, expanding, macro_steps, out);
        }
        expanding.pop();
        return;
    }
    out.push(tok);
}

fn preprocess_pc_file<F>(
    current_file: &str,
    input: &str,
    budget: &mut PcPreprocessBudget,
    defines: &mut HashMap<String, Vec<PcTokenEntry>>,
    read_include: &mut F,
    out: &mut Vec<PcTokenEntry>,
) where
    F: FnMut(&str) -> Option<String>,
{
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1i32;
    let mut at_line_start = true;
    let mut cond_stack: Vec<PcCondFrame> = Vec::new();
    let mut expanding: Vec<String> = Vec::new();

    while i < len && out.len() < PC_MAX_TOKENS {
        if budget.macro_steps >= PC_MAX_MACRO_EXPANSION_STEPS {
            budget.warn_once(current_file, "macro expansion budget exhausted");
            break;
        }
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            at_line_start = true;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Line comment `//`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }

        // Preprocessor directive at logical line start (`#include`, `#define`, `#undef`,
        // `#ifdef`, `#ifndef`, `#if`, `#elif`, `#else`, `#endif`).
        if at_line_start && b == b'#' {
            let dir_line = line;
            i += 1;
            let raw_dir = read_pc_directive_line(bytes, &mut i, &mut line);
            at_line_start = true;
            let Some((directive, rest)) = split_first_ident(&raw_dir) else {
                continue;
            };
            match directive {
                "ifdef" => {
                    let parent_active = pc_cond_is_active(&cond_stack);
                    let cond =
                        split_first_ident(rest).is_some_and(|(name, _)| defines.contains_key(name));
                    let active = parent_active && cond;
                    cond_stack.push(PcCondFrame {
                        parent_active,
                        branch_taken: active,
                        active,
                        seen_else: false,
                    });
                }
                "ifndef" => {
                    let parent_active = pc_cond_is_active(&cond_stack);
                    let cond = split_first_ident(rest)
                        .is_some_and(|(name, _)| !defines.contains_key(name));
                    let active = parent_active && cond;
                    cond_stack.push(PcCondFrame {
                        parent_active,
                        branch_taken: active,
                        active,
                        seen_else: false,
                    });
                }
                "if" => {
                    let parent_active = pc_cond_is_active(&cond_stack);
                    let active = parent_active && eval_pc_if_expr(rest, defines);
                    cond_stack.push(PcCondFrame {
                        parent_active,
                        branch_taken: active,
                        active,
                        seen_else: false,
                    });
                }
                "elif" => {
                    if let Some(frame) = cond_stack.last_mut()
                        && !frame.seen_else
                    {
                        if frame.parent_active
                            && !frame.branch_taken
                            && eval_pc_if_expr(rest, defines)
                        {
                            frame.active = true;
                            frame.branch_taken = true;
                        } else {
                            frame.active = false;
                        }
                    }
                }
                "else" => {
                    if let Some(frame) = cond_stack.last_mut()
                        && !frame.seen_else
                    {
                        frame.seen_else = true;
                        frame.active = frame.parent_active && !frame.branch_taken;
                        frame.branch_taken = true;
                    }
                }
                "endif" => {
                    cond_stack.pop();
                }
                "define" if pc_cond_is_active(&cond_stack) => {
                    if let Some((name, body)) = split_first_ident(rest) {
                        let mut body_tokens = Vec::new();
                        lex_pc_raw_tokens(body, dir_line, &mut body_tokens);
                        defines.insert(name.to_owned(), body_tokens);
                    }
                }
                "undef" if pc_cond_is_active(&cond_stack) => {
                    if let Some((name, _)) = split_first_ident(rest) {
                        defines.remove(name);
                    }
                }
                "include" if pc_cond_is_active(&cond_stack) => {
                    if budget.include_stack.len() < PC_MAX_INCLUDE_DEPTH
                        && let Some(inc_name) = parse_include_path(rest)
                    {
                        let key = inc_name.replace('\\', "/").to_ascii_lowercase();
                        if budget.include_stack.contains(&key) {
                            // Include cycle: skip it, as the depth limit used to (eventually).
                            continue;
                        }
                        if budget.includes >= PC_MAX_TOTAL_INCLUDES {
                            budget.warn_once(current_file, "too many #include directives");
                            continue;
                        }
                        budget.includes += 1;
                        let loaded = read_include(&inc_name).or_else(|| {
                            let dir = current_file.rsplit_once('/').map_or("", |(d, _)| d);
                            if dir.is_empty() {
                                None
                            } else {
                                read_include(&format!("{dir}/{inc_name}"))
                            }
                        });
                        if let Some(inc_content) = loaded {
                            budget.include_stack.push(key);
                            preprocess_pc_file(
                                &inc_name,
                                &inc_content,
                                budget,
                                defines,
                                read_include,
                                out,
                            );
                            budget.include_stack.pop();
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        if !pc_cond_is_active(&cond_stack) {
            at_line_start = false;
            if b == b'"' || b == b'\'' {
                let quote = b;
                i += 1;
                while i < len && bytes[i] != quote {
                    if bytes[i] == b'\\' && i + 1 < len {
                        i += 2;
                    } else {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        i += 1;
                    }
                }
                if i < len && bytes[i] == quote {
                    i += 1;
                }
            } else {
                i += 1;
            }
            continue;
        }

        at_line_start = false;
        let tok_line = line;
        let tok = lex_one_pc_token(bytes, &mut i, &mut line);
        emit_pc_token_with_macros(
            tok,
            tok_line,
            defines,
            &mut expanding,
            &mut budget.macro_steps,
            out,
        );
    }
}
