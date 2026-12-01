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
