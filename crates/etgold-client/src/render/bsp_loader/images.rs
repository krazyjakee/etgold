//! Image sinks ([`Assets<Image>`] or off-thread [`StagedImages`]) and bounded VFS texture
//! decoding (`.tga`/`.jpg`/`.png`/`.dds`) with the missing-texture checkerboard.

use bevy::asset::{AssetHandleProvider, RenderAssetUsages};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_shader::normalize_shader_name;
use etgold_vfs::Vfs;
use image::{ImageFormat, RgbaImage};

use crate::render::image_quality::MAX_TEXTURE_DIM;
use crate::render::material::repeating_linear_sampler;

/// Supported texture extensions searched in Q3/W:ET priority order.
const TEXTURE_EXTENSIONS: [&str; 6] = ["tga", "jpg", "jpeg", "png", "webp", "dds"];

/// Destination of decoded texture images: [`Assets<Image>`] on the main thread, or
/// [`StagedImages`] on a background map-load worker.
pub trait ImageSink {
    /// Stores `image` and returns its strong handle.
    fn add_image(&mut self, image: Image) -> Handle<Image>;
}

impl ImageSink for Assets<Image> {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        self.add(image)
    }
}

/// [`ImageSink`] for map-load workers: reserves [`Assets<Image>`] handles off the main
/// thread and keeps the decoded images until [`Self::commit`] inserts them on the main thread.
pub struct StagedImages {
    provider: AssetHandleProvider,
    pub(super) pending: Vec<(Handle<Image>, Image)>,
}

impl StagedImages {
    /// Creates a staging sink reserving handles from `images`.
    #[must_use]
    pub fn new(images: &Assets<Image>) -> Self {
        Self {
            provider: images.get_handle_provider(),
            pending: Vec::new(),
        }
    }

    /// Number of staged images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// `true` when nothing was staged.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Creates an empty staging sink sharing the same handle provider for parallel worker shards.
    #[must_use]
    pub fn fork(&self) -> Self {
        Self {
            provider: self.provider.clone(),
            pending: Vec::new(),
        }
    }

    /// Appends every staged image from `other` into `self`.
    pub fn extend(&mut self, other: Self) {
        self.pending.extend(other.pending);
    }

    /// Inserts every staged image under its reserved handle.
    pub fn commit(self, images: &mut Assets<Image>) {
        for (handle, image) in self.pending {
            if images.insert(handle.id(), image).is_err() {
                tracing::warn!("staged map image handle expired before upload");
            }
        }
    }
}

impl ImageSink for StagedImages {
    fn add_image(&mut self, image: Image) -> Handle<Image> {
        let handle = self.provider.reserve_handle().typed::<Image>();
        self.pending.push((handle.clone(), image));
        handle
    }
}

/// Procedurally generate a 64×64 high-contrast magenta / charcoal checkerboard fallback [`Image`].
#[must_use]
pub fn create_missing_texture_image() -> Image {
    const SIZE: u32 = 64;
    const CELL: u32 = 8;
    const MAGENTA: [u8; 4] = [255, 0, 220, 255];
    const CHARCOAL: [u8; 4] = [30, 30, 36, 255];

    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let even = ((x / CELL) + (y / CELL)).is_multiple_of(2);
            data.extend_from_slice(if even { &MAGENTA } else { &CHARCOAL });
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("etgold_missing_checkerboard");
    image
}

/// Maximum decode buffer allocation for untrusted VFS textures (64 MiB).
const MAX_TEXTURE_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
fn texture_decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_TEXTURE_DIM);
    limits.max_image_height = Some(MAX_TEXTURE_DIM);
    limits.max_alloc = Some(MAX_TEXTURE_DECODE_ALLOC);
    limits
}

fn decode_with_limits(bytes: &[u8], format: Option<ImageFormat>) -> Option<RgbaImage> {
    let mut reader = match format {
        Some(fmt) => image::ImageReader::with_format(std::io::Cursor::new(bytes), fmt),
        None => image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?,
    };
    reader.limits(texture_decode_limits());
    let rgba = reader.decode().ok()?.into_rgba8();
    if rgba.width() == 0
        || rgba.height() == 0
        || rgba.width() > MAX_TEXTURE_DIM
        || rgba.height() > MAX_TEXTURE_DIM
    {
        return None;
    }
    Some(rgba)
}

/// Decodes `.tga` / `.jpg` / `.png` / `.dds` bytes to RGBA8, enforcing dimension and allocation
/// limits on untrusted assets. TGA has no magic header, so the filename extension is tried
/// first, then magic-byte sniffing.
#[must_use]
pub fn decode_rgba(bytes: &[u8], path: &str) -> Option<RgbaImage> {
    if let Some((_, ext)) = path.rsplit_once('.')
        && let Some(fmt) = ImageFormat::from_extension(ext)
        && let Some(rgba) = decode_with_limits(bytes, Some(fmt))
    {
        return Some(rgba);
    }
    decode_with_limits(bytes, None)
}

fn vfs_texture_candidates(path: &str) -> Option<Vec<String>> {
    let trimmed = path.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('$') {
        return None;
    }
    let stem = normalize_shader_name(&trimmed);
    let mut candidates = Vec::with_capacity(TEXTURE_EXTENSIONS.len() + 1);
    if trimmed.contains('.') {
        candidates.push(trimmed);
    }
    for ext in TEXTURE_EXTENSIONS {
        let candidate = format!("{stem}.{ext}");
        if !candidates
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&candidate))
        {
            candidates.push(candidate);
        }
    }
    Some(candidates)
}

/// Reads the raw bytes of the highest-precedence VFS texture file matching `path` (`.tga`, `.jpg`,
/// `.jpeg`, `.png`, `.webp`, `.dds`), returning `(resolved_vfs_path, bytes)`.
pub(crate) fn read_vfs_texture_bytes(vfs: &Vfs, path: &str) -> Option<(String, Vec<u8>)> {
    let candidates = vfs_texture_candidates(path)?;
    vfs.read_first_by_layer_precedence(&candidates)
        .ok()
        .map(|(resolved, bytes)| (resolved.to_owned(), bytes))
}

/// Returns the per-file provenance fingerprint of the highest-precedence VFS texture file
/// matching `path`, using the exact same candidate list and layer-precedence resolution as
/// [`read_vfs_texture_bytes`].
#[must_use]
pub(crate) fn fingerprint_vfs_texture(vfs: &Vfs, path: &str) -> Option<u64> {
    let candidates = vfs_texture_candidates(path)?;
    vfs.fingerprint_first_by_layer_precedence(&candidates)
}

/// Attempt to read and decode an image (`.tga`, `.jpg`, `.jpeg`, `.png`, `.dds`) from `Vfs`.
///
/// Resolves across VFS layers in precedence order first so higher-priority paks (such as HD
/// texture packs or mods shipping `.jpg` overrides for stock `.tga` textures) always win over
/// lower-priority paks, while ties within the same layer prefer the requested extension and then
/// [`TEXTURE_EXTENSIONS`].
pub(crate) fn decode_rgba_from_vfs(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    let candidates = vfs_texture_candidates(path)?;

    // Prefer highest-precedence VFS layer across all candidate extensions.
    let mut failed_candidate: Option<String> = None;
    if let Ok((resolved, bytes)) = vfs.read_first_by_layer_precedence(&candidates) {
        if let Some(rgba) = decode_rgba(&bytes, resolved) {
            return Some(rgba);
        }
        failed_candidate = Some(resolved.to_owned());
    }

    // Fallback: if the winning override failed to decode, try the remaining candidates so a
    // malformed override degrades gracefully to another extension.
    for candidate in &candidates {
        if failed_candidate
            .as_deref()
            .is_some_and(|failed| failed.eq_ignore_ascii_case(candidate))
        {
            continue;
        }
        if vfs.exists(candidate)
            && let Ok(bytes) = vfs.read_bytes(candidate)
            && let Some(rgba) = decode_rgba(&bytes, candidate)
        {
            return Some(rgba);
        }
    }

    None
}
