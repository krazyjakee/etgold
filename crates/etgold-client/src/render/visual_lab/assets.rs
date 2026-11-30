//! Visual Lab map-derived runtime assets: [`VisualLabRuntimeAssets`], adaptive Bezier patch
//! tessellation (`#199`), the local cosmetic PBR sidecar loader (`#202`), sky-derived IBL cubemap
//! synthesis (`#188`), the `SkyCeilingMap` GPU texture (`#194`) and the per-map refresh system.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
};
use etgold_bsp::{BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_shader::normalize_shader_name;
use etgold_shader::sky::skybox_face_paths;
use image::RgbaImage;
use zip::ZipArchive;

use super::{
    CachedEffectiveVisualLab, IblProbeMode, VisualLabConfig, VisualLabDiagnostics,
    canonical_map_stem,
};
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource, decode_rgba_from_vfs};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::fog::GlobalFogState;
use crate::render::lighting::{
    DEFAULT_LIGHTMAP_OVERBRIGHT, f32_to_f16_bits, find_map_sun_light,
    sun_base_illuminance_from_intensity,
};
use crate::render::presets::RenderSettings;
use crate::render::sky::{
    PrefetchedSkyFarbox, SkyPortalState, select_sky_shader, sky_cloud_stages,
};
use crate::vfx::weather::build_weather_ceiling_texture;
use crate::vfx::{HanabiTextureBindGeneration, SkyCeilingMap, WeatherConfig, WeatherKind};

/// Maximum raw file size (bytes) read from `<homepath>/etgold_pbr/` for a single cosmetic
/// sidecar texture before decoding (`#360`).
const MAX_SIDECAR_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Projected patch vertex budget ceiling for adaptive Bezier tessellation (`#199`).
pub const MAX_ADAPTIVE_PATCH_VERTICES: usize = 250_000;

/// Allowed cosmetic-only PBR sidecar suffixes (`#202`, `#14`). Never includes diffuse or alpha
/// overrides. `_orm` packs `R = AO`, `G = Roughness`, `B = Metallic`.
pub const ALLOWED_PBR_SIDECAR_SUFFIXES: [&str; 6] = ["_n", "_r", "_m", "_h", "_ao", "_orm"];

/// Subdirectory under `fs_homepath` scanned for user-installed cosmetic PBR sidecar packs (`#202`).
pub const PBR_SIDECAR_SUBDIR: &str = "etgold_pbr";

/// Default linear interior reflection probe bounce radiance for sheltered bunkers/tunnels when
/// no BSP lightgrid is available (`#10`).
pub const DEFAULT_INTERIOR_PROBE_RADIANCE: Vec3 = Vec3::new(0.08, 0.075, 0.068);

/// Runtime GPU textures and metadata owned by Visual Lab across the active map.
#[derive(Resource, Debug, Clone)]
pub struct VisualLabRuntimeAssets {
    /// Synthesized HDR sky cubemap for `GeneratedEnvironmentMapLight` (`#188`, `#10`).
    pub ibl_cubemap: Option<Handle<Image>>,
    /// Which probe mode produced [`Self::ibl_cubemap`].
    pub ibl_mode: IblProbeMode,
    /// Map-matched sky reflection tint (linear RGB) for water Fresnel (`#188`).
    pub sky_reflect_tint: Vec3,
    /// Map-matched horizon haze tint (linear RGB) for sky atmosphere blending (`#201`).
    pub sky_horizon_tint: Vec3,
    /// Map-derived warm/cool low-frequency interior reflection probe bounce radiance (linear RGB)
    /// from sheltered BSP lightgrid cells (`#10`).
    pub interior_probe_radiance: Vec3,
    /// Whether the loaded map defines an explicit `q3map_sun` / `q3map_sunExt`.
    pub has_sun: bool,
    /// Whether the map's sky light represents a night-sky moon (explicit `sunshader` containing
    /// `"moon"` or cool dim night `q3map_sun`).
    pub sun_is_moon: bool,
    /// Raw `q3map_sun` / `q3map_sunExt` intensity for HDR sun-lobe calibration (`#10`).
    pub sun_intensity: f32,
    /// Normalized direction toward the sun in Bevy Y-up space.
    pub sun_dir_bevy: Vec3,
    /// Normalized direction toward the sun in ET Z-up space.
    pub sun_dir_et: Vec3,
    /// Sun colour (linear RGB).
    pub sun_color_linear: Vec3,
    /// Uploaded `SkyCeilingMap` `Rg16Float` texture (`#194`, `#370`, shared with GPU weather).
    pub ceiling_texture: Option<Handle<Image>>,
    /// `(origin_x, origin_z, inv_world_width, inv_world_depth)` for `ceiling_texture`.
    pub ceiling_bounds: Vec4,
    /// Whether `ceiling_texture` contains valid shelter heights for the loaded map.
    pub ceiling_valid: bool,
    /// Fallback 1x1 white height texture (`r = 0.5`) so POM/ceiling bindings stay valid.
    pub neutral_fallback: Option<Handle<Image>>,
    /// Active volumetric `FogVolume` entity (`#190`).
    pub volumetric_volume: Option<Entity>,
    /// Local cosmetic PBR sidecar root directory (`<homepath>/etgold_pbr`, `#202`).
    pub sidecar_dir: Option<PathBuf>,
    /// Count of cosmetic PBR sidecar textures resolved on the current map (`#202`).
    pub sidecar_hits: usize,
    /// Map world bounds in Bevy space (used to size `FogVolume`).
    pub world_center_bevy: Vec3,
    pub world_extents_bevy: Vec3,
    /// `#308`: Added vertices from adaptive water mesh subdivision on the current map.
    pub water_subdivided_vertices: usize,
    /// `#308`: Number of horizontal water batches on the current map.
    pub water_batches: usize,
    /// Number of water-shaded world batches of any kind on the current map, including
    /// `deformVertexes` oceans that never get wave geometry (drives the water `DepthPrepass`).
    pub water_surface_batches: usize,
    /// `#309`: Eligible `AlphaMode::Mask` world batches on the current map.
    pub alpha_shadow_batches: usize,
    /// `#309`: Currently shadow-casting `AlphaMode::Mask` world batches.
    pub alpha_shadow_active: usize,
    /// `#310`: Active PVS-budgeted volumetric local point lights.
    pub volumetric_local_lights_active: usize,
    /// `#314`: Detected sunlit tinted/stained-glass surfaces on the current map.
    pub tinted_glass_surfaces: usize,
    /// `#314`: Active projected stained-glass light cookies.
    pub tinted_glass_cookies: usize,
    /// `#316`: Whether the active GPU adapter reports hardware ray-query / BVH capability.
    pub rt_supported: bool,
    /// `#316`: Active GPU adapter name captured by the capability probe.
    pub rt_adapter_name: String,
    /// `#316`: Concise hardware RT capability / ADR bypass note.
    pub rt_status_reason: String,
    /// `#374`: Live VRR smart frame pacing telemetry written by `input::pacing`.
    pub vrr_status: super::diagnostics::VrrTelemetry,
}

impl Default for VisualLabRuntimeAssets {
    fn default() -> Self {
        Self {
            ibl_cubemap: None,
            ibl_mode: IblProbeMode::Off,
            sky_reflect_tint: Vec3::new(0.55, 0.72, 0.88),
            sky_horizon_tint: Vec3::new(0.55, 0.65, 0.78),
            interior_probe_radiance: DEFAULT_INTERIOR_PROBE_RADIANCE,
            has_sun: false,
            sun_is_moon: false,
            sun_intensity: 0.0,
            sun_dir_bevy: Vec3::new(0.4, 0.85, 0.35).normalize(),
            sun_dir_et: Vec3::new(0.45, 0.35, 0.82).normalize(),
            sun_color_linear: Vec3::ONE,
            ceiling_texture: None,
            ceiling_bounds: Vec4::ZERO,
            ceiling_valid: false,
            neutral_fallback: None,
            volumetric_volume: None,
            sidecar_dir: None,
            sidecar_hits: 0,
            world_center_bevy: Vec3::ZERO,
            world_extents_bevy: Vec3::splat(4096.0),
            water_subdivided_vertices: 0,
            water_batches: 0,
            water_surface_batches: 0,
            alpha_shadow_batches: 0,
            alpha_shadow_active: 0,
            volumetric_local_lights_active: 0,
            tinted_glass_surfaces: 0,
            tinted_glass_cookies: 0,
            rt_supported: false,
            rt_adapter_name: String::new(),
            rt_status_reason: String::new(),
            vrr_status: super::diagnostics::VrrTelemetry::default(),
        }
    }
}

/// Computes a safe visual-only Bezier patch subdivision level for `bsp` given
/// `r_expPatchSubdivisions` (`0` = stock `DEFAULT_PATCH_SUBDIVISIONS`, `1` = 1.5x, `2` = 2x).
///
/// Caps the subdivision level automatically on patch-heavy custom maps so projected vertex count
/// stays within [`MAX_ADAPTIVE_PATCH_VERTICES`], preventing OOM or map-load stalls. Never affects
/// `etgold-physics::ClipMap` collision tessellation.
#[must_use]
pub fn adaptive_patch_subdivisions(bsp: &BspMap, tier: u8) -> usize {
    let base = DEFAULT_PATCH_SUBDIVISIONS.max(1);
    let desired = match tier {
        0 => return base,
        1 => (base * 3).div_ceil(2),
        _ => base * 2,
    };

    // Estimate total 3x3 Bezier sub-patches across all Patch faces in the BSP.
    let mut subpatch_count: usize = 0;
    for face in &bsp.faces {
        if face.face_type != FaceType::Patch {
            continue;
        }
        let w = usize::try_from(face.patch_width).unwrap_or(0);
        let h = usize::try_from(face.patch_height).unwrap_or(0);
        if w >= 3 && h >= 3 {
            subpatch_count = subpatch_count.saturating_add(((w - 1) / 2) * ((h - 1) / 2));
        }
    }
    if subpatch_count == 0 {
        return desired;
    }

    let mut level = desired;
    while level > base {
        let verts_per_subpatch = (level + 1).saturating_mul(level + 1);
        let projected = subpatch_count.saturating_mul(verts_per_subpatch);
        if projected <= MAX_ADAPTIVE_PATCH_VERTICES {
            break;
        }
        level -= 1;
    }
    level.max(base)
}

/// Supported cosmetic PBR sidecar image extensions in precedence order.
const SIDECAR_IMAGE_EXTS: [&str; 4] = ["png", "tga", "jpg", "dds"];

/// Resolves an optional user-installed cosmetic PBR sidecar texture (`_n`, `_r`, `_m`, `_h`,
/// `_ao`, `_orm`) from `<homepath>/etgold_pbr/` outside the `sv_pure 1` VFS `.pk3` manifest.
///
/// Rejects any non-cosmetic suffix, absolute paths, or `..` traversal components.
#[must_use]
pub fn resolve_cosmetic_sidecar_image(
    sidecar_root: &Path,
    texture_path: &str,
    suffix: &str,
) -> Option<RgbaImage> {
    if !ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&suffix) {
        return None;
    }
    let normalized = normalize_shader_name(texture_path);
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains("..")
        || normalized.contains(':')
    {
        return None;
    }

    for ext in SIDECAR_IMAGE_EXTS {
        let rel = format!("{normalized}{suffix}.{ext}");
        let full = sidecar_root.join(&rel);
        let Ok(meta) = std::fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SIDECAR_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        // Enforce explicit dimension (<= 4096x4096), allocation (<= 64 MiB), and non-zero
        // image bounds on untrusted cosmetic sidecars (#360).
        if let Some(img) = crate::ui::vfs_assets::decode_rgba(&bytes, &rel) {
            return Some(img);
        }
    }
    None
}

#[derive(Debug, Clone)]
struct SidecarPakEntry {
    archive_idx: usize,
    entry_idx: usize,
    ext_rank: usize,
    raw_name: String,
}

/// Parses a ZIP entry path inside a cosmetic PBR `.pk3`, returning
/// `(normalized_base_texture, allowed_suffix, ext_rank)` only when the entry is a safe,
/// cosmetic-only PBR sidecar (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`).
fn parse_cosmetic_pak_entry(raw_name: &str) -> Option<(String, &'static str, usize)> {
    let cleaned = raw_name.trim().replace('\\', "/");
    let cleaned = cleaned.trim_start_matches('/');
    if cleaned.is_empty()
        || cleaned.ends_with('/')
        || cleaned.contains("..")
        || cleaned.contains(':')
    {
        return None;
    }
    let (stem, ext) = cleaned.rsplit_once('.')?;
    let ext_rank = SIDECAR_IMAGE_EXTS
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(ext))?;
    let stem_lower = stem.to_ascii_lowercase();
    let (base_raw, matched_suffix) = ALLOWED_PBR_SIDECAR_SUFFIXES
        .iter()
        .find_map(|&sfx| stem_lower.strip_suffix(sfx).map(|base| (base, sfx)))?;
    let base = normalize_shader_name(base_raw);
    if base.is_empty() || base.starts_with('/') || base.contains("..") || base.contains(':') {
        return None;
    }
    Some((base, matched_suffix, ext_rank))
}

fn pak_paths_signature(paths: &[PathBuf]) -> Vec<(PathBuf, u64)> {
    paths
        .iter()
        .filter_map(|p| {
            let meta = std::fs::metadata(p).ok()?;
            meta.is_file().then(|| (p.clone(), meta.len()))
        })
        .collect()
}

fn discover_paks_from_sidecar_root(sidecar_root: &Path) -> Vec<PathBuf> {
    if sidecar_root.file_name() != Some(OsStr::new(PBR_SIDECAR_SUBDIR)) {
        return Vec::new();
    }
    let Some(home) = sidecar_root.parent() else {
        return Vec::new();
    };
    crate::ui::hd_textures::cosmetic_pbr_pack_paks(home)
}

/// Read-only, thread-safe index of cosmetic-only PBR sidecars (`_n`, `_r`, `_m`, `_h`, `_ao`,
/// `_orm`) packaged in optional `.pk3` archives under
/// `<homepath>/etgold-packs/{etgold-pbr,etgold-hd}/installed/` (`#14`).
///
/// Strictly decoupled from `etgold_vfs::Vfs` so `sv_pure 1` server checksums and pure manifests
/// are never altered. Diffuse textures, shaders, scripts, and traversal paths are ignored at index
/// time and cannot be read through this index.
pub struct CosmeticSidecarPacks {
    signature: Vec<(PathBuf, u64)>,
    archives: Vec<Mutex<ZipArchive<BufReader<File>>>>,
    entries: HashMap<(String, &'static str), SidecarPakEntry>,
}

impl std::fmt::Debug for CosmeticSidecarPacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CosmeticSidecarPacks")
            .field("archives", &self.archives.len())
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl CosmeticSidecarPacks {
    /// Returns the lightweight `(path, byte_len)` signature of cosmetic `.pk3` packs discoverable
    /// from `sidecar_root` (when `sidecar_root` is `<homepath>/etgold_pbr`), for cache reuse.
    #[must_use]
    pub fn discover_signature_from_sidecar_root(sidecar_root: &Path) -> Vec<(PathBuf, u64)> {
        let paks = discover_paks_from_sidecar_root(sidecar_root);
        pak_paths_signature(&paks)
    }

    /// Indexes cosmetic PBR `.pk3` packs discovered from `<homepath>/etgold-packs/` given
    /// `sidecar_root = <homepath>/etgold_pbr`. Returns `None` when no `.pk3` contains PBR sidecars.
    #[must_use]
    pub fn from_sidecar_root(sidecar_root: &Path) -> Option<Arc<Self>> {
        let paks = discover_paks_from_sidecar_root(sidecar_root);
        Self::from_pak_paths(&paks)
    }

    /// Indexes cosmetic PBR `.pk3` packs discovered under `<home>/etgold-packs/`.
    #[must_use]
    pub fn from_home(home: &Path) -> Option<Arc<Self>> {
        let paks = crate::ui::hd_textures::cosmetic_pbr_pack_paks(home);
        Self::from_pak_paths(&paks)
    }

    /// Indexes cosmetic PBR sidecar entries from `paths` in precedence order (earlier archives win;
    /// within the same archive, `png` > `tga` > `jpg` > `dds`).
    #[must_use]
    pub fn from_pak_paths(paths: &[PathBuf]) -> Option<Arc<Self>> {
        if paths.is_empty() {
            return None;
        }
        let signature = pak_paths_signature(paths);
        let mut archives: Vec<Mutex<ZipArchive<BufReader<File>>>> = Vec::new();
        let mut entries: HashMap<(String, &'static str), SidecarPakEntry> = HashMap::new();

        for path in paths {
            let Ok(file) = File::open(path) else {
                continue;
            };
            let archive = match ZipArchive::new(BufReader::new(file)) {
                Ok(a) => a,
                Err(err) => {
                    tracing::warn!(
                        archive = %path.display(),
                        %err,
                        "skipping unreadable cosmetic PBR sidecar .pk3"
                    );
                    continue;
                }
            };
            let archive_idx = archives.len();
            let mut added_any = false;
            for entry_idx in 0..archive.len() {
                let Ok(meta) = archive.by_index_data(entry_idx) else {
                    continue;
                };
                if meta.is_dir() || meta.size() == 0 || meta.size() > MAX_SIDECAR_FILE_BYTES {
                    continue;
                }
                let Ok(raw_name) = meta.name() else {
                    continue;
                };
                let Some((base, suffix, ext_rank)) = parse_cosmetic_pak_entry(&raw_name) else {
                    continue;
                };
                let key = (base, suffix);
                match entries.entry(key) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(SidecarPakEntry {
                            archive_idx,
                            entry_idx,
                            ext_rank,
                            raw_name: raw_name.to_string(),
                        });
                        added_any = true;
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        // Earlier archives take precedence; within the same archive, prefer
                        // higher-priority extensions (`png` > `tga` > `jpg` > `dds`).
                        if slot.get().archive_idx == archive_idx && ext_rank < slot.get().ext_rank {
                            slot.insert(SidecarPakEntry {
                                archive_idx,
                                entry_idx,
                                ext_rank,
                                raw_name: raw_name.to_string(),
                            });
                        }
                    }
                }
            }
            if added_any {
                archives.push(Mutex::new(archive));
            }
        }

        if entries.is_empty() {
            return None;
        }
        Some(Arc::new(Self {
            signature,
            archives,
            entries,
        }))
    }

    /// Signature `(path, byte_len)` of the `.pk3` archives inspected when building this index.
    #[must_use]
    pub fn signature(&self) -> &[(PathBuf, u64)] {
        &self.signature
    }

    /// Number of indexed cosmetic PBR sidecar entries across all mounted `.pk3` packs.
    #[must_use]
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Resolves and decodes a cosmetic PBR sidecar image from the indexed `.pk3` packs.
    #[must_use]
    pub fn resolve(&self, texture_path: &str, suffix: &str) -> Option<RgbaImage> {
        let matched_suffix = *ALLOWED_PBR_SIDECAR_SUFFIXES
            .iter()
            .find(|&&allowed| allowed == suffix)?;
        let normalized = normalize_shader_name(texture_path);
        if normalized.is_empty()
            || normalized.starts_with('/')
            || normalized.contains("..")
            || normalized.contains(':')
        {
            return None;
        }
        let entry = self.entries.get(&(normalized, matched_suffix))?;
        let bytes = {
            let mut archive = self.archives.get(entry.archive_idx)?.lock().ok()?;
            let mut file = archive.by_index(entry.entry_idx).ok()?;
            let declared = file.size();
            if declared == 0 || declared > MAX_SIDECAR_FILE_BYTES {
                return None;
            }
            let mut buf = Vec::with_capacity(declared.min(1024 * 1024) as usize);
            (&mut file)
                .take(MAX_SIDECAR_FILE_BYTES + 1)
                .read_to_end(&mut buf)
                .ok()?;
            if buf.is_empty() || buf.len() as u64 > MAX_SIDECAR_FILE_BYTES {
                return None;
            }
            buf
        };
        crate::ui::vfs_assets::decode_rgba(&bytes, &entry.raw_name)
    }
}

/// Resolves a cosmetic PBR sidecar (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`), giving loose files
/// under `sidecar_root` precedence over optional cosmetic `.pk3` `packs` (`#14`).
#[must_use]
pub fn resolve_cosmetic_sidecar_with_packs(
    sidecar_root: Option<&Path>,
    packs: Option<&CosmeticSidecarPacks>,
    texture_path: &str,
    suffix: &str,
) -> Option<RgbaImage> {
    if let Some(root) = sidecar_root
        && let Some(img) = resolve_cosmetic_sidecar_image(root, texture_path, suffix)
    {
        return Some(img);
    }
    packs.and_then(|p| p.resolve(texture_path, suffix))
}

/// Power-of-two edge size for runtime HDR sky IBL cubemaps (`64×64×6` `Rgba16Float`, `#10`):
/// fast CPU synthesis (~196 KiB) with crisp GPU GGX prefiltering for metallic reflections.
pub const IBL_CUBEMAP_FACE_SIZE: u32 = 64;

/// Maximum linear HDR radiance encoded into sky IBL cubemap texels (prevents f16 overflow or
/// fireflies during GPU GGX prefiltering).
const IBL_HDR_MAX_RADIANCE: f32 = 32.0;

/// Reference daylight illuminance matching `lighting::REFERENCE_SUN_BASE_LUX` (`1_650` lux).
const IBL_REFERENCE_SUN_LUX: f32 = 1_650.0;

fn srgb_u8_to_linear(v: u8) -> f32 {
    let x = f32::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Smooth Hermite interpolation mirroring WGSL `smoothstep`.
#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Appends one linear HDR RGB texel as `Rgba16Float` (little-endian half floats, alpha = `1.0`).
#[inline]
fn push_f16_rgba(bytes: &mut Vec<u8>, rgb: Vec3) {
    let sanitize = |c: f32| {
        if c.is_finite() {
            c.clamp(0.0, IBL_HDR_MAX_RADIANCE)
        } else {
            0.0
        }
    };
    let one = f32_to_f16_bits(1.0);
    for bits in [
        f32_to_f16_bits(sanitize(rgb.x)),
        f32_to_f16_bits(sanitize(rgb.y)),
        f32_to_f16_bits(sanitize(rgb.z)),
        one,
    ] {
        bytes.extend_from_slice(&bits.to_le_bytes());
    }
}

/// Calibrates the HDR sun disk peak radiance injected into the sky IBL cubemap from a map's raw
/// `q3map_sun` / `q3map_sunExt` intensity (`#10`).
///
/// Uses [`sun_base_illuminance_from_intensity`] so desert maps (`oasis = 180` -> `~10.0` linear)
/// produce crisp, sparkling HDR specular highlights on bare steel while stormy night maps
/// (`radar = 10` -> `~0.57` linear) stay moody and restrained.
#[must_use]
pub fn hdr_sun_radiance_scale(raw_sun_intensity: f32) -> f32 {
    let rel = (sun_base_illuminance_from_intensity(raw_sun_intensity) / IBL_REFERENCE_SUN_LUX)
        .clamp(0.08, 1.80);
    (rel.powf(1.35) * 8.0).clamp(0.45, 16.0)
}

/// Evaluates the HDR solar disk + atmospheric corona radiance added to a cubemap direction `dir`.
#[inline]
fn eval_hdr_sun_radiance(dir: Vec3, sun: Vec3, sun_color_linear: Vec3, sun_hdr_scale: f32) -> Vec3 {
    let scale = if sun_hdr_scale.is_finite() {
        sun_hdr_scale.clamp(0.0, 20.0)
    } else {
        0.0
    };
    if scale <= 1e-4 {
        return Vec3::ZERO;
    }
    let cos_a = dir.dot(sun).max(0.0);
    // Compact ~3.5° solar disk (cleanly resolved on a 64×64 cubemap face without aliasing)
    // plus soft atmospheric forward-scattering corona so rough metals show a warm sheen too.
    let disk = smoothstep(0.9965, 0.9992, cos_a);
    let corona = cos_a.powf(96.0) * 0.28 + cos_a.powf(14.0) * 0.06;
    sun_color_linear.max(Vec3::ZERO) * (disk * scale + corona * (scale * 0.45 + 0.35))
}

/// Evaluates the direction vector in Bevy Y-up space for cubemap `layer` (`0..6`:
/// `+X, -X, +Y, -Y, +Z, -Z`) and face UV `(u, v)` in `[-1, 1]`.
#[inline]
fn cubemap_layer_dir_bevy(layer: usize, u: f32, v: f32) -> Vec3 {
    let raw = match layer {
        0 => Vec3::new(1.0, -v, -u),  // +X
        1 => Vec3::new(-1.0, -v, u),  // -X
        2 => Vec3::new(u, 1.0, v),    // +Y
        3 => Vec3::new(u, -1.0, -v),  // -Y
        4 => Vec3::new(u, -v, 1.0),   // +Z
        _ => Vec3::new(-u, -v, -1.0), // -Z
    };
    raw.normalize_or_zero()
}

/// Bilinear linear-RGB sample from an [`RgbaImage`] with either clamped or wrapped UVs.
fn sample_rgba_linear_bilinear(img: &RgbaImage, u: f32, v: f32, wrap: bool) -> Vec3 {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return Vec3::splat(0.18);
    }
    let (fu, fv) = if wrap {
        (
            u.rem_euclid(1.0) * w as f32 - 0.5,
            v.rem_euclid(1.0) * h as f32 - 0.5,
        )
    } else {
        (
            u.clamp(0.0, 1.0) * (w.saturating_sub(1)) as f32,
            v.clamp(0.0, 1.0) * (h.saturating_sub(1)) as f32,
        )
    };
    let ix0 = fu.floor() as i32;
    let iy0 = fv.floor() as i32;
    let fx = fu - ix0 as f32;
    let fy = fv - iy0 as f32;
    let coord = |i: i32, limit: u32| -> u32 {
        if wrap {
            i.rem_euclid(limit as i32) as u32
        } else {
            i.clamp(0, limit.saturating_sub(1) as i32) as u32
        }
    };
    let px = |x: i32, y: i32| -> Vec3 {
        let p = img.get_pixel(coord(x, w), coord(y, h));
        Vec3::new(
            srgb_u8_to_linear(p[0]),
            srgb_u8_to_linear(p[1]),
            srgb_u8_to_linear(p[2]),
        )
    };
    let c00 = px(ix0, iy0);
    let c10 = px(ix0 + 1, iy0);
    let c01 = px(ix0, iy0 + 1);
    let c11 = px(ix0 + 1, iy0 + 1);
    c00.lerp(c10, fx).lerp(c01.lerp(c11, fx), fy)
}

/// Samples a Q3 curved cloud-dome texture for an upper-hemisphere Bevy direction
/// (`dir_bevy.y > 0`) so skyboxless cloud maps (`railgun`, `radar`, `fueldump`) produce rich
/// cloud reflections (`#10`).
fn sample_cloud_dome(img: &RgbaImage, dir_bevy: Vec3) -> Vec3 {
    let elev = dir_bevy.y.max(0.0);
    let denom = elev + 0.35;
    let u = (dir_bevy.x / denom) * 0.45 + 0.5;
    let v = (-dir_bevy.z / denom) * 0.45 + 0.5;
    sample_rgba_linear_bilinear(img, u, v, true)
}

/// Samples the 6-face ET Z-up farbox array (in `SKYBOX_SUFFIXES` order:
/// `rt, bk, lf, ft, up, dn`) for a direction vector in ET Z-up space using bilinear filtering.
fn sample_et_farbox(faces: &[Option<RgbaImage>; 6], dir_et: Vec3) -> Vec3 {
    let d = dir_et.normalize_or_zero();
    let a = d.abs();
    let (side, s, t) = if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 {
            (0usize, -d.y / a.x, d.z / a.x)
        } else {
            (1usize, d.y / a.x, d.z / a.x)
        }
    } else if a.y >= a.z {
        if d.y > 0.0 {
            (2usize, d.x / a.y, d.z / a.y)
        } else {
            (3usize, -d.x / a.y, d.z / a.y)
        }
    } else if d.z < 0.0 {
        (5usize, -d.y / a.z, d.x / a.z)
    } else {
        (4usize, -d.y / a.z, -d.x / a.z)
    };
    // Match `q3_sky.wgsl::sky_farbox_uv` (`sky_texorder`: swap sides 1 and 2).
    let image_idx = match side {
        1 => 2,
        2 => 1,
        other => other,
    };
    let Some(img) = faces.get(image_idx).and_then(Option::as_ref) else {
        return Vec3::splat(0.18);
    };
    let u = ((s + 1.0) * 0.5).clamp(0.0, 1.0);
    let v = (1.0 - (t + 1.0) * 0.5).clamp(0.0, 1.0);
    sample_rgba_linear_bilinear(img, u, v, false)
}

fn finalize_cubemap_image(data: Vec<u8>, size: u32, label: &str) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 6,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::Cube),
        ..default()
    });
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// Builds a 6-layer `64×64` `Rgba16Float` HDR Bevy Y-up cubemap [`Image`] from an ET `skyParms`
/// farbox (with optional cloud-dome blend and calibrated HDR sun disk/corona, `#10`), returning
/// `(cubemap_image, avg_upper_sky_linear, avg_horizon_linear)`.
#[must_use]
pub fn build_sky_ibl_cubemap_from_farbox_hdr(
    faces: &[Option<RgbaImage>; 6],
    cloud_layer: Option<&RgbaImage>,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
    sun_hdr_scale: f32,
) -> Option<(Image, Vec3, Vec3)> {
    if faces.iter().all(Option::is_none) {
        return None;
    }
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 8) as usize);
    let mut upper_sum = Vec3::ZERO;
    let mut upper_count = 0.0_f32;
    let mut horizon_sum = Vec3::ZERO;
    let mut horizon_count = 0.0_f32;
    let sun_norm = sun_dir_bevy.map(|s| s.normalize_or(Vec3::Y));

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir_bevy = cubemap_layer_dir_bevy(layer, u, v);
                let dir_et = Vec3::new(dir_bevy.x, -dir_bevy.z, dir_bevy.y);
                let mut base_col = sample_et_farbox(faces, dir_et);
                if let Some(clouds) = cloud_layer
                    && dir_bevy.y > 0.02
                {
                    let cloud_col = sample_cloud_dome(clouds, dir_bevy);
                    let cloud_w = smoothstep(0.02, 0.35, dir_bevy.y) * 0.25;
                    base_col = base_col.lerp(cloud_col.max(base_col), cloud_w);
                }
                let mut hdr_col = base_col;
                if let Some(sun) = sun_norm {
                    hdr_col +=
                        eval_hdr_sun_radiance(dir_bevy, sun, sun_color_linear, sun_hdr_scale);
                }
                // Keep diffuse water/horizon tints grounded to sky-dome radiance (excluding the
                // intense solar disk spike so water reflections keep natural sky hue).
                let tint_sample = base_col.clamp(Vec3::ZERO, Vec3::ONE);
                if dir_bevy.y > 0.15 {
                    upper_sum += tint_sample;
                    upper_count += 1.0;
                }
                if dir_bevy.y.abs() <= 0.2 {
                    horizon_sum += tint_sample;
                    horizon_count += 1.0;
                }
                push_f16_rgba(&mut bytes, hdr_col);
            }
        }
    }

    let sky_tint = if upper_count > 0.0 {
        (upper_sum / upper_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        Vec3::new(0.45, 0.55, 0.68)
    };
    let horizon_tint = if horizon_count > 0.0 {
        (horizon_sum / horizon_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        sky_tint
    };
    Some((
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_farbox"),
        sky_tint,
        horizon_tint,
    ))
}

/// Builds a 6-layer `64×64` `Rgba16Float` HDR Bevy Y-up cubemap [`Image`] from an ET `skyParms`
/// farbox using reference daylight sun calibration, returning
/// `(cubemap_image, avg_upper_sky_linear, avg_horizon_linear)`.
#[must_use]
pub fn build_sky_ibl_cubemap_from_farbox(
    faces: &[Option<RgbaImage>; 6],
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
) -> Option<(Image, Vec3, Vec3)> {
    build_sky_ibl_cubemap_from_farbox_hdr(
        faces,
        None,
        sun_dir_bevy,
        sun_color_linear,
        hdr_sun_radiance_scale(150.0),
    )
}

/// Builds a `64×64` `Rgba16Float` HDR fallback hemisphere cubemap for maps that lack a 6-face
/// farbox (cloud-only skies like `railgun`/`radar`/`fueldump`, `CS_SKYBOXORG` sky portals, or
/// indoor-only custom maps, `#10`).
#[must_use]
pub fn build_fallback_hemisphere_cubemap_hdr(
    zenith_linear: Vec3,
    horizon_linear: Vec3,
    ground_linear: Vec3,
    cloud_layer: Option<&RgbaImage>,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
    sun_hdr_scale: f32,
) -> (Image, Vec3) {
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 8) as usize);
    let sun_norm = sun_dir_bevy.map(|s| s.normalize_or(Vec3::Y));
    let mut upper_sum = Vec3::ZERO;
    let mut upper_count = 0.0_f32;

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir = cubemap_layer_dir_bevy(layer, u, v);
                let mut col = if dir.y >= 0.0 {
                    // Physical sky gradient with subtle horizon scattering band.
                    let grad = horizon_linear.lerp(zenith_linear, dir.y.powf(0.62));
                    let horizon_band = (1.0 - dir.y).powf(4.0) * 0.18;
                    grad + horizon_linear * horizon_band
                } else {
                    horizon_linear.lerp(ground_linear, (-dir.y).powf(0.48))
                };
                if let Some(clouds) = cloud_layer
                    && dir.y > 0.02
                {
                    let cloud_col = sample_cloud_dome(clouds, dir);
                    // Preserve map brightness calibration: modulate sky luminance with cloud
                    // contrast so stormy night clouds stay dark while overcast clouds stay rich.
                    let dome_scale = (horizon_linear.max(zenith_linear) * 1.45)
                        .clamp(Vec3::splat(0.06), Vec3::splat(1.2));
                    let cloud_hdr = cloud_col * dome_scale;
                    let cloud_w = smoothstep(0.02, 0.32, dir.y) * 0.55;
                    col = col.lerp(cloud_hdr.max(col * 0.65), cloud_w);
                }
                if dir.y > 0.15 {
                    upper_sum += col.clamp(Vec3::ZERO, Vec3::ONE);
                    upper_count += 1.0;
                }
                if let Some(sun) = sun_norm {
                    col += eval_hdr_sun_radiance(dir, sun, sun_color_linear, sun_hdr_scale);
                }
                push_f16_rgba(&mut bytes, col);
            }
        }
    }

    let sky_tint = if cloud_layer.is_some() && upper_count > 0.0 {
        (upper_sum / upper_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        horizon_linear
            .lerp(zenith_linear, 0.5)
            .clamp(Vec3::splat(0.04), Vec3::ONE)
    };
    (
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_fallback"),
        sky_tint,
    )
}

/// Builds a conservative `64×64` `Rgba16Float` HDR fallback hemisphere cubemap for custom maps
/// that lack a 6-face farbox using reference daylight sun calibration.
#[must_use]
pub fn build_fallback_hemisphere_cubemap(
    zenith_linear: Vec3,
    horizon_linear: Vec3,
    ground_linear: Vec3,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
) -> (Image, Vec3) {
    build_fallback_hemisphere_cubemap_hdr(
        zenith_linear,
        horizon_linear,
        ground_linear,
        None,
        sun_dir_bevy,
        sun_color_linear,
        hdr_sun_radiance_scale(150.0),
    )
}

/// Encodes a [`SkyCeilingMap`] into a compact `Rg16Float` GPU-only texture (`#194`, `#370`):
/// `R = ceiling_y` (Bevy Y-up), `G = 1.0` when valid (`0.0` when open sky / unknown), with
/// `ImageFilterMode::Nearest` to prevent bilinear blending across `0.0` open-sky sentinel cells.
#[must_use]
pub fn build_sky_ceiling_gpu_texture(ceiling: &SkyCeilingMap) -> Option<(Image, Vec4)> {
    let (width, depth, origin_x, origin_z, cell_size, heights) = ceiling.raw_grid()?;
    if width == 0 || depth == 0 || heights.len() != width * depth {
        return None;
    }
    let any_valid = heights.iter().any(|h| h.is_finite());
    if !any_valid {
        return None;
    }

    let mut bytes = Vec::with_capacity(width * depth * 4);
    let zero_f16 = f32_to_f16_bits(0.0).to_le_bytes();
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();
    for &h in heights {
        if h.is_finite() {
            bytes.extend_from_slice(&f32_to_f16_bits(h.clamp(-60_000.0, 60_000.0)).to_le_bytes());
            bytes.extend_from_slice(&one_f16);
        } else {
            bytes.extend_from_slice(&zero_f16);
            bytes.extend_from_slice(&zero_f16);
        }
    }

    let mut image = Image::new(
        Extent3d {
            width: width as u32,
            height: depth as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rg16Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_sky_ceiling_map".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Nearest,
        min_filter: ImageFilterMode::Nearest,
        mipmap_filter: ImageFilterMode::Nearest,
        ..default()
    });

    let world_w = (width as f32 * cell_size).max(1.0);
    let world_d = (depth as f32 * cell_size).max(1.0);
    let bounds = Vec4::new(origin_x, origin_z, 1.0 / world_w, 1.0 / world_d);
    Some((image, bounds))
}

/// Ensures the 1x1 neutral fallback texture (`r=128, g=128, b=128, a=255`) exists.
pub fn ensure_neutral_fallback_image(
    runtime: &mut VisualLabRuntimeAssets,
    images: &mut Assets<Image>,
) -> Handle<Image> {
    if let Some(h) = &runtime.neutral_fallback {
        return h.clone();
    }
    let mut image = Image::new(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        vec![128, 128, 128, 255],
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_visual_lab_neutral".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    let handle = images.add(image);
    runtime.neutral_fallback = Some(handle.clone());
    handle
}

/// Hue-preserving overbright linear decode for a lightgrid RGB8 colour (matching ET's
/// `R_ColorShiftLightingBytes` at `DEFAULT_LIGHTMAP_OVERBRIGHT`), used to calibrate interior
/// reflection probe radiance so warm tungsten bunkers stay warm and cool moonlit bunkers cool.
#[inline]
fn lightgrid_rgb8_to_linear(rgb: [u8; 3]) -> Vec3 {
    let mut c = Vec3::new(
        f32::from(rgb[0]) * DEFAULT_LIGHTMAP_OVERBRIGHT / 255.0,
        f32::from(rgb[1]) * DEFAULT_LIGHTMAP_OVERBRIGHT / 255.0,
        f32::from(rgb[2]) * DEFAULT_LIGHTMAP_OVERBRIGHT / 255.0,
    );
    let max_c = c.max_element();
    if max_c > 1.0 {
        c /= max_c;
    }
    let to_lin = |v: f32| v.clamp(0.0, 1.0).powf(2.2);
    Vec3::new(to_lin(c.x), to_lin(c.y), to_lin(c.z))
}

/// Derives a map-matched warm/cool low-frequency **interior reflection probe bounce radiance**
/// (linear RGB, `#10`) from sheltered/indoor BSP `LUMP_LIGHTGRID` cells so metallic surfaces inside
/// dark bunkers and tunnels reflect the bunker's ambient lighting instead of turning pitch black
/// or leaking outdoor daytime sky reflections.
///
/// Prefers cells explicitly sheltered beneath `ceiling` (`SkyCeilingMap`) when available, falling
/// back to the lower-luminance indoor subset of the lightgrid (excluding solid/unlit zero voxels).
#[must_use]
pub fn derive_interior_probe_radiance(bsp: &BspMap, ceiling: Option<&SkyCeilingMap>) -> Vec3 {
    let grid = &bsp.light_grid;
    if grid.cells.is_empty() {
        return DEFAULT_INTERIOR_PROBE_RADIANCE;
    }
    let [bx, by, bz] = grid.bounds;
    let total = grid.cells.len();
    let step = (total / 512).max(1);
    let has_ceiling = ceiling.is_some_and(|c| c.dimensions().0 > 0 && c.dimensions().1 > 0);
    let lum_w = Vec3::new(0.2126, 0.7152, 0.0722);

    let mut sheltered_sum = Vec3::ZERO;
    let mut sheltered_count = 0.0_f32;
    let mut dim_sum = Vec3::ZERO;
    let mut dim_count = 0.0_f32;
    let mut all_sum = Vec3::ZERO;
    let mut all_count = 0.0_f32;

    let slice_xy = bx.saturating_mul(by).max(1);
    for idx in (0..total).step_by(step) {
        let cell = &grid.cells[idx];
        // Skip solid/unlit zero voxels inside walls so they never pull the probe to pure black.
        if cell.ambient == [0, 0, 0] && cell.directed == [0, 0, 0] {
            continue;
        }
        let amb = lightgrid_rgb8_to_linear(cell.ambient) * 0.5;
        let dir = lightgrid_rgb8_to_linear(cell.directed);
        let bounce = amb + dir * 0.22;
        let lum = bounce.dot(lum_w);
        all_sum += bounce;
        all_count += 1.0;

        if lum <= 0.32 {
            dim_sum += bounce;
            dim_count += 1.0;
        }

        if has_ceiling
            && bx > 0
            && by > 0
            && bz > 0
            && let Some(c) = ceiling
        {
            let gz = idx / slice_xy;
            let rem = idx % slice_xy;
            let gy = rem / bx;
            let gx = rem % bx;
            let et_pos = grid.origin
                + glam::Vec3::new(
                    gx as f32 * grid.cell_size.x,
                    gy as f32 * grid.cell_size.y,
                    gz as f32 * grid.cell_size.z,
                );
            let bevy_pos = et_to_bevy_pos(et_pos);
            // Require meaningful roof clearance (> 16 units below ceiling) so courtyard ground
            // cells don't count as sheltered bunker interiors.
            if c.ceiling_height_at(bevy_pos.x, bevy_pos.z)
                .is_some_and(|cy| bevy_pos.y < cy - 16.0)
            {
                sheltered_sum += bounce;
                sheltered_count += 1.0;
            }
        }
    }

    let raw = if sheltered_count >= 2.0 {
        sheltered_sum / sheltered_count
    } else if dim_count >= 1.0 {
        dim_sum / dim_count
    } else if all_count >= 1.0 {
        all_sum / all_count
    } else {
        return DEFAULT_INTERIOR_PROBE_RADIANCE;
    };
    // Calibrate into subtle low-frequency reflection bounce range while preserving warm/cool hue.
    (raw * 0.42).clamp(Vec3::splat(0.025), Vec3::splat(0.28))
}

/// Estimates an average linear ambient tint from a map's BSP lightgrid (used to keep fallback IBL
/// dark and realistic on indoor/night custom maps).
fn average_lightgrid_linear(bsp: &BspMap) -> Option<Vec3> {
    if bsp.light_grid.cells.is_empty() {
        return None;
    }
    let step = (bsp.light_grid.cells.len() / 256).max(1);
    let mut sum = Vec3::ZERO;
    let mut count = 0.0_f32;
    for cell in bsp.light_grid.cells.iter().step_by(step) {
        let amb = Vec3::new(
            srgb_u8_to_linear(cell.ambient[0]),
            srgb_u8_to_linear(cell.ambient[1]),
            srgb_u8_to_linear(cell.ambient[2]),
        );
        let dir = Vec3::new(
            srgb_u8_to_linear(cell.directed[0]),
            srgb_u8_to_linear(cell.directed[1]),
            srgb_u8_to_linear(cell.directed[2]),
        );
        sum += amb + dir * 0.35;
        count += 1.0;
    }
    (count > 0.0).then(|| (sum / count).clamp(Vec3::splat(0.03), Vec3::ONE))
}

/// Local state tracked across frames by [`refresh_visual_lab_map_assets_system`] (`#337`).
#[derive(Default)]
pub struct MapAssetsRefreshState {
    last_bsp: Option<usize>,
    last_ceiling_dims: (usize, usize),
    ibl_bsp: Option<usize>,
    last_raw_map_name: Option<String>,
    cached_map_stem: String,
}

/// Refreshes Visual Lab map-derived GPU resources (sky IBL cubemap, `SkyCeilingMap` GPU texture,
/// sun/horizon hints, and custom-map diagnostics) whenever a new BSP or weather ceiling loads.
///
/// The sky probe (farbox decode + cubemap synthesis, `#188`) is built only while Visual Lab is
/// effectively active, lazily on the frame it is switched on: with `r_expEnabled 0` / Classic a
/// map load costs nothing extra.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn refresh_visual_lab_map_assets_system(
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    fog_state: Res<GlobalFogState>,
    portal_state: Res<SkyPortalState>,
    (weather, ceiling, mut bind_gen): (
        Option<Res<WeatherConfig>>,
        Option<Res<SkyCeilingMap>>,
        Option<ResMut<HanabiTextureBindGeneration>>,
    ),
    mut prefetched_sky: Option<ResMut<PrefetchedSkyFarbox>>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    mut images: ResMut<Assets<Image>>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut state: Local<MapAssetsRefreshState>,
) {
    // Only borrow `runtime` mutably when something actually changes: a blanket `&mut` here marked
    // `VisualLabRuntimeAssets` changed every frame, defeating `sync_visual_lab_materials_system`'s
    // change-detection early-out (every material rewritten per frame, even with Visual Lab off).
    if runtime.neutral_fallback.is_none() {
        let _ = ensure_neutral_fallback_image(&mut runtime, &mut images);
    }

    let ceiling_dims = ceiling.as_ref().map_or((0, 0), |c| c.dimensions());
    let bsp_ptr = loaded_map.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
    let bsp_changed = bsp_ptr != state.last_bsp;
    // The ceiling map is inserted once per map load: re-upload on insert (a new map whose grid
    // happens to have the same dimensions) or removal.
    let ceiling_changed =
        ceiling_dims != state.last_ceiling_dims || ceiling.as_ref().is_some_and(|c| c.is_changed());

    // #370 / #352: Share a single persistent fixed-size 256x256 `Rg16Float` GPU ceiling texture
    // (256 KiB VRAM, `ImageFilterMode::Nearest`, `RenderAssetUsages::RENDER_WORLD`) with GPU
    // weather precipitation, updating pixels in-place via `images.get_mut` so `bevy_hanabi`'s
    // cached `@group(2)` bind group never dangles across map loads.
    if ceiling_changed {
        state.last_ceiling_dims = ceiling_dims;
        let (img, bounds) = match ceiling.as_deref() {
            Some(c) => build_weather_ceiling_texture(c),
            None => build_weather_ceiling_texture(&SkyCeilingMap::empty()),
        };
        let valid = bounds.z > 0.0 && bounds.w > 0.0;
        if valid {
            if let Some(handle) = runtime.ceiling_texture.as_ref()
                && let Some(mut slot) = images.get_mut(handle)
            {
                *slot = img;
            } else {
                runtime.ceiling_texture = Some(images.add(img));
            }
            runtime.ceiling_bounds = bounds;
            runtime.ceiling_valid = true;
            if let Some(bind_gen) = bind_gen.as_deref_mut() {
                bind_gen.bump();
            }
        } else {
            if let Some(handle) = runtime.ceiling_texture.as_ref()
                && let Some(mut slot) = images.get_mut(handle)
            {
                *slot = img;
                if let Some(bind_gen) = bind_gen.as_deref_mut() {
                    bind_gen.bump();
                }
            }
            runtime.ceiling_bounds = Vec4::ZERO;
            runtime.ceiling_valid = false;
        }
        if let Some(bsp) = loaded_map.bsp.as_deref() {
            runtime.interior_probe_radiance =
                derive_interior_probe_radiance(bsp, ceiling.as_deref());
        }
    }

    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let need_sky_probe = eff.ibl || eff.sky_atmosphere;
    let want_ibl = need_sky_probe && bsp_ptr.is_some() && state.ibl_bsp != bsp_ptr;
    if !bsp_changed && !want_ibl {
        return;
    }
    state.last_bsp = bsp_ptr;

    let Some(bsp) = loaded_map.bsp.as_ref() else {
        runtime.ibl_cubemap = None;
        runtime.ibl_mode = IblProbeMode::Off;
        runtime.interior_probe_radiance = DEFAULT_INTERIOR_PROBE_RADIANCE;
        runtime.has_sun = false;
        runtime.sun_is_moon = false;
        runtime.sun_intensity = 0.0;
        state.ibl_bsp = None;
        state.last_raw_map_name = None;
        state.cached_map_stem.clear();
        *diag = VisualLabDiagnostics::default();
        return;
    };

    if state.last_raw_map_name.as_deref() != loaded_map.map_name.as_deref() {
        state.last_raw_map_name = loaded_map.map_name.clone();
        state.cached_map_stem = loaded_map
            .map_name
            .as_deref()
            .map(canonical_map_stem)
            .unwrap_or_default();
    }

    let sky_def = vfs_res
        .as_ref()
        .and_then(|res| select_sky_shader(bsp, &res.shaders));

    if bsp_changed {
        // Compute world bounds in Bevy Y-up space for volumetric FogVolume sizing.
        if let Some(ws) = bsp.worldspawn_model() {
            let min_b = crate::render::coords::et_to_bevy_pos(ws.mins);
            let max_b = crate::render::coords::et_to_bevy_pos(ws.maxs);
            let lo = min_b.min(max_b);
            let hi = min_b.max(max_b);
            runtime.world_center_bevy = (lo + hi) * 0.5;
            runtime.world_extents_bevy = (hi - lo).max(Vec3::splat(512.0));
        }

        let sun_def = vfs_res
            .as_ref()
            .and_then(|res| find_map_sun_light(bsp, &res.shaders));
        let sun_shader_name = vfs_res
            .as_ref()
            .and_then(|res| crate::render::lighting::find_map_sun_shader(bsp, &res.shaders));
        let (has_sun, sun_intensity, sun_dir_et, sun_dir_bevy, sun_color_linear) =
            if let Some(sun) = sun_def {
                let dir_et = sun.sun_direction_zup();
                let dir_bevy = et_to_bevy_normal(dir_et).normalize_or(Vec3::Y);
                let max_c = sun.color.x.max(sun.color.y).max(sun.color.z).max(1e-4);
                let norm = if max_c > 1.0 {
                    sun.color / max_c
                } else {
                    sun.color
                };
                let lin = Color::srgb(
                    norm.x.clamp(0.0, 1.0),
                    norm.y.clamp(0.0, 1.0),
                    norm.z.clamp(0.0, 1.0),
                )
                .to_linear();
                (
                    true,
                    if sun.intensity.is_finite() {
                        sun.intensity.max(0.0)
                    } else {
                        150.0
                    },
                    Vec3::new(dir_et.x, dir_et.y, dir_et.z),
                    dir_bevy,
                    Vec3::new(lin.red, lin.green, lin.blue),
                )
            } else {
                (
                    false,
                    0.0,
                    Vec3::new(0.45, 0.35, 0.82).normalize(),
                    Vec3::new(0.4, 0.85, 0.35).normalize(),
                    Vec3::new(0.95, 0.92, 0.85),
                )
            };
        let sun_is_moon = has_sun
            && (sun_shader_name.is_some_and(|s| s.to_ascii_lowercase().contains("moon"))
                || (sun_base_illuminance_from_intensity(sun_intensity) < 1050.0
                    && sun_color_linear.z > sun_color_linear.x * 1.15));
        runtime.has_sun = has_sun;
        runtime.sun_is_moon = sun_is_moon;
        runtime.sun_intensity = sun_intensity;
        runtime.sun_dir_et = sun_dir_et;
        runtime.sun_dir_bevy = sun_dir_bevy;
        runtime.sun_color_linear = sun_color_linear;
        runtime.interior_probe_radiance = derive_interior_probe_radiance(bsp, ceiling.as_deref());

        // The previous map's probe is stale: rebuilt below if Visual Lab is active, otherwise
        // on the frame it is switched on.
        let defaults = VisualLabRuntimeAssets::default();
        runtime.ibl_cubemap = None;
        runtime.ibl_mode = IblProbeMode::Off;
        runtime.sky_reflect_tint = defaults.sky_reflect_tint;
        runtime.sky_horizon_tint = defaults.sky_horizon_tint;
        state.ibl_bsp = None;
    }

    if need_sky_probe && state.ibl_bsp != bsp_ptr {
        state.ibl_bsp = bsp_ptr;
        synthesize_sky_probe(
            bsp,
            vfs_res.as_deref(),
            sky_def.as_ref(),
            prefetched_sky.as_deref_mut(),
            &fog_state,
            &mut images,
            &mut runtime,
        );
    }

    let patch_count = bsp
        .faces
        .iter()
        .filter(|f| f.face_type == FaceType::Patch)
        .count();
    let patch_subdivisions_used = adaptive_patch_subdivisions(bsp, eff.patch_subdivisions);

    diag.map_name.clone_from(&state.cached_map_stem);
    diag.has_sky_shader = sky_def.is_some();
    diag.has_farbox = runtime.ibl_mode == IblProbeMode::FarboxCubemap;
    diag.has_sky_portal = portal_state.effective().is_some();
    diag.has_sun = runtime.has_sun;
    diag.has_fog = fog_state.map.is_some();
    diag.has_water_fog = fog_state.water.is_some();
    diag.has_lightgrid = !bsp.light_grid.is_empty();
    diag.weather_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    diag.sky_ceiling_valid = runtime.ceiling_valid;
    diag.patch_count = patch_count;
    diag.patch_subdivisions_used = patch_subdivisions_used;
    diag.ibl_mode = if eff.ibl {
        runtime.ibl_mode
    } else {
        IblProbeMode::Off
    };
    diag.sidecar_dir = runtime.sidecar_dir.as_ref().map_or_else(
        || "<homepath>/etgold_pbr".to_owned(),
        |p| p.display().to_string(),
    );
    diag.sidecar_hits = runtime.sidecar_hits;
}

/// Synthesizes the map's HDR sky probe (`#188`, `#10`) into `runtime`: a `64×64` `Rgba16Float`
/// cubemap of the `skyParms` farbox when its faces decode (with calibrated HDR sun disk), else a
/// cloud-layer / calibrated hemisphere probe tuned to the map fog, sky fog, cloud dome, and
/// average lightgrid (cloud-only maps like `railgun`/`radar`/`fueldump`, sky portals, and
/// indoor-only custom maps).
fn synthesize_sky_probe(
    bsp: &BspMap,
    vfs_res: Option<&MapVfsResource>,
    sky_def: Option<&etgold_shader::ShaderDef>,
    prefetched_sky: Option<&mut PrefetchedSkyFarbox>,
    fog_state: &GlobalFogState,
    images: &mut Assets<Image>,
    runtime: &mut VisualLabRuntimeAssets,
) {
    let has_sun = runtime.has_sun;
    let sun_dir_bevy = runtime.sun_dir_bevy;
    let sun_color_linear = runtime.sun_color_linear;
    let sun_hdr_scale = if has_sun {
        hdr_sun_radiance_scale(runtime.sun_intensity)
    } else {
        0.0
    };
    let cloud_layer = sky_def.and_then(|def| {
        let res = vfs_res?;
        sky_cloud_stages(def)
            .into_iter()
            .find_map(|st| st.map.as_ref()?.primary_texture())
            .and_then(|path| decode_rgba_from_vfs(&res.vfs, path))
    });

    let farbox_result = sky_def
        .and_then(|d| d.sky_parms.as_ref()?.farbox.as_deref())
        .and_then(|base| {
            // Reuse the faces already decoded on the background map-load worker when available.
            let faces = match prefetched_sky {
                Some(pre) if pre.base == base => pre.faces.take(),
                _ => None,
            }
            .or_else(|| {
                let res = vfs_res?;
                let paths = skybox_face_paths(base);
                Some(std::array::from_fn(|i| {
                    decode_rgba_from_vfs(&res.vfs, &paths[i])
                }))
            })?;
            build_sky_ibl_cubemap_from_farbox_hdr(
                &faces,
                cloud_layer.as_ref(),
                has_sun.then_some(sun_dir_bevy),
                sun_color_linear,
                sun_hdr_scale,
            )
        });

    if let Some((cubemap, sky_tint, horizon_tint)) = farbox_result {
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FarboxCubemap;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon_tint;
    } else {
        // Fallback HDR hemisphere probe calibrated to fog / lightgrid / cloud dome so night &
        // indoor maps stay dark while skyboxless cloud maps keep rich reflections.
        let lg_avg = average_lightgrid_linear(bsp).unwrap_or(Vec3::splat(0.18));
        let fog_col = fog_state
            .map
            .map(|f| {
                let l = Color::srgb(f.color.x, f.color.y, f.color.z).to_linear();
                Vec3::new(l.red, l.green, l.blue)
            })
            .or_else(|| {
                sky_def.and_then(|d| d.sky_fog).map(|sf| {
                    let l = Color::srgb(sf.color.x, sf.color.y, sf.color.z).to_linear();
                    Vec3::new(l.red, l.green, l.blue)
                })
            });
        let horizon = fog_col.unwrap_or_else(|| lg_avg * 0.9);
        let zenith = if has_sun {
            (horizon * 0.7 + sun_color_linear * 0.25).clamp(Vec3::splat(0.04), Vec3::ONE)
        } else {
            (horizon * 0.85).clamp(Vec3::splat(0.03), Vec3::splat(0.6))
        };
        let ground = (lg_avg * 0.45).clamp(Vec3::splat(0.02), Vec3::splat(0.35));
        let (cubemap, sky_tint) = build_fallback_hemisphere_cubemap_hdr(
            zenith,
            horizon,
            ground,
            cloud_layer.as_ref(),
            has_sun.then_some(sun_dir_bevy),
            sun_color_linear,
            sun_hdr_scale,
        );
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FallbackHemisphere;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon;
    }
}

#[cfg(test)]
mod tests {
    use bevy::asset::AssetPlugin;
    use etgold_bsp::{
        BSP_MAGIC, BSP_VERSION, BspFace, BspHeader, BspModel, BspShader, BspVisData, LUMP_COUNT,
        LightGrid, LightGridCell, LumpDirEntry, parse_entities,
    };
    use etgold_vfs::{Vfs, VfsConfig};
    use image::ImageFormat;

    use super::*;
    use crate::render::material::{
        Q3_EXP_WEATHER_RAIN, Q3_EXP_WEATHER_SNOW, Q3EnhancedExtension, Q3EnhancedMaterial,
    };
    use crate::render::sky::SkyPortal;
    use crate::render::visual_lab::materials::{sky_ceiling_uv, weather_surface_exposed};
    use crate::render::visual_lab::sync_visual_lab_materials_system;

    const SKY_SCRIPT: &str = "textures/skies/test_farbox\n{\n\tsurfaceparm sky\n\tskyparms env/test_sky - -\n}\n\ntextures/skies/test_clouds\n{\n\tsurfaceparm sky\n\tskyparms - 512 -\n\t{\n\t\tmap textures/skies/clouds\n\t\ttcMod scroll 0.01 0.01\n\t}\n}\n";

    fn png(rgba: [u8; 4]) -> Vec<u8> {
        let img = RgbaImage::from_pixel(8, 8, image::Rgba(rgba));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, ImageFormat::Png)
            .expect("encode png");
        out.into_inner()
    }

    /// Temp VFS with a farbox sky (`env/test_sky_*`, deep blue zenith) and a cloud-only sky.
    fn sky_vfs(label: &str) -> MapVfsResource {
        let root =
            std::env::temp_dir().join(format!("etgold_vl_assets_{label}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let etmain = root.join("etmain");
        std::fs::create_dir_all(etmain.join("scripts")).expect("scripts dir");
        std::fs::create_dir_all(etmain.join("env")).expect("env dir");
        std::fs::create_dir_all(etmain.join("textures/skies")).expect("skies dir");
        std::fs::write(etmain.join("scripts/test_sky.shader"), SKY_SCRIPT).expect("script");
        for suffix in ["rt", "bk", "lf", "ft", "dn"] {
            std::fs::write(
                etmain.join(format!("env/test_sky_{suffix}.png")),
                png([150, 170, 200, 255]),
            )
            .expect("face");
        }
        std::fs::write(etmain.join("env/test_sky_up.png"), png([40, 90, 230, 255]))
            .expect("up face");
        std::fs::write(
            etmain.join("textures/skies/clouds.png"),
            png([200, 200, 210, 255]),
        )
        .expect("clouds");
        MapVfsResource::new(Vfs::mount(VfsConfig::new(&root, "", "etmain")).expect("mount"))
    }

    /// Minimal map: one planar face using `shader` (`SURF_SKY` when `sky`) and a uniform
    /// lightgrid of `light` (ambient = directed byte value).
    fn map(shader: &str, sky: bool, light: u8) -> BspMap {
        BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: parse_entities("{\n\"classname\" \"worldspawn\"\n}\n").expect("entities"),
            shaders: vec![BspShader {
                name: shader.to_owned(),
                surface_flags: if sky { 0x4 } else { 0 },
                content_flags: 1,
            }],
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: vec![BspModel {
                mins: glam::Vec3::splat(-512.0),
                maxs: glam::Vec3::splat(512.0),
                first_face: 0,
                num_faces: 1,
                first_brush: 0,
                num_brushes: 0,
            }],
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: vec![BspFace {
                shader_num: 0,
                fog_num: -1,
                face_type: FaceType::Planar,
                first_vert: 0,
                num_verts: 0,
                first_index: 0,
                num_indexes: 0,
                lightmap_num: -1,
                lightmap_x: 0,
                lightmap_y: 0,
                lightmap_width: 0,
                lightmap_height: 0,
                lightmap_origin: glam::Vec3::ZERO,
                lightmap_vecs: [glam::Vec3::ZERO; 3],
                patch_width: 0,
                patch_height: 0,
            }],
            lightmaps: Vec::new(),
            light_grid: LightGrid {
                origin: glam::Vec3::ZERO,
                cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
                bounds: [2, 2, 2],
                cells: vec![
                    LightGridCell {
                        ambient: [light; 3],
                        directed: [light; 3],
                        lat_long: [0, 0],
                    };
                    8
                ],
            },
            vis_data: BspVisData::default(),
        }
    }

    /// Headless Bevy app running the production Visual Lab refresh + material sync systems.
    fn app(vfs: MapVfsResource) -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Image>()
            .init_asset::<Q3EnhancedMaterial>()
            .insert_resource(RenderSettings::with_preset(
                crate::render::presets::VisualPreset::EtGold,
            ))
            .insert_resource(vfs)
            .init_resource::<LoadedMapAssets>()
            .init_resource::<GlobalFogState>()
            .init_resource::<SkyPortalState>()
            .insert_resource(VisualLabConfig::all_off())
            .init_resource::<VisualLabDiagnostics>()
            .init_resource::<VisualLabRuntimeAssets>()
            .add_systems(
                Update,
                (
                    refresh_visual_lab_map_assets_system,
                    sync_visual_lab_materials_system.after(refresh_visual_lab_map_assets_system),
                ),
            );
        app
    }

    fn load(app: &mut App, name: &str, bsp: BspMap) {
        let mut loaded = app.world_mut().resource_mut::<LoadedMapAssets>();
        loaded.map_name = Some(name.to_owned());
        loaded.bsp = Some(Arc::new(bsp));
    }

    fn set_ibl(app: &mut App, on: bool) {
        let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
        cfg.enabled = on;
        cfg.ibl = on;
    }

    fn runtime(app: &App) -> VisualLabRuntimeAssets {
        app.world().resource::<VisualLabRuntimeAssets>().clone()
    }

    fn assert_cubemap(app: &App, rt: &VisualLabRuntimeAssets) {
        let h = rt.ibl_cubemap.as_ref().expect("cubemap built");
        let img = app
            .world()
            .resource::<Assets<Image>>()
            .get(h)
            .expect("image");
        assert_eq!(img.texture_descriptor.size.width, IBL_CUBEMAP_FACE_SIZE);
        assert_eq!(img.texture_descriptor.size.height, IBL_CUBEMAP_FACE_SIZE);
        assert_eq!(img.texture_descriptor.size.depth_or_array_layers, 6);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba16Float);
        assert_eq!(
            img.data.as_ref().map(Vec::len),
            Some((IBL_CUBEMAP_FACE_SIZE * IBL_CUBEMAP_FACE_SIZE * 6 * 8) as usize)
        );
        assert_eq!(
            img.texture_view_descriptor
                .as_ref()
                .and_then(|d| d.dimension),
            Some(TextureViewDimension::Cube)
        );
    }

    #[test]
    fn sky_probe_is_built_lazily_only_while_visual_lab_is_active() {
        let mut app = app(sky_vfs("lazy"));
        load(
            &mut app,
            "maps/farbox.bsp",
            map("textures/skies/test_farbox", true, 200),
        );
        app.update();
        // Visual Lab off: no farbox decode / cubemap synthesis on map load (zero cost).
        let rt = runtime(&app);
        assert!(rt.ibl_cubemap.is_none());
        assert_eq!(rt.ibl_mode, IblProbeMode::Off);
        let images_before = app.world().resource::<Assets<Image>>().len();

        // r_expIbl on (live): the probe is synthesized on that frame.
        set_ibl(&mut app, true);
        app.update();
        let rt = runtime(&app);
        assert_eq!(rt.ibl_mode, IblProbeMode::FarboxCubemap);
        assert_cubemap(&app, &rt);
        assert!(app.world().resource::<Assets<Image>>().len() > images_before);
        assert_eq!(
            app.world().resource::<VisualLabDiagnostics>().ibl_mode,
            IblProbeMode::FarboxCubemap
        );

        // Toggling off and on again reuses the probe (no rebuild per toggle).
        let first = rt.ibl_cubemap.clone();
        set_ibl(&mut app, false);
        app.update();
        set_ibl(&mut app, true);
        app.update();
        assert_eq!(runtime(&app).ibl_cubemap, first);

        // A new map with Visual Lab off drops the stale probe instead of rebuilding.
        set_ibl(&mut app, false);
        load(
            &mut app,
            "maps/indoor.bsp",
            map("textures/stone/wall", false, 10),
        );
        app.update();
        let rt = runtime(&app);
        assert!(rt.ibl_cubemap.is_none());
        assert_eq!(rt.ibl_mode, IblProbeMode::Off);
    }

    #[test]
    fn farbox_portal_and_indoor_maps_get_matching_probes() {
        // (a) Standard farbox sky: map-matched cubemap with a blue zenith reflection tint.
        let mut app = app(sky_vfs("probes"));
        set_ibl(&mut app, true);
        load(
            &mut app,
            "maps/farbox.bsp",
            map("textures/skies/test_farbox", true, 200),
        );
        app.update();
        let farbox = runtime(&app);
        assert_eq!(farbox.ibl_mode, IblProbeMode::FarboxCubemap);
        assert_cubemap(&app, &farbox);
        assert!(farbox.sky_reflect_tint.z > farbox.sky_reflect_tint.x);
        let diag = app.world().resource::<VisualLabDiagnostics>().clone();
        assert!(diag.has_farbox && diag.has_sky_shader && !diag.has_sky_portal);

        // (b) Sky-portal map with a cloud-only sky (no farbox): calibrated fallback hemisphere.
        app.world_mut().resource_mut::<SkyPortalState>().map = Some(SkyPortal {
            origin: glam::Vec3::new(0.0, 0.0, 2048.0),
            fov: 90.0,
            fog: None,
        });
        load(
            &mut app,
            "maps/portal.bsp",
            map("textures/skies/test_clouds", true, 200),
        );
        app.update();
        let portal = runtime(&app);
        assert_eq!(portal.ibl_mode, IblProbeMode::FallbackHemisphere);
        assert_cubemap(&app, &portal);
        let diag = app.world().resource::<VisualLabDiagnostics>().clone();
        assert!(diag.has_sky_portal && diag.has_sky_shader && !diag.has_farbox);
        assert_eq!(diag.ibl_mode, IblProbeMode::FallbackHemisphere);

        // (c) Indoor map without any sky shader and a dark lightgrid: dark fallback probe.
        app.world_mut().resource_mut::<SkyPortalState>().map = None;
        load(
            &mut app,
            "maps/bunker.bsp",
            map("textures/stone/wall", false, 12),
        );
        app.update();
        let indoor = runtime(&app);
        assert_eq!(indoor.ibl_mode, IblProbeMode::FallbackHemisphere);
        assert_cubemap(&app, &indoor);
        assert!(
            !app.world()
                .resource::<VisualLabDiagnostics>()
                .has_sky_shader
        );
        assert!(
            indoor.sky_reflect_tint.max_element() < 0.1,
            "indoor probe must stay dark, got {:?}",
            indoor.sky_reflect_tint
        );
        assert!(indoor.sky_reflect_tint.max_element() < portal.sky_reflect_tint.max_element());

        // Live toggle off: diagnostics report no probe.
        set_ibl(&mut app, false);
        load(
            &mut app,
            "maps/bunker2.bsp",
            map("textures/stone/wall", false, 12),
        );
        app.update();
        assert_eq!(
            app.world().resource::<VisualLabDiagnostics>().ibl_mode,
            IblProbeMode::Off
        );
    }

    /// IEEE half -> f32 (normal and zero values only; enough for the ceiling texels).
    fn f16_to_f32(bits: u16) -> f32 {
        let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
        let exp = i32::from((bits >> 10) & 0x1f);
        let mant = f32::from(bits & 0x3ff);
        if exp == 0 {
            return sign * mant * 2f32.powi(-24);
        }
        sign * (1.0 + mant / 1024.0) * 2f32.powi(exp - 15)
    }

    /// Nearest texel `(ceiling_y, valid)` of an uploaded `Rg16Float` ceiling texture at Bevy
    /// `(x, z)`.
    fn texel(img: &Image, bounds: Vec4, x: f32, z: f32) -> (f32, f32) {
        let w = img.texture_descriptor.size.width;
        let h = img.texture_descriptor.size.height;
        let uv = sky_ceiling_uv(bounds, x, z);
        let px = ((uv.x * w as f32) as u32).min(w - 1);
        let pz = ((uv.y * h as f32) as u32).min(h - 1);
        let data = img.data.as_ref().expect("cpu data");
        let off = ((pz * w + px) * 4) as usize;
        let rd = |o: usize| f16_to_f32(u16::from_le_bytes([data[off + o], data[off + o + 1]]));
        (rd(0), rd(2))
    }

    #[test]
    fn sky_ceiling_upload_round_trips_and_classifies_outdoor_vs_sheltered_surfaces() {
        // 4x2 cells of 64 units from (-128, -64): open courtyard (ground 0), bunker (roof 256
        // over a floor at 0), a bridge (deck 96) and an unknown / open-sky column.
        let heights = vec![
            0.0,
            256.0,
            96.0,
            f32::NEG_INFINITY,
            0.0,
            256.0,
            96.0,
            f32::NEG_INFINITY,
        ];
        let ceiling = SkyCeilingMap::from_grid(-128.0, -64.0, 64.0, 4, 2, heights);
        let (img, bounds) = build_sky_ceiling_gpu_texture(&ceiling).expect("upload");
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rg16Float);
        assert_eq!(img.asset_usage, RenderAssetUsages::RENDER_WORLD);
        assert!(matches!(
            img.sampler,
            ImageSampler::Descriptor(ref desc)
                if desc.mag_filter == ImageFilterMode::Nearest
                    && desc.min_filter == ImageFilterMode::Nearest
        ));
        assert_eq!(
            (
                img.texture_descriptor.size.width,
                img.texture_descriptor.size.height
            ),
            (4, 2)
        );
        assert_eq!(bounds, Vec4::new(-128.0, -64.0, 1.0 / 256.0, 1.0 / 128.0));

        let cell_x = |i: f32| -128.0 + 64.0 * i + 32.0;
        let z = -32.0;
        // Courtyard ground is exposed.
        let (cy, valid) = texel(&img, bounds, cell_x(0.0), z);
        assert_eq!((cy, valid), (0.0, 1.0));
        assert!(weather_surface_exposed(cy, valid, 0.0));
        // Bunker: the roof top is exposed, the floor 256 units below it stays dry.
        let (cy, valid) = texel(&img, bounds, cell_x(1.0), z);
        assert_eq!((cy, valid), (256.0, 1.0));
        assert!(weather_surface_exposed(cy, valid, 256.0));
        assert!(!weather_surface_exposed(cy, valid, 0.0));
        // Margin: a surface just below the roof plane still counts as the roof; 13+ units under
        // it (an overhang) stays dry.
        assert!(weather_surface_exposed(cy, valid, 250.0));
        assert!(!weather_surface_exposed(cy, valid, 240.0));
        // Under the bridge stays dry, the deck is wet.
        let (cy, valid) = texel(&img, bounds, cell_x(2.0), z);
        assert!(weather_surface_exposed(cy, valid, 96.0));
        assert!(!weather_surface_exposed(cy, valid, 0.0));
        // Unknown column (no solid surface): treated as open sky.
        let (cy, valid) = texel(&img, bounds, cell_x(3.0), z);
        assert_eq!(valid, 0.0);
        assert!(weather_surface_exposed(cy, valid, -500.0));
        // Outside the grid: clamped to the border texel (never sampled out of range).
        assert_eq!(texel(&img, bounds, -9000.0, z), (0.0, 1.0));

        // An empty / all-unknown ceiling map is rejected (auto-bypass).
        assert!(build_sky_ceiling_gpu_texture(&SkyCeilingMap::empty()).is_none());
        let unknown = SkyCeilingMap::from_grid(0.0, 0.0, 64.0, 2, 2, vec![f32::NEG_INFINITY; 4]);
        assert!(build_sky_ceiling_gpu_texture(&unknown).is_none());
    }

    #[test]
    fn weather_surfaces_upload_ceiling_once_and_bypass_without_weather() {
        let mut app = app(sky_vfs("weather"));
        let mut wall = Q3EnhancedMaterial {
            base: StandardMaterial::default(),
            extension: Q3EnhancedExtension::default(),
        };
        wall.extension.params.exp_info.z = 0;
        let wall = app
            .world_mut()
            .resource_mut::<Assets<Q3EnhancedMaterial>>()
            .add(wall);
        let bits = |app: &App| {
            app.world()
                .resource::<Assets<Q3EnhancedMaterial>>()
                .get(&wall)
                .expect("material")
                .extension
                .params
                .exp_info
                .x
        };
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.weather_surfaces = true;
        }
        load(
            &mut app,
            "maps/radar.bsp",
            map("textures/stone/wall", false, 120),
        );
        app.insert_resource(SkyCeilingMap::from_grid(
            0.0,
            0.0,
            64.0,
            2,
            2,
            vec![0.0, 256.0, 0.0, 256.0],
        ));
        app.insert_resource(WeatherConfig {
            kind: WeatherKind::Rain,
            ..Default::default()
        });
        app.update();
        let rt = runtime(&app);
        assert!(rt.ceiling_valid);
        let ceiling = rt.ceiling_texture.clone().expect("ceiling uploaded");
        assert_eq!(
            rt.ceiling_bounds,
            Vec4::new(0.0, 0.0, 1.0 / 128.0, 1.0 / 128.0)
        );
        assert_ne!(bits(&app) & Q3_EXP_WEATHER_RAIN, 0);
        let mat = app
            .world()
            .resource::<Assets<Q3EnhancedMaterial>>()
            .get(&wall)
            .unwrap()
            .clone();
        assert_eq!(mat.extension.ceiling_texture.as_ref(), Some(&ceiling));
        assert_eq!(mat.extension.params.exp_ceiling_bounds, rt.ceiling_bounds);

        // Uploaded once: further frames keep the same GPU texture.
        app.update();
        app.update();
        assert_eq!(runtime(&app).ceiling_texture, Some(ceiling));

        // Snow switches the flag; WeatherKind::None is a clean bypass.
        app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::Snow;
        app.update();
        assert_eq!(
            bits(&app) & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW),
            Q3_EXP_WEATHER_SNOW
        );
        app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::None;
        app.update();
        assert_eq!(bits(&app) & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW), 0);

        // Rain again, but the ceiling map becomes invalid (empty): auto-bypass.
        app.world_mut().resource_mut::<WeatherConfig>().kind = WeatherKind::Rain;
        app.insert_resource(SkyCeilingMap::empty());
        app.update();
        assert!(!runtime(&app).ceiling_valid);
        assert_eq!(bits(&app) & (Q3_EXP_WEATHER_RAIN | Q3_EXP_WEATHER_SNOW), 0);
    }

    #[test]
    fn sidecar_resolver_rejects_empty_and_corrupt_files_under_decode_limits() {
        let dir =
            std::env::temp_dir().join(format!("etgold_vl_sidecar_limits_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("textures/stone")).expect("sidecar dir");
        std::fs::write(dir.join("textures/stone/wall_n.png"), []).expect("empty file");
        std::fs::write(dir.join("textures/stone/wall_r.png"), b"not a valid image")
            .expect("corrupt file");
        std::fs::write(
            dir.join("textures/stone/wall_h.png"),
            png([128, 128, 128, 255]),
        )
        .expect("valid png");

        assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_n").is_none());
        assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_r").is_none());
        let valid = resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_h")
            .expect("valid sidecar decodes cleanly");
        assert_eq!(valid.dimensions(), (8, 8));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_test_pk3(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create pk3 parent dir");
        }
        let file = File::create(path).expect("create pk3");
        let mut writer = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for &(name, data) in entries {
            writer.start_file(name, opts).expect("start pk3 entry");
            writer.write_all(data).expect("write pk3 entry");
        }
        writer.finish().expect("finish pk3");
    }

    #[test]
    fn sidecar_resolver_supports_ao_and_orm_loose_files() {
        let dir =
            std::env::temp_dir().join(format!("etgold_vl_sidecar_ao_orm_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("textures/stone")).expect("sidecar dir");
        std::fs::write(
            dir.join("textures/stone/wall_ao.png"),
            png([180, 180, 180, 255]),
        )
        .expect("write ao");
        std::fs::write(
            dir.join("textures/stone/wall_orm.png"),
            png([200, 120, 240, 255]),
        )
        .expect("write orm");

        assert!(ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&"_ao"));
        assert!(ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&"_orm"));

        let ao = resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_ao")
            .expect("_ao sidecar resolves");
        assert_eq!(ao.get_pixel(0, 0).0[0], 180);

        let orm = resolve_cosmetic_sidecar_image(&dir, "textures/stone/wall", "_orm")
            .expect("_orm sidecar resolves");
        assert_eq!(orm.get_pixel(0, 0).0, [200, 120, 240, 255]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cosmetic_pk3_sidecar_packs_respect_precedence_and_preserve_sv_pure() {
        let home = std::env::temp_dir().join(format!("etgold_vl_pbr_pk3_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("etmain")).expect("etmain");

        let pbr_pak = home.join("etgold-packs/etgold-pbr/installed/z_etgold_pbr_v1.pk3");
        let hd_pak = home.join("etgold-packs/etgold-hd/installed/z_etgold_hd_v1.pk3");
        let loose_root = home.join(PBR_SIDECAR_SUBDIR);

        let n_pbr = png([128, 128, 255, 255]);
        let ao_pbr = png([190, 190, 190, 255]);
        let orm_pbr = png([210, 140, 230, 255]);
        let m_hd = png([245, 245, 245, 255]);
        let ao_hd = png([90, 90, 90, 255]);
        let diffuse_illegal = png([255, 0, 0, 255]);

        write_test_pk3(
            &pbr_pak,
            &[
                ("textures/stone/brick_n.png", &n_pbr),
                ("textures/stone/brick_ao.png", &ao_pbr),
                ("textures/stone/brick_orm.png", &orm_pbr),
                // Non-sidecar and traversal entries must be ignored at index time.
                ("textures/stone/brick.png", &diffuse_illegal),
                ("scripts/cheat.shader", b"textures/stone/brick { }"),
                ("../escape_n.png", &n_pbr),
            ],
        );
        write_test_pk3(
            &hd_pak,
            &[
                ("textures/stone/brick_ao.png", &ao_hd),
                ("textures/stone/brick_m.png", &m_hd),
                ("textures/stone/brick.png", &diffuse_illegal),
            ],
        );

        // With etgold-hd disabled (no `enabled` file), only etgold-pbr .pk3 entries load.
        let packs_no_hd =
            CosmeticSidecarPacks::from_sidecar_root(&loose_root).expect("pbr pak indexed");
        assert_eq!(packs_no_hd.entry_count(), 3);
        assert!(packs_no_hd.resolve("textures/stone/brick", "_n").is_some());
        assert_eq!(
            packs_no_hd
                .resolve("textures/stone/brick", "_ao")
                .expect("pbr ao")
                .get_pixel(0, 0)
                .0[0],
            190
        );
        assert_eq!(
            packs_no_hd
                .resolve("textures/stone/brick", "_orm")
                .expect("pbr orm")
                .get_pixel(0, 0)
                .0,
            [210, 140, 230, 255]
        );
        assert!(packs_no_hd.resolve("textures/stone/brick", "_m").is_none());
        // Diffuse / non-cosmetic suffixes are never exposed.
        assert!(packs_no_hd.resolve("textures/stone/brick", "").is_none());
        assert!(packs_no_hd.resolve("../escape", "_n").is_none());

        // Enabling etgold-hd adds its PBR sidecars at lower precedence than etgold-pbr.
        std::fs::write(home.join("etgold-packs/etgold-hd/enabled"), b"").expect("enable hd");
        let packs_with_hd =
            CosmeticSidecarPacks::from_sidecar_root(&loose_root).expect("pbr + hd paks");
        assert_eq!(packs_with_hd.entry_count(), 4);
        // etgold-pbr beats etgold-hd on `_ao`, while `_m` falls through to etgold-hd.
        assert_eq!(
            packs_with_hd
                .resolve("textures/stone/brick", "_ao")
                .expect("pbr ao wins")
                .get_pixel(0, 0)
                .0[0],
            190
        );
        assert_eq!(
            packs_with_hd
                .resolve("textures/stone/brick", "_m")
                .expect("hd m fallback")
                .get_pixel(0, 0)
                .0[0],
            245
        );

        // Loose `<home>/etgold_pbr/` file overrides `.pk3` sidecars for artist iteration.
        std::fs::create_dir_all(loose_root.join("textures/stone")).expect("loose dir");
        std::fs::write(
            loose_root.join("textures/stone/brick_ao.png"),
            png([77, 77, 77, 255]),
        )
        .expect("write loose ao");
        let resolved_ao = resolve_cosmetic_sidecar_with_packs(
            Some(&loose_root),
            Some(&packs_with_hd),
            "textures/stone/brick",
            "_ao",
        )
        .expect("loose ao wins");
        assert_eq!(resolved_ao.get_pixel(0, 0).0[0], 77);

        // `sv_pure 1` VFS mount is strictly untouched by cosmetic PBR `.pk3` packs.
        let mut vfs = Vfs::mount(VfsConfig::new(&home, &home, "etmain")).expect("mount vfs");
        vfs.set_pure_server(0x1234_5678, &[], &[]);
        assert_eq!(vfs.is_pak_path_active(&pbr_pak), None);
        assert_eq!(vfs.is_pak_path_active(&hd_pak), None);
        assert!(vfs.referenced_paks().is_empty());

        let _ = std::fs::remove_dir_all(&home);
    }

    fn cubemap_peak_linear_rgb(img: &Image) -> Vec3 {
        let data = img.data.as_ref().expect("cubemap bytes");
        let mut peak = Vec3::ZERO;
        for px in data.as_chunks::<8>().0 {
            let r = f16_to_f32(u16::from_le_bytes([px[0], px[1]]));
            let g = f16_to_f32(u16::from_le_bytes([px[2], px[3]]));
            let b = f16_to_f32(u16::from_le_bytes([px[4], px[5]]));
            let a = f16_to_f32(u16::from_le_bytes([px[6], px[7]]));
            assert!(r.is_finite() && g.is_finite() && b.is_finite());
            assert!((a - 1.0).abs() < 1e-3);
            peak = peak.max(Vec3::new(r, g, b));
        }
        peak
    }

    #[test]
    fn hdr_sky_cubemap_is_64x64_rgba16f_with_calibrated_sun_disk_radiance() {
        assert_eq!(IBL_CUBEMAP_FACE_SIZE, 64);

        let face = RgbaImage::from_pixel(16, 16, image::Rgba([90, 120, 175, 255]));
        let faces: [Option<RgbaImage>; 6] = std::array::from_fn(|_| Some(face.clone()));
        let sun_dir = Vec3::new(0.25, 0.85, 0.45).normalize();

        // Blazing desert sun (Oasis, intensity 180): true HDR sun disk >> 1.0 linear.
        let (oasis_cube, _, _) = build_sky_ibl_cubemap_from_farbox_hdr(
            &faces,
            None,
            Some(sun_dir),
            Vec3::new(1.0, 0.94, 0.82),
            hdr_sun_radiance_scale(180.0),
        )
        .expect("oasis cubemap");
        assert_eq!(oasis_cube.texture_descriptor.size.width, 64);
        assert_eq!(oasis_cube.texture_descriptor.size.height, 64);
        assert_eq!(oasis_cube.texture_descriptor.size.depth_or_array_layers, 6);
        assert_eq!(
            oasis_cube.texture_descriptor.format,
            TextureFormat::Rgba16Float
        );
        let oasis_peak = cubemap_peak_linear_rgb(&oasis_cube);
        assert!(
            oasis_peak.x > 6.0 && oasis_peak.x > oasis_peak.z,
            "desert sun disk must exceed HDR 1.0 with warm tint, got {oasis_peak:?}"
        );

        // Stormy night sky (Radar, intensity 10): moody and restrained compared to Oasis.
        let (radar_cube, _) = build_fallback_hemisphere_cubemap_hdr(
            Vec3::new(0.05, 0.06, 0.09),
            Vec3::new(0.07, 0.08, 0.11),
            Vec3::new(0.02, 0.02, 0.03),
            Some(&RgbaImage::from_pixel(
                16,
                16,
                image::Rgba([80, 95, 120, 255]),
            )),
            Some(sun_dir),
            Vec3::new(0.75, 0.82, 1.0),
            hdr_sun_radiance_scale(10.0),
        );
        assert_eq!(
            radar_cube.texture_descriptor.format,
            TextureFormat::Rgba16Float
        );
        assert_eq!(radar_cube.texture_descriptor.size.width, 64);
        let radar_peak = cubemap_peak_linear_rgb(&radar_cube);
        assert!(
            radar_peak.max_element() < oasis_peak.max_element() * 0.25
                && radar_peak.max_element() < 1.8,
            "stormy night Radar HDR probe must stay moody/restrained, got {radar_peak:?}"
        );
    }

    #[test]
    fn interior_probe_radiance_tracks_sheltered_bunker_lightgrid_palette() {
        // 2x1x1 lightgrid: x=0 is a warm tungsten bunker cell under a roof at Y=256; x=1 is a
        // bright blue sunlit outdoor cell at ground Y=0.
        let mut bsp = map("textures/skies/test_farbox", true, 0);
        bsp.light_grid = LightGrid {
            origin: glam::Vec3::new(0.0, 0.0, 0.0),
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [4, 1, 1],
            cells: vec![
                LightGridCell {
                    ambient: [70, 42, 18],
                    directed: [55, 32, 12],
                    lat_long: [0, 0],
                },
                LightGridCell {
                    ambient: [65, 38, 16],
                    directed: [50, 30, 12],
                    lat_long: [0, 0],
                },
                LightGridCell {
                    ambient: [140, 170, 220],
                    directed: [200, 215, 250],
                    lat_long: [0, 0],
                },
                LightGridCell {
                    ambient: [140, 170, 220],
                    directed: [200, 215, 250],
                    lat_long: [0, 0],
                },
            ],
        };
        // First two X columns (`x` in `[0, 128)`) have a bunker roof at Y=256; last two are open
        // ground at Y=0.
        let ceiling =
            SkyCeilingMap::from_grid(-32.0, -32.0, 64.0, 4, 1, vec![256.0, 256.0, 0.0, 0.0]);
        let warm_probe = derive_interior_probe_radiance(&bsp, Some(&ceiling));
        assert!(
            warm_probe.x > warm_probe.z * 1.4,
            "sheltered tungsten bunker cells should yield warm interior probe, got {warm_probe:?}"
        );
        assert!(
            warm_probe.min_element() >= 0.025 && warm_probe.max_element() <= 0.28,
            "interior probe must stay in subtle bounce range, got {warm_probe:?}"
        );

        // Empty lightgrid falls back cleanly to DEFAULT_INTERIOR_PROBE_RADIANCE.
        bsp.light_grid.cells.clear();
        assert_eq!(
            derive_interior_probe_radiance(&bsp, Some(&ceiling)),
            DEFAULT_INTERIOR_PROBE_RADIANCE
        );
    }
}
