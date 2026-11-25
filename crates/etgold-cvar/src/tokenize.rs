//! `Cmd_TokenizeString`-compatible argument tokenizer.
//!
//! Port of `Cmd_TokenizeString2` from ET:Legacy `src/qcommon/cmd.c`
//! (`etlegacy/etlegacy@9a1318e`). Unlike [`crate::tokenize_commands`], this
//! never splits on `;`: it tokenizes exactly one command line the way the
//! engine does for server commands, console commands and `cmd` forwarding.
//!
//! Rules reproduced from the C implementation:
//! - Any byte `<= ' '` is whitespace (so control characters separate tokens).
//! - `"quoted strings"` form one token; there is no `\"` escaping and an
//!   unterminated quote runs to the end of input.
//! - A quote also terminates an unquoted token (`a"b c"` → `a`, `b c`).
//! - `//` starts a comment unless it directly follows `:` (so `http://` works).
//! - `/* ... */` comments are skipped between tokens and terminate a token.
//! - At most [`MAX_STRING_TOKENS`] tokens are produced.

/// Maximum number of tokens produced (`MAX_STRING_TOKENS`).
pub const MAX_STRING_TOKENS: usize = 256;

/// Tokenizer behaviour switches mirroring the `Cmd_TokenizeString*` variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenizeOptions {
    /// Treat `"` as an ordinary character (`Cmd_TokenizeStringIgnoreQuotes`).
    pub ignore_quotes: bool,
    /// Honour `//` and `/* */` comments (false for
    /// `Cmd_TokenizeStringIncludeComments`).
    pub check_comments: bool,
}

impl Default for TokenizeOptions {
    fn default() -> Self {
        Self {
            ignore_quotes: false,
            check_comments: true,
        }
    }
}

/// A tokenized command line (`cmd_argc` / `cmd_argv` / `cmd_cmd`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CmdArgs {
    raw: String,
    argv: Vec<String>,
}

impl CmdArgs {
    /// Tokenize like `Cmd_TokenizeString`.
    pub fn tokenize(text: &str) -> Self {
        Self::tokenize_with(text, TokenizeOptions::default())
    }

    /// Tokenize with explicit options.
    pub fn tokenize_with(text: &str, opts: TokenizeOptions) -> Self {
        Self {
            raw: text.to_owned(),
            argv: tokenize_with(text, opts),
        }
    }

    /// Number of tokens (`Cmd_Argc`).
    pub fn argc(&self) -> usize {
        self.argv.len()
    }

    /// Token `n`, or `""` when out of range (`Cmd_Argv`).
    pub fn argv(&self, n: usize) -> &str {
        self.argv.get(n).map(String::as_str).unwrap_or("")
    }

    /// All tokens.
    pub fn tokens(&self) -> &[String] {
        &self.argv
    }

    /// Tokens `n..` joined by single spaces (`Cmd_ArgsFrom`).
    pub fn args_from(&self, n: usize) -> String {
        self.argv.get(n..).map(|s| s.join(" ")).unwrap_or_default()
    }

    /// Tokens `1..` joined by single spaces (`Cmd_Args`).
    pub fn args(&self) -> String {
        self.args_from(1)
    }

    /// The untokenized input line (`Cmd_Cmd`).
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// True when there are no tokens.
    pub fn is_empty(&self) -> bool {
        self.argv.is_empty()
    }
}

/// Tokenize like `Cmd_TokenizeString`, returning the argument vector.
pub fn tokenize(text: &str) -> Vec<String> {
    tokenize_with(text, TokenizeOptions::default())
}

/// Zero-copy tokenizer like `Cmd_TokenizeString`, returning slices into `text`.
#[must_use]
pub fn tokenize_slices(text: &str) -> Vec<&str> {
    tokenize_slices_with(text, TokenizeOptions::default())
}

/// Zero-copy tokenizer with explicit [`TokenizeOptions`], returning slices into `text`.
#[must_use]
pub fn tokenize_slices_with(text: &str, opts: TokenizeOptions) -> Vec<&str> {
    let mut out = Vec::new();
    tokenize_each(text, opts, |tok| out.push(tok));
    out
}

/// Tokenize with explicit [`TokenizeOptions`].
pub fn tokenize_with(text: &str, opts: TokenizeOptions) -> Vec<String> {
    let mut out = Vec::new();
    tokenize_each(text, opts, |tok| out.push(tok.to_owned()));
    out
}

fn tokenize_each<'a>(text: &'a str, opts: TokenizeOptions, mut push: impl FnMut(&'a str)) {
    let b = text.as_bytes();
    let mut count = 0usize;
    let mut i = 0usize;
    // `//` is a comment unless it is directly preceded by ':' (http://).
    let is_line_comment = |i: usize| -> bool {
        opts.check_comments
            && b.get(i) == Some(&b'/')
            && b.get(i + 1) == Some(&b'/')
            && (i == 0 || b[i - 1] != b':')
    };
    let is_block_comment =
        |i: usize| opts.check_comments && b.get(i) == Some(&b'/') && b.get(i + 1) == Some(&b'*');

    loop {
        if count == MAX_STRING_TOKENS {
            return;
        }

        // Skip whitespace and comments.
        loop {
            while i < b.len() && b[i] <= b' ' {
                i += 1;
            }
            if i >= b.len() || is_line_comment(i) {
                return;
            }
            if is_block_comment(i) {
                while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                if i >= b.len() {
                    return;
                }
                i += 2;
            } else {
                break;
            }
        }

        // Quoted token.
        if !opts.ignore_quotes && b[i] == b'"' {
            i += 1;
            let start = i;
            while i < b.len() && b[i] != b'"' {
                i += 1;
            }
            // All delimiters checked above are ASCII (`< 0x80`), so `start` and `i`
            // are guaranteed UTF-8 character boundaries in `text`.
            push(&text[start..i]);
            count += 1;
            if i >= b.len() {
                return;
            }
            i += 1;
            continue;
        }

        // Regular token.
        let start = i;
        while i < b.len() {
            let c = b[i];
            if c <= b' '
                || (!opts.ignore_quotes && c == b'"')
                || is_line_comment(i)
                || is_block_comment(i)
            {
                break;
            }
            i += 1;
        }
        push(&text[start..i]);
        count += 1;
        if i >= b.len() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_with_quoted_colored_text_and_client_number() {
        let args = CmdArgs::tokenize("chat \"^7foo: hi\" 3");
        assert_eq!(args.argc(), 3);
        assert_eq!(args.argv(0), "chat");
        assert_eq!(args.argv(1), "^7foo: hi");
        assert_eq!(args.argv(2), "3");
        assert_eq!(args.argv(9), "");
    }

    #[test]
    fn semicolons_are_not_separators() {
        assert_eq!(tokenize("say a;b"), vec!["say", "a;b"]);
    }

    #[test]
    fn comments_and_urls() {
        assert_eq!(tokenize("echo hi // tail"), vec!["echo", "hi"]);
        assert_eq!(
            tokenize("connect http://example.org/x"),
            vec!["connect", "http://example.org/x"]
        );
        assert_eq!(tokenize("a /* b */ c"), vec!["a", "c"]);
        assert_eq!(tokenize("a/* b */c"), vec!["a", "c"]);
        assert!(tokenize("// all comment").is_empty());
        assert_eq!(
            tokenize_with(
                "a // b",
                TokenizeOptions {
                    check_comments: false,
                    ..Default::default()
                }
            ),
            vec!["a", "//", "b"]
        );
    }

    #[test]
    fn quotes_split_tokens_and_unterminated_quote_runs_to_end() {
        assert_eq!(tokenize("a\"b c\"d"), vec!["a", "b c", "d"]);
        assert_eq!(tokenize("say \"open"), vec!["say", "open"]);
        assert_eq!(tokenize("x \"\" y"), vec!["x", "", "y"]);
        assert_eq!(
            tokenize_with(
                "say \"a b\"",
                TokenizeOptions {
                    ignore_quotes: true,
                    ..Default::default()
                }
            ),
            vec!["say", "\"a", "b\""]
        );
    }

    #[test]
    fn control_chars_are_whitespace_and_utf8_survives() {
        assert_eq!(tokenize("\tcs\x01 12  é"), vec!["cs", "12", "é"]);
        assert_eq!(tokenize_slices("\tcs\x01 12  é"), vec!["cs", "12", "é"]);
    }

    #[test]
    fn args_join_and_token_limit() {
        let a = CmdArgs::tokenize("cmd  one   \"two three\"");
        assert_eq!(a.args(), "one two three");
        assert_eq!(a.args_from(2), "two three");
        assert_eq!(a.args_from(5), "");
        let many = "x ".repeat(MAX_STRING_TOKENS + 10);
        assert_eq!(tokenize(&many).len(), MAX_STRING_TOKENS);
    }
}
