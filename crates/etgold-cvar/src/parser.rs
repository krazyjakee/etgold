//! Quake / idTech3 command buffer tokenizer and `.cfg` parser.

use serde::{Deserialize, Serialize};

/// Default maximum recursion depth for `vstr` command expansion.
pub const MAX_VSTR_DEPTH: usize = 16;

/// A single tokenized command from a Quake command buffer or `.cfg` file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandLine {
    /// Tokens of this command, where `tokens[0]` is the command name.
    pub tokens: Vec<String>,
}

impl CommandLine {
    /// Creates a new `CommandLine` from a list of tokens.
    #[must_use]
    pub fn new(tokens: Vec<String>) -> Self {
        Self { tokens }
    }

    /// Returns the command name (first token), if present.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.tokens.first().map(String::as_str)
    }

    /// Returns the argument slice (all tokens after the command name).
    #[must_use]
    pub fn args(&self) -> &[String] {
        if self.tokens.len() > 1 {
            &self.tokens[1..]
        } else {
            &[]
        }
    }

    /// Returns the `index`-th argument (0-based after the command name), if present.
    #[must_use]
    pub fn arg(&self, index: usize) -> Option<&str> {
        self.args().get(index).map(String::as_str)
    }

    /// Joins arguments starting at `start_arg` (0-based in [`Self::args`]) with spaces.
    #[must_use]
    pub fn joined_args(&self, start_arg: usize) -> String {
        let args = self.args();
        if start_arg >= args.len() {
            String::new()
        } else {
            args[start_arg..].join(" ")
        }
    }

    /// Returns the total number of tokens (command name + arguments).
    #[must_use]
    pub fn len(&self) -> usize {
        self.tokens.len()
    }

    /// Returns `true` if this command line contains no tokens.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }
}

/// A parsed command from a Quake / W:ET `.cfg` file or console buffer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigCommand {
    /// `set <name> <value>`
    Set {
        /// Cvar name.
        name: String,
        /// Cvar value.
        value: String,
    },
    /// `seta <name> <value>` (sets `CvarFlags::ARCHIVE`).
    SetA {
        /// Cvar name.
        name: String,
        /// Cvar value.
        value: String,
    },
    /// `sets <name> <value>` (sets `CvarFlags::SERVERINFO`).
    SetS {
        /// Cvar name.
        name: String,
        /// Cvar value.
        value: String,
    },
    /// `setu <name> <value>` (sets `CvarFlags::USERINFO`).
    SetU {
        /// Cvar name.
        name: String,
        /// Cvar value.
        value: String,
    },
    /// `setl <name> <value>` (sets `CvarFlags::LATCH`).
    SetL {
        /// Cvar name.
        name: String,
        /// Cvar value.
        value: String,
    },
    /// `bind <key> <command>`
    Bind {
        /// Key identifier (e.g. `w`, `SPACE`, `MOUSE1`).
        key: String,
        /// Bound command string.
        command: String,
    },
    /// `unbind <key>`
    Unbind {
        /// Key identifier to unbind.
        key: String,
    },
    /// `unbindall`
    UnbindAll,
    /// `vstr <name>`
    Vstr {
        /// Name of the cvar whose value should be executed as commands.
        name: String,
    },
    /// `exec <filename>`
    Exec {
        /// Path/name of the `.cfg` script to execute.
        filename: String,
    },
    /// Any other console/config command.
    Generic {
        /// Command name as written.
        name: String,
        /// Command arguments.
        args: Vec<String>,
    },
}

/// Alias representing a parsed command returned from [`crate::CvarRegistry::apply_cfg`].
pub type ParsedCommand = ConfigCommand;

impl ConfigCommand {
    /// Converts a tokenized [`CommandLine`] into a structured [`ConfigCommand`].
    ///
    /// Returns `None` if `line` has no tokens.
    #[must_use]
    pub fn from_command_line(line: &CommandLine) -> Option<Self> {
        let name = line.name()?;
        if name.eq_ignore_ascii_case("unbindall") {
            return Some(Self::UnbindAll);
        }
        if line.tokens.len() >= 2 {
            if name.eq_ignore_ascii_case("set") {
                return Some(Self::Set {
                    name: line.tokens[1].clone(),
                    value: set_value(&line.tokens),
                });
            }
            if name.eq_ignore_ascii_case("seta") {
                return Some(Self::SetA {
                    name: line.tokens[1].clone(),
                    value: set_value(&line.tokens),
                });
            }
            if name.eq_ignore_ascii_case("sets") {
                return Some(Self::SetS {
                    name: line.tokens[1].clone(),
                    value: set_value(&line.tokens),
                });
            }
            if name.eq_ignore_ascii_case("setu") {
                return Some(Self::SetU {
                    name: line.tokens[1].clone(),
                    value: set_value(&line.tokens),
                });
            }
            if name.eq_ignore_ascii_case("setl") {
                return Some(Self::SetL {
                    name: line.tokens[1].clone(),
                    value: set_value(&line.tokens),
                });
            }
            if name.eq_ignore_ascii_case("bind") {
                return Some(Self::Bind {
                    key: line.tokens[1].clone(),
                    command: join_bind_command(&line.tokens[2..]),
                });
            }
            if name.eq_ignore_ascii_case("unbind") {
                return Some(Self::Unbind {
                    key: line.tokens[1].clone(),
                });
            }
            if name.eq_ignore_ascii_case("vstr") {
                return Some(Self::Vstr {
                    name: line.tokens[1].clone(),
                });
            }
            if name.eq_ignore_ascii_case("exec") {
                return Some(Self::Exec {
                    filename: line.tokens[1].clone(),
                });
            }
        }
        Some(Self::Generic {
            name: name.to_string(),
            args: line.args().to_vec(),
        })
    }

    /// Consumes a tokenized [`CommandLine`] into a structured [`ConfigCommand`] without
    /// cloning tokens.
    ///
    /// Returns `None` if `line` has no tokens.
    #[must_use]
    pub fn from_command_line_owned(mut line: CommandLine) -> Option<Self> {
        let len = line.tokens.len();
        if len == 0 {
            return None;
        }
        let cmd = line.tokens[0].as_str();
        if cmd.eq_ignore_ascii_case("unbindall") {
            return Some(Self::UnbindAll);
        }
        if len >= 2 {
            if cmd.eq_ignore_ascii_case("set") {
                let value = take_set_value(&mut line.tokens);
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let name = iter.next()?;
                return Some(Self::Set { name, value });
            }
            if cmd.eq_ignore_ascii_case("seta") {
                let value = take_set_value(&mut line.tokens);
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let name = iter.next()?;
                return Some(Self::SetA { name, value });
            }
            if cmd.eq_ignore_ascii_case("sets") {
                let value = take_set_value(&mut line.tokens);
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let name = iter.next()?;
                return Some(Self::SetS { name, value });
            }
            if cmd.eq_ignore_ascii_case("setu") {
                let value = take_set_value(&mut line.tokens);
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let name = iter.next()?;
                return Some(Self::SetU { name, value });
            }
            if cmd.eq_ignore_ascii_case("setl") {
                let value = take_set_value(&mut line.tokens);
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let name = iter.next()?;
                return Some(Self::SetL { name, value });
            }
            if cmd.eq_ignore_ascii_case("bind") {
                let command = if line.tokens.len() == 3 {
                    line.tokens.pop().unwrap_or_default()
                } else {
                    join_bind_command(&line.tokens[2..])
                };
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let key = iter.next()?;
                return Some(Self::Bind { key, command });
            }
            if cmd.eq_ignore_ascii_case("unbind") {
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let key = iter.next()?;
                return Some(Self::Unbind { key });
            }
            if cmd.eq_ignore_ascii_case("vstr") {
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let name = iter.next()?;
                return Some(Self::Vstr { name });
            }
            if cmd.eq_ignore_ascii_case("exec") {
                let mut iter = line.tokens.into_iter();
                let _ = iter.next();
                let filename = iter.next()?;
                return Some(Self::Exec { filename });
            }
        }
        let mut iter = line.tokens.into_iter();
        let name = iter.next()?;
        let args = iter.collect();
        Some(Self::Generic { name, args })
    }
}

fn take_set_value(tokens: &mut Vec<String>) -> String {
    if tokens.len() >= 4 && tokens.last().is_some_and(|t| t == "unsafe") {
        tokens.pop();
    }
    take_joined_from(tokens, 2)
}

/// Joins the command tokens of a `bind <key> <command...>` line (`Key_SetBinding` from
/// `Cmd_ArgsFrom(2)` re-tokenized): a single token is the binding verbatim, so
/// `bind w "+forward; +sprint"` stays a compound bind; with several tokens, every token after
/// the first that needs it is re-quoted, so `bind k echo "hello; world"` keeps one `echo`.
#[must_use]
pub fn join_bind_command(tokens: &[String]) -> String {
    let Some((head, rest)) = tokens.split_first() else {
        return String::new();
    };
    let mut out = head.clone();
    for token in rest {
        out.push(' ');
        if bind_token_needs_quotes(token) {
            out.push('"');
            out.push_str(token);
            out.push('"');
        } else {
            out.push_str(token);
        }
    }
    out
}

/// Whether a token must be quoted to survive `Cbuf` splitting and `Cmd_TokenizeString`.
fn bind_token_needs_quotes(token: &str) -> bool {
    token.is_empty()
        || token.bytes().any(|b| b <= b' ' || b == b';')
        || token.contains("//")
        || token.contains("/*")
}

fn take_joined_from(tokens: &mut Vec<String>, start: usize) -> String {
    match tokens.len().saturating_sub(start) {
        0 => String::new(),
        1 => tokens.pop().unwrap_or_default(),
        _ => tokens[start..].join(" "),
    }
}

/// Tokenizes a Quake / W:ET command buffer or `.cfg` text into individual [`CommandLine`]s.
///
/// Supports:
/// - Newline (`\n`, `\r\n`) and `;` command chaining (outside quotes)
/// - `//` line comments and `/* ... */` block comments (outside quotes)
/// - Quoted strings preserving spaces, `;`, `//`, and empty strings `""`
/// - Graceful handling of unclosed quotes or comments without panicking
#[must_use]
pub fn tokenize_commands(input: &str) -> Vec<CommandLine> {
    let mut commands = Vec::new();
    let mut current_tokens: Vec<String> = Vec::new();
    let mut chars = input.chars().peekable();

    while let Some(&ch) = chars.peek() {
        match ch {
            '\n' | '\r' | ';' => {
                chars.next();
                if !current_tokens.is_empty() {
                    commands.push(CommandLine::new(std::mem::take(&mut current_tokens)));
                }
            }
            c if c.is_whitespace() => {
                chars.next();
            }
            '"' => {
                chars.next();
                let mut token = String::new();
                while let Some(&qch) = chars.peek() {
                    if qch == '"' {
                        chars.next();
                        break;
                    }
                    if qch == '\n' || qch == '\r' {
                        break;
                    }
                    token.push(qch);
                    chars.next();
                }
                current_tokens.push(token);
            }
            '/' => {
                chars.next();
                match chars.peek().copied() {
                    Some('/') => {
                        chars.next();
                        while let Some(&cch) = chars.peek() {
                            if cch == '\n' || cch == '\r' {
                                break;
                            }
                            chars.next();
                        }
                    }
                    Some('*') => {
                        chars.next();
                        while let Some(bch) = chars.next() {
                            if bch == '*' && chars.peek() == Some(&'/') {
                                chars.next();
                                break;
                            }
                        }
                    }
                    _ => {
                        let mut token = String::from("/");
                        consume_unquoted_rest(&mut chars, &mut token);
                        current_tokens.push(token);
                    }
                }
            }
            _ => {
                let mut token = String::new();
                consume_unquoted_rest(&mut chars, &mut token);
                current_tokens.push(token);
            }
        }
    }

    if !current_tokens.is_empty() {
        commands.push(CommandLine::new(current_tokens));
    }

    commands
}

fn consume_unquoted_rest(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, token: &mut String) {
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() || ch == ';' || ch == '"' {
            break;
        }
        token.push(ch);
        chars.next();
    }
}

/// Locates the next command in buffered command text exactly like `Cbuf_Execute`.
///
/// Returns `(line_len, consumed_len)`: the command is `text[..line_len]` and the caller should
/// drop `text[..consumed_len]` (which also covers the `;` / newline separator).
///
/// Splitting rules reproduced from ET:Legacy `src/qcommon/cmd.c` (`Cbuf_Execute`):
/// - `;` separates commands, except inside `"quotes"` or `//` / `/* */` comments.
/// - `\n` / `\r` always end a command (quotes never span lines), except inside `/* */`.
/// - The end of a `/* ... */` comment also ends the command.
#[must_use]
pub fn next_command_span(text: &str) -> (usize, usize) {
    let b = text.as_bytes();
    let mut quotes = 0u32;
    let mut in_star = false;
    let mut in_slash = false;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'"' {
            quotes += 1;
        }
        if quotes & 1 == 0 {
            if i + 1 < b.len() {
                if !in_star && b[i] == b'/' && b[i + 1] == b'/' {
                    in_slash = true;
                } else if !in_slash && b[i] == b'/' && b[i + 1] == b'*' {
                    in_star = true;
                } else if in_star && b[i] == b'*' && b[i + 1] == b'/' {
                    // Keep the closing `*/` with the command it terminates.
                    return (i + 2, i + 2);
                }
            }
            if !in_slash && !in_star && b[i] == b';' {
                return (i, i + 1);
            }
        }
        if !in_star && (b[i] == b'\n' || b[i] == b'\r') {
            return (i, i + 1);
        }
        i += 1;
    }
    (b.len(), b.len())
}

/// Splits command buffer text into individual (untokenized) commands using
/// [`next_command_span`]. Empty commands are skipped.
#[must_use]
pub fn split_command_text(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let (line_len, consumed) = next_command_span(rest);
        let line = rest[..line_len].trim();
        if !line.is_empty() {
            out.push(line);
        }
        rest = &rest[consumed..];
    }
    out
}

/// Parses `.cfg` text into a sequence of [`ConfigCommand`]s.
///
/// Never panics on malformed or real-world `etconfig.cfg` inputs.
#[must_use]
pub fn parse_cfg(cfg_text: &str) -> Vec<ConfigCommand> {
    tokenize_commands(cfg_text)
        .into_iter()
        .filter_map(ConfigCommand::from_command_line_owned)
        .collect()
}

/// Value of a `set`/`seta`/`sets`/`setu`/`setl` line: tokens `2..`, dropping a trailing `unsafe`
/// marker (`Cvar_Set_f`, written by `Cvar_WriteVariables` for `CVAR_UNSAFE` cvars).
#[must_use]
pub fn set_value(tokens: &[String]) -> String {
    let end = if tokens.len() >= 4 && tokens[tokens.len() - 1] == "unsafe" {
        tokens.len() - 1
    } else {
        tokens.len()
    };
    tokens.get(2..end).map(|t| t.join(" ")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_value_drops_trailing_unsafe_marker() {
        let cmds = parse_cfg("seta r_mode \"4\" unsafe\nset a b c\nset u unsafe\n");
        assert_eq!(
            cmds,
            vec![
                ConfigCommand::SetA {
                    name: "r_mode".into(),
                    value: "4".into()
                },
                ConfigCommand::Set {
                    name: "a".into(),
                    value: "b c".into()
                },
                ConfigCommand::Set {
                    name: "u".into(),
                    value: "unsafe".into()
                },
            ]
        );
    }

    #[test]
    fn tokenize_chaining_comments_and_quotes() {
        let input = r#"
// generated by ET, do not modify
unbindall
bind w "+forward"; bind s "+back" // inline comment
seta cl_wwwDownloadURL "http://cdn.example.com/etmain"
seta cl_punkbuster ""
/* block
   comment */
bind x "say hello; echo world"
/connect 127.0.0.1:27960
"#;
        let lines = tokenize_commands(input);
        assert_eq!(lines.len(), 7);
        assert_eq!(lines[0].tokens, vec!["unbindall"]);
        assert_eq!(lines[1].tokens, vec!["bind", "w", "+forward"]);
        assert_eq!(lines[2].tokens, vec!["bind", "s", "+back"]);
        assert_eq!(
            lines[3].tokens,
            vec!["seta", "cl_wwwDownloadURL", "http://cdn.example.com/etmain"]
        );
        assert_eq!(lines[4].tokens, vec!["seta", "cl_punkbuster", ""]);
        assert_eq!(lines[5].tokens, vec!["bind", "x", "say hello; echo world"]);
        assert_eq!(lines[6].tokens, vec!["/connect", "127.0.0.1:27960"]);
    }

    #[test]
    fn tokenize_handles_unclosed_quote_and_comment_safely() {
        let input = "seta name \"unterminated\nseta cg_fov 105\n/* unclosed block";
        let lines = tokenize_commands(input);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].tokens, vec!["seta", "name", "unterminated"]);
        assert_eq!(lines[1].tokens, vec!["seta", "cg_fov", "105"]);
    }

    #[test]
    fn parse_cfg_all_command_variants() {
        let cfg = r#"
set foo bar
SETA cg_fov "105"
sets sv_hostname "^1ETGold Server"
setu name "^2Soldier"
unbindall
bind MOUSE1 "+attack"
unbind MOUSE2
vstr my_script
exec autoexec.cfg
vid_restart
say hello world
"#;
        let cmds = parse_cfg(cfg);
        assert_eq!(
            cmds,
            vec![
                ConfigCommand::Set {
                    name: "foo".into(),
                    value: "bar".into(),
                },
                ConfigCommand::SetA {
                    name: "cg_fov".into(),
                    value: "105".into(),
                },
                ConfigCommand::SetS {
                    name: "sv_hostname".into(),
                    value: "^1ETGold Server".into(),
                },
                ConfigCommand::SetU {
                    name: "name".into(),
                    value: "^2Soldier".into(),
                },
                ConfigCommand::UnbindAll,
                ConfigCommand::Bind {
                    key: "MOUSE1".into(),
                    command: "+attack".into(),
                },
                ConfigCommand::Unbind {
                    key: "MOUSE2".into(),
                },
                ConfigCommand::Vstr {
                    name: "my_script".into(),
                },
                ConfigCommand::Exec {
                    filename: "autoexec.cfg".into(),
                },
                ConfigCommand::Generic {
                    name: "vid_restart".into(),
                    args: vec![],
                },
                ConfigCommand::Generic {
                    name: "say".into(),
                    args: vec!["hello".into(), "world".into()],
                },
            ]
        );
    }

    #[test]
    fn split_command_text_matches_cbuf_execute() {
        let text = "bind x \"cg_fov 90; echo hi\"; echo a\r\nset u \"http://x;y\"\n\
                    echo b // trailing; not split\n/* a;\nb */echo c;;echo d";
        assert_eq!(
            split_command_text(text),
            vec![
                "bind x \"cg_fov 90; echo hi\"",
                "echo a",
                "set u \"http://x;y\"",
                "echo b // trailing; not split",
                "/* a;\nb */",
                "echo c",
                "echo d",
            ]
        );
        // An unterminated quote ends at the newline, like `Cbuf_Execute`.
        assert_eq!(
            split_command_text("echo \"open\nnext"),
            vec!["echo \"open", "next"]
        );
        assert_eq!(next_command_span("a;b"), (1, 2));
        assert_eq!(next_command_span("abc"), (3, 3));
    }

    #[test]
    fn setl_parses_like_set_with_latch_variant() {
        let cmds = parse_cfg("setl r_picmip \"2\"\nSETL r_mode 4 unsafe\n");
        assert_eq!(
            cmds,
            vec![
                ConfigCommand::SetL {
                    name: "r_picmip".into(),
                    value: "2".into(),
                },
                ConfigCommand::SetL {
                    name: "r_mode".into(),
                    value: "4".into(),
                },
            ]
        );
        let line = CommandLine::new(vec!["setl".into(), "s_device".into(), "hw:1".into()]);
        assert_eq!(
            ConfigCommand::from_command_line(&line),
            Some(ConfigCommand::SetL {
                name: "s_device".into(),
                value: "hw:1".into(),
            })
        );
    }

    #[test]
    fn multi_token_binds_requote_semicolons_and_spaces() {
        let cfg = "bind k echo \"hello; world\"\nbind j say \"two words\" now\n\
                   bind w \"+forward; +sprint\"\nbind x vstr fov_toggle\n";
        let binds: Vec<(String, String)> = parse_cfg(cfg)
            .into_iter()
            .filter_map(|c| match c {
                ConfigCommand::Bind { key, command } => Some((key, command)),
                _ => None,
            })
            .collect();
        assert_eq!(
            binds,
            vec![
                ("k".into(), "echo \"hello; world\"".into()),
                ("j".into(), "say \"two words\" now".into()),
                ("w".into(), "+forward; +sprint".into()),
                ("x".into(), "vstr fov_toggle".into()),
            ]
        );
        // The re-quoted bind survives another parse round-trip as one command.
        let round = parse_cfg(&format!("bind k {}", binds[0].1));
        assert_eq!(
            round,
            vec![ConfigCommand::Bind {
                key: "k".into(),
                command: "echo \"hello; world\"".into(),
            }]
        );
        let borrowed =
            CommandLine::new(vec!["bind".into(), "k".into(), "echo".into(), "a;b".into()]);
        assert_eq!(
            ConfigCommand::from_command_line(&borrowed),
            Some(ConfigCommand::Bind {
                key: "k".into(),
                command: "echo \"a;b\"".into(),
            })
        );
    }

    #[test]
    fn parse_cfg_malformed_short_commands_fallback_to_generic() {
        let cmds = parse_cfg("set\nseta\nbind\nunbind\nvstr\nexec\n");
        assert_eq!(cmds.len(), 6);
        assert!(
            cmds.iter()
                .all(|c| matches!(c, ConfigCommand::Generic { .. }))
        );
    }
}
