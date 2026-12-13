//! Chunked base64url `bdbg` reliable server-command framing and reassembly (zero external deps).

use super::{
    BOT_DEBUG_SERVER_CMD, BotDebugSnapshot, BotDebugWireError, MAX_BOT_DEBUG_CHUNK_CHARS,
    MAX_BOT_DEBUG_CHUNKS, MAX_BOT_DEBUG_PAYLOAD_BYTES, decode_bot_debug_snapshot,
    encode_bot_debug_snapshot,
};

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn encode_base64url(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64URL_ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64URL_ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64URL_ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(B64URL_ALPHABET[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

fn decode_base64url_byte(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

fn decode_base64url(input: &str) -> Result<Vec<u8>, BotDebugWireError> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(BotDebugWireError::InvalidBase64);
    }
    let decoded_len = (bytes.len() / 4) * 3
        + match bytes.len() % 4 {
            2 => 1,
            3 => 2,
            _ => 0,
        };
    if decoded_len > MAX_BOT_DEBUG_PAYLOAD_BYTES {
        return Err(BotDebugWireError::TooLarge {
            actual: decoded_len,
            max: MAX_BOT_DEBUG_PAYLOAD_BYTES,
        });
    }
    let mut out = Vec::with_capacity(decoded_len);
    for chunk in bytes.chunks(4) {
        let v0 = decode_base64url_byte(chunk[0]).ok_or(BotDebugWireError::InvalidBase64)?;
        let v1 = decode_base64url_byte(chunk[1]).ok_or(BotDebugWireError::InvalidBase64)?;
        out.push((v0 << 2) | (v1 >> 4));
        if chunk.len() >= 3 {
            let v2 = decode_base64url_byte(chunk[2]).ok_or(BotDebugWireError::InvalidBase64)?;
            out.push((v1 << 4) | (v2 >> 2));
            if chunk.len() == 4 {
                let v3 = decode_base64url_byte(chunk[3]).ok_or(BotDebugWireError::InvalidBase64)?;
                out.push((v2 << 6) | v3);
            }
        }
    }
    Ok(out)
}

/// Encode a [`BotDebugSnapshot`] into one or more bounded `bdbg <seq> <idx>/<total> <b64url>`
/// reliable server command strings (each strictly below `MAX_STRING_CHARS = 1024`).
pub fn encode_server_commands(
    snapshot: &BotDebugSnapshot,
) -> Result<Vec<String>, BotDebugWireError> {
    let raw = encode_bot_debug_snapshot(snapshot)?;
    let b64 = encode_base64url(&raw);
    let total = b64.len().div_ceil(MAX_BOT_DEBUG_CHUNK_CHARS).max(1);
    if total > MAX_BOT_DEBUG_CHUNKS {
        return Err(BotDebugWireError::LimitExceeded(format!(
            "encoded snapshot requires {total} chunks (max {MAX_BOT_DEBUG_CHUNKS})"
        )));
    }
    let mut cmds = Vec::with_capacity(total);
    for idx in 0..total {
        let start = idx * MAX_BOT_DEBUG_CHUNK_CHARS;
        let end = (start + MAX_BOT_DEBUG_CHUNK_CHARS).min(b64.len());
        let slice = &b64[start..end];
        cmds.push(format!(
            "{BOT_DEBUG_SERVER_CMD} {} {}/{total} {slice}",
            snapshot.seq,
            idx + 1
        ));
    }
    Ok(cmds)
}

/// Bounded single-in-flight reassembler converting incoming `bdbg` server commands into decoded
/// [`BotDebugSnapshot`]s.
#[derive(Debug, Default)]
pub struct BotDebugChunkAssembler {
    active_seq: Option<u32>,
    total_chunks: usize,
    received_count: usize,
    chunks: Vec<Option<String>>,
}

impl BotDebugChunkAssembler {
    /// Create a fresh chunk assembler.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear any partially assembled snapshot (e.g. on disconnect or map change).
    pub fn reset(&mut self) {
        self.active_seq = None;
        self.total_chunks = 0;
        self.received_count = 0;
        self.chunks.clear();
    }

    /// Ingest a raw `svc_serverCommand` line.
    ///
    /// Returns:
    /// - `Ok(None)` if the command is not a `bdbg` packet or more chunks are still pending.
    /// - `Ok(Some(snapshot))` when the final chunk completes and decodes cleanly.
    /// - `Err(err)` if a `bdbg` command is malformed or exceeds safety caps.
    pub fn ingest_server_command(
        &mut self,
        command: &str,
    ) -> Result<Option<BotDebugSnapshot>, BotDebugWireError> {
        let Some(rest) = command
            .strip_prefix(BOT_DEBUG_SERVER_CMD)
            .and_then(|s| s.strip_prefix(' '))
        else {
            return Ok(None);
        };
        let mut parts = rest.split_whitespace();
        let seq_str = parts.next().ok_or_else(|| {
            BotDebugWireError::InvalidCommand("missing bdbg sequence number".to_owned())
        })?;
        let frac_str = parts.next().ok_or_else(|| {
            BotDebugWireError::InvalidCommand("missing bdbg chunk fraction".to_owned())
        })?;
        let payload = parts.next().ok_or_else(|| {
            BotDebugWireError::InvalidCommand("missing bdbg payload chunk".to_owned())
        })?;
        if parts.next().is_some() {
            return Err(BotDebugWireError::InvalidCommand(
                "unexpected trailing token in bdbg command".to_owned(),
            ));
        }
        if payload.len() > MAX_BOT_DEBUG_CHUNK_CHARS {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "bdbg chunk length {} exceeds {MAX_BOT_DEBUG_CHUNK_CHARS}",
                payload.len()
            )));
        }

        let seq = seq_str.parse::<u32>().map_err(|_| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg seq: {seq_str}"))
        })?;
        let (idx_str, total_str) = frac_str.split_once('/').ok_or_else(|| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg fraction: {frac_str}"))
        })?;
        let idx_one_based = idx_str.parse::<usize>().map_err(|_| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg chunk idx: {idx_str}"))
        })?;
        let total = total_str.parse::<usize>().map_err(|_| {
            BotDebugWireError::InvalidCommand(format!("invalid bdbg chunk total: {total_str}"))
        })?;

        if total == 0 || total > MAX_BOT_DEBUG_CHUNKS {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "bdbg total chunks {total} outside 1..={MAX_BOT_DEBUG_CHUNKS}"
            )));
        }
        if idx_one_based == 0 || idx_one_based > total {
            return Err(BotDebugWireError::LimitExceeded(format!(
                "bdbg chunk index {idx_one_based} outside 1..={total}"
            )));
        }

        // Fast path for single-chunk snapshots (no heap slot vector needed).
        if total == 1 {
            self.reset();
            let raw = decode_base64url(payload)?;
            return decode_bot_debug_snapshot(&raw).map(Some);
        }

        // Start a fresh assembly window when a newer sequence arrives; drop stale sequences.
        match self.active_seq {
            Some(active) if seq == active && self.total_chunks == total => {}
            Some(active) if seq < active => {
                return Ok(None);
            }
            _ => {
                self.active_seq = Some(seq);
                self.total_chunks = total;
                self.received_count = 0;
                self.chunks = vec![None; total];
            }
        }

        let slot = idx_one_based - 1;
        if self.chunks[slot].is_none() {
            self.received_count += 1;
        }
        self.chunks[slot] = Some(payload.to_owned());

        if self.received_count < self.total_chunks {
            return Ok(None);
        }

        let total_chars: usize = self
            .chunks
            .iter()
            .filter_map(|c| c.as_ref().map(String::len))
            .sum();
        let mut combined = String::with_capacity(total_chars);
        for text in self.chunks.drain(..).flatten() {
            combined.push_str(&text);
        }
        self.reset();
        let raw = decode_base64url(&combined)?;
        decode_bot_debug_snapshot(&raw).map(Some)
    }
}
