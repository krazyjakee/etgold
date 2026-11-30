//! Passive GPU/display/host hardware capability profiling and automatic graphics configuration
//! tuning (`#17`).
//!
//! - Captures [`RenderAdapterInfo`] (`name`, `device_type`, `vendor`, `device`, `backend`,
//!   `driver`, `driver_info`) and [`RenderDevice::limits`] once during [`RenderStartup`] without
//!   modifying `WgpuSettings` or requesting extra `wgpu` features.
//! - Combines adapter metadata with primary display resolution/scale and host CPU/RAM capacity
//!   into a pure, deterministic [`classify_hardware`] classifier mapping machines to
//!   [`HardwareTier::High`], [`HardwareTier::Mid`], [`HardwareTier::Low`], or
//!   [`HardwareTier::Software`].
//! - Runs automatic first-run tuning **once** on fresh installs (tracked by the archived
//!   `r_autoConfigVersion` cvar) without ever clobbering existing `etconfig.cfg` setups, user
//!   graphics overrides, or explicit `--preset` CLI launches.
//! - Exposes the detected profile and recommendation to **Options -> SYSTEM -> Graphics** (with
//!   an on-demand **Auto-Detect Recommended Settings** trigger) and `/versionInfo`.

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, OnceLock};

use bevy::prelude::*;
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use bevy::render::settings::WgpuLimits;
use bevy::render::{RenderApp, RenderStartup};
use bevy::window::{Monitor, PrimaryMonitor, PrimaryWindow};
use etgold_cvar::{CvarFlags, CvarRegistry};
use tracing::info;

use crate::config::{ConfigState, StartupCommands};
use crate::render::visual_lab::GraduatedEnhancements;
use crate::render::{GraphicsOverrides, RenderAntiAliasing, RenderSettings, VisualPreset};
use crate::ui::{CvarStore, GraphicsPreset};
use crate::vfx::{VfxQuality, vfx_quality_from_particle_cvar};

/// Persisted archive cvar recording whether first-run hardware auto-configuration has run.
pub const AUTO_CONFIG_VERSION_CVAR: &str = "r_autoConfigVersion";

/// Current schema version written to [`AUTO_CONFIG_VERSION_CVAR`] once first-run auto-config
/// runs (or is skipped because pre-existing user configuration was already present).
pub const CURRENT_AUTO_CONFIG_VERSION: i32 = 1;

/// Graphics cvars managed by hardware auto-configuration.
pub const MANAGED_GRAPHICS_CVARS: &[&str] = &[
    "r_visualPreset",
    "r_shadowQuality",
    "r_ssao",
    "r_bloomIntensity",
    "r_antialiasing",
    "r_waterQuality",
    "r_particleQuality",
    "r_scale",
    "r_expIbl",
    "r_expDirLightgrid",
    "r_expMicroDetail",
    "r_expWeatherSurfaces",
    "r_expSkyAtmosphere",
    "r_expPbrSidecars",
    "r_expAlphaShadows",
    "r_expShadowFilter",
    "r_expLightmapAo",
    "r_expHybridSun",
    "r_expAerialPerspective",
    "r_textureStreaming",
    "r_textureVramBudgetMb",
];

// ---------------------------------------------------------------------------------------------
// Snapshots & capability types
// ---------------------------------------------------------------------------------------------

/// Physical GPU adapter classification mirroring `wgpu::DeviceType` without requiring a direct
/// `wgpu` crate dependency in `etgold-client`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GpuDeviceType {
    /// Dedicated discrete GPU with separate VRAM.
    DiscreteGpu,
    /// Integrated GPU sharing host memory (including Apple Silicon unified-memory GPUs).
    IntegratedGpu,
    /// Virtualized / paravirtualized GPU (VMware, VirGL, QEMU, Parallels, etc.).
    VirtualGpu,
    /// CPU software rasterizer (`llvmpipe`, `lavapipe`, SwiftShader, WARP, etc.).
    Cpu,
    /// Unrecognized or unspecified adapter type.
    #[default]
    Other,
}

impl GpuDeviceType {
    /// Parses a `Debug`-formatted `wgpu::DeviceType` label.
    #[must_use]
    pub fn from_debug_label(label: &str) -> Self {
        match label.trim().to_ascii_lowercase().as_str() {
            "discretegpu" => Self::DiscreteGpu,
            "integratedgpu" => Self::IntegratedGpu,
            "virtualgpu" => Self::VirtualGpu,
            "cpu" => Self::Cpu,
            _ => Self::Other,
        }
    }

    /// Short human-readable label for UI and diagnostics.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::DiscreteGpu => "Discrete GPU",
            Self::IntegratedGpu => "Integrated GPU",
            Self::VirtualGpu => "Virtual GPU",
            Self::Cpu => "Software / CPU",
            Self::Other => "Other",
        }
    }
}

/// Subset of `wgpu::Limits` relevant to renderer quality classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GpuDeviceLimits {
    /// Maximum 2D texture width/height (standard modern GPUs report 8192–32768).
    pub max_texture_dimension_2d: u32,
    /// Maximum storage buffers accessible per shader stage.
    pub max_storage_buffers_per_shader_stage: u32,
    /// Maximum compute invocations per workgroup.
    pub max_compute_invocations_per_workgroup: u32,
    /// Maximum color attachments per render pass.
    pub max_color_attachments: u32,
    /// Maximum single GPU buffer allocation size in bytes.
    pub max_buffer_size: u64,
}

impl Default for GpuDeviceLimits {
    fn default() -> Self {
        Self {
            max_texture_dimension_2d: 8192,
            max_storage_buffers_per_shader_stage: 8,
            max_compute_invocations_per_workgroup: 256,
            max_color_attachments: 8,
            max_buffer_size: 256 * 1024 * 1024,
        }
    }
}

impl GpuDeviceLimits {
    /// Extracts the tracked subset from [`WgpuLimits`].
    #[must_use]
    pub const fn from_wgpu_limits(limits: &WgpuLimits) -> Self {
        Self {
            max_texture_dimension_2d: limits.max_texture_dimension_2d,
            max_storage_buffers_per_shader_stage: limits.max_storage_buffers_per_shader_stage,
            max_compute_invocations_per_workgroup: limits.max_compute_invocations_per_workgroup,
            max_color_attachments: limits.max_color_attachments,
            max_buffer_size: limits.max_buffer_size,
        }
    }

    /// Returns `true` when device limits are below baseline modern PBR/HDR requirements.
    #[must_use]
    pub const fn is_constrained(&self) -> bool {
        self.max_texture_dimension_2d < 4096
            || self.max_color_attachments < 4
            || self.max_storage_buffers_per_shader_stage < 4
            || self.max_buffer_size < 128 * 1024 * 1024
    }

    /// Returns `true` when device limits meet or exceed standard WebGPU/desktop baselines.
    #[must_use]
    pub const fn is_solid(&self) -> bool {
        self.max_texture_dimension_2d >= 8192
            && self.max_color_attachments >= 4
            && self.max_storage_buffers_per_shader_stage >= 8
            && self.max_buffer_size >= 256 * 1024 * 1024
    }
}

/// Passively probed GPU adapter metadata captured once at [`RenderStartup`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GpuAdapterSnapshot {
    /// `true` once `RenderStartup` captured a real [`RenderAdapterInfo`].
    pub probed: bool,
    /// Human-readable adapter name (e.g. `"NVIDIA GeForce RTX 4070"`).
    pub name: String,
    /// Adapter device class (`DiscreteGpu`, `IntegratedGpu`, `VirtualGpu`, `Cpu`, `Other`).
    pub device_type: GpuDeviceType,
    /// PCI / backend vendor ID.
    pub vendor: u32,
    /// PCI / backend device ID.
    pub device: u32,
    /// Active graphics backend label (e.g. `"Vulkan"`, `"Metal"`, `"Dx12"`).
    pub backend: String,
    /// Driver name (e.g. `"NVIDIA"`, `"radv"`, `"Intel"`).
    pub driver: String,
    /// Driver version / build string.
    pub driver_info: String,
    /// Probed device limits.
    pub limits: GpuDeviceLimits,
}

impl GpuAdapterSnapshot {
    /// Concise `"<name> (<backend>)"` display summary (`"Unavailable"` if unprobed).
    #[must_use]
    pub fn adapter_summary(&self) -> String {
        if !self.probed || self.name.is_empty() {
            return "Unavailable".to_owned();
        }
        if self.backend.is_empty() {
            self.name.clone()
        } else {
            format!("{} ({})", self.name, self.backend)
        }
    }
}

/// Primary display / window resolution and HiDPI scale snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplaySnapshot {
    /// Physical width in pixels.
    pub physical_width: u32,
    /// Physical height in pixels.
    pub physical_height: u32,
    /// OS HiDPI scale factor (e.g. `1.0`, `1.5`, `2.0`).
    pub scale_factor: f32,
}

impl Default for DisplaySnapshot {
    fn default() -> Self {
        Self {
            physical_width: 1280,
            physical_height: 720,
            scale_factor: 1.0,
        }
    }
}

impl DisplaySnapshot {
    /// Returns `true` for 4K/5K displays or HiDPI/Retina panels (`scale_factor >= 1.5` or
    /// physical pixel count >= 4K) where mid/low GPUs benefit from render-scale tuning.
    #[must_use]
    pub fn is_hidpi_or_4k(&self) -> bool {
        let pixels = u64::from(self.physical_width).saturating_mul(u64::from(self.physical_height));
        let scale = if self.scale_factor.is_finite() && self.scale_factor > 0.0 {
            self.scale_factor
        } else {
            1.0
        };
        scale >= 1.5
            || pixels >= 3840 * 2160
            || (self.physical_width >= 3000 && self.physical_height >= 1800)
    }
}

/// Lightweight host CPU & memory capacity snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostCapacitySnapshot {
    /// Logical CPU thread count (`std::thread::available_parallelism`).
    pub cpu_threads: usize,
    /// Total host RAM in MiB, when available without heavy platform dependencies.
    pub system_memory_mib: Option<u64>,
}

impl Default for HostCapacitySnapshot {
    fn default() -> Self {
        Self {
            cpu_threads: 4,
            system_memory_mib: None,
        }
    }
}

impl HostCapacitySnapshot {
    /// Probes current host logical CPU count and (where lightweight) total RAM.
    #[must_use]
    pub fn detect() -> Self {
        let cpu_threads = std::thread::available_parallelism()
            .map(NonZeroUsize::get)
            .unwrap_or(1);
        Self {
            cpu_threads,
            system_memory_mib: probe_system_memory_mib(),
        }
    }
}

/// Parses total RAM in MiB from Linux `/proc/meminfo` text (`MemTotal: <N> kB`).
#[must_use]
pub fn parse_proc_meminfo_mib(contents: &str) -> Option<u64> {
    for line in contents.lines() {
        let Some(rest) = line.strip_prefix("MemTotal:") else {
            continue;
        };
        let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        return Some(kb / 1024);
    }
    None
}

fn probe_system_memory_mib() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let contents = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_proc_meminfo_mib(&contents)
    }
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let bytes = std::str::from_utf8(&output.stdout)
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(bytes / (1024 * 1024))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// Complete passive hardware capability snapshot fed into [`classify_hardware`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HardwareSnapshot {
    /// GPU adapter metadata and device limits.
    pub gpu: GpuAdapterSnapshot,
    /// Primary display / window resolution and HiDPI scale.
    pub display: DisplaySnapshot,
    /// Host CPU threads and optional system RAM.
    pub host: HostCapacitySnapshot,
}

// ---------------------------------------------------------------------------------------------
// Classification & recommendation
// ---------------------------------------------------------------------------------------------

/// Coarse hardware performance tier produced by [`classify_hardware`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardwareTier {
    /// Modern discrete GPU or Apple Silicon (M1–M4+): full `ET Gold` quality.
    High,
    /// Modest discrete GPU, capable modern iGPU, or solid unknown adapter: balanced modern look.
    Mid,
    /// Older/low-end integrated or legacy GPU, or constrained host/limits: lightweight settings.
    Low,
    /// CPU software rasterizer or virtualized GPU: `Classic` SDR fast path.
    Software,
}

impl HardwareTier {
    /// Human-readable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::High => "High",
            Self::Mid => "Mid",
            Self::Low => "Low",
            Self::Software => "Software",
        }
    }

    /// Automatic HD texture streaming VRAM budget in MiB for this hardware tier (`#18`).
    #[must_use]
    pub const fn auto_texture_vram_budget_mb(self) -> u32 {
        match self {
            Self::High => 1024,
            Self::Mid => 512,
            Self::Low | Self::Software => 256,
        }
    }
}

/// Recommended graphics configuration derived from a [`HardwareSnapshot`].
#[derive(Debug, Clone, PartialEq)]
pub struct HardwareRecommendation {
    /// Classified hardware tier.
    pub tier: HardwareTier,
    /// Base renderer preset (`EtGold` for modern/HDR tiers, `Classic` for SDR fast path).
    pub base_preset: VisualPreset,
    /// Recommended `r_shadowQuality` (`0..=3`).
    pub shadow_quality: i32,
    /// Recommended `r_ssao`.
    pub ssao: bool,
    /// Recommended `r_bloomIntensity` (`0.0..=1.0`).
    pub bloom_intensity: f32,
    /// Recommended `r_antialiasing`.
    pub anti_aliasing: RenderAntiAliasing,
    /// Recommended `r_waterQuality` (`0..=2`).
    pub water_quality: i32,
    /// Recommended `r_particleQuality` (`0..=3`).
    pub particle_quality: i32,
    /// Recommended `r_scale` (`0.2..=4.0`).
    pub render_scale: f32,
    /// Recommended `r_textureStreaming` (`#18`).
    pub texture_streaming: bool,
    /// Recommended `r_textureVramBudgetMb` (`0` = Auto from tier, or explicit MiB, `#18`).
    pub texture_vram_budget_mb: u32,
    /// Recommended graduated `ET Gold` enhancements (`#13`).
    pub graduated: GraduatedEnhancements,
    /// Concise human-readable rationale for the classification.
    pub reason: String,
    /// Compact summary of the recommended settings for UI and `/versionInfo`.
    pub summary: String,
}

impl HardwareRecommendation {
    /// Resolves the [`GraphicsPreset`] (`ET Gold`, `Classic`, or `Custom`) matching these
    /// recommended settings, aligned with `SettingsDraft::detected_preset()`.
    #[must_use]
    pub fn graphics_preset(&self) -> GraphicsPreset {
        if self.shadow_quality == 3
            && !self.ssao
            && self.bloom_intensity.abs() < 0.005
            && self.anti_aliasing == RenderAntiAliasing::Fxaa
            && self.water_quality == 2
            && self.particle_quality == 3
            && self.texture_streaming
            && self.texture_vram_budget_mb == 0
            && self.graduated == GraduatedEnhancements::et_gold()
        {
            GraphicsPreset::EtGold
        } else if self.shadow_quality == 0
            && !self.ssao
            && self.bloom_intensity.abs() < 0.005
            && self.anti_aliasing == RenderAntiAliasing::Off
            && self.water_quality == 0
            && self.particle_quality == 0
            && !self.texture_streaming
            && self.texture_vram_budget_mb == 0
            && self.graduated == GraduatedEnhancements::classic()
        {
            GraphicsPreset::Classic
        } else {
            GraphicsPreset::Custom
        }
    }

    /// Converts the granular graphics settings into [`GraphicsOverrides`] for [`RenderSettings`].
    #[must_use]
    pub fn graphics_overrides(&self) -> GraphicsOverrides {
        if self.graphics_preset() != GraphicsPreset::Custom {
            return GraphicsOverrides::default();
        }
        GraphicsOverrides {
            shadow_quality: Some(self.shadow_quality.clamp(0, 3) as u8),
            ssao: Some(self.ssao),
            bloom_intensity: Some(self.bloom_intensity.clamp(0.0, 1.0)),
            anti_aliasing: Some(self.anti_aliasing),
            water_quality: Some(self.water_quality.clamp(0, 2) as u8),
        }
    }

    fn high(reason: impl Into<String>) -> Self {
        Self {
            tier: HardwareTier::High,
            base_preset: VisualPreset::EtGold,
            shadow_quality: 3,
            ssao: false,
            bloom_intensity: 0.0,
            anti_aliasing: RenderAntiAliasing::Fxaa,
            water_quality: 2,
            particle_quality: 3,
            render_scale: 1.0,
            texture_streaming: true,
            texture_vram_budget_mb: 0,
            graduated: GraduatedEnhancements::et_gold(),
            reason: reason.into(),
            summary: "ET Gold (full quality)".to_owned(),
        }
    }

    fn mid(hidpi: bool, reason: impl Into<String>) -> Self {
        let render_scale = if hidpi { 0.75 } else { 1.0 };
        let summary = if hidpi {
            "Balanced Custom (High shadows, Hardware2x2 PCF, Reflective water, 75% scale)"
                .to_owned()
        } else {
            "Balanced Custom (High shadows, Hardware2x2 PCF, Reflective water)".to_owned()
        };
        Self {
            tier: HardwareTier::Mid,
            base_preset: VisualPreset::EtGold,
            shadow_quality: 2,
            ssao: false,
            bloom_intensity: 0.0,
            anti_aliasing: RenderAntiAliasing::Fxaa,
            water_quality: 1,
            particle_quality: 2,
            render_scale,
            texture_streaming: true,
            texture_vram_budget_mb: 512,
            graduated: GraduatedEnhancements::balanced_mid(),
            reason: reason.into(),
            summary,
        }
    }

    fn low_lightweight(hidpi: bool, reason: impl Into<String>) -> Self {
        let render_scale = if hidpi { 0.75 } else { 1.0 };
        let summary = if hidpi {
            "Lightweight Custom (Low shadows, no SSAO/bloom, Classic water, 75% scale)".to_owned()
        } else {
            "Lightweight Custom (Low shadows, no SSAO/bloom, Classic water)".to_owned()
        };
        Self {
            tier: HardwareTier::Low,
            base_preset: VisualPreset::EtGold,
            shadow_quality: 1,
            ssao: false,
            bloom_intensity: 0.0,
            anti_aliasing: RenderAntiAliasing::Off,
            water_quality: 0,
            particle_quality: 1,
            render_scale,
            texture_streaming: true,
            texture_vram_budget_mb: 256,
            graduated: GraduatedEnhancements::lightweight_low(),
            reason: reason.into(),
            summary,
        }
    }

    fn low_classic(hidpi: bool, reason: impl Into<String>) -> Self {
        let render_scale = if hidpi { 0.75 } else { 1.0 };
        let summary = if hidpi {
            "Classic SDR fast path (75% scale)".to_owned()
        } else {
            "Classic SDR fast path".to_owned()
        };
        Self {
            tier: HardwareTier::Low,
            base_preset: VisualPreset::Classic,
            shadow_quality: 0,
            ssao: false,
            bloom_intensity: 0.0,
            anti_aliasing: RenderAntiAliasing::Off,
            water_quality: 0,
            particle_quality: 0,
            render_scale,
            texture_streaming: false,
            texture_vram_budget_mb: 0,
            graduated: GraduatedEnhancements::classic(),
            reason: reason.into(),
            summary,
        }
    }

    fn software(reason: impl Into<String>) -> Self {
        Self {
            tier: HardwareTier::Software,
            base_preset: VisualPreset::Classic,
            shadow_quality: 0,
            ssao: false,
            bloom_intensity: 0.0,
            anti_aliasing: RenderAntiAliasing::Off,
            water_quality: 0,
            particle_quality: 0,
            render_scale: 1.0,
            texture_streaming: false,
            texture_vram_budget_mb: 0,
            graduated: GraduatedEnhancements::classic(),
            reason: reason.into(),
            summary: "Classic SDR fast path".to_owned(),
        }
    }
}

/// Returns `true` when `haystack` (already ASCII-lowercased) contains `word` bounded by
/// non-alphanumeric characters (or string edges).
fn contains_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(offset) = haystack[start..].find(word) {
        let pos = start + offset;
        let end = pos + word.len();
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = end;
    }
    false
}

/// Extracts the leading decimal model number immediately following `prefix` in a lowercased GPU
/// adapter name (for example `"rx "` in `"amd radeon rx 6700 xt"` -> `Some(6700)`).
fn extract_model_number_after(lower: &str, prefix: &str) -> Option<u32> {
    let mut start = 0;
    while let Some(offset) = lower[start..].find(prefix) {
        let after = &lower[start + offset + prefix.len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(num) = digits.parse::<u32>() {
            return Some(num);
        }
        start += offset + prefix.len();
    }
    None
}

/// Returns `true` for CPU software rasterizers and virtualized GPU adapters.
#[must_use]
pub fn is_software_or_virtual_adapter_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const SUBSTRINGS: &[&str] = &[
        "llvmpipe",
        "lavapipe",
        "swiftshader",
        "microsoft basic render",
        "softpipe",
        "software",
        "virgl",
        "qemu",
        "svga3d",
        "vmware",
        "virtualbox",
        "vbox",
        "parallels",
        "virtio",
        "paravirtual",
    ];
    SUBSTRINGS.iter().any(|token| lower.contains(token))
        || contains_word(&lower, "warp")
        || contains_word(&lower, "swr")
}

/// Returns `true` for modern Apple Silicon GPUs (M1, M2, M3, M4, M5, etc.).
fn is_apple_silicon(lower: &str, vendor: u32) -> bool {
    const APPLE_VENDOR_ID: u32 = 0x106B;
    const SILICON_TOKENS: &[&str] = &["apple m1", "apple m2", "apple m3", "apple m4", "apple m5"];
    if SILICON_TOKENS.iter().any(|t| lower.contains(t)) {
        return true;
    }
    (lower.contains("apple") || vendor == APPLE_VENDOR_ID)
        && (contains_word(lower, "m1")
            || contains_word(lower, "m2")
            || contains_word(lower, "m3")
            || contains_word(lower, "m4")
            || contains_word(lower, "m5")
            || lower.contains("apple gpu"))
}

/// Returns `true` for modern high-performance discrete GPU families.
fn is_high_discrete_gpu(lower: &str) -> bool {
    if lower.contains("rtx") || contains_word(lower, "titan") {
        return true;
    }
    if let Some(gtx) = extract_model_number_after(lower, "gtx ")
        && (gtx >= 1600 || (1070..=1089).contains(&gtx))
    {
        return true;
    }
    if let Some(rx) = extract_model_number_after(lower, "rx ")
        && rx >= 5000
    {
        return true;
    }
    if lower.contains("radeon vii")
        || lower.contains("vega 56")
        || lower.contains("vega 64")
        || lower.contains("radeon pro w6")
        || lower.contains("radeon pro w7")
    {
        return true;
    }
    if lower.contains("arc")
        && (extract_model_number_after(lower, "arc a").is_some_and(|n| n >= 300)
            || extract_model_number_after(lower, "arc(tm) a").is_some_and(|n| n >= 300)
            || extract_model_number_after(lower, "arc b").is_some_and(|n| n >= 500)
            || extract_model_number_after(lower, "arc(tm) b").is_some_and(|n| n >= 500)
            || lower.contains("arc pro"))
    {
        return true;
    }
    false
}

/// Returns `true` for older or entry-level discrete GPUs better served by lightweight settings.
fn is_low_discrete_gpu(lower: &str) -> bool {
    if lower.contains("geforce gt ") || contains_word(lower, "gt") {
        return true;
    }
    if extract_model_number_after(lower, "mx").is_some_and(|n| (100..600).contains(&n)) {
        return true;
    }
    if let Some(gtx) = extract_model_number_after(lower, "gtx ")
        && gtx < 900
    {
        return true;
    }
    if let Some(rx) = extract_model_number_after(lower, "rx ")
        && (400..=560).contains(&rx)
    {
        return true;
    }
    lower.contains("radeon r5")
        || lower.contains("radeon r7")
        || lower.contains("radeon hd")
        || lower.contains("quadro k")
        || lower.contains("nvs ")
}

/// Returns `true` for capable modern integrated GPUs (Intel Iris Xe / Arc iGPU, AMD RDNA
/// 660M/680M/740M/760M/780M/880M/890M, Steam Deck Van Gogh).
fn is_capable_integrated_gpu(lower: &str) -> bool {
    const CAPABLE_TOKENS: &[&str] = &[
        "iris xe",
        "iris(r) xe",
        "iris(tm) xe",
        "arc graphics",
        "arc(tm) graphics",
        "660m",
        "680m",
        "740m",
        "760m",
        "780m",
        "880m",
        "890m",
        "rdna",
        "vangogh",
        "van gogh",
        "custom gpu 0405",
        "rembrandt",
        "phoenix",
        "hawk point",
        "strix",
    ];
    CAPABLE_TOKENS.iter().any(|t| lower.contains(t))
}

/// Returns `true` for very old integrated GPUs that should default straight to Classic SDR.
fn is_legacy_integrated_gpu(lower: &str) -> bool {
    if lower.contains("gma") || lower.contains("radeon hd") || lower.contains("radeon r2") {
        return true;
    }
    if lower.contains("radeon r3") || lower.contains("radeon r4") || lower.contains("radeon r5") {
        return true;
    }
    if let Some(hd) = extract_model_number_after(lower, "hd graphics ")
        && hd < 600
    {
        return true;
    }
    false
}

/// Pure, deterministic hardware-tier classifier mapping a probed [`HardwareSnapshot`] to a
/// [`HardwareRecommendation`].
#[must_use]
pub fn classify_hardware(snapshot: &HardwareSnapshot) -> HardwareRecommendation {
    let gpu = &snapshot.gpu;
    let name_lower = gpu.name.trim().to_ascii_lowercase();
    let hidpi = snapshot.display.is_hidpi_or_4k();
    let low_ram = snapshot.host.system_memory_mib.is_some_and(|m| m <= 4096);
    let modest_ram = snapshot.host.system_memory_mib.is_some_and(|m| m < 6144);
    let low_cpu = snapshot.host.cpu_threads <= 2;

    // 1. Software / virtualized adapters always use the Classic SDR fast path.
    if matches!(
        gpu.device_type,
        GpuDeviceType::Cpu | GpuDeviceType::VirtualGpu
    ) || is_software_or_virtual_adapter_name(&name_lower)
    {
        return HardwareRecommendation::software(
            "Software or virtualized GPU detected; using Classic SDR fast path.",
        );
    }

    // 2. Unprobed snapshot (e.g. headless test without RenderApp): safe balanced fallback.
    if !gpu.probed {
        return HardwareRecommendation::mid(
            false,
            "GPU adapter not probed; using balanced fallback settings.",
        );
    }

    // 3. Constrained wgpu device limits always step down to Classic SDR.
    if gpu.limits.is_constrained() {
        return HardwareRecommendation::low_classic(
            hidpi,
            "GPU device limits are constrained; using Classic SDR fast path.",
        );
    }

    // 4. Modern Apple Silicon (M1/M2/M3/M4+) reports IntegratedGpu on Metal but runs full ET Gold.
    if is_apple_silicon(&name_lower, gpu.vendor) {
        return HardwareRecommendation::high(
            "Apple Silicon GPU detected; full ET Gold quality recommended.",
        );
    }

    // 5. Classify by device type and adapter family.
    match gpu.device_type {
        GpuDeviceType::DiscreteGpu => {
            if is_low_discrete_gpu(&name_lower) {
                if low_ram || low_cpu {
                    HardwareRecommendation::low_classic(
                        hidpi,
                        "Legacy entry-level discrete GPU with limited host capacity; \
                         using Classic SDR.",
                    )
                } else {
                    HardwareRecommendation::low_lightweight(
                        hidpi,
                        "Entry-level or legacy discrete GPU detected; using lightweight settings.",
                    )
                }
            } else if is_high_discrete_gpu(&name_lower) {
                HardwareRecommendation::high(
                    "Modern discrete GPU detected; full ET Gold quality recommended.",
                )
            } else {
                HardwareRecommendation::mid(
                    hidpi,
                    if hidpi {
                        "Modest discrete GPU on a HiDPI/4K display; balanced settings with \
                         75% render scale recommended."
                    } else {
                        "Modest discrete GPU detected; balanced modern settings recommended."
                    },
                )
            }
        }
        GpuDeviceType::IntegratedGpu => {
            if is_capable_integrated_gpu(&name_lower) && !low_cpu && !modest_ram {
                HardwareRecommendation::mid(
                    hidpi,
                    if hidpi {
                        "Capable integrated GPU on a HiDPI/4K display; balanced settings with \
                         75% render scale recommended."
                    } else {
                        "Capable integrated GPU detected; balanced modern settings recommended."
                    },
                )
            } else if is_legacy_integrated_gpu(&name_lower) || low_ram || low_cpu {
                HardwareRecommendation::low_classic(
                    hidpi,
                    "Older or resource-constrained integrated GPU detected; \
                     using Classic SDR fast path.",
                )
            } else {
                HardwareRecommendation::low_lightweight(
                    hidpi,
                    if hidpi {
                        "Integrated GPU on a HiDPI/4K display; lightweight settings with \
                         75% render scale recommended."
                    } else {
                        "Integrated GPU detected; lightweight graphics settings recommended."
                    },
                )
            }
        }
        GpuDeviceType::Other => {
            if is_high_discrete_gpu(&name_lower) {
                HardwareRecommendation::high(
                    "Modern high-performance GPU detected; full ET Gold quality recommended.",
                )
            } else if gpu.limits.is_solid() && !low_cpu && !modest_ram {
                HardwareRecommendation::mid(
                    hidpi,
                    "Unrecognized GPU adapter with solid limits; \
                     balanced modern settings recommended.",
                )
            } else {
                HardwareRecommendation::low_lightweight(
                    hidpi,
                    "Unrecognized GPU adapter with modest host capacity; \
                     using lightweight settings.",
                )
            }
        }
        GpuDeviceType::Cpu | GpuDeviceType::VirtualGpu => unreachable!("handled in step 1"),
    }
}

// ---------------------------------------------------------------------------------------------
// Cvar & runtime application + first-run gating
// ---------------------------------------------------------------------------------------------

/// Registers [`AUTO_CONFIG_VERSION_CVAR`] (`"0"`, archived) if not already defined.
pub fn register_hardware_profile_cvars(reg: &mut CvarRegistry) {
    let _ = reg.register(AUTO_CONFIG_VERSION_CVAR, "0", CvarFlags::ARCHIVE);
}

/// Applies all graphics cvars in `rec` (`r_shadowQuality`, `r_ssao`, `r_bloomIntensity`,
/// `r_antialiasing`, `r_waterQuality`, `r_particleQuality`, `r_scale`, graduated `ET Gold`
/// enhancements, and `r_visualPreset`).
pub fn apply_recommendation_to_cvars(rec: &HardwareRecommendation, cvars: &mut CvarRegistry) {
    let _ = cvars.set_i32("r_shadowQuality", rec.shadow_quality.clamp(0, 3));
    let _ = cvars.set_bool("r_ssao", rec.ssao);
    let _ = cvars.set(
        "r_bloomIntensity",
        &format!("{:.2}", rec.bloom_intensity.clamp(0.0, 1.0)),
    );
    let _ = cvars.set("r_antialiasing", rec.anti_aliasing.cvar_value());
    let _ = cvars.set_i32("r_waterQuality", rec.water_quality.clamp(0, 2));
    let _ = cvars.set_i32("r_particleQuality", rec.particle_quality.clamp(0, 3));
    let stream_val = if rec.texture_streaming { "1" } else { "0" };
    if cvars.get("r_textureStreaming").is_some() {
        let _ = cvars.set("r_textureStreaming", stream_val);
    } else {
        let _ = cvars.set_with_flags("r_textureStreaming", stream_val, CvarFlags::ARCHIVE);
    }
    let budget_str = rec.texture_vram_budget_mb.to_string();
    if cvars.get("r_textureVramBudgetMb").is_some() {
        let _ = cvars.set("r_textureVramBudgetMb", &budget_str);
    } else {
        let _ = cvars.set_with_flags("r_textureVramBudgetMb", &budget_str, CvarFlags::ARCHIVE);
    }
    rec.graduated.write_to_cvars(cvars);

    let clamped_scale = if rec.render_scale.is_finite() {
        rec.render_scale.clamp(0.2, 4.0)
    } else {
        1.0
    };
    let scale_str = if (clamped_scale - 1.0).abs() < 1e-3 {
        "1".to_owned()
    } else {
        format!("{clamped_scale:.2}")
    };
    if cvars.get("r_scale").is_some() {
        let _ = cvars.set("r_scale", &scale_str);
    } else {
        let _ = cvars.set_with_flags("r_scale", &scale_str, CvarFlags::ARCHIVE);
    }

    let _ = cvars.set("r_visualPreset", rec.graphics_preset().cvar_value());
}

/// Synchronizes [`RenderSettings`] immediately to match `rec`.
pub fn apply_recommendation_to_render_settings(
    rec: &HardwareRecommendation,
    settings: &mut RenderSettings,
) {
    settings.preset = rec.base_preset;
    settings.overrides = rec.graphics_overrides();
    settings.render_scale = if rec.render_scale.is_finite() {
        rec.render_scale.clamp(0.2, 4.0)
    } else {
        1.0
    };
}

/// Returns `true` when any managed graphics cvar was explicitly set via `+set` or modified
/// away from its registered default (e.g., by `etconfig.cfg` or `autoexec.cfg`).
#[must_use]
pub fn has_user_graphics_overrides(
    cvars: &CvarRegistry,
    startup: Option<&StartupCommands>,
) -> bool {
    if let Some(startup) = startup
        && MANAGED_GRAPHICS_CVARS
            .iter()
            .any(|name| startup.variable(name).is_some())
    {
        return true;
    }
    MANAGED_GRAPHICS_CVARS.iter().any(|name| {
        cvars
            .get(name)
            .is_some_and(|c| c.modification_count() > 0 || c.value() != c.reset_value())
    })
}

/// Inputs governing whether first-run automatic hardware tuning should run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoConfigInputs {
    /// Persisted `r_autoConfigVersion` value (`0` = never configured).
    pub auto_config_version: i32,
    /// `true` once `RenderStartup` delivered a GPU adapter snapshot.
    pub hardware_probed: bool,
    /// `true` when an existing `etconfig.cfg` was already on disk at startup.
    pub had_existing_config: bool,
    /// `true` when any managed graphics cvar was modified by config scripts or `+set`.
    pub has_user_graphics_overrides: bool,
    /// `true` when `--preset` was explicitly passed on the command line for this launch.
    pub explicit_preset_cli: bool,
}

/// Decision produced by [`decide_first_run_auto_config`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoConfigDecision {
    /// Fresh install: apply the hardware recommendation and set `r_autoConfigVersion = 1`.
    ApplyAndMark,
    /// Existing user setup: leave graphics cvars untouched and set `r_autoConfigVersion = 1`.
    MarkOnly,
    /// Do not modify any cvars on this launch.
    Skip,
}

/// Pure first-run auto-configuration gate guaranteeing returning users, imported configs, and
/// explicit `--preset` CLI launches are never overwritten.
#[must_use]
pub const fn decide_first_run_auto_config(inputs: AutoConfigInputs) -> AutoConfigDecision {
    if !inputs.hardware_probed || inputs.auto_config_version >= CURRENT_AUTO_CONFIG_VERSION {
        return AutoConfigDecision::Skip;
    }
    if inputs.explicit_preset_cli {
        return AutoConfigDecision::Skip;
    }
    if inputs.had_existing_config || inputs.has_user_graphics_overrides {
        return AutoConfigDecision::MarkOnly;
    }
    AutoConfigDecision::ApplyAndMark
}

// ---------------------------------------------------------------------------------------------
// Global read-only summary for `/versionInfo`
// ---------------------------------------------------------------------------------------------

/// Compact hardware summary shared with console commands (`/versionInfo`) outside Bevy ECS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardwareVersionSummary {
    /// Adapter description (`"<name> (<backend>)"`).
    pub adapter: String,
    /// Active graphics backend label (`"Vulkan"`, `"Metal"`, `"Dx12"`, ...).
    pub backend: String,
    /// Classified [`HardwareTier`].
    pub tier: HardwareTier,
    /// Short recommendation summary string.
    pub recommendation_summary: String,
}

static LATEST_SUMMARY: Mutex<Option<HardwareVersionSummary>> = Mutex::new(None);

/// Stores the latest probed summary for `/versionInfo`.
pub fn set_latest_version_summary(summary: Option<HardwareVersionSummary>) {
    if let Ok(mut slot) = LATEST_SUMMARY.lock() {
        *slot = summary;
    }
}

/// Returns a copy of the latest probed [`HardwareVersionSummary`], if any.
#[must_use]
pub fn latest_version_summary() -> Option<HardwareVersionSummary> {
    LATEST_SUMMARY.lock().ok().and_then(|slot| slot.clone())
}

// ---------------------------------------------------------------------------------------------
// Bevy plugin & systems
// ---------------------------------------------------------------------------------------------

/// Startup CLI policy telling [`HardwareProfilePlugin`] whether `--preset` was passed explicitly.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HardwareAutoConfigPolicy {
    /// `true` when the user explicitly passed `--preset <value>` on the command line.
    pub explicit_preset_override: bool,
}

/// Shared one-shot channel delivering the [`GpuAdapterSnapshot`] from `RenderApp` (`RenderStartup`)
/// into the main world without blocking startup or mutating `WgpuSettings`.
#[derive(Resource, Debug, Clone, Default)]
pub struct HardwareProbeSlot(pub Arc<OnceLock<GpuAdapterSnapshot>>);

/// Live main-world hardware profile and recommendation state.
#[derive(Resource, Debug, Clone)]
pub struct HardwareProfileState {
    /// Latest probed hardware snapshot (GPU, display, host).
    pub snapshot: HardwareSnapshot,
    /// Deterministic recommendation derived from [`Self::snapshot`].
    pub recommendation: HardwareRecommendation,
    /// Whether the first-run auto-config check has been evaluated this session.
    pub auto_config_evaluated: bool,
    /// Whether automatic tuning was applied on this launch (fresh install).
    pub applied_on_first_run: bool,
}

impl Default for HardwareProfileState {
    fn default() -> Self {
        let snapshot = HardwareSnapshot {
            host: HostCapacitySnapshot::detect(),
            ..HardwareSnapshot::default()
        };
        let recommendation = classify_hardware(&snapshot);
        Self {
            snapshot,
            recommendation,
            auto_config_evaluated: false,
            applied_on_first_run: false,
        }
    }
}

/// Passively probes GPU adapter metadata and limits once in [`RenderStartup`], keeps
/// [`HardwareProfileState`] updated in the main world, and applies first-run auto-configuration
/// on fresh installs.
#[derive(Debug, Default, Clone, Copy)]
pub struct HardwareProfilePlugin;

impl Plugin for HardwareProfilePlugin {
    fn build(&self, app: &mut App) {
        let slot = HardwareProbeSlot::default();
        app.insert_resource(slot.clone())
            .init_resource::<HardwareProfileState>()
            .init_resource::<HardwareAutoConfigPolicy>()
            .add_systems(Startup, register_hardware_profile_cvars_system)
            .add_systems(
                Update,
                (
                    sync_hardware_profile_system,
                    apply_first_run_auto_config_system.after(sync_hardware_profile_system),
                ),
            );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .insert_resource(slot)
            .add_systems(RenderStartup, probe_gpu_hardware_system);
    }
}

fn register_hardware_profile_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_hardware_profile_cvars(&mut cvars.0);
    }
}

/// Render-world startup probe capturing `RenderAdapterInfo` and `RenderDevice::limits()` passively.
fn probe_gpu_hardware_system(
    render_device: Option<Res<RenderDevice>>,
    adapter_info: Option<Res<RenderAdapterInfo>>,
    slot: Res<HardwareProbeSlot>,
) {
    let snapshot = match adapter_info {
        Some(info) => {
            let limits = render_device
                .as_ref()
                .map_or_else(GpuDeviceLimits::default, |dev| {
                    GpuDeviceLimits::from_wgpu_limits(&dev.limits())
                });
            GpuAdapterSnapshot {
                probed: true,
                name: info.name.trim().to_owned(),
                device_type: GpuDeviceType::from_debug_label(&format!("{:?}", info.device_type)),
                vendor: info.vendor,
                device: info.device,
                backend: format!("{:?}", info.backend),
                driver: info.driver.trim().to_owned(),
                driver_info: info.driver_info.trim().to_owned(),
                limits,
            }
        }
        None => GpuAdapterSnapshot::default(),
    };
    let _ = slot.0.set(snapshot);
}

fn current_display_snapshot(
    windows: &Query<&Window, With<PrimaryWindow>>,
    monitors: &Query<(&Monitor, Has<PrimaryMonitor>)>,
) -> DisplaySnapshot {
    let primary_monitor = monitors
        .iter()
        .find(|(_, is_primary)| *is_primary)
        .or_else(|| monitors.iter().next())
        .map(|(m, _)| m);

    if let Some(monitor) = primary_monitor
        && monitor.physical_width > 0
        && monitor.physical_height > 0
    {
        let scale = if monitor.scale_factor.is_finite() && monitor.scale_factor > 0.0 {
            monitor.scale_factor as f32
        } else {
            1.0
        };
        return DisplaySnapshot {
            physical_width: monitor.physical_width,
            physical_height: monitor.physical_height,
            scale_factor: scale,
        };
    }

    if let Ok(window) = windows.single()
        && window.physical_width() > 0
        && window.physical_height() > 0
    {
        let base = window.resolution.base_scale_factor();
        let scale = if base.is_finite() && base > 0.0 {
            base
        } else {
            1.0
        };
        return DisplaySnapshot {
            physical_width: window.physical_width(),
            physical_height: window.physical_height(),
            scale_factor: scale,
        };
    }

    DisplaySnapshot::default()
}

/// Copies the one-shot [`HardwareProbeSlot`] and primary display metadata into
/// [`HardwareProfileState`], only mutating when the snapshot actually changes.
pub fn sync_hardware_profile_system(
    slot: Option<Res<HardwareProbeSlot>>,
    mut state: ResMut<HardwareProfileState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    monitors: Query<(&Monitor, Has<PrimaryMonitor>)>,
    mut gpu_applied: Local<bool>,
) {
    let mut changed = false;
    if !*gpu_applied && let Some(gpu) = slot.as_deref().and_then(|s| s.0.get()) {
        *gpu_applied = true;
        if state.snapshot.gpu != *gpu {
            state.snapshot.gpu = gpu.clone();
            changed = true;
        }
    }

    let display = current_display_snapshot(&windows, &monitors);
    if state.snapshot.display != display {
        state.snapshot.display = display;
        changed = true;
    }

    if changed {
        state.recommendation = classify_hardware(&state.snapshot);
        if state.snapshot.gpu.probed {
            set_latest_version_summary(Some(HardwareVersionSummary {
                adapter: state.snapshot.gpu.adapter_summary(),
                backend: state.snapshot.gpu.backend.clone(),
                tier: state.recommendation.tier,
                recommendation_summary: state.recommendation.summary.clone(),
            }));
        }
    }
}

/// Evaluates first-run automatic graphics tuning once after configs have finished loading and
/// the passive GPU probe has completed.
#[allow(clippy::too_many_arguments)]
pub fn apply_first_run_auto_config_system(
    mut state: ResMut<HardwareProfileState>,
    policy: Option<Res<HardwareAutoConfigPolicy>>,
    startup: Option<Res<StartupCommands>>,
    mut config: Option<ResMut<ConfigState>>,
    mut cvars: Option<ResMut<CvarStore>>,
    mut render_settings: Option<ResMut<RenderSettings>>,
    mut vfx_quality: Option<ResMut<VfxQuality>>,
) {
    if state.auto_config_evaluated || !state.snapshot.gpu.probed {
        return;
    }
    let Some(config) = config.as_deref_mut() else {
        return;
    };
    if !config.is_loaded() {
        return;
    }
    let Some(cvars) = cvars.as_deref_mut() else {
        return;
    };

    state.auto_config_evaluated = true;

    let inputs = AutoConfigInputs {
        auto_config_version: cvars.0.get_i32(AUTO_CONFIG_VERSION_CVAR).unwrap_or(0),
        hardware_probed: state.snapshot.gpu.probed,
        had_existing_config: config.had_existing_config(),
        has_user_graphics_overrides: has_user_graphics_overrides(&cvars.0, startup.as_deref()),
        explicit_preset_cli: policy
            .as_deref()
            .is_some_and(|p| p.explicit_preset_override),
    };

    match decide_first_run_auto_config(inputs) {
        AutoConfigDecision::ApplyAndMark => {
            let rec = state.recommendation.clone();
            apply_recommendation_to_cvars(&rec, &mut cvars.0);
            let _ = cvars
                .0
                .set_i32(AUTO_CONFIG_VERSION_CVAR, CURRENT_AUTO_CONFIG_VERSION);
            if let Some(settings) = render_settings.as_deref_mut() {
                apply_recommendation_to_render_settings(&rec, settings);
            }
            if let Some(vfx) = vfx_quality.as_deref_mut() {
                *vfx = vfx_quality_from_particle_cvar(rec.particle_quality);
            }
            crate::vfx::gore::apply_gore_preset(
                &mut cvars.0,
                rec.graphics_preset() == GraphicsPreset::Classic,
            );
            config.request_write();
            state.applied_on_first_run = true;
            info!(
                adapter = %state.snapshot.gpu.adapter_summary(),
                tier = rec.tier.label(),
                preset = rec.graphics_preset().label(),
                render_scale = rec.render_scale,
                "Applied first-run hardware-recommended graphics settings"
            );
        }
        AutoConfigDecision::MarkOnly => {
            let _ = cvars
                .0
                .set_i32(AUTO_CONFIG_VERSION_CVAR, CURRENT_AUTO_CONFIG_VERSION);
            config.request_write();
            info!(
                adapter = %state.snapshot.gpu.adapter_summary(),
                tier = state.recommendation.tier.label(),
                "Preserved existing user graphics configuration; marked r_autoConfigVersion=1"
            );
        }
        AutoConfigDecision::Skip => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConfigPhase;
    use crate::ui::settings::SettingsDraft;

    fn snapshot_with(
        name: &str,
        device_type: GpuDeviceType,
        vendor: u32,
        backend: &str,
        display: DisplaySnapshot,
        host: HostCapacitySnapshot,
        limits: GpuDeviceLimits,
    ) -> HardwareSnapshot {
        HardwareSnapshot {
            gpu: GpuAdapterSnapshot {
                probed: true,
                name: name.to_owned(),
                device_type,
                vendor,
                device: 0,
                backend: backend.to_owned(),
                driver: String::new(),
                driver_info: String::new(),
                limits,
            },
            display,
            host,
        }
    }

    fn standard_1080p() -> DisplaySnapshot {
        DisplaySnapshot {
            physical_width: 1920,
            physical_height: 1080,
            scale_factor: 1.0,
        }
    }

    fn hidpi_4k() -> DisplaySnapshot {
        DisplaySnapshot {
            physical_width: 3840,
            physical_height: 2160,
            scale_factor: 2.0,
        }
    }

    fn desktop_host() -> HostCapacitySnapshot {
        HostCapacitySnapshot {
            cpu_threads: 16,
            system_memory_mib: Some(32_768),
        }
    }

    #[test]
    fn classifies_modern_discrete_gpus_as_high_et_gold() {
        for (name, vendor, backend) in [
            ("NVIDIA GeForce RTX 4070", 0x10DE, "Vulkan"),
            ("NVIDIA GeForce GTX 1660 SUPER", 0x10DE, "Dx12"),
            ("AMD Radeon RX 6700 XT", 0x1002, "Vulkan"),
            ("AMD Radeon RX 7900 XTX", 0x1002, "Vulkan"),
            ("Intel(R) Arc(TM) A770 Graphics", 0x8086, "Vulkan"),
            ("Intel(R) Arc(TM) B580 Graphics", 0x8086, "Dx12"),
        ] {
            let snap = snapshot_with(
                name,
                GpuDeviceType::DiscreteGpu,
                vendor,
                backend,
                standard_1080p(),
                desktop_host(),
                GpuDeviceLimits::default(),
            );
            let rec = classify_hardware(&snap);
            assert_eq!(rec.tier, HardwareTier::High, "GPU: {name}");
            assert_eq!(rec.base_preset, VisualPreset::EtGold);
            assert_eq!(rec.graphics_preset(), GraphicsPreset::EtGold);
            assert_eq!(rec.shadow_quality, 3);
            assert!(!rec.ssao);
            assert!(rec.bloom_intensity.abs() < 1e-4);
            assert_eq!(rec.anti_aliasing, RenderAntiAliasing::Fxaa);
            assert_eq!(rec.water_quality, 2);
            assert_eq!(rec.particle_quality, 3);
            assert!((rec.render_scale - 1.0).abs() < 1e-4);
            assert_eq!(rec.graduated, GraduatedEnhancements::et_gold());
        }
    }

    #[test]
    fn classifies_apple_silicon_m1_to_m4_as_high_et_gold() {
        let retina = DisplaySnapshot {
            physical_width: 3024,
            physical_height: 1964,
            scale_factor: 2.0,
        };
        for name in ["Apple M1", "Apple M2 Pro", "Apple M3 Max", "Apple M4"] {
            let snap = snapshot_with(
                name,
                GpuDeviceType::IntegratedGpu,
                0x106B,
                "Metal",
                retina,
                HostCapacitySnapshot {
                    cpu_threads: 10,
                    system_memory_mib: Some(16_384),
                },
                GpuDeviceLimits::default(),
            );
            let rec = classify_hardware(&snap);
            assert_eq!(rec.tier, HardwareTier::High, "Apple Silicon: {name}");
            assert_eq!(rec.graphics_preset(), GraphicsPreset::EtGold);
            assert_eq!(rec.shadow_quality, 3);
            assert!(!rec.ssao);
            assert!((rec.render_scale - 1.0).abs() < 1e-4);
        }
    }

    #[test]
    fn classifies_older_intel_mac_and_uhd_igpus_as_low() {
        let retina = DisplaySnapshot {
            physical_width: 2880,
            physical_height: 1800,
            scale_factor: 2.0,
        };
        let intel_mac = snapshot_with(
            "Intel(R) Iris(TM) Plus Graphics 640",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Metal",
            retina,
            HostCapacitySnapshot {
                cpu_threads: 4,
                system_memory_mib: Some(8_192),
            },
            GpuDeviceLimits::default(),
        );
        let rec_mac = classify_hardware(&intel_mac);
        assert_eq!(rec_mac.tier, HardwareTier::Low);
        assert!(!rec_mac.ssao);
        assert_eq!(rec_mac.shadow_quality, 1);
        assert_eq!(rec_mac.water_quality, 0);
        assert_eq!(rec_mac.particle_quality, 1);
        assert_eq!(rec_mac.anti_aliasing, RenderAntiAliasing::Off);
        assert!((rec_mac.bloom_intensity - 0.0).abs() < 1e-4);
        assert!((rec_mac.render_scale - 0.75).abs() < 1e-4);
        assert_eq!(rec_mac.graduated, GraduatedEnhancements::lightweight_low());

        let uhd_1080p = snapshot_with(
            "Intel(R) UHD Graphics 630",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
            standard_1080p(),
            HostCapacitySnapshot {
                cpu_threads: 8,
                system_memory_mib: Some(16_384),
            },
            GpuDeviceLimits::default(),
        );
        let rec_uhd = classify_hardware(&uhd_1080p);
        assert_eq!(rec_uhd.tier, HardwareTier::Low);
        assert!((rec_uhd.render_scale - 1.0).abs() < 1e-4);

        // Very old / severely constrained iGPU steps all the way down to Classic SDR.
        let legacy = snapshot_with(
            "Intel(R) HD Graphics 4000",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
            standard_1080p(),
            HostCapacitySnapshot {
                cpu_threads: 2,
                system_memory_mib: Some(4_096),
            },
            GpuDeviceLimits::default(),
        );
        let rec_legacy = classify_hardware(&legacy);
        assert_eq!(rec_legacy.tier, HardwareTier::Low);
        assert_eq!(rec_legacy.base_preset, VisualPreset::Classic);
        assert_eq!(rec_legacy.graphics_preset(), GraphicsPreset::Classic);
    }

    #[test]
    fn classifies_mid_tier_igpus_and_modest_discrete_with_hidpi_scaling() {
        let iris_xe = snapshot_with(
            "Intel(R) Iris(R) Xe Graphics",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
            standard_1080p(),
            HostCapacitySnapshot {
                cpu_threads: 8,
                system_memory_mib: Some(16_384),
            },
            GpuDeviceLimits::default(),
        );
        let rec_1080 = classify_hardware(&iris_xe);
        assert_eq!(rec_1080.tier, HardwareTier::Mid);
        assert_eq!(rec_1080.base_preset, VisualPreset::EtGold);
        assert_eq!(rec_1080.graphics_preset(), GraphicsPreset::Custom);
        assert_eq!(rec_1080.shadow_quality, 2);
        assert!(!rec_1080.ssao);
        assert_eq!(rec_1080.water_quality, 1);
        assert_eq!(rec_1080.particle_quality, 2);
        assert!((rec_1080.render_scale - 1.0).abs() < 1e-4);
        assert_eq!(rec_1080.graduated, GraduatedEnhancements::balanced_mid());

        let radeon_780m_4k = snapshot_with(
            "AMD Radeon 780M Graphics",
            GpuDeviceType::IntegratedGpu,
            0x1002,
            "Vulkan",
            hidpi_4k(),
            HostCapacitySnapshot {
                cpu_threads: 16,
                system_memory_mib: Some(32_768),
            },
            GpuDeviceLimits::default(),
        );
        let rec_4k = classify_hardware(&radeon_780m_4k);
        assert_eq!(rec_4k.tier, HardwareTier::Mid);
        assert!((rec_4k.render_scale - 0.75).abs() < 1e-4);

        // Older Polaris RX 580 is modest discrete -> Mid (must not confuse 580 with RX 5000+).
        let rx580 = snapshot_with(
            "AMD Radeon RX 580 Series",
            GpuDeviceType::DiscreteGpu,
            0x1002,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        assert_eq!(classify_hardware(&rx580).tier, HardwareTier::Mid);
    }

    #[test]
    fn classifies_unknown_and_constrained_adapters_gracefully() {
        let unknown_solid = snapshot_with(
            "Mystery Vendor GPU 9000",
            GpuDeviceType::Other,
            0x9999,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        );
        let rec = classify_hardware(&unknown_solid);
        assert_eq!(rec.tier, HardwareTier::Mid);
        assert_eq!(rec.graphics_preset(), GraphicsPreset::Custom);

        let constrained = snapshot_with(
            "Mystery Vendor GPU 9000",
            GpuDeviceType::DiscreteGpu,
            0x9999,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits {
                max_texture_dimension_2d: 2048,
                ..GpuDeviceLimits::default()
            },
        );
        let rec_low = classify_hardware(&constrained);
        assert_eq!(rec_low.tier, HardwareTier::Low);
        assert_eq!(rec_low.graphics_preset(), GraphicsPreset::Classic);

        // Unprobed fallback never panics.
        let unprobed = HardwareSnapshot::default();
        assert_eq!(classify_hardware(&unprobed).tier, HardwareTier::Mid);
    }

    #[test]
    fn classifies_software_and_virtualized_adapters_as_classic() {
        for (name, device_type) in [
            ("llvmpipe (LLVM 20.1.2, 256 bits)", GpuDeviceType::Cpu),
            ("lavapipe", GpuDeviceType::Other),
            ("SwiftShader Device (Subzero)", GpuDeviceType::Cpu),
            ("Microsoft Basic Render Driver", GpuDeviceType::Cpu),
            ("Microsoft WARP", GpuDeviceType::Other),
            ("softpipe", GpuDeviceType::Other),
            ("virgl (AMD Radeon)", GpuDeviceType::VirtualGpu),
            ("QEMU VirtIO GPU", GpuDeviceType::VirtualGpu),
        ] {
            let snap = snapshot_with(
                name,
                device_type,
                0,
                "Vulkan",
                standard_1080p(),
                desktop_host(),
                GpuDeviceLimits::default(),
            );
            let rec = classify_hardware(&snap);
            assert_eq!(rec.tier, HardwareTier::Software, "adapter: {name}");
            assert_eq!(rec.base_preset, VisualPreset::Classic);
            assert_eq!(rec.graphics_preset(), GraphicsPreset::Classic);
            assert_eq!(rec.shadow_quality, 0);
            assert!(!rec.ssao);
            assert_eq!(rec.anti_aliasing, RenderAntiAliasing::Off);
            assert_eq!(rec.water_quality, 0);
            assert_eq!(rec.particle_quality, 0);
            assert_eq!(rec.graduated, GraduatedEnhancements::classic());
        }
    }

    #[test]
    fn first_run_auto_config_gating_respects_returning_users_and_cli_preset() {
        // Fresh install -> apply and mark.
        assert_eq!(
            decide_first_run_auto_config(AutoConfigInputs {
                auto_config_version: 0,
                hardware_probed: true,
                had_existing_config: false,
                has_user_graphics_overrides: false,
                explicit_preset_cli: false,
            }),
            AutoConfigDecision::ApplyAndMark
        );

        // Returning user with existing etconfig.cfg -> mark only, never clobber.
        assert_eq!(
            decide_first_run_auto_config(AutoConfigInputs {
                auto_config_version: 0,
                hardware_probed: true,
                had_existing_config: true,
                has_user_graphics_overrides: false,
                explicit_preset_cli: false,
            }),
            AutoConfigDecision::MarkOnly
        );

        // Fresh install with autoexec / +set graphics override -> mark only.
        assert_eq!(
            decide_first_run_auto_config(AutoConfigInputs {
                auto_config_version: 0,
                hardware_probed: true,
                had_existing_config: false,
                has_user_graphics_overrides: true,
                explicit_preset_cli: false,
            }),
            AutoConfigDecision::MarkOnly
        );

        // Explicit --preset CLI flag -> skip without modifying cvars.
        assert_eq!(
            decide_first_run_auto_config(AutoConfigInputs {
                auto_config_version: 0,
                hardware_probed: true,
                had_existing_config: false,
                has_user_graphics_overrides: false,
                explicit_preset_cli: true,
            }),
            AutoConfigDecision::Skip
        );

        // Already configured on an earlier launch -> skip.
        assert_eq!(
            decide_first_run_auto_config(AutoConfigInputs {
                auto_config_version: CURRENT_AUTO_CONFIG_VERSION,
                hardware_probed: true,
                had_existing_config: false,
                has_user_graphics_overrides: false,
                explicit_preset_cli: false,
            }),
            AutoConfigDecision::Skip
        );

        // Headless without GPU probe -> skip.
        assert_eq!(
            decide_first_run_auto_config(AutoConfigInputs {
                auto_config_version: 0,
                hardware_probed: false,
                had_existing_config: false,
                has_user_graphics_overrides: false,
                explicit_preset_cli: false,
            }),
            AutoConfigDecision::Skip
        );
    }

    #[test]
    fn settings_draft_detected_preset_aligns_with_every_hardware_tier() {
        let cases = [
            (
                snapshot_with(
                    "NVIDIA GeForce RTX 4080",
                    GpuDeviceType::DiscreteGpu,
                    0x10DE,
                    "Vulkan",
                    standard_1080p(),
                    desktop_host(),
                    GpuDeviceLimits::default(),
                ),
                GraphicsPreset::EtGold,
            ),
            (
                snapshot_with(
                    "Intel(R) Iris(R) Xe Graphics",
                    GpuDeviceType::IntegratedGpu,
                    0x8086,
                    "Vulkan",
                    hidpi_4k(),
                    desktop_host(),
                    GpuDeviceLimits::default(),
                ),
                GraphicsPreset::Custom,
            ),
            (
                snapshot_with(
                    "Intel(R) UHD Graphics 620",
                    GpuDeviceType::IntegratedGpu,
                    0x8086,
                    "Vulkan",
                    standard_1080p(),
                    desktop_host(),
                    GpuDeviceLimits::default(),
                ),
                GraphicsPreset::Custom,
            ),
            (
                snapshot_with(
                    "llvmpipe",
                    GpuDeviceType::Cpu,
                    0,
                    "Vulkan",
                    standard_1080p(),
                    desktop_host(),
                    GpuDeviceLimits::default(),
                ),
                GraphicsPreset::Classic,
            ),
        ];

        for (snap, expected_preset) in cases {
            let mut cvars = CvarStore::default().0;
            crate::ui::video::register_video_cvars(&mut cvars);
            register_hardware_profile_cvars(&mut cvars);

            let rec = classify_hardware(&snap);
            let mut draft = SettingsDraft::default();
            let applied = draft.apply_hardware_recommendation(&rec, &mut cvars);
            assert_eq!(applied, expected_preset, "adapter: {}", snap.gpu.name);
            assert_eq!(draft.detected_preset(), expected_preset);
            assert_eq!(rec.graphics_preset(), expected_preset);
            assert_eq!(
                cvars.get_str("r_visualPreset"),
                Some(expected_preset.cvar_value())
            );
            assert!(
                (cvars.get_f32("r_scale").unwrap() - rec.render_scale).abs() < 1e-3,
                "r_scale synced for {}",
                snap.gpu.name
            );
        }
    }

    #[test]
    fn headless_plugin_degrades_gracefully_and_applies_once_on_fresh_install() {
        let mut app = App::new();
        app.add_plugins(HardwareProfilePlugin)
            .init_resource::<CvarStore>()
            .init_resource::<ConfigState>()
            .init_resource::<StartupCommands>()
            .init_resource::<RenderSettings>()
            .init_resource::<VfxQuality>();

        // Without RenderApp, startup and updates never panic and keep probed=false.
        app.update();
        assert!(
            !app.world()
                .resource::<HardwareProfileState>()
                .snapshot
                .gpu
                .probed
        );
        assert_eq!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_i32(AUTO_CONFIG_VERSION_CVAR),
            Some(0)
        );

        // Simulate a probed software adapter + finished fresh-install config load.
        let _ = app
            .world()
            .resource::<HardwareProbeSlot>()
            .0
            .set(GpuAdapterSnapshot {
                probed: true,
                name: "llvmpipe".to_owned(),
                device_type: GpuDeviceType::Cpu,
                vendor: 0,
                device: 0,
                backend: "Vulkan".to_owned(),
                driver: "llvmpipe".to_owned(),
                driver_info: String::new(),
                limits: GpuDeviceLimits::default(),
            });
        app.world_mut().resource_mut::<ConfigState>().phase = ConfigPhase::Loaded;

        app.update();
        {
            let state = app.world().resource::<HardwareProfileState>();
            assert!(state.snapshot.gpu.probed);
            assert!(state.auto_config_evaluated);
            assert!(state.applied_on_first_run);
            assert_eq!(state.recommendation.tier, HardwareTier::Software);
        }
        {
            let cvars = &app.world().resource::<CvarStore>().0;
            assert_eq!(cvars.get_str("r_visualPreset"), Some("classic"));
            assert_eq!(cvars.get_i32("r_shadowQuality"), Some(0));
            assert_eq!(
                cvars.get_i32(AUTO_CONFIG_VERSION_CVAR),
                Some(CURRENT_AUTO_CONFIG_VERSION)
            );
        }
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::Classic
        );
        assert_eq!(*app.world().resource::<VfxQuality>(), VfxQuality::Classic);

        // Manual user tweak after first-run auto-config is preserved on subsequent frames.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("r_shadowQuality", 2)
            .unwrap();
        app.update();
        assert_eq!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_i32("r_shadowQuality"),
            Some(2)
        );
    }

    #[test]
    fn parse_proc_meminfo_extracts_total_mib() {
        let sample = "MemTotal:       16384000 kB\nMemFree:         4000000 kB\n";
        assert_eq!(parse_proc_meminfo_mib(sample), Some(16_000));
        assert_eq!(parse_proc_meminfo_mib("MemFree: 100 kB\n"), None);
    }

    #[test]
    fn device_type_debug_label_parsing_round_trips() {
        assert_eq!(
            GpuDeviceType::from_debug_label("DiscreteGpu"),
            GpuDeviceType::DiscreteGpu
        );
        assert_eq!(
            GpuDeviceType::from_debug_label("IntegratedGpu"),
            GpuDeviceType::IntegratedGpu
        );
        assert_eq!(
            GpuDeviceType::from_debug_label("VirtualGpu"),
            GpuDeviceType::VirtualGpu
        );
        assert_eq!(GpuDeviceType::from_debug_label("Cpu"), GpuDeviceType::Cpu);
        assert_eq!(
            GpuDeviceType::from_debug_label("Other"),
            GpuDeviceType::Other
        );
    }

    #[test]
    fn explicit_preset_cli_policy_prevents_first_run_override() {
        let mut app = App::new();
        app.add_plugins(HardwareProfilePlugin)
            .insert_resource(HardwareAutoConfigPolicy {
                explicit_preset_override: true,
            })
            .init_resource::<CvarStore>()
            .init_resource::<ConfigState>()
            .init_resource::<StartupCommands>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<VfxQuality>();

        let _ = app
            .world()
            .resource::<HardwareProbeSlot>()
            .0
            .set(GpuAdapterSnapshot {
                probed: true,
                name: "llvmpipe".to_owned(),
                device_type: GpuDeviceType::Cpu,
                vendor: 0,
                device: 0,
                backend: "Vulkan".to_owned(),
                driver: "llvmpipe".to_owned(),
                driver_info: String::new(),
                limits: GpuDeviceLimits::default(),
            });
        app.world_mut().resource_mut::<ConfigState>().phase = ConfigPhase::Loaded;

        app.update();
        let state = app.world().resource::<HardwareProfileState>();
        assert!(state.auto_config_evaluated);
        assert!(!state.applied_on_first_run);
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::EtGold
        );
        assert_eq!(
            app.world()
                .resource::<CvarStore>()
                .0
                .get_i32(AUTO_CONFIG_VERSION_CVAR),
            Some(0)
        );

        let startup = StartupCommands {
            lines: vec!["set r_ssao 0".to_owned()],
        };
        assert!(has_user_graphics_overrides(
            &CvarStore::default().0,
            Some(&startup)
        ));
        assert!(!has_user_graphics_overrides(&CvarStore::default().0, None));
    }

    #[test]
    fn hardware_tiers_auto_tune_texture_streaming_and_vram_budget() {
        assert_eq!(HardwareTier::High.auto_texture_vram_budget_mb(), 1024);
        assert_eq!(HardwareTier::Mid.auto_texture_vram_budget_mb(), 512);
        assert_eq!(HardwareTier::Low.auto_texture_vram_budget_mb(), 256);
        assert_eq!(HardwareTier::Software.auto_texture_vram_budget_mb(), 256);

        let high = classify_hardware(&snapshot_with(
            "NVIDIA GeForce RTX 4070",
            GpuDeviceType::DiscreteGpu,
            0x10DE,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        ));
        assert!(high.texture_streaming);
        assert_eq!(high.texture_vram_budget_mb, 0);
        assert_eq!(high.graphics_preset(), GraphicsPreset::EtGold);

        let mid = classify_hardware(&snapshot_with(
            "Intel(R) Iris(R) Xe Graphics",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        ));
        assert!(mid.texture_streaming);
        assert_eq!(mid.texture_vram_budget_mb, 512);
        assert_eq!(mid.graphics_preset(), GraphicsPreset::Custom);

        let low = classify_hardware(&snapshot_with(
            "Intel(R) UHD Graphics 630",
            GpuDeviceType::IntegratedGpu,
            0x8086,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        ));
        assert!(low.texture_streaming);
        assert_eq!(low.texture_vram_budget_mb, 256);
        assert_eq!(low.graphics_preset(), GraphicsPreset::Custom);

        let sw = classify_hardware(&snapshot_with(
            "llvmpipe",
            GpuDeviceType::Cpu,
            0,
            "Vulkan",
            standard_1080p(),
            desktop_host(),
            GpuDeviceLimits::default(),
        ));
        assert!(!sw.texture_streaming);
        assert_eq!(sw.texture_vram_budget_mb, 0);
        assert_eq!(sw.graphics_preset(), GraphicsPreset::Classic);

        // Persisting Mid recommendation writes both streaming cvars with ARCHIVE.
        let mut cvars = CvarStore::default().0;
        apply_recommendation_to_cvars(&mid, &mut cvars);
        assert_eq!(cvars.get_bool("r_textureStreaming"), Some(true));
        assert_eq!(cvars.get_i32("r_textureVramBudgetMb"), Some(512));
        assert!(
            cvars
                .get("r_textureVramBudgetMb")
                .unwrap()
                .flags()
                .contains(CvarFlags::ARCHIVE)
        );
    }
}
