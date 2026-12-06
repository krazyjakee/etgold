//! Pure, deterministic hardware-tier classification and the per-tier graphics recommendation.

use crate::render::visual_lab::GraduatedEnhancements;
use crate::render::{EgwRenderBudget, GraphicsOverrides, RenderAntiAliasing, VisualPreset};
use crate::ui::GraphicsPreset;

use super::{DisplaySnapshot, GpuDeviceType, HardwareSnapshot};

/// Coarse hardware performance tier produced by [`classify_hardware`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HardwareTier {
    /// Modern discrete GPU or Apple Silicon (M1–M4+): full `ET Gold` quality.
    High,
    /// Modest discrete GPU, capable modern iGPU, or solid unknown adapter: balanced modern look.
    Mid,
    /// 2012 minimum-spec reference class (Kepler GeForce 600 / GTX 650, GCN 1.0 Radeon HD 7000 /
    /// HD 7750, Intel Haswell iGPU) and other entry-level/integrated GPUs or constrained hosts:
    /// lightweight settings sized for 1 GB VRAM and 2C/4T CPUs.
    Low,
    /// CPU software rasterizer or virtualized GPU: `Classic` SDR fast path.
    Software,
}

impl HardwareTier {
    /// Hard total VRAM ceiling (MiB) for the 2012 reference `Low` tier (GTX 650 1 GB /
    /// HD 7750 1 GB).
    pub const LOW_MAX_TOTAL_VRAM_MB: u32 = 1024;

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

    /// Automatic HD texture streaming VRAM budget in MiB for this hardware tier.
    ///
    /// On [`Self::Low`], this `256 MiB` slice combines with
    /// [`Self::terrain_streaming_vram_budget_mb`] (`192 MiB`) and
    /// [`Self::fixed_gpu_overhead_reserve_mb`] (`384 MiB`) to stay strictly within the 1 GB
    /// ([`Self::LOW_MAX_TOTAL_VRAM_MB`]) VRAM cap.
    #[must_use]
    pub const fn auto_texture_vram_budget_mb(self) -> u32 {
        match self {
            Self::High => 1024,
            Self::Mid => 512,
            Self::Low | Self::Software => 256,
        }
    }

    /// Dedicated GPU memory slice (MiB) for streamed ETGold World (`.egw`) CDLOD terrain tiles,
    /// splat masks, and HLOD/impostor buffers.
    #[must_use]
    pub const fn terrain_streaming_vram_budget_mb(self) -> u32 {
        match self {
            Self::High => 512,
            Self::Mid => 256,
            Self::Low => 192,
            Self::Software => 128,
        }
    }

    /// Reserved GPU memory headroom (MiB) for swapchain targets, depth/shadow maps, shaders, and
    /// static world/character meshes.
    #[must_use]
    pub const fn fixed_gpu_overhead_reserve_mb(self) -> u32 {
        match self {
            Self::High => 512,
            Self::Mid => 384,
            Self::Low => 384,
            Self::Software => 128,
        }
    }

    /// Total GPU VRAM budget cap (MiB) across textures, streamed terrain, and fixed render
    /// targets/meshes (`<= 1024 MiB` on [`Self::Low`]).
    #[must_use]
    pub const fn total_vram_budget_mb(self) -> u32 {
        match self {
            Self::High => 2048,
            Self::Mid => 1536,
            Self::Low => Self::LOW_MAX_TOTAL_VRAM_MB,
            Self::Software => 512,
        }
    }

    /// Per-tier ETGold World (`.egw`) CDLOD, HLOD cluster, and impostor render budget.
    #[must_use]
    pub const fn egw_render_budget(self) -> EgwRenderBudget {
        EgwRenderBudget::for_tier(self)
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
    /// Recommended `r_textureStreaming`.
    pub texture_streaming: bool,
    /// Recommended `r_textureVramBudgetMb` (`0` = Auto from tier, or explicit MiB).
    pub texture_vram_budget_mb: u32,
    /// Recommended graduated `ET Gold` enhancements.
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

    /// `r_scale` clamped to its valid range (`1.0` when not finite).
    pub(super) fn clamped_render_scale(&self) -> f32 {
        if self.render_scale.is_finite() {
            self.render_scale.clamp(0.2, 4.0)
        } else {
            1.0
        }
    }

    /// Recommended `r_ext_max_anisotropy` for this recommendation (`16` High, `8` Mid, `4` Low
    /// SDR Lean, `2` Classic-Low / Software).
    #[must_use]
    pub const fn recommended_max_anisotropy(&self) -> i32 {
        match self.tier {
            HardwareTier::High => 16,
            HardwareTier::Mid => 8,
            HardwareTier::Low => {
                if self.shadow_quality > 0 {
                    4
                } else {
                    2
                }
            }
            HardwareTier::Software => 2,
        }
    }

    /// Recommended `r_picmip` (`0` full-res on High/Mid/Low-lightweight, `1` half-res on
    /// constrained Classic-Low / Software GPUs to stay well inside 1 GB VRAM).
    #[must_use]
    pub const fn recommended_picmip(&self) -> i32 {
        match self.tier {
            HardwareTier::High | HardwareTier::Mid => 0,
            HardwareTier::Low => {
                if self.shadow_quality > 0 {
                    0
                } else {
                    1
                }
            }
            HardwareTier::Software => 1,
        }
    }

    /// Builds a deterministic [`HardwareRecommendation`] for a CLI `--hardware-tier` override
    /// (`high`, `mid`, `low`, `low-classic`, `software`).
    #[must_use]
    pub fn for_cli_override(mode: &str, display: &DisplaySnapshot) -> Option<Self> {
        let hidpi = display.is_hidpi_or_4k();
        let low_scale = low_tier_render_scale(display);
        match mode.trim().to_ascii_lowercase().as_str() {
            "high" => Some(Self::high("CLI --hardware-tier=high override.")),
            "mid" => Some(Self::mid(hidpi, "CLI --hardware-tier=mid override.")),
            "low" => Some(Self::low_lightweight(
                low_scale,
                "CLI --hardware-tier=low override.",
            )),
            "low-classic" | "low_classic" | "potato" => Some(Self::low_classic(
                low_scale,
                "CLI --hardware-tier=low-classic override.",
            )),
            "software" => Some(Self::software("CLI --hardware-tier=software override.")),
            _ => None,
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

    fn low_lightweight(render_scale: f32, reason: impl Into<String>) -> Self {
        let summary = if render_scale < 0.995 {
            format!(
                "Lightweight SDR (Low shadows, no HDR/bloom/SSAO, Classic water, {}% scale)",
                scale_percent(render_scale)
            )
        } else {
            "Lightweight SDR (Low shadows, no HDR/bloom/SSAO, Classic water)".to_owned()
        };
        Self {
            tier: HardwareTier::Low,
            // SDR Lean fast path: skips Rgba16Float HDR, tonemapping, procedural normals, and
            // unlocks the merged SDR UI composite while keeping optional 2×1024 shadows.
            base_preset: VisualPreset::Classic,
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

    fn low_classic(render_scale: f32, reason: impl Into<String>) -> Self {
        let summary = if render_scale < 0.995 {
            format!(
                "Classic SDR fast path ({}% scale)",
                scale_percent(render_scale)
            )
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

/// 3D pixel budget for [`HardwareTier::Low`] GPUs (~1280×860): keeps weak iGPUs and 1 GB cards
/// within fill-rate budget on 1080p, HiDPI, and 4K displays while leaving 720p at native `1.0`.
const LOW_TIER_PIXEL_BUDGET: f64 = 1_100_000.0;

/// Recommended `r_scale` for a [`HardwareTier::Low`] GPU: `1.0` when the physical viewport is
/// already within [`LOW_TIER_PIXEL_BUDGET`] (e.g. 1280×720), otherwise the largest 5% step in
/// `0.5..=0.75` whose scaled 3D target fits [`LOW_TIER_PIXEL_BUDGET`] (`0.70` on 1080p, `0.50`
/// on Retina/4K). Menus and HUD always stay at native resolution (`render::render_scale`).
fn low_tier_render_scale(display: &DisplaySnapshot) -> f32 {
    let pixels = f64::from(display.physical_width) * f64::from(display.physical_height);
    if pixels < 1.0 {
        return if display.is_hidpi_or_4k() { 0.75 } else { 1.0 };
    }
    if !display.is_hidpi_or_4k() && pixels <= LOW_TIER_PIXEL_BUDGET {
        return 1.0;
    }
    let ideal = (LOW_TIER_PIXEL_BUDGET / pixels).sqrt();
    let stepped = (ideal * 20.0 + 1e-6).floor() / 20.0;
    (stepped as f32).clamp(0.5, 0.75)
}

/// `render_scale` as a whole percentage for recommendation summaries.
fn scale_percent(render_scale: f32) -> u32 {
    (render_scale.clamp(0.2, 4.0) * 100.0).round() as u32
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
fn is_software_or_virtual_adapter_name(name: &str) -> bool {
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

/// Returns `true` for 2012 reference-class and other older/entry-level discrete GPUs better
/// served by `HardwareTier::Low` settings (Kepler GeForce 600/700, GCN 1.0 Radeon HD 7000/8000
/// and R7/R9 200 rebrands, Polaris entry-level RX 460/550/560, mobile GT/MX).
fn is_low_discrete_gpu(lower: &str) -> bool {
    if lower.contains("geforce gt ")
        || ((lower.contains("nvidia") || lower.contains("geforce")) && contains_word(lower, "gt"))
    {
        return true;
    }
    if extract_model_number_after(lower, "geforce ").is_some_and(|n| (600..800).contains(&n)) {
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
    // Entry-level Polaris (RX 460 / 540 / 550 / 560) are Low; Polaris 10 RX 470 / 480 / 570 / 580
    // stay Mid.
    if let Some(rx) = extract_model_number_after(lower, "rx ")
        && matches!(rx, 400..=469 | 500..=569)
    {
        return true;
    }
    const LOW_DISCRETE_TOKENS: &[&str] = &[
        "radeon r5",
        "radeon r7",
        "radeon r9 2",
        "radeon hd",
        "radeon(tm) hd",
        "cape verde",
        "pitcairn",
        "tahiti",
        "oland",
        "hainan",
        "quadro k",
        "nvs ",
    ];
    LOW_DISCRETE_TOKENS.iter().any(|t| lower.contains(t))
}

/// Returns `true` for Intel Haswell (2013) integrated GPUs that form the iGPU floor of the 2012
/// reference `HardwareTier::Low` class (HD Graphics 4200/4400/4600/5000, Iris 5100/5200).
fn is_2012_haswell_igpu(lower: &str) -> bool {
    if lower.contains("haswell") || contains_word(lower, "hsw") {
        return true;
    }
    if let Some(hd) = extract_model_number_after(lower, "hd graphics ")
        && (4200..=5000).contains(&hd)
    {
        return true;
    }
    lower.contains("iris") && (contains_word(lower, "5100") || contains_word(lower, "5200"))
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

/// Returns `true` for very old integrated GPUs (Sandy/Ivy Bridge, Haswell, Broadwell, Skylake
/// HD 5xx, GMA, Radeon HD/R2-R5) that should default straight to Classic SDR.
fn is_legacy_integrated_gpu(lower: &str) -> bool {
    if lower.contains("gma")
        || lower.contains("radeon hd")
        || lower.contains("radeon r2")
        || lower.contains("radeon r3")
        || lower.contains("radeon r4")
        || lower.contains("radeon r5")
        || is_2012_haswell_igpu(lower)
    {
        return true;
    }
    if let Some(hd) = extract_model_number_after(lower, "hd graphics ")
        && (hd < 600 || (2000..=5999).contains(&hd))
    {
        return true;
    }
    false
}

/// Returns `true` for Intel's 4.5-7 W Core M / Y-series integrated GPUs (HD Graphics 5300 / 515 /
/// 615, UHD Graphics 615 / 617: 12" MacBook, 2018-2019 MacBook Air, fanless ultrabooks). They
/// carry current-looking model numbers but throttle to a fraction of a 15 W GT2 part under
/// sustained load, so they default straight to Classic SDR.
fn is_ultra_low_power_intel_igpu(lower: &str) -> bool {
    matches!(
        extract_model_number_after(lower, "hd graphics "),
        Some(5300 | 515 | 615 | 617)
    )
}

/// Pure, deterministic hardware-tier classifier mapping a probed [`HardwareSnapshot`] to a
/// [`HardwareRecommendation`].
#[must_use]
pub fn classify_hardware(snapshot: &HardwareSnapshot) -> HardwareRecommendation {
    let gpu = &snapshot.gpu;
    let name_lower = gpu.name.trim().to_ascii_lowercase();
    let hidpi = snapshot.display.is_hidpi_or_4k();
    let low_scale = low_tier_render_scale(&snapshot.display);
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
            low_scale,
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
                        low_scale,
                        "Legacy entry-level discrete GPU with limited host capacity; \
                         using Classic SDR.",
                    )
                } else {
                    HardwareRecommendation::low_lightweight(
                        low_scale,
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
            } else if is_legacy_integrated_gpu(&name_lower)
                || is_ultra_low_power_intel_igpu(&name_lower)
                || low_ram
                || low_cpu
            {
                HardwareRecommendation::low_classic(
                    low_scale,
                    "Older or resource-constrained integrated GPU detected; \
                     using Classic SDR fast path.",
                )
            } else {
                HardwareRecommendation::low_lightweight(
                    low_scale,
                    if hidpi {
                        "Integrated GPU on a HiDPI/4K display; lightweight settings with \
                         reduced 3D render scale recommended."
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
            } else if is_low_discrete_gpu(&name_lower)
                || is_2012_haswell_igpu(&name_lower)
                || is_legacy_integrated_gpu(&name_lower)
            {
                if low_ram || low_cpu {
                    HardwareRecommendation::low_classic(
                        low_scale,
                        "2012 reference-class GPU with limited host capacity; using Classic SDR.",
                    )
                } else {
                    HardwareRecommendation::low_lightweight(
                        low_scale,
                        "2012 reference-class or entry-level GPU detected; \
                         using lightweight settings.",
                    )
                }
            } else if gpu.limits.is_solid() && !low_cpu && !modest_ram {
                HardwareRecommendation::mid(
                    hidpi,
                    "Unrecognized GPU adapter with solid limits; \
                     balanced modern settings recommended.",
                )
            } else {
                HardwareRecommendation::low_lightweight(
                    low_scale,
                    "Unrecognized GPU adapter with modest host capacity; \
                     using lightweight settings.",
                )
            }
        }
        GpuDeviceType::Cpu | GpuDeviceType::VirtualGpu => unreachable!("handled in step 1"),
    }
}

#[cfg(test)]
mod vram_budget_tests {
    use super::*;

    #[test]
    fn low_tier_total_vram_and_terrain_budgets_stay_within_1gb_cap() {
        let low = HardwareTier::Low;
        assert!(low.total_vram_budget_mb() <= HardwareTier::LOW_MAX_TOTAL_VRAM_MB);
        let low_sum = low.auto_texture_vram_budget_mb()
            + low.terrain_streaming_vram_budget_mb()
            + low.fixed_gpu_overhead_reserve_mb();
        assert!(
            low_sum <= HardwareTier::LOW_MAX_TOTAL_VRAM_MB,
            "Low tier VRAM sum {low_sum} MiB exceeds 1 GB cap"
        );

        for tier in [
            HardwareTier::High,
            HardwareTier::Mid,
            HardwareTier::Low,
            HardwareTier::Software,
        ] {
            let sum = tier.auto_texture_vram_budget_mb()
                + tier.terrain_streaming_vram_budget_mb()
                + tier.fixed_gpu_overhead_reserve_mb();
            assert!(
                sum <= tier.total_vram_budget_mb(),
                "{tier:?}: {sum} MiB > {} MiB",
                tier.total_vram_budget_mb()
            );
            let egw = tier.egw_render_budget();
            assert!(
                egw.estimated_terrain_vram_mb() <= tier.terrain_streaming_vram_budget_mb(),
                "{tier:?}: terrain estimate {} MiB > {} MiB",
                egw.estimated_terrain_vram_mb(),
                tier.terrain_streaming_vram_budget_mb()
            );
        }

        // Low tier uses aggressive CDLOD/HLOD/impostor budgets while preserving occluder fairness.
        let low_egw = HardwareTier::Low.egw_render_budget();
        let high_egw = HardwareTier::High.egw_render_budget();
        assert!(low_egw.max_resident_tiles < high_egw.max_resident_tiles);
        assert!(low_egw.min_cdlod_level > high_egw.min_cdlod_level);
        assert!(low_egw.hlod_switch_distance < high_egw.hlod_switch_distance);
        assert!(low_egw.impostor_switch_distance < high_egw.impostor_switch_distance);
        assert!(low_egw.cosmetic_cull_distance < high_egw.cosmetic_cull_distance);
        assert_eq!(
            low_egw.min_occluder_distance,
            high_egw.min_occluder_distance
        );
    }
}
