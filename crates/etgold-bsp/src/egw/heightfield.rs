use etgold_vfs::Vfs;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use super::manifest::{EgwError, EgwHeightfieldTile, MAX_EGW_TILE_RESOLUTION};
use super::read_u32_le;
use super::validation::is_valid_coord;

/// Magic header bytes for binary 16-bit ETGold Heightfield (`EHF1`) tile files.
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"EHF1"`
/// - `[4..8]`: `u32` width (`2..=MAX_EGW_TILE_RESOLUTION`)
/// - `[8..12]`: `u32` height (`2..=MAX_EGW_TILE_RESOLUTION`)
/// - `[12..16]`: `f32` `min_z`
/// - `[16..20]`: `f32` `max_z`
/// - `[20..]`: `width * height` little-endian `u16` normalized height samples
pub const EHF_MAGIC: [u8; 4] = *b"EHF1";

/// Fixed byte length of the `EHF1` binary header (`4 + 4 + 4 + 4 + 4 = 20` bytes).
const EHF_HEADER_BYTES: usize = 20;

/// Magic header bytes for binary ETGold Cutout Mask (`ECM1`) heightfield tile sidecars.
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"ECM1"`
/// - `[4..8]`: `u32` version (`1`)
/// - `[8..12]`: `u32` `cells_x` (`1..=MAX_EGW_CUTOUT_CELLS_DIM`)
/// - `[12..16]`: `u32` `cells_y` (`1..=MAX_EGW_CUTOUT_CELLS_DIM`)
/// - `[16..]`: `(cells_x * cells_y).div_ceil(8)` bit-packed LSB-first mask bytes (`1` = cutout)
pub const ECM_MAGIC: [u8; 4] = *b"ECM1";

/// Supported `ECM1` binary cutout mask version.
pub const ECM_VERSION: u32 = 1;

/// Maximum cutout cell dimension along X or Y (`MAX_EGW_TILE_RESOLUTION - 1`).
pub const MAX_EGW_CUTOUT_CELLS_DIM: u32 = MAX_EGW_TILE_RESOLUTION - 1;

const ECM_HEADER_BYTES: usize = 16;

/// Compact bit-packed per-tile heightfield cutout mask (`ECM1`) for punching underground bunker
/// and tunnel entrances cleanly through terrain rendering and collision.
///
/// Bit `1` marks a punched-out hole cell; bit `0` marks a solid terrain cell. Stored beside a
/// tile's `EHF1` payload at [`Self::vfs_path_for_tile`] (`maps/<map>/tile_<i>.ecm1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgwHeightfieldCutoutMask {
    cells_x: u32,
    cells_y: u32,
    bits: Vec<u8>,
}

impl EgwHeightfieldCutoutMask {
    /// Allocate an all-solid (zero cutout holes) mask for `(cells_x, cells_y)` terrain cells.
    pub fn new(cells_x: u32, cells_y: u32) -> Result<Self, EgwError> {
        let byte_len = validated_ecm_bit_bytes(cells_x, cells_y)?;
        Ok(Self {
            cells_x,
            cells_y,
            bits: vec![0u8; byte_len],
        })
    }

    /// Derive the canonical companion `.ecm1` VFS path for a tile's `height_path`
    /// (e.g. `"maps/valley/tile_0.ehf"` -> `"maps/valley/tile_0.ecm1"`).
    #[must_use]
    pub fn vfs_path_for_tile(height_path: &str) -> String {
        let trimmed = height_path.trim().replace('\\', "/");
        let bytes = trimmed.as_bytes();
        let stem = if bytes.len() >= 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".ehf") {
            &trimmed[..trimmed.len() - 4]
        } else {
            &trimmed
        };
        format!("{stem}.ecm1")
    }

    /// Load the optional `.ecm1` companion mask for `tile` from `vfs`: `None` when no sidecar
    /// exists, `Some(Err)` when present but malformed.
    pub fn load_for_tile_from_vfs(
        vfs: &Vfs,
        tile: &EgwHeightfieldTile,
    ) -> Option<Result<Self, EgwError>> {
        let path = Self::vfs_path_for_tile(&tile.height_path);
        if !vfs.exists(&path) {
            return None;
        }
        Some(
            vfs.read_bytes(&path)
                .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))
                .and_then(|bytes| Self::decode_ecm1(&bytes)),
        )
    }

    /// Number of terrain cells along X.
    #[inline]
    #[must_use]
    pub const fn cells_x(&self) -> u32 {
        self.cells_x
    }

    /// Number of terrain cells along Y.
    #[inline]
    #[must_use]
    pub const fn cells_y(&self) -> u32 {
        self.cells_y
    }

    /// Returns `true` when cell `(cx, cy)` is punched out (`false` for out-of-bounds indices).
    #[inline]
    #[must_use]
    pub fn is_cell_cutout(&self, cx: u32, cy: u32) -> bool {
        if cx >= self.cells_x || cy >= self.cells_y {
            return false;
        }
        let bit_idx = (cy as usize) * (self.cells_x as usize) + (cx as usize);
        (self.bits[bit_idx >> 3] & (1u8 << (bit_idx & 7))) != 0
    }

    /// Mark cell `(cx, cy)` as punched (`true`) or solid (`false`); ignores out-of-bounds cells.
    #[inline]
    pub fn set_cell_cutout(&mut self, cx: u32, cy: u32, cutout: bool) {
        if cx >= self.cells_x || cy >= self.cells_y {
            return;
        }
        let bit_idx = (cy as usize) * (self.cells_x as usize) + (cx as usize);
        let byte = &mut self.bits[bit_idx >> 3];
        let bit = 1u8 << (bit_idx & 7);
        if cutout {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
    }

    /// Number of cells marked as punched cutouts.
    #[must_use]
    pub fn cutout_cell_count(&self) -> usize {
        self.bits.iter().map(|&b| b.count_ones() as usize).sum()
    }

    /// Returns `true` when zero cells are punched out.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bits.iter().all(|&b| b == 0)
    }

    /// Encode this mask into the compact binary `ECM1` format.
    #[must_use]
    pub fn encode_ecm1(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ECM_HEADER_BYTES + self.bits.len());
        out.extend_from_slice(&ECM_MAGIC);
        out.extend_from_slice(&ECM_VERSION.to_le_bytes());
        out.extend_from_slice(&self.cells_x.to_le_bytes());
        out.extend_from_slice(&self.cells_y.to_le_bytes());
        out.extend_from_slice(&self.bits);
        out
    }

    /// Decode and strictly validate a binary `ECM1` cutout mask without panicking or OOM.
    pub fn decode_ecm1(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() < ECM_HEADER_BYTES {
            return Err(EgwError::InvalidHeightfield(format!(
                "truncated ECM1 header: expected at least {ECM_HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes[0..4] != ECM_MAGIC {
            return Err(EgwError::InvalidHeightfield(
                "invalid ECM1 magic bytes".to_owned(),
            ));
        }
        let version = read_u32_le(bytes, 4);
        if version != ECM_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let cells_x = read_u32_le(bytes, 8);
        let cells_y = read_u32_le(bytes, 12);
        let expected_bit_bytes = validated_ecm_bit_bytes(cells_x, cells_y)?;
        let expected_len = ECM_HEADER_BYTES
            .checked_add(expected_bit_bytes)
            .ok_or_else(|| EgwError::LimitExceeded("ECM1 payload length overflow".to_owned()))?;
        if bytes.len() != expected_len {
            return Err(EgwError::InvalidHeightfield(format!(
                "ECM1 payload size mismatch: expected {expected_len} bytes, got {}",
                bytes.len()
            )));
        }

        let mut bits = bytes[ECM_HEADER_BYTES..].to_vec();
        let total_bits = (cells_x as usize) * (cells_y as usize);
        let rem_bits = total_bits & 7;
        if rem_bits != 0
            && let Some(last) = bits.last_mut()
        {
            *last &= (1u8 << rem_bits) - 1;
        }

        Ok(Self {
            cells_x,
            cells_y,
            bits,
        })
    }
}

fn validated_ecm_bit_bytes(cells_x: u32, cells_y: u32) -> Result<usize, EgwError> {
    if cells_x == 0
        || cells_y == 0
        || cells_x > MAX_EGW_CUTOUT_CELLS_DIM
        || cells_y > MAX_EGW_CUTOUT_CELLS_DIM
    {
        return Err(EgwError::InvalidHeightfield(format!(
            "ECM1 cutout dims {cells_x}x{cells_y} outside 1..={MAX_EGW_CUTOUT_CELLS_DIM}"
        )));
    }
    let total_bits = (cells_x as usize)
        .checked_mul(cells_y as usize)
        .ok_or_else(|| EgwError::LimitExceeded("ECM1 cutout bit count overflow".to_owned()))?;
    Ok(total_bits.div_ceil(8))
}

/// Height and upward Z-up normal on the full-resolution terrain triangle under a plant.
/// Like collision and terrain indices, split each cell along v00 -> v11. Callers handle
/// cutouts separately. The callback reads either a decoded tile or a compiler input grid.
pub fn sample_heightfield_surface(
    width: u32,
    height: u32,
    tile_size: f32,
    u: f32,
    v: f32,
    grid_height: impl Fn(usize, usize) -> f32,
) -> Option<(f32, Vec3)> {
    if width < 2
        || height < 2
        || !tile_size.is_finite()
        || tile_size <= 0.0
        || !(0.0..=1.0).contains(&u)
        || !(0.0..=1.0).contains(&v)
    {
        return None;
    }
    let gx = u * (width - 1) as f32;
    let gy = v * (height - 1) as f32;
    let x = (gx as usize).min(width as usize - 2);
    let y = (gy as usize).min(height as usize - 2);
    let tx = gx - x as f32;
    let ty = gy - y as f32;
    let z00 = grid_height(x, y);
    let z11 = grid_height(x + 1, y + 1);
    let (dx, dy) = if tx >= ty {
        let z10 = grid_height(x + 1, y);
        (z10 - z00, z11 - z10)
    } else {
        let z01 = grid_height(x, y + 1);
        (z11 - z01, z01 - z00)
    };
    let z = z00 + tx * dx + ty * dy;
    let normal = Vec3::new(
        -dx * (width - 1) as f32,
        -dy * (height - 1) as f32,
        tile_size,
    );
    Some((z, normal.try_normalize()?))
}

/// Decoded 16-bit heightfield sample grid (`EHF1` binary payload).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EgwHeightfieldTileData {
    /// Number of height samples along the X axis (`2..=MAX_EGW_TILE_RESOLUTION`).
    pub width: u32,
    /// Number of height samples along the Y axis (`2..=MAX_EGW_TILE_RESOLUTION`).
    pub height: u32,
    /// Minimum Z elevation mapped to sample value `0`.
    pub min_z: f32,
    /// Maximum Z elevation mapped to sample value `u16::MAX`.
    pub max_z: f32,
    /// Row-major (`y * width + x`) 16-bit normalized height samples.
    pub samples: Vec<u16>,
}

impl EgwHeightfieldTileData {
    /// Encode this heightfield tile into the binary `EHF1` format.
    #[must_use]
    pub fn encode_ehf(&self) -> Vec<u8> {
        let cap = EHF_HEADER_BYTES.saturating_add(self.samples.len().saturating_mul(2));
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(&EHF_MAGIC);
        out.extend_from_slice(&self.width.to_le_bytes());
        out.extend_from_slice(&self.height.to_le_bytes());
        out.extend_from_slice(&self.min_z.to_le_bytes());
        out.extend_from_slice(&self.max_z.to_le_bytes());
        for &sample in &self.samples {
            out.extend_from_slice(&sample.to_le_bytes());
        }
        out
    }

    /// Decode and strictly validate a binary `EHF1` heightfield payload without panicking or OOM.
    pub fn decode_ehf(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() < EHF_HEADER_BYTES {
            return Err(EgwError::InvalidHeightfield(format!(
                "truncated EHF1 header: expected at least {EHF_HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }

        if bytes[0..4] != EHF_MAGIC {
            return Err(EgwError::InvalidHeightfield(format!(
                "invalid EHF1 magic bytes: {:?}",
                &bytes[0..4]
            )));
        }

        let width = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let height = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let min_z = f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let max_z = f32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);

        if !(2..=MAX_EGW_TILE_RESOLUTION).contains(&width)
            || !(2..=MAX_EGW_TILE_RESOLUTION).contains(&height)
        {
            return Err(EgwError::InvalidHeightfield(format!(
                "invalid EHF1 dimensions {width}x{height} (must be 2..={MAX_EGW_TILE_RESOLUTION})"
            )));
        }

        if !is_valid_coord(min_z) || !is_valid_coord(max_z) || min_z > max_z {
            return Err(EgwError::InvalidHeightfield(format!(
                "invalid EHF1 elevation bounds [{min_z}, {max_z}]"
            )));
        }

        let sample_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or_else(|| EgwError::InvalidHeightfield("EHF1 sample count overflow".to_owned()))?;
        let payload_bytes = sample_count
            .checked_mul(2)
            .ok_or_else(|| EgwError::InvalidHeightfield("EHF1 byte length overflow".to_owned()))?;
        let expected_bytes = EHF_HEADER_BYTES
            .checked_add(payload_bytes)
            .ok_or_else(|| EgwError::InvalidHeightfield("EHF1 total size overflow".to_owned()))?;

        if bytes.len() != expected_bytes {
            return Err(EgwError::InvalidHeightfield(format!(
                "EHF1 size mismatch: expected {expected_bytes} bytes ({width}x{height}), got {}",
                bytes.len()
            )));
        }

        let mut samples = Vec::with_capacity(sample_count);
        for chunk in bytes[EHF_HEADER_BYTES..expected_bytes].as_chunks::<2>().0 {
            samples.push(u16::from_le_bytes(*chunk));
        }

        Ok(Self {
            width,
            height,
            min_z,
            max_z,
            samples,
        })
    }

    /// Return the decoded Z elevation at integer grid coordinates `(x, y)` (clamped to bounds).
    #[inline]
    #[must_use]
    pub fn grid_height(&self, x: usize, y: usize) -> f32 {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 || self.samples.is_empty() {
            return self.min_z;
        }
        let cx = x.min(w - 1);
        let cy = y.min(h - 1);
        let Some(idx) = cy.checked_mul(w).and_then(|row| row.checked_add(cx)) else {
            return self.min_z;
        };
        let Some(&raw) = self.samples.get(idx) else {
            return self.min_z;
        };
        self.min_z + (f32::from(raw) / f32::from(u16::MAX)) * (self.max_z - self.min_z)
    }

    /// Bilinearly sample the world-space Z elevation at normalized tile coordinates `(u, v)`
    /// clamped to `[0.0, 1.0]`.
    #[must_use]
    pub fn sample_height_at_uv(&self, u: f32, v: f32) -> f32 {
        let w = self.width as usize;
        let h = self.height as usize;
        let Some(required) = w.checked_mul(h) else {
            return self.min_z;
        };
        if w == 0 || h == 0 || self.samples.len() < required {
            return self.min_z;
        }

        let u_clamped = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v_clamped = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let max_x = w - 1;
        let max_y = h - 1;
        let fx = u_clamped * (max_x as f32);
        let fy = v_clamped * (max_y as f32);

        let x0 = (fx.floor() as usize).min(max_x);
        let y0 = (fy.floor() as usize).min(max_y);
        let x1 = (x0 + 1).min(max_x);
        let y1 = (y0 + 1).min(max_y);

        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);

        let h00 = self.grid_height(x0, y0);
        let h10 = self.grid_height(x1, y0);
        let h01 = self.grid_height(x0, y1);
        let h11 = self.grid_height(x1, y1);

        let hx0 = h00 + (h10 - h00) * tx;
        let hx1 = h01 + (h11 - h01) * tx;
        hx0 + (hx1 - hx0) * ty
    }

    /// Estimate the upward-facing unit surface normal in right-handed Z-up space at normalized
    /// tile coordinates `(u, v)` for a tile of world width/height `tile_size`.
    #[must_use]
    pub fn sample_normal_at_uv(&self, u: f32, v: f32, tile_size: f32) -> Vec3 {
        if self.width < 2 || self.height < 2 || !tile_size.is_finite() || tile_size <= 0.0 {
            return Vec3::Z;
        }

        let u_clamped = if u.is_finite() {
            u.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let v_clamped = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };

        let du = 1.0 / (self.width - 1) as f32;
        let dv = 1.0 / (self.height - 1) as f32;
        let u_lo = (u_clamped - du).max(0.0);
        let u_hi = (u_clamped + du).min(1.0);
        let v_lo = (v_clamped - dv).max(0.0);
        let v_hi = (v_clamped + dv).min(1.0);

        let dx = (u_hi - u_lo) * tile_size;
        let dy = (v_hi - v_lo) * tile_size;

        let dh_dx = if dx > 0.0 {
            (self.sample_height_at_uv(u_hi, v_clamped) - self.sample_height_at_uv(u_lo, v_clamped))
                / dx
        } else {
            0.0
        };
        let dh_dy = if dy > 0.0 {
            (self.sample_height_at_uv(u_clamped, v_hi) - self.sample_height_at_uv(u_clamped, v_lo))
                / dy
        } else {
            0.0
        };

        let normal = Vec3::new(-dh_dx, -dh_dy, 1.0).normalize_or_zero();
        if normal == Vec3::ZERO {
            Vec3::Z
        } else {
            normal
        }
    }
}
