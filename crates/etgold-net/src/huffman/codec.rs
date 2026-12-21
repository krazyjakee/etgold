//! [`StaticHuffCodec`]: lookup tables baked from the fixed Protocol 84 message tree, encoding
//! and decoding bit-identically to [`HuffTree::offset_transmit`] / [`HuffTree::offset_receive`].

use std::sync::OnceLock;

use super::{HMAX, HuffTree, INTERNAL_NODE, msg_huffman};
use crate::error::NetError;

/// Root lookup table bit width for [`StaticHuffCodec`] decoding (`10` bits = 1024 entries).
const DECODE_LUT_BITS: usize = 10;
const DECODE_LUT_SIZE: usize = 1 << DECODE_LUT_BITS;
const DECODE_LUT_MASK: u32 = (DECODE_LUT_SIZE as u32) - 1;
/// High bit marking a leaf symbol inside [`StaticHuffCodec::children`].
const LEAF_FLAG: u16 = 0x8000;
/// Sentinel marking a missing/illegal child link in [`StaticHuffCodec`].
const INVALID_NODE: u16 = 0xFFFF;

/// Pre-baked static Huffman encoder/decoder tables compiled from a fixed [`HuffTree`] (such as
/// [`msg_huffman`]).
///
/// - Encoding uses a direct 256-entry `(lsb_first_bits, bit_len)` table (zero stack array, zero
///   parent-pointer chasing).
/// - Decoding uses a 10-bit root lookup table (`1024` entries, ~4 KiB L1-resident, resolving 255
///   of 256 Protocol 84 symbols in a single table hit) with a compact `[u16; 2]` child-table
///   fallback for codes longer than 10 bits.
#[derive(Debug, Clone)]
pub struct StaticHuffCodec {
    encode: [(u32, u8); HMAX],
    /// `(value, bit_len)`:
    /// - `bit_len > 0`: decoded leaf symbol `value` (0..=255, or `NYT = 256`) of length `bit_len`.
    /// - `bit_len == 0`: internal node index `value` in [`Self::children`] after consuming 10 bits
    ///   (or [`INVALID_NODE`] on an illegal prefix).
    decode_lut: [(u16, u8); DECODE_LUT_SIZE],
    /// Compact internal-node child links `[left, right]`:
    /// - `entry & LEAF_FLAG != 0` => leaf symbol `entry & !LEAF_FLAG`.
    /// - `entry == INVALID_NODE` => missing child.
    /// - otherwise => child internal node index in `self.children`.
    children: Box<[[u16; 2]]>,
}

impl StaticHuffCodec {
    /// Bake static lookup tables from a pre-seeded [`HuffTree`].
    #[must_use]
    pub fn from_tree(tree: &HuffTree) -> Self {
        let mut encode = [(0u32, 0u8); HMAX];
        for (sym, slot) in encode.iter_mut().enumerate() {
            if let Some(code) = tree.symbol_code(sym as u8) {
                assert!(
                    code.len() <= 32,
                    "static Huffman code length {} exceeds 32 bits for symbol {sym}",
                    code.len()
                );
                let mut bits = 0u32;
                for (i, &bit) in code.iter().enumerate() {
                    bits |= u32::from(bit & 1) << i;
                }
                *slot = (bits, code.len() as u8);
            }
        }

        // Assign compact indices `0..num_internal` to every internal node in `tree`.
        let mut remap = vec![INVALID_NODE; tree.nodes.len()];
        let mut internal_orig = Vec::new();
        for (idx, node) in tree.nodes.iter().enumerate() {
            if node.symbol == INTERNAL_NODE {
                let compact = internal_orig.len();
                assert!(compact < usize::from(LEAF_FLAG));
                remap[idx] = compact as u16;
                internal_orig.push(idx);
            }
        }

        let mut children = Vec::with_capacity(internal_orig.len());
        for &orig_idx in &internal_orig {
            let node = &tree.nodes[orig_idx];
            let map_child = |child: Option<usize>| -> u16 {
                let Some(c) = child else {
                    return INVALID_NODE;
                };
                let sym = tree.nodes[c].symbol;
                if sym == INTERNAL_NODE {
                    remap[c]
                } else {
                    LEAF_FLAG | (sym as u16)
                }
            };
            children.push([map_child(node.left), map_child(node.right)]);
        }

        // Populate the 10-bit root lookup table.
        let mut decode_lut = [(INVALID_NODE, 0u8); DECODE_LUT_SIZE];
        for (pattern, entry) in decode_lut.iter_mut().enumerate() {
            let mut cur = tree.tree;
            let mut resolved = false;
            for step in 0..DECODE_LUT_BITS {
                let sym = tree.nodes[cur].symbol;
                if sym != INTERNAL_NODE {
                    *entry = (sym as u16, step as u8);
                    resolved = true;
                    break;
                }
                let bit = (pattern >> step) & 1;
                let next = if bit != 0 {
                    tree.nodes[cur].right
                } else {
                    tree.nodes[cur].left
                };
                match next {
                    Some(child) => cur = child,
                    None => {
                        *entry = (INVALID_NODE, 0);
                        resolved = true;
                        break;
                    }
                }
            }
            if !resolved {
                let sym = tree.nodes[cur].symbol;
                if sym != INTERNAL_NODE {
                    *entry = (sym as u16, DECODE_LUT_BITS as u8);
                } else {
                    *entry = (remap[cur], 0);
                }
            }
        }

        Self {
            encode,
            decode_lut,
            children: children.into_boxed_slice(),
        }
    }

    /// Encoded bit length for symbol `ch` in this static Huffman table.
    #[inline]
    #[must_use]
    pub const fn bit_len(&self, ch: u8) -> usize {
        self.encode[ch as usize].1 as usize
    }

    /// Transmit symbol `ch` into `out` at bit cursor `*offset`, producing bit-for-bit identical
    /// output to [`HuffTree::offset_transmit`].
    #[inline]
    pub fn offset_transmit(
        &self,
        ch: u8,
        out: &mut [u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<(), NetError> {
        let (code_bits, bit_len) = self.encode[usize::from(ch)];
        let len = usize::from(bit_len);
        if len == 0 {
            return Err(NetError::Huffman("symbol missing from Huffman tree"));
        }

        let pos = *offset;
        let end = pos + len;
        if end > max_bits {
            *offset = max_bits + 1;
            return Err(NetError::BufferOverflow { max: max_bits >> 3 });
        }

        let byte_idx = pos >> 3;
        let bit_idx = pos & 7;
        let shifted = u64::from(code_bits) << bit_idx;

        if byte_idx + 8 <= out.len() {
            // Fast 64-bit little-endian write (always taken by `MsgWriter`, whose buffer has +8
            // sentinel bytes beyond `maxsize`): preserves only bits `0..bit_idx` of `out[byte_idx]`
            // and zeroes all trailing bits up to byte `byte_idx + 7`.
            let low_mask = (1u64 << bit_idx) - 1;
            let word = (u64::from(out[byte_idx]) & low_mask) | shifted;
            out[byte_idx..byte_idx + 8].copy_from_slice(&word.to_le_bytes());
        } else {
            let total_bits = bit_idx + len;
            // First byte: overwrite if starting at bit 0 (zeroing stale upper bits), else OR.
            if bit_idx == 0 {
                out[byte_idx] = shifted as u8;
            } else {
                out[byte_idx] |= shifted as u8;
            }

            // Subsequent bytes always begin at bit 0, so overwrite cleanly.
            let mut shift = 8usize;
            let mut idx = byte_idx + 1;
            while shift < total_bits {
                out[idx] = (shifted >> shift) as u8;
                shift += 8;
                idx += 1;
            }
        }

        *offset = end;
        Ok(())
    }

    /// Decode a symbol from `input` at bit cursor `*offset`, producing bit-for-bit identical
    /// results and overflow signaling to [`HuffTree::offset_receive`].
    #[inline]
    pub fn offset_receive(
        &self,
        input: &[u8],
        offset: &mut usize,
        max_bits: usize,
    ) -> Result<Option<u8>, NetError> {
        let pos = *offset;
        if pos >= max_bits {
            *offset = max_bits + 1;
            return Ok(None);
        }
        let rem = max_bits - pos;

        // 10 bits starting at `bit_idx` in `0..=7` span up to 3 consecutive bytes; load 4 bytes
        // into a `u32` on the fast path so the >10-bit fallback also has bits ready in register.
        let byte_idx = pos >> 3;
        let bit_idx = pos & 7;
        let raw_u32 = if byte_idx + 4 <= input.len() {
            u32::from_le_bytes([
                input[byte_idx],
                input[byte_idx + 1],
                input[byte_idx + 2],
                input[byte_idx + 3],
            ])
        } else {
            let mut v = u32::from(input[byte_idx]);
            if byte_idx + 1 < input.len() {
                v |= u32::from(input[byte_idx + 1]) << 8;
                if byte_idx + 2 < input.len() {
                    v |= u32::from(input[byte_idx + 2]) << 16;
                }
            }
            v
        };
        let bits_window = raw_u32 >> bit_idx;
        let peek = (bits_window & DECODE_LUT_MASK) as usize;
        let (val, len) = self.decode_lut[peek];

        if len > 0 {
            let bit_len = usize::from(len);
            if bit_len > rem {
                *offset = max_bits + 1;
                return Ok(None);
            }
            *offset = pos + bit_len;
            let sym = usize::from(val);
            if sym >= HMAX {
                return Err(NetError::Huffman("unexpected NYT symbol in static receive"));
            }
            return Ok(Some(sym as u8));
        }

        if val == INVALID_NODE {
            return Err(NetError::Huffman("illegal Huffman tree traversal"));
        }
        if rem <= DECODE_LUT_BITS {
            *offset = max_bits + 1;
            return Ok(None);
        }

        let mut cur_bit = pos + DECODE_LUT_BITS;
        let mut cur = usize::from(val);
        let mut buf = bits_window >> DECODE_LUT_BITS;
        let mut avail = (32 - bit_idx - DECODE_LUT_BITS).min(max_bits - cur_bit);
        loop {
            if cur_bit >= max_bits {
                *offset = max_bits + 1;
                return Ok(None);
            }
            if avail == 0 {
                let b_idx = cur_bit >> 3;
                let b_off = cur_bit & 7;
                let word = if b_idx + 4 <= input.len() {
                    u32::from_le_bytes([
                        input[b_idx],
                        input[b_idx + 1],
                        input[b_idx + 2],
                        input[b_idx + 3],
                    ])
                } else {
                    let mut v = u32::from(input[b_idx]);
                    if b_idx + 1 < input.len() {
                        v |= u32::from(input[b_idx + 1]) << 8;
                        if b_idx + 2 < input.len() {
                            v |= u32::from(input[b_idx + 2]) << 16;
                        }
                    }
                    v
                };
                buf = word >> b_off;
                avail = (32 - b_off).min(max_bits - cur_bit);
            }
            let bit = (buf & 1) as usize;
            buf >>= 1;
            avail -= 1;
            cur_bit += 1;
            let next = self.children[cur][bit];
            if next == INVALID_NODE {
                *offset = cur_bit;
                return Err(NetError::Huffman("illegal Huffman tree traversal"));
            }
            if (next & LEAF_FLAG) != 0 {
                *offset = cur_bit;
                let sym = usize::from(next & !LEAF_FLAG);
                if sym >= HMAX {
                    return Err(NetError::Huffman("unexpected NYT symbol in static receive"));
                }
                return Ok(Some(sym as u8));
            }
            cur = usize::from(next);
        }
    }
}

/// Shared lazily-initialized baked static Protocol 84 [`StaticHuffCodec`] built from
/// [`msg_huffman`].
#[must_use]
pub fn msg_huffman_codec() -> &'static StaticHuffCodec {
    static MSG_HUFF_CODEC: OnceLock<StaticHuffCodec> = OnceLock::new();
    MSG_HUFF_CODEC.get_or_init(|| StaticHuffCodec::from_tree(msg_huffman()))
}
