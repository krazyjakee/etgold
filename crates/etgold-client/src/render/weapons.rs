//! Weapon render assets (`CG_RegisterWeapon`): `weapons/<name>.weap` + `weapon.cfg` per weapon
//! and shared `.md3` / `.mdc` / `.skin` caches; third-person held weapons live in [`held`],
//! fire detection and muzzle anchors in [`fire`].

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::weapons::{
    WeaponId, mod_weapon_metadata_for, weap_file_paths_for, weapon_id_or_mod_fallback_for,
};
use etgold_models::{Md3Model, SkinMapping, WeaponAnimation, WeaponFile, load_weapon_config};
use etgold_physics::GameProfile;
use etgold_vfs::Vfs;
use tracing::debug;

use super::models::{ModelMaterial, Q3ModelAssetCtx, md3_parts_q3_or_custom};
use super::presets::VisualPreset;

mod clearance;
mod fire;
mod held;

pub(crate) use clearance::RifleBounds;
pub use fire::{
    EjectBrassFunc, FirstPersonBrass, MountedGunAnchor, MuzzleAnchor, MuzzleAnchors,
    ThirdPersonBrass, entity_fired_this_frame, et_anchor_to_bevy, muzzle_flash_shooter,
    record_fire_hands_system, record_muzzle_anchors_system,
};
pub(crate) use held::position_leaning_rifles_system;
pub use held::{
    HeldWeaponAssetParams, held_ammo_custom_shader, select_team_skin, syringe_custom_shader,
    third_person_skin, update_held_weapons_system,
};

/// Static meshes + materials of a model at frame 0 ([`Q3EnhancedMaterial`] for scripted and
/// bare-texture surfaces alike, so held weapons get the Classic in-shader grading).
pub type ModelParts = Arc<Vec<(Handle<Mesh>, ModelMaterial)>>;

/// `MUZZLE_FLASH_TIME` (ms).
pub const MUZZLE_FLASH_TIME_MS: i32 = 30;
/// `SYRINGE_VISUAL_RECOVERY_TIME` (`cg_weapons.c:38`): duration (ms) after reviving a teammate
/// during which `WP_MEDIC_SYRINGE` displays `modModels[1]`.
const SYRINGE_VISUAL_RECOVERY_TIME_MS: i32 = 650;

/// `EF_NODRAW`.
pub const EF_NODRAW: i32 = 0x0000_0040;
/// `EF_PRONE_MOVING`.
pub const EF_PRONE_MOVING: i32 = etgold_physics::EntityFlags::PRONE_MOVING.bits() as i32;
/// `WP_FLAMETHROWER` (`weapon_t`).
pub const WP_FLAMETHROWER: i32 = WeaponId::Flamethrower.as_i32();

/// `CG_AddPlayerWeapon` (`cg_weapons.c:2557`): `WP_FLAMETHROWER` never draws a muzzle flash MD3
/// model (its nozzle renders flame chunks / pilot light instead).
#[must_use]
pub const fn weapon_draws_muzzle_flash_model(weapon: i32) -> bool {
    weapon != WP_FLAMETHROWER
}

/// Whether `now_ms` is inside the `[0, MUZZLE_FLASH_TIME_MS)` window after `fired_ms`
/// (`cg.time - cent->firedTime < MUZZLE_FLASH_TIME`, guarding against backward clock jumps).
#[must_use]
pub const fn muzzle_flash_active(fired_ms: Option<i32>, now_ms: i32) -> bool {
    match fired_ms {
        Some(t) => {
            let dt = now_ms.wrapping_sub(t);
            dt >= 0 && dt < MUZZLE_FLASH_TIME_MS
        }
        None => false,
    }
}

/// Deterministic per-frame muzzle flash roll in `[-10°, +10°]` (`angles[ROLL] = crandom() * 10`,
/// `cg_weapons.c:2409`, `2926`).
#[must_use]
pub fn muzzle_flash_roll_deg(now_ms: i32, salt: i32) -> f32 {
    let hash = now_ms
        .wrapping_mul(7919)
        .wrapping_add(salt.wrapping_mul(104_729));
    (hash.rem_euclid(2001) as f32) / 100.0 - 10.0
}

/// Deterministic ET:Legacy muzzle flash dlight intensity flicker (`1.25 + (rand() & 31) / 128.0`,
/// `cg_weapons.c:2639`).
#[must_use]
pub fn muzzle_flash_dlight_jitter(now_ms: i32, salt: i32) -> f32 {
    let bits = (now_ms
        .wrapping_mul(16_645)
        .wrapping_add(salt.wrapping_mul(31_337))
        .rotate_right(5))
        & 31;
    1.25 + (bits as f32) / 128.0
}

/// `bg_weapontable[].weapFile`: the `weapons/<name>.weap` stem for a `weapon_t`.
#[must_use]
pub const fn weap_file_name(weapon: i32) -> Option<&'static str> {
    match WeaponId::from_i32(weapon) {
        Some(id) => etgold_cgame::weapons::weap_file_name(id),
        None => None,
    }
}

/// `.weap` path for a `weapon_t`.
#[must_use]
pub fn weap_file_path(weapon: i32) -> Option<String> {
    WeaponId::from_i32(weapon).and_then(etgold_cgame::weapons::weap_file_path)
}

/// Stock `missileModel` for weapons whose `.weap` is missing (pak0 / legacy data).
#[must_use]
const fn missile_model_fallback(weapon: i32) -> Option<&'static str> {
    Some(match weapon {
        4 | 17 => "models/ammo/grenade1.md3",
        9 => "models/weapons2/grenade/pineapple.md3",
        5 | 53 => "models/ammo/rocket/rocket.md3",
        15 => "models/multiplayer/dynamite/dynamite.md3",
        22 => "models/multiplayer/smokegrenade/smokegrenade.md3",
        26 => "models/multiplayer/landmine/landmine.md3",
        27 => "models/multiplayer/satchel/satchel_world.md3",
        29 => "models/multiplayer/smokebomb/smokebomb.md3",
        34 | 43 | 51 | 52 => "models/multiplayer/mortar/mortar_shell.md3",
        // In stock W:ET & ET:Legacy (`weapons/gpg40.weap`), `v_kar98_scope.md3` is literally the
        // Kar98 rifle-grenade projectile model (surface `grenade_scope`, texture `grenade.tga`);
        // the actual Kar98 scope model is `v_kar98_scope2.mdc`.
        37 => "models/multiplayer/kar98/v_kar98_scope.md3",
        38 => "models/multiplayer/m1_garand/m1_garand_prj.md3",
        _ => return None,
    })
}

/// Stock fallback `(first_person_flash, third_person_flash, flash_dlight_color)` for non-silenced
/// firearms when the `.weap` file is unavailable. Silenced and flashless weapons return `None`.
#[must_use]
const fn stock_flash_fallback(weapon: i32) -> Option<(&'static str, &'static str, [f32; 3])> {
    Some(match weapon {
        2 => (
            "models/weapons2/luger/v_luger_flash.mdc",
            "models/weapons2/luger/luger_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        3 => (
            "models/weapons2/mp40/v_mp40_flash.mdc",
            "models/weapons2/mp40/mp40_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        5 | 53 => (
            "models/weapons2/panzerfaust/v_pf_flash.mdc",
            "models/weapons2/panzerfaust/pf_flash.mdc",
            [0.75, 0.3, 0.0],
        ),
        7 => (
            "models/weapons2/colt/v_colt_flash.mdc",
            "models/weapons2/colt/colt_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        8 => (
            "models/weapons2/thompson/v_thompson_flash.mdc",
            "models/weapons2/thompson/thompson_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        23 | 31 | 41 => (
            "models/multiplayer/kar98/v_kar98_flash.mdc",
            "models/multiplayer/kar98/kar98_3rd_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        24 | 25 | 40 => (
            "models/multiplayer/m1_garand/v_m1_garand_flash.mdc",
            "models/multiplayer/m1_garand/m1_garand_3rd_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        30 | 47 | 49 | 50 => (
            "models/multiplayer/mg42/v_mg42_flash.mdc",
            "models/multiplayer/mg42/mg42_3rd_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        32 | 42 => (
            "models/weapons2/fg42/v_fg42_flash.mdc",
            "models/weapons2/fg42/fg42_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        35 => (
            "models/weapons2/akimbo_colt/v_akimbo_colt_flash.mdc",
            "models/weapons2/colt/colt_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        36 => (
            "models/weapons2/akimbo_luger/v_akimbo_luger_flash.mdc",
            "models/weapons2/luger/luger_flash.mdc",
            [1.0, 0.6, 0.23],
        ),
        _ => return None,
    })
}

/// `.weap` contents synthesised from the cgame weapon table when the file is missing.
#[must_use]
pub fn fallback_weapon_file(weapon: i32) -> WeaponFile {
    let mut file = WeaponFile::default();
    if let Some(def) = WeaponId::from_i32(weapon).map(WeaponId::def) {
        let non_empty = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        file.first_person.model = non_empty(def.viewmodel_path);
        file.third_person.model = non_empty(def.worldmodel_path);
        file.pickup_model = non_empty(def.worldmodel_path);
    }
    file.missile_model = missile_model_fallback(weapon).map(str::to_owned);
    file.missile_trail_func = match weapon {
        5 | 53 => Some("RocketTrail".to_owned()),
        4 | 9 | 17 | 29 | 34 | 37 | 38 | 43 | 51 | 52 => Some("GrenadeTrail".to_owned()),
        13 | 22 | 26 => Some("PyroSmokeTrail".to_owned()),
        15 => Some("DynamiteTrail".to_owned()),
        _ => None,
    };
    if matches!(weapon, 5 | 53) {
        file.missile_dlight = Some(200.0);
        file.missile_dlight_color = Some([0.75, 0.3, 0.0]);
    }
    if let Some((fp_flash, tp_flash, dlight_color)) = stock_flash_fallback(weapon) {
        file.first_person.flash_model = Some(fp_flash.to_owned());
        file.third_person.flash_model = Some(tp_flash.to_owned());
        file.flash_dlight_color = Some(dlight_color);
    }
    file
}

/// Parsed per-weapon render data.
#[derive(Debug, Clone, Default)]
pub struct WeaponAssets {
    /// `.weap` contents (or [`fallback_weapon_file`]).
    pub file: WeaponFile,
    /// `weapon.cfg` animations (empty = rest pose).
    pub anims: Vec<WeaponAnimation>,
    /// Use the borrowed rig's part visibility rules without changing the held weapon.
    pub(crate) viewmodel_override: Option<WeaponId>,
}

impl WeaponAssets {
    // A viewmodel needs its animated carrier and either a gun or linked weapon parts.
    // A pickup or third-person mesh has no first-person attachment transform.
    fn has_launcher_rig(&self, mut loadable: impl FnMut(&str) -> bool) -> bool {
        let view = &self.file.first_person;
        self.file.hands_model.as_deref().is_some_and(&mut loadable)
            && match view.model.as_deref() {
                Some(model) => loadable(model),
                None => view.parts.iter().any(|part| loadable(&part.model)),
            }
    }

    fn use_viewmodel(&mut self, weapon: WeaponId, source: &Self) {
        self.viewmodel_override = Some(weapon);
        self.file.hands_model.clone_from(&source.file.hands_model);
        self.file.first_person.clone_from(&source.file.first_person);
        self.file
            .weapon_config
            .clone_from(&source.file.weapon_config);
        self.file.offset = source.file.offset;
        self.file.fore_shorten = source.file.fore_shorten;
        self.anims.clone_from(&source.anims);
    }

    /// Third-person (held) model path.
    #[must_use]
    fn third_person_model(&self) -> Option<&str> {
        self.file
            .third_person
            .model
            .as_deref()
            .or(self.file.pickup_model.as_deref())
    }

    /// A mounted weapon script may reference a mesh its pack doesn't ship. Resolve once
    /// so prewarming, rifle clearance, both hands and attachment tags all use the same mesh.
    fn resolve_held_model(&mut self, weapon: i32, mut loadable: impl FnMut(&str) -> bool) {
        let Some(requested) = self.third_person_model() else {
            return;
        };
        if loadable(requested) {
            return;
        }

        // Prefer a model authored for the hand socket over the pickup. Extended mod slots
        // have no stock model of their own, so only consider their script's pickup.
        let stock = WeaponId::from_i32(weapon)
            .map(|id| id.def().worldmodel_path)
            .filter(|path| !path.is_empty());
        let pickup = self.file.pickup_model.as_deref();
        // Some stock scripts repeat the missing held path for the pickup. The
        // corresponding item can still have an independent world mesh (#275).
        // Slot 1 is the first-person rig and must never go on a hand socket.
        let item = etgold_cgame::items::BG_ITEMLIST.iter().find(|item| {
            item.item_type == etgold_cgame::items::ItemType::Weapon && item.raw_weapon == weapon
        });
        let replacement = [
            stock,
            pickup,
            item.and_then(|i| i.model()),
            item.map(|i| i.world_model[2]),
        ]
        .into_iter()
        .flatten()
        .find(|path| !path.is_empty() && !path.eq_ignore_ascii_case(requested) && loadable(path));
        tracing::warn!(
            weapon,
            requested,
            ?stock,
            ?pickup,
            ?replacement,
            "third-person weapon model unavailable"
        );
        if let Some(path) = replacement {
            self.file.third_person.model = Some(path.to_owned());
        }
    }
}

/// Weapon definitions plus shared model / skin / static-mesh caches.
#[derive(Resource, Default)]
pub struct WeaponAssetCache {
    vfs_id: usize,
    vfs_sig: u64,
    /// Active server game profile used to resolve extended mod weapons (`56..64`).
    game_profile: GameProfile,
    /// `(map_ptr, texture_epoch, preset)` that GPU [`Self::parts`] handles were built against:
    /// any change flushes GPU handles while preserving CPU `.weap`/`.md3`/`.skin` caches.
    gpu_state: Option<(usize, u64, VisualPreset)>,
    weapons: HashMap<i32, Arc<WeaponAssets>>,
    models: HashMap<String, Option<Arc<Md3Model>>>,
    skins: HashMap<String, Option<Arc<SkinMapping>>>,
    parts: HashMap<(String, String, String, usize), Option<ModelParts>>,
}

impl WeaponAssetCache {
    /// Returns `true` when this cache is already synchronized to `vfs` (allowing callers to avoid
    /// mutably dereferencing `ResMut<WeaponAssetCache>` on steady frames).
    #[must_use]
    pub fn is_synced_with_vfs(&self, vfs: &Arc<Vfs>) -> bool {
        Arc::as_ptr(vfs) as usize == self.vfs_id
    }

    /// Drops cached weapons when the mounted VFS's active pak set changes, while preserving CPU
    /// weapon/model/skin caches across VFS rebuilds with identical active paks.
    pub fn sync_vfs(&mut self, vfs: &Arc<Vfs>) {
        let id = Arc::as_ptr(vfs) as usize;
        if id == self.vfs_id {
            return;
        }
        let sig = super::bsp_loader::vfs_content_signature(vfs);
        if self.vfs_sig != 0 && self.vfs_sig != sig {
            let game_profile = self.game_profile;
            *self = Self {
                vfs_id: id,
                vfs_sig: sig,
                game_profile,
                ..Self::default()
            };
        } else {
            self.vfs_id = id;
            self.vfs_sig = sig;
        }
    }

    /// Updates the active [`GameProfile`] and flushes cached weapon definitions if it changed
    /// (extended mod slots `56..64` map to different weapons across Jaymod, silEnT, ETJump, and
    /// No Quarter).
    pub fn sync_game_profile(&mut self, game: GameProfile) {
        if self.game_profile != game {
            self.game_profile = game;
            self.weapons.clear();
        }
    }

    /// Drops cached GPU mesh/material [`Self::parts`] handles whenever the loaded map,
    /// [`super::TextureCache::epoch`] (`vid_restart`), or [`VisualPreset`] changes, while keeping
    /// CPU weapon/model/skin caches warm on the same VFS.
    pub fn sync_gpu_state(&mut self, map_ptr: usize, texture_epoch: u64, preset: VisualPreset) {
        let key = (map_ptr, texture_epoch, preset);
        if self.gpu_state != Some(key) {
            self.gpu_state = Some(key);
            self.parts.clear();
        }
    }

    /// CPU-only copy (definitions, models, skins; no GPU parts) for a background map load.
    #[must_use]
    pub fn staging_copy(&self) -> Self {
        Self {
            vfs_id: self.vfs_id,
            vfs_sig: self.vfs_sig,
            game_profile: self.game_profile,
            gpu_state: None,
            weapons: self.weapons.clone(),
            models: self.models.clone(),
            skins: self.skins.clone(),
            parts: HashMap::new(),
        }
    }

    fn prewarm_model_with_skins(
        &mut self,
        vfs: &Vfs,
        model_path: &str,
        skin_paths: &[Option<&str>],
        shaders: &mut Vec<String>,
    ) {
        let Some(model) = self.model(vfs, model_path) else {
            return;
        };
        let mut loaded_skins: Vec<Arc<SkinMapping>> = Vec::new();
        for path in skin_paths.iter().flatten() {
            if let Some(skin) = self.skin(vfs, path) {
                loaded_skins.push(skin);
            }
        }
        if loaded_skins.is_empty() {
            for idx in 0..model.surfaces.len() {
                if let Some(shader) = model.resolve_shader(idx, None) {
                    shaders.push(shader.to_owned());
                }
            }
            return;
        }
        for skin in &loaded_skins {
            for idx in 0..model.surfaces.len() {
                if let Some(shader) = model.resolve_shader(idx, Some(skin)) {
                    shaders.push(shader.to_owned());
                }
            }
        }
    }

    /// Loads the definitions, third-person/first-person models, team skins, muzzle flashes,
    /// missiles, `modModels`, and hands models of every stock weapon not cached yet (worker side)
    /// and returns their surface shaders so mid-match weapon switches and shots do not stall the
    /// main thread (#122).
    pub fn prewarm_stock(&mut self, vfs: &Vfs) -> Vec<String> {
        let mut shaders = Vec::new();
        for weapon in 1..64 {
            if weap_file_paths_for(self.game_profile, weapon).is_empty() {
                continue;
            }
            let assets = self.weapon(vfs, weapon);
            let file = &assets.file;

            let tp = &file.third_person;
            let tp_skins = [
                tp.skin.as_deref(),
                tp.axis_skin.as_deref(),
                tp.allied_skin.as_deref(),
            ];
            if let Some(model_path) = assets.third_person_model() {
                self.prewarm_model_with_skins(vfs, model_path, &tp_skins, &mut shaders);
            }
            if let Some(pickup) = file.pickup_model.as_deref()
                && tp.model.as_deref() != Some(pickup)
            {
                self.prewarm_model_with_skins(vfs, pickup, &tp_skins, &mut shaders);
            }
            if let Some(flash) = tp.flash_model.as_deref() {
                self.prewarm_model_with_skins(vfs, flash, &[], &mut shaders);
            }

            if let Some(missile) = file.missile_model.as_deref() {
                let missile_skins = [
                    file.missile_axis_skin.as_deref(),
                    file.missile_allied_skin.as_deref(),
                ];
                self.prewarm_model_with_skins(vfs, missile, &missile_skins, &mut shaders);
            }
            if let Some(stand) = file.stand_model.as_deref() {
                self.prewarm_model_with_skins(vfs, stand, &[], &mut shaders);
            }
            for mod_entry in file.mod_models.iter().flatten() {
                let lower = mod_entry.to_ascii_lowercase();
                if lower.ends_with(".md3") || lower.ends_with(".mdc") {
                    self.prewarm_model_with_skins(vfs, mod_entry, &[], &mut shaders);
                } else if !mod_entry.trim().is_empty() {
                    shaders.push(mod_entry.clone());
                }
            }

            if let Some(hands) = file.hands_model.as_deref() {
                self.prewarm_model_with_skins(vfs, hands, &[], &mut shaders);
            }
            let fp = &file.first_person;
            let fp_skins = [
                fp.skin.as_deref(),
                fp.axis_skin.as_deref(),
                fp.allied_skin.as_deref(),
            ];
            if let Some(fp_model) = fp.model.as_deref() {
                self.prewarm_model_with_skins(vfs, fp_model, &fp_skins, &mut shaders);
            }
            if let Some(fp_flash) = fp.flash_model.as_deref() {
                self.prewarm_model_with_skins(vfs, fp_flash, &[], &mut shaders);
            }
            for part in &fp.parts {
                let part_skins = [
                    part.skin.as_deref(),
                    part.axis_skin.as_deref(),
                    part.allied_skin.as_deref(),
                ];
                self.prewarm_model_with_skins(vfs, &part.model, &part_skins, &mut shaders);
            }
        }
        shaders.sort_unstable();
        shaders.dedup();
        shaders
    }

    /// Adopts what a background map load pre-warmed in its [`Self::staging_copy`].
    pub fn absorb_staged(&mut self, staged: Self) {
        if staged.vfs_id != self.vfs_id && (self.vfs_sig == 0 || staged.vfs_sig != self.vfs_sig) {
            return;
        }
        let same_profile = staged.game_profile == self.game_profile;
        for (key, value) in staged.weapons {
            // Extended mod weapon slots (`>= 56`) map to different weapons per `GameProfile`
            // (e.g. slot `58` is Throwing Knife in default/Jaymod vs BAR in No Quarter, slot `59`
            // is PPSh-41 in silEnT vs BAR Deployed in No Quarter). Never poison them from a
            // staged cache prewarmed under a different profile.
            if key >= 56 && !same_profile {
                continue;
            }
            self.weapons.entry(key).or_insert(value);
        }
        for (key, value) in staged.models {
            self.models.entry(key).or_insert(value);
        }
        for (key, value) in staged.skins {
            self.skins.entry(key).or_insert(value);
        }
    }

    /// Weapon definition for `weapon` (loaded once).
    pub fn weapon(&mut self, vfs: &Vfs, weapon: i32) -> Arc<WeaponAssets> {
        if let Some(w) = self.weapons.get(&weapon) {
            return Arc::clone(w);
        }
        let fallback_id = weapon_id_or_mod_fallback_for(self.game_profile, weapon);
        let fallback = fallback_weapon_file(fallback_id.map_or(weapon, WeaponId::as_i32));
        let paths = weap_file_paths_for(self.game_profile, weapon);
        let mut loaded_from_weap = None;
        let mut loaded_path: Option<&str> = None;
        for path in &paths {
            match WeaponFile::load_from_vfs_with_diagnostics(vfs, path) {
                Ok(parsed) => {
                    for diag in &parsed.diagnostics {
                        debug!(
                            path,
                            line = diag.line,
                            message = %diag.message,
                            "weapon file diagnostic"
                        );
                    }
                    loaded_from_weap = Some(parsed.file);
                    loaded_path = Some(path.as_str());
                    break;
                }
                Err(err) => {
                    debug!(path, %err, "weapon file unavailable, trying next candidate");
                }
            }
        }
        // For extended mod weapons (`>= 56`) whose custom `.weap` (or `handsModel`) is absent from
        // the mounted `.pk3`s, inherit the full rigged fallback stock weapon assets (hands,
        // `weapon.cfg`, `tag_weapon`, parts) rather than rendering a bare gun model at `(0,0,0)`.
        let has_usable_rig = loaded_from_weap.as_ref().is_some_and(|f| {
            f.hands_model
                .as_deref()
                .is_some_and(|p| self.model(vfs, p).is_some())
        });
        if weapon >= 56
            && !has_usable_rig
            && let Some(meta) = mod_weapon_metadata_for(self.game_profile, weapon)
        {
            tracing::debug!(
                weapon,
                game = ?self.game_profile,
                ?paths,
                loaded_path,
                fallback = ?meta.fallback_weapon,
                "mod weapon .weap or handsModel unavailable; using stock fallback rig"
            );
            let fallback_assets = self.weapon(vfs, meta.fallback_weapon.as_i32());
            self.weapons.insert(weapon, Arc::clone(&fallback_assets));
            return fallback_assets;
        }
        if weapon >= 56 {
            tracing::debug!(
                weapon,
                game = ?self.game_profile,
                loaded_path,
                hands = ?loaded_from_weap.as_ref().and_then(|f| f.hands_model.as_deref()),
                fp_model = ?loaded_from_weap.as_ref().and_then(|f| f.first_person.model.as_deref()),
                "loaded custom mod weapon .weap rig"
            );
        }
        let mut file = loaded_from_weap.unwrap_or_else(|| fallback.clone());
        if file.missile_model.is_none() {
            file.missile_model = fallback.missile_model;
        }
        if file.third_person.model.is_none() {
            file.third_person.model = fallback.third_person.model;
        }
        if file.hands_model.is_none() && file.first_person.model.is_none() {
            file.first_person.model = fallback.first_person.model;
        }
        let anims = file
            .weapon_config
            .as_deref()
            .and_then(|cfg| {
                load_weapon_config(vfs, cfg)
                    .map_err(|err| debug!(cfg, %err, "weapon.cfg unavailable"))
                    .ok()
            })
            .unwrap_or_default();
        let mut assets = WeaponAssets {
            file,
            anims,
            viewmodel_override: None,
        };
        // Vanilla installations lack the Legacy Bazooka. Borrow only the first-person
        // Panzerfaust rig, preserving Bazooka pickups, missiles and third-person assets.
        if weapon == WeaponId::Bazooka.as_i32()
            && !assets.has_launcher_rig(|path| self.model(vfs, path).is_some())
        {
            let stock = self.weapon(vfs, WeaponId::Panzerfaust.as_i32());
            if stock.has_launcher_rig(|path| self.model(vfs, path).is_some()) {
                assets.use_viewmodel(WeaponId::Panzerfaust, &stock);
            }
        }
        assets.resolve_held_model(weapon, |path| self.model(vfs, path).is_some());
        let assets = Arc::new(assets);
        self.weapons.insert(weapon, Arc::clone(&assets));
        assets
    }

    /// Vertex model (`.md3`, falling back to `.mdc`), loaded once.
    pub fn model(&mut self, vfs: &Vfs, path: &str) -> Option<Arc<Md3Model>> {
        self.models
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| {
                Md3Model::load_from_vfs(vfs, path)
                    .map_err(|err| debug!(path, %err, "failed to load weapon model"))
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }

    /// `.skin` file, loaded once.
    pub fn skin(&mut self, vfs: &Vfs, path: &str) -> Option<Arc<SkinMapping>> {
        self.skins
            .entry(path.to_ascii_lowercase())
            .or_insert_with(|| SkinMapping::load_from_vfs(vfs, path).ok().map(Arc::new))
            .clone()
    }

    /// Frame-0 meshes + materials of `path` with an optional `.skin`, built once.
    pub fn static_parts(
        &mut self,
        path: &str,
        skin: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<ModelParts> {
        self.static_parts_frame_custom(path, 0, skin, None, ctx)
    }

    /// Meshes + materials of `path` at `frame` with optional `.skin` and `customShader` override
    /// (falling back to the model's own surface shaders if the override resolves nothing).
    fn static_parts_frame_custom(
        &mut self,
        path: &str,
        frame: usize,
        skin: Option<&str>,
        custom_shader: Option<&str>,
        ctx: &mut Q3ModelAssetCtx<'_>,
    ) -> Option<ModelParts> {
        let key = (
            path.to_ascii_lowercase(),
            skin.unwrap_or_default().to_ascii_lowercase(),
            custom_shader.unwrap_or_default().to_ascii_lowercase(),
            frame,
        );
        if let Some(cached) = self.parts.get(&key) {
            return cached.clone();
        }
        let vfs = ctx.vfs?;
        let model = self.model(vfs, path);
        let skin = skin.and_then(|s| self.skin(vfs, s));
        let parts = model.and_then(|m| {
            let clamped = frame.min(m.frames.len().saturating_sub(1));
            let built = md3_parts_q3_or_custom(&m, clamped, skin.as_deref(), custom_shader, ctx);
            (!built.is_empty()).then(|| Arc::new(built))
        });
        self.parts.insert(key, parts.clone());
        parts
    }
}

#[cfg(test)]
mod tests;
