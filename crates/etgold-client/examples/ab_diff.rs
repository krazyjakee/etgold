//! Visual regression & classic-preset A/B helper (#112, #132). Manual / GPU-required workflow
//! driven by `scripts/visual_ab/capture_classic_ab.sh` and `scripts/visual_ab/capture_ui_and_maps.sh`;
//! this tool itself is headless.
//!
//! ```text
//! # Canonical viewpoints from the stock BSPs (intermission camera + a team spawn per map):
//! cargo run -p etgold-client --example ab_diff -- viewpoints [--et-dir DIR] [--maps a,b] [--per-map N]
//!   -> TSV: label  map  x,y,z  lx,ly,lz  pitch  yaw
//!
//! # Compare captures (manifest TSV: label  etgold_image  etl_image):
//! cargo run -p etgold-client --example ab_diff -- diff MANIFEST --out DIR [--max-mae N] [--thumb W]
//!   -> DIR/report.tsv and DIR/contact_sheet.png (rows: etgold | etl.x86_64 | 4x diff heatmap)
//!
//! # Automated visual & layout assertions (#132):
//! cargo run -p etgold-client --example ab_diff -- assert-not-blank PNG [--max-clear-frac 0.80]
//! cargo run -p etgold-client --example ab_diff -- assert-diff PNG_A PNG_B [--min-mae 0.5]
//! cargo run -p etgold-client --example ab_diff -- assert-logo-aspect META.json [--tolerance 0.05]
//! cargo run -p etgold-client --example ab_diff -- contact-sheet OUT.png [--cols N] [--thumb W] LABEL=PATH...
//! ```
//!
//! Metrics per pair (reference resized to the etgold capture): mean absolute error and RMSE over
//! RGB (0-255), PSNR, mean-luma ratio (lightmap / overbright regressions), and the MAE against a
//! horizontally / vertically flipped reference, which flags mirrored axes or upside-down skies.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use etgold_bsp::{BspEntity, BspMap};
use etgold_vfs::{Vfs, VfsConfig};
use glam::Vec3;
use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};

const DEFAULT_MAPS: &[&str] = &["oasis", "goldrush", "radar", "fueldump", "battery"];
/// ETGold's startup `ClearColor` (`BG_DARK` `#131712`) in 8-bit sRGB.
const CLEAR_COLOR_RGB: [u8; 3] = [0x13, 0x17, 0x12];
/// Per-channel tolerance around [`CLEAR_COLOR_RGB`] to accommodate GPU rounding/gamma.
const CLEAR_COLOR_TOLERANCE: i16 = 12;

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  \
         ab_diff viewpoints [--et-dir DIR] [--maps a,b,..] [--per-map N]\n  \
         ab_diff diff MANIFEST.tsv --out DIR [--max-mae N] [--thumb WIDTH]\n  \
         ab_diff assert-not-blank PNG [--max-clear-frac 0.80]\n  \
         ab_diff assert-diff PNG_A PNG_B [--min-mae 0.5]\n  \
         ab_diff assert-logo-aspect META.json [--tolerance 0.05]\n  \
         ab_diff contact-sheet OUT.png [--cols N] [--thumb W] LABEL=PATH..."
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("viewpoints") => viewpoints(&args[1..]),
        Some("diff") => diff(&args[1..]),
        Some("assert-not-blank") => assert_not_blank_cmd(&args[1..]),
        Some("assert-diff") => assert_diff_cmd(&args[1..]),
        Some("assert-logo-aspect") => assert_logo_aspect_cmd(&args[1..]),
        Some("contact-sheet") => contact_sheet_cmd(&args[1..]),
        _ => usage(),
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Quake angles (pitch down-positive, yaw) -> forward vector.
fn forward(pitch: f32, yaw: f32) -> Vec3 {
    let (p, y) = (pitch.to_radians(), yaw.to_radians());
    Vec3::new(p.cos() * y.cos(), p.cos() * y.sin(), -p.sin())
}

fn entity_angles(e: &BspEntity) -> (f32, f32) {
    if let Some(a) = e.get_vec3("angles") {
        return (a.x, a.y);
    }
    (0.0, e.get_f32("angle").unwrap_or(0.0))
}

fn viewpoints(args: &[String]) -> ExitCode {
    let et_dir = flag(args, "--et-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("ETGOLD_ET_DIR").map_or_else(
                |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
                PathBuf::from,
            )
        });
    let maps: Vec<String> = flag(args, "--maps").map_or_else(
        || DEFAULT_MAPS.iter().map(|m| (*m).to_owned()).collect(),
        |m| m.split(',').map(str::to_owned).collect(),
    );
    let per_map: usize = flag(args, "--per-map")
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let vfs = match Vfs::mount(VfsConfig::new(&et_dir, &et_dir, "etmain")) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("mount {}: {e}", et_dir.display());
            return ExitCode::from(2);
        }
    };
    let mut failed = false;
    for map in &maps {
        let bsp = match BspMap::load_from_vfs(&vfs, map) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{map}: {e}");
                failed = true;
                continue;
            }
        };
        let mut views: Vec<(String, Vec3, f32, f32)> = Vec::new();
        for e in &bsp.entities {
            if e.classname() != Some("info_player_intermission") {
                continue;
            }
            let Some(origin) = e.origin() else { continue };
            let target = e
                .get("target")
                .and_then(|t| bsp.entities.iter().find(|o| o.get("targetname") == Some(t)))
                .and_then(BspEntity::origin);
            let (pitch, yaw) = match target {
                Some(t) => {
                    let d = t - origin;
                    let yaw = d.y.atan2(d.x).to_degrees();
                    let pitch = -d.z.atan2(d.truncate().length()).to_degrees();
                    (pitch, yaw)
                }
                None => entity_angles(e),
            };
            views.push(("intermission".to_owned(), origin, pitch, yaw));
            break;
        }
        for class in [
            "team_CTF_redplayer",
            "team_CTF_blueplayer",
            "info_player_deathmatch",
        ] {
            if let Some(e) = bsp.entities.iter().find(|e| e.classname() == Some(class))
                && let Some(origin) = e.origin()
            {
                let (_, yaw) = entity_angles(e);
                views.push((class.to_owned(), origin + Vec3::Z * 40.0, 0.0, yaw));
            }
        }
        for (i, (kind, pos, pitch, yaw)) in views.into_iter().take(per_map).enumerate() {
            let look = pos + forward(pitch, yaw) * 256.0;
            println!(
                "{map}_{i}_{kind}\t{map}\t{:.1},{:.1},{:.1}\t{:.1},{:.1},{:.1}\t{pitch:.1}\t{yaw:.1}",
                pos.x, pos.y, pos.z, look.x, look.y, look.z
            );
        }
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

struct Metrics {
    mae: f64,
    rmse: f64,
    psnr: f64,
    luma_ratio: f64,
    mirror_mae: f64,
    vflip_mae: f64,
}

fn mae_rmse(a: &RgbImage, b: &RgbImage) -> (f64, f64) {
    let (mut abs, mut sq, mut n) = (0f64, 0f64, 0f64);
    for (pa, pb) in a.pixels().zip(b.pixels()) {
        for c in 0..3 {
            let d = f64::from(pa[c]) - f64::from(pb[c]);
            abs += d.abs();
            sq += d * d;
            n += 1.0;
        }
    }
    if n == 0.0 {
        return (0.0, 0.0);
    }
    (abs / n, (sq / n).sqrt())
}

fn luma(p: &Rgb<u8>) -> f64 {
    0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2])
}

fn mean_luma(img: &RgbImage) -> f64 {
    let n = f64::from(img.width() * img.height()).max(1.0);
    img.pixels().map(luma).sum::<f64>() / n
}

fn metrics(a: &RgbImage, b: &RgbImage) -> Metrics {
    let (mae, rmse) = mae_rmse(a, b);
    let psnr = if rmse == 0.0 {
        f64::INFINITY
    } else {
        20.0 * (255.0 / rmse).log10()
    };
    let luma_ratio = mean_luma(a) / mean_luma(b).max(1e-6);
    let (mirror_mae, _) = mae_rmse(a, &imageops::flip_horizontal(b));
    let (vflip_mae, _) = mae_rmse(a, &imageops::flip_vertical(b));
    Metrics {
        mae,
        rmse,
        psnr,
        luma_ratio,
        mirror_mae,
        vflip_mae,
    }
}

fn heatmap(a: &RgbImage, b: &RgbImage) -> RgbImage {
    RgbImage::from_fn(a.width(), a.height(), |x, y| {
        let d = (luma(a.get_pixel(x, y)) - luma(b.get_pixel(x, y))).abs() * 4.0;
        let v = d.min(255.0) as u8;
        Rgb([v, v / 3, 0])
    })
}

fn load_rgb(path: &Path) -> Result<RgbImage, String> {
    image::open(path)
        .map(|i| i.to_rgb8())
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn diff(args: &[String]) -> ExitCode {
    let Some(manifest) = args.first().filter(|a| !a.starts_with("--")) else {
        return usage();
    };
    let Some(out_dir) = flag(args, "--out").map(PathBuf::from) else {
        return usage();
    };
    let max_mae: Option<f64> = flag(args, "--max-mae").and_then(|v| v.parse().ok());
    let thumb_w: u32 = flag(args, "--thumb")
        .and_then(|v| v.parse().ok())
        .unwrap_or(426);
    let text = match std::fs::read_to_string(manifest) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{manifest}: {e}");
            return ExitCode::from(2);
        }
    };
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        eprintln!("{}: {e}", out_dir.display());
        return ExitCode::from(2);
    }
    let mut report =
        String::from("row\tlabel\tmae\trmse\tpsnr\tluma_ratio\tmirror_mae\tvflip_mae\tflags\n");
    let mut rows: Vec<[RgbImage; 3]> = Vec::new();
    let mut failed = false;
    for line in text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
    {
        let cols: Vec<&str> = line.split('\t').collect();
        let [label, a_path, b_path] = cols.as_slice() else {
            eprintln!("bad manifest line (need label<TAB>etgold<TAB>etl): {line}");
            failed = true;
            continue;
        };
        let (a, b) = match (load_rgb(Path::new(a_path)), load_rgb(Path::new(b_path))) {
            (Ok(a), Ok(b)) => (a, b),
            (a, b) => {
                let why = [a.err(), b.err()]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join("; ");
                let _ = writeln!(report, "-\t{label}\t\t\t\t\t\t\tMISSING {why}");
                failed = true;
                continue;
            }
        };
        let b = imageops::resize(&b, a.width(), a.height(), FilterType::Triangle);
        let m = metrics(&a, &b);
        let mut flags = Vec::new();
        if m.mirror_mae < m.mae * 0.8 {
            flags.push("possible-mirrored-axis");
        }
        if m.vflip_mae < m.mae * 0.8 {
            flags.push("possible-upside-down");
        }
        if !(0.8..=1.25).contains(&m.luma_ratio) {
            flags.push("brightness");
        }
        if max_mae.is_some_and(|t| m.mae > t) {
            flags.push("mae-over-threshold");
            failed = true;
        }
        let _ = writeln!(
            report,
            "{}\t{label}\t{:.2}\t{:.2}\t{:.2}\t{:.3}\t{:.2}\t{:.2}\t{}",
            rows.len(),
            m.mae,
            m.rmse,
            m.psnr,
            m.luma_ratio,
            m.mirror_mae,
            m.vflip_mae,
            flags.join(",")
        );
        let h = (u64::from(thumb_w) * u64::from(a.height()) / u64::from(a.width().max(1))) as u32;
        let heat = heatmap(&a, &b);
        rows.push([
            imageops::resize(&a, thumb_w, h.max(1), FilterType::Triangle),
            imageops::resize(&b, thumb_w, h.max(1), FilterType::Triangle),
            imageops::resize(&heat, thumb_w, h.max(1), FilterType::Triangle),
        ]);
    }
    print!("{report}");
    let report_path = out_dir.join("report.tsv");
    if let Err(e) = std::fs::write(&report_path, &report) {
        eprintln!("{}: {e}", report_path.display());
        return ExitCode::from(2);
    }
    if !rows.is_empty() {
        let row_h: Vec<u32> = rows.iter().map(|r| r[0].height()).collect();
        let total_h = row_h.iter().sum::<u32>() + 4 * rows.len() as u32;
        let mut sheet = RgbImage::from_pixel(thumb_w * 3 + 8, total_h, Rgb([32, 32, 32]));
        let mut y = 0;
        for (row, h) in rows.iter().zip(&row_h) {
            for (col, img) in row.iter().enumerate() {
                imageops::replace(
                    &mut sheet,
                    img,
                    i64::from(col as u32 * (thumb_w + 4)),
                    i64::from(y),
                );
            }
            y += h + 4;
        }
        let sheet_path = out_dir.join("contact_sheet.png");
        if let Err(e) = sheet.save(&sheet_path) {
            eprintln!("{}: {e}", sheet_path.display());
            return ExitCode::from(2);
        }
        println!("contact sheet: {}", sheet_path.display());
    }
    if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Blank-frame metrics for `assert-not-blank`.
#[derive(Debug, Clone, Copy)]
struct BlankStats {
    clear_frac: f64,
    dominant_frac: f64,
}

fn analyze_blank(img: &RgbImage) -> BlankStats {
    let total = u64::from(img.width()) * u64::from(img.height());
    if total == 0 {
        return BlankStats {
            clear_frac: 1.0,
            dominant_frac: 1.0,
        };
    }
    let mut clear_pixels = 0u64;
    let mut buckets: HashMap<u32, u64> = HashMap::new();
    for p in img.pixels() {
        let near_clear = (i16::from(p[0]) - i16::from(CLEAR_COLOR_RGB[0])).abs()
            <= CLEAR_COLOR_TOLERANCE
            && (i16::from(p[1]) - i16::from(CLEAR_COLOR_RGB[1])).abs() <= CLEAR_COLOR_TOLERANCE
            && (i16::from(p[2]) - i16::from(CLEAR_COLOR_RGB[2])).abs() <= CLEAR_COLOR_TOLERANCE;
        if near_clear {
            clear_pixels += 1;
        }
        // 6-bit-per-channel quantization catches uniform/slightly-dithered solid frames.
        let key = (u32::from(p[0] >> 2) << 12) | (u32::from(p[1] >> 2) << 6) | u32::from(p[2] >> 2);
        *buckets.entry(key).or_default() += 1;
    }
    let max_bucket = buckets.values().copied().max().unwrap_or(0);
    BlankStats {
        clear_frac: clear_pixels as f64 / total as f64,
        dominant_frac: max_bucket as f64 / total as f64,
    }
}

fn check_not_blank(img: &RgbImage, max_clear_frac: f64) -> Result<BlankStats, String> {
    let stats = analyze_blank(img);
    if stats.clear_frac > max_clear_frac {
        return Err(format!(
            "clear-color fraction {:.3} exceeds max {:.3}",
            stats.clear_frac, max_clear_frac
        ));
    }
    if stats.dominant_frac > max_clear_frac {
        return Err(format!(
            "uniform-color fraction {:.3} exceeds max {:.3}",
            stats.dominant_frac, max_clear_frac
        ));
    }
    Ok(stats)
}

fn assert_not_blank_cmd(args: &[String]) -> ExitCode {
    let Some(path) = args.first().filter(|a| !a.starts_with("--")) else {
        return usage();
    };
    let max_clear_frac: f64 = flag(args, "--max-clear-frac")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.80);
    let img = match load_rgb(Path::new(path)) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("assert-not-blank: {e}");
            return ExitCode::from(2);
        }
    };
    match check_not_blank(&img, max_clear_frac) {
        Ok(stats) => {
            println!(
                "OK assert-not-blank {path}: clear={:.3} uniform={:.3} (max={max_clear_frac:.3})",
                stats.clear_frac, stats.dominant_frac
            );
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("FAIL assert-not-blank {path}: {msg}");
            ExitCode::from(1)
        }
    }
}

fn check_diff(a: &RgbImage, b: &RgbImage, min_mae: f64) -> Result<(f64, f64), String> {
    let resized;
    let b_cmp = if b.width() != a.width() || b.height() != a.height() {
        resized = imageops::resize(b, a.width(), a.height(), FilterType::Triangle);
        &resized
    } else {
        b
    };
    let (mae, rmse) = mae_rmse(a, b_cmp);
    if mae < min_mae {
        return Err(format!(
            "MAE {mae:.4} < min_mae {min_mae:.4} (frames appear static)"
        ));
    }
    Ok((mae, rmse))
}

fn assert_diff_cmd(args: &[String]) -> ExitCode {
    let positionals: Vec<&str> = args
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            if a.starts_with("--") || (i > 0 && args[i - 1].starts_with("--")) {
                None
            } else {
                Some(a.as_str())
            }
        })
        .collect();
    let [path_a, path_b] = positionals.as_slice() else {
        return usage();
    };
    let min_mae: f64 = flag(args, "--min-mae")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.5);
    let (a, b) = match (load_rgb(Path::new(path_a)), load_rgb(Path::new(path_b))) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("assert-diff: {e}");
            return ExitCode::from(2);
        }
    };
    match check_diff(&a, &b, min_mae) {
        Ok((mae, rmse)) => {
            println!(
                "OK assert-diff {path_a} vs {path_b}: mae={mae:.4} rmse={rmse:.4} (min={min_mae:.4})"
            );
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("FAIL assert-diff {path_a} vs {path_b}: {msg}");
            ExitCode::from(1)
        }
    }
}

/// Extracts a numeric JSON field value (`"key": 123.45`) from a JSON snippet.
fn json_f64_field(json: &str, key: &str) -> Option<f64> {
    let pat = format!("\"{key}\"");
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    let end = val
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(val.len());
    val[..end].parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Extracts a string JSON field value (`"key": "value"`) from a JSON snippet.
fn json_str_field(json: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\"");
    let idx = json.find(&pat)?;
    let rest = &json[idx + pat.len()..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    let after_open = val.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = after_open.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => return Some(out),
            '\\' => {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            }
            c => out.push(c),
        }
    }
    None
}

/// Extracts the `"logo": { ... }` object body from screenshot metadata JSON.
fn json_logo_object(json: &str) -> Option<&str> {
    let idx = json.find("\"logo\"")?;
    let rest = &json[idx + 6..];
    let colon = rest.find(':')?;
    let val = rest[colon + 1..].trim_start();
    if !val.starts_with('{') {
        return None;
    }
    let mut depth = 0i32;
    for (i, ch) in val.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&val[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn check_logo_aspect_json(json: &str, tolerance: f64) -> Result<String, String> {
    let Some(logo) = json_logo_object(json) else {
        return Err("missing or null \"logo\" object in metadata JSON".to_owned());
    };
    let path = json_str_field(logo, "path").unwrap_or_else(|| "<unknown>".to_owned());
    let tex_aspect = json_f64_field(logo, "texture_aspect")
        .ok_or_else(|| "missing logo.texture_aspect".to_owned())?;
    let ren_aspect = json_f64_field(logo, "rendered_aspect")
        .ok_or_else(|| "missing logo.rendered_aspect".to_owned())?;
    let rect_w = json_f64_field(logo, "rect_w").unwrap_or(0.0);
    let rect_h = json_f64_field(logo, "rect_h").unwrap_or(0.0);
    if rect_w <= 0.0 || rect_h <= 0.0 || tex_aspect <= 0.0 || ren_aspect <= 0.0 {
        return Err(format!(
            "invalid logo dimensions for {path}: rect={rect_w:.1}x{rect_h:.1} tex_aspect={tex_aspect:.4} rendered_aspect={ren_aspect:.4}"
        ));
    }
    let rel_err = (ren_aspect - tex_aspect).abs() / tex_aspect;
    if rel_err > tolerance {
        return Err(format!(
            "logo {path} aspect distorted: texture={tex_aspect:.4} rendered={ren_aspect:.4} (rel_err={rel_err:.4} > tol={tolerance:.4})"
        ));
    }
    Ok(format!(
        "path={path} texture_aspect={tex_aspect:.4} rendered_aspect={ren_aspect:.4} rel_err={rel_err:.4} rect={rect_w:.1}x{rect_h:.1}"
    ))
}

fn assert_logo_aspect_cmd(args: &[String]) -> ExitCode {
    let Some(path) = args.first().filter(|a| !a.starts_with("--")) else {
        return usage();
    };
    let tolerance: f64 = flag(args, "--tolerance")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.05);
    let json = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("assert-logo-aspect {path}: {e}");
            return ExitCode::from(2);
        }
    };
    match check_logo_aspect_json(&json, tolerance) {
        Ok(info) => {
            println!("OK assert-logo-aspect {path}: {info}");
            ExitCode::SUCCESS
        }
        Err(msg) => {
            eprintln!("FAIL assert-logo-aspect {path}: {msg}");
            ExitCode::from(1)
        }
    }
}

/// Compact 5x7 uppercase bitmap glyph rows (MSB = leftmost of 5 bits).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        _ => [0x00; 7],
    }
}

fn draw_label(img: &mut RgbImage, x0: u32, y0: u32, text: &str, scale: u32, color: Rgb<u8>) {
    let mut cx = x0;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, &bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cx + rx * scale + sx;
                            let py = y0 + ry as u32 * scale + sy;
                            if px < img.width() && py < img.height() {
                                img.put_pixel(px, py, color);
                            }
                        }
                    }
                }
            }
        }
        cx += 6 * scale;
    }
}

fn build_contact_sheet(entries: &[(String, RgbImage)], cols: u32, thumb_w: u32) -> RgbImage {
    let cols = cols.max(1) as usize;
    let pad = 12u32;
    let header_h = 26u32;
    let mut thumbs: Vec<(&str, RgbImage)> = Vec::with_capacity(entries.len());
    let mut cell_h = 1u32;
    for (label, img) in entries {
        let h = ((u64::from(thumb_w) * u64::from(img.height())) / u64::from(img.width().max(1)))
            .max(1) as u32;
        cell_h = cell_h.max(h);
        thumbs.push((
            label.as_str(),
            imageops::resize(img, thumb_w, h, FilterType::Triangle),
        ));
    }
    let num_rows = thumbs.len().div_ceil(cols).max(1) as u32;
    let actual_cols = thumbs.len().min(cols).max(1) as u32;
    let cell_total_h = header_h + cell_h;
    let sheet_w = pad + actual_cols * (thumb_w + pad);
    let sheet_h = pad + num_rows * (cell_total_h + pad);
    let mut sheet = RgbImage::from_pixel(sheet_w, sheet_h, Rgb([20, 22, 24]));

    for (idx, (label, thumb)) in thumbs.iter().enumerate() {
        let col = (idx % cols) as u32;
        let row = (idx / cols) as u32;
        let x = pad + col * (thumb_w + pad);
        let y = pad + row * (cell_total_h + pad);
        // Header bar background.
        for hy in y..(y + header_h) {
            for hx in x..(x + thumb_w) {
                sheet.put_pixel(hx, hy, Rgb([38, 42, 36]));
            }
        }
        // Dark cell backing for letterboxed thumbnails (e.g. 21:9 beside 16:9).
        for cy in (y + header_h)..(y + cell_total_h) {
            for cx in x..(x + thumb_w) {
                sheet.put_pixel(cx, cy, Rgb([10, 12, 14]));
            }
        }
        draw_label(&mut sheet, x + 6, y + 6, label, 2, Rgb([235, 220, 175]));
        let y_off = y + header_h + (cell_h.saturating_sub(thumb.height())) / 2;
        imageops::replace(&mut sheet, thumb, i64::from(x), i64::from(y_off));
    }
    sheet
}

fn contact_sheet_cmd(args: &[String]) -> ExitCode {
    let Some(out_path) = args.first().filter(|a| !a.starts_with("--")) else {
        return usage();
    };
    let cols: u32 = flag(args, "--cols")
        .and_then(|v| v.parse().ok())
        .unwrap_or(3)
        .max(1);
    let thumb_w: u32 = flag(args, "--thumb")
        .and_then(|v| v.parse().ok())
        .unwrap_or(480)
        .max(64);
    let mut entries = Vec::new();
    let mut i = 1usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--cols" || arg == "--thumb" {
            i += 2;
            continue;
        }
        let Some((label, path)) = arg.split_once('=') else {
            eprintln!("contact-sheet: expected LABEL=PATH, got {arg}");
            return ExitCode::from(2);
        };
        match load_rgb(Path::new(path)) {
            Ok(img) => entries.push((label.to_owned(), img)),
            Err(e) => {
                eprintln!("contact-sheet: {e}");
                return ExitCode::from(1);
            }
        }
        i += 1;
    }
    if entries.is_empty() {
        eprintln!("contact-sheet: no LABEL=PATH images provided");
        return usage();
    }
    let out = Path::new(out_path);
    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        eprintln!("{}: {e}", parent.display());
        return ExitCode::from(2);
    }
    let sheet = build_contact_sheet(&entries, cols, thumb_w);
    if let Err(e) = sheet.save(out) {
        eprintln!("{}: {e}", out.display());
        return ExitCode::from(2);
    }
    println!(
        "contact sheet ({} tiles, {}x{}): {}",
        entries.len(),
        sheet.width(),
        sheet.height(),
        out.display()
    );
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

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
