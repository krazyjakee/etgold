//! Protocol 84 Netchan sequencing, fragmentation/reassembly, and W:ET / ET:Legacy XOR scrambling.
//!
//! Matches `qcommon/net_chan.c` and `client/cl_net_chan.c`:
//! - Header: 4-byte sequence (MSB [`FRGMNT_BIT`] marks fragmented packets), optional 2-byte `qport`
//!   (client -> server only), optional 2-byte `fragment_start` + 2-byte `fragment_length`.
//! - Fragmentation splits payloads `>= FRAGMENT_SIZE` (1300 bytes) into chunks, sending a final
//!   zero-length chunk if the payload length is an exact multiple of `FRAGMENT_SIZE`.
//! - XOR scrambling:
//!   - Client -> Server ([`netchan_encode`]): starts at byte [`CL_ENCODE_START`] (12) using
//!     `challenge ^ server_id ^ message_acknowledge` and the acknowledged server reliable command.
//!   - Server -> Client ([`netchan_decode`]): starts at byte [`CL_DECODE_START`] (4, after the
//!     4-byte sequence header) using `challenge ^ sequence` and the acknowledged client reliable
//!     command.

use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, sanitize_net_byte};

/// Maximum UDP datagram payload size (`MAX_PACKETLEN`).
pub const MAX_PACKETLEN: usize = 1400;
/// Fragment chunk size (`FRAGMENT_SIZE = MAX_PACKETLEN - 100`).
pub const FRAGMENT_SIZE: usize = 1300;
/// Maximum `unsent_buffer` capacity retained after a fragmented transmission completes; larger
/// bursts (e.g. 16-32 KiB gamestates) are released so steady-state clients don't pin 32 KiB each.
const UNSENT_BUFFER_SHRINK_THRESHOLD: usize = FRAGMENT_SIZE * 2;
/// High bit of the 32-bit sequence header marking a fragmented packet (`FRAGMENT_BIT`).
pub const FRGMNT_BIT: u32 = 1 << 31;
/// Alias for [`FRGMNT_BIT`].
pub const FRAGMENT_BIT: u32 = FRGMNT_BIT;
/// Byte offset into client-to-server payload where XOR encoding begins (`CL_ENCODE_START`).
pub const CL_ENCODE_START: usize = 12;
/// Byte offset into server-to-client payload (after the 4-byte sequence number) where XOR decoding
/// begins (`CL_DECODE_START`).
pub const CL_DECODE_START: usize = 4;

/// Which side of a Netchan connection this endpoint represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetSource {
    /// Client side: sends 2-byte `qport` in outgoing headers, expects no `qport` in incoming headers.
    Client,
    /// Server side: expects 2-byte `qport` in incoming headers, omits `qport` in outgoing headers.
    Server,
}

/// Header metadata for a complete, reassembled payload delivered by [`Netchan::process_into`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetchanHeader {
    /// Sequence number (with [`FRGMNT_BIT`] stripped).
    pub sequence: i32,
    /// Number of dropped sequence numbers preceding this packet.
    pub dropped: i32,
}

/// A complete, reassembled Netchan payload delivered by [`Netchan::process`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetchanPacket {
    /// Sequence number (with [`FRGMNT_BIT`] stripped).
    pub sequence: i32,
    /// Number of dropped sequence numbers preceding this packet.
    pub dropped: i32,
    /// Complete payload bytes (excluding the 4-byte sequence / qport / fragment headers).
    pub payload: Vec<u8>,
}

/// id Tech 3 / Wolfenstein: ET Netchan state machine (`netchan_t`).
#[derive(Debug, Clone)]
pub struct Netchan {
    /// Endpoint role (client or server).
    pub sock: NetSource,
    /// Next outgoing sequence number (starts at `1`).
    pub outgoing_sequence: i32,
    /// Last accepted incoming sequence number (starts at `0`).
    pub incoming_sequence: i32,
    /// Number of dropped packets detected on the most recent received packet.
    pub dropped: i32,
    /// Client `qport` identifier (`u16`).
    pub qport: u16,

    /// Reassembly sequence number currently being collected.
    pub fragment_sequence: i32,
    /// Number of bytes currently accumulated in [`Self::fragment_buffer`].
    pub fragment_length: usize,
    /// Reassembly buffer allocated lazily on fragmented packets (up to [`MAX_MSGLEN`], 32 KiB).
    pub fragment_buffer: Vec<u8>,

    /// Whether outgoing fragments remain queued in [`Self::unsent_buffer`].
    pub unsent_fragments: bool,
    /// Byte offset of the next outgoing fragment to emit.
    pub unsent_fragment_start: usize,
    /// Total length of the queued outgoing fragmented payload.
    pub unsent_length: usize,
    /// Outgoing fragmentation staging buffer.
    pub unsent_buffer: Vec<u8>,
}

impl Netchan {
    /// Create a new [`Netchan`] (`Netchan_Setup`).
    #[must_use]
    pub fn new(sock: NetSource, qport: u16) -> Self {
        Self {
            sock,
            outgoing_sequence: 1,
            incoming_sequence: 0,
            dropped: 0,
            qport,
            fragment_sequence: 0,
            fragment_length: 0,
            fragment_buffer: Vec::new(),
            unsent_fragments: false,
            unsent_fragment_start: 0,
            unsent_length: 0,
            unsent_buffer: Vec::new(),
        }
    }

    /// Create a client-side [`Netchan`] with the given `qport`.
    #[must_use]
    pub fn new_client(qport: u16) -> Self {
        Self::new(NetSource::Client, qport)
    }

    /// Frame `payload` into one or more UDP datagrams (`Netchan_Transmit` +
    /// `Netchan_TransmitNextFragment`).
    ///
    /// Payloads smaller than [`FRAGMENT_SIZE`] produce a single unfragmented datagram.
    /// Payloads `>= FRAGMENT_SIZE` are split into `FRAGMENT_SIZE`-byte fragments (plus a trailing
    /// 0-byte fragment if `payload.len() % FRAGMENT_SIZE == 0`).
    pub fn transmit_all(&mut self, payload: &[u8]) -> Result<Vec<Vec<u8>>, NetError> {
        let first = self.transmit(payload)?;
        let mut datagrams = vec![first];
        while self.unsent_fragments {
            if let Some(next) = self.transmit_next_fragment() {
                datagrams.push(next);
            } else {
                break;
            }
        }
        Ok(datagrams)
    }

    /// Begin transmitting `payload`, writing the first datagram into `out` (`Netchan_Transmit`).
    ///
    /// Returns `Ok(true)` if additional fragments remain queued (emit them with
    /// [`Self::transmit_next_fragment_into`]), or `Ok(false)` if the message fit in a single
    /// unfragmented datagram.
    pub fn transmit_into(&mut self, payload: &[u8], out: &mut Vec<u8>) -> Result<bool, NetError> {
        if payload.len() > MAX_MSGLEN {
            return Err(NetError::InvalidNetchan(format!(
                "transmit length {} exceeds MAX_MSGLEN ({})",
                payload.len(),
                MAX_MSGLEN
            )));
        }

        self.unsent_fragment_start = 0;

        if payload.len() >= FRAGMENT_SIZE {
            self.unsent_fragments = true;
            self.unsent_length = payload.len();
            self.unsent_buffer.clear();
            self.unsent_buffer.extend_from_slice(payload);
            if !self.transmit_next_fragment_into(out) {
                return Err(NetError::InvalidNetchan(
                    "failed to build initial fragment".to_owned(),
                ));
            }
            return Ok(self.unsent_fragments);
        }

        let header_len = if self.sock == NetSource::Client { 6 } else { 4 };
        out.clear();
        out.reserve(header_len + payload.len());
        out.extend_from_slice(&(self.outgoing_sequence as u32).to_le_bytes());
        self.outgoing_sequence = self.outgoing_sequence.wrapping_add(1);
        if self.sock == NetSource::Client {
            out.extend_from_slice(&self.qport.to_le_bytes());
        }
        out.extend_from_slice(payload);
        Ok(false)
    }

    /// Begin transmitting `payload`, returning the first datagram (`Netchan_Transmit`).
    ///
    /// If `payload.len() >= FRAGMENT_SIZE`, remaining chunks are staged and emitted via
    /// [`Self::transmit_next_fragment`].
    pub fn transmit(&mut self, payload: &[u8]) -> Result<Vec<u8>, NetError> {
        let mut out = Vec::new();
        self.transmit_into(payload, &mut out)?;
        Ok(out)
    }

    /// Emit the next queued fragment datagram into `out` (`Netchan_TransmitNextFragment`).
    ///
    /// Returns `true` if a fragment was written into `out`, or `false` if no fragments remain.
    pub fn transmit_next_fragment_into(&mut self, out: &mut Vec<u8>) -> bool {
        if !self.unsent_fragments {
            return false;
        }

        let mut fragment_len = FRAGMENT_SIZE;
        if self.unsent_fragment_start + fragment_len > self.unsent_length {
            fragment_len = self.unsent_length - self.unsent_fragment_start;
        }

        let header_len = if self.sock == NetSource::Client {
            10
        } else {
            8
        };
        out.clear();
        out.reserve(header_len + fragment_len);
        let seq_with_flag = (self.outgoing_sequence as u32) | FRGMNT_BIT;
        out.extend_from_slice(&seq_with_flag.to_le_bytes());
        if self.sock == NetSource::Client {
            out.extend_from_slice(&self.qport.to_le_bytes());
        }
        out.extend_from_slice(&(self.unsent_fragment_start as u16).to_le_bytes());
        out.extend_from_slice(&(fragment_len as u16).to_le_bytes());
        out.extend_from_slice(
            &self.unsent_buffer
                [self.unsent_fragment_start..self.unsent_fragment_start + fragment_len],
        );

        self.unsent_fragment_start += fragment_len;

        // Exact exit condition from `qcommon/net_chan.c`: if the payload length is an exact
        // multiple of FRAGMENT_SIZE, we must emit one trailing zero-length fragment.
        if self.unsent_fragment_start == self.unsent_length && fragment_len != FRAGMENT_SIZE {
            self.outgoing_sequence = self.outgoing_sequence.wrapping_add(1);
            self.unsent_fragments = false;
            self.unsent_length = 0;
            self.unsent_fragment_start = 0;
            self.unsent_buffer.clear();
            if self.unsent_buffer.capacity() > UNSENT_BUFFER_SHRINK_THRESHOLD {
                self.unsent_buffer.shrink_to(0);
            }
        }

        true
    }

    /// Emit the next queued fragment datagram (`Netchan_TransmitNextFragment`).
    pub fn transmit_next_fragment(&mut self) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        self.transmit_next_fragment_into(&mut out).then_some(out)
    }

    /// Process a received Netchan datagram (`Netchan_Process`), writing the complete reassembled
    /// payload into `out` when ready.
    ///
    /// Returns `Ok(None)` if the packet is out of order, duplicate, or an incomplete fragment
    /// (`out` is left untouched in those cases). Returns `Ok(Some(NetchanHeader))` once a complete
    /// message has been written into `out`.
    pub fn process_into(
        &mut self,
        datagram: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<Option<NetchanHeader>, NetError> {
        if datagram.len() < 4 {
            return Err(NetError::InvalidNetchan(format!(
                "runt packet ({} bytes)",
                datagram.len()
            )));
        }

        let raw_seq = u32::from_le_bytes([datagram[0], datagram[1], datagram[2], datagram[3]]);
        let fragmented = (raw_seq & FRGMNT_BIT) != 0;
        let sequence = (raw_seq & !FRGMNT_BIT) as i32;
        let mut cursor = 4usize;

        if self.sock == NetSource::Server {
            if datagram.len() < cursor + 2 {
                return Err(NetError::InvalidNetchan(
                    "missing qport in client packet".to_owned(),
                ));
            }
            cursor += 2;
        }

        let (fragment_start, fragment_len) = if fragmented {
            if datagram.len() < cursor + 4 {
                return Err(NetError::InvalidNetchan(
                    "truncated fragment header".to_owned(),
                ));
            }
            let start = i16::from_le_bytes([datagram[cursor], datagram[cursor + 1]]);
            let len = i16::from_le_bytes([datagram[cursor + 2], datagram[cursor + 3]]);
            cursor += 4;
            if start < 0 || len < 0 {
                return Err(NetError::InvalidNetchan(format!(
                    "negative fragment header ({start}, {len})"
                )));
            }
            (start as usize, len as usize)
        } else {
            (0usize, 0usize)
        };

        // Discard out-of-order or duplicate sequence numbers.
        if sequence <= self.incoming_sequence {
            return Ok(None);
        }

        // `sequence > incoming_sequence` here; wrapping arithmetic keeps a hostile or
        // externally-set `incoming_sequence` near the `i32` limits from panicking.
        self.dropped = sequence.wrapping_sub(self.incoming_sequence.wrapping_add(1));

        if fragmented {
            if sequence != self.fragment_sequence {
                self.fragment_sequence = sequence;
                self.fragment_length = 0;
                self.fragment_buffer.clear();
            }

            // Missing intermediate fragment: keep what we have so far and wait.
            if fragment_start != self.fragment_length {
                return Ok(None);
            }

            let new_len = self.fragment_length.saturating_add(fragment_len);
            if cursor + fragment_len > datagram.len() || new_len > MAX_MSGLEN {
                return Err(NetError::InvalidNetchan(format!(
                    "illegal fragment length {fragment_len} at offset {}",
                    self.fragment_length
                )));
            }

            self.fragment_buffer.truncate(self.fragment_length);
            self.fragment_buffer
                .extend_from_slice(&datagram[cursor..cursor + fragment_len]);
            self.fragment_length = new_len;

            if fragment_len == FRAGMENT_SIZE {
                return Ok(None);
            }

            out.clear();
            out.extend_from_slice(&self.fragment_buffer[..self.fragment_length]);
            self.fragment_length = 0;
            self.fragment_buffer.clear();
            if self.fragment_buffer.capacity() > UNSENT_BUFFER_SHRINK_THRESHOLD {
                self.fragment_buffer.shrink_to(0);
            }
            self.incoming_sequence = sequence;
            return Ok(Some(NetchanHeader {
                sequence,
                dropped: self.dropped,
            }));
        }

        self.incoming_sequence = sequence;
        out.clear();
        out.extend_from_slice(&datagram[cursor..]);
        Ok(Some(NetchanHeader {
            sequence,
            dropped: self.dropped,
        }))
    }

    /// Process a received Netchan datagram (`Netchan_Process`).
    ///
    /// Returns `Ok(None)` if the packet is out of order, duplicate, or an incomplete fragment.
    /// Returns `Ok(Some(NetchanPacket))` once a complete message is available.
    pub fn process(&mut self, datagram: &[u8]) -> Result<Option<NetchanPacket>, NetError> {
        let mut payload = Vec::new();
        let Some(header) = self.process_into(datagram, &mut payload)? else {
            return Ok(None);
        };
        Ok(Some(NetchanPacket {
            sequence: header.sequence,
            dropped: header.dropped,
            payload,
        }))
    }
}

/// Shared in-place W:ET / ET:Legacy XOR scrambler starting at an even byte offset `start`.
fn xor_scramble(
    payload: &mut [u8],
    start: usize,
    mut key: u8,
    cmd: &[u8],
    strip_high_ascii: bool,
) {
    debug_assert_eq!(start & 1, 0);
    if payload.len() <= start {
        return;
    }

    let cmd_bytes = cmd.split(|&b| b == 0).next().unwrap_or(&[]);
    let tail = &mut payload[start..];

    if cmd_bytes.is_empty() {
        for byte in tail.iter_mut() {
            *byte ^= key;
        }
        return;
    }

    let cmd_len = cmd_bytes.len();
    if cmd_len <= 1024 {
        let mut safe_buf = [0u8; 1024];
        for (dst, &src) in safe_buf[..cmd_len].iter_mut().zip(cmd_bytes.iter()) {
            *dst = sanitize_net_byte(src, strip_high_ascii);
        }
        let safe = &safe_buf[..cmd_len];
        let mut index = 0usize;
        let mut chunks = tail.chunks_exact_mut(2);
        for pair in &mut chunks {
            if index + 1 < cmd_len {
                key ^= safe[index];
                pair[0] ^= key;
                key ^= safe[index + 1] << 1;
                pair[1] ^= key;
                index += 2;
            } else {
                if index >= cmd_len {
                    index = 0;
                }
                key ^= safe[index];
                pair[0] ^= key;
                index += 1;
                if index >= cmd_len {
                    index = 0;
                }
                key ^= safe[index] << 1;
                pair[1] ^= key;
                index += 1;
            }
        }
        if let Some(last) = chunks.into_remainder().first_mut() {
            if index >= cmd_len {
                index = 0;
            }
            key ^= safe[index];
            *last ^= key;
        }
        return;
    }

    let mut index = 0usize;
    for (i, byte) in tail.iter_mut().enumerate() {
        if index >= cmd_len {
            index = 0;
        }
        let safe = sanitize_net_byte(cmd_bytes[index], strip_high_ascii);
        key ^= safe.wrapping_shl((i & 1) as u32);
        index += 1;
        *byte ^= key;
    }
}

/// Apply W:ET 2.60b / ET:Legacy client-to-server XOR scrambling (`CL_Netchan_Encode`) to a
/// client payload buffer (unframed: starts with Huffman-encoded `server_id`,
/// `message_acknowledge`, `reliable_acknowledge`).
///
/// XORs bytes from [`CL_ENCODE_START`] (`12`) through the end of `payload` using
/// `challenge ^ server_id ^ message_acknowledge` mixed with `server_command`. Command bytes are
/// sanitized exactly like the server's `SV_Netchan_Decode` (`'%'` and, when
/// `strip_high_ascii`, bytes `> 127` become `'.'`) so both ends derive the same key stream.
pub fn netchan_encode(
    payload: &mut [u8],
    challenge: i32,
    server_id: i32,
    message_acknowledge: i32,
    server_command: impl AsRef<[u8]>,
    strip_high_ascii: bool,
) {
    let key = ((challenge ^ server_id ^ message_acknowledge) & 0xff) as u8;
    xor_scramble(
        payload,
        CL_ENCODE_START,
        key,
        server_command.as_ref(),
        strip_high_ascii,
    );
}

/// Convenience variant of [`netchan_encode`] that reads the Huffman-encoded `(server_id,
/// message_acknowledge, reliable_acknowledge)` header directly from `payload` and looks up the
/// corresponding server command via `lookup_server_command` (raw bytes or text).
pub fn netchan_encode_from_header<'a, S, F>(
    payload: &mut [u8],
    challenge: i32,
    strip_high_ascii: bool,
    lookup_server_command: F,
) -> Result<(), NetError>
where
    S: AsRef<[u8]> + ?Sized + 'a,
    F: FnOnce(i32) -> &'a S,
{
    if payload.len() <= CL_ENCODE_START {
        return Ok(());
    }
    let (server_id, message_acknowledge, reliable_acknowledge) = {
        let mut r = MsgReader::new(payload);
        let sid = r.read_long()?;
        let msg_ack = r.read_long()?;
        let rel_ack = r.read_long()?;
        (sid, msg_ack, rel_ack)
    };
    let cmd = lookup_server_command(reliable_acknowledge);
    netchan_encode(
        payload,
        challenge,
        server_id,
        message_acknowledge,
        cmd,
        strip_high_ascii,
    );
    Ok(())
}

/// Apply W:ET 2.60b / ET:Legacy server-to-client XOR descrambling (`CL_Netchan_Decode`) to a
/// reassembled server payload (bytes *after* the 4-byte sequence number).
///
/// XORs bytes from [`CL_DECODE_START`] (`4`) through the end of `payload` using
/// `challenge ^ sequence` mixed with `client_command` (sanitized per `CL_Netchan_Decode`).
pub fn netchan_decode(
    payload: &mut [u8],
    challenge: i32,
    sequence: i32,
    client_command: impl AsRef<[u8]>,
    strip_high_ascii: bool,
) {
    // Note: in `CL_Netchan_Decode`, `i` runs from `msg->readcount (4) + CL_DECODE_START (4) = 8`
    // in the full packet. Because `4` is even, `(i & 1)` for `i = 4..payload.len()` has identical
    // parity to `(i + 4) & 1`.
    let key = ((challenge ^ sequence) & 0xff) as u8;
    xor_scramble(
        payload,
        CL_DECODE_START,
        key,
        client_command.as_ref(),
        strip_high_ascii,
    );
}

/// Convenience variant of [`netchan_decode`] that reads the Huffman-encoded `reliable_acknowledge`
/// long at byte 0 of `payload`, looks up the client command via `lookup_client_command`, and
/// descrambles `payload[CL_DECODE_START..]` in place.
pub fn netchan_decode_from_header<'a, S, F>(
    payload: &mut [u8],
    challenge: i32,
    sequence: i32,
    strip_high_ascii: bool,
    lookup_client_command: F,
) -> Result<i32, NetError>
where
    S: AsRef<[u8]> + ?Sized + 'a,
    F: FnOnce(i32) -> &'a S,
{
    let reliable_acknowledge = {
        let mut r = MsgReader::new(payload);
        r.read_long()?
    };
    let cmd = lookup_client_command(reliable_acknowledge);
    netchan_decode(payload, challenge, sequence, cmd, strip_high_ascii);
    Ok(reliable_acknowledge)
}

#[cfg(test)]
mod tests;
