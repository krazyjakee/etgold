//! Cross-check of the stock [`WeaponDef`] asset paths against the real `weapons/*.weap` scripts
//! (#112: stale fallback paths showed up as missing assets in the strict `.dm_84` audit).
//!
//! Reads the user's ET / ET:Legacy install (`ETGOLD_ET_DIR`, default `~/etlegacy`) through the
//! VFS with an isolated temporary homepath; skipped cleanly when no install is present. Each
//! weapon's `firstPerson` / `thirdPerson` models, first `flashSound`, `reloadSound` and
//! `overheatSound` must match its `.weap` file in one profile: vanilla `etmain`, or the
//! `legacy` mod (whose scripts win where both exist and differ, and which adds the
//! ET:Legacy-only weapons). Every non-empty path must resolve in that profile's VFS.

use std::path::PathBuf;

use etgold_cgame::weapons::{
    WeaponAssetOverride, WeaponAssetTable, WeaponDef, WeaponId, weap_file_path,
};
use etgold_models::WeaponFile;
use etgold_vfs::{Vfs, VfsConfig};

/// The `(viewmodel, worldmodel, fire, reload, overheat)` paths of a weapon.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WeapPaths {
    view: String,
    world: String,
    fire: String,
    reload: String,
    overheat: String,
}

impl WeapPaths {
    fn of_def(def: &WeaponDef) -> Self {
        Self {
            view: def.viewmodel_path.to_owned(),
            world: def.worldmodel_path.to_owned(),
            fire: def.fire_sound_path.to_owned(),
            reload: def.reload_sound_path.to_owned(),
            overheat: def.overheat_sound_path.unwrap_or_default().to_owned(),
        }
    }

    fn of_weap(text: &str) -> Result<Self, String> {
        let file = WeaponFile::parse(text).map_err(|err| err.to_string())?;
        let sounds = WeaponAssetOverride::from(&file);
        Ok(Self {
            view: file.first_person.model.unwrap_or_default(),
            world: file.third_person.model.unwrap_or_default(),
            fire: sounds.fire_sounds.first().cloned().unwrap_or_default(),
            reload: sounds.reload_sound.unwrap_or_default(),
            overheat: sounds.overheat_sound.unwrap_or_default(),
        })
    }

    fn paths(&self) -> [&str; 5] {
        [
            &self.view,
            &self.world,
            &self.fire,
            &self.reload,
            &self.overheat,
        ]
    }
}

/// md3 / mdc and wav / ogg are interchangeable for the renderer and the sound system.
fn resolves(vfs: &Vfs, path: &str) -> bool {
    let Some((stem, ext)) = path.rsplit_once('.') else {
        return vfs.exists(path);
    };
    let alts: &[&str] = match ext.to_ascii_lowercase().as_str() {
        "md3" | "mdc" => &["md3", "mdc"],
        "wav" | "ogg" => &["wav", "ogg"],
        _ => &[],
    };
    vfs.exists(path) || alts.iter().any(|e| vfs.exists(&format!("{stem}.{e}")))
}

fn et_dir() -> PathBuf {
    std::env::var("ETGOLD_ET_DIR").map_or_else(
        |_| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("etlegacy"),
        PathBuf::from,
    )
}

#[test]
fn weapon_def_paths_match_stock_weap_scripts() {
    let et_dir = et_dir();
    if !et_dir.join("etmain").is_dir() {
        eprintln!(
            "SKIP weapon_def_paths_match_stock_weap_scripts: no ET install at {} (ETGOLD_ET_DIR)",
            et_dir.display()
        );
        return;
    }
    let home = std::env::temp_dir().join(format!("etgold-weap-scripts-{}", std::process::id()));
    std::fs::create_dir_all(&home).expect("temp homepath");
    // `legacy` first: its scripts win where both profiles ship the file and they differ.
    let mounts: Vec<(&str, Vfs)> = ["legacy", "etmain"]
        .into_iter()
        .filter(|game| et_dir.join(game).is_dir())
        .filter_map(|game| {
            Vfs::mount(VfsConfig::new(&et_dir, &home, game))
                .map_err(|e| eprintln!("mount {game}: {e}"))
                .ok()
                .map(|vfs| (game, vfs))
        })
        .collect();
    let _ = std::fs::remove_dir_all(&home);
    assert!(!mounts.is_empty(), "could not mount {}", et_dir.display());

    let mut failures = Vec::new();
    let mut checked = 0;
    for &id in WeaponId::ALL {
        let Some(path) = weap_file_path(id) else {
            continue;
        };
        let table = WeapPaths::of_def(id.def());
        let mut scripts = Vec::new();
        for (game, vfs) in &mounts {
            let Ok(text) = vfs.read_string(&path) else {
                continue;
            };
            match WeapPaths::of_weap(&text) {
                Ok(paths) => scripts.push((*game, vfs, paths)),
                Err(e) => failures.push(format!("{id:?}: {game} {path}: {e}")),
            }
        }
        let Some((first_game, _, first)) = scripts.first() else {
            // Mod-only weapon and no mod install: nothing to compare against.
            continue;
        };
        checked += 1;
        match scripts.iter().find(|(_, _, paths)| *paths == table) {
            Some((game, vfs, _)) => {
                for asset in table.paths().into_iter().filter(|p| !p.is_empty()) {
                    if !resolves(vfs, asset) {
                        failures.push(format!("{id:?}: {asset} does not resolve in {game}"));
                    }
                }
            }
            None => failures.push(format!(
                "{id:?}: table {table:?}\n    != {first_game} {path} {first:?}"
            )),
        }
    }
    assert!(checked > 0, "no weapons/*.weap found");
    assert!(
        failures.is_empty(),
        "{} weapon table mismatches:\n  {}",
        failures.len(),
        failures.join("\n  ")
    );
}

#[test]
fn view_model_reads_first_and_third_person_blocks() {
    let text = r#"weaponDef {
        client {
            // model "commented/out.md3"
            flashSound 3 "sound/weapons/knife/knife_slash"
            firstPerson {
                model "models/multiplayer/knife/v_knife.md3"
                weaponLink { part 0 { tag "tag_barrel" model "models/barrel.md3" } }
            }
            thirdPerson { /* model "x.md3" */ model "models/multiplayer/knife/knife.md3" }
        }
    }"#;
    let paths = WeapPaths::of_weap(text).unwrap();
    assert_eq!(paths.view, "models/multiplayer/knife/v_knife.md3");
    assert_eq!(paths.world, "models/multiplayer/knife/knife.md3");
    assert_eq!(paths.fire, "sound/weapons/knife/knife_slash1.wav");
    assert_eq!(paths.reload, "");
}

#[test]
fn shared_weap_parser_keeps_visual_audio_and_hud_views_consistent() {
    let script = r#"weaponDef {
        client {
            flashSound 2 "sound/mod/fire"
            flashSound "sound/mod/fire extra.wav"
            reloadSound "sound/mod/reload custom.wav"
            weaponIcon "icons/mod_mp40"
            weaponIconScale bogus
            modModel 6 "models/out_of_range.md3"
            unknownBlock {
                nested { foo 1 2 3 }
            }
            firstPerson {
                model "models/weapons2/mp40/v_mp40.md3"
                flashScale nope
                weaponLink {
                    part 9 { tag "tag_bad" model "models/bad.md3" }
                    part 0 { tag "tag_barrel" model "models/weapons2/mp40/v_barrel.md3" }
                }
            }
            thirdPerson {
                model "models/weapons2/mp40/ss_mp40.md3"
            }
        }
    }"#;

    let parsed_file = WeaponFile::parse_with_diagnostics(script).unwrap();
    let (parsed_override, override_diags) =
        WeaponAssetOverride::parse_weap_with_diagnostics(script).unwrap();

    assert_eq!(
        parsed_override,
        WeaponAssetOverride::from(&parsed_file.file)
    );
    assert_eq!(override_diags, parsed_file.diagnostics);
    assert!(
        !parsed_file.diagnostics.is_empty(),
        "malformed optional fields must produce diagnostics"
    );
    assert_eq!(
        parsed_file.file.sounds.flash,
        vec![
            "sound/mod/fire1.wav".to_owned(),
            "sound/mod/fire2.wav".to_owned(),
            "sound/mod/fire extra.wav".to_owned(),
        ]
    );
    assert_eq!(
        parsed_file.file.first_person.model.as_deref(),
        Some("models/weapons2/mp40/v_mp40.md3")
    );
    assert_eq!(parsed_file.file.first_person.parts.len(), 1);
    assert_eq!(parsed_file.file.first_person.parts[0].index, 0);

    let mut table_a = WeaponAssetTable::new();
    table_a.load_weap_text(WeaponId::Mp40, script).unwrap();
    let mut table_b = WeaponAssetTable::new();
    table_b.set_from_weapon_file(WeaponId::Mp40, &parsed_file.file);
    assert_eq!(table_a, table_b);
    assert_eq!(
        table_a.fire_sound_variant(WeaponId::Mp40, 0),
        Some("sound/mod/fire1.wav")
    );
    assert_eq!(
        table_a.fire_sound_variant(WeaponId::Mp40, 1),
        Some("sound/mod/fire2.wav")
    );
    assert_eq!(
        table_a.fire_sound_variant(WeaponId::Mp40, 2),
        Some("sound/mod/fire extra.wav")
    );
    assert_eq!(
        table_a.reload_sound(WeaponId::Mp40),
        Some("sound/mod/reload custom.wav")
    );
    assert_eq!(table_a.weapon_icon(WeaponId::Mp40), Some("icons/mod_mp40"));
    // Malformed weaponIconScale keeps the stock fallback scale instead of failing the file.
    assert_eq!(table_a.weapon_icon_scale(WeaponId::Mp40), 2.0);
}
