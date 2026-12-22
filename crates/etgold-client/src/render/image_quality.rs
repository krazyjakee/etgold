//! Texture image quality and brightness: CPU mip chains (ET:Legacy `R_MipMap`),
//! `r_picmip` downscaling that honours `nopicmip`/`nomipmaps`, `r_textureMode` filtering,
//! anisotropy, and the `r_gamma` / `r_intensity` / `r_mapOverBrightBits` brightness pipeline.
//!
//! Cvars live in [`crate::ui::CvarStore`]; [`register_render_cvars_system`] registers their
//! defaults at startup and [`sync_render_cvars_system`] mirrors them into the
//! [`RenderCvarState`] resource consumed by the renderer. `r_picmip`, `r_textureMode`,
//! anisotropy and `r_mapOverBrightBits` are latched (applied at the next map load, like ET's
//! `CVAR_LATCH`), except that filter/anisotropy changes also retune already-loaded textures.
//! `r_gamma` / `r_intensity` apply live through a camera `ColorGrading`, which works in
//! windowed mode (ET:Legacy's shader-based gamma): HDR presets grade in Bevy's tonemapping post
//! pass, SDR presets (Classic) grade in-shader so they keep the no-post-pass fast path.

mod bcn_encode;
mod cvars;
mod dds;
mod disk_cache;
mod downsample;
mod mips;
mod normals;
mod streaming;

#[cfg(test)]
mod tests;

pub use bcn_encode::{
    compress_normal_mip_image_bc5, compress_orm_mip_image_bc1, compress_rgba8_mip_image_bcn,
};
pub use cvars::{
    BrightnessSettings, LATCHED_RENDER_CVARS, MipFilterMode, RENDER_CVAR_DEFAULTS, RenderCvarState,
    TextureFilterMode, TextureLoadFlags, TextureQuality, apply_brightness_system,
    apply_startup_render_latches_system, apply_texture_filter_system,
    lightmap_overbright_from_bits, register_render_cvars, register_render_cvars_system,
    sync_render_cvars_system,
};
pub use dds::{CompressedDdsImage, parse_compressed_dds};
pub use disk_cache::{
    CACHED_TEX_FLAG_COMPRESSED_DDS, CACHED_TEX_FLAG_COSMETIC_SIDECAR, CACHED_TEX_FLAG_HAS_ALPHA,
    CACHED_TEX_FLAG_HAS_AUTHORED_METALLIC, CACHED_TEX_FLAG_HAS_EMBEDDED_AVG,
    CACHED_TEX_FLAG_ORM_OCCLUSION, CachedTextureEntry, CachedTextureKind,
    MAX_TEXTURE_CACHE_FILE_BYTES, MAX_TEXTURE_CACHE_TOTAL_BYTES, TEXTURE_CACHE_FORMAT_VERSION,
    TEXTURE_CACHE_MAGIC, TEXTURE_CACHE_SUBDIR, TextureDiskCacheKey, decode_cached_texture,
    disk_cache_entry_exists, encode_cached_texture, hash_file_metadata_sig, hash_pbr_params,
    load_cached_texture, load_cached_texture_at_path, pack_embedded_avg_flags,
    prune_texture_cache_to_budget, save_cached_texture, save_cached_texture_slice,
    schedule_texture_cache_prune, texture_disk_cache_dir, texture_disk_cache_path,
    unpack_embedded_avg_flags,
};
pub(crate) use disk_cache::{read_bounded_file, write_file_atomic};
pub use downsample::{
    build_downsampled_normal_mip_image, build_downsampled_orm_mip_image,
    build_downsampled_r8_mip_image, build_downsampled_rgba_mip_image,
    effective_texture_vram_budget_mb, estimate_texture_vram_bytes, max_dim_cap_skips,
    mip_dimensions_at_skip, procedural_pbr_max_dim_for_budget_mb, sanitize_texture_vram_budget_mb,
    streaming_base_dim_for_budget_mb, streaming_base_mip_skip,
};
pub(crate) use mips::mip_chain_total_bytes;
pub use mips::{
    apply_picmip, build_texture_image, build_texture_image_from_raw,
    build_texture_image_with_filter, build_texture_image_with_options, linear_to_srgb_u8,
    linear_to_srgb_u8_exact, mip_level_count, srgb_u8_to_linear,
};
pub use normals::{
    NormalMipLengths, build_normal_texture_image_from_raw, build_orm_texture_image_from_raw,
};
pub use streaming::{
    PendingStreamRegistration, SidecarMapKind, StreamReloadSource, StreamSurfaceBound,
    StreamedMipTail, StreamedMipTailData, TextureStreamingState, update_texture_streaming_system,
};

/// Stock `r_mapOverBrightBits` default.
pub const DEFAULT_MAP_OVERBRIGHT_BITS: i32 = 2;

/// ET:Legacy renderer1's stock `r_gamma` (`tr_cvars.c`: `"1.3"`). The reference client applies
/// it through its gamma program even in windowed mode, so matching it is part of the stock look.
pub const DEFAULT_GAMMA: f32 = 1.3;
/// Highest supported anisotropy clamp (`r_ext_max_anisotropy`).
pub const MAX_ANISOTROPY: u16 = 16;
/// Maximum accepted texture dimension (width or height) for decoded/uploaded textures.
pub const MAX_TEXTURE_DIM: u32 = 4096;
/// Default `r_textureStreaming` value (`ET Gold` enables distance-based HD mip streaming).
pub const DEFAULT_TEXTURE_STREAMING: bool = true;
/// Default `r_textureVramBudgetMb` value (`0` = auto-tuned from detected `HardwareTier`).
pub const DEFAULT_TEXTURE_VRAM_BUDGET_MB: u32 = 0;
/// Minimum explicit manual VRAM budget (MiB) for `r_textureVramBudgetMb`.
pub const MIN_TEXTURE_VRAM_BUDGET_MB: u32 = 64;
/// Maximum explicit manual VRAM budget (MiB) for `r_textureVramBudgetMb`.
pub const MAX_TEXTURE_VRAM_BUDGET_MB: u32 = 4096;
/// Selectable VRAM budget presets exposed in **Options → SYSTEM → Graphics** (`0` = Auto).
pub const TEXTURE_VRAM_BUDGET_OPTIONS_MB: &[u32] = &[0, 256, 512, 1024, 2048];
/// Maximum compressed `.dds` payload size accepted from untrusted packs (`64 MiB`).
pub(in crate::render::image_quality) const MAX_COMPRESSED_DDS_BYTES: usize = 64 * 1024 * 1024;
/// Maximum HD texture mip promotions started per frame.
pub const STREAMING_MAX_PROMOTIONS_PER_FRAME: usize = 2;
/// Maximum HD texture mip demotions executed per frame.
pub const STREAMING_MAX_DEMOTIONS_PER_FRAME: usize = 4;
/// Maximum concurrent background mip-streaming decode tasks.
pub const STREAMING_MAX_IN_FLIGHT_DECODES: usize = 4;
/// Minimum seconds between opposite streaming transitions on one texture (zero-thrash hysteresis).
pub const STREAMING_COOLDOWN_SECS: f32 = 0.75;
/// CPU memory cap for compact reduced mip tails kept for instant zero-I/O demotions (64 MiB).
pub const STREAMING_COLD_TAIL_BUDGET_BYTES: usize = 64 * 1024 * 1024;
/// Minimum elapsed seconds between periodic texture-streaming replan ticks (~10 Hz).
pub const STREAMING_PLAN_INTERVAL_SECS: f32 = 0.1;
/// Camera translation distance (units) that triggers an immediate streaming replan.
pub const STREAMING_REPLAN_MOVE_DIST: f32 = 64.0;
