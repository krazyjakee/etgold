//! Passively probed GPU adapter, display and host capacity snapshots.

use std::num::NonZeroUsize;

use bevy::render::settings::WgpuLimits;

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
    /// Active graphics backend label (e.g. `"Vulkan"`, `"Metal"`, `"Dx12"`).
    pub backend: String,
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
        sane_scale(self.scale_factor) >= 1.5
            || pixels >= 3840 * 2160
            || (self.physical_width >= 3000 && self.physical_height >= 1800)
    }
}

/// `scale` when it is a usable HiDPI scale factor, else `1.0`.
pub(super) fn sane_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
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
#[cfg(any(target_os = "linux", test))]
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
        let mut bytes: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        // SAFETY: `sysctlbyname` is a standard macOS libc export; `"hw.memsize\0"` is a valid
        // NUL-terminated C string, `bytes` is a valid writable `u64` buffer of size `len`, and
        // `newp` is null with `newlen = 0` for a read-only query.
        unsafe extern "C" {
            fn sysctlbyname(
                name: *const core::ffi::c_char,
                oldp: *mut core::ffi::c_void,
                oldlenp: *mut usize,
                newp: *mut core::ffi::c_void,
                newlen: usize,
            ) -> core::ffi::c_int;
        }
        // SAFETY: See above; `bytes` and `len` remain valid for the duration of the call.
        let rc = unsafe {
            sysctlbyname(
                c"hw.memsize".as_ptr(),
                (&mut bytes as *mut u64).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 && len == std::mem::size_of::<u64>() && bytes > 0 {
            Some(bytes / (1024 * 1024))
        } else {
            None
        }
    }
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }
        // SAFETY: `GlobalMemoryStatusEx` is a standard Win32 `kernel32.dll` export with the
        // `system` ABI taking a pointer to `MEMORYSTATUSEX`.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        // SAFETY: `status` is properly initialized with `dw_length == size_of::<MemoryStatusEx>()`
        // and remains valid for the synchronous `GlobalMemoryStatusEx` call.
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok != 0 && status.ull_total_phys > 0 {
            Some(status.ull_total_phys / (1024 * 1024))
        } else {
            None
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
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
