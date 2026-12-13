use super::{GmError, MAX_GM_SCRIPT_BYTES, MAX_GM_TOKENS, MAX_STRING_BYTES};

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Tok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    // Keywords
    Global,
    Local,
    Member,
    Function,
    If,
    Else,
    While,
    For,
    ForEach,
    In,
    AndKw,
    OrKw,
    Return,
    Break,
    Continue,
    True,
    False,
    Null,
    This,
    // Delimiters
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semi,
    Dot,
    Colon,
    Question,
    // Operators
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PlusPlus,
    MinusMinus,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    AndAnd,
    OrOr,
    Bang,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

pub(super) fn tokenize_gm(src: &str) -> Result<Vec<Tok>, GmError> {
    if src.len() > MAX_GM_SCRIPT_BYTES {
        return Err(GmError::ScriptTooLarge);
    }
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = Vec::new();

    let push_tok = |out: &mut Vec<Tok>, tok: Tok| -> Result<(), GmError> {
        if out.len() >= MAX_GM_TOKENS {
            return Err(GmError::TokenLimitExceeded);
        }
        out.push(tok);
        Ok(())
    };

    while i < len {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Comments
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
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // String literals: `"..."`, `'...'`, or raw backtick `` `...` ``
        if b == b'"' || b == b'\'' || b == b'`' {
            let quote = b;
            i += 1;
            let mut s = String::new();
            while i < len && bytes[i] != quote {
                if s.len() >= MAX_STRING_BYTES {
                    return Err(GmError::MemoryLimitExceeded);
                }
                if quote != b'`' && bytes[i] == b'\\' && i + 1 < len {
                    i += 1;
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    let esc = match ch {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '\\' => '\\',
                        '"' => '"',
                        '\'' => '\'',
                        other => other,
                    };
                    s.push(esc);
                    i += ch.len_utf8();
                } else {
                    let ch = src[i..].chars().next().unwrap_or('\0');
                    s.push(ch);
                    i += ch.len_utf8();
                }
            }
            if i >= len || bytes[i] != quote {
                return Err(GmError::ParseError(
                    "unterminated string literal".to_owned(),
                ));
            }
            i += 1;
            push_tok(&mut out, Tok::Str(s))?;
            continue;
        }
        // Numbers (hex, int, float with optional `f` suffix)
        if b.is_ascii_digit() || (b == b'.' && i + 1 < len && bytes[i + 1].is_ascii_digit()) {
            let start = i;
            if b == b'0' && i + 1 < len && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                let hex_start = i;
                while i < len && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let val = i64::from_str_radix(&src[hex_start..i], 16)
                    .map_err(|_| GmError::ParseError("invalid hex literal".to_owned()))?;
                push_tok(&mut out, Tok::Int(val))?;
                continue;
            }
            let mut is_float = false;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < len && bytes[i] == b'.' {
                is_float = true;
                i += 1;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let num_end = i;
            if i < len && (bytes[i] == b'f' || bytes[i] == b'F') {
                is_float = true;
                i += 1;
            }
            let slice = &src[start..num_end];
            if is_float {
                let f = slice
                    .parse::<f64>()
                    .map_err(|_| GmError::ParseError(format!("invalid float '{slice}'")))?;
                push_tok(&mut out, Tok::Float(f))?;
            } else {
                let n = slice
                    .parse::<i64>()
                    .map_err(|_| GmError::ParseError(format!("invalid int '{slice}'")))?;
                push_tok(&mut out, Tok::Int(n))?;
            }
            continue;
        }
        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &src[start..i];
            let tok = match ident {
                "global" => Tok::Global,
                "local" => Tok::Local,
                "member" => Tok::Member,
                "function" => Tok::Function,
                "if" => Tok::If,
                "else" => Tok::Else,
                "while" => Tok::While,
                "for" => Tok::For,
                "foreach" => Tok::ForEach,
                "in" => Tok::In,
                "and" => Tok::AndKw,
                "or" => Tok::OrKw,
                "return" => Tok::Return,
                "break" => Tok::Break,
                "continue" => Tok::Continue,
                "true" => Tok::True,
                "false" => Tok::False,
                "null" => Tok::Null,
                "this" => Tok::This,
                _ => Tok::Ident(ident.to_owned()),
            };
            push_tok(&mut out, tok)?;
            continue;
        }
        // Two-char operators
        if i + 1 < len {
            let pair = (b, bytes[i + 1]);
            let two = match pair {
                (b'=', b'=') => Some(Tok::Eq),
                (b'!', b'=') => Some(Tok::Ne),
                (b'<', b'<') => Some(Tok::Shl),
                (b'>', b'>') => Some(Tok::Shr),
                (b'<', b'=') => Some(Tok::Le),
                (b'>', b'=') => Some(Tok::Ge),
                (b'&', b'&') => Some(Tok::AndAnd),
                (b'|', b'|') => Some(Tok::OrOr),
                (b'+', b'=') => Some(Tok::PlusAssign),
                (b'-', b'=') => Some(Tok::MinusAssign),
                (b'*', b'=') => Some(Tok::StarAssign),
                (b'/', b'=') => Some(Tok::SlashAssign),
                (b'+', b'+') => Some(Tok::PlusPlus),
                (b'-', b'-') => Some(Tok::MinusMinus),
                _ => None,
            };
            if let Some(tok) = two {
                i += 2;
                push_tok(&mut out, tok)?;
                continue;
            }
        }
        // Single-char operators & punctuation
        let single = match b {
            b'(' => Tok::LParen,
            b')' => Tok::RParen,
            b'{' => Tok::LBrace,
            b'}' => Tok::RBrace,
            b'[' => Tok::LBracket,
            b']' => Tok::RBracket,
            b',' => Tok::Comma,
            b';' => Tok::Semi,
            b'.' => Tok::Dot,
            b':' => Tok::Colon,
            b'?' => Tok::Question,
            b'=' => Tok::Assign,
            b'<' => Tok::Lt,
            b'>' => Tok::Gt,
            b'+' => Tok::Plus,
            b'-' => Tok::Minus,
            b'*' => Tok::Star,
            b'/' => Tok::Slash,
            b'%' => Tok::Percent,
            b'!' => Tok::Bang,
            b'&' => Tok::BitAnd,
            b'|' => Tok::BitOr,
            b'^' => Tok::BitXor,
            other => {
                return Err(GmError::ParseError(format!(
                    "unexpected character '{}'",
                    char::from(other)
                )));
            }
        };
        i += 1;
        push_tok(&mut out, single)?;
    }
    Ok(out)
}
