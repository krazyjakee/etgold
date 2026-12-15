//! Startup 2012 minimum-spec GPU gate and unsupported-GPU dialog.
//!
//! - Restricts wgpu backend selection strictly to primary backends (Vulkan, DirectX 12, Metal) so
//!   OpenGL/GLES is never selected on pre-2012 hardware.
//! - Probes the selected primary-backend adapter before Bevy / `bevy_hanabi` starts, verifying
//!   compute shader and storage buffer support.
//! - Logs full adapter details via `tracing` and, when the system is below the 2012 baseline,
//!   shows a native OS error dialog and allows `main` to exit cleanly instead of panicking.

use std::any::Any;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Mutex;

use bevy::render::render_resource::DownlevelFlags;
use bevy::render::renderer::initialize_renderer;
use bevy::render::settings::{Backends, PowerPreference, RenderResources, WgpuSettings};
use bevy::tasks::block_on;
use tracing::{error, info, warn};

use super::GpuDeviceType;

/// Environment opt-in allowing CPU software rasterizers (e.g. `llvmpipe`/`lavapipe`/WARP) to
/// pass the startup GPU minimum-spec check (used for headless CI/automation only).
pub const ALLOW_SOFTWARE_GPU_ENV: &str = "ETGOLD_ALLOW_SOFTWARE_GPU";

/// Environment opt-in bypassing the startup critical-VRAM gate (`< 512 MiB` free on discrete GPUs).
pub const ALLOW_LOW_VRAM_ENV: &str = "ETGOLD_ALLOW_LOW_VRAM";

/// Below this many MiB of free VRAM on a discrete GPU, startup fails early with a clean dialog
/// instead of letting Vulkan/DX12 hit `OutOfMemory` mid-frame.
pub const CRITICAL_FREE_VRAM_MB: u64 = 512;

/// Below this many MiB of free VRAM on a `>= 4 GiB` discrete GPU (i.e. other apps occupy most of
/// VRAM), emit a preemptive startup warning because large `.egw` maps or high presets may OOM.
pub const LOW_FREE_VRAM_WARN_MB: u64 = 2560;

/// Preemptive low-VRAM warning threshold (MiB) on discrete GPUs with `< 4 GiB` total VRAM.
pub const SMALL_GPU_LOW_FREE_VRAM_WARN_MB: u64 = 768;

/// Native dialog title shown when free VRAM is too low to start safely.
pub const INSUFFICIENT_VRAM_DIALOG_TITLE: &str = "ETGold — Insufficient Graphics Memory";

pub(super) const PCI_VENDOR_NVIDIA: u32 = 0x10de;
#[cfg(target_os = "linux")]
const PCI_VENDOR_AMD: u32 = 0x1002;

static STARTUP_VRAM_WARNING: Mutex<Option<String>> = Mutex::new(None);

/// Native dialog title shown when no compatible GPU is detected at startup.
pub const UNSUPPORTED_GPU_DIALOG_TITLE: &str = "ETGold — Unsupported Graphics Card";

/// Exact dialog text displayed when no compatible primary-backend GPU with compute shaders is
/// detected.
pub const UNSUPPORTED_GPU_DIALOG_TEXT: &str = concat!(
    "ETGold needs a graphics card with Vulkan, DirectX 12 or Metal support ",
    "(roughly 2012 or newer). Your system was not detected as compatible."
);

/// Primary desktop wgpu backends supported by the 2012 minimum-spec baseline (Vulkan, DirectX 12,
/// Metal). Excludes `Backends::GL` and `Backends::NOOP`.
pub const PRIMARY_GPU_BACKENDS: Backends = Backends::VULKAN
    .union(Backends::DX12)
    .union(Backends::METAL);

/// Resolves the effective primary wgpu backend mask, honoring `WGPU_BACKEND` only for primary
/// desktop backends (Vulkan, DirectX 12, Metal) and never allowing OpenGL (`Backends::GL`).
#[must_use]
pub fn resolve_primary_backends(env_override: Option<Backends>) -> Backends {
    env_override
        .map(|backends| backends.intersection(PRIMARY_GPU_BACKENDS))
        .filter(|backends| !backends.is_empty())
        .unwrap_or(PRIMARY_GPU_BACKENDS)
}

/// Builds [`WgpuSettings`] configured strictly for primary desktop backends (Vulkan, DirectX 12,
/// Metal) and high-performance adapter preference so hybrid laptops pick discrete GPUs and the
/// OpenGL backend is never chosen on older hardware.
#[must_use]
pub fn primary_wgpu_settings() -> WgpuSettings {
    WgpuSettings {
        backends: Some(resolve_primary_backends(Backends::from_env())),
        power_preference: PowerPreference::HighPerformance,
        ..WgpuSettings::default()
    }
}

/// Returns `true` when [`ALLOW_SOFTWARE_GPU_ENV`] explicitly allows CPU software rasterizers.
#[must_use]
pub fn allow_software_gpu_from_env() -> bool {
    env_flag_enabled(ALLOW_SOFTWARE_GPU_ENV)
}

/// Returns `true` when [`ALLOW_LOW_VRAM_ENV`] explicitly bypasses the startup low-VRAM gate.
#[must_use]
pub fn allow_low_vram_from_env() -> bool {
    env_flag_enabled(ALLOW_LOW_VRAM_ENV)
}

fn env_flag_enabled(name: &str) -> bool {
    std::env::var(name).is_ok_and(|raw| {
        let v = raw.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("yes")
    })
}

/// Live discrete GPU VRAM capacity and currently available headroom (in MiB).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VramBudgetSnapshot {
    /// Total dedicated VRAM reported by the driver (MiB).
    pub total_mb: u64,
    /// Currently free VRAM reported by the driver (MiB).
    pub free_mb: u64,
}

/// Classification of currently free GPU VRAM relative to safe operating headroom.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VramHeadroomDecision {
    /// Sufficient free VRAM to launch and play normally.
    Ok,
    /// Free VRAM is tight (likely occupied by other GPU apps); warn preemptively.
    Low,
    /// Free VRAM is critically low (`< CRITICAL_FREE_VRAM_MB`); show an error and exit early.
    Critical,
}

/// Classifies discrete-GPU free VRAM headroom against startup thresholds.
#[must_use]
pub const fn evaluate_vram_headroom(vram: VramBudgetSnapshot) -> VramHeadroomDecision {
    if vram.free_mb < CRITICAL_FREE_VRAM_MB {
        VramHeadroomDecision::Critical
    } else if (vram.total_mb >= 4096 && vram.free_mb < LOW_FREE_VRAM_WARN_MB)
        || (vram.total_mb < 4096 && vram.free_mb < SMALL_GPU_LOW_FREE_VRAM_WARN_MB)
    {
        VramHeadroomDecision::Low
    } else {
        VramHeadroomDecision::Ok
    }
}

/// Formats the preemptive low-VRAM warning logged at startup and echoed to the console.
#[must_use]
pub fn format_low_vram_warning(adapter_name: &str, vram: VramBudgetSnapshot) -> String {
    format!(
        "Low free GPU VRAM detected: {} MiB free of {} MiB total on {adapter_name}. \
         Other GPU applications are using most of VRAM; large maps or high graphics settings \
         may run out of video memory.",
        vram.free_mb, vram.total_mb
    )
}

/// Formats the native error dialog body shown when free VRAM is critically low at startup.
#[must_use]
pub fn format_insufficient_vram_message(adapter_name: &str, vram: VramBudgetSnapshot) -> String {
    format!(
        "Only {} MiB of {} MiB graphics memory (VRAM) is currently free on {adapter_name}.\n\n\
         Close other GPU-heavy applications (such as local AI models, browsers, or video tools) \
         and try starting ETGold again.",
        vram.free_mb, vram.total_mb
    )
}

/// Takes any preemptive startup low-VRAM warning recorded before Bevy's `LogPlugin` initialized.
#[must_use]
pub fn take_startup_vram_warning() -> Option<String> {
    STARTUP_VRAM_WARNING
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
}

fn set_startup_vram_warning(message: String) {
    if let Ok(mut slot) = STARTUP_VRAM_WARNING.lock() {
        *slot = Some(message);
    }
}

/// Parses `nvidia-smi --query-gpu=name,memory.total,memory.free --format=csv,noheader,nounits`
/// output, selecting the row matching `adapter_name` (or the sole row on single-GPU systems).
#[must_use]
pub fn parse_nvidia_smi_vram_csv(csv: &str, adapter_name: &str) -> Option<VramBudgetSnapshot> {
    let mut rows: Vec<(&str, VramBudgetSnapshot)> = Vec::new();
    for line in csv.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Split from the right so GPU names containing commas stay intact.
        let mut parts = trimmed.rsplitn(3, ',');
        let free_mb = parts.next()?.trim().parse::<u64>().ok()?;
        let total_mb = parts.next()?.trim().parse::<u64>().ok()?;
        let name = parts.next()?.trim();
        if total_mb > 0 {
            rows.push((name, VramBudgetSnapshot { total_mb, free_mb }));
        }
    }
    if rows.is_empty() {
        return None;
    }
    let needle = adapter_name.trim().to_ascii_lowercase();
    if !needle.is_empty()
        && let Some((_, snapshot)) = rows.iter().find(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            lower == needle || lower.contains(&needle) || needle.contains(&lower)
        })
    {
        return Some(*snapshot);
    }
    (rows.len() == 1).then_some(rows[0].1)
}

fn probe_nvidia_smi_vram(adapter_name: &str) -> Option<VramBudgetSnapshot> {
    let mut cmd = std::process::Command::new("nvidia-smi");
    cmd.args([
        "--query-gpu=name,memory.total,memory.free",
        "--format=csv,noheader,nounits",
    ]);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_nvidia_smi_vram_csv(&stdout, adapter_name)
}

#[cfg(target_os = "linux")]
fn parse_hex_u32(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).ok()
}

#[cfg(target_os = "linux")]
fn probe_amd_sysfs_vram(pci_device: Option<u32>) -> Option<VramBudgetSnapshot> {
    const MIB: u64 = 1024 * 1024;
    let entries = std::fs::read_dir("/sys/class/drm").ok()?;
    let mut fallback: Option<VramBudgetSnapshot> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("card") || name_str.contains('-') {
            continue;
        }
        let dev_dir = entry.path().join("device");
        let vendor = std::fs::read_to_string(dev_dir.join("vendor"))
            .ok()
            .and_then(|s| parse_hex_u32(&s));
        if vendor != Some(PCI_VENDOR_AMD) {
            continue;
        }
        let Ok(total_raw) = std::fs::read_to_string(dev_dir.join("mem_info_vram_total")) else {
            continue;
        };
        let Ok(used_raw) = std::fs::read_to_string(dev_dir.join("mem_info_vram_used")) else {
            continue;
        };
        let (Ok(total_bytes), Ok(used_bytes)) = (
            total_raw.trim().parse::<u64>(),
            used_raw.trim().parse::<u64>(),
        ) else {
            continue;
        };
        if total_bytes == 0 {
            continue;
        }
        let snapshot = VramBudgetSnapshot {
            total_mb: total_bytes / MIB,
            free_mb: total_bytes.saturating_sub(used_bytes) / MIB,
        };
        if let Some(wanted) = pci_device {
            let dev_id = std::fs::read_to_string(dev_dir.join("device"))
                .ok()
                .and_then(|s| parse_hex_u32(&s));
            if dev_id == Some(wanted) {
                return Some(snapshot);
            }
        }
        fallback.get_or_insert(snapshot);
    }
    fallback
}

/// Best-effort live query of total and free dedicated VRAM for discrete GPUs.
///
/// Uses `nvidia-smi` for NVIDIA GPUs and `/sys/class/drm/card*/device/mem_info_vram_*` for AMD
/// GPUs on Linux. Returns `None` gracefully when unsupported or unavailable.
#[must_use]
pub fn probe_discrete_gpu_vram(
    vendor: u32,
    pci_device: Option<u32>,
    adapter_name: &str,
) -> Option<VramBudgetSnapshot> {
    if vendor == PCI_VENDOR_NVIDIA {
        return probe_nvidia_smi_vram(adapter_name);
    }
    #[cfg(target_os = "linux")]
    if vendor == PCI_VENDOR_AMD {
        return probe_amd_sysfs_vram(pci_device);
    }
    let _ = pci_device;
    None
}

/// Returns `true` when `backend` names one of the supported primary desktop wgpu backends
/// (`Vulkan`, `Dx12`, or `Metal`).
#[must_use]
pub fn is_primary_backend_label(backend: &str) -> bool {
    matches!(
        backend.trim().to_ascii_lowercase().as_str(),
        "vulkan" | "dx12" | "metal"
    )
}

/// Pure metadata snapshot for a candidate GPU adapter evaluated against the 2012 minimum-spec
/// gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuAdapterCandidate {
    /// Adapter name (e.g. `"NVIDIA GeForce GTX 650"`, `"AMD Radeon HD 7750"`, `"llvmpipe"`).
    pub name: String,
    /// Backend label (`"Vulkan"`, `"Dx12"`, `"Metal"`, `"Gl"`, ...).
    pub backend: String,
    /// Device type classification (`DiscreteGpu`, `IntegratedGpu`, `Cpu`, ...).
    pub device_type: GpuDeviceType,
    /// PCI / backend vendor ID.
    pub vendor: u32,
    /// PCI / backend device ID.
    pub device: u32,
    /// Driver name reported by wgpu.
    pub driver: String,
    /// Driver version / details reported by wgpu.
    pub driver_info: String,
    /// Whether `DownlevelFlags::COMPUTE_SHADERS` is supported by the adapter.
    pub supports_compute_shaders: bool,
    /// `Limits::max_compute_workgroups_per_dimension`.
    pub max_compute_workgroups_per_dimension: u32,
    /// `Limits::max_compute_invocations_per_workgroup`.
    pub max_compute_invocations_per_workgroup: u32,
    /// `Limits::max_storage_buffers_per_shader_stage`.
    pub max_storage_buffers_per_shader_stage: u32,
}

impl GpuAdapterCandidate {
    /// Returns `true` when the adapter runs on Vulkan, DirectX 12, or Metal.
    #[must_use]
    pub fn is_primary_backend(&self) -> bool {
        is_primary_backend_label(&self.backend)
    }

    /// Returns `true` when the adapter supports compute shaders and storage buffers needed by
    /// `bevy_hanabi` and the modern renderer.
    #[must_use]
    pub const fn has_compute_support(&self) -> bool {
        self.supports_compute_shaders
            && self.max_compute_workgroups_per_dimension > 0
            && self.max_compute_invocations_per_workgroup > 0
            && self.max_storage_buffers_per_shader_stage > 0
    }
    /// Returns `true` when the adapter is a CPU software rasterizer (e.g. Windows DX12 WARP or
    /// Mesa `llvmpipe`/`lavapipe`).
    #[must_use]
    pub fn is_software_rasterizer(&self) -> bool {
        if self.device_type == GpuDeviceType::Cpu {
            return true;
        }
        let lower = self.name.to_ascii_lowercase();
        lower.contains("llvmpipe")
            || lower.contains("lavapipe")
            || lower.contains("swiftshader")
            || lower.contains("microsoft basic render")
            || lower.contains("softpipe")
    }
}

/// Reason why the host system failed the 2012 minimum-spec GPU gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuIncompatibilityReason {
    /// No adapter with a primary backend (Vulkan, DirectX 12, Metal) was found.
    NoPrimaryBackendAdapter {
        /// Diagnostic detail from adapter enumeration or renderer initialization.
        detail: String,
    },
    /// Only a CPU software rasterizer (e.g. Windows DX12 WARP or `llvmpipe`) was found.
    SoftwareRasterizerOnly {
        /// Software adapter rejected by the minimum-spec hardware gate.
        adapter: Box<GpuAdapterCandidate>,
    },
    /// A primary-backend adapter was found, but it lacks compute shader / storage buffer support.
    NoComputeShaderSupport {
        /// Primary-backend adapter that failed compute capability checks.
        adapter: Box<GpuAdapterCandidate>,
    },
}

/// Outcome of evaluating probed adapters against the 2012 minimum-spec baseline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuCompatibilityDecision {
    /// At least one primary-backend adapter with compute shaders is available.
    Compatible(Box<GpuAdapterCandidate>),
    /// No compatible adapter was found; show [`UNSUPPORTED_GPU_DIALOG_TEXT`] and exit cleanly.
    Unsupported(GpuIncompatibilityReason),
}

/// Pure minimum-spec gate over probed adapters: requires a primary backend (Vulkan, DX12, Metal),
/// hardware acceleration (unless `allow_software` is set), and compute shader + storage buffer
/// support.
#[must_use]
pub fn evaluate_gpu_compatibility_with_policy(
    candidates: &[GpuAdapterCandidate],
    init_error: Option<&str>,
    allow_software: bool,
) -> GpuCompatibilityDecision {
    if let Some(compatible) = candidates.iter().find(|candidate| {
        candidate.is_primary_backend()
            && candidate.has_compute_support()
            && (allow_software || !candidate.is_software_rasterizer())
    }) {
        return GpuCompatibilityDecision::Compatible(Box::new(compatible.clone()));
    }

    if !allow_software
        && let Some(software) = candidates
            .iter()
            .find(|c| c.is_primary_backend() && c.is_software_rasterizer())
    {
        return GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::SoftwareRasterizerOnly {
                adapter: Box::new(software.clone()),
            },
        );
    }

    if let Some(no_compute) = candidates.iter().find(|c| c.is_primary_backend()) {
        return GpuCompatibilityDecision::Unsupported(
            GpuIncompatibilityReason::NoComputeShaderSupport {
                adapter: Box::new(no_compute.clone()),
            },
        );
    }

    let detail = init_error
        .map(str::trim)
        .filter(|msg| !msg.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if candidates.is_empty() {
                "No Vulkan, DirectX 12, or Metal adapter detected.".to_owned()
            } else {
                let seen: Vec<String> = candidates
                    .iter()
                    .map(|c| format!("{} ({})", c.name, c.backend))
                    .collect();
                format!(
                    "Only non-primary backend adapters were detected: {}",
                    seen.join(", ")
                )
            }
        });

    GpuCompatibilityDecision::Unsupported(GpuIncompatibilityReason::NoPrimaryBackendAdapter {
        detail,
    })
}

/// Pure minimum-spec gate over probed adapters (hardware GPUs only; rejects CPU software
/// rasterizers such as Windows DX12 WARP or `llvmpipe`).
#[must_use]
pub fn evaluate_gpu_compatibility(
    candidates: &[GpuAdapterCandidate],
    init_error: Option<&str>,
) -> GpuCompatibilityDecision {
    evaluate_gpu_compatibility_with_policy(candidates, init_error, false)
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    if let Some(msg) = payload.downcast_ref::<&str>() {
        (*msg).to_owned()
    } else if let Some(msg) = payload.downcast_ref::<String>() {
        msg.clone()
    } else {
        "GPU adapter initialization failed.".to_owned()
    }
}

/// Probes primary wgpu backends (Vulkan, DirectX 12, Metal) before Bevy starts, evaluates
/// compute shader and hardware acceleration support, and returns the initialized
/// [`RenderResources`] alongside the decision so `main` can hand them directly to Bevy's
/// `RenderCreation::Manual` without initializing the graphics driver twice.
#[must_use]
pub fn probe_startup_gpu_compatibility_with_resources()
-> (GpuCompatibilityDecision, Option<RenderResources>) {
    let settings = primary_wgpu_settings();
    let backends = settings.backends.unwrap_or(PRIMARY_GPU_BACKENDS);

    // Temporarily suppress the default panic hook while probing because Bevy's
    // `initialize_renderer` panics when no matching adapter exists. This runs once on the
    // single-threaded startup path before `crash::install_panic_hook()` and `App::new()`.
    let prev_hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let probe_result = panic::catch_unwind(AssertUnwindSafe(|| {
        block_on(initialize_renderer(backends, None, &settings))
    }));
    panic::set_hook(prev_hook);

    match probe_result {
        Ok(resources) => {
            let RenderResources(ref device, _, ref adapter_info, ref adapter, ..) = resources;
            let limits = device.limits();
            let downlevel = adapter.get_downlevel_capabilities();
            let device_type =
                GpuDeviceType::from_debug_label(&format!("{:?}", adapter_info.device_type));
            let supports_compute_shaders =
                downlevel.flags.contains(DownlevelFlags::COMPUTE_SHADERS);
            let candidate = GpuAdapterCandidate {
                name: adapter_info.name.trim().to_owned(),
                backend: format!("{:?}", adapter_info.backend),
                device_type,
                vendor: adapter_info.vendor,
                device: adapter_info.device,
                driver: adapter_info.driver.trim().to_owned(),
                driver_info: adapter_info.driver_info.trim().to_owned(),
                supports_compute_shaders,
                max_compute_workgroups_per_dimension: limits.max_compute_workgroups_per_dimension,
                max_compute_invocations_per_workgroup: limits.max_compute_invocations_per_workgroup,
                max_storage_buffers_per_shader_stage: limits.max_storage_buffers_per_shader_stage,
            };
            let decision = evaluate_gpu_compatibility_with_policy(
                &[candidate],
                None,
                allow_software_gpu_from_env(),
            );
            let keep = matches!(decision, GpuCompatibilityDecision::Compatible(_));
            (decision, keep.then_some(resources))
        }
        Err(payload) => {
            let detail = panic_payload_message(payload.as_ref());
            (
                evaluate_gpu_compatibility_with_policy(
                    &[],
                    Some(&detail),
                    allow_software_gpu_from_env(),
                ),
                None,
            )
        }
    }
}

fn with_startup_tracing<T>(f: impl FnOnce() -> T) -> T {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn,etgold_client=info"));
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .finish();
    tracing::subscriber::with_default(subscriber, f)
}

/// Runs the startup 2012 minimum-spec GPU check before Bevy initializes and returns the
/// already-created [`RenderResources`] so Bevy does not initialize wgpu a second time.
#[must_use]
pub fn enforce_and_take_startup_render_resources() -> Option<RenderResources> {
    with_startup_tracing(|| {
        let (decision, resources) = probe_startup_gpu_compatibility_with_resources();
        match decision {
            GpuCompatibilityDecision::Compatible(adapter) => {
                let vram = (adapter.device_type == GpuDeviceType::DiscreteGpu
                    && !adapter.is_software_rasterizer())
                .then(|| {
                    probe_discrete_gpu_vram(adapter.vendor, Some(adapter.device), &adapter.name)
                })
                .flatten();
                info!(
                    adapter = %adapter.name,
                    backend = %adapter.backend,
                    device_type = adapter.device_type.label(),
                    vendor = format_args!("0x{:04x}", adapter.vendor),
                    device = format_args!("0x{:04x}", adapter.device),
                    driver = %adapter.driver,
                    driver_info = %adapter.driver_info,
                    free_vram_mb = vram.map(|v| v.free_mb),
                    total_vram_mb = vram.map(|v| v.total_mb),
                    max_compute_workgroups_per_dimension =
                        adapter.max_compute_workgroups_per_dimension,
                    max_compute_invocations_per_workgroup =
                        adapter.max_compute_invocations_per_workgroup,
                    max_storage_buffers_per_shader_stage =
                        adapter.max_storage_buffers_per_shader_stage,
                    "Startup GPU minimum-spec check passed"
                );
                if let Some(vram) = vram {
                    match evaluate_vram_headroom(vram) {
                        VramHeadroomDecision::Ok => {}
                        VramHeadroomDecision::Low => {
                            let warning = format_low_vram_warning(&adapter.name, vram);
                            warn!(
                                adapter = %adapter.name,
                                free_vram_mb = vram.free_mb,
                                total_vram_mb = vram.total_mb,
                                "{warning}"
                            );
                            set_startup_vram_warning(warning);
                        }
                        VramHeadroomDecision::Critical => {
                            if allow_low_vram_from_env() {
                                let warning = format_low_vram_warning(&adapter.name, vram);
                                warn!(
                                    adapter = %adapter.name,
                                    free_vram_mb = vram.free_mb,
                                    total_vram_mb = vram.total_mb,
                                    env_override = ALLOW_LOW_VRAM_ENV,
                                    "{warning}"
                                );
                                set_startup_vram_warning(warning);
                            } else {
                                let message = format_insufficient_vram_message(&adapter.name, vram);
                                error!(
                                    adapter = %adapter.name,
                                    free_vram_mb = vram.free_mb,
                                    total_vram_mb = vram.total_mb,
                                    env_override = ALLOW_LOW_VRAM_ENV,
                                    "{message}"
                                );
                                show_native_error_dialog(INSUFFICIENT_VRAM_DIALOG_TITLE, &message);
                                return None;
                            }
                        }
                    }
                }
                resources
            }
            GpuCompatibilityDecision::Unsupported(reason) => {
                match &reason {
                    GpuIncompatibilityReason::NoPrimaryBackendAdapter { detail } => {
                        error!(
                            requested_backends = ?PRIMARY_GPU_BACKENDS,
                            detail = %detail,
                            "{UNSUPPORTED_GPU_DIALOG_TEXT}"
                        );
                    }
                    GpuIncompatibilityReason::SoftwareRasterizerOnly { adapter } => {
                        error!(
                            adapter = %adapter.name,
                            backend = %adapter.backend,
                            device_type = adapter.device_type.label(),
                            driver = %adapter.driver,
                            driver_info = %adapter.driver_info,
                            env_override = ALLOW_SOFTWARE_GPU_ENV,
                            "Only a CPU software rasterizer was detected; rejecting software GPU fallback. {UNSUPPORTED_GPU_DIALOG_TEXT}"
                        );
                    }
                    GpuIncompatibilityReason::NoComputeShaderSupport { adapter } => {
                        error!(
                            adapter = %adapter.name,
                            backend = %adapter.backend,
                            device_type = adapter.device_type.label(),
                            vendor = format_args!("0x{:04x}", adapter.vendor),
                            device = format_args!("0x{:04x}", adapter.device),
                            driver = %adapter.driver,
                            driver_info = %adapter.driver_info,
                            supports_compute_shaders = adapter.supports_compute_shaders,
                            max_compute_workgroups_per_dimension =
                                adapter.max_compute_workgroups_per_dimension,
                            max_compute_invocations_per_workgroup =
                                adapter.max_compute_invocations_per_workgroup,
                            max_storage_buffers_per_shader_stage =
                                adapter.max_storage_buffers_per_shader_stage,
                            "{UNSUPPORTED_GPU_DIALOG_TEXT}"
                        );
                    }
                }
                show_native_error_dialog(UNSUPPORTED_GPU_DIALOG_TITLE, UNSUPPORTED_GPU_DIALOG_TEXT);
                None
            }
        }
    })
}

/// Displays a native OS critical error dialog on desktop sessions (Windows `MessageBoxW`,
/// macOS `osascript`, Linux `zenity`/`kdialog`/`xmessage`). No-op on headless sessions.
#[cfg(target_os = "windows")]
pub fn show_native_error_dialog(title: &str, message: &str) {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    const MB_OK: u32 = 0x0000_0000;
    const MB_ICONERROR: u32 = 0x0000_0010;

    // SAFETY: `MessageBoxW` is a standard Win32 `user32.dll` export with the `system`
    // (`stdcall`) ABI and this exact four-parameter signature.
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            utype: u32,
        ) -> i32;
    }

    fn encode_wide_nul(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    let wide_message = encode_wide_nul(message);
    let wide_title = encode_wide_nul(title);

    // SAFETY: `wide_message` and `wide_title` are valid NUL-terminated UTF-16 buffers that remain
    // alive across the synchronous `MessageBoxW` call, and a null owner `hwnd` is permitted by
    // Win32 `MessageBoxW`.
    unsafe {
        let _ = MessageBoxW(
            std::ptr::null_mut(),
            wide_message.as_ptr(),
            wide_title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Displays a native OS critical error dialog on desktop sessions (Windows `MessageBoxW`,
/// macOS `osascript`, Linux `zenity`/`kdialog`/`xmessage`). No-op on headless sessions.
#[cfg(target_os = "macos")]
pub fn show_native_error_dialog(title: &str, message: &str) {
    const ALERT_SCRIPT: &str = concat!(
        "display alert (item 1 of argv) message (item 2 of argv) ",
        "as critical buttons {\"OK\"} default button \"OK\""
    );
    let _ = std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            ALERT_SCRIPT,
            "-e",
            "end run",
            "--",
            title,
            message,
        ])
        .status();
}

/// Displays a native OS critical error dialog on desktop sessions (Windows `MessageBoxW`,
/// macOS `osascript`, Linux `zenity`/`kdialog`/`xmessage`). No-op on headless sessions.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn show_native_error_dialog(title: &str, message: &str) {
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return;
    }

    let attempts: [(&str, Vec<String>); 3] = [
        (
            "zenity",
            vec![
                "--error".to_owned(),
                "--no-markup".to_owned(),
                format!("--title={title}"),
                format!("--text={message}"),
                "--width=460".to_owned(),
            ],
        ),
        (
            "kdialog",
            vec![
                "--title".to_owned(),
                title.to_owned(),
                "--error".to_owned(),
                message.to_owned(),
            ],
        ),
        (
            "xmessage",
            vec![
                "-center".to_owned(),
                "-title".to_owned(),
                title.to_owned(),
                message.to_owned(),
            ],
        ),
    ];

    for (program, args) in &attempts {
        if std::process::Command::new(program)
            .args(args)
            .status()
            .is_ok()
        {
            break;
        }
    }
}

/// Displays a native OS critical error dialog on desktop sessions (no-op on unsupported targets).
#[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
pub fn show_native_error_dialog(_title: &str, _message: &str) {}
