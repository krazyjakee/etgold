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

use std::io::BufWriter;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bevy::prelude::*;
use bevy::render::view::window::screenshot::{Screenshot, ScreenshotCaptured};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use image::{DynamicImage, ImageFormat};

use crate::cmd::{CmdSystems, LocalCommandEvent, home_game_dir};
use crate::render::LoadedMapAssets;
use crate::ui::{ConsoleState, CvarStore};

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
}

/// `R_ScreenshotFilename`: `shotNNNN.<ext>`.
#[must_use]
pub fn shot_filename(number: u32, ext: &str) -> String {
    format!("shot{:04}.{ext}", number.min(MAX_SHOT_NUMBER))
}

/// The first `n >= start` whose `shotNNNN.<ext>` does not exist in `dir`.
#[must_use]
pub fn next_free_shot(dir: &Path, ext: &str, start: u32) -> Option<u32> {
    (start..=MAX_SHOT_NUMBER).find(|&n| !dir.join(shot_filename(n, ext)).exists())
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
            return Some(ScreenshotRequest::auto(map, unix_now()));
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
    let _ = reg.register("cg_autoAction", "0", CvarFlags::ARCHIVE);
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
    mut requests: MessageWriter<ScreenshotRequest>,
) {
    for ev in local.read() {
        match ev.name().as_str() {
            "screenshot" | "screenshotjpeg" | "screenshotpng" => {
                requests.write(ScreenshotRequest::from_command(&ev.0));
            }
            "autoscreenshot" => {
                requests.write(ScreenshotRequest::auto(&current_map(&loaded), unix_now()));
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
        let silent = req.silent;
        let levelshot = req.levelshot;
        commands.spawn(Screenshot::primary_window()).observe(
            move |captured: On<ScreenshotCaptured>| {
                let image = captured.image.clone();
                let path = path.clone();
                let rel = rel.clone();
                let finished = Arc::clone(&finished);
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
                    }
                });
            },
        );
    }
}

fn report_screenshot_system(state: Res<ScreenshotState>, mut console: ResMut<ConsoleState>) {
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
}
