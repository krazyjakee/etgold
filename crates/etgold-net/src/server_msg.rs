//! Server-side Protocol 84 / ET:Legacy wire helpers: OOB request parsing & reply builders,
//! `SV_ExecuteClientMessage` (`clc_*` decoder), and `SV_SendMessageToClient` (`svc_*` builder +
//! XOR scrambler).
//!
//! Matches `crates/etgold-net/src/client/packet.rs`, `crates/etgold-net/src/netchan.rs`,
//! `crates/etgold-net/src/oob.rs`, and `crates/etgold-net/src/snapshot.rs` bit-for-bit.

use std::collections::BTreeMap;

use etgold_cvar::InfoString;

use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter, msg_hash_key};
use crate::netchan::{netchan_decode_from_header, netchan_encode_from_header};
use crate::oob::{build_oob_print, is_oob_packet, parse_connect_packet};
use crate::protocol::{
    ClcOp, EntityState, MAX_PACKET_USERCMDS, ProtocolProfile, SvcOp, UserCmd,
    read_delta_usercmd_key,
};
use crate::snapshot::{
    DLTYPE_WWW, DownloadMessage, Gamestate, Snapshot, write_download_block, write_gamestate,
    write_snapshot, write_snapshot_with_slice,
};

/// Default Wolfenstein: Enemy Territory master server heartbeat game identifier.
pub const DEFAULT_MASTER_HEARTBEAT: &str = "EnemyTerritory-1";
/// Master server heartbeat sent on clean server shutdown to delist immediately.
pub const FLATLINE_HEARTBEAT: &str = "flatline";
/// Hard cap on `clc_clientCommand` entries accepted in a single client packet.
pub const MAX_CLIENT_RELIABLE_COMMANDS_PER_PACKET: usize = 64;

/// Decoded client-to-server connectionless OOB request (`SV_ConnectionlessPacket`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerOobRequest {
    /// `getinfo [challenge]` server browser query.
    GetInfo {
        /// Optional client challenge token to echo in `infoResponse`.
        challenge: Option<String>,
    },
    /// `getstatus [challenge]` detailed server status query.
    GetStatus {
        /// Optional client challenge token to echo in `statusResponse`.
        challenge: Option<String>,
    },
    /// `getchallenge [extra...]` connection handshake initiation.
    GetChallenge {
        /// Any trailing arguments after `getchallenge`.
        extra: String,
    },
    /// Huffman-compressed `connect "<userinfo>"` handshake request.
    Connect(InfoString),
    /// `rcon <password> <command...>` remote console command.
    Rcon {
        /// Supplied RCON password.
        password: String,
        /// Command line to execute.
        command: String,
    },
    /// Connectionless `disconnect` notification.
    Disconnect,
    /// Unrecognized OOB command and raw text body after `0xFFFFFFFF`.
    Unknown {
        /// First command token.
        command: String,
        /// Raw decoded body text after `0xFFFFFFFF` (trimmed of trailing NULs).
        body: String,
    },
}

/// Parse an incoming connectionless OOB packet (`0xFFFFFFFF` prefix) received by a server.
pub fn parse_server_oob_packet(packet: &[u8]) -> Result<ServerOobRequest, NetError> {
    if !is_oob_packet(packet) {
        return Err(NetError::InvalidOob(
            "missing 0xFFFFFFFF OOB header".to_owned(),
        ));
    }
    if packet.len() > MAX_MSGLEN {
        return Err(NetError::InvalidOob(format!(
            "OOB packet length {} exceeds MAX_MSGLEN ({MAX_MSGLEN})",
            packet.len()
        )));
    }

    let raw_body = &packet[4..];
    if raw_body
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"connect "))
    {
        return if raw_body.starts_with(b"connect ") {
            parse_connect_packet(packet).map(ServerOobRequest::Connect)
        } else {
            let mut normalized = packet.to_vec();
            normalized[4..12].copy_from_slice(b"connect ");
            parse_connect_packet(&normalized).map(ServerOobRequest::Connect)
        };
    }

    let decoded = etgold_vfs::decode_et_wire_text(raw_body);
    let body = decoded.split('\0').next().unwrap_or_default();
    let first_line = body
        .split('\n')
        .next()
        .unwrap_or_default()
        .trim_end_matches('\r');
    let trimmed_line = first_line.trim_start();
    let (cmd, rest) = match trimmed_line.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim_start()),
        None => (trimmed_line, ""),
    };

    if cmd.eq_ignore_ascii_case("getinfo") {
        Ok(ServerOobRequest::GetInfo {
            challenge: parse_optional_challenge(rest),
        })
    } else if cmd.eq_ignore_ascii_case("getstatus") {
        Ok(ServerOobRequest::GetStatus {
            challenge: parse_optional_challenge(rest),
        })
    } else if cmd.eq_ignore_ascii_case("getchallenge") {
        Ok(ServerOobRequest::GetChallenge {
            extra: rest.trim_end().to_owned(),
        })
    } else if cmd.eq_ignore_ascii_case("rcon") {
        let (password, command) = parse_rcon_args(rest)?;
        Ok(ServerOobRequest::Rcon { password, command })
    } else if cmd.eq_ignore_ascii_case("disconnect") {
        Ok(ServerOobRequest::Disconnect)
    } else {
        Ok(ServerOobRequest::Unknown {
            command: cmd.to_owned(),
            body: body.to_owned(),
        })
    }
}

fn parse_optional_challenge(rest: &str) -> Option<String> {
    rest.split_whitespace()
        .next()
        .map(|tok| tok.trim_matches('"'))
        .filter(|tok| !tok.is_empty())
        .map(ToOwned::to_owned)
}

fn parse_rcon_args(rest: &str) -> Result<(String, String), NetError> {
    if rest.is_empty() {
        return Err(NetError::InvalidOob(
            "rcon packet missing password".to_owned(),
        ));
    }
    if let Some(after_open) = rest.strip_prefix('"') {
        let Some((password, after_close)) = after_open.split_once('"') else {
            return Err(NetError::InvalidOob(
                "rcon packet has unterminated quoted password".to_owned(),
            ));
        };
        let command = after_close.trim_start().trim_end_matches('\0');
        Ok((password.to_owned(), command.to_owned()))
    } else {
        let (password, command) = match rest.split_once(char::is_whitespace) {
            Some((pw, cmd)) => (pw, cmd.trim_start().trim_end_matches('\0')),
            None => (rest, ""),
        };
        Ok((password.to_owned(), command.to_owned()))
    }
}

/// Build a `challengeResponse <challenge> [1]` OOB packet matching `parse_challenge_response`.
#[must_use]
pub fn build_challenge_response(challenge: i32, only_visible_clients: bool) -> Vec<u8> {
    if only_visible_clients {
        build_oob_print(&format!("challengeResponse {challenge} 1"))
    } else {
        build_oob_print(&format!("challengeResponse {challenge}"))
    }
}

/// Build a `connectResponse` OOB packet (`0xFFFFFFFF` + `"connectResponse"`).
#[must_use]
pub fn build_connect_response() -> Vec<u8> {
    build_oob_print("connectResponse")
}

/// Build a legacy-compatible `[err_dialog]` OOB rejection packet
/// (`0xFFFFFFFF` + `"print\n[err_dialog]<message>\n"`).
///
/// Always uses `[err_dialog]` (never `[err_update]` or `[err_prot]`) so ET 2.60b, ET:Legacy,
/// and ETGold clients all surface the server's message verbatim.
#[must_use]
pub fn build_oob_error_dialog(message: &str) -> Vec<u8> {
    build_oob_print(&format!("print\n[err_dialog]{message}\n"))
}

/// Build an OOB `print\n<message>` reply (e.g. RCON output or plain status text).
#[must_use]
pub fn build_oob_print_reply(message: &str) -> Vec<u8> {
    build_oob_print(&format!("print\n{message}"))
}

/// Build a master server heartbeat OOB packet (`0xFFFFFFFF` + `"heartbeat <game_name>\n"`).
#[must_use]
pub fn build_master_heartbeat(game_name: &str) -> Vec<u8> {
    build_oob_print(&format!("heartbeat {game_name}\n"))
}

/// Decoded sequenced client-to-server message (`SV_ExecuteClientMessage`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClientMessage {
    /// Server map instance ID echoed by the client (`sv_serverid`).
    pub server_id: i32,
    /// Last server Netchan sequence acknowledged by the client.
    pub message_acknowledge: i32,
    /// Last reliable server command sequence acknowledged by the client.
    pub reliable_acknowledge: i32,
    /// Reliable client commands `(sequence, command)` decoded for command dispatch.
    pub reliable_commands: Vec<(i32, String)>,
    /// Exact raw sanitized wire bytes `(sequence, raw_bytes)` for each `clc_clientCommand`
    /// (1:1 parallel with [`Self::reliable_commands`]).
    ///
    /// Pass these raw bytes (not UTF-8 decoded `String`s) into [`encode_server_message`] /
    /// [`build_server_message`] so non-ASCII Latin-1/Windows-1252 bytes match the client's
    /// 1-byte command buffer during Netchan XOR scrambling (`SV_Netchan_Encode`).
    pub reliable_command_bytes: Vec<(i32, Vec<u8>)>,
    /// Delta-decoded `usercmd_t` input frames carried in `clc_move` / `clc_moveNoDelta`.
    pub usercmds: Vec<UserCmd>,
    /// `true` for `ClcOp::Move` (delta snapshot allowed), `false` for `ClcOp::MoveNoDelta` or no
    /// movement payload.
    pub delta_move: bool,
    /// `true` ONLY when the client explicitly sent `ClcOp::MoveNoDelta` (false on command-only
    /// packets and on `ClcOp::Move`).
    pub explicit_no_delta: bool,
}

impl ClientMessage {
    /// Reset scalar header fields and clear command/usercmd buffers while retaining their heap
    /// capacities for reuse across packets (#80).
    pub fn clear(&mut self) {
        self.server_id = 0;
        self.message_acknowledge = 0;
        self.reliable_acknowledge = 0;
        self.reliable_commands.clear();
        self.reliable_command_bytes.clear();
        self.usercmds.clear();
        self.delta_move = false;
        self.explicit_no_delta = false;
    }
}

/// Descramble and decode a reassembled client-to-server Netchan payload into `out`, clearing and
/// reusing `out`'s `reliable_commands`, `reliable_command_bytes`, and `usercmds` capacities across
/// packets (`SV_Netchan_Decode` + `SV_ExecuteClientMessage`, #80).
///
/// Matches `CL_WritePacket` (`crates/etgold-net/src/client/packet.rs`) bit-for-bit.
pub fn parse_client_message_into<'a, S, F>(
    payload: &mut [u8],
    challenge: i32,
    checksum_feed: i32,
    profile: ProtocolProfile,
    lookup_server_cmd: F,
    out: &mut ClientMessage,
) -> Result<(), NetError>
where
    S: AsRef<[u8]> + ?Sized + 'a,
    F: Fn(i32) -> &'a S,
{
    out.clear();
    let strip_high_ascii = profile.strip_high_ascii();
    netchan_encode_from_header(payload, challenge, strip_high_ascii, &lookup_server_cmd)?;

    let mut reader = MsgReader::new(payload);
    reader.set_bitstream();
    reader.set_strip_high_ascii(strip_high_ascii);

    out.server_id = reader.read_long()?;
    out.message_acknowledge = reader.read_long()?;
    out.reliable_acknowledge = reader.read_long()?;

    loop {
        if reader.is_eof() {
            return Err(NetError::UnexpectedEof("read past end of client message"));
        }

        let op_byte = reader.read_byte()?;
        let op = ClcOp::from_u8(op_byte).ok_or_else(|| {
            NetError::Protocol(format!("unknown client message opcode {op_byte}"))
        })?;

        match op {
            ClcOp::Eof => break,
            ClcOp::Nop => {}
            ClcOp::ClientCommand => {
                if out.reliable_commands.len() >= MAX_CLIENT_RELIABLE_COMMANDS_PER_PACKET {
                    return Err(NetError::Protocol(format!(
                        "client message exceeds maximum of {MAX_CLIENT_RELIABLE_COMMANDS_PER_PACKET} reliable commands"
                    )));
                }
                let seq = reader.read_long()?;
                let raw = reader.read_string_bytes()?;
                let cmd = etgold_vfs::decode_et_wire_text(&raw).into_owned();
                out.reliable_commands.push((seq, cmd));
                out.reliable_command_bytes.push((seq, raw));
            }
            ClcOp::Move | ClcOp::MoveNoDelta => {
                out.delta_move = matches!(op, ClcOp::Move);
                out.explicit_no_delta = matches!(op, ClcOp::MoveNoDelta);
                let count = usize::from(reader.read_byte()?);
                if count > MAX_PACKET_USERCMDS {
                    return Err(NetError::Protocol(format!(
                        "client message usercmd count {count} exceeds MAX_PACKET_USERCMDS ({MAX_PACKET_USERCMDS})"
                    )));
                }
                let server_cmd = lookup_server_cmd(out.reliable_acknowledge);
                let key = checksum_feed
                    ^ out.message_acknowledge
                    ^ msg_hash_key(server_cmd.as_ref(), 32, strip_high_ascii);
                let mut prev = UserCmd::default();
                out.usercmds.reserve(count);
                for _ in 0..count {
                    let cmd = read_delta_usercmd_key(&mut reader, key, &prev)?;
                    out.usercmds.push(cmd);
                    prev = cmd;
                }
                break;
            }
            ClcOp::Bad => {
                return Err(NetError::Protocol(
                    "unexpected clc_bad opcode in client message".to_owned(),
                ));
            }
        }
    }

    Ok(())
}

/// Descramble and decode a reassembled client-to-server Netchan payload
/// (`SV_Netchan_Decode` + `SV_ExecuteClientMessage`).
///
/// Matches `CL_WritePacket` (`crates/etgold-net/src/client/packet.rs`) bit-for-bit.
pub fn parse_client_message<'a, S, F>(
    payload: &mut [u8],
    challenge: i32,
    checksum_feed: i32,
    profile: ProtocolProfile,
    lookup_server_cmd: F,
) -> Result<ClientMessage, NetError>
where
    S: AsRef<[u8]> + ?Sized + 'a,
    F: Fn(i32) -> &'a S,
{
    let mut out = ClientMessage::default();
    parse_client_message_into(
        payload,
        challenge,
        checksum_feed,
        profile,
        lookup_server_cmd,
        &mut out,
    )?;
    Ok(out)
}

/// Write a reliable `svc_serverCommand` entry (including the leading `SvcOp::ServerCommand` byte).
pub fn write_server_command(
    writer: &mut MsgWriter,
    sequence: i32,
    command: &str,
) -> Result<(), NetError> {
    writer.write_byte(SvcOp::ServerCommand as u8)?;
    writer.write_long(sequence)?;
    writer.write_string(command)?;
    Ok(())
}

/// Write an `svc_download` WWW HTTP redirect (`DLTYPE_WWW = -1`), exact inverse of
/// [`crate::snapshot::parse_download`].
pub fn write_download_www_redirect(
    writer: &mut MsgWriter,
    url: &str,
    size: i32,
    flags: i32,
) -> Result<(), NetError> {
    writer.write_byte(SvcOp::Download as u8)?;
    writer.write_short(DLTYPE_WWW)?;
    writer.write_string(url)?;
    writer.write_long(size)?;
    writer.write_long(flags)?;
    Ok(())
}

/// Write an `svc_download` error response (block `0`, size `-1`, error string), exact inverse of
/// [`crate::snapshot::parse_download`].
pub fn write_download_error(writer: &mut MsgWriter, error_message: &str) -> Result<(), NetError> {
    writer.write_byte(SvcOp::Download as u8)?;
    writer.write_short(0)?;
    writer.write_long(-1)?;
    writer.write_string(error_message)?;
    Ok(())
}

/// XOR-scramble a server-to-client Netchan payload in place (`SV_Netchan_Encode`), exact
/// involution of [`netchan_decode_from_header`].
///
/// Reads `reliable_acknowledge` at byte 0 and XORs bytes `CL_DECODE_START..` using
/// `challenge ^ sequence` and the acknowledged client reliable command.
pub fn encode_server_message<'a, S, F>(
    payload: &mut [u8],
    challenge: i32,
    sequence: i32,
    strip_high_ascii: bool,
    lookup_client_cmd: F,
) -> Result<(), NetError>
where
    S: AsRef<[u8]> + ?Sized + 'a,
    F: FnOnce(i32) -> &'a S,
{
    netchan_decode_from_header(
        payload,
        challenge,
        sequence,
        strip_high_ascii,
        lookup_client_cmd,
    )?;
    Ok(())
}

/// Build and XOR-scramble a complete Protocol 84 server-to-client Netchan payload
/// (`SV_SendMessageToClient`).
///
/// Writes `reliable_acknowledge`, each `(seq, cmd)` via [`write_server_command`], optional
/// [`write_gamestate`], optional [`DownloadMessage`], optional [`write_snapshot`], `SvcOp::Eof`,
/// and scrambles in place with [`encode_server_message`].
#[allow(clippy::too_many_arguments)]
pub fn build_server_message<'a, S, F>(
    reliable_acknowledge: i32,
    server_commands: &[(i32, &str)],
    gamestate: Option<&Gamestate>,
    download: Option<&DownloadMessage>,
    snapshot: Option<(&Snapshot, Option<&Snapshot>, &BTreeMap<u16, EntityState>)>,
    challenge: i32,
    outgoing_sequence: i32,
    profile: ProtocolProfile,
    lookup_client_cmd: F,
) -> Result<Vec<u8>, NetError>
where
    S: AsRef<[u8]> + ?Sized + 'a,
    F: FnOnce(i32) -> &'a S,
{
    let strip_high_ascii = profile.strip_high_ascii();
    let mut writer = MsgWriter::new(MAX_MSGLEN);
    writer.set_bitstream();
    writer.set_strip_high_ascii(strip_high_ascii);

    writer.write_long(reliable_acknowledge)?;

    for &(seq, cmd) in server_commands {
        write_server_command(&mut writer, seq, cmd)?;
    }

    if let Some(gs) = gamestate {
        write_gamestate(&mut writer, gs, profile)?;
    }

    if let Some(dl) = download {
        match dl {
            DownloadMessage::Block(block) => write_download_block(&mut writer, block)?,
            DownloadMessage::WwwRedirect { url, size, flags } => {
                write_download_www_redirect(&mut writer, url, *size, *flags)?;
            }
            DownloadMessage::Error(err_msg) => write_download_error(&mut writer, err_msg)?,
        }
    }

    if let Some((snap, old_snap, baselines)) = snapshot {
        write_snapshot(&mut writer, snap, old_snap, baselines, profile)?;
    }

    writer.write_byte(SvcOp::Eof as u8)?;

    let mut payload = writer.into_bytes();
    encode_server_message(
        &mut payload,
        challenge,
        outgoing_sequence,
        strip_high_ascii,
        lookup_client_cmd,
    )?;
    Ok(payload)
}

/// Build and XOR-scramble a complete Protocol 84 server-to-client Netchan payload
/// (`SV_SendMessageToClient`) into a caller-owned reusable [`MsgWriter`].
///
/// Resets `writer`, accepts any iterator of `(sequence, &str)` server commands (avoiding temporary
/// `Vec`/`String` cloning), and takes flat `&[EntityState]` baselines via
/// [`write_snapshot_with_slice`] (`O(1)` lookup, zero `BTreeMap` cloning). Returns the scrambled
/// slice borrowed from `writer` for zero-copy handoff to [`crate::Netchan::transmit_into`].
#[allow(clippy::too_many_arguments)]
pub fn build_server_message_into<'w, 'c, 'a, I, S, F>(
    writer: &'w mut MsgWriter,
    reliable_acknowledge: i32,
    server_commands: I,
    gamestate: Option<&Gamestate>,
    download: Option<&DownloadMessage>,
    snapshot: Option<(&Snapshot, Option<&Snapshot>, &[EntityState])>,
    challenge: i32,
    outgoing_sequence: i32,
    profile: ProtocolProfile,
    lookup_client_cmd: F,
) -> Result<&'w [u8], NetError>
where
    I: IntoIterator<Item = (i32, &'c str)>,
    S: AsRef<[u8]> + ?Sized + 'a,
    F: FnOnce(i32) -> &'a S,
{
    let strip_high_ascii = profile.strip_high_ascii();
    writer.reset();
    writer.set_bitstream();
    writer.set_strip_high_ascii(strip_high_ascii);

    writer.write_long(reliable_acknowledge)?;

    for (seq, cmd) in server_commands {
        write_server_command(writer, seq, cmd)?;
    }

    if let Some(gs) = gamestate {
        write_gamestate(writer, gs, profile)?;
    }

    if let Some(dl) = download {
        match dl {
            DownloadMessage::Block(block) => write_download_block(writer, block)?,
            DownloadMessage::WwwRedirect { url, size, flags } => {
                write_download_www_redirect(writer, url, *size, *flags)?;
            }
            DownloadMessage::Error(err_msg) => write_download_error(writer, err_msg)?,
        }
    }

    if let Some((snap, old_snap, baselines)) = snapshot {
        write_snapshot_with_slice(writer, snap, old_snap, baselines, profile)?;
    }

    writer.write_byte(SvcOp::Eof as u8)?;

    encode_server_message(
        writer.as_bytes_mut(),
        challenge,
        outgoing_sequence,
        strip_high_ascii,
        lookup_client_cmd,
    )?;
    Ok(writer.as_bytes())
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use glam::Vec3;

    use super::*;
    use crate::msg::angle2short;
    use crate::netchan::{FRAGMENT_SIZE, NetSource, Netchan};
    use crate::oob::{
        OobPacket, ServerPrint, build_connect_packet, build_getchallenge, build_getinfo,
        build_getstatus, build_rcon, parse_challenge_response, parse_connect_response,
        parse_oob_packet,
    };
    use crate::protocol::{PlayerState, buttons, write_delta_usercmd_key};
    use crate::snapshot::{
        DL_FLAG_DISCON, DL_FLAG_URL, DownloadBlock, InlineAreaMask, ServerEvent, ServerMessage,
        SnapshotHistory, parse_server_message,
    };

    #[test]
    fn oob_builders_roundtrip_with_client_parsers() {
        let addr = SocketAddr::from(([127, 0, 0, 1], 27960));

        let ch_plain = build_challenge_response(-123_456_789, false);
        let parsed_plain = parse_challenge_response(&ch_plain).unwrap();
        assert_eq!(parsed_plain.challenge, -123_456_789);
        assert!(!parsed_plain.only_visible_clients);

        let ch_vis = build_challenge_response(987_654_321, true);
        let parsed_vis = parse_challenge_response(&ch_vis).unwrap();
        assert_eq!(parsed_vis.challenge, 987_654_321);
        assert!(parsed_vis.only_visible_clients);

        let conn_resp = build_connect_response();
        assert_eq!(conn_resp, b"\xff\xff\xff\xffconnectResponse");
        parse_connect_response(&conn_resp).unwrap();

        let dialog = build_oob_error_dialog("This server requires ETGold.");
        assert_eq!(
            dialog,
            b"\xff\xff\xff\xffprint\n[err_dialog]This server requires ETGold.\n"
        );
        let OobPacket::Print(print_body) = parse_oob_packet(&dialog, addr, 0).unwrap() else {
            panic!("expected OobPacket::Print");
        };
        let classified = ServerPrint::classify(&print_body);
        assert_eq!(
            classified,
            ServerPrint::Dialog("This server requires ETGold.\n".to_owned())
        );
        assert_eq!(classified.user_message(), "This server requires ETGold.");

        let reply = build_oob_print_reply("map: oasis\n");
        assert_eq!(reply, b"\xff\xff\xff\xffprint\nmap: oasis\n");
        assert_eq!(
            parse_oob_packet(&reply, addr, 0).unwrap(),
            OobPacket::Print("map: oasis\n".to_owned())
        );

        assert_eq!(
            build_master_heartbeat(DEFAULT_MASTER_HEARTBEAT),
            b"\xff\xff\xff\xffheartbeat EnemyTerritory-1\n"
        );
        assert_eq!(
            build_master_heartbeat(FLATLINE_HEARTBEAT),
            b"\xff\xff\xff\xffheartbeat flatline\n"
        );
    }

    #[test]
    fn parse_server_oob_requests_and_malformed_inputs() {
        assert_eq!(
            parse_server_oob_packet(&build_getinfo(Some("abc123"))).unwrap(),
            ServerOobRequest::GetInfo {
                challenge: Some("abc123".to_owned()),
            }
        );
        assert_eq!(
            parse_server_oob_packet(&build_getinfo(None)).unwrap(),
            ServerOobRequest::GetInfo { challenge: None }
        );
        assert_eq!(
            parse_server_oob_packet(b"\xff\xff\xff\xffGeTsTaTuS xyz\n").unwrap(),
            ServerOobRequest::GetStatus {
                challenge: Some("xyz".to_owned()),
            }
        );
        assert_eq!(
            parse_server_oob_packet(&build_getstatus(None)).unwrap(),
            ServerOobRequest::GetStatus { challenge: None }
        );
        assert_eq!(
            parse_server_oob_packet(&build_getchallenge()).unwrap(),
            ServerOobRequest::GetChallenge {
                extra: String::new(),
            }
        );
        assert_eq!(
            parse_server_oob_packet(b"\xff\xff\xff\xffgetchallenge 0 etlegacy\0").unwrap(),
            ServerOobRequest::GetChallenge {
                extra: "0 etlegacy".to_owned(),
            }
        );

        let mut userinfo = InfoString::new();
        userinfo.set("protocol", "84").unwrap();
        userinfo.set("qport", "27961").unwrap();
        userinfo.set("challenge", "424242").unwrap();
        userinfo.set("name", "^3ETGold").unwrap();
        let connect_pkt = build_connect_packet(&userinfo).unwrap();
        assert_eq!(
            parse_server_oob_packet(&connect_pkt).unwrap(),
            ServerOobRequest::Connect(userinfo.clone())
        );

        let mut upper_connect = connect_pkt.clone();
        upper_connect[4..12].copy_from_slice(b"CoNnEcT ");
        assert_eq!(
            parse_server_oob_packet(&upper_connect).unwrap(),
            ServerOobRequest::Connect(userinfo)
        );

        assert_eq!(
            parse_server_oob_packet(&build_rcon("secret", "map oasis")).unwrap(),
            ServerOobRequest::Rcon {
                password: "secret".to_owned(),
                command: "map oasis".to_owned(),
            }
        );
        assert_eq!(
            parse_server_oob_packet(b"\xff\xff\xff\xffrcon \"my secret\" say hi\0").unwrap(),
            ServerOobRequest::Rcon {
                password: "my secret".to_owned(),
                command: "say hi".to_owned(),
            }
        );
        assert_eq!(
            parse_server_oob_packet(b"\xff\xff\xff\xffrcon onlypass\0").unwrap(),
            ServerOobRequest::Rcon {
                password: "onlypass".to_owned(),
                command: String::new(),
            }
        );

        assert_eq!(
            parse_server_oob_packet(b"\xff\xff\xff\xffdisconnect\n").unwrap(),
            ServerOobRequest::Disconnect
        );
        assert_eq!(
            parse_server_oob_packet(b"\xff\xff\xff\xffpingme 123\0").unwrap(),
            ServerOobRequest::Unknown {
                command: "pingme".to_owned(),
                body: "pingme 123".to_owned(),
            }
        );

        // Malformed / truncated / oversized inputs must fail cleanly without panicking.
        assert!(matches!(
            parse_server_oob_packet(&[]),
            Err(NetError::InvalidOob(_))
        ));
        assert!(matches!(
            parse_server_oob_packet(b"\xff\xff\xff"),
            Err(NetError::InvalidOob(_))
        ));
        assert!(matches!(
            parse_server_oob_packet(b"getinfo"),
            Err(NetError::InvalidOob(_))
        ));
        assert!(matches!(
            parse_server_oob_packet(b"\xff\xff\xff\xffrcon"),
            Err(NetError::InvalidOob(_))
        ));
        assert!(matches!(
            parse_server_oob_packet(b"\xff\xff\xff\xffrcon \"unterminated"),
            Err(NetError::InvalidOob(_))
        ));
        assert!(matches!(
            parse_server_oob_packet(b"\xff\xff\xff\xffconnect \x01"),
            Err(NetError::UnexpectedEof(_))
        ));
        let mut oversized = vec![b'a'; MAX_MSGLEN + 1];
        oversized[..4].copy_from_slice(&[0xFF; 4]);
        assert!(matches!(
            parse_server_oob_packet(&oversized),
            Err(NetError::InvalidOob(_))
        ));
    }

    #[allow(clippy::too_many_arguments)]
    fn build_cl_write_packet(
        challenge: i32,
        server_id: i32,
        message_acknowledge: i32,
        reliable_acknowledge: i32,
        checksum_feed: i32,
        server_cmd: &[u8],
        reliable_commands: &[(i32, &str)],
        usercmds: &[UserCmd],
        no_delta: bool,
        profile: ProtocolProfile,
    ) -> Vec<u8> {
        let strip = profile.strip_high_ascii();
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        writer.set_bitstream();
        writer.set_strip_high_ascii(strip);

        writer.write_long(server_id).unwrap();
        writer.write_long(message_acknowledge).unwrap();
        writer.write_long(reliable_acknowledge).unwrap();

        for &(seq, cmd) in reliable_commands {
            writer.write_byte(ClcOp::ClientCommand as u8).unwrap();
            writer.write_long(seq).unwrap();
            writer.write_string(cmd).unwrap();
        }

        if !usercmds.is_empty() {
            writer
                .write_byte(if no_delta {
                    ClcOp::MoveNoDelta as u8
                } else {
                    ClcOp::Move as u8
                })
                .unwrap();
            writer.write_byte(usercmds.len() as u8).unwrap();

            let key = checksum_feed ^ message_acknowledge ^ msg_hash_key(server_cmd, 32, strip);
            let mut prev = UserCmd::default();
            for cmd in usercmds {
                write_delta_usercmd_key(&mut writer, key, &prev, cmd).unwrap();
                prev = *cmd;
            }
        }

        writer.write_byte(ClcOp::Eof as u8).unwrap();
        netchan_encode_from_header(writer.as_bytes_mut(), challenge, strip, |_| server_cmd)
            .unwrap();
        writer.into_bytes()
    }

    #[test]
    fn parse_client_message_roundtrips_for_both_profiles() {
        let challenge = -0x1234_5678;
        let server_id = 17;
        let message_ack = 42;
        let reliable_ack = 5;
        let checksum_feed = -55_123_456;
        // Include both '%' and high-ASCII bytes to exercise EtLegacy vs Et260b sanitization.
        let server_cmd = b"cs 0 \"\\hostname\\Caf\xe9 100%\"";

        let cmds = vec![
            UserCmd {
                server_time: 1000,
                buttons: buttons::BUTTON_SPRINT,
                wbuttons: 0,
                weapon: 3,
                flags: 0,
                angles: [
                    i32::from(angle2short(-5.0) as u16),
                    i32::from(angle2short(90.0) as u16),
                    0,
                ],
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                double_tap: 1,
                ident_client: 2,
            },
            UserCmd {
                server_time: 1016,
                buttons: buttons::BUTTON_ATTACK | buttons::BUTTON_SPRINT,
                wbuttons: buttons::WBUTTON_LEANRIGHT,
                weapon: 8,
                flags: 1,
                angles: [
                    i32::from(angle2short(12.5) as u16),
                    i32::from(angle2short(180.0) as u16),
                    0,
                ],
                forward_move: 127,
                right_move: -64,
                up_move: 127,
                double_tap: 4,
                ident_client: 5,
            },
        ];

        for profile in [ProtocolProfile::EtLegacy, ProtocolProfile::Et260b] {
            for no_delta in [false, true] {
                let mut payload = build_cl_write_packet(
                    challenge,
                    server_id,
                    message_ack,
                    reliable_ack,
                    checksum_feed,
                    server_cmd,
                    &[(1, "cp 17 @ -55123456"), (2, "team b 1 8")],
                    &cmds,
                    no_delta,
                    profile,
                );
                let parsed =
                    parse_client_message(&mut payload, challenge, checksum_feed, profile, |ack| {
                        assert_eq!(ack, reliable_ack);
                        server_cmd.as_slice()
                    })
                    .unwrap();

                assert_eq!(parsed.server_id, server_id);
                assert_eq!(parsed.message_acknowledge, message_ack);
                assert_eq!(parsed.reliable_acknowledge, reliable_ack);
                assert_eq!(
                    parsed.reliable_commands,
                    vec![
                        (1, "cp 17 @ -55123456".to_owned()),
                        (2, "team b 1 8".to_owned()),
                    ]
                );
                assert_eq!(parsed.usercmds, cmds);
                assert_eq!(parsed.delta_move, !no_delta);
                assert_eq!(parsed.explicit_no_delta, no_delta);
            }
        }

        // Reliable-only packet (no clc_move) yields delta_move == false, explicit_no_delta == false,
        // and empty usercmds.
        let mut no_move_payload = build_cl_write_packet(
            challenge,
            server_id,
            message_ack,
            reliable_ack,
            checksum_feed,
            server_cmd,
            &[(9, "disconnect")],
            &[],
            false,
            ProtocolProfile::EtLegacy,
        );
        let parsed = parse_client_message(
            &mut no_move_payload,
            challenge,
            checksum_feed,
            ProtocolProfile::EtLegacy,
            |_| server_cmd.as_slice(),
        )
        .unwrap();
        assert!(!parsed.delta_move);
        assert!(!parsed.explicit_no_delta);
        assert!(parsed.usercmds.is_empty());
        assert_eq!(parsed.reliable_commands, vec![(9, "disconnect".to_owned())]);
    }

    #[test]
    fn parse_client_message_rejects_hostile_and_truncated_packets() {
        let challenge = 777;
        let checksum_feed = 999;
        let profile = ProtocolProfile::EtLegacy;
        let server_cmd = b"cs 0 \"\"";
        let lookup = |_: i32| server_cmd.as_slice();

        // Excessive usercmd count (> MAX_PACKET_USERCMDS).
        let mut w = MsgWriter::new(256);
        w.write_long(1).unwrap();
        w.write_long(2).unwrap();
        w.write_long(3).unwrap();
        w.write_byte(ClcOp::Move as u8).unwrap();
        w.write_byte((MAX_PACKET_USERCMDS + 1) as u8).unwrap();
        w.write_byte(ClcOp::Eof as u8).unwrap();
        netchan_encode_from_header(w.as_bytes_mut(), challenge, false, lookup).unwrap();
        let mut buf = w.into_bytes();
        assert!(matches!(
            parse_client_message(&mut buf, challenge, checksum_feed, profile, lookup),
            Err(NetError::Protocol(_))
        ));

        // Excessive reliable commands (> MAX_CLIENT_RELIABLE_COMMANDS_PER_PACKET).
        let mut w = MsgWriter::new(MAX_MSGLEN);
        w.write_long(1).unwrap();
        w.write_long(2).unwrap();
        w.write_long(3).unwrap();
        for i in 0..=MAX_CLIENT_RELIABLE_COMMANDS_PER_PACKET {
            w.write_byte(ClcOp::ClientCommand as u8).unwrap();
            w.write_long(i as i32).unwrap();
            w.write_string("nop").unwrap();
        }
        w.write_byte(ClcOp::Eof as u8).unwrap();
        netchan_encode_from_header(w.as_bytes_mut(), challenge, false, lookup).unwrap();
        let mut buf = w.into_bytes();
        assert!(matches!(
            parse_client_message(&mut buf, challenge, checksum_feed, profile, lookup),
            Err(NetError::Protocol(_))
        ));

        // clc_bad opcode rejected.
        let mut w = MsgWriter::new(64);
        w.write_long(1).unwrap();
        w.write_long(2).unwrap();
        w.write_long(3).unwrap();
        w.write_byte(ClcOp::Bad as u8).unwrap();
        netchan_encode_from_header(w.as_bytes_mut(), challenge, false, lookup).unwrap();
        let mut buf = w.into_bytes();
        assert!(matches!(
            parse_client_message(&mut buf, challenge, checksum_feed, profile, lookup),
            Err(NetError::Protocol(_))
        ));

        // Truncated buffers rejected with UnexpectedEof.
        let mut empty = Vec::new();
        assert!(matches!(
            parse_client_message(&mut empty, challenge, checksum_feed, profile, lookup),
            Err(NetError::UnexpectedEof(_))
        ));
        let mut truncated = vec![0u8; 2];
        assert!(matches!(
            parse_client_message(&mut truncated, challenge, checksum_feed, profile, lookup),
            Err(NetError::UnexpectedEof(_))
        ));
    }

    struct LoopbackPeer<'a> {
        server_chan: Netchan,
        client_chan: Netchan,
        challenge: i32,
        profile: ProtocolProfile,
        client_cmd: &'a [u8],
        server_cmd_seq: i32,
        history: SnapshotHistory,
    }

    impl<'a> LoopbackPeer<'a> {
        fn new(challenge: i32, profile: ProtocolProfile, client_cmd: &'a [u8]) -> Self {
            Self {
                server_chan: Netchan::new(NetSource::Server, 0),
                client_chan: Netchan::new_client(27961),
                challenge,
                profile,
                client_cmd,
                server_cmd_seq: 0,
                history: SnapshotHistory::new(),
            }
        }

        fn deliver(&mut self, payload: &[u8]) -> ServerMessage {
            let datagrams = self.server_chan.transmit_all(payload).unwrap();
            let mut reassembled = None;
            for dgram in &datagrams {
                if let Some(pkt) = self.client_chan.process(dgram).unwrap() {
                    reassembled = Some(pkt);
                }
            }
            let mut pkt = reassembled.expect("netchan must deliver complete message");
            let client_cmd = self.client_cmd;
            netchan_decode_from_header(
                &mut pkt.payload,
                self.challenge,
                pkt.sequence,
                self.profile.strip_high_ascii(),
                |_| client_cmd,
            )
            .unwrap();
            let mut reader = MsgReader::new(&pkt.payload);
            parse_server_message(
                &mut reader,
                pkt.sequence,
                &mut self.server_cmd_seq,
                &mut self.history,
                self.profile,
            )
            .unwrap()
        }
    }

    #[test]
    fn build_server_message_roundtrips_through_netchan_and_client_parser() {
        let challenge = 0x1357_9BDF;
        let client_cmd = b"cp 7 @ 12345 caf\xe9 100%";

        for profile in [ProtocolProfile::EtLegacy, ProtocolProfile::Et260b] {
            let mut peer = LoopbackPeer::new(challenge, profile, client_cmd);

            // 1. Large gamestate (fragmented across multiple Netchan datagrams).
            let mut configstrings = BTreeMap::new();
            configstrings.insert(0, r"\mapname\oasis\sv_hostname\ETGold Classic".to_owned());
            configstrings.insert(1, r"\sv_serverid\7\sv_fps\20\sv_pure\0".to_owned());
            for i in 10..80u16 {
                configstrings.insert(i, format!("models/mapobjects/prop_{i:03}/mesh_{i:03}.md3"));
            }
            let mut baselines = BTreeMap::new();
            baselines.insert(
                5,
                EntityState {
                    number: 5,
                    e_type: 1,
                    origin: Vec3::new(128.0, -64.5, 32.0),
                    modelindex: 12,
                    ..EntityState::default()
                },
            );
            let gs = Gamestate {
                server_command_sequence: 0,
                configstrings,
                baselines: baselines.clone(),
                client_num: 3,
                checksum_feed: 12345,
            };

            let seq1 = peer.server_chan.outgoing_sequence;
            let gs_payload = build_server_message(
                1,
                &[],
                Some(&gs),
                None,
                None,
                challenge,
                seq1,
                profile,
                |ack| {
                    assert_eq!(ack, 1);
                    client_cmd.as_slice()
                },
            )
            .unwrap();
            assert!(
                gs_payload.len() > FRAGMENT_SIZE,
                "gamestate test payload should exercise Netchan fragmentation"
            );
            let msg1 = peer.deliver(&gs_payload);
            assert_eq!(msg1.reliable_acknowledge, 1);
            assert_eq!(msg1.events, vec![ServerEvent::Gamestate(gs)]);

            // 2. Server command + uncompressed snapshot.
            let seq2 = peer.server_chan.outgoing_sequence;
            let snap1 = Snapshot {
                server_time: 2000,
                message_num: seq2,
                delta_num: -1,
                snap_flags: 0,
                area_mask: InlineAreaMask::from_slice(&[0xFF, 0x0F]),
                player_state: PlayerState {
                    command_time: 1950,
                    origin: Vec3::new(100.0, -200.5, 48.0),
                    velocity: Vec3::new(50.0, 0.0, 0.0),
                    viewangles: Vec3::new(0.0, 90.0, 0.0),
                    client_num: 3,
                    weapon: 8,
                    ..PlayerState::default()
                },
                entities: vec![
                    EntityState {
                        number: 5,
                        e_type: 1,
                        origin: Vec3::new(128.0, -64.5, 32.0),
                        modelindex: 12,
                        ..EntityState::default()
                    },
                    EntityState {
                        number: 9,
                        e_type: 4,
                        origin: Vec3::new(300.0, 400.0, 16.0),
                        modelindex: 22,
                        ..EntityState::default()
                    },
                ],
                server_command_num: 1,
                valid: true,
            };
            let snap1_payload = build_server_message(
                2,
                &[(1, "print \"Welcome to ETGold\"\n")],
                None,
                None,
                Some((&snap1, None, &baselines)),
                challenge,
                seq2,
                profile,
                |_| client_cmd.as_slice(),
            )
            .unwrap();
            let msg2 = peer.deliver(&snap1_payload);
            assert_eq!(msg2.reliable_acknowledge, 2);
            assert_eq!(
                msg2.events,
                vec![
                    ServerEvent::ServerCommand {
                        sequence: 1,
                        command: "print \"Welcome to ETGold\"\n".to_owned(),
                        raw: b"print \"Welcome to ETGold\"\n".to_vec(),
                    },
                    ServerEvent::Snapshot(snap1.clone()),
                ]
            );

            // 3. Delta-compressed snapshot (entity 5 moved, entity 9 removed).
            let seq3 = peer.server_chan.outgoing_sequence;
            let snap2 = Snapshot {
                server_time: 2050,
                message_num: seq3,
                delta_num: seq2,
                snap_flags: 0,
                area_mask: InlineAreaMask::from_slice(&[0xFF, 0x0F]),
                player_state: PlayerState {
                    command_time: 2000,
                    origin: Vec3::new(110.0, -200.5, 48.0),
                    velocity: Vec3::new(50.0, 0.0, 0.0),
                    viewangles: Vec3::new(0.0, 95.0, 0.0),
                    client_num: 3,
                    weapon: 8,
                    ..PlayerState::default()
                },
                entities: vec![EntityState {
                    number: 5,
                    e_type: 1,
                    origin: Vec3::new(140.0, -64.5, 32.0),
                    modelindex: 12,
                    ..EntityState::default()
                }],
                server_command_num: 1,
                valid: true,
            };
            let snap2_payload = build_server_message(
                2,
                &[],
                None,
                None,
                Some((&snap2, Some(&snap1), &baselines)),
                challenge,
                seq3,
                profile,
                |_| client_cmd.as_slice(),
            )
            .unwrap();
            let msg3 = peer.deliver(&snap2_payload);
            assert_eq!(msg3.events, vec![ServerEvent::Snapshot(snap2)]);

            // 4. Download block, WWW redirect, and download error.
            let downloads = [
                DownloadMessage::Block(DownloadBlock {
                    block: 0,
                    total_size: Some(4096),
                    data: vec![0xDE, 0xAD, 0xBE, 0xEF],
                }),
                DownloadMessage::WwwRedirect {
                    url: "etmain/custom_map.pk3".to_owned(),
                    size: 1_048_576,
                    flags: DL_FLAG_DISCON | DL_FLAG_URL,
                },
                DownloadMessage::Error("Downloads are disabled on this server.".to_owned()),
            ];

            for dl in downloads {
                let seq = peer.server_chan.outgoing_sequence;
                let dl_payload = build_server_message(
                    3,
                    &[],
                    None,
                    Some(&dl),
                    None,
                    challenge,
                    seq,
                    profile,
                    |_| client_cmd.as_slice(),
                )
                .unwrap();
                let msg = peer.deliver(&dl_payload);
                assert_eq!(msg.reliable_acknowledge, 3);
                assert_eq!(msg.events, vec![ServerEvent::Download(dl)]);
            }
        }
    }

    #[test]
    fn parse_client_message_preserves_raw_non_ascii_command_bytes_for_netchan_xor() {
        let challenge = 0x2468_ACE0;
        let checksum_feed = 12345;
        let server_cmd = b"cs 0 \"\"";
        // Raw Windows-1252/Latin-1 bytes as sent by legacy ET / ET:Legacy clients (`Jörg 100%`).
        let wire_cmd: &[u8] = b"userinfo \"\\name\\J\xf6rg 100%\"";
        let expected_etlegacy_raw: &[u8] = b"userinfo \"\\name\\J\xf6rg 100.\"";
        let expected_et260b_raw: &[u8] = b"userinfo \"\\name\\J.rg 100.\"";

        for (profile, expected_raw, expected_text) in [
            (
                ProtocolProfile::EtLegacy,
                expected_etlegacy_raw,
                "userinfo \"\\name\\Jörg 100.\"",
            ),
            (
                ProtocolProfile::Et260b,
                expected_et260b_raw,
                "userinfo \"\\name\\J.rg 100.\"",
            ),
        ] {
            let strip = profile.strip_high_ascii();
            let mut w = MsgWriter::new(MAX_MSGLEN);
            w.set_bitstream();
            w.set_strip_high_ascii(strip);
            w.write_long(7).unwrap();
            w.write_long(1).unwrap();
            w.write_long(0).unwrap();
            w.write_byte(ClcOp::ClientCommand as u8).unwrap();
            w.write_long(1).unwrap();
            for &b in wire_cmd {
                let sanitized = if (strip && (b & 0x80) != 0) || b == b'%' {
                    b'.'
                } else {
                    b
                };
                w.write_byte(sanitized).unwrap();
            }
            w.write_byte(0).unwrap();
            w.write_byte(ClcOp::Eof as u8).unwrap();
            netchan_encode_from_header(w.as_bytes_mut(), challenge, strip, |_| server_cmd).unwrap();

            let mut payload = w.into_bytes();
            let parsed =
                parse_client_message(&mut payload, challenge, checksum_feed, profile, |_| {
                    server_cmd.as_slice()
                })
                .unwrap();

            assert_eq!(
                parsed.reliable_commands,
                vec![(1, expected_text.to_owned())]
            );
            assert_eq!(
                parsed.reliable_command_bytes,
                vec![(1, expected_raw.to_vec())]
            );

            // Round-trip a server reply scrambled with `reliable_command_bytes` against a client
            // that decodes using its original 1-byte raw buffer.
            let mut peer = LoopbackPeer::new(challenge, profile, expected_raw);
            let seq = peer.server_chan.outgoing_sequence;
            let raw_bytes = &parsed.reliable_command_bytes[0].1;
            let reply = build_server_message(
                1,
                &[(1, "print \"ok\"\n")],
                None,
                None,
                None,
                challenge,
                seq,
                profile,
                |_| raw_bytes.as_slice(),
            )
            .unwrap();
            let msg = peer.deliver(&reply);
            assert_eq!(msg.reliable_acknowledge, 1);
            assert_eq!(
                msg.events,
                vec![ServerEvent::ServerCommand {
                    sequence: 1,
                    command: "print \"ok\"\n".to_owned(),
                    raw: b"print \"ok\"\n".to_vec(),
                }]
            );
        }
    }

    #[test]
    fn build_server_message_into_reuses_writer_and_matches_allocating_builder() {
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        let challenge = 0x2468_1357;

        let mut baselines_map = BTreeMap::new();
        let b10 = EntityState {
            number: 10,
            e_type: 1,
            origin: Vec3::new(10.0, 20.0, 30.0),
            ..EntityState::default()
        };
        let b4096 = EntityState {
            number: 4096,
            e_type: 2,
            origin: Vec3::new(-100.0, 50.0, 12.0),
            ..EntityState::default()
        };
        baselines_map.insert(10, b10);
        baselines_map.insert(4096, b4096);

        let mut flat = vec![EntityState::default(); crate::protocol::NATIVE_MAX_GENTITIES];
        flat[10] = b10;
        flat[4096] = b4096;

        let cmds = [(1, "print \"first\"\n"), (2, "cs 0 \"\\mapname\\oasis\"")];

        for (seq, profile) in [
            (1, ProtocolProfile::EtLegacy),
            (2, ProtocolProfile::EtGoldNative),
            (3, ProtocolProfile::Et260b),
        ] {
            let entities = if profile.is_native() {
                vec![b10, b4096]
            } else {
                vec![b10]
            };
            let snap = Snapshot {
                server_time: 1000 + seq * 50,
                message_num: seq,
                delta_num: -1,
                snap_flags: 0,
                area_mask: InlineAreaMask::from_slice(&[0xFF, 0x0F]),
                player_state: PlayerState {
                    client_num: 2,
                    ..PlayerState::default()
                },
                entities,
                server_command_num: 2,
                valid: true,
            };

            let expected = build_server_message(
                seq,
                &cmds,
                None,
                None,
                Some((&snap, None, &baselines_map)),
                challenge,
                seq,
                profile,
                |_| "team b 1 8",
            )
            .unwrap();

            let actual = build_server_message_into(
                &mut writer,
                seq,
                cmds.iter().copied(),
                None,
                None,
                Some((&snap, None, flat.as_slice())),
                challenge,
                seq,
                profile,
                |_| "team b 1 8",
            )
            .unwrap();

            assert_eq!(actual, expected.as_slice(), "profile {profile:?}");
        }
    }

    #[test]
    fn parse_client_message_into_reuses_buffers_and_matches_parse_client_message() {
        let challenge = 0x1357_9BDF;
        let server_id = 23;
        let checksum_feed = -98_765_432;
        let server_cmd = b"cs 0 \"\\mapname\\iron_valley\"";
        let usercmds = [
            UserCmd {
                server_time: 2000,
                buttons: buttons::BUTTON_SPRINT,
                forward_move: 127,
                weapon: 3,
                ..UserCmd::default()
            },
            UserCmd {
                server_time: 2016,
                buttons: buttons::BUTTON_ATTACK,
                right_move: -64,
                weapon: 8,
                ..UserCmd::default()
            },
        ];

        let mut scratch = ClientMessage::default();
        scratch.reliable_commands.reserve(4);
        scratch.reliable_command_bytes.reserve(4);
        scratch.usercmds.reserve(4);
        let cmd_ptr = scratch.reliable_commands.as_ptr();
        let raw_ptr = scratch.reliable_command_bytes.as_ptr();
        let uc_ptr = scratch.usercmds.as_ptr();

        for (i, (profile, no_delta)) in [
            (ProtocolProfile::EtLegacy, false),
            (ProtocolProfile::EtLegacy, true),
            (ProtocolProfile::Et260b, false),
            (ProtocolProfile::EtGoldNative, false),
        ]
        .into_iter()
        .enumerate()
        {
            let msg_ack = 50 + i as i32;
            let rel_ack = 10 + i as i32;
            let cmds = if i % 2 == 0 {
                &[(1, "team b 1 8"), (2, "say hello")][..]
            } else {
                &[][..]
            };
            let mut wire_ref = build_cl_write_packet(
                challenge,
                server_id,
                msg_ack,
                rel_ack,
                checksum_feed,
                server_cmd,
                cmds,
                &usercmds,
                no_delta,
                profile,
            );
            let mut wire_into = wire_ref.clone();

            let expected =
                parse_client_message(&mut wire_ref, challenge, checksum_feed, profile, |_| {
                    server_cmd.as_slice()
                })
                .unwrap();
            parse_client_message_into(
                &mut wire_into,
                challenge,
                checksum_feed,
                profile,
                |_| server_cmd.as_slice(),
                &mut scratch,
            )
            .unwrap();

            assert_eq!(
                scratch, expected,
                "profile {profile:?}, no_delta={no_delta}"
            );
            assert_eq!(scratch.reliable_commands.as_ptr(), cmd_ptr);
            assert_eq!(scratch.reliable_command_bytes.as_ptr(), raw_ptr);
            assert_eq!(scratch.usercmds.as_ptr(), uc_ptr);
        }
    }
}
