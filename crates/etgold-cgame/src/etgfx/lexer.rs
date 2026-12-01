//! Streaming `COM_ParseExt`-style tokenizer for `.etgfx` scripts.
//!
//! Rules (shader-script dialect):
//! - any byte `<= ' '` is whitespace; newlines are tracked so statements can be line based;
//! - `//` line comments and `/* ... */` block comments (an unterminated block comment runs to EOF);
//! - `"quoted strings"` form one token without escapes and end at the closing quote or at the end
//!   of the line, so an unterminated quote cannot swallow the rest of the file;
//! - `{`, `}` and `;` are always single-character tokens and also end a bare word.
//!
//! The lexer never allocates: tokens borrow from the source text. Splits only happen on ASCII
//! bytes, so every slice lies on a UTF-8 character boundary.

/// Token classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TokKind {
    /// Bare word (keyword, name or number).
    Word,
    /// Contents of a `"quoted string"`.
    Quoted,
    /// `{`
    Open,
    /// `}`
    Close,
    /// `;` statement separator.
    Semi,
}

/// One token borrowed from the source text.
#[derive(Debug, Clone, Copy)]
pub(super) struct Token<'a> {
    pub text: &'a str,
    pub kind: TokKind,
    /// 1-based source line of the token start.
    pub line: u32,
    /// A newline (or the start of input) separates this token from the previous one.
    pub newline_before: bool,
}

impl Token<'_> {
    /// Word or quoted string (i.e. usable as a keyword or argument).
    pub fn is_value(&self) -> bool {
        matches!(self.kind, TokKind::Word | TokKind::Quoted)
    }
}

/// Streaming tokenizer with one token of lookahead.
pub(super) struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    newline_pending: bool,
    peeked: Option<Option<Token<'a>>>,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            line: 1,
            newline_pending: true,
            peeked: None,
        }
    }

    /// Returns the next token without consuming it.
    pub fn peek(&mut self) -> Option<Token<'a>> {
        if self.peeked.is_none() {
            self.peeked = Some(self.scan());
        }
        self.peeked.flatten()
    }

    /// Consumes and returns the next token.
    pub fn next_token(&mut self) -> Option<Token<'a>> {
        match self.peeked.take() {
            Some(tok) => tok,
            None => self.scan(),
        }
    }

    /// Line of the next token, or the current line at EOF (for diagnostics).
    pub fn line(&mut self) -> u32 {
        match self.peek() {
            Some(tok) => tok.line,
            None => self.line,
        }
    }

    fn scan(&mut self) -> Option<Token<'a>> {
        let b = self.src.as_bytes();
        loop {
            let c = *b.get(self.pos)?;
            if c == b'\n' {
                self.line = self.line.saturating_add(1);
                self.newline_pending = true;
                self.pos += 1;
            } else if c <= b' ' {
                self.pos += 1;
            } else if c == b'/' && b.get(self.pos + 1) == Some(&b'/') {
                while self.pos < b.len() && b[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else if c == b'/' && b.get(self.pos + 1) == Some(&b'*') {
                self.pos += 2;
                while self.pos < b.len()
                    && !(b[self.pos] == b'*' && b.get(self.pos + 1) == Some(&b'/'))
                {
                    if b[self.pos] == b'\n' {
                        self.line = self.line.saturating_add(1);
                        self.newline_pending = true;
                    }
                    self.pos += 1;
                }
                self.pos = (self.pos + 2).min(b.len());
            } else {
                break;
            }
        }

        let c = b[self.pos];
        let line = self.line;
        let newline_before = std::mem::take(&mut self.newline_pending);
        let (kind, start, end) = match c {
            b'{' | b'}' | b';' => {
                let kind = match c {
                    b'{' => TokKind::Open,
                    b'}' => TokKind::Close,
                    _ => TokKind::Semi,
                };
                self.pos += 1;
                (kind, self.pos - 1, self.pos)
            }
            b'"' => {
                let start = self.pos + 1;
                let mut i = start;
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    i += 1;
                }
                // Skip the closing quote; a newline is left for the next scan to count.
                self.pos = if i < b.len() && b[i] == b'"' {
                    i + 1
                } else {
                    i
                };
                (TokKind::Quoted, start, i)
            }
            _ => {
                let start = self.pos;
                let mut i = start;
                while i < b.len()
                    && b[i] > b' '
                    && !matches!(b[i], b'{' | b'}' | b';' | b'"')
                    && !(b[i] == b'/' && matches!(b.get(i + 1), Some(b'/' | b'*')))
                {
                    i += 1;
                }
                self.pos = i;
                (TokKind::Word, start, i)
            }
        };
        Some(Token {
            text: &self.src[start..end],
            kind,
            line,
            newline_before,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<(TokKind, String, bool)> {
        let mut lx = Lexer::new(src);
        let mut out = Vec::new();
        while let Some(t) = lx.next_token() {
            out.push((t.kind, t.text.to_owned(), t.newline_before));
        }
        out
    }

    #[test]
    fn splits_braces_semicolons_and_comments() {
        let toks = kinds("on gib{spawn a;suppress blood} // tail\n/* x\n y */ \"q s\"");
        let texts: Vec<&str> = toks.iter().map(|t| t.1.as_str()).collect();
        assert_eq!(
            texts,
            [
                "on", "gib", "{", "spawn", "a", ";", "suppress", "blood", "}", "q s"
            ]
        );
        assert_eq!(toks[9].0, TokKind::Quoted);
        assert!(toks[9].2, "quoted token after a block comment newline");
        assert!(toks[0].2 && !toks[1].2);
    }

    #[test]
    fn unterminated_quote_stops_at_line_end() {
        let toks = kinds("effect \"abc\nnext");
        assert_eq!(toks[1].1, "abc");
        assert_eq!(toks[2].1, "next");
        assert!(toks[2].2);
    }

    #[test]
    fn unterminated_block_comment_runs_to_eof() {
        assert_eq!(kinds("a /* b c").len(), 1);
    }
}
