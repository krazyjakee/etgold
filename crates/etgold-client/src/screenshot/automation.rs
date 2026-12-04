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
    /// 1% low FPS across the slowest 1% of measured frames (plan §6.1 `Low` target >= 40).
    pub p1_low_fps: f64,
    /// Median FPS (`1000.0 / p50_ms`).
    pub p50_fps: f64,
    /// 95th-percentile frame-time FPS (`1000.0 / p95_ms`).
    pub p95_fps: f64,
    /// 99th-percentile frame-time FPS (`1000.0 / p99_ms`).
    pub p99_fps: f64,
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
