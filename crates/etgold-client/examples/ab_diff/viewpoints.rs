use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use etgold_bsp::{BspEntity, BspMap};
use etgold_vfs::{Vfs, VfsConfig};
use glam::Vec3;

use crate::{DEFAULT_MAPS, flag, usage};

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
pub(crate) fn surface_view_cmd(args: &[String]) -> ExitCode {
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
pub(crate) fn pbr_sidecar_fixture_cmd(args: &[String]) -> ExitCode {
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

pub(crate) fn viewpoints(args: &[String]) -> ExitCode {
    let et_dir = et_dir_arg(args);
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
