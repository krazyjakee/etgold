//! Automation helpers for `--screenshot-screen`, `--screenshot-meta` and `--benchmark-frames`:
//! the capture target, layout metadata JSON and frame-time benchmark summary.

use std::fmt::Write as _;
use std::path::Path;

/// Automated UI screen capture target for `--screenshot-screen <name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenshotScreen {
    /// First-launch data discovery & profile wizard.
    Wizard,
    /// Tactical Main Menu with animated `et_clouds` backdrop & logo.
    Main,
    /// Server Browser (`playonline.menu`).
    Browser,
    /// Options / Settings modal over the Main Menu.
    Options,
    /// Offline Map Explorer modal (or loaded 3D Map Explorer when combined with `--map`).
    Explore,
    /// In-game Limbo team/class/weapon/spawn overlay.
    Limbo,
    /// In-game active HUD.
    Hud,
    /// In-game match Scoreboard overlay.
    Scoreboard,
    /// In-game Esc menu (`ingame_main.menu`).
    Esc,
    /// End-of-round Debriefing & Map Vote overlay.
    Debrief,
}

impl ScreenshotScreen {
    /// Parses a CLI `--screenshot-screen` value (case-insensitive).
    #[must_use]
    pub fn from_arg(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "wizard" | "firstlaunch" => Some(Self::Wizard),
            "main" | "mainmenu" | "main_menu" => Some(Self::Main),
            "browser" | "serverbrowser" | "playonline" => Some(Self::Browser),
            "options" | "settings" => Some(Self::Options),
            "explore" | "mapexplorer" | "map_explorer" => Some(Self::Explore),
            "limbo" => Some(Self::Limbo),
            "hud" | "ingame" => Some(Self::Hud),
            "scoreboard" | "scores" => Some(Self::Scoreboard),
            "esc" | "ingame_menu" | "menu" => Some(Self::Esc),
            "debrief" | "debriefing" => Some(Self::Debrief),
            _ => None,
        }
    }

    /// Canonical lowercase CLI name for this screen.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wizard => "wizard",
            Self::Main => "main",
            Self::Browser => "browser",
            Self::Options => "options",
            Self::Explore => "explore",
            Self::Limbo => "limbo",
            Self::Hud => "hud",
            Self::Scoreboard => "scoreboard",
            Self::Esc => "esc",
            Self::Debrief => "debrief",
        }
    }
}

/// Appends `s` as an RFC 8259 JSON string literal onto `out`.
pub fn write_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Escapes a string as an RFC 8259 JSON string literal (always single-line).
#[must_use]
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    write_json_string(&mut out, s);
    out
}

/// Writes `contents` to `path`, creating parent directories as needed.
fn write_creating_parent(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, contents).map_err(|e| e.to_string())
}

/// Measured rendered geometry and source texture dimensions for `BackdropLayer::Logo`.
#[derive(Debug, Clone, PartialEq)]
pub struct LogoLayoutMeta {
    /// Loaded VFS image key (e.g. `ui/assets/et_logo_huge`).
    pub path: String,
    /// Natural texture width in pixels.
    pub texture_width: u32,
    /// Natural texture height in pixels.
    pub texture_height: u32,
    /// Source texture aspect ratio (`width / height`).
    pub texture_aspect: f32,
    /// Rendered top-left X coordinate in window pixels.
    pub rect_x: f32,
    /// Rendered top-left Y coordinate in window pixels.
    pub rect_y: f32,
    /// Rendered width in window pixels.
    pub rect_w: f32,
    /// Rendered height in window pixels.
    pub rect_h: f32,
    /// Rendered bounding-box aspect ratio (`rect_w / rect_h`).
    pub rendered_aspect: f32,
}

/// Machine-readable metadata written alongside automated screenshots for visual/layout assertions.
#[derive(Debug, Clone, PartialEq)]
pub struct ScreenshotMeta {
    /// Captured screen identifier (e.g. `"main"`, `"explore"`, `"map"`).
    pub screen: String,
    /// Window width in pixels.
    pub width: u32,
    /// Window height in pixels.
    pub height: u32,
    /// Elapsed wall-clock seconds after ready when captured.
    pub elapsed_secs: f64,
    /// Number of rendered frames after ready when captured.
    pub frames: u32,
    /// Loaded BSP map name, if any.
    pub map: Option<String>,
    /// Measured Main Menu / Server Browser logo layout metadata, when visible.
    pub logo: Option<LogoLayoutMeta>,
}

impl ScreenshotMeta {
    /// Serializes this metadata to formatted JSON.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\n");
        let _ = writeln!(s, "  \"screen\": {},", json_escape(&self.screen));
        let _ = writeln!(s, "  \"width\": {},", self.width);
        let _ = writeln!(s, "  \"height\": {},", self.height);
        let _ = writeln!(s, "  \"elapsed_secs\": {:.6},", self.elapsed_secs);
        let _ = writeln!(s, "  \"frames\": {},", self.frames);
        match &self.map {
            Some(m) => {
                let _ = writeln!(s, "  \"map\": {},", json_escape(m));
            }
            None => s.push_str("  \"map\": null,\n"),
        }
        match &self.logo {
            Some(logo) => {
                s.push_str("  \"logo\": {\n");
                let _ = writeln!(s, "    \"path\": {},", json_escape(&logo.path));
                let _ = writeln!(s, "    \"texture_width\": {},", logo.texture_width);
                let _ = writeln!(s, "    \"texture_height\": {},", logo.texture_height);
                let _ = writeln!(s, "    \"texture_aspect\": {:.6},", logo.texture_aspect);
                let _ = writeln!(s, "    \"rect_x\": {:.3},", logo.rect_x);
                let _ = writeln!(s, "    \"rect_y\": {:.3},", logo.rect_y);
                let _ = writeln!(s, "    \"rect_w\": {:.3},", logo.rect_w);
                let _ = writeln!(s, "    \"rect_h\": {:.3},", logo.rect_h);
                let _ = writeln!(s, "    \"rendered_aspect\": {:.6}", logo.rendered_aspect);
                s.push_str("  }\n");
            }
            None => s.push_str("  \"logo\": null\n"),
        }
        s.push_str("}\n");
        s
    }

    /// Writes this metadata JSON to `path`, creating parent directories as needed.
    pub fn write_json(&self, path: &Path) -> Result<(), String> {
        write_creating_parent(path, &self.to_json())
    }
}

/// Summary of frame-time percentiles and FPS metrics recorded by `--benchmark-frames`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BenchmarkSummary {
    /// Total measured frames (excluding warmup).
    pub frames: usize,
    /// Mean frame time in milliseconds.
    pub mean_ms: f64,
    /// Minimum (fastest) frame time in milliseconds.
    pub min_ms: f64,
    /// Maximum (slowest) frame time in milliseconds.
    pub max_ms: f64,
    /// Median (50th percentile) frame time in milliseconds.
    pub p50_ms: f64,
    /// 95th percentile frame time in milliseconds.
    pub p95_ms: f64,
    /// 99th percentile frame time in milliseconds.
    pub p99_ms: f64,
    /// Mean FPS (`1000.0 / mean_ms`).
    pub mean_fps: f64,
    /// Minimum FPS (`1000.0 / max_ms`).
    pub min_fps: f64,
    /// 1% low FPS across the slowest 1% of measured frames.
    pub p1_low_fps: f64,
    /// Median FPS (`1000.0 / p50_ms`).
    pub p50_fps: f64,
    /// 95th-percentile frame-time FPS (`1000.0 / p95_ms`).
    pub p95_fps: f64,
    /// 99th-percentile frame-time FPS (`1000.0 / p99_ms`).
    pub p99_fps: f64,
    /// Measured frames exceeding 33.3 ms (< 30 FPS hitch).
    pub hitches_gt_33ms: usize,
    /// Measured frames exceeding 50.0 ms (< 20 FPS severe hitch).
    pub hitches_gt_50ms: usize,
}

/// Extended structured telemetry included in Benchmark JSON v2 reports.
#[derive(Debug, Clone, Default)]
pub struct BenchmarkReportV2Extra {
    /// Active GPU adapter name.
    pub adapter: Option<String>,
    /// Active graphics backend (`Vulkan`, `Dx12`, `Metal`).
    pub backend: Option<String>,
    /// Adapter device type label.
    pub device_type: Option<String>,
    /// Logical host CPU threads.
    pub cpu_threads: usize,
    /// Total system RAM in MiB, if detected.
    pub system_ram_mib: Option<u64>,
    /// Effective hardware tier label (`High`, `Mid`, `Low`, `Software`).
    pub effective_tier: Option<String>,
    /// CLI `--hardware-tier` override string, if set.
    pub tier_override: Option<String>,
    /// Window physical width and height.
    pub window_size: Option<(u32, u32)>,
    /// Active `r_scale` factor.
    pub render_scale: Option<f32>,
    /// Startup & map load lifecycle timestamps (ms from process launch).
    pub exec_to_gpu_probe_ms: Option<f64>,
    pub exec_to_first_frame_ms: Option<f64>,
    pub exec_to_map_commit_ms: Option<f64>,
    pub pipelines_idle_ms: Option<f64>,
    pub total_to_ready_ms: Option<f64>,
    /// CPU main/render phase summary from `FramePhaseTelemetry`.
    pub cpu_phases: Option<crate::input::FramePhaseSummary>,
    /// Draw workload counts `(last, peak)`.
    pub workload: Option<(
        crate::diagnostics::RenderWorkload,
        crate::diagnostics::RenderWorkload,
    )>,
    /// All recorded GPU pass average times `(pass_name, avg_ms)`, slowest first.
    pub gpu_passes_ms: Vec<(String, f64)>,
    /// Process peak resident set size (MiB).
    pub process_rss_peak_mib: Option<f64>,
}

/// Returns the current process peak resident set size (RSS) in MiB when supported by the OS.
#[must_use]
pub fn current_peak_rss_mib() -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let contents = std::fs::read_to_string("/proc/self/status").ok()?;
        for line in contents.lines() {
            let Some(rest) = line.strip_prefix("VmHWM:") else {
                continue;
            };
            let kb = rest.split_whitespace().next()?.parse::<f64>().ok()?;
            return Some(kb / 1024.0);
        }
        None
    }
    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }
        // SAFETY: `GetCurrentProcess` (`kernel32.dll`) and `K32GetProcessMemoryInfo`
        // (`kernel32.dll`, Windows 7+) are standard Win32 exports with the `system` ABI.
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                ppsmem_counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }
        let mut counters = ProcessMemoryCounters {
            cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        // SAFETY: `counters` is initialized with `cb == size_of::<ProcessMemoryCounters>()` and
        // remains valid for the synchronous Win32 call.
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok != 0 && counters.peak_working_set_size > 0 {
            Some(counters.peak_working_set_size as f64 / (1024.0 * 1024.0))
        } else {
            None
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[idx]
}

fn ms_to_fps(ms: f64) -> f64 {
    if ms > 1e-6 && ms.is_finite() {
        1000.0 / ms
    } else {
        0.0
    }
}

impl BenchmarkSummary {
    /// Computes percentile frame times and FPS from raw frame delta times in milliseconds.
    #[must_use]
    pub fn from_frame_times_ms(samples: &[f64]) -> Self {
        let mut sorted: Vec<f64> = samples
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .collect();
        if sorted.is_empty() {
            return Self::default();
        }
        sorted.sort_by(f64::total_cmp);
        let frames = sorted.len();
        let mean_ms = sorted.iter().sum::<f64>() / frames as f64;
        let min_ms = sorted[0];
        let max_ms = sorted[frames - 1];
        let p50_ms = percentile_sorted(&sorted, 50.0);
        let p95_ms = percentile_sorted(&sorted, 95.0);
        let p99_ms = percentile_sorted(&sorted, 99.0);
        let p1_count = ((frames as f64 * 0.01).ceil() as usize).clamp(1, frames);
        let slowest_1pct_sum: f64 = sorted[frames - p1_count..].iter().sum();
        let slowest_1pct_avg_ms = slowest_1pct_sum / p1_count as f64;
        let hitches_gt_33ms = sorted.iter().filter(|&&ms| ms > 33.3333).count();
        let hitches_gt_50ms = sorted.iter().filter(|&&ms| ms > 50.0).count();
        Self {
            frames,
            mean_ms,
            min_ms,
            max_ms,
            p50_ms,
            p95_ms,
            p99_ms,
            mean_fps: ms_to_fps(mean_ms),
            min_fps: ms_to_fps(max_ms),
            p1_low_fps: ms_to_fps(slowest_1pct_avg_ms),
            p50_fps: ms_to_fps(p50_ms),
            p95_fps: ms_to_fps(p95_ms),
            p99_fps: ms_to_fps(p99_ms),
            hitches_gt_33ms,
            hitches_gt_50ms,
        }
    }

    /// Serializes this benchmark summary to formatted JSON.
    #[must_use]
    pub fn to_json(&self, preset: &str, map: Option<&str>, demo: Option<&str>) -> String {
        let mut s = String::from("{\n");
        let _ = writeln!(s, "  \"preset\": {},", json_escape(preset));
        match map {
            Some(m) => {
                let _ = writeln!(s, "  \"map\": {},", json_escape(m));
            }
            None => s.push_str("  \"map\": null,\n"),
        }
        match demo {
            Some(d) => {
                let _ = writeln!(s, "  \"demo\": {},", json_escape(d));
            }
            None => s.push_str("  \"demo\": null,\n"),
        }
        let _ = writeln!(s, "  \"frames\": {},", self.frames);
        let _ = writeln!(s, "  \"mean_ms\": {:.4},", self.mean_ms);
        let _ = writeln!(s, "  \"min_ms\": {:.4},", self.min_ms);
        let _ = writeln!(s, "  \"max_ms\": {:.4},", self.max_ms);
        let _ = writeln!(s, "  \"p50_ms\": {:.4},", self.p50_ms);
        let _ = writeln!(s, "  \"p95_ms\": {:.4},", self.p95_ms);
        let _ = writeln!(s, "  \"p99_ms\": {:.4},", self.p99_ms);
        let _ = writeln!(s, "  \"mean_fps\": {:.2},", self.mean_fps);
        let _ = writeln!(s, "  \"min_fps\": {:.2},", self.min_fps);
        let _ = writeln!(s, "  \"p1_low_fps\": {:.2},", self.p1_low_fps);
        let _ = writeln!(s, "  \"p50_fps\": {:.2},", self.p50_fps);
        let _ = writeln!(s, "  \"p95_fps\": {:.2},", self.p95_fps);
        let _ = writeln!(s, "  \"p99_fps\": {:.2}", self.p99_fps);
        s.push_str("}\n");
        s
    }

    /// Writes this benchmark summary JSON to `path`, creating parent directories as needed.
    pub fn write_json(
        &self,
        path: &Path,
        preset: &str,
        map: Option<&str>,
        demo: Option<&str>,
    ) -> Result<(), String> {
        write_creating_parent(path, &self.to_json(preset, map, demo))
    }

    /// Serializes a backward-compatible Benchmark JSON v2 report containing top-level v1 fields
    /// plus environment, lifecycle, CPU phase, draw workload, GPU pass, and peak RSS metrics.
    #[must_use]
    pub fn to_json_v2(
        &self,
        preset: &str,
        map: Option<&str>,
        demo: Option<&str>,
        extra: &BenchmarkReportV2Extra,
    ) -> String {
        fn opt_str(v: Option<&str>) -> String {
            v.map_or_else(|| "null".to_owned(), json_escape)
        }
        fn opt_f64(v: Option<f64>) -> String {
            v.filter(|x| x.is_finite())
                .map_or_else(|| "null".to_owned(), |x| format!("{x:.3}"))
        }
        fn opt_u64(v: Option<u64>) -> String {
            v.map_or_else(|| "null".to_owned(), |x| x.to_string())
        }

        let mut s = String::from("{\n");
        let _ = writeln!(s, "  \"schema_version\": 2,");
        let _ = writeln!(s, "  \"preset\": {},", json_escape(preset));
        let _ = writeln!(s, "  \"map\": {},", opt_str(map));
        let _ = writeln!(s, "  \"demo\": {},", opt_str(demo));
        let _ = writeln!(s, "  \"frames\": {},", self.frames);
        let _ = writeln!(s, "  \"mean_ms\": {:.4},", self.mean_ms);
        let _ = writeln!(s, "  \"min_ms\": {:.4},", self.min_ms);
        let _ = writeln!(s, "  \"max_ms\": {:.4},", self.max_ms);
        let _ = writeln!(s, "  \"p50_ms\": {:.4},", self.p50_ms);
        let _ = writeln!(s, "  \"p95_ms\": {:.4},", self.p95_ms);
        let _ = writeln!(s, "  \"p99_ms\": {:.4},", self.p99_ms);
        let _ = writeln!(s, "  \"mean_fps\": {:.2},", self.mean_fps);
        let _ = writeln!(s, "  \"min_fps\": {:.2},", self.min_fps);
        let _ = writeln!(s, "  \"p1_low_fps\": {:.2},", self.p1_low_fps);
        let _ = writeln!(s, "  \"p50_fps\": {:.2},", self.p50_fps);
        let _ = writeln!(s, "  \"p95_fps\": {:.2},", self.p95_fps);
        let _ = writeln!(s, "  \"p99_fps\": {:.2},", self.p99_fps);
        let _ = writeln!(s, "  \"hitches_gt_33ms\": {},", self.hitches_gt_33ms);
        let _ = writeln!(s, "  \"hitches_gt_50ms\": {},", self.hitches_gt_50ms);

        // Environment
        s.push_str("  \"environment\": {\n");
        let _ = writeln!(s, "    \"adapter\": {},", opt_str(extra.adapter.as_deref()));
        let _ = writeln!(s, "    \"backend\": {},", opt_str(extra.backend.as_deref()));
        let _ = writeln!(
            s,
            "    \"device_type\": {},",
            opt_str(extra.device_type.as_deref())
        );
        let _ = writeln!(s, "    \"cpu_threads\": {},", extra.cpu_threads);
        let _ = writeln!(
            s,
            "    \"system_ram_mib\": {},",
            opt_u64(extra.system_ram_mib)
        );
        let _ = writeln!(
            s,
            "    \"effective_tier\": {},",
            opt_str(extra.effective_tier.as_deref())
        );
        let _ = writeln!(
            s,
            "    \"tier_override\": {},",
            opt_str(extra.tier_override.as_deref())
        );
        let (w_str, h_str) = match extra.window_size {
            Some((w, h)) => (w.to_string(), h.to_string()),
            None => ("null".to_owned(), "null".to_owned()),
        };
        let _ = writeln!(s, "    \"window_width\": {w_str},");
        let _ = writeln!(s, "    \"window_height\": {h_str},");
        let _ = writeln!(
            s,
            "    \"r_scale\": {}",
            opt_f64(extra.render_scale.map(f64::from))
        );
        s.push_str("  },\n");

        // Lifecycle timings
        s.push_str("  \"lifecycle_ms\": {\n");
        let _ = writeln!(
            s,
            "    \"exec_to_gpu_probe_ms\": {},",
            opt_f64(extra.exec_to_gpu_probe_ms)
        );
        let _ = writeln!(
            s,
            "    \"exec_to_first_frame_ms\": {},",
            opt_f64(extra.exec_to_first_frame_ms)
        );
        let _ = writeln!(
            s,
            "    \"exec_to_map_commit_ms\": {},",
            opt_f64(extra.exec_to_map_commit_ms)
        );
        let _ = writeln!(
            s,
            "    \"pipelines_idle_ms\": {},",
            opt_f64(extra.pipelines_idle_ms)
        );
        let _ = writeln!(
            s,
            "    \"total_to_ready_ms\": {}",
            opt_f64(extra.total_to_ready_ms)
        );
        s.push_str("  },\n");

        // CPU phase breakdown
        if let Some(p) = extra.cpu_phases {
            let render_excl_present = (p.render_total_ms - p.render_present_ms).max(0.0);
            s.push_str("  \"cpu_phases\": {\n");
            let _ = writeln!(s, "    \"samples\": {},", p.samples);
            let _ = writeln!(s, "    \"total_ms\": {:.3},", p.total_ms);
            let _ = writeln!(s, "    \"main_ms\": {:.3},", p.main_ms);
            let _ = writeln!(s, "    \"pre_ms\": {:.3},", p.pre_ms);
            let _ = writeln!(s, "    \"update_ms\": {:.3},", p.update_ms);
            let _ = writeln!(s, "    \"post_ms\": {:.3},", p.post_ms);
            let _ = writeln!(s, "    \"post_pre_xform_ms\": {:.3},", p.post_pre_xform_ms);
            let _ = writeln!(s, "    \"post_xform_vis_ms\": {:.3},", p.post_xform_vis_ms);
            let _ = writeln!(s, "    \"post_after_vis_ms\": {:.3},", p.post_after_vis_ms);
            let _ = writeln!(s, "    \"gap_ms\": {:.3},", p.gap_ms);
            let _ = writeln!(s, "    \"render_total_ms\": {:.3},", p.render_total_ms);
            let _ = writeln!(
                s,
                "    \"render_cpu_excl_present_ms\": {:.3},",
                render_excl_present
            );
            let _ = writeln!(
                s,
                "    \"render_prep_assets_ms\": {:.3},",
                p.render_prep_assets_ms
            );
            let _ = writeln!(s, "    \"render_queue_ms\": {:.3},", p.render_queue_ms);
            let _ = writeln!(
                s,
                "    \"render_prepare_gpu_ms\": {:.3},",
                p.render_prepare_gpu_ms
            );
            let _ = writeln!(
                s,
                "    \"render_c3d_main_ms\": {:.3},",
                p.render_c3d_main_ms
            );
            let _ = writeln!(
                s,
                "    \"render_rg_submit_ms\": {:.3},",
                p.render_rg_submit_ms
            );
            let _ = writeln!(s, "    \"render_present_ms\": {:.3},", p.render_present_ms);
            let _ = writeln!(
                s,
                "    \"render_prep_res_ms\": {:.3},",
                p.render_prep_res_ms
            );
            let _ = writeln!(s, "    \"render_prep_bg_ms\": {:.3},", p.render_prep_bg_ms);
            let _ = writeln!(s, "    \"render_window_ms\": {:.3},", p.render_window_ms);
            let peak = p.slowest_render;
            let _ = writeln!(
                s,
                "    \"slowest_render_prep_assets_ms\": {:.3},",
                peak.prep_assets_ms
            );
            let _ = writeln!(
                s,
                "    \"slowest_render_window_ms\": {:.3},",
                peak.window_ms
            );
            let _ = writeln!(
                s,
                "    \"slowest_render_resources_ms\": {:.3},",
                peak.prepare_res_ms
            );
            let _ = writeln!(
                s,
                "    \"slowest_render_graph_ms\": {:.3},",
                peak.rg_render_ms
            );
            let _ = writeln!(
                s,
                "    \"slowest_render_bind_ms\": {:.3},",
                peak.prepare_bg_ms
            );
            let _ = writeln!(
                s,
                "    \"slowest_render_submit_ms\": {:.3},",
                peak.rg_submit_ms
            );
            let _ = writeln!(
                s,
                "    \"slowest_render_present_ms\": {:.3},",
                peak.present_ms
            );
            let _ = writeln!(s, "    \"max_total_ms\": {:.3},", p.max_total_ms);
            let _ = writeln!(s, "    \"max_render_ms\": {:.3}", p.max_render_ms);
            s.push_str("  },\n");
        } else {
            s.push_str("  \"cpu_phases\": null,\n");
        }

        // Workload
        if let Some((last, peak)) = extra.workload {
            s.push_str("  \"workload\": {\n");
            let _ = writeln!(s, "    \"cameras\": {},", last.cameras);
            let _ = writeln!(s, "    \"main_view_meshes\": {},", last.main_view_meshes);
            let _ = writeln!(
                s,
                "    \"secondary_view_meshes\": {},",
                last.secondary_view_meshes
            );
            let _ = writeln!(s, "    \"shadow_meshes\": {},", last.shadow_meshes);
            let _ = writeln!(s, "    \"total_mesh_draws\": {},", last.total_mesh_draws());
            let _ = writeln!(
                s,
                "    \"phase_draw_commands\": {},",
                last.phase_draw_commands
            );
            let _ = writeln!(
                s,
                "    \"peak_total_mesh_draws\": {},",
                peak.total_mesh_draws()
            );
            let _ = writeln!(
                s,
                "    \"peak_main_view_meshes\": {},",
                peak.main_view_meshes
            );
            let _ = writeln!(s, "    \"peak_shadow_meshes\": {},", peak.shadow_meshes);
            let _ = writeln!(
                s,
                "    \"peak_phase_draw_commands\": {}",
                peak.phase_draw_commands
            );
            s.push_str("  },\n");
        } else {
            s.push_str("  \"workload\": null,\n");
        }

        // GPU passes (all recorded)
        s.push_str("  \"gpu_passes_ms\": {\n");
        for (idx, (name, ms)) in extra.gpu_passes_ms.iter().enumerate() {
            let comma = if idx + 1 < extra.gpu_passes_ms.len() {
                ","
            } else {
                ""
            };
            let _ = writeln!(s, "    {}: {:.4}{comma}", json_escape(name), ms);
        }
        s.push_str("  },\n");

        // Memory
        s.push_str("  \"memory\": {\n");
        let _ = writeln!(
            s,
            "    \"process_rss_peak_mib\": {}",
            opt_f64(extra.process_rss_peak_mib)
        );
        s.push_str("  }\n");
        s.push_str("}\n");
        s
    }

    /// Writes a Benchmark JSON v2 report to `path`, creating parent directories as needed.
    pub fn write_json_v2(
        &self,
        path: &Path,
        preset: &str,
        map: Option<&str>,
        demo: Option<&str>,
        extra: &BenchmarkReportV2Extra,
    ) -> Result<(), String> {
        write_creating_parent(path, &self.to_json_v2(preset, map, demo, extra))
    }
}

/// Stateful per-frame recorder backing `--benchmark-frames <N>`.
#[derive(Debug, Clone)]
pub struct BenchmarkRecorder {
    warmup_remaining: u32,
    target_frames: u32,
    samples_ms: Vec<f64>,
    finished: bool,
}

impl BenchmarkRecorder {
    /// Creates a new recorder skipping `warmup_frames` before recording `target_frames`.
    #[must_use]
    pub fn new(target_frames: u32, warmup_frames: u32) -> Self {
        let target = target_frames.max(1);
        Self {
            warmup_remaining: warmup_frames,
            target_frames: target,
            samples_ms: Vec::with_capacity(target as usize),
            finished: false,
        }
    }

    /// Returns `true` once the summary has been emitted.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        self.finished
    }

    /// True when this frame is the last discarded sample before measurement.
    #[must_use]
    pub const fn finishes_warmup_this_frame(&self) -> bool {
        self.warmup_remaining == 1
    }

    /// Feeds one frame delta in milliseconds, returning `Some(summary)` on the final frame.
    pub fn record_frame(&mut self, delta_ms: f64) -> Option<BenchmarkSummary> {
        if self.finished {
            return None;
        }
        if self.warmup_remaining > 0 {
            self.warmup_remaining -= 1;
            return None;
        }
        if delta_ms.is_finite() && delta_ms > 0.0 {
            self.samples_ms.push(delta_ms);
        }
        if self.samples_ms.len() >= self.target_frames as usize {
            self.finished = true;
            return Some(BenchmarkSummary::from_frame_times_ms(&self.samples_ms));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_screen_parses_all_player_facing_screens() {
        let cases = [
            ("wizard", ScreenshotScreen::Wizard),
            ("main", ScreenshotScreen::Main),
            ("browser", ScreenshotScreen::Browser),
            ("options", ScreenshotScreen::Options),
            ("explore", ScreenshotScreen::Explore),
            ("limbo", ScreenshotScreen::Limbo),
            ("hud", ScreenshotScreen::Hud),
            ("scoreboard", ScreenshotScreen::Scoreboard),
            ("esc", ScreenshotScreen::Esc),
            ("debrief", ScreenshotScreen::Debrief),
        ];
        for (raw, expected) in cases {
            assert_eq!(ScreenshotScreen::from_arg(raw), Some(expected));
            assert_eq!(expected.as_str(), raw);
        }
        assert_eq!(ScreenshotScreen::from_arg("unknown_screen"), None);
    }

    #[test]
    fn screenshot_meta_serializes_logo_layout_json() {
        let meta = ScreenshotMeta {
            screen: "main".to_owned(),
            width: 1920,
            height: 1080,
            elapsed_secs: 2.0,
            frames: 60,
            map: None,
            logo: Some(LogoLayoutMeta {
                path: "ui/assets/et_logo_huge".to_owned(),
                texture_width: 1024,
                texture_height: 512,
                texture_aspect: 2.0,
                rect_x: 510.0,
                rect_y: 315.0,
                rect_w: 900.0,
                rect_h: 450.0,
                rendered_aspect: 2.0,
            }),
        };
        let json = meta.to_json();
        assert!(json.contains("\"screen\": \"main\""));
        assert!(json.contains("\"texture_aspect\": 2.000000"));
        assert!(json.contains("\"rendered_aspect\": 2.000000"));
        assert!(json.contains("\"path\": \"ui/assets/et_logo_huge\""));
    }

    #[test]
    fn benchmark_recorder_skips_warmup_and_computes_percentiles() {
        let mut rec = BenchmarkRecorder::new(100, 2);
        assert!(rec.record_frame(100.0).is_none()); // warmup 1
        assert!(rec.record_frame(100.0).is_none()); // warmup 2
        let mut summary = None;
        for i in 1..=100 {
            summary = rec.record_frame(f64::from(i));
        }
        let s = summary.expect("should finish on frame 100");
        assert!(rec.is_finished());
        assert_eq!(s.frames, 100);
        assert!((s.min_ms - 1.0).abs() < 1e-6);
        assert!((s.max_ms - 100.0).abs() < 1e-6);
        assert!((s.p50_ms - 50.0).abs() < 1e-6);
        assert!((s.p95_ms - 95.0).abs() < 1e-6);
        assert!((s.p99_ms - 99.0).abs() < 1e-6);
        assert!((s.min_fps - 10.0).abs() < 1e-6);
        assert!((s.p1_low_fps - 10.0).abs() < 1e-6);
        assert!((s.p50_fps - 20.0).abs() < 1e-6);
        let json = s.to_json("enhanced", Some("oasis"), Some("match.dm_84"));
        assert!(json.contains("\"preset\": \"enhanced\""));
        assert!(json.contains("\"p1_low_fps\": 10.00"));
        assert!(json.contains("\"p99_fps\":"));

        // 200-frame spike distribution: slowest 1% averages the slowest 2 frames (20 ms & 40 ms).
        let mut samples = vec![10.0; 198];
        samples.push(20.0);
        samples.push(40.0);
        let spike = BenchmarkSummary::from_frame_times_ms(&samples);
        assert!((spike.min_fps - 25.0).abs() < 1e-6);
        assert!((spike.p1_low_fps - (1000.0 / 30.0)).abs() < 1e-6);
        assert!(spike.min_fps < spike.p1_low_fps && spike.p1_low_fps < spike.mean_fps);
    }
}
