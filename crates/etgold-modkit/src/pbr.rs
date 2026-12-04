//! Offline cosmetic PBR sidecar validator and deterministic `.pk3` packager (#16).
//!
//! Validates directories of authored PBR sidecars (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`) against
//! ETGold's `sv_pure 1`-safe cosmetic rules, normal-map tangent-Z sanity, power-of-two /
//! aspect-ratio checks, and VRAM budgets, then packages them into deterministic
//! `z_etgold_pbr_v<N>.pk3` archives.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use image::{ImageFormat, ImageReader, RgbaImage};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

use crate::manifest::check_pk3_path;
use crate::{BuildReport, ModkitError};

/// Allowed cosmetic-only PBR sidecar suffixes (matching `etgold-client`'s sidecar loader).
pub const PBR_SIDECAR_SUFFIXES: [&str; 6] = ["_n", "_r", "_m", "_h", "_ao", "_orm"];

/// Supported PBR sidecar image extensions in precedence order.
pub const PBR_SIDECAR_IMAGE_EXTS: [&str; 4] = ["png", "tga", "jpg", "dds"];

/// Root-level documentation files permitted inside a PBR sidecar pack alongside sidecars.
const ALLOWED_ROOT_DOCS: [&str; 2] = ["CREDITS.md", "README.md"];

/// Maximum raw file size (64 MiB) accepted for a single sidecar texture.
pub const MAX_SIDECAR_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum edge dimension accepted for a single sidecar texture.
pub const MAX_SIDECAR_DIM: u32 = 4096;

/// Default maximum total uncompressed RGBA footprint (512 MiB).
pub const DEFAULT_MAX_UNCOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;

/// Default maximum estimated BC-compressed GPU VRAM footprint with mipmaps (256 MiB).
pub const DEFAULT_MAX_VRAM_BUDGET_BYTES: u64 = 256 * 1024 * 1024;

/// Output buffer size for streaming deterministic `.pk3` writes (256 KiB).
const PK3_WRITE_BUF_BYTES: usize = 256 * 1024;

/// Recognized cosmetic PBR sidecar channel role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PbrSuffix {
    /// `_n`: tangent-space normal map (BC5 / RGBA8).
    Normal,
    /// `_r`: linear perceptual roughness map (BC4 / R8).
    Roughness,
    /// `_m`: linear metallic mask (BC4 / R8).
    Metallic,
    /// `_h`: linear POM height map (BC4 / R8).
    Height,
    /// `_ao`: indirect ambient occlusion map (BC4 / R8).
    Ao,
    /// `_orm`: packed `R = AO`, `G = Roughness`, `B = Metallic` (BC7 / RGBA8).
    Orm,
}

impl PbrSuffix {
    /// Canonical filename suffix string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "_n",
            Self::Roughness => "_r",
            Self::Metallic => "_m",
            Self::Height => "_h",
            Self::Ao => "_ao",
            Self::Orm => "_orm",
        }
    }

    /// Parses a canonical sidecar suffix.
    #[must_use]
    pub fn from_suffix(suffix: &str) -> Option<Self> {
        match suffix {
            "_n" => Some(Self::Normal),
            "_r" => Some(Self::Roughness),
            "_m" => Some(Self::Metallic),
            "_h" => Some(Self::Height),
            "_ao" => Some(Self::Ao),
            "_orm" => Some(Self::Orm),
            _ => None,
        }
    }

    /// Bytes per 4x4 block when uploaded as BC5/BC7 (`16`) or BC4 (`8`).
    #[must_use]
    pub const fn bc_bytes_per_block(self) -> u64 {
        match self {
            Self::Normal | Self::Orm => 16,
            Self::Roughness | Self::Metallic | Self::Height | Self::Ao => 8,
        }
    }
}

/// Validation constraints for [`validate_pbr_sidecar_dir`] and [`build_pbr_sidecar_pk3`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbrValidationConfig {
    /// Optional directory containing reference base diffuse textures for aspect-ratio checks.
    pub reference_diffuse_dir: Option<PathBuf>,
    /// Maximum allowed sum of decoded RGBA pixel bytes across all sidecar textures.
    pub max_uncompressed_bytes: u64,
    /// Maximum allowed estimated BC-compressed GPU VRAM footprint (including mip chain).
    pub max_vram_budget_bytes: u64,
    /// Reject sidecars whose width or height is not a power of two.
    pub require_power_of_two: bool,
    /// Fail instead of warning when a `_n` normal map's blue channel is not predominantly `> 128`.
    pub fail_on_bad_normal_z: bool,
}

impl Default for PbrValidationConfig {
    fn default() -> Self {
        Self {
            reference_diffuse_dir: None,
            max_uncompressed_bytes: DEFAULT_MAX_UNCOMPRESSED_BYTES,
            max_vram_budget_bytes: DEFAULT_MAX_VRAM_BUDGET_BYTES,
            require_power_of_two: true,
            fail_on_bad_normal_z: true,
        }
    }
}

/// Metrics recorded for a single validated PBR sidecar file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbrSidecarFile {
    /// Archive-relative path inside the `.pk3`.
    pub pk3_path: String,
    /// Normalized lowercase base texture path without suffix or extension.
    pub base_texture: String,
    /// Sidecar channel suffix.
    pub suffix: PbrSuffix,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Source file byte length on disk.
    pub source_bytes: u64,
    /// Decoded RGBA8 byte footprint (`width * height * 4`).
    pub uncompressed_bytes: u64,
    /// Estimated BC4/BC5/BC7 GPU VRAM footprint including `4/3` mipmap factor.
    pub estimated_bc_vram_bytes: u64,
}

/// Summary produced by [`validate_pbr_sidecar_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbrValidationReport {
    /// Validated sidecar image entries sorted by `pk3_path`.
    pub files: Vec<PbrSidecarFile>,
    /// Root documentation files (`CREDITS.md`, `README.md`) included in the pack.
    pub metadata_files: Vec<String>,
    /// Total compressed/raw source bytes on disk across all validated entries.
    pub total_source_bytes: u64,
    /// Total decoded RGBA8 bytes across all sidecar images.
    pub total_uncompressed_bytes: u64,
    /// Total estimated BC-compressed GPU VRAM footprint (including mip chain).
    pub estimated_bc_vram_bytes: u64,
    /// Non-fatal validation warnings.
    pub warnings: Vec<String>,
}

/// Result of [`build_pbr_sidecar_pk3`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PbrBuildReport {
    /// Written `.pk3` path and sorted entry list.
    pub build: BuildReport,
    /// Validation metrics for the packaged sidecars.
    pub validation: PbrValidationReport,
}

/// Parses an archive-relative path into `(normalized_base_texture, suffix, lowercase_ext)` when
/// it names a valid cosmetic PBR sidecar image.
#[must_use]
pub fn parse_pbr_sidecar_path(rel_path: &str) -> Option<(String, PbrSuffix, &'static str)> {
    let cleaned = rel_path.trim();
    if check_pk3_path(cleaned).is_err() || cleaned.contains(':') {
        return None;
    }
    let (stem, ext) = cleaned.rsplit_once('.')?;
    let ext_lower = PBR_SIDECAR_IMAGE_EXTS
        .iter()
        .copied()
        .find(|candidate| candidate.eq_ignore_ascii_case(ext))?;
    let stem_lower = stem.to_ascii_lowercase();
    let (base, suffix) = PBR_SIDECAR_SUFFIXES.iter().find_map(|&sfx| {
        stem_lower
            .strip_suffix(sfx)
            .and_then(|base| PbrSuffix::from_suffix(sfx).map(|parsed| (base, parsed)))
    })?;
    if base.is_empty() || base.ends_with('/') {
        return None;
    }
    Some((base.to_owned(), suffix, ext_lower))
}

/// Validates a cosmetic PBR sidecar directory against naming, format, normal-map Z-channel,
/// power-of-two, aspect-ratio, and VRAM budget constraints.
///
/// # Errors
/// Returns [`ModkitError`] if the directory is unreadable, contains non-sidecar / base-game
/// diffuse files, fails image decoding or dimension sanity, fails normal-map Z-channel checks
/// (when `config.fail_on_bad_normal_z` is enabled), or exceeds configured memory budgets.
pub fn validate_pbr_sidecar_dir(
    sidecar_dir: &Path,
    config: &PbrValidationConfig,
) -> Result<PbrValidationReport, ModkitError> {
    if !sidecar_dir.is_dir() {
        return Err(ModkitError::Content(format!(
            "{} is not a directory",
            sidecar_dir.display()
        )));
    }

    let mut raw_paths = Vec::new();
    collect_files_bounded(sidecar_dir, &mut raw_paths)?;
    raw_paths.sort();

    let mut seen_lower: BTreeMap<String, String> = BTreeMap::new();
    let mut seen_channels: BTreeMap<(String, PbrSuffix), String> = BTreeMap::new();
    let mut base_aspect_dims: BTreeMap<String, (u32, u32)> = BTreeMap::new();
    let mut ref_dims_cache: BTreeMap<String, Option<(u32, u32)>> = BTreeMap::new();

    let mut files = Vec::new();
    let mut metadata_files = Vec::new();
    let mut warnings = Vec::new();
    let mut total_source_bytes = 0u64;
    let mut total_uncompressed_bytes = 0u64;
    let mut estimated_bc_vram_bytes = 0u64;

    for full_path in raw_paths {
        let rel = full_path.strip_prefix(sidecar_dir).map_err(|_| {
            ModkitError::Content(format!("{} escapes sidecar root", full_path.display()))
        })?;
        let rel_str = path_to_pk3_rel(rel, &full_path)?;
        check_pk3_path(&rel_str).map_err(ModkitError::Content)?;

        if let Some(existing) = seen_lower.insert(rel_str.to_ascii_lowercase(), rel_str.clone()) {
            return Err(ModkitError::Content(format!(
                "case-insensitive path collision between '{existing}' and '{rel_str}'"
            )));
        }

        let source_bytes = fs::metadata(&full_path).map_err(io_err(&full_path))?.len();
        if ALLOWED_ROOT_DOCS.contains(&rel_str.as_str()) {
            total_source_bytes = total_source_bytes.saturating_add(source_bytes);
            metadata_files.push(rel_str);
            continue;
        }

        let Some((base_texture, suffix, ext)) = parse_pbr_sidecar_path(&rel_str) else {
            return Err(ModkitError::Content(format!(
                "rejected non-sidecar file '{rel_str}': only cosmetic PBR sidecars \
                 (_n/_r/_m/_h/_ao/_orm with png/tga/jpg/dds) and root CREDITS.md/README.md \
                 are permitted (never bundle base-game diffuse textures or shaders)"
            )));
        };

        if let Some(existing) =
            seen_channels.insert((base_texture.clone(), suffix), rel_str.clone())
        {
            return Err(ModkitError::Content(format!(
                "duplicate sidecar channel '{}' for '{base_texture}': '{existing}' and '{rel_str}'",
                suffix.as_str()
            )));
        }

        if source_bytes == 0 {
            return Err(ModkitError::Content(format!(
                "empty sidecar image '{rel_str}'"
            )));
        }
        let (width, height, normal_rgba) = if suffix == PbrSuffix::Normal {
            let rgba = decode_image_bounded(&full_path, ext, &rel_str)?;
            let (w, h) = rgba.dimensions();
            (w, h, Some(rgba))
        } else {
            let (w, h) = read_image_dimensions_bounded(&full_path, ext, &rel_str)?;
            (w, h, None)
        };

        if config.require_power_of_two && (!width.is_power_of_two() || !height.is_power_of_two()) {
            return Err(ModkitError::Content(format!(
                "sidecar '{rel_str}' has non-power-of-two dimensions {width}x{height}"
            )));
        }

        if let Some(&(prev_w, prev_h)) = base_aspect_dims.get(&base_texture) {
            if !same_aspect_ratio(width, height, prev_w, prev_h) {
                return Err(ModkitError::Content(format!(
                    "sidecar '{rel_str}' ({width}x{height}) aspect ratio mismatches sibling \
                     sidecar for '{base_texture}' ({prev_w}x{prev_h})"
                )));
            }
        } else {
            base_aspect_dims.insert(base_texture.clone(), (width, height));
        }

        if let Some(ref_dir) = config.reference_diffuse_dir.as_deref() {
            let ref_dims = match ref_dims_cache.get(&base_texture) {
                Some(cached) => *cached,
                None => {
                    let loaded = find_reference_diffuse_dims(ref_dir, &base_texture)?;
                    ref_dims_cache.insert(base_texture.clone(), loaded);
                    loaded
                }
            };
            if let Some((rw, rh)) = ref_dims {
                if !same_aspect_ratio(width, height, rw, rh) {
                    return Err(ModkitError::Content(format!(
                        "sidecar '{rel_str}' ({width}x{height}) aspect ratio mismatches \
                         reference diffuse '{base_texture}' ({rw}x{rh})"
                    )));
                }
                if width < rw || height < rh {
                    warnings.push(format!(
                        "'{rel_str}' ({width}x{height}) is lower resolution than reference \
                         diffuse '{base_texture}' ({rw}x{rh})"
                    ));
                }
            }
        }

        if let Some(rgba) = normal_rgba
            && let Some(issue) = check_normal_map_z_channel(&rgba, &rel_str)
        {
            if config.fail_on_bad_normal_z {
                return Err(ModkitError::Content(issue));
            }
            warnings.push(issue);
        }

        let uncompressed_bytes = u64::from(width) * u64::from(height) * 4;
        let estimated_bc = estimate_bc_vram_with_mips(width, height, suffix);
        total_source_bytes = total_source_bytes.saturating_add(source_bytes);
        total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(uncompressed_bytes);
        estimated_bc_vram_bytes = estimated_bc_vram_bytes.saturating_add(estimated_bc);

        files.push(PbrSidecarFile {
            pk3_path: rel_str,
            base_texture,
            suffix,
            width,
            height,
            source_bytes,
            uncompressed_bytes,
            estimated_bc_vram_bytes: estimated_bc,
        });
    }

    if files.is_empty() {
        return Err(ModkitError::Content(format!(
            "sidecar directory '{}' contains no valid PBR sidecar textures",
            sidecar_dir.display()
        )));
    }

    if total_uncompressed_bytes > config.max_uncompressed_bytes {
        return Err(ModkitError::Content(format!(
            "uncompressed RGBA footprint {total_uncompressed_bytes} bytes exceeds budget of {} \
             bytes",
            config.max_uncompressed_bytes
        )));
    }
    if estimated_bc_vram_bytes > config.max_vram_budget_bytes {
        return Err(ModkitError::Content(format!(
            "estimated BC VRAM footprint {estimated_bc_vram_bytes} bytes exceeds budget of {} \
             bytes",
            config.max_vram_budget_bytes
        )));
    }

    Ok(PbrValidationReport {
        files,
        metadata_files,
        total_source_bytes,
        total_uncompressed_bytes,
        estimated_bc_vram_bytes,
        warnings,
    })
}

/// Validates `sidecar_dir` and packages it deterministically into
/// `<out_dir>/z_etgold_pbr_v<version>.pk3`.
///
/// # Errors
/// Returns [`ModkitError`] if `version == 0`, validation fails, or writing the `.pk3` fails.
pub fn build_pbr_sidecar_pk3(
    sidecar_dir: &Path,
    out_dir: &Path,
    version: u32,
    config: &PbrValidationConfig,
) -> Result<PbrBuildReport, ModkitError> {
    if version == 0 {
        return Err(ModkitError::Content(
            "PBR pack version must be >= 1".to_owned(),
        ));
    }
    let validation = validate_pbr_sidecar_dir(sidecar_dir, config)?;

    let mut archive_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    for entry in &validation.files {
        archive_files.insert(entry.pk3_path.clone(), sidecar_dir.join(&entry.pk3_path));
    }
    for doc in &validation.metadata_files {
        archive_files.insert(doc.clone(), sidecar_dir.join(doc));
    }

    fs::create_dir_all(out_dir).map_err(io_err(out_dir))?;
    let pk3 = out_dir.join(format!("z_etgold_pbr_v{version}.pk3"));
    write_deterministic_pk3(&pk3, &archive_files)?;
    tracing::info!(
        path = %pk3.display(),
        sidecars = validation.files.len(),
        vram_bytes = validation.estimated_bc_vram_bytes,
        "wrote PBR sidecar pk3"
    );
    Ok(PbrBuildReport {
        build: BuildReport {
            pk3,
            entries: archive_files.into_keys().collect(),
        },
        validation,
    })
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> ModkitError + '_ {
    move |source| ModkitError::Io {
        path: path.to_owned(),
        source,
    }
}

fn collect_files_bounded(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), ModkitError> {
    for entry in fs::read_dir(dir).map_err(io_err(dir))? {
        let entry = entry.map_err(io_err(dir))?;
        let path = entry.path();
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let file_type = entry.file_type().map_err(io_err(&path))?;
        if file_type.is_dir() {
            collect_files_bounded(&path, out)?;
        } else if file_type.is_file() {
            let len = entry.metadata().map_err(io_err(&path))?.len();
            if len > MAX_SIDECAR_FILE_BYTES {
                return Err(ModkitError::Content(format!(
                    "{} is {len} bytes, over the {MAX_SIDECAR_FILE_BYTES}-byte sidecar limit",
                    path.display()
                )));
            }
            out.push(path);
        } else {
            return Err(ModkitError::Content(format!(
                "non-regular file '{}' is not permitted in a PBR sidecar pack",
                path.display()
            )));
        }
    }
    Ok(())
}

fn path_to_pk3_rel(rel: &Path, full_path: &Path) -> Result<String, ModkitError> {
    let parts = rel
        .components()
        .map(|c| c.as_os_str().to_str())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| {
            ModkitError::Content(format!("{} is not a UTF-8 path", full_path.display()))
        })?;
    Ok(parts.join("/"))
}

fn open_image_reader(
    path: &Path,
    ext: &str,
    label: &str,
) -> Result<ImageReader<BufReader<fs::File>>, ModkitError> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDECAR_DIM);
    limits.max_image_height = Some(MAX_SIDECAR_DIM);
    limits.max_alloc = Some(64 << 20);

    let file = fs::File::open(path).map_err(io_err(path))?;
    let buffered = BufReader::new(file);
    let mut reader = match ImageFormat::from_extension(ext) {
        Some(fmt) => ImageReader::with_format(buffered, fmt),
        None => ImageReader::new(buffered)
            .with_guessed_format()
            .map_err(|e| ModkitError::Content(format!("failed to sniff '{label}': {e}")))?,
    };
    reader.limits(limits);
    Ok(reader)
}

fn check_image_dims(w: u32, h: u32, label: &str) -> Result<(u32, u32), ModkitError> {
    if w == 0 || h == 0 || w > MAX_SIDECAR_DIM || h > MAX_SIDECAR_DIM {
        return Err(ModkitError::Content(format!(
            "image '{label}' has out-of-bounds dimensions {w}x{h} (must be 1..={MAX_SIDECAR_DIM})"
        )));
    }
    Ok((w, h))
}

fn read_image_dimensions_bounded(
    path: &Path,
    ext: &str,
    label: &str,
) -> Result<(u32, u32), ModkitError> {
    let (w, h) = open_image_reader(path, ext, label)?
        .into_dimensions()
        .map_err(|e| ModkitError::Content(format!("invalid image '{label}': {e}")))?;
    check_image_dims(w, h, label)
}

fn decode_image_bounded(path: &Path, ext: &str, label: &str) -> Result<RgbaImage, ModkitError> {
    let img = open_image_reader(path, ext, label)?
        .decode()
        .map_err(|e| ModkitError::Content(format!("invalid image '{label}': {e}")))?
        .to_rgba8();
    let (w, h) = img.dimensions();
    check_image_dims(w, h, label)?;
    Ok(img)
}

fn find_reference_diffuse_dims(
    ref_dir: &Path,
    base_texture: &str,
) -> Result<Option<(u32, u32)>, ModkitError> {
    for ext in PBR_SIDECAR_IMAGE_EXTS {
        let candidate = ref_dir.join(format!("{base_texture}.{ext}"));
        let Ok(meta) = fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SIDECAR_FILE_BYTES {
            continue;
        }
        let label = candidate.display().to_string();
        let dims = read_image_dimensions_bounded(&candidate, ext, &label)?;
        return Ok(Some(dims));
    }
    Ok(None)
}

fn same_aspect_ratio(w1: u32, h1: u32, w2: u32, h2: u32) -> bool {
    u64::from(w1) * u64::from(h2) == u64::from(h1) * u64::from(w2)
}

fn check_normal_map_z_channel(img: &RgbaImage, label: &str) -> Option<String> {
    let (w, h) = img.dimensions();
    let total = u64::from(w) * u64::from(h);
    if total == 0 {
        return Some(format!("normal map '{label}' has zero pixels"));
    }
    let mut positive_z = 0u64;
    let mut sum_z = 0u64;
    for px in img.pixels() {
        let z = px.0[2];
        if z > 128 {
            positive_z += 1;
        }
        sum_z += u64::from(z);
    }
    let mean_z = sum_z as f64 / total as f64;
    if positive_z * 2 <= total || mean_z <= 128.0 {
        Some(format!(
            "normal map '{label}' failed tangent-Z sanity: only {positive_z}/{total} pixels \
             have B > 128 (mean B = {mean_z:.1}); expected tangent-space normal map (+Z out)"
        ))
    } else {
        None
    }
}

fn estimate_bc_vram_with_mips(width: u32, height: u32, suffix: PbrSuffix) -> u64 {
    let blocks_x = u64::from(width.div_ceil(4));
    let blocks_y = u64::from(height.div_ceil(4));
    let base_bytes = blocks_x * blocks_y * suffix.bc_bytes_per_block();
    base_bytes.saturating_mul(4).div_ceil(3)
}

fn write_deterministic_pk3(
    path: &Path,
    files: &BTreeMap<String, PathBuf>,
) -> Result<(), ModkitError> {
    let zip_err = |e: zip::result::ZipError| ModkitError::Zip {
        path: path.to_owned(),
        message: e.to_string(),
    };
    let tmp = path.with_extension("pk3.tmp");
    let file = fs::File::create(&tmp).map_err(io_err(&tmp))?;
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::default())
        .unix_permissions(0o644);
    let write_res = (|| {
        let mut zw = ZipWriter::new(BufWriter::with_capacity(PK3_WRITE_BUF_BYTES, file));
        let mut copy_buf = vec![0u8; 64 * 1024];
        for (name, src_path) in files {
            zw.start_file(name.as_str(), options).map_err(&zip_err)?;
            copy_file_to_zip(src_path, &mut zw, &tmp, &mut copy_buf)?;
        }
        let mut writer = zw.finish().map_err(&zip_err)?;
        writer.flush().map_err(io_err(&tmp))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    fs::rename(&tmp, path).map_err(io_err(path))
}

fn copy_file_to_zip(
    src_path: &Path,
    dst: &mut impl Write,
    dst_path: &Path,
    buf: &mut [u8],
) -> Result<(), ModkitError> {
    let mut src = fs::File::open(src_path).map_err(io_err(src_path))?;
    loop {
        let n = match src.read(buf) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(io_err(src_path)(err)),
        };
        dst.write_all(&buf[..n]).map_err(io_err(dst_path))?;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use image::Rgba;
    use zip::ZipArchive;

    use super::*;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "etgold-modkit-pbr-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_png(path: &Path, w: u32, h: u32, pixel: [u8; 4]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        RgbaImage::from_pixel(w, h, Rgba(pixel))
            .save_with_format(path, ImageFormat::Png)
            .expect("write png");
    }

    fn write_valid_radar_sample(root: &Path) {
        write_png(
            &root.join("textures/radar/road_n.png"),
            16,
            16,
            [128, 128, 255, 255],
        );
        write_png(
            &root.join("textures/radar/road_r.png"),
            16,
            16,
            [180, 180, 180, 255],
        );
        write_png(
            &root.join("textures/radar/road_m.png"),
            16,
            16,
            [0, 0, 0, 255],
        );
        write_png(
            &root.join("textures/radar/road_h.png"),
            16,
            16,
            [120, 120, 120, 255],
        );
        write_png(
            &root.join("textures/radar/road_ao.png"),
            16,
            16,
            [220, 220, 220, 255],
        );
        write_png(
            &root.join("models/mapobjects/radar/radar_dish_orm.png"),
            32,
            32,
            [230, 90, 240, 255],
        );
        fs::write(root.join("CREDITS.md"), b"CC0 authored PBR sidecars\n").expect("credits");
        fs::write(root.join("README.md"), b"Wurzburg Radar PBR pilot\n").expect("readme");
    }

    #[test]
    fn parses_valid_and_invalid_sidecar_paths() {
        assert_eq!(
            parse_pbr_sidecar_path("textures/radar/road_n.png"),
            Some(("textures/radar/road".to_owned(), PbrSuffix::Normal, "png"))
        );
        assert_eq!(
            parse_pbr_sidecar_path("models/mapobjects/radar/dish_ORM.TGA"),
            Some((
                "models/mapobjects/radar/dish".to_owned(),
                PbrSuffix::Orm,
                "tga"
            ))
        );
        assert!(parse_pbr_sidecar_path("textures/radar/road.png").is_none());
        assert!(parse_pbr_sidecar_path("textures/radar/_n.png").is_none());
        assert!(parse_pbr_sidecar_path("../escape_n.png").is_none());
        assert!(parse_pbr_sidecar_path("scripts/radar.shader").is_none());
    }

    #[test]
    fn valid_sidecar_dir_passes_validation_and_computes_budgets() {
        let dir = TempDir::new("valid");
        write_valid_radar_sample(&dir.0);

        let report = validate_pbr_sidecar_dir(&dir.0, &PbrValidationConfig::default())
            .expect("valid sidecar dir");
        assert_eq!(report.files.len(), 6);
        assert_eq!(report.metadata_files, vec!["CREDITS.md", "README.md"]);
        assert!(report.warnings.is_empty());
        // 5 * (16*16*4) + 1 * (32*32*4) = 5120 + 4096 = 9216 bytes
        assert_eq!(report.total_uncompressed_bytes, 9216);
        assert!(report.estimated_bc_vram_bytes > 0);
    }

    #[test]
    fn rejects_diffuse_and_unrecognized_files() {
        let dir = TempDir::new("diffuse");
        write_valid_radar_sample(&dir.0);
        write_png(
            &dir.0.join("textures/radar/road.png"),
            16,
            16,
            [90, 90, 90, 255],
        );

        let err = validate_pbr_sidecar_dir(&dir.0, &PbrValidationConfig::default())
            .expect_err("base diffuse must be rejected");
        assert!(err.to_string().contains("non-sidecar file"));
    }

    #[test]
    fn checks_normal_map_z_channel_strict_and_warning_modes() {
        let dir = TempDir::new("bad-normal");
        write_png(
            &dir.0.join("textures/radar/wall_n.png"),
            16,
            16,
            [128, 128, 32, 255],
        );

        let strict_err = validate_pbr_sidecar_dir(&dir.0, &PbrValidationConfig::default())
            .expect_err("bad normal Z must fail in strict mode");
        assert!(strict_err.to_string().contains("tangent-Z sanity"));

        let warn_cfg = PbrValidationConfig {
            fail_on_bad_normal_z: false,
            ..PbrValidationConfig::default()
        };
        let warn_report = validate_pbr_sidecar_dir(&dir.0, &warn_cfg)
            .expect("bad normal Z should warn when fail_on_bad_normal_z is false");
        assert_eq!(warn_report.warnings.len(), 1);
        assert!(warn_report.warnings[0].contains("tangent-Z sanity"));
    }

    #[test]
    fn enforces_vram_and_uncompressed_budgets() {
        let dir = TempDir::new("budget");
        write_png(
            &dir.0.join("textures/radar/road_n.png"),
            64,
            64,
            [128, 128, 255, 255],
        );

        let vram_cfg = PbrValidationConfig {
            max_vram_budget_bytes: 1024,
            ..PbrValidationConfig::default()
        };
        let vram_err = validate_pbr_sidecar_dir(&dir.0, &vram_cfg)
            .expect_err("VRAM budget overflow must fail");
        assert!(vram_err.to_string().contains("estimated BC VRAM footprint"));

        let raw_cfg = PbrValidationConfig {
            max_uncompressed_bytes: 1024,
            ..PbrValidationConfig::default()
        };
        let raw_err = validate_pbr_sidecar_dir(&dir.0, &raw_cfg)
            .expect_err("uncompressed budget overflow must fail");
        assert!(raw_err.to_string().contains("uncompressed RGBA footprint"));
    }

    #[test]
    fn validates_aspect_ratio_against_reference_diffuse_dir() {
        let dir = TempDir::new("aspect-sidecar");
        let ref_dir = TempDir::new("aspect-ref");
        write_png(
            &dir.0.join("textures/radar/stone_n.png"),
            32,
            16,
            [128, 128, 255, 255],
        );
        write_png(
            &ref_dir.0.join("textures/radar/stone.png"),
            64,
            64,
            [140, 130, 120, 255],
        );

        let cfg = PbrValidationConfig {
            reference_diffuse_dir: Some(ref_dir.0.clone()),
            ..PbrValidationConfig::default()
        };
        let err = validate_pbr_sidecar_dir(&dir.0, &cfg)
            .expect_err("mismatched aspect ratio vs diffuse must fail");
        assert!(err.to_string().contains("aspect ratio mismatches"));

        // Matching 1:1 aspect ratio at half resolution passes with a resolution warning.
        write_png(
            &dir.0.join("textures/radar/stone_n.png"),
            32,
            32,
            [128, 128, 255, 255],
        );
        let report = validate_pbr_sidecar_dir(&dir.0, &cfg).expect("matching aspect passes");
        assert_eq!(report.warnings.len(), 1);
        assert!(report.warnings[0].contains("lower resolution"));
    }

    #[test]
    fn rejects_non_power_of_two_when_required() {
        let dir = TempDir::new("npot");
        write_png(
            &dir.0.join("textures/radar/wood_r.png"),
            24,
            16,
            [170, 170, 170, 255],
        );

        let err = validate_pbr_sidecar_dir(&dir.0, &PbrValidationConfig::default())
            .expect_err("non-POT dimensions must fail");
        assert!(err.to_string().contains("non-power-of-two"));
    }

    #[test]
    fn build_pbr_sidecar_pk3_is_deterministic_and_readable() {
        let src = TempDir::new("build-src");
        let out_a = TempDir::new("build-out-a");
        let out_b = TempDir::new("build-out-b");
        write_valid_radar_sample(&src.0);

        let cfg = PbrValidationConfig::default();
        let rep_a = build_pbr_sidecar_pk3(&src.0, &out_a.0, 1, &cfg).expect("build pk3 A");
        let rep_b = build_pbr_sidecar_pk3(&src.0, &out_b.0, 1, &cfg).expect("build pk3 B");

        assert_eq!(rep_a.build.pk3, out_a.0.join("z_etgold_pbr_v1.pk3"));
        assert_eq!(rep_a.build.entries, rep_b.build.entries);
        assert_eq!(
            fs::read(&rep_a.build.pk3).expect("read A"),
            fs::read(&rep_b.build.pk3).expect("read B"),
            "PBR pk3 build must be byte-identical across runs"
        );

        let mut archive = ZipArchive::new(fs::File::open(&rep_a.build.pk3).expect("open pk3"))
            .expect("valid zip");
        assert_eq!(archive.len(), 8);
        let mut credits = String::new();
        archive
            .by_name("CREDITS.md")
            .expect("CREDITS.md in pk3")
            .read_to_string(&mut credits)
            .expect("read credits");
        assert!(credits.contains("CC0"));
    }
}
