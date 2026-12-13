use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};

use crate::contact_sheet::draw_label;
use crate::{flag, load_rgb, usage};

struct Metrics {
    mae: f64,
    rmse: f64,
    psnr: f64,
    luma_ratio: f64,
    mirror_mae: f64,
    vflip_mae: f64,
}

pub(crate) fn mae_rmse(a: &RgbImage, b: &RgbImage) -> (f64, f64) {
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

pub(crate) fn diff(args: &[String]) -> ExitCode {
    let Some(manifest) = args.first().filter(|a| !a.starts_with("--")) else {
        return usage();
    };
    let Some(out_dir) = flag(args, "--out").map(PathBuf::from) else {
        return usage();
    };
    let max_mae: Option<f64> = flag(args, "--max-mae").and_then(|v| v.parse().ok());
    let label_rows = args.iter().any(|a| a == "--label-rows");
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
        let mut first = imageops::resize(&a, thumb_w, h.max(1), FilterType::Triangle);
        if label_rows {
            let text = format!("{label} MAE {:.2}", m.mae);
            for y in 0..20.min(first.height()) {
                for x in 0..first.width() {
                    first.put_pixel(x, y, Rgb([16, 18, 20]));
                }
            }
            draw_label(&mut first, 4, 3, &text, 2, Rgb([235, 220, 175]));
        }
        rows.push([
            first,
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
