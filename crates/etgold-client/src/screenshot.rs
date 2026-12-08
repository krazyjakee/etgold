//! In-game screenshots, after ET:Legacy `src/renderer/tr_init.c` (`R_ScreenShot_f`,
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

mod automation;

pub use automation::{
    BenchmarkRecorder, BenchmarkReportV2Extra, BenchmarkSummary, LogoLayoutMeta, ScreenshotMeta,
    ScreenshotScreen, current_peak_rss_mib, json_escape, write_json_string,
};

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
        let rel = format!("{LEVELSHOT_DIR}/{map}.tga");
        etgold_vfs::normalize_vfs_path(&rel).ok()?;
        return Some((rel, ScreenshotFormat::Tga));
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
            m.rsplit(['/', '\\'])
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
mod tests;
