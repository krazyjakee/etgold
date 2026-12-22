//! Bounded, versioned, atomic on-disk cache of processed GPU texture mip chains (diffuse,
//! procedural/sidecar normal, ORM, height, and occlusion maps — uncompressed or BCn `.dds`
//! pass-through) under `<fs_homepath>/cache/textures/`.
//!
//! Mirrors `render/deluxemap/cache.rs`:
//! - Never falls back to `~/.etgold` when `fs_homepath` is empty (tests stay isolated).
//! - Validates a fixed 64-byte header, 128-bit key digest, dimension/format/mip bounds, exact
//!   payload byte count, and trailing 8-byte SHA-256 integrity tag before returning any bytes.
//! - Uses thread-safe atomic writes (`<key>.etx.tmp.<pid>.<seq>` -> `rename`) so concurrent map
//!   prep and streaming workers never observe partial files.
//! - Degrades gracefully to a cache miss (`None`) on any I/O error or corrupt/oversized file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use bevy::asset::RenderAssetUsages;
use bevy::image::{Image, ImageSampler, ImageSamplerDescriptor};
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use sha2::{Digest, Sha256};

use super::dds::bc_block_bytes;
use super::mips::format_bytes_per_pixel;
use super::*;

/// Subdirectory under `fs_homepath` storing processed texture mip-chain disk caches.
pub const TEXTURE_CACHE_SUBDIR: &str = "cache/textures";
/// Binary magic header of versioned `.etx` processed-texture cache files.
pub const TEXTURE_CACHE_MAGIC: [u8; 8] = *b"ETGTX001";
/// Binary format & processing version (bump whenever mip/PBR generation or integrity tag changes).
/// v2 switches the payload integrity tag from full-body SHA-256 to `crc32fast` (20–50× faster on
/// CPUs without SHA-NI) and stores GPU BCn-compressed mips by default.
pub const TEXTURE_CACHE_FORMAT_VERSION: u32 = 2;
/// Hard byte cap (32 MiB) when reading or writing any `.etx` cache file on disk.
pub const MAX_TEXTURE_CACHE_FILE_BYTES: usize = 32 * 1024 * 1024;
/// Hard total on-disk cache budget (768 MiB) enforced via asynchronous LRU pruning so
/// `<fs_homepath>/cache/textures/` never grows unbounded across maps and presets.
pub const MAX_TEXTURE_CACHE_TOTAL_BYTES: u64 = 768 * 1024 * 1024;

const TEXTURE_CACHE_HEADER_BYTES: usize = 64;
const TEXTURE_CACHE_CHECKSUM_BYTES: usize = 8;

/// Entry flag: decoded diffuse texture contains translucent/cutout pixels (`alpha < 255`).
pub const CACHED_TEX_FLAG_HAS_ALPHA: u32 = 1 << 0;
/// Entry flag: ORM/roughness map includes an authored metallic channel (`_m` or `_orm`).
pub const CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC: u32 = 1 << 1;
/// Entry flag: source texture is a GPU block-compressed `.dds` payload.
pub const CACHED_TEX_FLAG_COMPRESSED_DDS: u32 = 1 << 2;
/// Entry flag: resolved from a cosmetic PBR sidecar (keeps `sidecar_hits` accurate on cache hit).
pub const CACHED_TEX_FLAG_COSMETIC_SIDECAR: u32 = 1 << 3;
/// Entry flag: `_orm` sidecar also populates indirect occlusion unless overridden by `_ao`.
pub const CACHED_TEX_FLAG_ORM_OCCLUSION: u32 = 1 << 4;
/// Entry flag: upper 24 bits (`8..=31`) store the quantized linear RGB average color of an
/// embedded `.glb` base-color texture (`r` in `8..=15`, `g` in `16..=23`, `b` in `24..=31`).
pub const CACHED_TEX_FLAG_HAS_EMBEDDED_AVG: u32 = 1 << 5;

/// Packs a linear RGB `[0, 1]` average color into [`CachedTextureEntry::flags`] bits `8..=31`
/// alongside [`CACHED_TEX_FLAG_HAS_EMBEDDED_AVG`].
#[must_use]
pub fn pack_embedded_avg_flags(avg: Option<[f32; 3]>) -> u32 {
    let Some([r, g, b]) = avg else {
        return 0;
    };
    if !r.is_finite() || !g.is_finite() || !b.is_finite() {
        return 0;
    }
    let qr = (r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let qg = (g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let qb = (b.clamp(0.0, 1.0) * 255.0).round() as u32;
    CACHED_TEX_FLAG_HAS_EMBEDDED_AVG | (qr << 8) | (qg << 16) | (qb << 24)
}

/// Unpacks a linear RGB `[0, 1]` average color stored by [`pack_embedded_avg_flags`].
#[must_use]
pub fn unpack_embedded_avg_flags(flags: u32) -> Option<[f32; 3]> {
    if (flags & CACHED_TEX_FLAG_HAS_EMBEDDED_AVG) == 0 {
        return None;
    }
    let r = ((flags >> 8) & 0xff) as f32 / 255.0;
    let g = ((flags >> 16) & 0xff) as f32 / 255.0;
    let b = ((flags >> 24) & 0xff) as f32 / 255.0;
    Some([r, g, b])
}

/// Processing role of a texture cached in `<fs_homepath>/cache/textures/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CachedTextureKind {
    /// Diffuse / stage albedo texture (`Rgba8UnormSrgb` or BCn sRGB).
    Diffuse = 0,
    /// Tangent-space linear normal map (`Rgba8Unorm` or BC5/BC7 linear).
    Normal = 1,
    /// Linear glTF ORM / metallic-roughness map (`Rgba8Unorm` or BC7/BC3/BC1 linear).
    Orm = 2,
    /// Single-channel linear height map (`R8Unorm` or BC linear).
    Height = 3,
    /// Single-channel linear ambient occlusion map (`R8Unorm` or BC linear).
    Occlusion = 4,
}

/// Complete deterministic cache key for one processed texture mip chain.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TextureDiskCacheKey {
    /// Source provenance hash: active VFS pak signature and/or sidecar pack/file signature.
    pub source_checksum: u64,
    /// Normalized texture/shader entry path (e.g. `"textures/stone/wall"`).
    pub entry_path: String,
    /// Texture slot / processing kind.
    pub kind: CachedTextureKind,
    /// Effective `r_picmip` halvings applied (`0..=3`).
    pub picmip: u32,
    /// Mipmap generation filter (`ClassicBox` vs `LinearHighQuality`).
    pub mip_filter: MipFilterMode,
    /// Whether mipmaps were generated (`false` for `nomipmaps`).
    pub mipmaps: bool,
    /// Whether edge addressing is `ClampToEdge` (`true` for `clampmap`, affects HQ border clamp).
    pub clamped: bool,
    /// Distant streaming base-dim cap (`0` when unstreamed or promoting to an explicit skip).
    pub base_dim: u32,
    /// Explicit top mip levels skipped (`0` for unstreamed / initial loads governed by `base_dim`).
    pub target_skip: u32,
    /// Whether GPU BCn compressed `.dds` pass-through was enabled.
    pub supports_bc: bool,
    /// PBR synthesis/composition parameters hash (`0` for diffuse).
    pub pbr_params_hash: u64,
}

impl TextureDiskCacheKey {
    /// Computes the deterministic 128-bit SHA-256-truncated key digest.
    #[must_use]
    pub fn digest_128(&self) -> [u8; 16] {
        let mut hasher = Sha256::new();
        hasher.update(TEXTURE_CACHE_MAGIC);
        hasher.update(TEXTURE_CACHE_FORMAT_VERSION.to_le_bytes());
        hasher.update(self.source_checksum.to_le_bytes());
        hasher.update((self.entry_path.len() as u32).to_le_bytes());
        hasher.update(self.entry_path.as_bytes());
        let filter_byte = match self.mip_filter {
            MipFilterMode::ClassicBox => 0u8,
            MipFilterMode::LinearHighQuality => 1u8,
        };
        hasher.update([
            self.kind as u8,
            filter_byte,
            u8::from(self.mipmaps),
            u8::from(self.clamped),
            u8::from(self.supports_bc),
        ]);
        hasher.update(self.picmip.to_le_bytes());
        hasher.update(self.base_dim.to_le_bytes());
        hasher.update(self.target_skip.to_le_bytes());
        hasher.update(self.pbr_params_hash.to_le_bytes());
        let digest = hasher.finalize();
        let mut out = [0u8; 16];
        out.copy_from_slice(&digest[..16]);
        out
    }
}

/// Computes a deterministic 64-bit hash of PBR generation parameters for [`TextureDiskCacheKey`].
#[must_use]
pub fn hash_pbr_params(
    material_class_tag: u8,
    roughness_q: u8,
    metallic_q: u8,
    multiscale_normals: bool,
    procedural_max_dim: u32,
    streaming_enabled: bool,
) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(b"ETGPBR01");
    hasher.update([
        material_class_tag,
        roughness_q,
        metallic_q,
        u8::from(multiscale_normals),
        u8::from(streaming_enabled),
    ]);
    hasher.update(procedural_max_dim.to_le_bytes());
    let digest = hasher.finalize();
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ])
}

/// Computes a lightweight 64-bit metadata signature (`len` + `mtime`) for a loose file on disk
/// (returns `0` when absent or unreadable).
#[must_use]
pub fn hash_file_metadata_sig(path: &Path) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if !meta.is_file() {
        return 0;
    }
    let mut hasher = Sha256::new();
    hasher.update(meta.len().to_le_bytes());
    if let Ok(modified) = meta.modified()
        && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
    {
        hasher.update(dur.as_secs().to_le_bytes());
        hasher.update(dur.subsec_nanos().to_le_bytes());
    }
    let digest = hasher.finalize();
    u64::from_le_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]) | 1
}

/// Returns `<homepath>/cache/textures` when `homepath` is non-empty (`None` otherwise so tests
/// without an explicit `fs_homepath` never touch `~/.etgold`).
#[must_use]
pub fn texture_disk_cache_dir(homepath: &Path) -> Option<PathBuf> {
    (!homepath.as_os_str().is_empty()).then(|| homepath.join(TEXTURE_CACHE_SUBDIR))
}

fn format_digest_hex(digest: &[u8; 16]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for &b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Sharded cache file path: `<cache_dir>/<hex[0..2]>/<hex[0..32]>.etx`.
#[must_use]
pub fn texture_disk_cache_path(cache_dir: &Path, key: &TextureDiskCacheKey) -> PathBuf {
    let hex = format_digest_hex(&key.digest_128());
    cache_dir.join(&hex[..2]).join(format!("{hex}.etx"))
}

/// Fast existence check for a cached entry under `cache_dir` (no file read).
#[must_use]
pub fn disk_cache_entry_exists(cache_dir: &Path, key: &TextureDiskCacheKey) -> bool {
    texture_disk_cache_path(cache_dir, key).is_file()
}

fn format_to_code(format: TextureFormat) -> Option<u32> {
    Some(match format {
        TextureFormat::Rgba8UnormSrgb => 1,
        TextureFormat::Rgba8Unorm => 2,
        TextureFormat::R8Unorm => 3,
        TextureFormat::Bc1RgbaUnormSrgb => 4,
        TextureFormat::Bc1RgbaUnorm => 5,
        TextureFormat::Bc3RgbaUnormSrgb => 6,
        TextureFormat::Bc3RgbaUnorm => 7,
        TextureFormat::Bc5RgUnorm => 8,
        TextureFormat::Bc7RgbaUnormSrgb => 9,
        TextureFormat::Bc7RgbaUnorm => 10,
        _ => return None,
    })
}

fn code_to_format(code: u32) -> Option<TextureFormat> {
    Some(match code {
        1 => TextureFormat::Rgba8UnormSrgb,
        2 => TextureFormat::Rgba8Unorm,
        3 => TextureFormat::R8Unorm,
        4 => TextureFormat::Bc1RgbaUnormSrgb,
        5 => TextureFormat::Bc1RgbaUnorm,
        6 => TextureFormat::Bc3RgbaUnormSrgb,
        7 => TextureFormat::Bc3RgbaUnorm,
        8 => TextureFormat::Bc5RgUnorm,
        9 => TextureFormat::Bc7RgbaUnormSrgb,
        10 => TextureFormat::Bc7RgbaUnorm,
        _ => return None,
    })
}

fn expected_mip_chain_bytes(
    width: u32,
    height: u32,
    format: TextureFormat,
    mip_count: u32,
) -> Option<usize> {
    if width == 0
        || height == 0
        || width > MAX_TEXTURE_DIM
        || height > MAX_TEXTURE_DIM
        || mip_count == 0
        || mip_count > mip_level_count(width, height)
    {
        return None;
    }
    let bc = bc_block_bytes(format);
    if bc.is_some() && (!width.is_multiple_of(4) || !height.is_multiple_of(4)) {
        return None;
    }
    let bpp = format_bytes_per_pixel(format);
    let mut total = 0usize;
    let mut w = width;
    let mut h = height;
    for _ in 0..mip_count {
        let level_bytes = if let Some(blk) = bc {
            (w.max(1).div_ceil(4) as usize)
                .checked_mul(h.max(1).div_ceil(4) as usize)?
                .checked_mul(blk)?
        } else {
            (w as usize).checked_mul(h as usize)?.checked_mul(bpp)?
        };
        total = total.checked_add(level_bytes)?;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    Some(total)
}

/// Validated processed texture mip chain loaded from or written to the on-disk cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedTextureEntry {
    /// GPU texture format (`Rgba8UnormSrgb`, `Rgba8Unorm`, `R8Unorm`, `Bc5RgUnorm`, `Bc7*`, ...).
    pub format: TextureFormat,
    /// Resident mip-0 width of [`Self::data`].
    pub width: u32,
    /// Resident mip-0 height of [`Self::data`].
    pub height: u32,
    /// Number of mip levels contained in [`Self::data`].
    pub mip_level_count: u32,
    /// Post-picmip full width at mip 0 (equals `width` when `mip_skip == 0`).
    pub full_width: u32,
    /// Post-picmip full height at mip 0 (equals `height` when `mip_skip == 0`).
    pub full_height: u32,
    /// Top mip levels skipped relative to `(full_width, full_height)`.
    pub mip_skip: u32,
    /// Bitmask of `CACHED_TEX_FLAG_*`.
    pub flags: u32,
    /// Contiguous GPU mip-chain bytes from `mip_skip` down to `mip_skip + mip_level_count - 1`.
    pub data: Vec<u8>,
}

impl CachedTextureEntry {
    /// Whether the cached diffuse texture contains pixels with `alpha < 255`.
    #[must_use]
    pub const fn has_alpha(&self) -> bool {
        (self.flags & CACHED_TEX_FLAG_HAS_ALPHA) != 0
    }

    /// Whether the cached ORM/roughness texture carries an authored metallic channel.
    #[must_use]
    pub const fn has_authored_metallic(&self) -> bool {
        (self.flags & CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC) != 0
    }

    /// Whether the cached texture came from a GPU block-compressed `.dds` source.
    #[must_use]
    pub const fn compressed_dds(&self) -> bool {
        (self.flags & CACHED_TEX_FLAG_COMPRESSED_DDS) != 0
    }

    /// Whether the cached texture originated from a cosmetic PBR sidecar.
    #[must_use]
    pub const fn is_cosmetic_sidecar(&self) -> bool {
        (self.flags & CACHED_TEX_FLAG_COSMETIC_SIDECAR) != 0
    }

    /// Converts this cached mip chain into a GPU-only Bevy [`Image`] without cloning its buffer.
    #[must_use]
    pub fn into_bevy_image(self, sampler: ImageSamplerDescriptor) -> Image {
        let mut image = Image::new_uninit(
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.format,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.texture_descriptor.mip_level_count = self.mip_level_count;
        image.sampler = ImageSampler::Descriptor(sampler);
        image.data = Some(self.data);
        image
    }
}

fn fast_integrity_tag(body: &[u8]) -> [u8; TEXTURE_CACHE_CHECKSUM_BYTES] {
    let crc = crc32fast::hash(body);
    let inv = !crc;
    let mut tag = [0u8; TEXTURE_CACHE_CHECKSUM_BYTES];
    tag[0..4].copy_from_slice(&crc.to_le_bytes());
    tag[4..8].copy_from_slice(&inv.to_le_bytes());
    tag
}

#[allow(clippy::too_many_arguments)]
fn encode_cached_texture_slice(
    key_digest: [u8; 16],
    format: TextureFormat,
    width: u32,
    height: u32,
    mip_level_count: u32,
    full_width: u32,
    full_height: u32,
    mip_skip: u32,
    flags: u32,
    data: &[u8],
) -> Option<Vec<u8>> {
    let format_code = format_to_code(format)?;
    let expected_len = expected_mip_chain_bytes(width, height, format, mip_level_count)?;
    if data.len() != expected_len
        || full_width == 0
        || full_height == 0
        || full_width > MAX_TEXTURE_DIM
        || full_height > MAX_TEXTURE_DIM
    {
        return None;
    }
    let total_len = TEXTURE_CACHE_HEADER_BYTES
        .checked_add(data.len())?
        .checked_add(TEXTURE_CACHE_CHECKSUM_BYTES)?;
    if total_len > MAX_TEXTURE_CACHE_FILE_BYTES {
        return None;
    }
    let payload_len_u32 = u32::try_from(data.len()).ok()?;
    let mut buf = Vec::with_capacity(total_len);
    buf.extend_from_slice(&TEXTURE_CACHE_MAGIC);
    buf.extend_from_slice(&TEXTURE_CACHE_FORMAT_VERSION.to_le_bytes());
    buf.extend_from_slice(&key_digest);
    buf.extend_from_slice(&format_code.to_le_bytes());
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf.extend_from_slice(&mip_level_count.to_le_bytes());
    buf.extend_from_slice(&full_width.to_le_bytes());
    buf.extend_from_slice(&full_height.to_le_bytes());
    buf.extend_from_slice(&mip_skip.to_le_bytes());
    buf.extend_from_slice(&flags.to_le_bytes());
    buf.extend_from_slice(&payload_len_u32.to_le_bytes());
    debug_assert_eq!(buf.len(), TEXTURE_CACHE_HEADER_BYTES);
    buf.extend_from_slice(data);
    let tag = fast_integrity_tag(&buf);
    buf.extend_from_slice(&tag);
    Some(buf)
}

/// Serializes `entry` into the versioned `.etx` binary format with a trailing 8-byte SHA-256
/// integrity tag. Returns `None` if `entry` has an unsupported format, mismatched byte length, or
/// exceeds [`MAX_TEXTURE_CACHE_FILE_BYTES`].
#[must_use]
pub fn encode_cached_texture(key_digest: [u8; 16], entry: &CachedTextureEntry) -> Option<Vec<u8>> {
    encode_cached_texture_slice(
        key_digest,
        entry.format,
        entry.width,
        entry.height,
        entry.mip_level_count,
        entry.full_width,
        entry.full_height,
        entry.mip_skip,
        entry.flags,
        &entry.data,
    )
}

fn read_u32_le(body: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = body.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Validates and decodes an `.etx` cache payload, returning `None` on any corruption, truncation,
/// key-digest mismatch, unsupported format, or out-of-bounds dimension. Never panics or OOMs.
#[must_use]
pub fn decode_cached_texture(
    bytes: &[u8],
    expected_key_digest: Option<[u8; 16]>,
) -> Option<CachedTextureEntry> {
    let min_len = TEXTURE_CACHE_HEADER_BYTES + TEXTURE_CACHE_CHECKSUM_BYTES;
    if bytes.len() < min_len || bytes.len() > MAX_TEXTURE_CACHE_FILE_BYTES {
        return None;
    }
    let (body, trailing_sum) = bytes.split_at(bytes.len() - TEXTURE_CACHE_CHECKSUM_BYTES);
    let expected_tag = fast_integrity_tag(body);
    if trailing_sum != expected_tag {
        return None;
    }
    if body.get(0..8)? != TEXTURE_CACHE_MAGIC {
        return None;
    }
    let version = read_u32_le(body, 8)?;
    if version != TEXTURE_CACHE_FORMAT_VERSION {
        return None;
    }
    let key_digest: [u8; 16] = body.get(12..28)?.try_into().ok()?;
    if let Some(expected) = expected_key_digest
        && key_digest != expected
    {
        return None;
    }
    let format = code_to_format(read_u32_le(body, 28)?)?;
    let width = read_u32_le(body, 32)?;
    let height = read_u32_le(body, 36)?;
    let mip_level_count = read_u32_le(body, 40)?;
    let full_width = read_u32_le(body, 44)?;
    let full_height = read_u32_le(body, 48)?;
    let mip_skip = read_u32_le(body, 52)?;
    let flags = read_u32_le(body, 56)?;
    let payload_len = usize::try_from(read_u32_le(body, 60)?).ok()?;

    if full_width == 0
        || full_height == 0
        || full_width > MAX_TEXTURE_DIM
        || full_height > MAX_TEXTURE_DIM
    {
        return None;
    }
    let expected_len = expected_mip_chain_bytes(width, height, format, mip_level_count)?;
    if payload_len != expected_len
        || body.len() != TEXTURE_CACHE_HEADER_BYTES.checked_add(payload_len)?
    {
        return None;
    }
    let data = body.get(TEXTURE_CACHE_HEADER_BYTES..)?.to_vec();
    Some(CachedTextureEntry {
        format,
        width,
        height,
        mip_level_count,
        full_width,
        full_height,
        mip_skip,
        flags,
        data,
    })
}

/// Reads a bounded regular file from disk (rejecting missing, undersized, or oversized files
/// before allocating).
pub(crate) fn read_bounded_file(
    path: &Path,
    min_bytes: usize,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() < min_bytes as u64 || meta.len() > max_bytes as u64 {
        return None;
    }
    std::fs::read(path).ok().filter(|b| b.len() <= max_bytes)
}

/// Atomically writes `bytes` to `path` via a unique sibling `<ext_prefix>.tmp.<pid>.<seq>` file
/// and `rename`, creating parent directories as needed and cleaning up the temp file on error.
pub(crate) fn write_file_atomic(
    path: &Path,
    tmp_ext_prefix: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path =
        path.with_extension(format!("{tmp_ext_prefix}.tmp.{}.{seq}", std::process::id()));
    std::fs::write(&tmp_path, bytes)?;
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Loads and validates a cached texture mip chain from a known `.etx` file path.
#[must_use]
pub fn load_cached_texture_at_path(
    path: &Path,
    expected_key_digest: [u8; 16],
) -> Option<CachedTextureEntry> {
    let min_bytes = TEXTURE_CACHE_HEADER_BYTES + TEXTURE_CACHE_CHECKSUM_BYTES;
    let bytes = read_bounded_file(path, min_bytes, MAX_TEXTURE_CACHE_FILE_BYTES)?;
    let decoded = decode_cached_texture(&bytes, Some(expected_key_digest));
    if decoded.is_none() {
        tracing::warn!(
            path = %path.display(),
            "ignoring corrupt or stale processed texture cache file"
        );
    }
    decoded
}

/// Attempts to load a cached processed texture mip chain under `cache_dir` for `key`.
#[must_use]
pub fn load_cached_texture(
    cache_dir: &Path,
    key: &TextureDiskCacheKey,
) -> Option<CachedTextureEntry> {
    let digest = key.digest_128();
    let hex = format_digest_hex(&digest);
    let path = cache_dir.join(&hex[..2]).join(format!("{hex}.etx"));
    load_cached_texture_at_path(&path, digest)
}

/// Atomically writes a processed texture mip chain from a borrowed slice to `cache_dir` using a
/// unique temp file + rename (zero pixel-buffer clone, #112).
#[allow(clippy::too_many_arguments)]
pub fn save_cached_texture_slice(
    cache_dir: &Path,
    key: &TextureDiskCacheKey,
    format: TextureFormat,
    width: u32,
    height: u32,
    mip_level_count: u32,
    full_width: u32,
    full_height: u32,
    mip_skip: u32,
    flags: u32,
    data: &[u8],
) -> std::io::Result<PathBuf> {
    let digest = key.digest_128();
    let hex = format_digest_hex(&digest);
    let path = cache_dir.join(&hex[..2]).join(format!("{hex}.etx"));
    let Some(bytes) = encode_cached_texture_slice(
        digest,
        format,
        width,
        height,
        mip_level_count,
        full_width,
        full_height,
        mip_skip,
        flags,
        data,
    ) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "processed texture cache entry invalid or exceeds size cap",
        ));
    };
    write_file_atomic(&path, "etx", &bytes)?;
    Ok(path)
}

/// Prunes `<cache_dir>/*/*.etx` oldest-mtime-first until total disk usage is at or below
/// `max_bytes` (also removing any stray `.etx.tmp.*` files). Returns `(removed_files,
/// freed_bytes)`. Never panics on I/O errors.
pub fn prune_texture_cache_to_budget(cache_dir: &Path, max_bytes: u64) -> (usize, u64) {
    let Ok(shards) = std::fs::read_dir(cache_dir) else {
        return (0, 0);
    };
    let mut entries: Vec<(PathBuf, u64, u64)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for shard in shards.flatten() {
        let shard_path = shard.path();
        let Ok(files) = std::fs::read_dir(&shard_path) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let name = file.file_name();
            let name_str = name.to_string_lossy();
            if name_str.contains(".etx.tmp.") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let len = meta.len();
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            total_bytes = total_bytes.saturating_add(len);
            entries.push((path, len, mtime));
        }
    }

    if total_bytes <= max_bytes {
        return (0, 0);
    }
    // Evict oldest-modified entries first until we drop below 85% of budget (hysteresis prevents
    // repeated directory walks on every map load).
    let target_bytes = (max_bytes / 100).saturating_mul(85);
    entries.sort_by_key(|(_, _, mtime)| *mtime);

    let mut removed = 0usize;
    let mut freed = 0u64;
    for (path, len, _) in entries {
        if total_bytes <= target_bytes {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
            freed = freed.saturating_add(len);
            removed += 1;
        }
    }
    (removed, freed)
}

/// Spawns a single debounced background thread to prune `cache_dir` down to
/// [`MAX_TEXTURE_CACHE_TOTAL_BYTES`] without blocking map loading or rendering.
pub fn schedule_texture_cache_prune(cache_dir: PathBuf) {
    static PRUNE_IN_FLIGHT: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    if PRUNE_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("etgold-texcache-prune".to_owned())
        .spawn(move || {
            let (removed, freed) =
                prune_texture_cache_to_budget(&cache_dir, MAX_TEXTURE_CACHE_TOTAL_BYTES);
            if removed > 0 {
                tracing::info!(
                    removed_files = removed,
                    freed_mib = format_args!("{:.1}", freed as f64 / (1024.0 * 1024.0)),
                    budget_mib = MAX_TEXTURE_CACHE_TOTAL_BYTES / (1024 * 1024),
                    "Pruned texture disk cache to budget"
                );
            }
            PRUNE_IN_FLIGHT.store(false, Ordering::Release);
        });
}

/// Atomically writes a processed texture mip chain to `cache_dir` using a unique temp file +
/// rename so concurrent map-prep and streaming workers never observe torn writes.
pub fn save_cached_texture(
    cache_dir: &Path,
    key: &TextureDiskCacheKey,
    entry: &CachedTextureEntry,
) -> std::io::Result<PathBuf> {
    save_cached_texture_slice(
        cache_dir,
        key,
        entry.format,
        entry.width,
        entry.height,
        entry.mip_level_count,
        entry.full_width,
        entry.full_height,
        entry.mip_skip,
        entry.flags,
        &entry.data,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "etgold_tex_disk_cache_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    fn base_key() -> TextureDiskCacheKey {
        TextureDiskCacheKey {
            source_checksum: 0x1234_5678_9abc_def0,
            entry_path: "textures/stone/brick".to_owned(),
            kind: CachedTextureKind::Diffuse,
            picmip: 0,
            mip_filter: MipFilterMode::LinearHighQuality,
            mipmaps: true,
            clamped: false,
            base_dim: 512,
            target_skip: 0,
            supports_bc: true,
            pbr_params_hash: 0,
        }
    }

    #[test]
    fn cache_key_invalidates_on_checksum_picmip_filter_and_pbr_param_changes() {
        let base = base_key();
        let d_base = base.digest_128();

        let mut diff_pak = base.clone();
        diff_pak.source_checksum ^= 1;
        assert_ne!(diff_pak.digest_128(), d_base);

        let mut diff_picmip = base.clone();
        diff_picmip.picmip = 1;
        assert_ne!(diff_picmip.digest_128(), d_base);

        let mut diff_filter = base.clone();
        diff_filter.mip_filter = MipFilterMode::ClassicBox;
        assert_ne!(diff_filter.digest_128(), d_base);

        let mut diff_pbr = base.clone();
        diff_pbr.kind = CachedTextureKind::Orm;
        diff_pbr.pbr_params_hash = hash_pbr_params(1, 50, 0, true, 512, true);
        let d_pbr_1 = diff_pbr.digest_128();
        assert_ne!(d_pbr_1, d_base);

        diff_pbr.pbr_params_hash = hash_pbr_params(1, 50, 0, true, 256, true);
        assert_ne!(diff_pbr.digest_128(), d_pbr_1);

        let mut diff_skip = base.clone();
        diff_skip.target_skip = 1;
        assert_ne!(diff_skip.digest_128(), d_base);
    }

    #[test]
    fn disk_cache_roundtrips_uncompressed_and_bc_mip_chains_byte_identically() {
        let dir = temp_cache_dir("roundtrip");
        let key = base_key();
        let src_img = build_texture_image_from_raw(
            8,
            8,
            vec![180; 8 * 8 * 4],
            TextureFormat::Rgba8UnormSrgb,
            true,
        );
        let entry = CachedTextureEntry {
            format: src_img.texture_descriptor.format,
            width: 8,
            height: 8,
            mip_level_count: src_img.texture_descriptor.mip_level_count,
            full_width: 16,
            full_height: 16,
            mip_skip: 1,
            flags: CACHED_TEX_FLAG_HAS_ALPHA,
            data: src_img.data.clone().unwrap(),
        };

        let saved = save_cached_texture(&dir, &key, &entry).expect("save cache");
        assert!(saved.is_file());
        assert!(disk_cache_entry_exists(&dir, &key));

        let loaded = load_cached_texture(&dir, &key).expect("load cache");
        assert_eq!(loaded, entry);
        assert!(loaded.has_alpha());
        assert!(!loaded.compressed_dds());

        // Also round-trip a BC5 normal mip chain (`16x16` + `8x8` + `4x4` = 16+4+1 = 21 blocks).
        let bc5_key = TextureDiskCacheKey {
            kind: CachedTextureKind::Normal,
            ..key
        };
        let bc5_entry = CachedTextureEntry {
            format: TextureFormat::Bc5RgUnorm,
            width: 16,
            height: 16,
            mip_level_count: 3,
            full_width: 16,
            full_height: 16,
            mip_skip: 0,
            flags: CACHED_TEX_FLAG_COMPRESSED_DDS | CACHED_TEX_FLAG_COSMETIC_SIDECAR,
            data: vec![0x5a; (16 + 4 + 1) * 16],
        };
        save_cached_texture(&dir, &bc5_key, &bc5_entry).expect("save bc5");
        let loaded_bc5 = load_cached_texture(&dir, &bc5_key).expect("load bc5");
        assert_eq!(loaded_bc5, bc5_entry);
        assert!(loaded_bc5.compressed_dds());
        assert!(loaded_bc5.is_cosmetic_sidecar());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_cache_rejects_corrupt_truncated_wrong_key_and_oversized_files_safely() {
        let dir = temp_cache_dir("corrupt");
        let key = base_key();
        let entry = CachedTextureEntry {
            format: TextureFormat::R8Unorm,
            width: 4,
            height: 4,
            mip_level_count: 3,
            full_width: 4,
            full_height: 4,
            mip_skip: 0,
            flags: 0,
            data: vec![99; 16 + 4 + 1],
        };
        let path = save_cached_texture(&dir, &key, &entry).expect("save");
        let valid_bytes = std::fs::read(&path).expect("read");

        // Wrong expected key digest fails cleanly.
        assert!(decode_cached_texture(&valid_bytes, Some([0xff; 16])).is_none());

        // Single bit-flip in payload is caught by trailing SHA-256 checksum.
        let mut flipped = valid_bytes.clone();
        flipped[TEXTURE_CACHE_HEADER_BYTES] ^= 0x01;
        assert!(decode_cached_texture(&flipped, Some(key.digest_128())).is_none());

        // Truncated file returns None with no panic.
        std::fs::write(&path, &valid_bytes[..20]).expect("write truncated");
        assert!(load_cached_texture(&dir, &key).is_none());

        // Garbage header with matching size cap returns None.
        std::fs::write(&path, vec![0u8; 128]).expect("write garbage");
        assert!(load_cached_texture(&dir, &key).is_none());

        // Oversized dimensions / mismatched payload length rejected by encoder & decoder.
        let bad_dims = CachedTextureEntry {
            width: MAX_TEXTURE_DIM + 4,
            height: 4,
            ..entry.clone()
        };
        assert!(encode_cached_texture(key.digest_128(), &bad_dims).is_none());

        // Empty homepath never resolves a default cache directory.
        assert!(texture_disk_cache_dir(Path::new("")).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_avg_flags_round_trip() {
        assert_eq!(pack_embedded_avg_flags(None), 0);
        assert_eq!(unpack_embedded_avg_flags(0), None);
        assert_eq!(pack_embedded_avg_flags(Some([f32::NAN, 0.5, 0.5])), 0);
        let packed = pack_embedded_avg_flags(Some([1.0, 0.5, 0.0]));
        let unpacked = unpack_embedded_avg_flags(packed).expect("unpacked avg");
        assert!((unpacked[0] - 1.0).abs() < 0.005);
        assert!((unpacked[1] - 0.5).abs() < 0.005);
        assert!(unpacked[2].abs() < 0.005);
    }
}
