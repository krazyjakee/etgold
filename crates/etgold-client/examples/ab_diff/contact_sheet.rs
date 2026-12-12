use std::path::Path;
use std::process::ExitCode;

use image::imageops::{self, FilterType};
use image::{Rgb, RgbImage};

use crate::{flag, load_rgb, usage};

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

pub(crate) fn draw_label(
    img: &mut RgbImage,
    x0: u32,
    y0: u32,
    text: &str,
    scale: u32,
    color: Rgb<u8>,
) {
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

pub(crate) fn build_contact_sheet(
    entries: &[(String, RgbImage)],
    cols: u32,
    thumb_w: u32,
) -> RgbImage {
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

pub(crate) fn contact_sheet_cmd(args: &[String]) -> ExitCode {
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
