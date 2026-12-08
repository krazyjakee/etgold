use std::collections::HashMap;

/// C-compatible `pc_token_t` (1048 bytes) returned by `BOTLIB_PC_READ_TOKEN`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CPcToken {
    pub token_type: i32,
    pub subtype: i32,
    pub intvalue: i32,
    pub floatvalue: f32,
    pub string: [u8; 1024],
    pub line: i32,
    pub linescrossed: i32,
}

impl Default for CPcToken {
    fn default() -> Self {
        Self {
            token_type: 0,
            subtype: 0,
            intvalue: 0,
            floatvalue: 0.0,
            string: [0; 1024],
            line: 0,
            linescrossed: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct PcTokenEntry {
    pub(super) token_type: i32,
    pub(super) subtype: i32,
    pub(super) intvalue: i32,
    pub(super) floatvalue: f32,
    pub(super) text: String,
    pub(super) line: i32,
}

#[derive(Debug)]
struct PcSource {
    filename: String,
    tokens: Vec<PcTokenEntry>,
    cursor: usize,
    last_line: i32,
}

#[derive(Debug, Default)]
pub(super) struct PcSourceTable {
    sources: HashMap<i32, PcSource>,
    next_handle: i32,
}

/// Canonical id Tech 3 / W:ET BotLib preprocessor token types and punctuation subtypes
/// (`src/botlib/l_script.h`).
#[allow(missing_docs, dead_code)]
pub mod pc_token {
    pub const TT_STRING: i32 = 1;
    pub const TT_LITERAL: i32 = 2;
    pub const TT_NUMBER: i32 = 3;
    pub const TT_NAME: i32 = 4;
    pub const TT_PUNCTUATION: i32 = 5;

    pub const TT_DECIMAL: i32 = 0x0008;
    pub const TT_HEX: i32 = 0x0100;
    pub const TT_OCTAL: i32 = 0x0200;
    pub const TT_BINARY: i32 = 0x0400;
    pub const TT_FLOAT: i32 = 0x0800;
    pub const TT_INTEGER: i32 = 0x1000;
    pub const TT_LONG: i32 = 0x2000;
    pub const TT_UNSIGNED: i32 = 0x4000;

    pub const P_RSHIFT_ASSIGN: i32 = 1;
    pub const P_LSHIFT_ASSIGN: i32 = 2;
    pub const P_PARMS: i32 = 3;
    pub const P_PRECOMPMERGE: i32 = 4;
    pub const P_LOGIC_AND: i32 = 5;
    pub const P_LOGIC_OR: i32 = 6;
    pub const P_LOGIC_GEQ: i32 = 7;
    pub const P_LOGIC_LEQ: i32 = 8;
    pub const P_LOGIC_EQ: i32 = 9;
    pub const P_LOGIC_UNEQ: i32 = 10;
    pub const P_MUL_ASSIGN: i32 = 11;
    pub const P_DIV_ASSIGN: i32 = 12;
    pub const P_MOD_ASSIGN: i32 = 13;
    pub const P_ADD_ASSIGN: i32 = 14;
    pub const P_SUB_ASSIGN: i32 = 15;
    pub const P_INC: i32 = 16;
    pub const P_DEC: i32 = 17;
    pub const P_BIN_AND_ASSIGN: i32 = 18;
    pub const P_BIN_OR_ASSIGN: i32 = 19;
    pub const P_BIN_XOR_ASSIGN: i32 = 20;
    pub const P_RSHIFT: i32 = 21;
    pub const P_LSHIFT: i32 = 22;
    pub const P_POINTERREF: i32 = 23;
    pub const P_CPP1: i32 = 24;
    pub const P_CPP2: i32 = 25;
    pub const P_MUL: i32 = 26;
    pub const P_DIV: i32 = 27;
    pub const P_MOD: i32 = 28;
    pub const P_ADD: i32 = 29;
    pub const P_SUB: i32 = 30;
    pub const P_ASSIGN: i32 = 31;
    pub const P_BIN_AND: i32 = 32;
    pub const P_BIN_OR: i32 = 33;
    pub const P_BIN_XOR: i32 = 34;
    pub const P_BIN_NOT: i32 = 35;
    pub const P_LOGIC_NOT: i32 = 36;
    pub const P_LOGIC_GREATER: i32 = 37;
    pub const P_LOGIC_LESS: i32 = 38;
    pub const P_REF: i32 = 39;
    pub const P_COMMA: i32 = 40;
    pub const P_SEMICOLON: i32 = 41;
    pub const P_COLON: i32 = 42;
    pub const P_QUESTIONMARK: i32 = 43;
    pub const P_PARENTHESESOPEN: i32 = 44;
    pub const P_PARENTHESESCLOSE: i32 = 45;
    pub const P_BRACEOPEN: i32 = 46;
    pub const P_BRACECLOSE: i32 = 47;
    pub const P_SQBRACKETOPEN: i32 = 48;
    pub const P_SQBRACKETCLOSE: i32 = 49;
    pub const P_BACKSLASH: i32 = 50;
    pub const P_PRECOMP: i32 = 51;
    pub const P_DOLLAR: i32 = 52;
}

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

impl PcSourceTable {
    pub(super) fn load_with_includes<F>(
        &mut self,
        filename: String,
        content: &str,
        read_include: &mut F,
    ) -> i32
    where
        F: FnMut(&str) -> Option<String>,
    {
        let tokens = preprocess_and_tokenize_pc_source(&filename, content, read_include);
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        let handle = self.next_handle;
        self.sources.insert(
            handle,
            PcSource {
                filename,
                tokens,
                cursor: 0,
                last_line: 1,
            },
        );
        handle
    }

    pub(super) fn free(&mut self, handle: i32) -> i32 {
        i32::from(self.sources.remove(&handle).is_some())
    }

    pub(super) fn read_token(&mut self, handle: i32) -> Option<CPcToken> {
        let src = self.sources.get_mut(&handle)?;
        let tok = src.tokens.get(src.cursor)?;
        src.cursor += 1;
        let linescrossed = (tok.line - src.last_line).max(0);
        src.last_line = tok.line;
        let mut out = CPcToken {
            token_type: tok.token_type,
            subtype: tok.subtype,
            intvalue: tok.intvalue,
            floatvalue: tok.floatvalue,
            string: [0; 1024],
            line: tok.line,
            linescrossed,
        };
        let bytes = tok.text.as_bytes();
        let copy_len = bytes.len().min(1023);
        out.string[..copy_len].copy_from_slice(&bytes[..copy_len]);
        Some(out)
    }

    pub(super) fn unread_token(&mut self, handle: i32) -> i32 {
        if let Some(src) = self.sources.get_mut(&handle)
            && src.cursor > 0
        {
            src.cursor -= 1;
            return 1;
        }
        0
    }

    pub(super) fn file_and_line(&self, handle: i32) -> Option<(&str, i32)> {
        let src = self.sources.get(&handle)?;
        Some((src.filename.as_str(), src.last_line))
    }

    pub(super) fn clear(&mut self) {
        self.sources.clear();
        self.next_handle = 0;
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
pub(super) fn tokenize_pc_source(input: &str) -> Vec<PcTokenEntry> {
    preprocess_and_tokenize_pc_source("", input, &mut |_| None)
}

pub(super) fn preprocess_and_tokenize_pc_source<F>(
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

fn match_pc_punctuation(bytes: &[u8]) -> Option<(&'static str, i32)> {
    const MULTI: &[(&[u8], &str, i32)] = &[
        (b">>=", ">>=", pc_token::P_RSHIFT_ASSIGN),
        (b"<<=", "<<=", pc_token::P_LSHIFT_ASSIGN),
        (b"...", "...", pc_token::P_PARMS),
        (b"##", "##", pc_token::P_PRECOMPMERGE),
        (b"&&", "&&", pc_token::P_LOGIC_AND),
        (b"||", "||", pc_token::P_LOGIC_OR),
        (b">=", ">=", pc_token::P_LOGIC_GEQ),
        (b"<=", "<=", pc_token::P_LOGIC_LEQ),
        (b"==", "==", pc_token::P_LOGIC_EQ),
        (b"!=", "!=", pc_token::P_LOGIC_UNEQ),
        (b"*=", "*=", pc_token::P_MUL_ASSIGN),
        (b"/=", "/=", pc_token::P_DIV_ASSIGN),
        (b"%=", "%=", pc_token::P_MOD_ASSIGN),
        (b"+=", "+=", pc_token::P_ADD_ASSIGN),
        (b"-=", "-=", pc_token::P_SUB_ASSIGN),
        (b"++", "++", pc_token::P_INC),
        (b"--", "--", pc_token::P_DEC),
        (b"&=", "&=", pc_token::P_BIN_AND_ASSIGN),
        (b"|=", "|=", pc_token::P_BIN_OR_ASSIGN),
        (b"^=", "^=", pc_token::P_BIN_XOR_ASSIGN),
        (b">>", ">>", pc_token::P_RSHIFT),
        (b"<<", "<<", pc_token::P_LSHIFT),
        (b"->", "->", pc_token::P_POINTERREF),
    ];
    for &(pat, text, subtype) in MULTI {
        if bytes.starts_with(pat) {
            return Some((text, subtype));
        }
    }
    let first = *bytes.first()?;
    let (text, subtype) = match first {
        b'*' => ("*", pc_token::P_MUL),
        b'/' => ("/", pc_token::P_DIV),
        b'%' => ("%", pc_token::P_MOD),
        b'+' => ("+", pc_token::P_ADD),
        b'-' => ("-", pc_token::P_SUB),
        b'=' => ("=", pc_token::P_ASSIGN),
        b'&' => ("&", pc_token::P_BIN_AND),
        b'|' => ("|", pc_token::P_BIN_OR),
        b'^' => ("^", pc_token::P_BIN_XOR),
        b'~' => ("~", pc_token::P_BIN_NOT),
        b'!' => ("!", pc_token::P_LOGIC_NOT),
        b'>' => (">", pc_token::P_LOGIC_GREATER),
        b'<' => ("<", pc_token::P_LOGIC_LESS),
        b'.' => (".", pc_token::P_REF),
        b',' => (",", pc_token::P_COMMA),
        b';' => (";", pc_token::P_SEMICOLON),
        b':' => (":", pc_token::P_COLON),
        b'?' => ("?", pc_token::P_QUESTIONMARK),
        b'(' => ("(", pc_token::P_PARENTHESESOPEN),
        b')' => (")", pc_token::P_PARENTHESESCLOSE),
        b'{' => ("{", pc_token::P_BRACEOPEN),
        b'}' => ("}", pc_token::P_BRACECLOSE),
        b'[' => ("[", pc_token::P_SQBRACKETOPEN),
        b']' => ("]", pc_token::P_SQBRACKETCLOSE),
        b'\\' => ("\\", pc_token::P_BACKSLASH),
        b'#' => ("#", pc_token::P_PRECOMP),
        b'$' => ("$", pc_token::P_DOLLAR),
        _ => return None,
    };
    Some((text, subtype))
}

fn lex_one_pc_token(bytes: &[u8], i: &mut usize, line: &mut i32) -> PcTokenEntry {
    let len = bytes.len();
    let b = bytes[*i];
    let start_line = *line;

    // Quoted string `"..."`
    if b == b'"' {
        *i += 1;
        let mut s = String::new();
        while *i < len && bytes[*i] != b'"' {
            if bytes[*i] == b'\\' && *i + 1 < len {
                *i += 1;
                match bytes[*i] {
                    b'n' => s.push('\n'),
                    b'r' => s.push('\r'),
                    b't' => s.push('\t'),
                    other => s.push(other as char),
                }
                *i += 1;
            } else {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                s.push(bytes[*i] as char);
                *i += 1;
            }
        }
        if *i < len && bytes[*i] == b'"' {
            *i += 1;
        }
        return PcTokenEntry {
            token_type: pc_token::TT_STRING,
            subtype: s.len() as i32,
            intvalue: 0,
            floatvalue: 0.0,
            text: s,
            line: start_line,
        };
    }

    // Character literal `'a'`
    if b == b'\'' {
        *i += 1;
        let mut s = String::new();
        while *i < len && bytes[*i] != b'\'' {
            if bytes[*i] == b'\\' && *i + 1 < len {
                *i += 1;
                match bytes[*i] {
                    b'n' => s.push('\n'),
                    b'r' => s.push('\r'),
                    b't' => s.push('\t'),
                    other => s.push(other as char),
                }
                *i += 1;
            } else {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                s.push(bytes[*i] as char);
                *i += 1;
            }
        }
        if *i < len && bytes[*i] == b'\'' {
            *i += 1;
        }
        let ch_val = s.bytes().next().map_or(0, i32::from);
        return PcTokenEntry {
            token_type: pc_token::TT_LITERAL,
            subtype: ch_val,
            intvalue: ch_val,
            floatvalue: ch_val as f32,
            text: s,
            line: start_line,
        };
    }

    // Hexadecimal integer `0x...` / `0X...`
    if b == b'0' && *i + 1 < len && (bytes[*i + 1] == b'x' || bytes[*i + 1] == b'X') {
        let start = *i;
        *i += 2;
        let digits_start = *i;
        while *i < len && bytes[*i].is_ascii_hexdigit() {
            *i += 1;
        }
        let digits_end = *i;
        let mut suffix_flags = 0i32;
        while *i < len {
            match bytes[*i] {
                b'u' | b'U' => {
                    suffix_flags |= pc_token::TT_UNSIGNED;
                    *i += 1;
                }
                b'l' | b'L' => {
                    suffix_flags |= pc_token::TT_LONG;
                    *i += 1;
                }
                _ => break,
            }
        }
        let digits = std::str::from_utf8(&bytes[digits_start..digits_end]).unwrap_or("");
        let val = u64::from_str_radix(digits, 16).unwrap_or(0);
        let intvalue = val as u32 as i32;
        let floatvalue = (val as u32) as f32;
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        return PcTokenEntry {
            token_type: pc_token::TT_NUMBER,
            subtype: pc_token::TT_HEX | pc_token::TT_INTEGER | suffix_flags,
            intvalue,
            floatvalue,
            text,
            line: start_line,
        };
    }

    // Binary integer `0b...` / `0B...`
    if b == b'0' && *i + 1 < len && (bytes[*i + 1] == b'b' || bytes[*i + 1] == b'B') {
        let start = *i;
        *i += 2;
        let digits_start = *i;
        while *i < len && matches!(bytes[*i], b'0' | b'1') {
            *i += 1;
        }
        let digits_end = *i;
        let mut suffix_flags = 0i32;
        while *i < len {
            match bytes[*i] {
                b'u' | b'U' => {
                    suffix_flags |= pc_token::TT_UNSIGNED;
                    *i += 1;
                }
                b'l' | b'L' => {
                    suffix_flags |= pc_token::TT_LONG;
                    *i += 1;
                }
                _ => break,
            }
        }
        let digits = std::str::from_utf8(&bytes[digits_start..digits_end]).unwrap_or("");
        let val = u64::from_str_radix(digits, 2).unwrap_or(0);
        let intvalue = val as u32 as i32;
        let floatvalue = (val as u32) as f32;
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        return PcTokenEntry {
            token_type: pc_token::TT_NUMBER,
            subtype: pc_token::TT_BINARY | pc_token::TT_INTEGER | suffix_flags,
            intvalue,
            floatvalue,
            text,
            line: start_line,
        };
    }

    // Decimal, octal, or floating-point number
    if b.is_ascii_digit() || (b == b'.' && *i + 1 < len && bytes[*i + 1].is_ascii_digit()) {
        let start = *i;
        let mut is_float = false;
        if b == b'.' {
            is_float = true;
            *i += 1;
            while *i < len && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
        } else {
            while *i < len && bytes[*i].is_ascii_digit() {
                *i += 1;
            }
            if *i < len && bytes[*i] == b'.' {
                is_float = true;
                *i += 1;
                while *i < len && bytes[*i].is_ascii_digit() {
                    *i += 1;
                }
            }
        }
        // Optional scientific exponent `e[+-]?digits`
        if *i < len && (bytes[*i] == b'e' || bytes[*i] == b'E') {
            let mut exp_i = *i + 1;
            if exp_i < len && (bytes[exp_i] == b'+' || bytes[exp_i] == b'-') {
                exp_i += 1;
            }
            if exp_i < len && bytes[exp_i].is_ascii_digit() {
                is_float = true;
                *i = exp_i;
                while *i < len && bytes[*i].is_ascii_digit() {
                    *i += 1;
                }
            }
        }
        let num_end = *i;
        let mut suffix_flags = 0i32;
        if is_float {
            if *i < len && (bytes[*i] == b'f' || bytes[*i] == b'F') {
                *i += 1;
            }
        } else {
            while *i < len {
                match bytes[*i] {
                    b'u' | b'U' => {
                        suffix_flags |= pc_token::TT_UNSIGNED;
                        *i += 1;
                    }
                    b'l' | b'L' => {
                        suffix_flags |= pc_token::TT_LONG;
                        *i += 1;
                    }
                    b'f' | b'F' => {
                        is_float = true;
                        *i += 1;
                        break;
                    }
                    _ => break,
                }
            }
        }
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        let num_str = std::str::from_utf8(&bytes[start..num_end]).unwrap_or("0");
        let (subtype, intvalue, floatvalue) = if is_float {
            let f = num_str.parse::<f32>().unwrap_or(0.0);
            (pc_token::TT_DECIMAL | pc_token::TT_FLOAT, f as i32, f)
        } else if num_str.len() > 1
            && num_str.starts_with('0')
            && num_str.bytes().all(|d| matches!(d, b'0'..=b'7'))
        {
            let val = u64::from_str_radix(num_str, 8).unwrap_or(0);
            (
                pc_token::TT_OCTAL | pc_token::TT_INTEGER | suffix_flags,
                val as u32 as i32,
                (val as u32) as f32,
            )
        } else {
            let val = num_str.parse::<i64>().unwrap_or(0);
            (
                pc_token::TT_DECIMAL | pc_token::TT_INTEGER | suffix_flags,
                val as i32,
                val as f32,
            )
        };
        return PcTokenEntry {
            token_type: pc_token::TT_NUMBER,
            subtype,
            intvalue,
            floatvalue,
            text,
            line: start_line,
        };
    }

    // Identifier / name
    if b.is_ascii_alphabetic() || b == b'_' {
        let start = *i;
        *i += 1;
        while *i < len && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'_') {
            *i += 1;
        }
        let text = String::from_utf8_lossy(&bytes[start..*i]).into_owned();
        return PcTokenEntry {
            token_type: pc_token::TT_NAME,
            subtype: text.len() as i32,
            intvalue: 0,
            floatvalue: 0.0,
            text,
            line: start_line,
        };
    }

    // Punctuation (multi-character or single-character with id Tech 3 `P_*` subtypes)
    if let Some((text, subtype)) = match_pc_punctuation(&bytes[*i..]) {
        *i += text.len();
        return PcTokenEntry {
            token_type: pc_token::TT_PUNCTUATION,
            subtype,
            intvalue: 0,
            floatvalue: 0.0,
            text: text.to_owned(),
            line: start_line,
        };
    }

    *i += 1;
    PcTokenEntry {
        token_type: pc_token::TT_PUNCTUATION,
        subtype: i32::from(b),
        intvalue: 0,
        floatvalue: 0.0,
        text: (b as char).to_string(),
        line: start_line,
    }
}

fn lex_pc_raw_tokens(input: &str, start_line: i32, out: &mut Vec<PcTokenEntry>) {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = start_line;
    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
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
        out.push(lex_one_pc_token(bytes, &mut i, &mut line));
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
