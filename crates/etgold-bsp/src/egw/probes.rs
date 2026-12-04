use etgold_vfs::Vfs;
use glam::Vec3;

use super::manifest::{EgwError, MAX_EGW_PROBE_CELLS, resolve_egw_vfs_path};
use super::validation::{validate_vec3_bound, validate_vfs_path};
use super::{read_f32_le, read_u32_le};

/// Magic header bytes for binary ETGold Probe Volume (`EPV1`) payloads.
///
/// Binary layout (all little-endian):
/// - `[0..4]`: magic `"EPV1"`
/// - `[4..8]`: `u32` version (`1`)
/// - `[8..20]`: `[f32; 3]` `mins` (Z-up Quake units)
/// - `[20..32]`: `[f32; 3]` `cell_size` (positive Quake units)
/// - `[32..44]`: `[u32; 3]` `dims` (`[nx, ny, nz]`, `1 <= nx * ny * nz <= MAX_EGW_PROBE_CELLS`)
/// - `[44..48]`: `u32` reserved flags (`0`)
/// - `[48..]`: `nx * ny * nz` cells, each 16 bytes (`f32 sky_visibility`, `[f32; 3] irradiance`)
pub const EPV_MAGIC: [u8; 4] = *b"EPV1";

/// Supported `EPV1` binary probe payload version.
pub const EPV_VERSION: u32 = 1;

const EPV_HEADER_BYTES: usize = 48;
const EPV_CELL_BYTES: usize = 16;
const MAX_EPV_BYTES: usize = EPV_HEADER_BYTES + MAX_EGW_PROBE_CELLS * EPV_CELL_BYTES;

/// Single decoded irradiance & sky-visibility probe cell from an `EPV1` payload.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EgwProbeCell {
    /// Fraction of upper-hemisphere sky rays reaching open sky (`0.0..=1.0`).
    pub sky_visibility: f32,
    /// Accumulated linear RGB local/indirect light irradiance.
    pub irradiance: [f32; 3],
}

impl Default for EgwProbeCell {
    fn default() -> Self {
        Self {
            sky_visibility: 1.0,
            irradiance: [0.0, 0.0, 0.0],
        }
    }
}

/// Decoded 3D interior lighting probe grid (`EPV1`) in native Z-up Quake units.
#[derive(Debug, Clone, PartialEq)]
pub struct EgwProbeGrid {
    /// World-space Z-up minimum corner of the probe grid.
    pub mins: [f32; 3],
    /// World-space Z-up maximum corner of the probe grid (`mins + dims * cell_size`).
    pub maxs: [f32; 3],
    /// Positive cell spacing along `[x, y, z]` in Quake units.
    pub cell_size: [f32; 3],
    /// Grid dimensions `[nx, ny, nz]` (`1 <= nx * ny * nz <= MAX_EGW_PROBE_CELLS`).
    pub dims: [u32; 3],
    /// Flat `[z][y][x]` row-major probe cells.
    pub cells: Vec<EgwProbeCell>,
}

impl EgwProbeGrid {
    /// Canonical VFS path of the baked `EPV1` probe payload for `map_name`
    /// (`maps/<name>/probes.epv1`).
    #[must_use]
    pub fn vfs_path(map_name: &str) -> String {
        let egw = resolve_egw_vfs_path(map_name);
        let stem = egw.strip_suffix(".egw").unwrap_or(&egw);
        format!("{stem}/probes.epv1")
    }

    /// Look up cell `(ix, iy, iz)` safely (`None` if out of bounds).
    #[inline]
    #[must_use]
    pub fn get(&self, ix: u32, iy: u32, iz: u32) -> Option<EgwProbeCell> {
        if ix >= self.dims[0] || iy >= self.dims[1] || iz >= self.dims[2] {
            return None;
        }
        let idx = ((iz as usize) * (self.dims[1] as usize) + (iy as usize))
            * (self.dims[0] as usize)
            + (ix as usize);
        self.cells.get(idx).copied()
    }

    /// Trilinearly sample this probe grid at native id Tech 3 Z-up `world_pos_et`.
    #[must_use]
    pub fn sample(&self, world_pos_et: Vec3) -> EgwProbeCell {
        if self.cells.is_empty() || !world_pos_et.is_finite() {
            return EgwProbeCell::default();
        }
        let nx = self.dims[0].max(1);
        let ny = self.dims[1].max(1);
        let nz = self.dims[2].max(1);

        let fx =
            ((world_pos_et.x - self.mins[0]) / self.cell_size[0] - 0.5).clamp(0.0, (nx - 1) as f32);
        let fy =
            ((world_pos_et.y - self.mins[1]) / self.cell_size[1] - 0.5).clamp(0.0, (ny - 1) as f32);
        let fz =
            ((world_pos_et.z - self.mins[2]) / self.cell_size[2] - 0.5).clamp(0.0, (nz - 1) as f32);

        let x0 = fx.floor() as u32;
        let y0 = fy.floor() as u32;
        let z0 = fz.floor() as u32;
        let x1 = (x0 + 1).min(nx - 1);
        let y1 = (y0 + 1).min(ny - 1);
        let z1 = (z0 + 1).min(nz - 1);

        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;
        let tz = fz - z0 as f32;

        let mut sky = 0.0_f32;
        let mut irr = [0.0_f32; 3];
        for (dz, wz) in [(z0, 1.0 - tz), (z1, tz)] {
            for (dy, wy) in [(y0, 1.0 - ty), (y1, ty)] {
                for (dx, wx) in [(x0, 1.0 - tx), (x1, tx)] {
                    let w = wx * wy * wz;
                    let cell = self.get(dx, dy, dz).unwrap_or_default();
                    sky += cell.sky_visibility * w;
                    irr[0] += cell.irradiance[0] * w;
                    irr[1] += cell.irradiance[1] * w;
                    irr[2] += cell.irradiance[2] * w;
                }
            }
        }

        EgwProbeCell {
            sky_visibility: sky.clamp(0.0, 1.0),
            irradiance: [irr[0].max(0.0), irr[1].max(0.0), irr[2].max(0.0)],
        }
    }

    /// Encode this probe grid into the binary `EPV1` format.
    pub fn encode_epv1(&self) -> Result<Vec<u8>, EgwError> {
        let cell_count = checked_epv_cell_count(self.dims)?;
        if self.cells.len() != cell_count {
            return Err(EgwError::Parse(format!(
                "EPV1 cell buffer len {} does not match dims {:?} ({cell_count})",
                self.cells.len(),
                self.dims
            )));
        }
        validate_epv_grid_geometry(self.mins, self.cell_size)?;

        let mut out = Vec::with_capacity(EPV_HEADER_BYTES + cell_count * EPV_CELL_BYTES);
        out.extend_from_slice(&EPV_MAGIC);
        out.extend_from_slice(&EPV_VERSION.to_le_bytes());
        for v in self.mins {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for v in self.cell_size {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for d in self.dims {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());

        for cell in &self.cells {
            let sky = if cell.sky_visibility.is_finite() {
                cell.sky_visibility.clamp(0.0, 1.0)
            } else {
                0.0
            };
            out.extend_from_slice(&sky.to_le_bytes());
            for c in cell.irradiance {
                let clean = if c.is_finite() { c.max(0.0) } else { 0.0 };
                out.extend_from_slice(&clean.to_le_bytes());
            }
        }
        Ok(out)
    }

    /// Decode and strictly validate a binary `EPV1` probe payload without panicking or OOM.
    pub fn decode_epv1(bytes: &[u8]) -> Result<Self, EgwError> {
        if bytes.len() > MAX_EPV_BYTES {
            return Err(EgwError::LimitExceeded(format!(
                "EPV1 payload size {} exceeds maximum ({MAX_EPV_BYTES})",
                bytes.len()
            )));
        }
        if bytes.len() < EPV_HEADER_BYTES {
            return Err(EgwError::Parse(format!(
                "truncated EPV1 header: expected at least {EPV_HEADER_BYTES} bytes, got {}",
                bytes.len()
            )));
        }
        if bytes[0..4] != EPV_MAGIC {
            return Err(EgwError::Parse("invalid EPV1 magic bytes".to_owned()));
        }
        let version = read_u32_le(bytes, 4);
        if version != EPV_VERSION {
            return Err(EgwError::UnsupportedVersion);
        }
        let mins = [
            read_f32_le(bytes, 8),
            read_f32_le(bytes, 12),
            read_f32_le(bytes, 16),
        ];
        let cell_size = [
            read_f32_le(bytes, 20),
            read_f32_le(bytes, 24),
            read_f32_le(bytes, 28),
        ];
        let dims = [
            read_u32_le(bytes, 32),
            read_u32_le(bytes, 36),
            read_u32_le(bytes, 40),
        ];
        let flags = read_u32_le(bytes, 44);
        if flags != 0 {
            return Err(EgwError::Parse(format!(
                "unsupported non-zero EPV1 flags 0x{flags:08x}"
            )));
        }

        validate_epv_grid_geometry(mins, cell_size)?;
        let cell_count = checked_epv_cell_count(dims)?;
        let maxs = [
            mins[0] + (dims[0] as f32) * cell_size[0],
            mins[1] + (dims[1] as f32) * cell_size[1],
            mins[2] + (dims[2] as f32) * cell_size[2],
        ];
        validate_vec3_bound("epv1.maxs", maxs)?;

        let expected_bytes = EPV_HEADER_BYTES
            .checked_add(
                cell_count
                    .checked_mul(EPV_CELL_BYTES)
                    .ok_or_else(|| EgwError::LimitExceeded("EPV1 byte size overflow".to_owned()))?,
            )
            .ok_or_else(|| EgwError::LimitExceeded("EPV1 byte size overflow".to_owned()))?;
        if bytes.len() != expected_bytes {
            return Err(EgwError::Parse(format!(
                "EPV1 payload size mismatch: expected {expected_bytes} bytes, got {}",
                bytes.len()
            )));
        }

        let mut cells = Vec::with_capacity(cell_count);
        let mut offset = EPV_HEADER_BYTES;
        for _ in 0..cell_count {
            let sky_visibility = read_f32_le(bytes, offset);
            let r = read_f32_le(bytes, offset + 4);
            let g = read_f32_le(bytes, offset + 8);
            let b = read_f32_le(bytes, offset + 12);
            offset += EPV_CELL_BYTES;
            if !sky_visibility.is_finite() || !r.is_finite() || !g.is_finite() || !b.is_finite() {
                return Err(EgwError::OutOfBounds(
                    "non-finite float in EPV1 probe cell".to_owned(),
                ));
            }
            cells.push(EgwProbeCell {
                sky_visibility: sky_visibility.clamp(0.0, 1.0),
                irradiance: [r.max(0.0), g.max(0.0), b.max(0.0)],
            });
        }

        Ok(Self {
            mins,
            maxs,
            cell_size,
            dims,
            cells,
        })
    }

    /// Load and decode an `EPV1` probe payload from `vfs` at `path`.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, EgwError> {
        validate_vfs_path("probe_data_path", path)?;
        let bytes = vfs
            .read_bytes(path)
            .map_err(|err| EgwError::Parse(format!("failed to read '{path}': {err}")))?;
        Self::decode_epv1(&bytes)
    }
}

fn validate_epv_grid_geometry(mins: [f32; 3], cell_size: [f32; 3]) -> Result<(), EgwError> {
    validate_vec3_bound("epv1.mins", mins)?;
    for (axis, &step) in cell_size.iter().enumerate() {
        if !step.is_finite() || step <= 0.0 {
            return Err(EgwError::OutOfBounds(format!(
                "epv1.cell_size[{axis}] must be finite and positive, got {step}"
            )));
        }
    }
    Ok(())
}

fn checked_epv_cell_count(dims: [u32; 3]) -> Result<usize, EgwError> {
    if dims[0] == 0 || dims[1] == 0 || dims[2] == 0 {
        return Err(EgwError::Parse(format!(
            "EPV1 dims {dims:?} must all be >= 1"
        )));
    }
    let total = (dims[0] as usize)
        .checked_mul(dims[1] as usize)
        .and_then(|v| v.checked_mul(dims[2] as usize))
        .ok_or_else(|| EgwError::LimitExceeded("EPV1 probe cell count overflow".to_owned()))?;
    if total > MAX_EGW_PROBE_CELLS {
        return Err(EgwError::LimitExceeded(format!(
            "EPV1 probe cell count {total} exceeds MAX_EGW_PROBE_CELLS ({MAX_EGW_PROBE_CELLS})"
        )));
    }
    Ok(total)
}
