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

use etgold_cgame::weapons::{WeaponAssetOverride, WeaponDef, WeaponId, weap_file_path};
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
        let sounds = WeaponAssetOverride::parse_weap(text)?;
        Ok(Self {
            view: view_model(text, "firstperson"),
            world: view_model(text, "thirdperson"),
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

/// `.weap` tokens (`//` and `/* */` comments stripped, quotes removed).
fn tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            '"' => {
                let mut s = String::new();
                for c in chars.by_ref() {
                    if c == '"' || c == '\n' {
                        break;
                    }
                    s.push(c);
                }
                out.push(s);
            }
            '{' | '}' => out.push(c.to_string()),
            c => {
                let mut s = c.to_string();
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() || n == '{' || n == '}' || n == '"' {
                        break;
                    }
                    s.push(n);
                    chars.next();
                }
                out.push(s);
            }
        }
    }
    out
}

/// `model` inside the `client { <block> { ... } }` sub-block (`firstPerson` / `thirdPerson`).
fn view_model(text: &str, block: &str) -> String {
    let toks = tokens(text);
    let mut stack: Vec<String> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let tok = toks[i].to_ascii_lowercase();
        if tok == "}" {
            stack.pop();
        } else if toks.get(i + 1).map(String::as_str) == Some("{") {
            stack.push(tok);
            i += 1;
        } else if tok == "model"
            && stack.last().map(String::as_str) == Some(block)
            && let Some(path) = toks.get(i + 1)
        {
            return path.clone();
        }
        i += 1;
    }
    String::new()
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
