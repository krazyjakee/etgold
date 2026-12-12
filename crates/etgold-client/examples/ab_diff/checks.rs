use std::collections::HashMap;
use std::path::Path;
use std::process::ExitCode;

use image::RgbImage;
use image::imageops::{self, FilterType};

use crate::metrics::mae_rmse;
use crate::{CLEAR_COLOR_RGB, CLEAR_COLOR_TOLERANCE, flag, load_rgb, usage};

/// Blank-frame metrics for `assert-not-blank`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BlankStats {
    pub(crate) clear_frac: f64,
    pub(crate) dominant_frac: f64,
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

pub(crate) fn check_not_blank(img: &RgbImage, max_clear_frac: f64) -> Result<BlankStats, String> {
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

pub(crate) fn assert_not_blank_cmd(args: &[String]) -> ExitCode {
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

pub(crate) fn check_diff(a: &RgbImage, b: &RgbImage, min_mae: f64) -> Result<(f64, f64), String> {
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

pub(crate) fn assert_diff_cmd(args: &[String]) -> ExitCode {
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

pub(crate) fn check_logo_aspect_json(json: &str, tolerance: f64) -> Result<String, String> {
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

pub(crate) fn assert_logo_aspect_cmd(args: &[String]) -> ExitCode {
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
