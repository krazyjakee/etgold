//! Engine-level reliable server command handling (`CL_GetServerCommand` in ET:Legacy
//! `src/client/cl_cgame.c`, `etlegacy/etlegacy@9a1318e`).
//!
//! Before a reliable `svc_serverCommand` reaches the cgame, the engine:
//! - drops the connection when a command was irretrievably cycled out of the
//!   `MAX_RELIABLE_COMMANDS` ring,
//! - handles `disconnect`, ignores `//` comment commands (e.g. `//auth-srv`), `popup` and
//!   `clientLevelShot`,
//! - reassembles `bcs0` / `bcs1` / `bcs2` big configstrings into one synthetic `cs` command,
//! - applies `cs` configstring updates and flags `map_restart` so outgoing usercmds are cleared.
//!
//! All argument parsing uses the shared `Cmd_TokenizeString`-compatible tokenizer
//! ([`etgold_cvar::CmdArgs`]).

use etgold_cvar::CmdArgs;

use crate::msg::BIG_INFO_STRING;
use crate::protocol::{MAX_CONFIGSTRINGS, MAX_RELIABLE_COMMANDS};

/// Engine decision for a single reliable server command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerCommandAction {
    /// Consumed by the engine; not forwarded to the cgame (`bcs0`, `bcs1`, `//` comments,
    /// `popup`, `clientLevelShot`, already-executed duplicates).
    Ignore,
    /// Configstring update (`cs` or a completed `bcs0`/`bcs1`/`bcs2` sequence).
    Configstring {
        /// Configstring index (`0..MAX_CONFIGSTRINGS`).
        index: u16,
        /// New value (`Cmd_ArgsFrom(2)`).
        value: String,
        /// Command text to forward to the cgame (synthetic `cs` for `bcs2`).
        command: String,
    },
    /// `map_restart`: clear outgoing usercmds, then forward to the cgame.
    MapRestart {
        /// Command text to forward to the cgame.
        command: String,
    },
    /// Any other command, forwarded unchanged to the cgame.
    Forward {
        /// Command text to forward to the cgame.
        command: String,
    },
    /// Server-requested disconnect (`ERR_SERVERDISCONNECT`) with an optional reason.
    Disconnect(Option<String>),
    /// Fatal protocol error that drops the connection (`ERR_DROP`).
    Drop(String),
}

impl ServerCommandAction {
    /// Command text the cgame should execute, if any.
    #[must_use]
    pub fn cgame_command(&self) -> Option<&str> {
        match self {
            Self::Configstring { command, .. }
            | Self::MapRestart { command }
            | Self::Forward { command } => Some(command),
            Self::Ignore | Self::Disconnect(_) | Self::Drop(_) => None,
        }
    }
}

/// Error text for a reliable command lost from the ring buffer (matches the C client).
pub const ERR_RELIABLE_CYCLED_OUT: &str = "CL_GetServerCommand: a reliable command was cycled out";
/// Error text for an oversized `bcs` reassembly (matches the C client).
pub const ERR_BCS_OVERFLOW: &str = "bcs exceeded BIG_INFO_STRING";
/// Error text for an out-of-range `cs` index (matches the C client).
pub const ERR_CS_RANGE: &str = "configstring > MAX_CONFIGSTRINGS";

/// Stateful engine-side server command processor (`bigConfigString` buffer and
/// `clc.lastExecutedServerCommand`).
#[derive(Debug, Clone, Default)]
pub struct ServerCommandFilter {
    big_config_string: String,
    /// A `bcs0` started a reassembly that `bcs1` / `bcs2` may extend.
    in_bcs: bool,
    last_executed: i32,
}

impl ServerCommandFilter {
    /// Create an empty filter whose last executed command sequence is `0`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset the reassembly buffer and set the last executed command sequence (e.g. to
    /// `Gamestate::server_command_sequence` on `svc_gamestate`, or `0` on disconnect).
    pub fn reset(&mut self, last_executed: i32) {
        self.big_config_string.clear();
        self.in_bcs = false;
        self.last_executed = last_executed;
    }

    /// Sequence number of the last executed server command.
    #[must_use]
    pub fn last_executed(&self) -> i32 {
        self.last_executed
    }

    /// A `bcs0` started a big configstring that no `bcs2` has completed yet.
    #[must_use]
    pub fn in_big_configstring(&self) -> bool {
        self.in_bcs
    }

    /// Execute reliable server command `sequence`. Commands must be fed in increasing
    /// sequence order; a jump of more than `MAX_RELIABLE_COMMANDS` means intermediate commands
    /// were overwritten in the ring buffer and the connection is dropped, as in the C client.
    pub fn process(&mut self, sequence: i32, command: &str) -> ServerCommandAction {
        if sequence <= self.last_executed {
            return ServerCommandAction::Ignore;
        }
        // C: `serverCommandNumber <= clc.serverCommandSequence - MAX_RELIABLE_COMMANDS` for the
        // next command the cgame needs (`last_executed + 1`).
        if self.last_executed < sequence.saturating_sub(MAX_RELIABLE_COMMANDS as i32) {
            self.last_executed = sequence;
            return ServerCommandAction::Drop(ERR_RELIABLE_CYCLED_OUT.to_owned());
        }
        self.last_executed = sequence;
        self.execute(command)
    }

    /// Apply engine-side handling to `command` without sequence bookkeeping.
    pub fn execute(&mut self, command: &str) -> ServerCommandAction {
        use std::borrow::Cow;
        use std::fmt::Write as _;

        let mut s = Cow::Borrowed(command);
        loop {
            let comment = s.starts_with("//");
            let args = CmdArgs::tokenize(if comment { &s[2..] } else { s.as_ref() });
            let cmd = args.argv(0);

            if comment {
                // `//auth-srv` etc. are engine-only and never reach the cgame; a commented-out
                // `//disconnect` must not drop the connection.
                return ServerCommandAction::Ignore;
            }
            if cmd == "disconnect" {
                // Keep unquoted multi-word reasons intact.
                let reason = (args.argc() >= 2)
                    .then(|| args.args_from(1))
                    .filter(|r| !r.is_empty());
                return ServerCommandAction::Disconnect(reason);
            }

            match cmd {
                "bcs0" => {
                    self.big_config_string.clear();
                    let _ = write!(
                        self.big_config_string,
                        "cs {} \"{}",
                        args.argv(1),
                        args.argv(2)
                    );
                    truncate_bytes(&mut self.big_config_string, BIG_INFO_STRING - 1);
                    self.in_bcs = true;
                    return ServerCommandAction::Ignore;
                }
                // Without a preceding `bcs0` the buffer holds no `cs <index> "` prefix, so a
                // stray `bcs1` / `bcs2` would rescan arbitrary text as a top-level command.
                "bcs1" | "bcs2" if !self.in_bcs => return ServerCommandAction::Ignore,
                "bcs1" => {
                    let part = args.argv(2);
                    if self.big_config_string.len() + part.len() >= BIG_INFO_STRING {
                        return ServerCommandAction::Drop(ERR_BCS_OVERFLOW.to_owned());
                    }
                    self.big_config_string.push_str(part);
                    return ServerCommandAction::Ignore;
                }
                "bcs2" => {
                    let part = args.argv(2);
                    if self.big_config_string.len() + part.len() + 1 >= BIG_INFO_STRING {
                        return ServerCommandAction::Drop(ERR_BCS_OVERFLOW.to_owned());
                    }
                    self.big_config_string.push_str(part);
                    self.big_config_string.push('"');
                    self.in_bcs = false;
                    s = Cow::Owned(std::mem::take(&mut self.big_config_string));
                    // Rescan the synthetic `cs <index> "<joined>"` command.
                    continue;
                }
                "cs" => {
                    let index = atoi(args.argv(1));
                    if !(0..MAX_CONFIGSTRINGS as i64).contains(&index) {
                        return ServerCommandAction::Drop(ERR_CS_RANGE.to_owned());
                    }
                    return ServerCommandAction::Configstring {
                        index: index as u16,
                        value: args.args_from(2),
                        command: s.into_owned(),
                    };
                }
                "map_restart" => {
                    return ServerCommandAction::MapRestart {
                        command: s.into_owned(),
                    };
                }
                // `popup` bypasses the cgame; `clientLevelShot` only applies to a local server.
                "popup" | "clientLevelShot" => return ServerCommandAction::Ignore,
                _ => {
                    return ServerCommandAction::Forward {
                        command: s.into_owned(),
                    };
                }
            }
        }
    }
}

/// C `atoi`: optional leading whitespace and sign, then decimal digits; `0` if none.
fn atoi(s: &str) -> i64 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut v: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        v = v.saturating_mul(10).saturating_add(i64::from(b - b'0'));
    }
    if neg { -v } else { v }
}

/// Truncate `s` to at most `max` bytes on a UTF-8 character boundary.
fn truncate_bytes(s: &mut String, max: usize) {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atoi_matches_c() {
        assert_eq!(atoi("12abc"), 12);
        assert_eq!(atoi("  -7"), -7);
        assert_eq!(atoi("x"), 0);
        assert_eq!(atoi(""), 0);
    }

    #[test]
    fn comment_disconnect_is_ignored() {
        let mut f = ServerCommandFilter::new();
        assert_eq!(f.execute("//disconnect"), ServerCommandAction::Ignore);
        assert_eq!(f.execute("//disconnect bye"), ServerCommandAction::Ignore);
        assert_eq!(
            f.execute("disconnect"),
            ServerCommandAction::Disconnect(None)
        );
    }

    #[test]
    fn disconnect_keeps_full_unquoted_reason() {
        let mut f = ServerCommandFilter::new();
        assert_eq!(
            f.execute("disconnect Server is shutting down"),
            ServerCommandAction::Disconnect(Some("Server is shutting down".to_owned()))
        );
        assert_eq!(
            f.execute("disconnect \"Kicked by admin\""),
            ServerCommandAction::Disconnect(Some("Kicked by admin".to_owned()))
        );
    }

    #[test]
    fn orphan_bcs_parts_are_ignored() {
        let mut f = ServerCommandFilter::new();
        // Would previously rescan `print "pwned"` as a top-level command.
        assert_eq!(
            f.execute("bcs2 0 \"print pwned\""),
            ServerCommandAction::Ignore
        );
        assert_eq!(f.execute("bcs1 0 \"abc\""), ServerCommandAction::Ignore);

        // A proper sequence still works, and a trailing orphan after it is ignored again.
        assert_eq!(f.execute("bcs0 3 \"ab\""), ServerCommandAction::Ignore);
        assert_eq!(f.execute("bcs1 3 \"cd\""), ServerCommandAction::Ignore);
        assert!(matches!(
            f.execute("bcs2 3 \"ef\""),
            ServerCommandAction::Configstring { index: 3, ref value, .. } if value == "abcdef"
        ));
        assert_eq!(f.execute("bcs2 3 \"gh\""), ServerCommandAction::Ignore);
    }
}
