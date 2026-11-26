//! In-game screenshots (#100), after ET:Legacy `src/renderer/tr_init.c` (`R_ScreenShot_f`,
//! `R_ScreenshotFilename`, `R_LevelShot`) and `cgame/cg_draw.c` (`cg_autoAction`).
//!
//! - `screenshot [silent|levelshot|<name>]`, `screenshotJPEG`, `screenshotPNG` and
//!   `autoscreenshot` capture the window with Bevy's [`Screenshot`] into
//!   `fs_homepath/<fs_game>/screenshots/`, as TGA / JPEG / PNG by `r_screenshotFormat`
//!   (`0`/`1`/`2`), JPEG at `r_screenshotJpegQuality`.
//! - Without a name the next free `shotNNNN.<ext>` is used; `levelshot` writes a 128×128
//!   `levelshots/<map>.tga`. "Wrote …" is printed (notify line) unless `silent`.
//! - The frame is read back asynchronously by the renderer and encoded on a worker thread, so
//!   a capture never stalls rendering for more than one frame.
//! - Other subsystems request captures with [`ScreenshotRequest`]; the cgame bridge drives the
//!   intermission autoscreenshot with [`IntermissionAutoAction`] (`cg_autoAction & 2`).

use std::fmt::Write as _;
use std::io::BufWriter;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, ScreenshotCaptured};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use image::{DynamicImage, ImageFormat};

use crate::cmd::{CmdSystems, LocalCommandEvent, home_game_dir};
use crate::render::LoadedMapAssets;
use crate::ui::{ConsoleState, CvarStore};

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

    /// Returns `true` for screens that render inside [`crate::ui::UiScreen::InGame`].
    #[must_use]
    pub const fn is_ingame(self) -> bool {
        matches!(
            self,
            Self::Limbo | Self::Hud | Self::Scoreboard | Self::Esc | Self::Debrief
        )
    }
}

/// Escapes a string for JSON serialization.
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Measured rendered geometry and source texture dimensions for `BackdropLayer::Logo`.
#[derive(Debug, Clone, PartialEq)]
pub struct LogoLayoutMeta {
    /// Loaded VFS image key (e.g. `ui/assets/et_logo_huge` or `ui/assets/etl_logo_huge`).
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
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, self.to_json()).map_err(|e| e.to_string())
    }
}

/// Summary of frame-time percentiles and FPS metrics recorded by `--benchmark-frames`.
#[derive(Debug, Clone, PartialEq)]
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
            return Self {
                frames: 0,
                mean_ms: 0.0,
                min_ms: 0.0,
                max_ms: 0.0,
                p50_ms: 0.0,
                p95_ms: 0.0,
                p99_ms: 0.0,
                mean_fps: 0.0,
                min_fps: 0.0,
                p50_fps: 0.0,
                p95_fps: 0.0,
                p99_fps: 0.0,
            };
        }
        sorted.sort_by(f64::total_cmp);
        let frames = sorted.len();
        let mean_ms = sorted.iter().sum::<f64>() / frames as f64;
        let min_ms = sorted[0];
        let max_ms = sorted[frames - 1];
        let p50_ms = percentile_sorted(&sorted, 50.0);
        let p95_ms = percentile_sorted(&sorted, 95.0);
        let p99_ms = percentile_sorted(&sorted, 99.0);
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
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, self.to_json(preset, map, demo)).map_err(|e| e.to_string())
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

/// Screenshot folder under `<fs_game>/`.
pub const SCREENSHOT_DIR: &str = "screenshots";
/// Levelshot folder under `<fs_game>/`.
pub const LEVELSHOT_DIR: &str = "levelshots";
/// Highest `shotNNNN` number.
pub const MAX_SHOT_NUMBER: u32 = 9999;
/// `cg_autoAction` bit: screenshot at intermission (`AA_SCREENSHOT`).
pub const AA_SCREENSHOT: i32 = 0x02;
/// Seconds after intermission begins before the autoscreenshot (scoreboard shown).
pub const AUTOSCREENSHOT_DELAY_SECS: f64 = 1.0;
/// Default `r_screenshotJpegQuality`.
pub const DEFAULT_JPEG_QUALITY: u8 = 90;

/// Image format of a screenshot (`ssFormat_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotFormat {
    /// `r_screenshotFormat 0`.
    Tga,
    /// `r_screenshotFormat 1`.
    Jpeg,
    /// `r_screenshotFormat 2` (default).
    Png,
}

impl ScreenshotFormat {
    /// From `r_screenshotFormat`.
    #[must_use]
    pub fn from_cvar(value: i32) -> Option<Self> {
        match value {
            0 => Some(Self::Tga),
            1 => Some(Self::Jpeg),
            2 => Some(Self::Png),
            _ => None,
        }
    }

    /// From a file extension (`tga`, `jpg`/`jpeg`, `png`).
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "tga" => Some(Self::Tga),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "png" => Some(Self::Png),
            _ => None,
        }
    }

    /// File extension without the dot.
    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::Tga => "tga",
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

/// A screenshot to take on the next frame.
#[derive(Message, Debug, Clone, PartialEq, Eq, Default)]
pub struct ScreenshotRequest {
    /// File name (without folder); the next free `shotNNNN` when `None`.
    pub name: Option<String>,
    /// Forced format (`screenshotJPEG` / `screenshotPNG`); `r_screenshotFormat` when `None`.
    pub format: Option<ScreenshotFormat>,
    /// Don't print "Wrote …".
    pub silent: bool,
    /// 128×128 `levelshots/<map>.tga` thumbnail.
    pub levelshot: bool,
}

impl ScreenshotRequest {
    /// Parses `screenshot`, `screenshotJPEG` and `screenshotPNG` arguments (`R_ScreenShot_f`).
    #[must_use]
    pub fn from_command(args: &CmdArgs) -> Self {
        let format = match args.argv(0).to_ascii_lowercase().as_str() {
            "screenshotjpeg" => Some(ScreenshotFormat::Jpeg),
            "screenshotpng" => Some(ScreenshotFormat::Png),
            _ => None,
        };
        let arg = args.argv(1);
        Self {
            name: (args.argc() == 2 && arg != "silent" && arg != "levelshot")
                .then(|| arg.to_owned()),
            format,
            silent: arg == "silent",
            levelshot: arg == "levelshot",
        }
    }

    /// `autoscreenshot` (`CG_autoScreenShot_f`): named after the date, time and map.
    #[must_use]
    pub fn auto(map: &str, unix_secs: u64) -> Self {
        Self {
            name: Some(autoscreenshot_name(map, unix_secs)),
            ..Self::default()
        }
    }

    /// `autoscreenshot` / `cg_autoAction & 2` with the cgame cvars applied: `cg_autoFolders`
    /// groups the shot into a `YYYY-MM/` folder (`CG_generateFilename`) and W:ET 2.60b's
    /// `cg_useScreenshotJPEG` forces `screenshotJPEG`.
    #[must_use]
    pub fn auto_for(map: &str, unix_secs: u64, cvars: &CvarRegistry) -> Self {
        let mut name = autoscreenshot_name(map, unix_secs);
        if cvars.get_i32("cg_autoFolders").unwrap_or(0) != 0 {
            let month = name.splitn(3, '-').take(2).collect::<Vec<_>>().join("-");
            name = format!("{month}/{name}");
        }
        Self {
            name: Some(name),
            format: (cvars.get_i32("cg_useScreenshotJPEG").unwrap_or(0) != 0)
                .then_some(ScreenshotFormat::Jpeg),
            ..Self::default()
        }
    }
}

/// `R_ScreenshotFilename`: `shotNNNN.<ext>`.
#[must_use]
pub fn shot_filename(number: u32, ext: &str) -> String {
    format!("shot{:04}.{ext}", number.min(MAX_SHOT_NUMBER))
}

/// The first `n >= start` whose `shotNNNN.<ext>` does not exist in `dir`.
///
/// `start` is normally the cached next number, so this is one `stat()`. Only when that name
/// is taken is the folder listed once (instead of probing up to 10 000 names).
#[must_use]
pub fn next_free_shot(dir: &Path, ext: &str, start: u32) -> Option<u32> {
    if start > MAX_SHOT_NUMBER {
        return None;
    }
    if !dir.join(shot_filename(start, ext)).exists() {
        return Some(start);
    }
    match taken_shot_numbers(dir, ext) {
        Some(taken) => (start..=MAX_SHOT_NUMBER).find(|&n| !taken[n as usize]),
        None => (start..=MAX_SHOT_NUMBER).find(|&n| !dir.join(shot_filename(n, ext)).exists()),
    }
}

/// Which `shotNNNN.<ext>` numbers exist in `dir` (case-insensitive, one `read_dir`).
fn taken_shot_numbers(dir: &Path, ext: &str) -> Option<Vec<bool>> {
    let mut taken = vec![false; MAX_SHOT_NUMBER as usize + 1];
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if let Some(n) = name.to_str().and_then(|n| shot_number(n, ext)) {
            taken[n] = true;
        }
    }
    Some(taken)
}

/// `NNNN` of a `shotNNNN.<ext>` file name (ASCII case-insensitive).
fn shot_number(name: &str, ext: &str) -> Option<usize> {
    let (stem, file_ext) = name.split_once('.')?;
    if stem.len() != 8
        || !file_ext.eq_ignore_ascii_case(ext)
        || !stem.get(..4)?.eq_ignore_ascii_case("shot")
    {
        return None;
    }
    let digits = &stem[4..];
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `CG_generateFilename`: `YYYY-MM-DD-HHMMSS-<map>` (UTC).
#[must_use]
pub fn autoscreenshot_name(map: &str, unix_secs: u64) -> String {
    let days = i64::try_from(unix_secs / 86_400).unwrap_or(0);
    let secs = unix_secs % 86_400;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year}-{month:02}-{day:02}-{:02}{:02}{:02}-{map}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

/// Resolves the file for `req` relative to `<fs_game>/` and its format. Numbered names scan
/// from `*next_number`, which then points past the chosen number. `None` when no name is free
/// or the name is not a valid relative path.
pub fn resolve_target(
    game_dir: &Path,
    req: &ScreenshotRequest,
    default_format: ScreenshotFormat,
    map: &str,
    next_number: &mut u32,
) -> Option<(String, ScreenshotFormat)> {
    if req.levelshot {
        let map = if map.is_empty() { "unknown" } else { map };
        return Some((format!("{LEVELSHOT_DIR}/{map}.tga"), ScreenshotFormat::Tga));
    }
    let mut format = req.format.unwrap_or(default_format);
    let rel = match &req.name {
        Some(name) => {
            let (stem, ext) = match name.rsplit_once('.') {
                Some((stem, ext)) if !stem.is_empty() && !ext.contains(['/', '\\']) => {
                    (stem, Some(ext))
                }
                _ => (name.as_str(), None),
            };
            match ext {
                Some(ext) => match ScreenshotFormat::from_extension(ext) {
                    Some(f) => {
                        format = f;
                        format!("{SCREENSHOT_DIR}/{stem}.{}", f.extension())
                    }
                    None => format!("{SCREENSHOT_DIR}/{stem}.{}", format.extension()),
                },
                None => format!("{SCREENSHOT_DIR}/{name}.{}", format.extension()),
            }
        }
        None => {
            let dir = game_dir.join(SCREENSHOT_DIR);
            let n = next_free_shot(&dir, format.extension(), *next_number)?;
            *next_number = n + 1;
            format!("{SCREENSHOT_DIR}/{}", shot_filename(n, format.extension()))
        }
    };
    etgold_vfs::normalize_vfs_path(&rel).ok()?;
    Some((rel, format))
}

/// Encodes `image` to `path` (TGA / JPEG at `quality` / PNG, or a 128×128 levelshot).
pub fn write_image(
    image: &DynamicImage,
    path: &Path,
    format: ScreenshotFormat,
    quality: u8,
    levelshot: bool,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut rgb = image.to_rgb8();
    if levelshot {
        rgb = image::imageops::resize(&rgb, 128, 128, image::imageops::FilterType::Triangle);
    }
    let result = match format {
        ScreenshotFormat::Jpeg => {
            let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
            let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                BufWriter::new(file),
                quality.clamp(1, 100),
            );
            rgb.write_with_encoder(encoder)
        }
        ScreenshotFormat::Tga => rgb.save_with_format(path, ImageFormat::Tga),
        ScreenshotFormat::Png => rgb.save_with_format(path, ImageFormat::Png),
    };
    result.map_err(|e| e.to_string())
}

/// Whether `cg_autoAction` asks for a screenshot at intermission.
#[must_use]
pub fn intermission_autoscreenshot(cvars: &CvarRegistry) -> bool {
    cvars.get_i32("cg_autoAction").unwrap_or(0) & AA_SCREENSHOT != 0
}

/// End-of-level autoaction latch (`cg.latchAutoActions` in `CG_DrawIntermission`).
///
/// Call [`Self::update`] every frame with whether intermission is showing; it returns a
/// request once, [`AUTOSCREENSHOT_DELAY_SECS`] after intermission begins, when
/// `cg_autoAction & 2` is set. Write the returned request as a [`ScreenshotRequest`] message.
#[derive(Debug, Clone, Default)]
pub struct IntermissionAutoAction {
    latched: bool,
    due: Option<f64>,
}

impl IntermissionAutoAction {
    /// Advances the latch; `now` is in seconds, `map` names the screenshot.
    pub fn update(
        &mut self,
        intermission: bool,
        now: f64,
        cvars: &CvarRegistry,
        map: &str,
    ) -> Option<ScreenshotRequest> {
        if !intermission {
            self.latched = false;
            self.due = None;
            return None;
        }
        if !self.latched {
            self.latched = true;
            if intermission_autoscreenshot(cvars) {
                self.due = Some(now + AUTOSCREENSHOT_DELAY_SECS);
            }
        }
        if self.due.is_some_and(|due| now >= due) {
            self.due = None;
            return Some(ScreenshotRequest::auto_for(map, unix_now(), cvars));
        }
        None
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Next screenshot number and results reported back by the encoder threads.
#[derive(Resource, Debug, Default)]
pub struct ScreenshotState {
    next_number: u32,
    finished: Arc<Mutex<Vec<String>>>,
    has_finished: Arc<AtomicBool>,
}

/// Bevy plugin for the screenshot commands and [`ScreenshotRequest`].
pub struct EtScreenshotPlugin;

impl Plugin for EtScreenshotPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<ScreenshotState>()
            .add_message::<ScreenshotRequest>()
            .add_systems(Startup, register_screenshot_cvars_system)
            .add_systems(
                Update,
                (
                    screenshot_command_system.after(CmdSystems::Execute),
                    capture_screenshot_system,
                    report_screenshot_system,
                )
                    .chain(),
            );
    }
}

fn register_screenshot_cvars_system(mut cvars: ResMut<CvarStore>) {
    let reg = &mut cvars.0;
    let _ = reg.register("r_screenshotFormat", "2", CvarFlags::ARCHIVE_ND);
    let quality = DEFAULT_JPEG_QUALITY.to_string();
    let _ = reg.register("r_screenshotJpegQuality", &quality, CvarFlags::ARCHIVE_ND);
    // W:ET 2.60b `cg_useScreenshotJPEG` (autoscreenshots as JPEG). `cg_autoAction` and
    // `cg_autoFolders` are registered once, by `net_features`.
    let _ = reg.register("cg_useScreenshotJPEG", "0", CvarFlags::ARCHIVE);
}

fn current_map(loaded: &LoadedMapAssets) -> String {
    loaded
        .map_name
        .as_deref()
        .map(|m| {
            m.rsplit('/')
                .next()
                .unwrap_or(m)
                .trim_end_matches(".bsp")
                .to_owned()
        })
        .unwrap_or_default()
}

fn screenshot_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    loaded: Res<LoadedMapAssets>,
    cvars: Res<CvarStore>,
    mut requests: MessageWriter<ScreenshotRequest>,
) {
    for ev in local.read() {
        match ev.name().as_str() {
            "screenshot" | "screenshotjpeg" | "screenshotpng" => {
                requests.write(ScreenshotRequest::from_command(&ev.0));
            }
            "autoscreenshot" => {
                requests.write(ScreenshotRequest::auto_for(
                    &current_map(&loaded),
                    unix_now(),
                    &cvars.0,
                ));
            }
            _ => {}
        }
    }
}

fn capture_screenshot_system(
    mut commands: Commands,
    mut requests: MessageReader<ScreenshotRequest>,
    cvars: Res<CvarStore>,
    loaded: Res<LoadedMapAssets>,
    mut state: ResMut<ScreenshotState>,
    mut console: ResMut<ConsoleState>,
) {
    for req in requests.read() {
        let Some(game_dir) = home_game_dir(&cvars.0) else {
            console.push_line("^1ScreenShot: fs_homepath is not set");
            continue;
        };
        let format = cvars
            .0
            .get_i32("r_screenshotFormat")
            .and_then(ScreenshotFormat::from_cvar)
            .unwrap_or(ScreenshotFormat::Png);
        let quality = cvars
            .0
            .get_i32("r_screenshotJpegQuality")
            .map_or(DEFAULT_JPEG_QUALITY, |q| {
                u8::try_from(q.clamp(1, 100)).unwrap_or(90)
            });
        let map = current_map(&loaded);
        let mut next = state.next_number;
        let Some((rel, format)) = resolve_target(&game_dir, req, format, &map, &mut next) else {
            console.push_line("^1ScreenShot: Couldn't create a file");
            continue;
        };
        state.next_number = next;

        let path = game_dir.join(&rel);
        let finished = Arc::clone(&state.finished);
        let has_finished = Arc::clone(&state.has_finished);
        let silent = req.silent;
        let levelshot = req.levelshot;
        commands.spawn(Screenshot::primary_window()).observe(
            move |mut captured: On<ScreenshotCaptured>| {
                // Move the readback out instead of cloning the whole framebuffer.
                let image =
                    std::mem::replace(&mut captured.event_mut().image, Image::default_uninit());
                let path = path.clone();
                let rel = rel.clone();
                let finished = Arc::clone(&finished);
                let has_finished = Arc::clone(&has_finished);
                // Encode off the main thread so the capture costs at most one frame.
                std::thread::spawn(move || {
                    let result = image
                        .try_into_dynamic()
                        .map_err(|e| e.to_string())
                        .and_then(|img| write_image(&img, &path, format, quality, levelshot));
                    let line = match result {
                        Ok(()) if silent => return,
                        Ok(()) => format!("Wrote {rel}"),
                        Err(err) => format!("^1ScreenShot: couldn't write {rel}: {err}"),
                    };
                    if let Ok(mut lines) = finished.lock() {
                        lines.push(line);
                        has_finished.store(true, Ordering::Release);
                    }
                });
            },
        );
    }
}

fn report_screenshot_system(state: Res<ScreenshotState>, mut console: ResMut<ConsoleState>) {
    if !state.has_finished.swap(false, Ordering::AcqRel) {
        return;
    }
    let lines: Vec<String> = match state.finished.lock() {
        Ok(mut lines) if !lines.is_empty() => lines.drain(..).collect(),
        _ => return,
    };
    for line in lines {
        console.push_line(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_game_dir(label: &str) -> PathBuf {
        let name = format!("etgold-shot-{label}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(SCREENSHOT_DIR)).unwrap();
        dir
    }

    #[test]
    fn crowded_screenshot_folders_are_listed_once() {
        let game = temp_game_dir("crowded");
        let shots = game.join(SCREENSHOT_DIR);
        for n in 0..300 {
            std::fs::write(shots.join(shot_filename(n, "jpg")), b"x").unwrap();
        }
        std::fs::write(shots.join("shot0301.jpg"), b"x").unwrap();
        std::fs::write(shots.join("SHOT0302.JPG"), b"x").unwrap();
        std::fs::write(shots.join("shot0303.jpg.bak"), b"x").unwrap();
        std::fs::write(shots.join("myshot.jpg"), b"x").unwrap();
        // One `read_dir` finds the first gap (and honours other-case names) ...
        assert_eq!(next_free_shot(&shots, "jpg", 0), Some(300));
        assert_eq!(next_free_shot(&shots, "jpg", 301), Some(303));
        assert_eq!(next_free_shot(&shots, "png", 0), Some(0));
        // ... and the cached next number costs a single `stat()` afterwards.
        let request = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshotJPEG"));
        let mut next = 0;
        let first = resolve_target(&game, &request, ScreenshotFormat::Png, "", &mut next);
        assert_eq!(first.unwrap().0, "screenshots/shot0300.jpg");
        assert_eq!(next, 301);
        std::fs::write(shots.join("shot0300.jpg"), b"x").unwrap();
        let second = resolve_target(&game, &request, ScreenshotFormat::Png, "", &mut next);
        assert_eq!(second.unwrap().0, "screenshots/shot0303.jpg");
        assert_eq!(next_free_shot(&shots, "jpg", 304), Some(304));
        assert_eq!(next_free_shot(&shots, "jpg", MAX_SHOT_NUMBER + 1), None);

        assert_eq!(shot_number("Shot0042.TGA", "tga"), Some(42));
        assert_eq!(shot_number("shot0042.tga", "jpg"), None);
        assert_eq!(shot_number("shot42.tga", "tga"), None);
        assert_eq!(shot_number("shot00x2.tga", "tga"), None);
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn numbered_names_skip_existing_files() {
        assert_eq!(shot_filename(0, "jpg"), "shot0000.jpg");
        assert_eq!(shot_filename(42, "tga"), "shot0042.tga");
        assert_eq!(shot_filename(123_456, "png"), "shot9999.png");

        let game = temp_game_dir("numbered");
        let shots = game.join(SCREENSHOT_DIR);
        std::fs::write(shots.join("shot0000.jpg"), b"x").unwrap();
        std::fs::write(shots.join("shot0001.jpg"), b"x").unwrap();
        std::fs::write(shots.join("shot0002.png"), b"x").unwrap();
        assert_eq!(next_free_shot(&shots, "jpg", 0), Some(2));
        assert_eq!(next_free_shot(&shots, "png", 0), Some(0));

        let jpeg = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshotJPEG"));
        assert_eq!(jpeg.format, Some(ScreenshotFormat::Jpeg));
        let mut next = 0;
        let target = resolve_target(&game, &jpeg, ScreenshotFormat::Png, "oasis", &mut next);
        assert_eq!(
            target,
            Some((
                "screenshots/shot0002.jpg".to_owned(),
                ScreenshotFormat::Jpeg
            ))
        );
        // The counter moves on even before the encoder has written the file.
        let target = resolve_target(&game, &jpeg, ScreenshotFormat::Png, "oasis", &mut next);
        assert_eq!(target.unwrap().0, "screenshots/shot0003.jpg");

        // `r_screenshotFormat` decides for plain `screenshot`.
        let plain = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshot silent"));
        assert!(plain.silent && plain.name.is_none());
        let mut next = 0;
        let target = resolve_target(&game, &plain, ScreenshotFormat::Tga, "", &mut next).unwrap();
        assert_eq!(
            target,
            ("screenshots/shot0000.tga".to_owned(), ScreenshotFormat::Tga)
        );
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn custom_names_levelshots_and_formats() {
        let game = Path::new("/nonexistent");
        let mut next = 0;
        let named = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshot mine.jpeg"));
        assert_eq!(
            resolve_target(game, &named, ScreenshotFormat::Png, "", &mut next),
            Some(("screenshots/mine.jpg".to_owned(), ScreenshotFormat::Jpeg))
        );
        let named = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshotPNG fight"));
        assert_eq!(
            resolve_target(game, &named, ScreenshotFormat::Tga, "", &mut next)
                .unwrap()
                .0,
            "screenshots/fight.png"
        );
        let evil = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshot ../../x"));
        assert_eq!(
            resolve_target(game, &evil, ScreenshotFormat::Png, "", &mut next),
            None
        );
        let level = ScreenshotRequest::from_command(&CmdArgs::tokenize("screenshot levelshot"));
        assert_eq!(
            resolve_target(game, &level, ScreenshotFormat::Png, "oasis", &mut next),
            Some(("levelshots/oasis.tga".to_owned(), ScreenshotFormat::Tga))
        );
        assert_eq!(ScreenshotFormat::from_cvar(1), Some(ScreenshotFormat::Jpeg));
        assert_eq!(ScreenshotFormat::from_cvar(7), None);
        assert_eq!(autoscreenshot_name("oasis", 0), "1970-01-01-000000-oasis");
        assert_eq!(
            autoscreenshot_name("radar", 1_764_067_445),
            "2025-11-25-104405-radar"
        );
    }

    #[test]
    fn jpeg_written_at_quality() {
        let game = temp_game_dir("jpeg");
        let img = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(64, 48, |x, y| {
            image::Rgba([(x * 4) as u8, (y * 5) as u8, 128, 255])
        }));
        let low = game.join("screenshots/low.jpg");
        let high = game.join("screenshots/high.jpg");
        write_image(&img, &low, ScreenshotFormat::Jpeg, 10, false).unwrap();
        write_image(&img, &high, ScreenshotFormat::Jpeg, 100, false).unwrap();
        let size = |p: &Path| std::fs::metadata(p).unwrap().len();
        assert!(size(&low) < size(&high), "quality changes the encoding");
        assert_eq!(image::open(&high).unwrap().width(), 64);

        let level = game.join("levelshots/oasis.tga");
        write_image(&img, &level, ScreenshotFormat::Tga, 90, true).unwrap();
        let decoded = image::open(&level).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (128, 128));
        let _ = std::fs::remove_dir_all(&game);
    }

    #[test]
    fn autoscreenshot_honours_auto_folders_and_use_screenshot_jpeg() {
        let mut cvars = CvarRegistry::new();
        let plain = ScreenshotRequest::auto_for("radar", 1_764_067_445, &cvars);
        assert_eq!(plain.name.as_deref(), Some("2025-11-25-104405-radar"));
        assert_eq!(plain.format, None);

        cvars
            .register("cg_autoFolders", "1", CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register("cg_useScreenshotJPEG", "1", CvarFlags::ARCHIVE)
            .unwrap();
        let req = ScreenshotRequest::auto_for("radar", 1_764_067_445, &cvars);
        assert_eq!(req.name.as_deref(), Some("2025-11/2025-11-25-104405-radar"));
        assert_eq!(req.format, Some(ScreenshotFormat::Jpeg));
        let game = temp_game_dir("autofolders");
        let mut next = 0;
        let (rel, format) =
            resolve_target(&game, &req, ScreenshotFormat::Png, "radar", &mut next).unwrap();
        assert_eq!(rel, "screenshots/2025-11/2025-11-25-104405-radar.jpg");
        assert_eq!(format, ScreenshotFormat::Jpeg);
        let _ = std::fs::remove_dir_all(&game);

        // The intermission latch uses the same naming.
        cvars
            .register("cg_autoAction", "2", CvarFlags::ARCHIVE)
            .unwrap();
        let mut latch = IntermissionAutoAction::default();
        assert!(latch.update(true, 0.0, &cvars, "radar").is_none());
        let shot = latch.update(true, 5.0, &cvars, "radar").unwrap();
        assert!(shot.name.unwrap().contains("/"));
        assert_eq!(shot.format, Some(ScreenshotFormat::Jpeg));
    }

    #[test]
    fn autoscreenshot_fires_once_per_intermission() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register("cg_autoAction", "0", CvarFlags::ARCHIVE)
            .unwrap();
        let mut latch = IntermissionAutoAction::default();
        assert!(latch.update(true, 10.0, &cvars, "oasis").is_none());
        assert!(
            latch.update(true, 12.0, &cvars, "oasis").is_none(),
            "bit 2 not set"
        );
        latch.update(false, 13.0, &cvars, "oasis");

        cvars.set("cg_autoAction", "2").unwrap();
        assert!(intermission_autoscreenshot(&cvars));
        assert!(latch.update(false, 20.0, &cvars, "oasis").is_none());
        assert!(latch.update(true, 20.0, &cvars, "oasis").is_none());
        assert!(
            latch.update(true, 20.5, &cvars, "oasis").is_none(),
            "scoreboard first"
        );
        let req = latch.update(true, 21.0, &cvars, "oasis").unwrap();
        assert!(req.name.unwrap().ends_with("-oasis"));
        assert!(
            latch.update(true, 30.0, &cvars, "oasis").is_none(),
            "only once"
        );
        latch.update(false, 40.0, &cvars, "oasis");
        latch.update(true, 50.0, &cvars, "oasis");
        assert!(
            latch.update(true, 51.0, &cvars, "oasis").is_some(),
            "next intermission"
        );
    }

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
        assert!(ScreenshotScreen::Hud.is_ingame());
        assert!(ScreenshotScreen::Debrief.is_ingame());
        assert!(!ScreenshotScreen::Main.is_ingame());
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
        assert!((s.p50_fps - 20.0).abs() < 1e-6);
        let json = s.to_json("enhanced", Some("oasis"), Some("match.dm_84"));
        assert!(json.contains("\"preset\": \"enhanced\""));
        assert!(json.contains("\"p99_fps\":"));
    }
}
