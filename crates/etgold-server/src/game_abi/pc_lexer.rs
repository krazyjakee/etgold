mod preprocess;

use std::collections::HashMap;

pub(super) use preprocess::preprocess_and_tokenize_pc_source;
#[cfg(test)]
pub(super) use preprocess::tokenize_pc_source;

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
