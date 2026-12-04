//! Starter ETGold World (`.egw`) project scaffolder (`etgold-modkit init-world <dir>`, #146).
//!
//! Creates a minimal, immediately buildable `[world]` pack containing `pack.toml`, a 16-bit PNG
//! heightmap, an RGBA splat mask, a TrenchBroom `.map` with spawns, a vehicle pad, cover
//! brushwork, and a `misc_gltf_prop`, a starter `.glb` crate with a convex `col_*` collision
//! hull, and `CREDITS.md`.

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use glam::Vec3;
use image::{DynamicImage, ImageBuffer, ImageFormat, Luma, Rgba, RgbaImage};

use crate::glb::{GeoAccum, GlbBuilder, oriented_box_mesh};
use crate::{ModkitError, io_err};

/// Maximum map stem length (matches `manifest.rs`).
const MAX_STEM_LEN: usize = 48;
/// Starter heightmap resolution (`65 × 65`, 64-unit spacing over a `4096 × 4096` world).
const STARTER_HEIGHTMAP_RES: u32 = 65;
/// Starter terrain splat resolution (`64 × 64` RGBA).
const STARTER_SPLAT_RES: u32 = 64;
/// Starter terrain elevation bounds (`min_z..max_z`, with flat central yard at `z = 0`).
const STARTER_MIN_Z: f32 = -64.0;
const STARTER_MAX_Z: f32 = 256.0;

/// Result of [`init_world`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitWorldReport {
    /// Root directory of the scaffolded world pack.
    pub dir: PathBuf,
    /// Map and pack stem derived from `dir`.
    pub map_name: String,
    /// Relative paths created inside `dir` (sorted).
    pub created: Vec<String>,
}

/// Scaffolds a minimal, immediately buildable `.egw` world pack in `dir` (#146).
///
/// Refuses to write into an existing non-empty directory unless `force` is `true`.
///
/// # Errors
/// Returns [`ModkitError`] if `dir` exists as a non-directory, is non-empty without `force`, or
/// any file write fails.
pub fn init_world(dir: &Path, force: bool) -> Result<InitWorldReport, ModkitError> {
    if dir.exists() {
        if !dir.is_dir() {
            return Err(ModkitError::Content(format!(
                "{} exists and is not a directory",
                dir.display()
            )));
        }
        if !force {
            let mut entries = fs::read_dir(dir).map_err(io_err(dir))?;
            if entries.next().transpose().map_err(io_err(dir))?.is_some() {
                return Err(ModkitError::Content(format!(
                    "{} is not empty (pass --force to overwrite)",
                    dir.display()
                )));
            }
        }
    }

    let map_name = derive_map_stem(dir);
    let title = title_case_stem(&map_name);

    let pack_toml = starter_pack_toml(&map_name, &title);
    let map_text = starter_trenchbroom_map(&title);
    let heightmap_png = build_starter_heightmap_png()?;
    let splat_png = build_starter_splat_png()?;
    let crate_glb = build_starter_crate_glb().map_err(ModkitError::Content)?;
    let credits_md = starter_credits_md(&title);

    let files: Vec<(String, Vec<u8>)> = vec![
        ("CREDITS.md".to_owned(), credits_md.into_bytes()),
        (format!("maps/{map_name}.map"), map_text.into_bytes()),
        ("pack.toml".to_owned(), pack_toml.into_bytes()),
        ("src/models/props/starter_crate.glb".to_owned(), crate_glb),
        ("terrain/heightmap.png".to_owned(), heightmap_png),
        ("terrain/splat.png".to_owned(), splat_png),
    ];

    fs::create_dir_all(dir).map_err(io_err(dir))?;
    let mut created = Vec::with_capacity(files.len());
    for (rel, bytes) in files {
        let dest = dir.join(&rel);
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        fs::write(&dest, bytes).map_err(io_err(&dest))?;
        created.push(rel);
    }
    created.sort();

    Ok(InitWorldReport {
        dir: dir.to_owned(),
        map_name,
        created,
    })
}

fn derive_map_stem(dir: &Path) -> String {
    let raw = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("starter_world");
    let mut out = String::with_capacity(raw.len().min(MAX_STEM_LEN));
    let mut prev_sep = true;
    for ch in raw.chars() {
        if out.len() >= MAX_STEM_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if (ch == '_' || ch == '-' || ch.is_ascii_whitespace()) && !prev_sep {
            out.push(if ch == '-' { '-' } else { '_' });
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches(['_', '-']);
    if trimmed.is_empty() {
        "starter_world".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn title_case_stem(stem: &str) -> String {
    stem.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => {
                    let mut out = first.to_uppercase().collect::<String>();
                    out.push_str(chars.as_str());
                    out
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn starter_pack_toml(map_name: &str, title: &str) -> String {
    format!(
        r#"[pack]
name = "{map_name}"
version = 1

[world]
map = "{map_name}"
title = "{title}"
description = "Starter ETGold World created with etgold-modkit init-world."
trenchbroom_map = "maps/{map_name}.map"
command_map = "auto"
allow_stock_models = true
# Stock pak0 paths referenced without packaging them (every ETGold client mounts pak0.pk3).
allow_stock_paths = ["models/foliage/"]

[world.sun]
direction = [-0.45, -0.35, -0.82]
color = [1.0, 0.96, 0.88]
intensity = 3.0
ambient = [0.24, 0.28, 0.34]

[world.heightmap]
image = "terrain/heightmap.png"
origin_xy = [-2048.0, -2048.0]
world_size = 4096.0
tiles_per_side = 1
min_z = -64.0
max_z = 256.0
splat_image = "terrain/splat.png"
material_layers = ["terrain/dirt", "terrain/grass", "terrain/rock"]

[[world.materials]]
name = "terrain/dirt"
fallback_path = "textures/temperate_sd/dirt3"

[[world.materials]]
name = "terrain/grass"
fallback_path = "textures/temperate_sd/grass_path1"

[[world.materials]]
name = "terrain/rock"
fallback_path = "textures/temperate_sd/rock_gray"

# GPU ground grass. `material_weights` picks terrain materials by name, so splat channel order
# never matters. See docs/modding/world-authoring.md for every [[world.grass]] key.
[[world.grass]]
name = "meadow"
texture = "models/foliage/grassfoliage1"
material_weights = {{ "terrain/grass" = 1.0, "terrain/dirt" = 0.25 }}
density = 5.0
max_normal_z = 1.0
min_normal_z = 0.8
height_range = [16.0, 28.0]
tint_base = [0.38, 0.43, 0.28]
tint_tip = [0.58, 0.64, 0.38]
edge_bias = 0.6
seed = 1
"#
    )
}

fn starter_trenchbroom_map(title: &str) -> String {
    format!(
        r#"// Game: ETGold
// Format: Quake3
{{
"classname" "worldspawn"
"message" "{title}"
"sky" "textures/skies/sd_batterysky"
"sun_direction" "-0.45 -0.35 -0.82"
"sun_color" "255 245 224"
"sun_intensity" "3.0"
"ambient_color" "61 71 87"
// Starter concrete cover wall in the central yard
{{
( -192 224 0 ) ( -192 288 0 ) ( -192 224 96 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( 192 224 0 ) ( 192 224 96 ) ( 192 288 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -192 224 0 ) ( -192 224 96 ) ( 192 224 0 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -192 288 0 ) ( 192 288 0 ) ( -192 288 96 ) textures/town_wall/town_c38a 0 0 0 0.5 0.5
( -192 224 0 ) ( 192 224 0 ) ( -192 288 0 ) textures/common/caulk 0 0 0 1 1
( -192 224 96 ) ( -192 288 96 ) ( 192 224 96 ) textures/town_roof/roof_c02 0 0 0 0.5 0.5
}}
}}
{{
"classname" "team_CTF_redspawn"
"origin" "-384 0 32"
"angle" "0"
"spawnflags" "2"
}}
{{
"classname" "team_CTF_bluespawn"
"origin" "384 0 32"
"angle" "180"
"spawnflags" "2"
}}
{{
"classname" "info_player_deathmatch"
"origin" "0 -320 32"
"angle" "90"
}}
{{
"classname" "info_player_intermission"
"origin" "0 -640 224"
"angles" "15 90 0"
}}
{{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "neutral"
"origin" "0 -512 8"
"angle" "90"
}}
{{
"classname" "misc_gltf_prop"
"model" "models/props/starter_crate.glb"
"origin" "128 128 0"
"angle" "30"
"scale" "1.0"
}}
{{
"classname" "light"
"origin" "0 160 88"
"light" "250"
"_color" "1.0 0.92 0.78"
}}
"#
    )
}

fn starter_credits_md(title: &str) -> String {
    format!(
        "# {title}\n\n\
         Starter ETGold World template generated by `etgold-modkit init-world`.\n\
         Replace this file with credits for your custom models, textures, and audio.\n"
    )
}

fn build_starter_heightmap_png() -> Result<Vec<u8>, ModkitError> {
    let res = STARTER_HEIGHTMAP_RES;
    let span = STARTER_MAX_Z - STARTER_MIN_Z;
    let mut samples = Vec::with_capacity((res * res) as usize);
    for iy in 0..res {
        let ny = (iy as f32 / (res - 1) as f32) * 2.0 - 1.0;
        for ix in 0..res {
            let nx = (ix as f32 / (res - 1) as f32) * 2.0 - 1.0;
            let r = (nx * nx + ny * ny).sqrt();
            // Keep a flat staging yard at z = 0 around the center (`r <= 0.35`), rising gently
            // toward the perimeter rim.
            let rim = if r > 0.35 {
                let t = ((r - 0.35) / 0.65).clamp(0.0, 1.0);
                t * t * 180.0
            } else {
                0.0
            };
            let hills = if r > 0.35 {
                let blend = ((r - 0.35) / 0.25).clamp(0.0, 1.0);
                let wave = (nx * std::f32::consts::TAU).sin() * (ny * std::f32::consts::PI).cos();
                blend * 24.0 * wave
            } else {
                0.0
            };
            let z = (rim + hills).clamp(STARTER_MIN_Z, STARTER_MAX_Z);
            let norm = ((z - STARTER_MIN_Z) / span).clamp(0.0, 1.0);
            samples.push((norm * f32::from(u16::MAX)).round() as u16);
        }
    }
    let img = ImageBuffer::<Luma<u16>, Vec<u16>>::from_raw(res, res, samples).ok_or_else(|| {
        ModkitError::Content("failed to allocate starter heightmap image".to_owned())
    })?;
    let mut png = Vec::new();
    DynamicImage::ImageLuma16(img)
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|e| ModkitError::Content(format!("encode starter heightmap PNG: {e}")))?;
    Ok(png)
}

fn build_starter_splat_png() -> Result<Vec<u8>, ModkitError> {
    let res = STARTER_SPLAT_RES;
    let img = RgbaImage::from_fn(res, res, |px, py| {
        let nx = (px as f32 / (res - 1) as f32) * 2.0 - 1.0;
        let ny = (py as f32 / (res - 1) as f32) * 2.0 - 1.0;
        let r = (nx * nx + ny * ny).sqrt();
        if r < 0.28 {
            Rgba([220, 35, 0, 0])
        } else if r < 0.72 {
            Rgba([35, 220, 0, 0])
        } else {
            Rgba([25, 45, 185, 0])
        }
    });
    let mut png = Vec::new();
    img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|e| ModkitError::Content(format!("encode starter splat PNG: {e}")))?;
    Ok(png)
}

fn build_starter_crate_glb() -> Result<Vec<u8>, String> {
    let mut b = GlbBuilder::new();
    let mat = b.add_material("crate_wood", [0.48, 0.36, 0.24, 1.0], 0.0, 0.88);
    let mut geo = GeoAccum::default();
    geo.push_box(Vec3::new(-32.0, -32.0, 0.0), Vec3::new(32.0, 32.0, 64.0));
    let mesh = b.add_mesh("starter_crate", &geo, mat)?;
    let (v, t) = oriented_box_mesh(
        Vec3::new(0.0, 0.0, 32.0),
        [Vec3::X, Vec3::Y, Vec3::Z],
        Vec3::splat(32.0),
    );
    let col = b.add_collision_mesh("col_wood_crate", &v, &t)?;
    let n0 = b.add_node("starter_crate", Some(mesh), Vec3::ZERO, Vec::new());
    let n1 = b.add_node("col_wood_crate", Some(col), Vec3::ZERO, Vec::new());
    b.finish(vec![n0, n1])
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use etgold_bsp::{EgwManifest, EgwSunLight};

    use super::*;
    use crate::world::{WorldCompileInput, compile_world};
    use crate::{build_pack, build_pack_loose, build_terrain_preview_for_pack, validate_pack};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("etgold-init-world-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn init_world_scaffolds_pack_that_builds_pk3_loose_and_preview_out_of_the_box() {
        let scratch = Scratch::new("e2e");
        let pack_dir = scratch.0.join("My First Map");
        let dist_dir = scratch.0.join("dist");
        let loose_dir = scratch.0.join("etmain");

        let report = init_world(&pack_dir, false).expect("init_world");
        assert_eq!(report.map_name, "my_first_map");
        assert!(pack_dir.join("pack.toml").is_file());
        assert!(pack_dir.join("maps/my_first_map.map").is_file());
        assert!(pack_dir.join("terrain/heightmap.png").is_file());
        assert!(pack_dir.join("terrain/splat.png").is_file());
        assert!(
            pack_dir
                .join("src/models/props/starter_crate.glb")
                .is_file()
        );
        assert!(pack_dir.join("CREDITS.md").is_file());

        // Refuses to overwrite non-empty directory unless --force is passed.
        let err = init_world(&pack_dir, false).expect_err("must reject non-empty dir");
        assert!(err.to_string().contains("--force"), "{err}");
        init_world(&pack_dir, true).expect("init_world --force");

        validate_pack(&pack_dir).expect("starter pack must validate");
        let pk3_report = build_pack(&pack_dir, &dist_dir).expect("starter pack must build pk3");
        assert!(pk3_report.pk3.is_file());
        let has = |p: &str| pk3_report.entries.iter().any(|e| e == p);
        assert!(has("maps/my_first_map.egw"));
        assert!(has("maps/my_first_map/tile_0.ehf"));
        assert!(has("maps/my_first_map/splat_0.tga"));
        assert!(has("levelshots/my_first_map_cc.tga"));

        let loose_report =
            build_pack_loose(&pack_dir, &loose_dir).expect("starter pack must build loose");
        assert!(loose_report.written > 0);
        assert!(loose_dir.join("maps/my_first_map.egw").is_file());
        assert!(loose_dir.join("maps/my_first_map/tile_0.ehf").is_file());
        assert!(loose_dir.join("models/props/starter_crate.glb").is_file());

        let egw_text =
            fs::read_to_string(loose_dir.join("maps/my_first_map.egw")).expect("read egw");
        let egw_bin = fs::read(loose_dir.join("maps/my_first_map.egwbin")).ok();
        let egw =
            EgwManifest::parse_with_sidecar(&egw_text, egw_bin.as_deref()).expect("valid egw");
        assert_eq!(egw.instances.len(), 1);
        // 1 worldspawn cover wall brush + 1 col_wood_crate brush from starter_crate.glb.
        assert_eq!(egw.collision_brushes.len(), 2);
        // [[world.grass]] compiles to a name-keyed layer the client resolves per tile.
        assert_eq!(egw.grass_layers.len(), 1);
        assert_eq!(
            egw.grass_layers[0].material_weights.get("terrain/grass"),
            Some(&1.0)
        );
        assert_eq!(
            egw.grass_channel_weights(&egw.grass_layers[0], &egw.tiles[0]),
            [0.25, 1.0, 0.0, 0.0]
        );

        let preview = scratch.0.join("preview.glb");
        build_terrain_preview_for_pack(&pack_dir, &preview, Some(17)).expect("preview glb");
        assert!(preview.is_file());
    }

    #[test]
    fn fgd_worldspawn_keys_and_entities_survive_compile_world_intact() {
        let map = r#"
{
"classname" "worldspawn"
"message" "Stormy Outpost"
"sky" "textures/skies/sd_batterysky"
"atmosphere" "T=RAIN,B=5 10,C=0.5"
"fog" "textures/fog/valley_fog"
"egw_no_fog" "1"
}
{
"classname" "light"
"origin" "64 128 96"
"light" "300"
"_color" "1.0 0.85 0.6"
"style" "0"
}
{
"classname" "target_speaker"
"origin" "0 0 64"
"noise" "sound/world/wind.wav"
"spawnflags" "5"
"wait" "0"
"random" "0"
}
{
"classname" "misc_gamemodel"
"origin" "256 0 0"
"model" "models/mapobjects/sandbags/sandbags.md3"
"angle" "90"
"modelscale" "1.2"
}
{
"classname" "trigger_hurt"
"dmg" "999"
"spawnflags" "12"
{
( -64 -64 -128 ) ( -64 64 -128 ) ( -64 -64 -64 ) textures/common/trigger 0 0 0 1 1
( 64 -64 -128 ) ( 64 -64 -64 ) ( 64 64 -128 ) textures/common/trigger 0 0 0 1 1
( -64 -64 -128 ) ( -64 -64 -64 ) ( 64 -64 -128 ) textures/common/trigger 0 0 0 1 1
( -64 64 -128 ) ( 64 64 -128 ) ( -64 64 -64 ) textures/common/trigger 0 0 0 1 1
( -64 -64 -128 ) ( 64 -64 -128 ) ( -64 64 -128 ) textures/common/trigger 0 0 0 1 1
( -64 -64 -64 ) ( -64 64 -64 ) ( 64 -64 -64 ) textures/common/trigger 0 0 0 1 1
}
}
"#;
        let input = WorldCompileInput {
            name: "stormy_outpost".to_owned(),
            trenchbroom_map: Some(map.to_owned()),
            heightfields: Vec::new(),
            instances: Vec::new(),
            sun: EgwSunLight::default(),
            command_map: None,
            materials: Vec::new(),
            grass_mask_path: None,
            grass_layers: Vec::new(),
            generate_preview_glb: false,
            model_sources: BTreeMap::new(),
            model_search_dirs: Vec::new(),
        };
        let compiled = compile_world(&input).expect("compile world with FGD entities");
        let entities = &compiled.manifest.entity_string;

        for expected in [
            "\"sky\" \"textures/skies/sd_batterysky\"",
            "\"atmosphere\" \"T=RAIN,B=5 10,C=0.5\"",
            "\"fog\" \"textures/fog/valley_fog\"",
            "\"egw_no_fog\" \"1\"",
            "\"classname\" \"light\"",
            "\"_color\" \"1.0 0.85 0.6\"",
            "\"classname\" \"target_speaker\"",
            "\"noise\" \"sound/world/wind.wav\"",
            "\"classname\" \"misc_gamemodel\"",
            "\"model\" \"models/mapobjects/sandbags/sandbags.md3\"",
            "\"classname\" \"trigger_hurt\"",
            "\"dmg\" \"999\"",
            "\"model\" \"*1\"",
        ] {
            assert!(
                entities.contains(expected),
                "missing {expected} in:\n{entities}"
            );
        }
        assert_eq!(compiled.manifest.inline_models.len(), 1);
    }
}
