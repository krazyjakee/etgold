//! Visual regression & classic-preset A/B helper (#112, #132). Manual / GPU-required workflow
//! driven by `scripts/visual_ab/capture_classic_ab.sh` and `scripts/visual_ab/capture_ui_and_maps.sh`;
//! this tool itself is headless.
//!
//! ```text
//! # Canonical viewpoints from the stock BSPs (intermission camera + a team spawn per map):
//! cargo run -p etgold-client --example ab_diff -- viewpoints [--et-dir DIR] [--maps a,b] [--per-map N] [--neutral-spectator]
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
//!
//! # Visual Lab sign-off helpers (`scripts/visual_ab/capture_visual_lab.sh`, #187-#202):
//! cargo run -p etgold-client --example ab_diff -- surface-view --map M --match water[,..] --label L
//!   [--et-dir DIR] [--underwater]   -> one viewpoint TSV line looking at the largest matching surface
//! cargo run -p etgold-client --example ab_diff -- pbr-sidecar-fixture --out DIR [--maps a,b] [--per-map N]
//!   [--et-dir DIR]   -> procedural CC0 `*_n.png` sidecars for each map's most-used textures
//! # `diff ... --label-rows` stamps each row with its label and MAE.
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

const DEFAULT_MAPS: &[&str] = &[
    "oasis", "goldrush", "radar", "fueldump", "battery", "railgun",
];
/// ETGold's startup `ClearColor` (`BG_DARK` `#131712`) in 8-bit sRGB.
const CLEAR_COLOR_RGB: [u8; 3] = [0x13, 0x17, 0x12];
/// Per-channel tolerance around [`CLEAR_COLOR_RGB`] to accommodate GPU rounding/gamma.
const CLEAR_COLOR_TOLERANCE: i16 = 12;

fn usage() -> ExitCode {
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
        Some("viewpoints") => viewpoints(&args[1..]),
        Some("diff") => diff(&args[1..]),
        Some("assert-not-blank") => assert_not_blank_cmd(&args[1..]),
        Some("assert-diff") => assert_diff_cmd(&args[1..]),
        Some("assert-logo-aspect") => assert_logo_aspect_cmd(&args[1..]),
        Some("contact-sheet") => contact_sheet_cmd(&args[1..]),
        Some("surface-view") => surface_view_cmd(&args[1..]),
        Some("pbr-sidecar-fixture") => pbr_sidecar_fixture_cmd(&args[1..]),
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

fn et_dir_arg(args: &[String]) -> PathBuf {
    flag(args, "--et-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var("ETGOLD_ET_DIR").map_or_else(
                |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
                PathBuf::from,
            )
        })
}

fn load_map(et_dir: &Path, map: &str) -> Result<BspMap, String> {
    let vfs = Vfs::mount(VfsConfig::new(et_dir, et_dir, "etmain"))
        .map_err(|e| format!("mount {}: {e}", et_dir.display()))?;
    BspMap::load_from_vfs(&vfs, map).map_err(|e| format!("{map}: {e}"))
}

/// Whether every point along `a -> b` (except the last `skip_end` units) lies in a non-solid
/// BSP leaf (cluster >= 0): a cheap structural line-of-sight test (ignores detail brushes).
fn segment_open(bsp: &BspMap, a: Vec3, b: Vec3, skip_end: f32) -> bool {
    let len = (b - a).length();
    let steps = (len / 8.0).ceil().max(1.0) as usize;
    (0..=steps).all(|i| {
        let t = i as f32 / steps as f32;
        len * (1.0 - t) < skip_end || bsp.point_cluster(a.lerp(b, t)) >= 0
    })
}

/// Viewpoint looking at the largest world surface whose shader name contains any `--match`
/// substring (e.g. water, foliage), placed in open space with structural line of sight.
fn surface_view_cmd(args: &[String]) -> ExitCode {
    let (Some(map), Some(pattern), Some(label)) = (
        flag(args, "--map"),
        flag(args, "--match"),
        flag(args, "--label"),
    ) else {
        return usage();
    };
    let underwater = args.iter().any(|a| a == "--underwater");
    let bsp = match load_map(&et_dir_arg(args), map) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let needles: Vec<String> = pattern.split(',').map(str::to_ascii_lowercase).collect();
    // (area, centroid, normal) of the largest matching surface.
    let mut best: Option<(f32, Vec3, Vec3)> = None;
    // Every surface (water and foliage are often in inline brush models or misc_model soups).
    for face in &bsp.faces {
        let Some(shader) = bsp.shaders.get(face.shader_num.max(0) as usize) else {
            continue;
        };
        let name = shader.name.to_ascii_lowercase();
        // Skip invisible helper surfaces (`*nodraw*`, `SURF_NODRAW`) and trunks / stems.
        if !needles.iter().any(|n| name.contains(n.as_str()))
            || name.contains("nodraw")
            || name.contains("trunk")
            || name.contains("trunck")
            || shader.surface_flags & 0x80 != 0
        {
            continue;
        }
        let Some(verts) = bsp.face_vertices(face) else {
            continue;
        };
        if verts.is_empty() {
            continue;
        }
        let (lo, hi) = verts.iter().fold(
            (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN)),
            |(lo, hi), v| (lo.min(v.position), hi.max(v.position)),
        );
        let ext = hi - lo;
        let area = (ext.x * ext.y).max(ext.x * ext.z).max(ext.y * ext.z);
        let centroid = verts.iter().map(|v| v.position).sum::<Vec3>() / verts.len() as f32;
        let normal = verts
            .iter()
            .map(|v| v.normal)
            .sum::<Vec3>()
            .try_normalize()
            .unwrap_or(Vec3::Z);
        // Only surfaces whose front side lies in open space (skips flares / buried faces).
        if face.face_type == etgold_bsp::FaceType::Flare
            || bsp.point_cluster(centroid + normal * 4.0) < 0
        {
            continue;
        }
        // Prefer upward-facing surfaces (water planes, foliage tops) over sides / bottoms.
        let score = area * (1.0 + 4.0 * normal.z.max(0.0));
        if best.is_none_or(|(a, _, _)| score > a) {
            best = Some((score, centroid, normal));
        }
    }
    let Some((_, target, normal)) = best else {
        eprintln!("{map}: no surface matches {pattern}");
        return ExitCode::from(1);
    };
    let dirs: Vec<Vec3> = (0..8)
        .map(|i| {
            let a = (i as f32) * std::f32::consts::FRAC_PI_4;
            Vec3::new(a.cos(), a.sin(), 0.0)
        })
        .collect();
    let pick = if underwater {
        // Below the water plane, looking horizontally along the surface.
        [40.0_f32, 28.0, 16.0].iter().find_map(|&depth| {
            let eye = target - Vec3::Z * depth;
            (bsp.point_cluster(eye) >= 0).then_some(())?;
            dirs.iter().find_map(|d| {
                let look = eye + *d * 192.0;
                segment_open(&bsp, eye, look, 0.0).then_some((eye, look))
            })
        })
    } else {
        let flat = normal.z.abs() > 0.7;
        let mut candidates = Vec::new();
        for &h in &[72.0_f32, 112.0, 160.0] {
            for &r in &[160.0_f32, 224.0, 320.0, 112.0] {
                if flat {
                    for d in &dirs {
                        candidates.push(target + *d * r + Vec3::Z * h);
                    }
                } else {
                    let out = Vec3::new(normal.x, normal.y, 0.0)
                        .try_normalize()
                        .unwrap_or(Vec3::X);
                    candidates.push(target + out * r + Vec3::Z * (h - 48.0));
                }
            }
        }
        let target_cluster = bsp.point_cluster(target + normal * 4.0);
        candidates
            .into_iter()
            .find(|&eye| {
                let c = bsp.point_cluster(eye);
                c >= 0
                    && (target_cluster < 0 || bsp.is_cluster_visible(c, target_cluster))
                    && segment_open(&bsp, eye, target, 24.0)
            })
            .map(|eye| (eye, target))
    };
    let Some((eye, look)) = pick else {
        eprintln!(
            "{map}: no open viewpoint found for {pattern} (target {target:?}, normal {normal:?}, \
             cluster {})",
            bsp.point_cluster(target + normal * 4.0)
        );
        return ExitCode::from(1);
    };
    let d = look - eye;
    let yaw = d.y.atan2(d.x).to_degrees();
    let pitch = -d.z.atan2(d.truncate().length()).to_degrees();
    println!(
        "{label}\t{map}\t{:.1},{:.1},{:.1}\t{:.1},{:.1},{:.1}\t{pitch:.1}\t{yaw:.1}",
        eye.x, eye.y, eye.z, look.x, look.y, look.z
    );
    ExitCode::SUCCESS
}

/// Procedural CC0 tangent-space normal map (raised rounded tiles + fine grain): strong enough
/// to be visible in A/B screenshots, never derived from any game texture.
fn procedural_sidecar_normal(size: u32) -> image::RgbaImage {
    let cell = (size / 4).max(4) as f32;
    let height = |x: f32, y: f32| {
        let (fx, fy) = ((x / cell).fract() - 0.5, (y / cell).fract() - 0.5);
        let tile = (1.0 - (fx.abs().max(fy.abs()) * 2.0).powi(6)).max(0.0);
        let grain = ((x * 0.9).sin() * (y * 1.3).cos()) * 0.08;
        tile + grain
    };
    image::RgbaImage::from_fn(size, size, |x, y| {
        let (x, y) = (x as f32, y as f32);
        let dx = height(x + 1.0, y) - height(x - 1.0, y);
        let dy = height(x, y + 1.0) - height(x, y - 1.0);
        let n = Vec3::new(-dx * 4.0, -dy * 4.0, 1.0).normalize();
        let enc = |v: f32| ((v * 0.5 + 0.5) * 255.0).round().clamp(0.0, 255.0) as u8;
        image::Rgba([enc(n.x), enc(n.y), enc(n.z), 255])
    })
}

/// Writes procedural `<texture>_n.png` sidecars into `--out` (a `<homepath>/etgold_pbr` dir)
/// for the `--per-map` most-used world textures of each `--maps` map (#202 sign-off).
fn pbr_sidecar_fixture_cmd(args: &[String]) -> ExitCode {
    let Some(out) = flag(args, "--out").map(PathBuf::from) else {
        return usage();
    };
    let et_dir = et_dir_arg(args);
    let maps: Vec<String> = flag(args, "--maps").map_or_else(
        || DEFAULT_MAPS.iter().map(|m| (*m).to_owned()).collect(),
        |m| m.split(',').map(str::to_owned).collect(),
    );
    let per_map: usize = flag(args, "--per-map")
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let normal = procedural_sidecar_normal(128);
    let mut written = 0usize;
    for map in &maps {
        let bsp = match load_map(&et_dir, map) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return ExitCode::from(2);
            }
        };
        let mut counts: HashMap<usize, usize> = HashMap::new();
        for face in &bsp.faces {
            *counts.entry(face.shader_num.max(0) as usize).or_default() += 1;
        }
        let mut ranked: Vec<(usize, usize)> = counts.into_iter().collect();
        ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (shader_num, _) in ranked
            .into_iter()
            .filter(|(i, _)| {
                bsp.shaders
                    .get(*i)
                    .is_some_and(|s| s.name.starts_with("textures/") && s.surface_flags & 0x4 == 0)
            })
            .take(per_map)
        {
            let name = bsp.shaders[shader_num].name.to_ascii_lowercase();
            let path = out.join(format!("{name}_n.png"));
            if let Some(parent) = path.parent()
                && let Err(e) = std::fs::create_dir_all(parent)
            {
                eprintln!("{}: {e}", parent.display());
                return ExitCode::from(2);
            }
            if let Err(e) = normal.save(&path) {
                eprintln!("{}: {e}", path.display());
                return ExitCode::from(2);
            }
            println!("{map}\t{name}\t{}", path.display());
            written += 1;
        }
    }
    if written == 0 {
        eprintln!("pbr-sidecar-fixture: no textures found");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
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
    let neutral_spectator = args.iter().any(|a| a == "--neutral-spectator");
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
        let intermissions: Vec<&BspEntity> = bsp
            .entities
            .iter()
            .filter(|e| e.classname() == Some("info_player_intermission") && e.origin().is_some())
            .collect();
        let picked_intermission = if neutral_spectator {
            // In W:ET `FindIntermissionPoint`, spawnflags bit 1 = Axis win, bit 2 = Allies win,
            // and spawnflags & 3 == 0 is the default neutral spectator/limbo camera.
            intermissions
                .iter()
                .copied()
                .find(|e| {
                    let sf = e
                        .get("spawnflags")
                        .and_then(|v| v.trim().parse::<u32>().ok())
                        .unwrap_or(0);
                    sf & 3 == 0
                })
                .or_else(|| intermissions.first().copied())
        } else {
            intermissions.first().copied()
        };
        if let Some(e) = picked_intermission
            && let Some(origin) = e.origin()
        {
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
