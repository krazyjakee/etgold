//! Visual regression & classic-preset A/B helper (#112, #132). Manual / GPU-required workflow
//! driven by `scripts/visual_ab/capture_classic_ab.sh` and `scripts/visual_ab/capture_ui_and_maps.sh`;
//! this tool itself is headless.
//!
//! ```text
//! # Canonical viewpoints from the stock BSPs (intermission camera + a team spawn per map):
//! cargo run -p etgold-client-lib --example ab_diff -- viewpoints [--et-dir DIR] [--maps a,b] [--per-map N] [--neutral-spectator]
//!   -> TSV: label  map  x,y,z  lx,ly,lz  pitch  yaw
//!
//! # Compare captures (manifest TSV: label  etgold_image  etl_image):
//! cargo run -p etgold-client-lib --example ab_diff -- diff MANIFEST --out DIR [--max-mae N] [--thumb W]
//!   -> DIR/report.tsv and DIR/contact_sheet.png (rows: etgold | etl.x86_64 | 4x diff heatmap)
//!
//! # Automated visual & layout assertions (#132):
//! cargo run -p etgold-client-lib --example ab_diff -- assert-not-blank PNG [--max-clear-frac 0.80]
//! cargo run -p etgold-client-lib --example ab_diff -- assert-diff PNG_A PNG_B [--min-mae 0.5]
//! cargo run -p etgold-client-lib --example ab_diff -- assert-logo-aspect META.json [--tolerance 0.05]
//! cargo run -p etgold-client-lib --example ab_diff -- contact-sheet OUT.png [--cols N] [--thumb W] LABEL=PATH...
//!
//! # Visual Lab sign-off helpers (`scripts/visual_ab/capture_visual_lab.sh`, #187-#202):
//! cargo run -p etgold-client-lib --example ab_diff -- surface-view --map M --match water[,..] --label L
//!   [--et-dir DIR] [--underwater]   -> one viewpoint TSV line looking at the largest matching surface
//! cargo run -p etgold-client-lib --example ab_diff -- pbr-sidecar-fixture --out DIR [--maps a,b] [--per-map N]
//!   [--et-dir DIR]   -> procedural CC0 `*_n.png` sidecars for each map's most-used textures
//! # `diff ... --label-rows` stamps each row with its label and MAE.
//! ```
//!
//! Metrics per pair (reference resized to the etgold capture): mean absolute error and RMSE over
//! RGB (0-255), PSNR, mean-luma ratio (lightmap / overbright regressions), and the MAE against a
//! horizontally / vertically flipped reference, which flags mirrored axes or upside-down skies.

mod checks;
mod contact_sheet;
mod metrics;
mod viewpoints;

use std::path::Path;
use std::process::ExitCode;

use image::RgbImage;

pub(crate) const DEFAULT_MAPS: &[&str] = &[
    "oasis", "goldrush", "radar", "fueldump", "battery", "railgun",
];
/// ETGold's startup `ClearColor` (`BG_DARK` `#131712`) in 8-bit sRGB.
pub(crate) const CLEAR_COLOR_RGB: [u8; 3] = [0x13, 0x17, 0x12];
/// Per-channel tolerance around [`CLEAR_COLOR_RGB`] to accommodate GPU rounding/gamma.
pub(crate) const CLEAR_COLOR_TOLERANCE: i16 = 12;

pub(crate) fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  \
         ab_diff viewpoints [--et-dir DIR] [--maps a,b,..] [--per-map N] [--neutral-spectator]\n  \
         ab_diff diff MANIFEST.tsv --out DIR [--max-mae N] [--thumb WIDTH]\n  \
         ab_diff assert-not-blank PNG [--max-clear-frac 0.80]\n  \
         ab_diff assert-diff PNG_A PNG_B [--min-mae 0.5]\n  \
         ab_diff assert-logo-aspect META.json [--tolerance 0.05]\n  \
         ab_diff contact-sheet OUT.png [--cols N] [--thumb W] LABEL=PATH...\n  \
         ab_diff surface-view --map M --match a,b --label L [--et-dir DIR] [--underwater]\n  \
         ab_diff pbr-sidecar-fixture --out DIR [--maps a,b] [--per-map N] [--et-dir DIR]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("viewpoints") => viewpoints::viewpoints(&args[1..]),
        Some("diff") => metrics::diff(&args[1..]),
        Some("assert-not-blank") => checks::assert_not_blank_cmd(&args[1..]),
        Some("assert-diff") => checks::assert_diff_cmd(&args[1..]),
        Some("assert-logo-aspect") => checks::assert_logo_aspect_cmd(&args[1..]),
        Some("contact-sheet") => contact_sheet::contact_sheet_cmd(&args[1..]),
        Some("surface-view") => viewpoints::surface_view_cmd(&args[1..]),
        Some("pbr-sidecar-fixture") => viewpoints::pbr_sidecar_fixture_cmd(&args[1..]),
        _ => usage(),
    }
}

pub(crate) fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub(crate) fn load_rgb(path: &Path) -> Result<RgbImage, String> {
    image::open(path)
        .map(|i| i.to_rgb8())
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use image::{Rgb, RgbImage};

    use super::CLEAR_COLOR_RGB;
    use super::checks::{check_diff, check_logo_aspect_json, check_not_blank};
    use super::contact_sheet::build_contact_sheet;

    #[test]
    fn assert_not_blank_rejects_clear_color_and_solid_frames() {
        let clear_img = RgbImage::from_pixel(64, 36, Rgb(CLEAR_COLOR_RGB));
        assert!(check_not_blank(&clear_img, 0.80).is_err());

        let black_img = RgbImage::from_pixel(64, 36, Rgb([0, 0, 0]));
        assert!(check_not_blank(&black_img, 0.80).is_err());

        let rich_img = RgbImage::from_fn(64, 36, |x, y| {
            Rgb([(x * 4) as u8, (y * 7) as u8, ((x + y) * 3) as u8])
        });
        let stats = check_not_blank(&rich_img, 0.80).expect("rich image should pass");
        assert!(stats.clear_frac < 0.1);
        assert!(stats.dominant_frac < 0.1);
    }

    #[test]
    fn assert_diff_catches_static_frames_and_passes_animated_frames() {
        let frame_a = RgbImage::from_fn(32, 32, |x, y| Rgb([(x * 8) as u8, (y * 8) as u8, 90]));
        let frame_b =
            RgbImage::from_fn(32, 32, |x, y| Rgb([((x + 4) * 8) as u8, (y * 8) as u8, 90]));
        assert!(check_diff(&frame_a, &frame_a, 0.5).is_err());
        let (mae, _) = check_diff(&frame_a, &frame_b, 0.5).expect("animated frames should differ");
        assert!(mae > 5.0);
    }

    #[test]
    fn assert_logo_aspect_catches_horizontal_squash() {
        let ok_meta = r#"{
  "screen": "main",
  "logo": {
    "path": "ui/assets/et_logo_huge",
    "texture_width": 1024,
    "texture_height": 512,
    "texture_aspect": 2.000000,
    "rect_x": 400.0,
    "rect_y": 200.0,
    "rect_w": 600.0,
    "rect_h": 300.0,
    "rendered_aspect": 2.000000
  }
}"#;
        assert!(check_logo_aspect_json(ok_meta, 0.05).is_ok());

        let squashed_meta = r#"{
  "screen": "main",
  "logo": {
    "path": "ui/assets/et_logo_huge",
    "texture_width": 1024,
    "texture_height": 512,
    "texture_aspect": 2.000000,
    "rect_x": 500.0,
    "rect_y": 200.0,
    "rect_w": 300.0,
    "rect_h": 300.0,
    "rendered_aspect": 1.000000
  }
}"#;
        assert!(check_logo_aspect_json(squashed_meta, 0.05).is_err());
        assert!(check_logo_aspect_json(r#"{"logo": null}"#, 0.05).is_err());
    }

    #[test]
    fn contact_sheet_composites_labeled_grid() {
        let a = RgbImage::from_pixel(160, 90, Rgb([180, 60, 40]));
        let b = RgbImage::from_pixel(256, 108, Rgb([40, 140, 200]));
        let sheet = build_contact_sheet(
            &[
                ("MAIN_1280X720".to_owned(), a),
                ("MAIN_2560X1080".to_owned(), b),
            ],
            2,
            120,
        );
        assert!(sheet.width() > 240);
        assert!(sheet.height() > 80);
    }
}
