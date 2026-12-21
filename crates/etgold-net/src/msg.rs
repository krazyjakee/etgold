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
            // Pad by +8 sentinel bytes beyond `maxsize` so `StaticHuffCodec::offset_transmit`
            // can perform a single 64-bit little-endian write without tail bounds checks while
            // `max_bits`/`maxsize` guards preserve exact overflow behavior.
            data: vec![0u8; maxsize.saturating_add(8)],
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

    /// Write `count` consecutive zero bits (`0`) in bitstream mode.
    ///
    /// Bit- and overflow-identical to calling [`Self::write_bit`]`(false)` `count` times,
    /// avoiding per-bit branches on long runs of unchanged delta fields.
    #[inline]
    pub fn write_zero_bits(&mut self, count: usize) -> Result<(), NetError> {
        if count == 0 {
            return Ok(());
        }
        if self.overflowed {
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(1));
        }
        let pos = self.bit;
        let max_bits = self.maxsize << 3;
        let end = pos.saturating_add(count);
        if end >= max_bits {
            self.overflowed = true;
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        let start_byte = pos >> 3;
        let start_bit = pos & 7;
        let end_byte = end >> 3;
        if start_bit == 0 {
            self.data[start_byte..=end_byte].fill(0);
        } else {
            self.data[start_byte] &= (1u8 << start_bit) - 1;
            if end_byte > start_byte {
                self.data[start_byte + 1..=end_byte].fill(0);
            }
        }
        self.bit = end;
        self.cursize = end_byte + 1;
        Ok(())
    }

    /// Write a single Huffman-coded byte in bitstream mode (`MSG_WriteBits(msg, byte, 8)`).
    ///
    /// Bit-identical to `write_byte(byte)` in bitstream mode without width validation, OOB
    /// dispatch, or low-bit packing overhead on hot delta-compression paths.
    #[inline]
    pub fn write_byte_huff(&mut self, byte: u8) -> Result<(), NetError> {
        if self.overflowed {
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(8));
        }
        let max_bits = self.maxsize << 3;
        if self
            .huff
            .offset_transmit(byte, &mut self.data, &mut self.bit, max_bits)
            .is_err()
            || self.bit >= max_bits
        {
            self.overflowed = true;
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        if (self.bit & 7) == 0 && (self.bit >> 3) < self.data.len() {
            self.data[self.bit >> 3] = 0;
        }
        self.cursize = (self.bit >> 3) + 1;
        Ok(())
    }

    /// Bitstream-only `write_bits` fast path for statically validated netfield widths (`-31..=32`).
    #[inline]
    pub(crate) fn write_bits_bitstream(&mut self, value: i32, bits: i32) -> Result<(), NetError> {
        debug_assert!((-31..=32).contains(&bits));
        if self.overflowed {
            return Err(NetError::BufferOverflow { max: self.maxsize });
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(bits));
        }
        let width: usize = if bits == 0 {
            32
        } else if bits < 0 {
            (-bits) as usize
        } else {
            bits as usize
        };
        self.write_bits_bitstream_width(value, width)
    }

    #[inline]
    fn write_bits_bitstream_width(&mut self, value: i32, mut width: usize) -> Result<(), NetError> {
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

        let width: usize = if bits == 0 {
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

        self.write_bits_bitstream_width(value, width)
    }

    /// Write an unsigned 8-bit byte (`MSG_WriteByte`).
    #[inline]
    pub fn write_byte(&mut self, b: u8) -> Result<(), NetError> {
        if !self.oob {
            self.write_byte_huff(b)
        } else {
            self.write_bits(i32::from(b), 8)
        }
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
    /// loop overhead on hot delta-decompression paths.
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

    /// Scan up to `max_count` bitstream bits for the next `1` bit using a 64-bit window and
    /// `trailing_zeros()`.
    ///
    /// - If a `1` bit is found at offset `k < max_count`, consumes all `k + 1` bits (the `k`
    ///   leading zero bits plus the `1` bit) and returns `Ok(Some(k))`.
    /// - If all `max_count` bits are `0`, consumes them and returns `Ok(None)`.
    /// - Preserves exact `bit`, `readcount`, and EOF/OOB error behavior of calling
    ///   [`Self::read_bit`] in a loop.
    #[inline]
    pub(crate) fn scan_next_one_bit(
        &mut self,
        max_count: usize,
    ) -> Result<Option<usize>, NetError> {
        if max_count == 0 {
            return Ok(None);
        }
        if self.readcount > self.data.len() {
            return Err(NetError::UnexpectedEof("read past end of message"));
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(1));
        }
        let total_bits = self.data.len() << 3;
        let mut pos = self.bit;
        let mut scanned = 0usize;

        while scanned < max_count {
            if pos >= total_bits {
                self.bit = pos;
                self.readcount = self.data.len() + 1;
                return Err(NetError::UnexpectedEof("bitstream raw bits past EOF"));
            }
            let rem_wanted = max_count - scanned;
            let rem_avail = total_bits - pos;
            let byte_idx = pos >> 3;
            let bit_idx = pos & 7;

            let (window, window_bits) = if byte_idx + 8 <= self.data.len() {
                let raw = u64::from_le_bytes([
                    self.data[byte_idx],
                    self.data[byte_idx + 1],
                    self.data[byte_idx + 2],
                    self.data[byte_idx + 3],
                    self.data[byte_idx + 4],
                    self.data[byte_idx + 5],
                    self.data[byte_idx + 6],
                    self.data[byte_idx + 7],
                ]);
                (raw >> bit_idx, 64 - bit_idx)
            } else {
                let rem_bytes = self.data.len() - byte_idx;
                let mut buf = [0u8; 8];
                buf[..rem_bytes].copy_from_slice(&self.data[byte_idx..]);
                (u64::from_le_bytes(buf) >> bit_idx, rem_avail)
            };

            let step = rem_wanted.min(rem_avail).min(window_bits);
            let masked = if step == 64 {
                window
            } else {
                window & ((1u64 << step) - 1)
            };

            if masked != 0 {
                let zeros = masked.trailing_zeros() as usize;
                let end = pos + zeros + 1;
                self.bit = end;
                self.readcount = (end >> 3) + 1;
                return Ok(Some(scanned + zeros));
            }

            pos += step;
            scanned += step;
        }

        self.bit = pos;
        self.readcount = (pos >> 3) + 1;
        Ok(None)
    }

    /// Read a single Huffman-coded byte in bitstream mode (`MSG_ReadBits(msg, 8)`).
    ///
    /// Bit- and error-identical to `read_byte()` in bitstream mode without width validation, OOB
    /// dispatch, signedness checks, or raw-bit loop overhead.
    #[inline]
    pub fn read_byte_huff(&mut self) -> Result<u8, NetError> {
        if self.readcount > self.data.len() {
            return Err(NetError::UnexpectedEof("read past end of message"));
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(8));
        }
        let max_bits = self.data.len() << 3;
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
        self.readcount = (self.bit >> 3) + 1;
        Ok(sym)
    }

    /// Bitstream-only `read_bits` fast path for statically validated netfield widths (`-31..=32`).
    #[inline]
    pub(crate) fn read_bits_bitstream(&mut self, bits: i32) -> Result<i32, NetError> {
        debug_assert!((-31..=32).contains(&bits));
        if self.readcount > self.data.len() {
            return Err(NetError::UnexpectedEof("read past end of message"));
        }
        if self.oob {
            return Err(NetError::InvalidBitCount(bits));
        }
        let (orig_width, signed) = if bits == 0 {
            (32usize, false)
        } else if bits < 0 {
            ((-bits) as usize, true)
        } else {
            (bits as usize, false)
        };
        self.read_bits_bitstream_width(orig_width, signed)
    }

    #[inline]
    fn read_bits_bitstream_width(
        &mut self,
        orig_width: usize,
        signed: bool,
    ) -> Result<i32, NetError> {
        let mut value: u32 = 0;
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
            // mask instead of looping bit-by-bit.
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

        if signed && orig_width > 0 && orig_width < 32 {
            let sign_bit = 1u32 << (orig_width - 1);
            if (value & sign_bit) != 0 {
                value |= !((1u32 << orig_width) - 1);
            }
        }

        Ok(value as i32)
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

        if !self.oob {
            return self.read_bits_bitstream_width(orig_width, signed);
        }

        let byte_len = orig_width >> 3;
        if self.readcount + byte_len > self.data.len() {
            self.readcount = self.data.len() + 1;
            return Err(NetError::UnexpectedEof("OOB read past end of buffer"));
        }
        let mut value: u32 = match orig_width {
            8 => {
                let v = u32::from(self.data[self.readcount]);
                self.readcount += 1;
                self.bit += 8;
                v
            }
            16 => {
                let v =
                    u16::from_le_bytes([self.data[self.readcount], self.data[self.readcount + 1]]);
                self.readcount += 2;
                self.bit += 16;
                u32::from(v)
            }
            32 => {
                let v = u32::from_le_bytes([
                    self.data[self.readcount],
                    self.data[self.readcount + 1],
                    self.data[self.readcount + 2],
                    self.data[self.readcount + 3],
                ]);
                self.readcount += 4;
                self.bit += 32;
                v
            }
            _ => return Err(NetError::InvalidBitCount(bits)),
        };

        if signed && orig_width > 0 && orig_width < 32 {
            let sign_bit = 1u32 << (orig_width - 1);
            if (value & sign_bit) != 0 {
                value |= !((1u32 << orig_width) - 1);
            }
        }

        Ok(value as i32)
    }

    /// Read an unsigned 8-bit byte (`MSG_ReadByte`).
    #[inline]
    pub fn read_byte(&mut self) -> Result<u8, NetError> {
        if !self.oob {
            self.read_byte_huff()
        } else {
            Ok(self.read_bits(8)? as u8)
        }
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

/// Truncates a reliable command string to the Protocol 84 wire limit (`MAX_STRING_CHARS - 1`
/// bytes, stopping at any embedded NUL) so the sender's ring-buffer entry matches what
/// [`MsgWriter::write_string`] puts on the wire and Netchan XOR cipher keys never diverge.
#[must_use]
pub fn truncate_reliable_command(mut cmd: String) -> String {
    if let Some(nul) = cmd.find('\0') {
        cmd.truncate(nul);
    }
    let max_len = MAX_STRING_CHARS - 1;
    if cmd.len() > max_len {
        let mut end = max_len;
        while end > 0 && !cmd.is_char_boundary(end) {
            end -= 1;
        }
        cmd.truncate(end);
    }
    cmd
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
mod tests;
