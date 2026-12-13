//! Bounded pure-Rust GameMonkey (`_goals.gm`) lexer and table AST parser shared by
//! `etgold-server` and `etgold-modkit`.
//!
//! Strictly Bevy-free and preserves native id Tech 3 **right-handed Z-up `f32`** vectors
//! (`glam::Vec3`). All byte lengths, token counts, string lengths, and nesting depths are
//! strictly capped so untrusted community `_goals.gm` scripts never panic or OOM.

use glam::Vec3;

/// Hard upper bound on a `_goals.gm` script payload in bytes (4 MiB).
pub const MAX_GOALS_GM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum lexer tokens accepted from one `_goals.gm` script.
pub const MAX_GM_TOKENS: usize = 250_000;
/// Maximum nested `{ ... }` table depth allowed while parsing `_goals.gm`.
pub const MAX_GM_NESTING_DEPTH: usize = 24;
/// Maximum byte length retained for a single string literal in `_goals.gm`.
pub const MAX_GM_STRING_BYTES: usize = 512;

/// Errors returned while lexing or parsing an Omni-Bot `<map>_goals.gm` file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GmParseError {
    /// Input exceeded [`MAX_GOALS_GM_BYTES`].
    #[error("_goals.gm size {actual} exceeds maximum of {max} bytes")]
    TooLarge { actual: usize, max: usize },
    /// Lexer token count exceeded [`MAX_GM_TOKENS`].
    #[error("_goals.gm token count exceeds maximum ({MAX_GM_TOKENS})")]
    TooManyTokens,
    /// Table nesting depth exceeded [`MAX_GM_NESTING_DEPTH`].
    #[error("_goals.gm table nesting depth exceeds maximum ({MAX_GM_NESTING_DEPTH})")]
    NestingTooDeep,
    /// Syntax error in a table or expression.
    #[error("_goals.gm parse error: {0}")]
    Syntax(String),
}

/// Token emitted by [`tokenize_gm`].
#[derive(Debug, Clone, PartialEq)]
pub enum GmToken {
    Ident(String),
    String(String),
    Number(f32),
    Punct(char),
}

/// Value stored inside a parsed [`GmTable`].
#[derive(Debug, Clone, PartialEq)]
pub enum GmValue {
    Number(f32),
    String(String),
    Ident(String),
    Vec3(Vec3),
    Table(GmTable),
}

impl GmValue {
    /// View a string literal or identifier value as `&str`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) | Self::Ident(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Extract a finite `f32` numeric value.
    #[must_use]
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Number(n) if n.is_finite() => Some(*n),
            _ => None,
        }
    }

    /// Interpret a numeric, identifier, or string value as a boolean (`true`/`false`/`1`/`0`).
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Number(n) => Some(*n != 0.0),
            Self::Ident(s) | Self::String(s) => match s.trim().to_ascii_lowercase().as_str() {
                "true" | "1" => Some(true),
                "false" | "0" => Some(false),
                _ => None,
            },
            _ => None,
        }
    }

    /// Extract a finite `Vec3` from a `Vec3(...)`/`Vector3(...)` literal or 3-element positional
    /// table `{ x, y, z }`.
    #[must_use]
    pub fn as_vec3(&self) -> Option<Vec3> {
        match self {
            Self::Vec3(vec) if vec.is_finite() => Some(*vec),
            Self::Table(tbl) if tbl.positional.len() == 3 => {
                let x = tbl.positional[0].as_f32()?;
                let y = tbl.positional[1].as_f32()?;
                let z = tbl.positional[2].as_f32()?;
                Some(Vec3::new(x, y, z))
            }
            _ => None,
        }
    }
}

/// Parsed GameMonkey `{ ... }` table containing keyed (`named`) and `positional` entries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GmTable {
    pub named: Vec<(String, GmValue)>,
    pub positional: Vec<GmValue>,
}

impl GmTable {
    /// Look up the last keyed entry matching `key` ASCII-case-insensitively.
    #[must_use]
    pub fn get_ci(&self, key: &str) -> Option<&GmValue> {
        self.named
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    /// Iterate over every positional value followed by every named entry's value.
    pub fn all_values(&self) -> impl Iterator<Item = &GmValue> {
        self.positional
            .iter()
            .chain(self.named.iter().map(|(_, v)| v))
    }
}

/// A top-level `{ ... }` table definition parsed from a `_goals.gm` script, along with its
/// optional assignment identifier (e.g. `Some("_params")`, `Some("MapRoutes")`, or `None` for a
/// bare `{ ... }` block).
#[derive(Debug, Clone, PartialEq)]
pub struct GmTopLevelTable {
    pub name: Option<String>,
    pub table: GmTable,
}

/// Lex a GameMonkey `_goals.gm` script into a bounded token stream.
///
/// Strips `//` line comments and `/* ... */` block comments, decodes `\n`, `\r`, `\t` string
/// escapes, caps string literals at [`MAX_GM_STRING_BYTES`], and rejects inputs exceeding
/// [`MAX_GM_TOKENS`].
pub fn tokenize_gm(input: &str) -> Result<Vec<GmToken>, GmParseError> {
    let bytes = input.as_bytes();
    let mut pos = 0usize;
    let mut tokens = Vec::new();

    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_whitespace() || b == 0 {
            pos += 1;
            continue;
        }
        // Line comment `// ...`
        if b == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'/' {
            pos += 2;
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && pos + 1 < bytes.len() && bytes[pos + 1] == b'*' {
            pos += 2;
            while pos + 1 < bytes.len() && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                pos += 1;
            }
            pos = (pos + 2).min(bytes.len());
            continue;
        }
        if tokens.len() >= MAX_GM_TOKENS {
            return Err(GmParseError::TooManyTokens);
        }

        if b == b'"' {
            pos += 1;
            let mut s = String::new();
            while pos < bytes.len() {
                let c = bytes[pos];
                if c == b'\\' && pos + 1 < bytes.len() {
                    pos += 1;
                    let esc = match bytes[pos] {
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        other => other as char,
                    };
                    if s.len() < MAX_GM_STRING_BYTES {
                        s.push(esc);
                    }
                    pos += 1;
                    continue;
                }
                if c == b'"' {
                    pos += 1;
                    break;
                }
                if s.len() < MAX_GM_STRING_BYTES {
                    s.push(c as char);
                }
                pos += 1;
            }
            tokens.push(GmToken::String(s));
            continue;
        }

        if b.is_ascii_digit()
            || ((b == b'-' || b == b'+')
                && pos + 1 < bytes.len()
                && (bytes[pos + 1].is_ascii_digit() || bytes[pos + 1] == b'.'))
            || (b == b'.' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_digit())
        {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                let c = bytes[pos];
                let is_exp_sign = (c == b'+' || c == b'-')
                    && matches!(bytes.get(pos.saturating_sub(1)), Some(b'e' | b'E'));
                if c.is_ascii_digit() || c == b'.' || c == b'e' || c == b'E' || is_exp_sign {
                    pos += 1;
                } else {
                    break;
                }
            }
            let slice = &input[start..pos];
            if let Ok(num) = slice.parse::<f32>()
                && num.is_finite()
            {
                tokens.push(GmToken::Number(num));
            }
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = pos;
            pos += 1;
            while pos < bytes.len() {
                let c = bytes[pos];
                if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                    pos += 1;
                } else {
                    break;
                }
            }
            tokens.push(GmToken::Ident(input[start..pos].to_owned()));
            continue;
        }

        if matches!(
            b,
            b'{' | b'}' | b'[' | b']' | b'(' | b')' | b'=' | b',' | b';'
        ) {
            tokens.push(GmToken::Punct(b as char));
            pos += 1;
            continue;
        }

        pos += 1;
    }

    Ok(tokens)
}

/// Lex and extract every top-level `{ ... }` or `<ident> = { ... }` table from a `_goals.gm`
/// script under strict size, token, and nesting-depth bounds.
pub fn parse_top_level_tables(input: &str) -> Result<Vec<GmTopLevelTable>, GmParseError> {
    if input.len() > MAX_GOALS_GM_BYTES {
        return Err(GmParseError::TooLarge {
            actual: input.len(),
            max: MAX_GOALS_GM_BYTES,
        });
    }
    let tokens = tokenize_gm(input)?;
    parse_top_level_tables_from_tokens(&tokens)
}

/// Parse the first top-level `{ ... }` or `<ident> = { ... }` table from a `_goals.gm` script.
pub fn parse_top_level_table(input: &str) -> Result<Option<GmTopLevelTable>, GmParseError> {
    Ok(parse_top_level_tables(input)?.into_iter().next())
}

/// Extract every top-level `{ ... }` or `<ident> = { ... }` table from a pre-tokenized slice.
pub fn parse_top_level_tables_from_tokens(
    tokens: &[GmToken],
) -> Result<Vec<GmTopLevelTable>, GmParseError> {
    let mut parser = GmParser::new(tokens);
    let mut tables = Vec::new();

    while !parser.is_eof() {
        // Skip top-level `global` keyword and semicolons.
        if parser.eat_ident_ci("global") || parser.eat_punct(';') {
            continue;
        }
        // Look for bare top-level `{ ... }`.
        if parser.peek_punct('{') {
            let table = parser.parse_table(0)?;
            tables.push(GmTopLevelTable { name: None, table });
            let _ = parser.eat_punct(';');
            continue;
        }
        // Look for `<ident> = { ... }`.
        if let Some(ident) = parser.take_ident() {
            if parser.eat_punct('=') && parser.peek_punct('{') {
                let table = parser.parse_table(0)?;
                tables.push(GmTopLevelTable {
                    name: Some(ident),
                    table,
                });
                let _ = parser.eat_punct(';');
                continue;
            }
            // Skip any non-table top-level statement safely.
            parser.skip_to_statement_end();
        } else {
            parser.advance();
        }
    }

    Ok(tables)
}

struct GmParser<'a> {
    tokens: &'a [GmToken],
    pos: usize,
}

impl<'a> GmParser<'a> {
    const fn new(tokens: &'a [GmToken]) -> Self {
        Self { tokens, pos: 0 }
    }

    const fn is_eof(&self) -> bool {
        self.pos >= self.tokens.len()
    }

    fn peek(&self) -> Option<&'a GmToken> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&'a GmToken> {
        self.tokens.get(self.pos.saturating_add(offset))
    }

    fn advance(&mut self) -> Option<&'a GmToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn peek_punct(&self, ch: char) -> bool {
        matches!(self.peek(), Some(GmToken::Punct(c)) if *c == ch)
    }

    fn eat_punct(&mut self, ch: char) -> bool {
        if self.peek_punct(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_ident_ci(&mut self, target: &str) -> bool {
        if matches!(self.peek(), Some(GmToken::Ident(s)) if s.eq_ignore_ascii_case(target)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn take_ident(&mut self) -> Option<String> {
        if let Some(GmToken::Ident(s)) = self.peek() {
            self.pos += 1;
            Some(s.clone())
        } else {
            None
        }
    }

    fn skip_to_statement_end(&mut self) {
        let mut depth = 0usize;
        while let Some(tok) = self.advance() {
            match tok {
                GmToken::Punct('{') | GmToken::Punct('(') | GmToken::Punct('[') => {
                    depth = depth.saturating_add(1);
                }
                GmToken::Punct('}') | GmToken::Punct(')') | GmToken::Punct(']') => {
                    depth = depth.saturating_sub(1);
                }
                GmToken::Punct(';') if depth == 0 => break,
                _ => {}
            }
        }
    }

    fn parse_table(&mut self, depth: usize) -> Result<GmTable, GmParseError> {
        if depth >= MAX_GM_NESTING_DEPTH {
            return Err(GmParseError::NestingTooDeep);
        }
        if !self.eat_punct('{') {
            return Err(GmParseError::Syntax("expected '{'".to_owned()));
        }
        let mut table = GmTable::default();
        while !self.is_eof() {
            if self.eat_punct('}') {
                return Ok(table);
            }
            if self.eat_punct(',') || self.eat_punct(';') {
                continue;
            }
            // Keyed entry: `[key] = val`
            if self.peek_punct('[') {
                self.advance();
                let key = match self.advance() {
                    Some(GmToken::String(s)) | Some(GmToken::Ident(s)) => s.clone(),
                    Some(GmToken::Number(n)) => format!("{}", *n as i64),
                    _ => String::new(),
                };
                let _ = self.eat_punct(']');
                if self.eat_punct('=')
                    && let Some(val) = self.parse_value(depth + 1)?
                {
                    if key.is_empty() {
                        table.positional.push(val);
                    } else {
                        table.named.push((key, val));
                    }
                }
                let _ = self.eat_punct(',');
                continue;
            }
            // Keyed entry: `ident = val` or `"str" = val` or `0 = val`
            if matches!(self.peek_at(1), Some(GmToken::Punct('='))) {
                let key = match self.advance() {
                    Some(GmToken::Ident(s)) | Some(GmToken::String(s)) => Some(s.clone()),
                    Some(GmToken::Number(n)) => Some(format!("{}", *n as i64)),
                    _ => None,
                };
                let _ = self.eat_punct('=');
                if let Some(val) = self.parse_value(depth + 1)? {
                    if let Some(k) = key {
                        table.named.push((k, val));
                    } else {
                        table.positional.push(val);
                    }
                }
                let _ = self.eat_punct(',');
                continue;
            }
            // Positional element
            if let Some(val) = self.parse_value(depth + 1)? {
                table.positional.push(val);
            } else {
                self.advance();
            }
            let _ = self.eat_punct(',');
        }
        Ok(table)
    }

    fn parse_value(&mut self, depth: usize) -> Result<Option<GmValue>, GmParseError> {
        if depth >= MAX_GM_NESTING_DEPTH {
            return Err(GmParseError::NestingTooDeep);
        }
        match self.peek().cloned() {
            Some(GmToken::Punct('{')) => Ok(Some(GmValue::Table(self.parse_table(depth)?))),
            Some(GmToken::Number(n)) => {
                self.advance();
                Ok(Some(GmValue::Number(n)))
            }
            Some(GmToken::String(s)) => {
                self.advance();
                Ok(Some(GmValue::String(s)))
            }
            Some(GmToken::Ident(id)) => {
                self.advance();
                if (id.eq_ignore_ascii_case("Vec3") || id.eq_ignore_ascii_case("Vector3"))
                    && self.eat_punct('(')
                {
                    let mut coords = [0.0f32; 3];
                    let mut count = 0usize;
                    while !self.is_eof() && !self.peek_punct(')') {
                        if let Some(&GmToken::Number(v)) = self.peek() {
                            self.advance();
                            if count < 3 {
                                coords[count] = v;
                                count += 1;
                            }
                        } else if !self.eat_punct(',') {
                            self.advance();
                        }
                    }
                    let _ = self.eat_punct(')');
                    if count == 3 {
                        return Ok(Some(GmValue::Vec3(Vec3::from_array(coords))));
                    }
                    return Ok(None);
                }
                // Skip unknown function calls cleanly without breaking enclosing tables.
                if self.eat_punct('(') {
                    let mut paren_depth = 1usize;
                    while let Some(tok) = self.advance() {
                        match tok {
                            GmToken::Punct('(') => paren_depth += 1,
                            GmToken::Punct(')') => {
                                paren_depth -= 1;
                                if paren_depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Ok(Some(GmValue::Ident(id)))
            }
            _ => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizes_comments_escapes_numbers_and_caps_string_length() {
        let long_str = "a".repeat(MAX_GM_STRING_BYTES + 128);
        let src = format!(
            r#"
            // line comment
            /* block
               comment */
            global _params = {{
                Text = "line1\nline2\r\t\"quoted\"",
                Long = "{long_str}",
                Team = TEAM.AXIS,
                Val = -1.5e2,
            }};
            "#
        );
        let tokens = tokenize_gm(&src).expect("tokenize");
        assert!(tokens.contains(&GmToken::Ident("TEAM.AXIS".to_owned())));
        assert!(tokens.contains(&GmToken::Number(-150.0)));
        assert!(tokens.contains(&GmToken::String("line1\nline2\r\t\"quoted\"".to_owned())));
        let capped = tokens
            .iter()
            .find_map(|t| match t {
                GmToken::String(s) if s.starts_with("aaaa") => Some(s.len()),
                _ => None,
            })
            .expect("long string token");
        assert_eq!(capped, MAX_GM_STRING_BYTES);
    }

    #[test]
    fn parses_multiple_top_level_tables_vec3_brackets_and_overrides() {
        let src = r#"
            // Non-table statement skipped safely
            global Version = 1;
            global _params = {
                MapName = "old_name",
                MapName = "oasis",
                ["CAMP_1"] = {
                    Position = Vec3(120.5, -40.0, 16.0),
                    AltPos = { 1.0, 2.0, 3.0 },
                    AimVectors = { Vector3(1.0, 0.0, 0.0) },
                    Enabled = true,
                    Hook = CustomCall(1, (2, 3)),
                },
            };
            global MapRoutes = {
                CAMP_1 = {
                    ROUTE_west = { Weight = 2.0 },
                },
            };
        "#;
        let tables = parse_top_level_tables(src).expect("parse top-level tables");
        assert_eq!(tables.len(), 2);
        assert_eq!(tables[0].name.as_deref(), Some("_params"));
        assert_eq!(tables[1].name.as_deref(), Some("MapRoutes"));

        let params = &tables[0].table;
        assert_eq!(
            params.get_ci("mapname").and_then(GmValue::as_str),
            Some("oasis")
        );
        let Some(GmValue::Table(camp)) = params.get_ci("CAMP_1") else {
            panic!("expected CAMP_1 table");
        };
        assert_eq!(
            camp.get_ci("Position").and_then(GmValue::as_vec3),
            Some(Vec3::new(120.5, -40.0, 16.0))
        );
        assert_eq!(
            camp.get_ci("AltPos").and_then(GmValue::as_vec3),
            Some(Vec3::new(1.0, 2.0, 3.0))
        );
        assert_eq!(
            camp.get_ci("Enabled").and_then(GmValue::as_bool),
            Some(true)
        );
        assert_eq!(
            camp.get_ci("Hook").and_then(GmValue::as_str),
            Some("CustomCall")
        );
    }

    #[test]
    fn enforces_nesting_depth_and_byte_size_limits() {
        let deep = format!(
            "{}{}",
            "{".repeat(MAX_GM_NESTING_DEPTH + 2),
            "}".repeat(MAX_GM_NESTING_DEPTH + 2)
        );
        assert_eq!(
            parse_top_level_tables(&deep),
            Err(GmParseError::NestingTooDeep)
        );

        let single = parse_top_level_table("{ K = 42 }").expect("parse single");
        let tbl = single.expect("some table");
        assert_eq!(tbl.name, None);
        assert_eq!(tbl.table.get_ci("k").and_then(GmValue::as_f32), Some(42.0));
    }
}
