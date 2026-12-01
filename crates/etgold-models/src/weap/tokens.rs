//! `COM_Parse`-style tokens for `.weap` files and the diagnostic-collecting token cursor.

use super::{MAX_WEAPON_SOUNDS, WeaponParseDiagnostic, opt_model};
use crate::error::ModelError;

pub(super) struct Token {
    pub(super) text: String,
    pub(super) line: usize,
    pub(super) quoted: bool,
}

impl Token {
    pub(super) fn is_open(&self) -> bool {
        !self.quoted && self.text == "{"
    }

    pub(super) fn is_close(&self) -> bool {
        !self.quoted && self.text == "}"
    }

    pub(super) fn is_brace(&self) -> bool {
        !self.quoted && (self.text == "{" || self.text == "}")
    }
}

/// `COM_Parse`-style tokens (whitespace separated, standalone `{`/`}`, `//` and `/* */` comments,
/// quoted strings).
pub(super) fn tokenize(text: &str) -> Vec<Token> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
        } else if c <= b' ' {
            i += 1;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if c == b'{' || c == b'}' {
            out.push(Token {
                text: String::from(c as char),
                line,
                quoted: false,
            });
            i += 1;
        } else if c == b'"' {
            let start = i + 1;
            i += 1;
            while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                i += 1;
            }
            out.push(Token {
                text: String::from_utf8_lossy(&b[start..i]).into_owned(),
                line,
                quoted: true,
            });
            if i < b.len() && b[i] == b'"' {
                i += 1;
            }
        } else {
            let start = i;
            while i < b.len()
                && b[i] > b' '
                && b[i] != b'{'
                && b[i] != b'}'
                && b[i] != b'"'
                && !(b[i] == b'/' && matches!(b.get(i + 1), Some(b'/' | b'*')))
            {
                i += 1;
            }
            out.push(Token {
                text: String::from_utf8_lossy(&b[start..i]).into_owned(),
                line,
                quoted: false,
            });
        }
    }
    out
}

pub(super) struct Tokens {
    pub(super) toks: Vec<Token>,
    pub(super) pos: usize,
    pub(super) diagnostics: Vec<WeaponParseDiagnostic>,
}

impl Tokens {
    pub(super) fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    pub(super) fn next(&mut self) -> Option<&Token> {
        let tok = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    pub(super) fn line(&self) -> usize {
        self.toks
            .get(self.pos.saturating_sub(1))
            .map_or(0, |t| t.line)
    }

    pub(super) fn warn(&mut self, line: usize, message: impl Into<String>) {
        self.diagnostics.push(WeaponParseDiagnostic {
            line,
            message: message.into(),
        });
    }

    pub(super) fn err(&self, message: impl Into<String>) -> ModelError {
        ModelError::ParseText {
            format: "weap",
            line: self.line(),
            message: message.into(),
        }
    }

    pub(super) fn expect_open(&mut self) -> Result<(), ModelError> {
        if self.next().is_some_and(Token::is_open) {
            Ok(())
        } else {
            Err(self.err("expected '{'"))
        }
    }

    pub(super) fn opt_open(&mut self, key: &str, key_line: usize) -> Result<bool, ModelError> {
        if self.peek().is_some_and(Token::is_open) {
            self.pos += 1;
            Ok(true)
        } else {
            self.warn(key_line, format!("expected '{{' after '{key}'"));
            self.skip_value(key_line)?;
            Ok(false)
        }
    }

    pub(super) fn opt_string(&mut self, key: &str, key_line: usize) -> Option<String> {
        let tok = self.peek()?;
        if tok.is_brace() || (tok.line != key_line && !tok.quoted) {
            self.warn(key_line, format!("expected value after '{key}'"));
            return None;
        }
        let s = tok.text.clone();
        self.pos += 1;
        Some(s)
    }

    pub(super) fn opt_float_component(
        &mut self,
        key: &str,
        key_line: usize,
        first_component: bool,
    ) -> Option<f32> {
        let Some(tok) = self.peek() else {
            self.warn(key_line, format!("expected number after '{key}'"));
            return None;
        };
        if tok.is_brace()
            || (tok.line != key_line && !tok.quoted)
            || self.toks.get(self.pos + 1).is_some_and(Token::is_open)
        {
            self.warn(key_line, format!("expected number after '{key}'"));
            return None;
        }
        if let Ok(v) = tok.text.parse::<f32>()
            && v.is_finite()
        {
            self.pos += 1;
            return Some(v);
        }
        let tok_line = tok.line;
        let tok_text = tok.text.clone();
        let next_numeric_on_line = self
            .toks
            .get(self.pos + 1)
            .is_some_and(|n| n.line == key_line && !n.quoted && n.text.parse::<f32>().is_ok());
        if first_component || next_numeric_on_line {
            self.pos += 1;
        }
        self.warn(
            tok_line,
            format!("expected number after '{key}', found '{tok_text}'"),
        );
        None
    }

    pub(super) fn skip_rest_of_numeric_line(&mut self, key_line: usize) {
        while self
            .peek()
            .is_some_and(|t| t.line == key_line && !t.quoted && t.text.parse::<f32>().is_ok())
        {
            self.pos += 1;
        }
    }

    pub(super) fn opt_float(&mut self, key: &str, key_line: usize) -> Option<f32> {
        self.opt_float_component(key, key_line, true)
    }

    pub(super) fn opt_i32(&mut self, key: &str, key_line: usize) -> Option<i32> {
        let Some(tok) = self.peek() else {
            self.warn(key_line, format!("expected integer after '{key}'"));
            return None;
        };
        if tok.is_brace()
            || (tok.line != key_line && !tok.quoted)
            || self.toks.get(self.pos + 1).is_some_and(Token::is_open)
        {
            self.warn(key_line, format!("expected integer after '{key}'"));
            return None;
        }
        if let Ok(v) = tok.text.parse::<i32>() {
            self.pos += 1;
            return Some(v);
        }
        let tok_line = tok.line;
        let tok_text = tok.text.clone();
        self.pos += 1;
        self.warn(
            tok_line,
            format!("expected integer after '{key}', found '{tok_text}'"),
        );
        None
    }

    pub(super) fn opt_vec2(&mut self, key: &str, key_line: usize) -> Option<[f32; 2]> {
        let Some(a) = self.opt_float_component(key, key_line, true) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        let Some(b) = self.opt_float_component(key, key_line, false) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        Some([a, b])
    }

    pub(super) fn opt_vec3(&mut self, key: &str, key_line: usize) -> Option<[f32; 3]> {
        let Some(a) = self.opt_float_component(key, key_line, true) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        let Some(b) = self.opt_float_component(key, key_line, false) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        let Some(c) = self.opt_float_component(key, key_line, false) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        Some([a, b, c])
    }

    /// `CG_RW_ParseWeaponSound`: either one sound path, or ET:Legacy's counted form
    /// `<n> "<prefix>"` expanding to `<prefix>1.wav` .. `<prefix><n>.wav` (capped at
    /// [`MAX_WEAPON_SOUNDS`]).
    pub(super) fn parse_weapon_sounds(&mut self, key: &str, key_line: usize) -> Vec<String> {
        let Some(first) = self.peek() else {
            self.warn(key_line, format!("expected value after '{key}'"));
            return Vec::new();
        };
        if first.is_brace() || (first.line != key_line && !first.quoted) {
            self.warn(key_line, format!("expected value after '{key}'"));
            return Vec::new();
        }
        let first_text = first.text.clone();
        let first_line = first.line;
        let first_quoted = first.quoted;
        self.pos += 1;

        if !first_quoted && let Ok(count) = first_text.parse::<i32>() {
            let Some(prefix) = self.opt_string(key, key_line) else {
                return Vec::new();
            };
            if count <= 0 {
                self.warn(
                    first_line,
                    format!("non-positive sound count {count} after '{key}'"),
                );
                return Vec::new();
            }
            let count = count as usize;
            if count > MAX_WEAPON_SOUNDS {
                self.warn(
                    first_line,
                    format!(
                        "sound count {count} after '{key}' exceeds maximum {MAX_WEAPON_SOUNDS}; \
                         clamping"
                    ),
                );
            }
            let Some(prefix) = opt_model(prefix) else {
                return Vec::new();
            };
            return (1..=count.min(MAX_WEAPON_SOUNDS))
                .map(|i| format!("{prefix}{i}.wav"))
                .collect();
        }
        opt_model(first_text).into_iter().collect()
    }

    pub(super) fn skip_braced_block(&mut self) -> Result<(), ModelError> {
        let mut depth = 0_usize;
        while let Some(tok) = self.next() {
            if tok.is_open() {
                depth += 1;
            } else if tok.is_close() {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
        Err(self.err("unexpected end of block"))
    }

    /// Skip the value(s) of an unknown key: a balanced `{ ... }` block, a bare flag with no value
    /// on the same line, or one token followed by trailing numeric tokens (plus an optional quoted
    /// path after a numeric count, or an attached `{ ... }` block).
    pub(super) fn skip_value(&mut self, key_line: usize) -> Result<(), ModelError> {
        let Some(first) = self.peek() else {
            return Ok(());
        };
        if first.is_close() {
            return Ok(());
        }
        if first.is_open() {
            return self.skip_braced_block();
        }
        if first.line != key_line && !first.quoted {
            return Ok(());
        }
        let first_numeric = !first.quoted && first.text.parse::<f32>().is_ok();
        self.pos += 1;
        if first_numeric {
            self.skip_rest_of_numeric_line(key_line);
            if self.peek().is_some_and(|t| t.line == key_line && t.quoted) {
                self.pos += 1;
            }
        }
        if self.peek().is_some_and(Token::is_open) {
            return self.skip_braced_block();
        }
        Ok(())
    }
}
