//! Protocol 84 / id Tech 3 bitstream reader and writer (`qcommon/msg.c`).
//!
//! Matches `MSG_WriteBits` / `MSG_ReadBits` exact wire behavior:
//! - In **OOB / uncompressed** mode: 8/16/32-bit little-endian raw reads/writes.
//! - In **bitstream** mode:
//!   - `bits == 0`: 32-bit IEEE 754 float (4 Huffman-coded bytes).
//!   - Negative `bits` (`-31..=-1`): sign-extended width `|bits|`.
//!   - Low `bits & 7` bits (for non-byte-aligned counts such as 1, 3, 7, 10, 13): raw LSB-first bits.
//!   - Remaining byte-aligned bits (`8`, `16`, `24`, `32`): Huffman-coded per byte via [`msg_huffman_codec`].

use crate::error::NetError;
use crate::huffman::{StaticHuffCodec, msg_huffman_codec};

/// Maximum `MSG_ReadString` / `MSG_WriteString` length (`MAX_STRING_CHARS`).
pub const MAX_STRING_CHARS: usize = 1024;
/// Maximum `MSG_ReadBigString` / `MSG_WriteBigString` length (`BIG_INFO_STRING`).
pub const BIG_INFO_STRING: usize = 8192;
/// Maximum Protocol 84 message buffer length (`MAX_MSGLEN` in Wolfenstein: ET / ET:Legacy).
pub const MAX_MSGLEN: usize = 32768;

/// Bitstream writer matching id Tech 3 `msg_t` (`MSG_Write*`).
#[derive(Debug, Clone)]
pub struct MsgWriter {
    data: Vec<u8>,
    maxsize: usize,
    cursize: usize,
    bit: usize,
    oob: bool,
    strip_high_ascii: bool,
    overflowed: bool,
    huff: &'static StaticHuffCodec,
}

impl MsgWriter {
    /// Create a new bitstream-mode writer with maximum byte capacity `maxsize`.
    #[must_use]
    pub fn new(maxsize: usize) -> Self {
        Self {
            data: vec![0u8; maxsize],
            maxsize,
            cursize: 0,
            bit: 0,
            oob: false,
            strip_high_ascii: false,
            overflowed: false,
            huff: msg_huffman_codec(),
        }
    }

    /// Create a new OOB (uncompressed byte-aligned) writer with maximum byte capacity `maxsize`.
    #[must_use]
    pub fn new_oob(maxsize: usize) -> Self {
        let mut w = Self::new(maxsize);
        w.oob = true;
        w
    }

    /// Reset write cursors and flags so the backing buffer can be reused without reallocating
    /// or zeroing the entire buffer.
    pub fn reset(&mut self) {
        self.cursize = 0;
        self.bit = 0;
        self.oob = false;
        self.overflowed = false;
    }

    /// Switch to compressed Huffman bitstream mode (`MSG_Bitstream`).
    pub fn set_bitstream(&mut self) {
        self.oob = false;
    }

    /// Align to the next byte boundary and switch to uncompressed OOB mode (`MSG_Uncompressed`).
    pub fn set_uncompressed(&mut self) {
        self.bit = (self.bit + 7) & !7;
        self.cursize = self.bit >> 3;
        self.oob = true;
    }

    /// Enable or disable stripping of high-ASCII bytes (`>= 0x80`) in strings (ET 2.60b compat).
    pub fn set_strip_high_ascii(&mut self, strip: bool) {
        self.strip_high_ascii = strip;
    }

    /// Current written byte length (`msg->cursize`).
    #[must_use]
    pub fn len(&self) -> usize {
        self.cursize
    }

    /// Returns `true` if no bytes have been written.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cursize == 0
    }

    /// Current bit cursor (`msg->bit`).
    #[must_use]
    pub fn bit_pos(&self) -> usize {
        self.bit
    }

    /// Returns `true` if a previous write overflowed `maxsize`.
    #[must_use]
    pub fn is_overflowed(&self) -> bool {
        self.overflowed
    }

    /// Borrow the written bytes (`&data[..cursize]`).
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data[..self.cursize]
    }

    /// Mutably borrow the written bytes (`&mut data[..cursize]`), e.g. for in-place netchan XOR.
    #[must_use]
    pub fn as_bytes_mut(&mut self) -> &mut [u8] {
        &mut self.data[..self.cursize]
    }

    /// Consume the writer and return the written bytes.
    #[must_use]
    pub fn into_bytes(mut self) -> Vec<u8> {
        self.data.truncate(self.cursize);
        self.data
    }

    /// Write a single bit (`0` or `1`) in bitstream mode (`MSG_WriteBits(msg, bit, 1)`).
    ///
    /// Bit-identical to `write_bits(i32::from(bit), 1)` without width validation or loop overhead
    /// on hot delta-compression paths.
    #[inline]
    pub fn write_bit(&mut self, bit: bool) -> Result<(), NetError> {
        if self.overflowed {
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(1));
        }
        let pos = self.bit;
        let max_bits = self.maxsize << 3;
        if pos + 1 >= max_bits {
            self.overflowed = true;
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        let byte_idx = pos >> 3;
        let bit_idx = pos & 7;
        let b = u8::from(bit);
        if bit_idx == 0 {
            self.data[byte_idx] = b;
        } else {
            self.data[byte_idx] |= b << bit_idx;
        }
        let end = pos + 1;
        self.bit = end;
        if (end & 7) == 0 {
            self.data[end >> 3] = 0;
        }
        self.cursize = (end >> 3) + 1;
        Ok(())
    }

    /// Write `bits` bits of `value` (`MSG_WriteBits`).
    ///
    /// - `bits == 0` writes all 32 IEEE-754 float bits.
    /// - Negative `bits` (`-31..=-1`) writes `|bits|` two's-complement bits.
    /// - Non-byte-aligned low bits (`bits & 7`) are written raw LSB-first, followed by any
    ///   remaining whole bytes Huffman-coded via [`msg_huffman_codec`].
    pub fn write_bits(&mut self, value: i32, bits: i32) -> Result<(), NetError> {
        if self.overflowed {
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        if !(-31..=32).contains(&bits) {
            return Err(NetError::InvalidBitCount(bits));
        }

        let mut width: usize = if bits == 0 {
            32
        } else if bits < 0 {
            (-bits) as usize
        } else {
            bits as usize
        };

        if self.oob {
            let byte_len = width >> 3;
            if self.cursize + byte_len > self.maxsize {
                self.overflowed = true;
                return Err(NetError::BufferOverflow { max: self.maxsize });
            }
            match width {
                8 => {
                    self.data[self.cursize] = (value & 0xff) as u8;
                    self.cursize += 1;
                    self.bit += 8;
                }
                16 => {
                    let bytes = (value as i16).to_le_bytes();
                    self.data[self.cursize..self.cursize + 2].copy_from_slice(&bytes);
                    self.cursize += 2;
                    self.bit += 16;
                }
                32 => {
                    let bytes = value.to_le_bytes();
                    self.data[self.cursize..self.cursize + 4].copy_from_slice(&bytes);
                    self.cursize += 4;
                    self.bit += 32;
                }
                _ => return Err(NetError::InvalidBitCount(bits)),
            }
            return Ok(());
        }

        let mask: u32 = if width == 32 {
            u32::MAX
        } else {
            (1u32 << width) - 1
        };
        let mut uval = (value as u32) & mask;
        let max_bits = self.maxsize << 3;

        if (width & 7) != 0 {
            let nbits = width & 7;
            let pos = self.bit;
            let end = pos + nbits;
            if end >= max_bits {
                self.overflowed = true;
                return Err(NetError::BufferOverflow { max: self.maxsize });
            }
            // Pack all `nbits` (1..=7) LSB-first in a single shifted write across at most 2 bytes,
            // overwriting fresh byte boundaries to clear any stale bytes left after `reset()`.
            let low_bits = (uval & ((1u32 << nbits) - 1)) as u16;
            let byte_idx = pos >> 3;
            let bit_idx = pos & 7;
            let shifted = low_bits << bit_idx;
            if bit_idx == 0 {
                self.data[byte_idx] = shifted as u8;
            } else {
                self.data[byte_idx] |= shifted as u8;
            }
            if bit_idx + nbits > 8 {
                self.data[byte_idx + 1] = (shifted >> 8) as u8;
            }
            self.bit = end;
            uval >>= nbits;
            width -= nbits;
        }

        if width > 0 {
            for _ in (0..width).step_by(8) {
                if self
                    .huff
                    .offset_transmit((uval & 0xff) as u8, &mut self.data, &mut self.bit, max_bits)
                    .is_err()
                    || self.bit >= max_bits
                {
                    self.overflowed = true;
                    return Err(NetError::BufferOverflow { max: self.maxsize });
                }
                uval >>= 8;
            }
        }

        if (self.bit & 7) == 0 && (self.bit >> 3) < self.data.len() {
            self.data[self.bit >> 3] = 0;
        }
        self.cursize = (self.bit >> 3) + 1;
        Ok(())
    }

    /// Write an unsigned 8-bit byte (`MSG_WriteByte`).
    pub fn write_byte(&mut self, b: u8) -> Result<(), NetError> {
        self.write_bits(i32::from(b), 8)
    }

    /// Write a 16-bit signed short (`MSG_WriteShort`).
    pub fn write_short(&mut self, v: i16) -> Result<(), NetError> {
        self.write_bits(i32::from(v), 16)
    }

    /// Write a 32-bit signed integer (`MSG_WriteLong`).
    pub fn write_long(&mut self, v: i32) -> Result<(), NetError> {
        self.write_bits(v, 32)
    }

    /// Write a 32-bit IEEE 754 float (`MSG_WriteFloat`).
    pub fn write_float(&mut self, f: f32) -> Result<(), NetError> {
        self.write_bits(f.to_bits() as i32, 32)
    }

    /// Write raw bytes (`MSG_WriteData`).
    pub fn write_data(&mut self, bytes: &[u8]) -> Result<(), NetError> {
        for &b in bytes {
            self.write_byte(b)?;
        }
        Ok(())
    }

    /// Write a NUL-terminated string up to `MAX_STRING_CHARS - 1` bytes (`MSG_WriteString`).
    pub fn write_string(&mut self, s: &str) -> Result<(), NetError> {
        self.write_bounded_string(s, MAX_STRING_CHARS)
    }

    /// Write a NUL-terminated string up to `BIG_INFO_STRING - 1` bytes (`MSG_WriteBigString`).
    pub fn write_big_string(&mut self, s: &str) -> Result<(), NetError> {
        self.write_bounded_string(s, BIG_INFO_STRING)
    }

    fn write_bounded_string(&mut self, s: &str, limit: usize) -> Result<(), NetError> {
        // C `MSG_WriteString` measures with `strlen`: an embedded NUL ends the string, so
        // trailing bytes after it must never reach the wire.
        let bytes = s.as_bytes().split(|&b| b == 0).next().unwrap_or(&[]);
        if bytes.len() >= limit {
            return self.write_byte(0);
        }
        for &b in bytes {
            let safe = sanitize_net_byte(b, self.strip_high_ascii);
            self.write_byte(safe)?;
        }
        self.write_byte(0)
    }

    /// Write a 16-bit quantized angle (`MSG_WriteAngle16`).
    pub fn write_angle16(&mut self, angle: f32) -> Result<(), NetError> {
        self.write_short(angle2short(angle))
    }

    /// Write a keyed delta integer (`MSG_WriteDeltaKey`).
    pub fn write_delta_key(
        &mut self,
        key: i32,
        old_val: i32,
        new_val: i32,
        bits: i32,
    ) -> Result<(), NetError> {
        if old_val == new_val {
            self.write_bit(false)
        } else {
            self.write_bit(true)?;
            self.write_bits(new_val ^ key, bits)
        }
    }
}

/// Bitstream reader matching id Tech 3 `msg_t` (`MSG_Read*`).
#[derive(Debug, Clone)]
pub struct MsgReader<'a> {
    data: &'a [u8],
    readcount: usize,
    bit: usize,
    oob: bool,
    strip_high_ascii: bool,
    huff: &'static StaticHuffCodec,
}

impl<'a> MsgReader<'a> {
    /// Create a new bitstream-mode reader over `data` (`MSG_BeginReading`).
    #[must_use]
    pub fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            readcount: 0,
            bit: 0,
            oob: false,
            strip_high_ascii: false,
            huff: msg_huffman_codec(),
        }
    }

    /// Create a new OOB (uncompressed byte-aligned) reader over `data` (`MSG_BeginReadingOOB`).
    #[must_use]
    pub fn new_oob(data: &'a [u8]) -> Self {
        Self {
            data,
            readcount: 0,
            bit: 0,
            oob: true,
            strip_high_ascii: false,
            huff: msg_huffman_codec(),
        }
    }

    /// Switch to compressed Huffman bitstream mode (`MSG_Bitstream`).
    pub fn set_bitstream(&mut self) {
        self.oob = false;
    }

    /// Align to the next byte boundary and switch to uncompressed mode
    /// (`MSG_BeginReadingUncompressed`).
    pub fn set_uncompressed(&mut self) {
        self.bit = (self.bit + 7) & !7;
        self.readcount = self.bit >> 3;
        self.oob = true;
    }

    /// Enable or disable stripping of high-ASCII bytes (`>= 0x80`) in strings (ET 2.60b compat).
    pub fn set_strip_high_ascii(&mut self, strip: bool) {
        self.strip_high_ascii = strip;
    }

    /// Total length of the backing buffer in bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Returns `true` if the backing buffer is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Current read bit cursor (`msg->bit`).
    #[must_use]
    pub fn bit_pos(&self) -> usize {
        self.bit
    }

    /// Returns `true` if a read has gone past the end of the buffer.
    #[must_use]
    pub fn is_eof(&self) -> bool {
        self.readcount > self.data.len()
    }

    /// Remaining unread bytes starting at `readcount`.
    #[must_use]
    pub fn remaining_bytes(&self) -> &'a [u8] {
        if self.readcount >= self.data.len() {
            &[]
        } else {
            &self.data[self.readcount..]
        }
    }

    /// Read a single bit (`false` = 0, `true` = 1) in bitstream mode (`MSG_ReadBits(msg, 1)`).
    ///
    /// Bit- and error-identical to `read_bits(1)` without width validation, signedness checks, or
    /// loop overhead on hot delta-decompression paths (#129).
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, NetError> {
        if self.readcount > self.data.len() {
            return Err(NetError::UnexpectedEof("read past end of message"));
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(1));
        }
        let pos = self.bit;
        let max_bits = self.data.len() << 3;
        if pos >= max_bits {
            self.readcount = self.data.len() + 1;
            return Err(NetError::UnexpectedEof("bitstream raw bits past EOF"));
        }
        let bit = ((self.data[pos >> 3] >> (pos & 7)) & 1) != 0;
        let end = pos + 1;
        self.bit = end;
        self.readcount = (end >> 3) + 1;
        Ok(bit)
    }

    /// Read `bits` bits (`MSG_ReadBits`).
    ///
    /// - `bits == 0` reads 32 bits (IEEE 754 float bit pattern).
    /// - Negative `bits` (`-31..=-1`) sign-extends the `|bits|`-bit two's-complement value.
    /// - Non-byte-aligned low bits (`bits & 7`) are read raw LSB-first, followed by any remaining
    ///   whole bytes Huffman-decoded via [`msg_huffman_codec`].
    pub fn read_bits(&mut self, bits: i32) -> Result<i32, NetError> {
        if self.readcount > self.data.len() {
            return Err(NetError::UnexpectedEof("read past end of message"));
        }
        if !(-31..=32).contains(&bits) {
            return Err(NetError::InvalidBitCount(bits));
        }

        let (orig_width, signed) = if bits == 0 {
            (32usize, false)
        } else if bits < 0 {
            ((-bits) as usize, true)
        } else {
            (bits as usize, false)
        };

        let mut value: u32 = 0;

        if self.oob {
            let byte_len = orig_width >> 3;
            if self.readcount + byte_len > self.data.len() {
                self.readcount = self.data.len() + 1;
                return Err(NetError::UnexpectedEof("OOB read past end of buffer"));
            }
            match orig_width {
                8 => {
                    value = u32::from(self.data[self.readcount]);
                    self.readcount += 1;
                    self.bit += 8;
                }
                16 => {
                    let v = u16::from_le_bytes([
                        self.data[self.readcount],
                        self.data[self.readcount + 1],
                    ]);
                    value = u32::from(v);
                    self.readcount += 2;
                    self.bit += 16;
                }
                32 => {
                    value = u32::from_le_bytes([
                        self.data[self.readcount],
                        self.data[self.readcount + 1],
                        self.data[self.readcount + 2],
                        self.data[self.readcount + 3],
                    ]);
                    self.readcount += 4;
                    self.bit += 32;
                }
                _ => return Err(NetError::InvalidBitCount(bits)),
            }
        } else {
            let max_bits = self.data.len() << 3;
            let mut rem_bits = orig_width;
            let mut nbits = 0usize;

            if (rem_bits & 7) != 0 {
                nbits = rem_bits & 7;
                let pos = self.bit;
                let end = pos.saturating_add(nbits);
                if end > max_bits {
                    self.readcount = self.data.len() + 1;
                    return Err(NetError::UnexpectedEof("bitstream raw bits past EOF"));
                }
                // Read all `nbits` (1..=7) LSB-first in one 2-byte little-endian peek + shift +
                // mask instead of looping bit-by-bit (#129).
                let byte_idx = pos >> 3;
                let bit_idx = pos & 7;
                let lo = u16::from(self.data[byte_idx]);
                let hi = if bit_idx + nbits > 8 {
                    u16::from(self.data[byte_idx + 1])
                } else {
                    0
                };
                let raw = (lo | (hi << 8)) >> bit_idx;
                value = u32::from(raw) & ((1u32 << nbits) - 1);
                self.bit = end;
                rem_bits -= nbits;
            }

            if rem_bits > 0 {
                for i in (0..rem_bits).step_by(8) {
                    let Some(sym) = self
                        .huff
                        .offset_receive(self.data, &mut self.bit, max_bits)?
                    else {
                        self.readcount = self.data.len() + 1;
                        return Err(NetError::UnexpectedEof("Huffman symbol past EOF"));
                    };
                    if self.bit > max_bits {
                        self.readcount = self.data.len() + 1;
                        return Err(NetError::UnexpectedEof("Huffman cursor past EOF"));
                    }
                    value |= u32::from(sym) << (i + nbits);
                }
            }

            self.readcount = (self.bit >> 3) + 1;
        }

        if signed && orig_width > 0 && orig_width < 32 {
            let sign_bit = 1u32 << (orig_width - 1);
            if (value & sign_bit) != 0 {
                value |= !((1u32 << orig_width) - 1);
            }
        }

        Ok(value as i32)
    }

    /// Read an unsigned 8-bit byte (`MSG_ReadByte`).
    pub fn read_byte(&mut self) -> Result<u8, NetError> {
        Ok(self.read_bits(8)? as u8)
    }

    /// Read a signed 16-bit short (`MSG_ReadShort`).
    pub fn read_short(&mut self) -> Result<i16, NetError> {
        Ok(self.read_bits(16)? as i16)
    }

    /// Read a signed 32-bit integer (`MSG_ReadLong`).
    pub fn read_long(&mut self) -> Result<i32, NetError> {
        self.read_bits(32)
    }

    /// Read a 32-bit IEEE 754 float (`MSG_ReadFloat`).
    pub fn read_float(&mut self) -> Result<f32, NetError> {
        Ok(f32::from_bits(self.read_bits(32)? as u32))
    }

    /// Read `dst.len()` raw bytes directly into `dst` without heap allocation (`MSG_ReadData`).
    pub fn read_data_into(&mut self, dst: &mut [u8]) -> Result<(), NetError> {
        for slot in dst.iter_mut() {
            *slot = self.read_byte()?;
        }
        Ok(())
    }

    /// Read `len` raw bytes (`MSG_ReadData`).
    pub fn read_data(&mut self, len: usize) -> Result<Vec<u8>, NetError> {
        // `len` may come from the wire: never pre-allocate more than the remaining message
        // could possibly decode to (Huffman symbols are at least one bit each).
        let upper_bound = self.remaining_bytes().len().saturating_mul(8);
        let mut out = Vec::with_capacity(len.min(upper_bound));
        for _ in 0..len {
            out.push(self.read_byte()?);
        }
        Ok(out)
    }

    /// Read a NUL-terminated string up to `MAX_STRING_CHARS - 1` bytes (`MSG_ReadString`).
    pub fn read_string(&mut self) -> Result<String, NetError> {
        self.read_bounded_string(MAX_STRING_CHARS, false)
    }

    /// Read a NUL-terminated string up to `BIG_INFO_STRING - 1` bytes (`MSG_ReadBigString`).
    pub fn read_big_string(&mut self) -> Result<String, NetError> {
        self.read_bounded_string(BIG_INFO_STRING, false)
    }

    /// Read a line terminated by NUL, `\n`, or EOF (`MSG_ReadStringLine`).
    pub fn read_string_line(&mut self) -> Result<String, NetError> {
        self.read_bounded_string(MAX_STRING_CHARS, true)
    }

    /// Read a NUL-terminated string up to `MAX_STRING_CHARS - 1` bytes as the exact (sanitized)
    /// bytes `MSG_ReadString` stores, without UTF-8 conversion. Use it where the bytes are key
    /// material shared with the server (`clc.serverCommands` feeds `MSG_HashKey` and
    /// `CL_Netchan_Encode`): Latin-1 or truncated UTF-8 must not be rewritten to U+FFFD.
    pub fn read_string_bytes(&mut self) -> Result<Vec<u8>, NetError> {
        Ok(self.read_bounded_bytes(MAX_STRING_CHARS, false))
    }

    fn read_bounded_string(
        &mut self,
        limit: usize,
        stop_at_newline: bool,
    ) -> Result<String, NetError> {
        let max_len = limit.saturating_sub(1);
        if limit <= MAX_STRING_CHARS {
            let mut buf = [0u8; MAX_STRING_CHARS];
            let mut len = 0usize;
            loop {
                let Ok(b) = self.read_byte() else {
                    break;
                };
                if b == 0 || (stop_at_newline && b == b'\n') {
                    break;
                }
                // Keep consuming until the terminator even past `max_len` so an over-long
                // string cannot leave its tail (and NUL) behind to desync later fields.
                if len >= max_len {
                    continue;
                }
                buf[len] = sanitize_net_byte(b, self.strip_high_ascii);
                len += 1;
            }
            let slice = &buf[..len];
            return Ok(etgold_vfs::decode_et_wire_text(slice).into_owned());
        }

        let bytes = self.read_bounded_bytes(limit, stop_at_newline);
        Ok(etgold_vfs::decode_et_wire_text_owned(bytes))
    }

    /// Bytes of a string terminated by NUL (or `\n`), sanitized like `MSG_ReadString` and capped
    /// at `limit - 1` bytes; the rest of an over-long string is still consumed.
    fn read_bounded_bytes(&mut self, limit: usize, stop_at_newline: bool) -> Vec<u8> {
        let max_len = limit.saturating_sub(1);
        let mut bytes = Vec::new();
        loop {
            let Ok(b) = self.read_byte() else {
                break;
            };
            if b == 0 || (stop_at_newline && b == b'\n') {
                break;
            }
            if bytes.len() >= max_len {
                continue;
            }
            bytes.push(sanitize_net_byte(b, self.strip_high_ascii));
        }
        bytes
    }

    /// Read a 16-bit quantized angle in degrees (`MSG_ReadAngle16`).
    pub fn read_angle16(&mut self) -> Result<f32, NetError> {
        Ok(short2angle(self.read_short()?))
    }

    /// Read a keyed delta integer (`MSG_ReadDeltaKey`).
    pub fn read_delta_key(&mut self, key: i32, old_val: i32, bits: i32) -> Result<i32, NetError> {
        if self.read_bit()? {
            // Read the scrambled bits unsigned, un-XOR, and only then sign-extend: extending
            // first would smear the key's top bit across the result for negative widths.
            let unsigned_bits = if bits < 0 {
                bits.checked_neg().ok_or(NetError::InvalidBitCount(bits))?
            } else {
                bits
            };
            let raw = self.read_bits(unsigned_bits)?;
            let width = if unsigned_bits == 0 {
                32
            } else {
                unsigned_bits.unsigned_abs()
            };
            let mask: i32 = if width >= 32 {
                -1
            } else {
                ((1u32 << width) - 1) as i32
            };
            let value = raw ^ (key & mask);
            if bits < 0 && width < 32 {
                let shift = 32 - width;
                Ok((value << shift) >> shift)
            } else {
                Ok(value)
            }
        } else {
            Ok(old_val)
        }
    }

    /// Read a keyed delta float (`MSG_ReadDeltaKeyFloat`).
    pub fn read_delta_key_float(&mut self, key: i32, old_val: f32) -> Result<f32, NetError> {
        if self.read_bit()? {
            let raw = self.read_bits(32)? ^ key;
            Ok(f32::from_bits(raw as u32))
        } else {
            Ok(old_val)
        }
    }
}

/// Sanitize a wire byte per id Tech 3 `Q_SafeNetString` / `MSG_ReadString` rules.
#[inline]
pub(crate) fn sanitize_net_byte(b: u8, strip_high_ascii: bool) -> u8 {
    if (strip_high_ascii && (b & 0x80) != 0) || b == b'%' {
        b'.'
    } else {
        b
    }
}

/// Exact id Tech 3 `MSG_HashKey` used to derive `clc_move` `usercmd_t` delta keys.
///
/// `s` is the raw command bytes (`&str` and `&[u8]` both work): the server hashes its own raw
/// copy, so text that is not valid UTF-8 must be passed as bytes, never re-encoded.
#[must_use]
pub fn msg_hash_key(s: impl AsRef<[u8]>, maxlen: usize, strip_high_ascii: bool) -> i32 {
    let mut hash: i32 = 0;
    for (i, &b) in s.as_ref().iter().take(maxlen).enumerate() {
        if b == 0 {
            break;
        }
        let ch: i32 = if (strip_high_ascii && (b & 0x80) != 0) || b == b'%' {
            i32::from(b'.')
        } else {
            i32::from(b as i8)
        };
        hash = hash.wrapping_add(ch.wrapping_mul(119 + i as i32));
    }
    hash ^ (hash >> 10) ^ (hash >> 20)
}

/// Convert degrees to a 16-bit Protocol 84 quantized angle (`ANGLE2SHORT`).
#[must_use]
#[inline]
pub fn angle2short(angle: f32) -> i16 {
    (((angle * 65536.0 / 360.0) as i32) & 0xffff) as i16
}

/// Convert a 16-bit Protocol 84 quantized angle back to degrees (`SHORT2ANGLE`).
#[must_use]
#[inline]
pub fn short2angle(short: i16) -> f32 {
    f32::from(short) * (360.0 / 65536.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_bit_widths_and_types_roundtrip() {
        let mut w = MsgWriter::new(1024);
        w.write_bits(1, 1).unwrap();
        w.write_bits(5, 3).unwrap();
        w.write_bits(777, 10).unwrap();
        w.write_bits(4096 + 123, 13).unwrap();
        w.write_bits(-42, -8).unwrap();
        w.write_bits(-1234, -16).unwrap();
        w.write_bits(0x00AB_CDEF, 24).unwrap();
        w.write_byte(0xFE).unwrap();
        w.write_short(-30000).unwrap();
        w.write_long(0x1234_5678).unwrap();
        w.write_float(123.75).unwrap();
        w.write_bits(42.5f32.to_bits() as i32, 0).unwrap();
        w.write_angle16(90.0).unwrap();
        w.write_string("hello %world").unwrap();
        w.write_big_string("big_string_value").unwrap();
        w.write_delta_key(0x55AA_1234, 10, 10, 16).unwrap();
        w.write_delta_key(0x55AA_1234, 10, 999, 16).unwrap();

        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);

        assert_eq!(r.read_bits(1).unwrap(), 1);
        assert_eq!(r.read_bits(3).unwrap(), 5);
        assert_eq!(r.read_bits(10).unwrap(), 777);
        assert_eq!(r.read_bits(13).unwrap(), 4096 + 123);
        assert_eq!(r.read_bits(-8).unwrap(), -42);
        assert_eq!(r.read_bits(-16).unwrap(), -1234);
        assert_eq!(r.read_bits(24).unwrap(), 0x00AB_CDEF);
        assert_eq!(r.read_byte().unwrap(), 0xFE);
        assert_eq!(r.read_short().unwrap(), -30000);
        assert_eq!(r.read_long().unwrap(), 0x1234_5678);
        assert!((r.read_float().unwrap() - 123.75).abs() < 1e-6);
        assert!((f32::from_bits(r.read_bits(0).unwrap() as u32) - 42.5).abs() < 1e-6);
        assert!((r.read_angle16().unwrap() - 90.0).abs() < 0.01);
        // '%' is sanitized to '.' per id Tech 3 wire safety rules.
        assert_eq!(r.read_string().unwrap(), "hello .world");
        assert_eq!(r.read_big_string().unwrap(), "big_string_value");
        assert_eq!(r.read_delta_key(0x55AA_1234, 10, 16).unwrap(), 10);
        assert_eq!(r.read_delta_key(0x55AA_1234, 10, 16).unwrap(), 999);
    }

    #[test]
    fn delta_key_negative_width_unxors_before_sign_extension() {
        // `new_val` 5 with key 0x80 at -8 bits must not read back as -251.
        for (key, new_val, bits) in [
            (0x80, 5, -8),
            (0x80, -5, -8),
            (0x55AA_1234, -1234, -16),
            (0x55AA_9234, 1234, -16),
            (0x7, -3, -3),
            (0x55AA_1234, -42, -8),
        ] {
            let mut w = MsgWriter::new(64);
            w.write_delta_key(key, 0, new_val, bits).unwrap();
            let bytes = w.into_bytes();
            let mut r = MsgReader::new(&bytes);
            assert_eq!(
                r.read_delta_key(key, 0, bits).unwrap(),
                new_val,
                "key {key:#x} new {new_val} bits {bits}"
            );
        }
    }

    #[test]
    fn over_long_strings_are_consumed_up_to_the_terminator() {
        // Build a raw (Huffman) stream: 1100 non-NUL bytes, NUL, then a sentinel long.
        let mut w = MsgWriter::new(4096);
        for _ in 0..1100 {
            w.write_byte(b'a').unwrap();
        }
        w.write_byte(0).unwrap();
        w.write_long(0x1234_5678).unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        let s = r.read_string().unwrap();
        assert_eq!(s.len(), MAX_STRING_CHARS - 1);
        assert_eq!(
            r.read_long().unwrap(),
            0x1234_5678,
            "bitstream must stay in sync"
        );

        let mut w = MsgWriter::new(16_384);
        for _ in 0..(BIG_INFO_STRING + 10) {
            w.write_byte(b'b').unwrap();
        }
        w.write_byte(0).unwrap();
        w.write_short(-77).unwrap();
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        assert_eq!(r.read_big_string().unwrap().len(), BIG_INFO_STRING - 1);
        assert_eq!(r.read_short().unwrap(), -77);
    }

    #[test]
    fn write_string_stops_at_embedded_nul() {
        let mut w = MsgWriter::new(256);
        w.write_string("abc\0def").unwrap();
        w.write_long(99).unwrap();
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        assert_eq!(r.read_string().unwrap(), "abc");
        assert_eq!(r.read_long().unwrap(), 99);
    }

    #[test]
    fn read_data_with_huge_len_fails_without_huge_allocation() {
        let bytes = [0u8; 4];
        let mut r = MsgReader::new(&bytes);
        assert!(r.read_data(usize::MAX).is_err());
    }

    #[test]
    fn angle2short_and_short2angle_roundtrip() {
        for deg in [-180.0f32, -90.0, -45.0, 0.0, 45.0, 90.0, 135.0, 179.5] {
            let s = angle2short(deg);
            let back = short2angle(s);
            let diff = ((back - deg + 540.0) % 360.0) - 180.0;
            assert!(diff.abs() < 0.02, "deg={deg}, s={s}, back={back}");
        }
    }

    #[test]
    fn writer_reset_matches_fresh_writer_across_lengths() {
        let mut reused = MsgWriter::new(1024);
        // First write a long dirty payload to taint backing memory.
        for i in 0..128 {
            reused.write_long(i * 17 + 0x55AA).unwrap();
        }
        reused.write_string("long dirty payload string").unwrap();

        // Now reset and write several shorter packets (including exact byte-aligned bit counts).
        for &(a, b, s) in &[
            (1i32, 0xFFu8, "short"),
            (42, 0x00, ""),
            (-999, 0x7F, "hello %world"),
        ] {
            reused.reset();
            let mut fresh = MsgWriter::new(1024);
            for w in [&mut reused, &mut fresh] {
                w.write_bits(a, 13).unwrap();
                w.write_byte(b).unwrap();
                w.write_string(s).unwrap();
            }
            assert_eq!(reused.as_bytes(), fresh.as_bytes());
        }
    }

    // Known answers and the 2.60b (`strip_high_ascii`) profile.

    #[test]
    fn huffman_bits_are_packed_lsb_first_with_the_reference_codes() {
        // Byte 0 is the 2-bit code `01` in the `msg_hData` tree; `Huff_putBit` fills each byte
        // from bit 0 upwards, so two zero bytes pack into 0b1010 after 4 bits.
        let mut w = MsgWriter::new(8);
        w.write_byte(0).unwrap();
        assert_eq!((w.bit_pos(), w.as_bytes()), (2, &[0x02u8][..]));
        w.write_byte(0).unwrap();
        assert_eq!((w.bit_pos(), w.as_bytes()), (4, &[0x0Au8][..]));
        // Raw (non byte-aligned) bits follow at bit 4: 0b101 -> 0x50.
        w.write_bits(0b101, 3).unwrap();
        assert_eq!((w.bit_pos(), w.as_bytes()), (7, &[0x5Au8][..]));
    }

    #[test]
    fn strip_high_ascii_applies_to_strings_and_hash_keys_only() {
        let mut w = MsgWriter::new(64);
        w.set_strip_high_ascii(true);
        w.write_string("caf\u{e9}").unwrap();
        w.write_bits(0xE9, 8).unwrap(); // raw bytes are never stripped
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        assert_eq!(r.read_string().unwrap(), "caf..");
        assert_eq!(r.read_byte().unwrap(), 0xE9);

        // Reader-side stripping (`msg->strip`) covers strings, big strings and lines.
        let mut w = MsgWriter::new(64);
        w.write_string("\u{e9}").unwrap();
        w.write_big_string("x\u{e9}").unwrap();
        w.write_string("y\u{e9}\nz").unwrap();
        let bytes = w.into_bytes();
        let mut r = MsgReader::new(&bytes);
        r.set_strip_high_ascii(true);
        assert_eq!(r.read_string().unwrap(), "..");
        assert_eq!(r.read_big_string().unwrap(), "x..");
        assert_eq!(r.read_string_line().unwrap(), "y..");
        let mut r = MsgReader::new(&bytes);
        assert_eq!(r.read_string().unwrap(), "\u{e9}");

        // `MSG_HashKey`: 'a' * 119 = 11543, 11543 ^ (11543 >> 10) = 11548.
        assert_eq!(msg_hash_key("a", 32, false), 11_548);
        // Signed `char` arithmetic for bytes > 127 unless stripped (values derived from msg.c,
        // see `tests/wire_vectors.rs`).
        assert_eq!(msg_hash_key("say caf\u{e9} 100%", 32, false), 91_067);
        assert_eq!(msg_hash_key("say caf\u{e9} 100%", 32, true), 121_598);
        // `maxlen` bounds the hash and '%' always hashes as '.'.
        assert_eq!(msg_hash_key("abc", 2, false), msg_hash_key("ab", 32, false));
        assert_eq!(msg_hash_key("a%", 32, false), msg_hash_key("a.", 32, false));
    }

    #[test]
    fn read_string_bytes_keeps_invalid_utf8_verbatim() {
        // Latin-1 `J\xf6rg` and a UTF-8 sequence cut mid-codepoint.
        let raw: &[u8] = b"n\\J\xf6rg\\x\xc3";
        let mut w = MsgWriter::new(64);
        w.write_data(raw).unwrap();
        w.write_byte(0).unwrap();
        w.write_data(b"100%\0").unwrap();
        let bytes = w.into_bytes();

        let mut r = MsgReader::new(&bytes);
        assert_eq!(r.read_string_bytes().unwrap(), raw);
        // '%' is still sanitized exactly like `MSG_ReadString`.
        assert_eq!(r.read_string_bytes().unwrap(), b"100.");
        // The text reader decodes invalid UTF-8 as Windows-1252, so its UTF-8 bytes (and hash)
        // differ from the server's raw wire bytes.
        let mut r = MsgReader::new(&bytes);
        let text = r.read_string().unwrap();
        assert_eq!(text, "n\\Jörg\\xÃ");
        assert_ne!(text.as_bytes(), raw);
        assert_ne!(msg_hash_key(&text, 32, false), msg_hash_key(raw, 32, false));

        // Reader-side stripping applies to the byte form too.
        let mut r = MsgReader::new(&bytes);
        r.set_strip_high_ascii(true);
        assert_eq!(r.read_string_bytes().unwrap(), b"n\\J.rg\\x.");
    }

    #[test]
    fn write_bit_and_shifted_small_bit_pack_match_put_bit_across_alignments_and_reset() {
        use crate::huffman::put_bit;

        let mut reused = MsgWriter::new(128);
        // Dirty every byte in the backing buffer first.
        reused.data.fill(0xFF);

        for lead_bits in 0..8usize {
            for nbits in 1..=7i32 {
                let pattern = (0x5Au32 & ((1u32 << nbits) - 1)) as i32;

                // Compare `write_bit` + `write_bits` on a dirty reset writer against a
                // clean `put_bit`-constructed reference buffer.
                reused.reset();
                let mut ref_buf = vec![0u8; 128];
                let mut ref_bit = 0usize;

                for b in 0..lead_bits {
                    let bit = (b & 1) != 0;
                    reused.write_bit(bit).unwrap();
                    put_bit(u8::from(bit), &mut ref_buf, &mut ref_bit);
                }

                reused.write_bits(pattern, nbits).unwrap();
                let mut v = pattern as u32;
                for _ in 0..nbits {
                    put_bit((v & 1) as u8, &mut ref_buf, &mut ref_bit);
                    v >>= 1;
                }

                // Append one more bit to exercise post-pack cursor alignment too.
                reused.write_bit(true).unwrap();
                put_bit(1, &mut ref_buf, &mut ref_bit);

                let ref_len = (ref_bit >> 3) + 1;
                assert_eq!(reused.bit_pos(), ref_bit);
                assert_eq!(
                    reused.as_bytes(),
                    &ref_buf[..ref_len],
                    "mismatch at lead_bits={lead_bits}, nbits={nbits}"
                );

                let mut r = MsgReader::new(reused.as_bytes());
                for b in 0..lead_bits {
                    assert_eq!(r.read_bits(1).unwrap(), i32::from((b & 1) != 0));
                }
                assert_eq!(r.read_bits(nbits).unwrap(), pattern);
                assert_eq!(r.read_bits(1).unwrap(), 1);
            }
        }

        // OOB writer rejects `write_bit`.
        let mut oob = MsgWriter::new_oob(16);
        assert!(matches!(
            oob.write_bit(true),
            Err(NetError::InvalidBitCount(1))
        ));
    }

    #[test]
    fn read_bit_and_fast_small_bit_peek_match_bit_by_bit_across_offsets_signs_and_eof() {
        use crate::huffman::get_bit;

        // Deterministic multi-byte pattern spanning byte boundaries with mixed 0/1 nibbles.
        let raw_bytes: [u8; 6] = [0xA5, 0x3C, 0xF0, 0x0F, 0x96, 0x5A];

        // 1. Sweep every starting bit offset 0..16 and width 1..=7 (both unsigned & negative
        //    sign-extended), comparing fast `read_bits` against bit-by-bit `get_bit`.
        for lead_bits in 0..16usize {
            for nbits in 1..=7i32 {
                // Unsigned parity.
                let mut r_fast = MsgReader::new(&raw_bytes);
                let mut ref_bit = 0usize;
                for _ in 0..lead_bits {
                    let expected = get_bit(&raw_bytes, &mut ref_bit) != 0;
                    assert_eq!(r_fast.read_bit().unwrap(), expected);
                }
                let got_u = r_fast.read_bits(nbits).unwrap();
                let mut expected_u = 0u32;
                for i in 0..(nbits as usize) {
                    expected_u |= u32::from(get_bit(&raw_bytes, &mut ref_bit)) << i;
                }
                assert_eq!(
                    got_u, expected_u as i32,
                    "unsigned mismatch at lead_bits={lead_bits}, nbits={nbits}"
                );
                assert_eq!(r_fast.bit_pos(), ref_bit);

                // Negative (sign-extended) parity.
                let mut r_signed = MsgReader::new(&raw_bytes);
                for _ in 0..lead_bits {
                    let _ = r_signed.read_bit().unwrap();
                }
                let got_s = r_signed.read_bits(-nbits).unwrap();
                let sign_bit = 1u32 << ((nbits as usize) - 1);
                let expected_s = if (expected_u & sign_bit) != 0 {
                    (expected_u | !((1u32 << (nbits as usize)) - 1)) as i32
                } else {
                    expected_u as i32
                };
                assert_eq!(
                    got_s, expected_s,
                    "signed mismatch at lead_bits={lead_bits}, nbits={nbits}"
                );
            }
        }

        // 2. Exact end-of-buffer boundary: reading the final bits of a 1-byte buffer must not
        //    index past `data.len()`, and the next read must return UnexpectedEof.
        let one_byte = [0b1011_0101u8];
        let mut r_edge = MsgReader::new(&one_byte);
        assert_eq!(r_edge.read_bits(3).unwrap(), 0b101);
        assert_eq!(r_edge.read_bits(5).unwrap(), 0b10110);
        assert!(r_edge.is_eof());
        assert!(matches!(r_edge.read_bit(), Err(NetError::UnexpectedEof(_))));
        assert!(matches!(
            r_edge.read_bits(1),
            Err(NetError::UnexpectedEof(_))
        ));

        // 3. Partial truncation: only 3 bits remain, requesting 4 bits must error and set EOF.
        let mut r_trunc = MsgReader::new(&one_byte);
        assert_eq!(r_trunc.read_bits(5).unwrap(), 0b1_0101);
        assert!(matches!(
            r_trunc.read_bits(4),
            Err(NetError::UnexpectedEof(_))
        ));
        assert!(r_trunc.is_eof());

        // 4. OOB reader rejects `read_bit` with InvalidBitCount(1), matching `read_bits(1)`.
        let mut oob = MsgReader::new_oob(&raw_bytes);
        assert!(matches!(oob.read_bit(), Err(NetError::InvalidBitCount(1))));
        assert!(matches!(
            oob.read_bits(1),
            Err(NetError::InvalidBitCount(1))
        ));
    }

    #[test]
    fn read_data_into_matches_read_data_and_reports_truncation() {
        let payload = [0xDEu8, 0xAD, 0xBE, 0xEF, 0x12, 0x34, 0x56];
        let mut w = MsgWriter::new(64);
        w.write_bit(true).unwrap();
        w.write_data(&payload).unwrap();
        let wire = w.into_bytes();

        let mut r_vec = MsgReader::new(&wire);
        assert!(r_vec.read_bit().unwrap());
        let expected = r_vec.read_data(payload.len()).unwrap();

        let mut r_buf = MsgReader::new(&wire);
        assert!(r_buf.read_bit().unwrap());
        let mut dst = [0u8; 7];
        r_buf.read_data_into(&mut dst).unwrap();
        assert_eq!(dst.as_slice(), expected.as_slice());
        assert_eq!(dst, payload);

        // Truncated buffer returns UnexpectedEof.
        let mut r_short = MsgReader::new(&wire[..wire.len() - 2]);
        let _ = r_short.read_bit().unwrap();
        let mut short_dst = [0u8; 7];
        assert!(matches!(
            r_short.read_data_into(&mut short_dst),
            Err(NetError::UnexpectedEof(_))
        ));
    }
}
