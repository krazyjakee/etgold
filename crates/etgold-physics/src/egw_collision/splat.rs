//! Compact binary `ESL1` dominant splat-layer grid for per-layer terrain `SURF_*` queries.

/// Magic header bytes for compact binary ETGold Splat Layer (`ESL1`) per-cell dominant-layer
/// grids (`4` magic + `u32` width + `u32` height + `width * height` `u8` layer indices).
pub const ESL_MAGIC: [u8; 4] = *b"ESL1";

/// Fixed byte length of the `ESL1` binary header (`4 + 4 + 4 = 12` bytes).
const ESL_HEADER_BYTES: usize = 12;

/// Maximum width or height (in cells) stored by [`EgwTileSplatLayers`].
pub const MAX_SPLAT_LAYER_DIM: u32 = 1024;

/// Maximum input RGBA splat dimension accepted before rejecting untrusted buffers.
const MAX_INPUT_SPLAT_RGBA_DIM: u32 = 16_384;

/// Compact row-major grid of dominant terrain splat layer indices (`0..=3`) for O(1)
/// per-cell `SURF_*` surface-flag lookups on an [`etgold_bsp::EgwHeightfieldTile`].
///
/// Row `0` corresponds to tile UV `v = 0.0` (`origin_xy[1]`), matching `EHF1` heightfield
/// tiles and `.egw` splat textures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgwTileSplatLayers {
    /// Grid width in cells (`1..=MAX_SPLAT_LAYER_DIM`).
    pub width: u32,
    /// Grid height in cells (`1..=MAX_SPLAT_LAYER_DIM`).
    pub height: u32,
    /// Row-major (`y * width + x`) dominant splat layer index (`0..=3`).
    pub dominant_layer: Vec<u8>,
}

impl EgwTileSplatLayers {
    /// Validate and construct from an existing row-major dominant-layer grid.
    #[must_use]
    pub fn from_dominant_layers(width: u32, height: u32, dominant_layer: Vec<u8>) -> Option<Self> {
        if !(1..=MAX_SPLAT_LAYER_DIM).contains(&width)
            || !(1..=MAX_SPLAT_LAYER_DIM).contains(&height)
        {
            return None;
        }
        let expected = (width as usize).checked_mul(height as usize)?;
        if dominant_layer.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            dominant_layer,
        })
    }

    /// Extract dominant splat layers from a linear `Rgba8` splat image buffer (`R, G, B, A` =
    /// layers `0..=3`), downsampling cleanly if either dimension exceeds [`MAX_SPLAT_LAYER_DIM`].
    #[must_use]
    pub fn from_rgba(width: u32, height: u32, rgba: &[u8], active_layers: usize) -> Option<Self> {
        Self::from_rgba_downsampled(width, height, rgba, active_layers, MAX_SPLAT_LAYER_DIM)
    }

    /// Extract dominant splat layers from a linear `Rgba8` splat image buffer, box-downsampling to
    /// at most `max_dim × max_dim` cells (`1..=MAX_SPLAT_LAYER_DIM`).
    #[must_use]
    pub fn from_rgba_downsampled(
        width: u32,
        height: u32,
        rgba: &[u8],
        active_layers: usize,
        max_dim: u32,
    ) -> Option<Self> {
        if width == 0
            || height == 0
            || width > MAX_INPUT_SPLAT_RGBA_DIM
            || height > MAX_INPUT_SPLAT_RGBA_DIM
        {
            return None;
        }
        let src_w = width as usize;
        let src_h = height as usize;
        let expected_bytes = src_w.checked_mul(src_h)?.checked_mul(4)?;
        if rgba.len() != expected_bytes {
            return None;
        }

        let cap = max_dim.clamp(1, MAX_SPLAT_LAYER_DIM);
        let out_w = width.min(cap);
        let out_h = height.min(cap);
        let channels = active_layers.clamp(1, 4);

        if out_w == width && out_h == height {
            let mut dominant_layer = Vec::with_capacity(src_w * src_h);
            for px in rgba.as_chunks::<4>().0 {
                let mut best_c = 0_u8;
                let mut best_val = px[0];
                for (c, &val) in px.iter().enumerate().take(channels).skip(1) {
                    if val > best_val {
                        best_val = val;
                        best_c = c as u8;
                    }
                }
                dominant_layer.push(best_c);
            }
            return Some(Self {
                width: out_w,
                height: out_h,
                dominant_layer,
            });
        }

        let out_w_usize = out_w as usize;
        let out_h_usize = out_h as usize;
        let mut dominant_layer = Vec::with_capacity(out_w_usize * out_h_usize);
        for oy in 0..out_h_usize {
            let y0 = (oy as u64 * u64::from(height) / u64::from(out_h)) as usize;
            let y1 = (((oy as u64 + 1) * u64::from(height) / u64::from(out_h)) as usize)
                .max(y0 + 1)
                .min(src_h);
            for ox in 0..out_w_usize {
                let x0 = (ox as u64 * u64::from(width) / u64::from(out_w)) as usize;
                let x1 = (((ox as u64 + 1) * u64::from(width) / u64::from(out_w)) as usize)
                    .max(x0 + 1)
                    .min(src_w);
                let mut sums = [0_u64; 4];
                for sy in y0..y1 {
                    let row_base = sy * src_w;
                    for sx in x0..x1 {
                        let base = (row_base + sx) * 4;
                        let px = &rgba[base..base + channels];
                        for (sum, &val) in sums.iter_mut().zip(px) {
                            *sum += u64::from(val);
                        }
                    }
                }
                let mut best_c = 0_u8;
                let mut best_val = sums[0];
                for (c, &val) in sums.iter().enumerate().take(channels).skip(1) {
                    if val > best_val {
                        best_val = val;
                        best_c = c as u8;
                    }
                }
                dominant_layer.push(best_c);
            }
        }

        Some(Self {
            width: out_w,
            height: out_h,
            dominant_layer,
        })
    }

    /// Encode this dominant-layer grid into the compact binary `ESL1` sidecar format.
    #[must_use]
    pub fn encode_esl(&self) -> Vec<u8> {
        let cap = ESL_HEADER_BYTES.saturating_add(self.dominant_layer.len());
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(&ESL_MAGIC);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.dominant_layer);
        out
    }

    /// Decode and validate a compact binary `ESL1` sidecar payload without panicking or OOM.
    #[must_use]
    pub fn decode_esl(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < ESL_HEADER_BYTES || bytes[0..4] != ESL_MAGIC {
            return None;
        }
        let width = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let height = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if !(1..=MAX_SPLAT_LAYER_DIM).contains(&width)
            || !(1..=MAX_SPLAT_LAYER_DIM).contains(&height)
        {
            return None;
        }
        let payload_len = (width as usize).checked_mul(height as usize)?;
        let expected_len = ESL_HEADER_BYTES.checked_add(payload_len)?;
        if bytes.len() != expected_len {
            return None;
        }
        Some(Self {
            width,
            height,
            dominant_layer: bytes[ESL_HEADER_BYTES..expected_len].to_vec(),
        })
    }

    /// O(1) lookup of the dominant splat layer index at normalized tile UV `(u, v)` in `[0, 1]`.
    #[inline]
    #[must_use]
    pub fn layer_at_uv(&self, u: f32, v: f32) -> u8 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.dominant_layer.len() < w.saturating_mul(h) {
            return 0;
        }
        let u = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let x = ((u * w as f32).floor() as usize).min(w - 1);
        let y = ((v * h as f32).floor() as usize).min(h - 1);
        self.dominant_layer[y * w + x]
    }
}
