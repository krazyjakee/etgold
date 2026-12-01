//! Runtime loading of stock W:ET HUD / menu art (`gfx/hud/*`, `gfx/2d/*`, `ui/assets/*`, ...)
//! and `fonts/*.dat` glyph atlases straight from the user's mounted VFS (Issues #44, #46).
//!
//! Nothing here is bundled: every image is read from the user's own `pak0.pk3` (or a mod
//! override) when a [`MapVfsResource`] is mounted. Missing files simply leave the slot empty
//! and the procedural `bevy_ui` / egui fallback visible.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock};

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy_egui::{EguiContexts, EguiTextureHandle, EguiUserTextures, egui};
use etgold_shader::{BlendFactor, BlendFunc};
use etgold_vfs::Vfs;
use image::{ImageFormat, ImageReader, Limits, RgbaImage};

use crate::render::MapVfsResource;
use crate::render::image_quality::{
    build_texture_image_from_raw, mip_chain_total_bytes, mip_level_count,
};
use crate::ui::fonts::{
    ET_HUD_FONT_DAT, ET_HUD_SMALL_FONT_DAT, ET_MENU_FONT_DAT, ET_MENU_SMALL_FONT_DAT, EtVfsFonts,
    LoadedEtFont, parse_et_font_dat,
};
use crate::ui::state::{PlayerClass, Team};

/// Image extensions searched (in Q3 / W:ET priority order) for extension-less shader names.
pub const IMAGE_EXTENSIONS: [&str; 4] = ["tga", "jpg", "jpeg", "png"];

/// Every stock HUD / menu image the UI may display (extension-less, like shader names).
pub const UI_VFS_IMAGE_PATHS: &[&str] = &[
    // Bottom-left / bottom-right vitals.
    "gfx/hud/ic_health",
    "gfx/hud/ic_stamina",
    "gfx/hud/ic_power",
    "ui/assets/hudsprint",
    // Popup messages / kill feed.
    "gfx/hud/pm_death",
    "gfx/hud/pm_constallied",
    "gfx/hud/pm_constaxis",
    // Fireteam letters.
    "gfx/hud/fireteam/fireteam1",
    "gfx/hud/fireteam/fireteam2",
    "gfx/hud/fireteam/fireteam3",
    "gfx/hud/fireteam/fireteam4",
    "gfx/hud/fireteam/fireteam5",
    "gfx/hud/fireteam/fireteam6",
    // Rank insignia (rank 1..=10 -> rank2..rank11).
    "gfx/hud/ranks/rank2",
    "gfx/hud/ranks/rank3",
    "gfx/hud/ranks/rank4",
    "gfx/hud/ranks/rank5",
    "gfx/hud/ranks/rank6",
    "gfx/hud/ranks/rank7",
    "gfx/hud/ranks/rank8",
    "gfx/hud/ranks/rank9",
    "gfx/hud/ranks/rank10",
    "gfx/hud/ranks/rank11",
    // Compass ring + rotating dial.
    "gfx/2d/compass",
    "gfx/2d/compass2",
    // `cg_drawCrosshair` 0..9 (+ `_alt` overlay layers).
    "gfx/2d/crosshaira",
    "gfx/2d/crosshairb",
    "gfx/2d/crosshairc",
    "gfx/2d/crosshaird",
    "gfx/2d/crosshaire",
    "gfx/2d/crosshairf",
    "gfx/2d/crosshairg",
    "gfx/2d/crosshairh",
    "gfx/2d/crosshairi",
    "gfx/2d/crosshairj",
    "gfx/2d/crosshaira_alt",
    "gfx/2d/crosshairb_alt",
    "gfx/2d/crosshairf_alt",
    "gfx/2d/crosshairg_alt",
    "gfx/2d/crosshairh_alt",
    "gfx/2d/crosshairi_alt",
    "gfx/2d/crosshairj_alt",
    // Class / team emblems.
    "gfx/limbo/ic_soldier",
    "gfx/limbo/ic_medic",
    "gfx/limbo/ic_engineer",
    "gfx/limbo/ic_fieldops",
    "gfx/limbo/ic_covertops",
    "gfx/limbo/flag_axis",
    "gfx/limbo/flag_allied",
    // Debriefing victory banners & skill medals (`cg_debriefing.c`, #317).
    "ui/assets/portraits/axis_win_flag",
    "ui/assets/portraits/allies_win_flag",
    "ui/assets/portraits/text_axis",
    "ui/assets/portraits/text_allies",
    "ui/assets/portraits/text_win",
    "gfx/limbo/medal_back",
    "gfx/limbo/medals00",
    "gfx/limbo/medals01",
    "gfx/limbo/medals02",
    "gfx/limbo/medals03",
    "gfx/limbo/medals04",
    "gfx/limbo/medals05",
    "gfx/limbo/medals06",
    // Weapon silhouettes.
    "icons/iconw_knife_1_select",
    "icons/iconw_knife_kbar_1_select",
    "icons/iconw_luger_1_select",
    "icons/iconw_colt_1_select",
    "icons/iconw_akimbolugers_1_select",
    "icons/iconw_akimbocolts_1_select",
    "icons/iconw_silencer_1_select",
    "icons/iconw_silencedluger_1_select",
    "icons/iconw_silencedcolt_1_select",
    "icons/iconw_silencedakimbolugers_1_select",
    "icons/iconw_silencedakimbocolts_1_select",
    "icons/iconw_mp40_1_select",
    "icons/iconw_thompson_1_select",
    "icons/iconw_sten_1_select",
    "icons/iconw_fg42_1_select",
    "icons/iconw_m1_garand_1_select",
    "icons/iconw_m1_garand_gren_1_select",
    "icons/iconw_mauser_1_select",
    "icons/iconw_kar98_1_select",
    "icons/iconw_kar98_gren_1_select",
    "icons/iconw_panzerfaust_1_select",
    "icons/iconw_bazooka_1_select",
    "icons/iconw_flamethrower_1_select",
    "icons/iconw_mg42_1_select",
    "icons/iconw_browning_1_select",
    "icons/iconw_mortar_1_select",
    "icons/iconw_mortar_ax_1_select",
    "icons/iconw_mp34_1_select",
    "icons/iconw_syringe_1_select",
    "icons/iconw_syringe2_1_select",
    "icons/iconw_medheal_select",
    "icons/iconw_ammopack_1_select",
    "icons/iconw_pliers_1_select",
    "icons/iconw_dynamite_1_select",
    "icons/iconw_landmine_1_select",
    "icons/iconw_satchel_1_select",
    "icons/iconw_radio_1_select",
    "icons/iconw_smokegrenade_1_select",
    "icons/iconw_binoculars_1_select",
    "icons/iconw_grenade_1_select",
    "icons/iconw_pineapple_1_select",
    // Main menu backdrop & branding (`ui/global.menu`, `ui/main.menu`, `ui/ingame_main.menu`).
    "textures/skies_sd/wurzburg_clouds",
    "ui/assets/clouds",
    "ui/assets/background_mask",
    "ui/assets/blackgrad",
    "ui/assets/et_logo_huge",
    "ui/assets/et_logo",
    "ui/assets/logo_sd",
    "ui/assets/logo_atvi",
    "ui/assets/logo_id",
    // Connecting / loading screen vintage Europe campaign map (`ui_loadpanel.c`).
    "gfx/loading/camp_map",
    // Server browser filter & tri-state checkbox icons (`ui/playonline.menu`).
    "ui/assets/check",
    "ui/assets/check_no",
    "ui/assets/check_not",
    "ui/assets/filter_map",
    "ui/assets/filter_emptyfull",
    "ui/assets/filter_pass",
    "ui/assets/filter_ff",
    "ui/assets/filter_lives",
    "ui/assets/filter_weap",
    "ui/assets/filter_antilag",
    "ui/assets/filter_balance",
    "ui/assets/filter_pb",
    "ui/assets/filter_bots",
    // ET:Legacy mod icons (`ui/playonline.menu`).
    "ui/assets/mod_legacy",
    "ui/assets/mod_etmain",
    "ui/assets/mod_etpub",
    "ui/assets/mod_jaymod",
    "ui/assets/mod_nq",
    "ui/assets/mod_nitmod",
    "ui/assets/mod_silent",
    "ui/assets/mod_etjump",
    "ui/assets/mod_etrun",
    "ui/assets/mod_tc",
    "ui/assets/mod_tjmod",
    "ui/assets/mod_etnam",
    "ui/assets/mod_unknown",
];

/// Non-`ui/assets/` and non-`gfx/loading/` menu / debriefing art paths that must always load from
/// base `etmain` stock assets so game mods cannot reskin ETGold's menus, backdrops, or debriefing.
const MENU_ONLY_EXTRA_PATHS: &[&str] = &[
    "textures/skies_sd/wurzburg_clouds",
    "textures/skies_sd/ydnar_lightning",
    "gfx/limbo/medal_back",
    "gfx/limbo/medals00",
    "gfx/limbo/medals01",
    "gfx/limbo/medals02",
    "gfx/limbo/medals03",
    "gfx/limbo/medals04",
    "gfx/limbo/medals05",
    "gfx/limbo/medals06",
];

/// Returns `true` when `path` is a menu or non-HUD UI image that must only load from base
/// `etmain` assets (never overridden by game mods).
///
/// In-game HUD assets (including `ui/assets/hudsprint`, `gfx/hud/*`, `gfx/2d/*`, `icons/*`,
/// `gfx/misc/*`, `sprites/*`, and HUD class/team/command-map icons) return `false` so mods may
/// still customize in-game HUDs.
#[must_use]
pub fn is_menu_ui_image_path(path: &str) -> bool {
    let key = image_key(path);
    if key == "ui/assets/hudsprint" {
        return false;
    }
    key.starts_with("ui/assets/")
        || key.starts_with("gfx/loading/")
        || MENU_ONLY_EXTRA_PATHS.contains(&key.as_str())
}

/// `true` when `path` already equals [`image_key`]`(path)`, so lookups can skip the allocating
/// normalization.
fn is_canonical_key(path: &str) -> bool {
    let plain = path
        .bytes()
        .all(|b| !b.is_ascii_uppercase() && b != b'\\' && !b.is_ascii_whitespace());
    let has_ext = path.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && !ext.contains('/')
            && IMAGE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
    });
    plain && !has_ext && !path.starts_with('/')
}

/// Normalizes a VFS image key: forward slashes, lowercase, no extension, no leading `/`.
#[must_use]
pub fn image_key(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let path = path.trim_start_matches('/');
    let stem = match path.rsplit_once('.') {
        Some((stem, ext))
            if !stem.is_empty()
                && !ext.contains('/')
                && IMAGE_EXTENSIONS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(ext)) =>
        {
            stem
        }
        _ => path,
    };
    stem.to_ascii_lowercase()
}

/// Candidate VFS file names for an image reference, in lookup order: the exact path first (if
/// it already has a known extension), then the extension-less stem with each of
/// [`IMAGE_EXTENSIONS`] (Q3 `R_FindImageFile` behaviour, so a `.jpg` mod override still loads).
#[must_use]
pub fn candidate_image_paths(path: &str) -> Vec<String> {
    let clean = path.trim().replace('\\', "/");
    let clean = clean.trim_start_matches('/');
    if clean.is_empty() {
        return Vec::new();
    }
    let has_ext = clean.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && !ext.contains('/')
            && IMAGE_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
    });
    let stem = if has_ext {
        clean.rsplit_once('.').map_or(clean, |(stem, _)| stem)
    } else {
        clean
    };

    let mut out = Vec::with_capacity(IMAGE_EXTENSIONS.len() + 1);
    if has_ext {
        out.push(clean.to_owned());
    }
    for ext in IMAGE_EXTENSIONS {
        let candidate = format!("{stem}.{ext}");
        if !out.iter().any(|c| c.eq_ignore_ascii_case(&candidate)) {
            out.push(candidate);
        }
    }
    out
}

/// Resolves an image reference to the first candidate that `exists` in the VFS.
#[must_use]
pub fn resolve_image_path(path: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    candidate_image_paths(path).into_iter().find(|p| exists(p))
}

/// Stock class icon (`gfx/limbo/ic_*`) for a player class.
#[must_use]
pub const fn class_icon_path(class: PlayerClass) -> &'static str {
    match class {
        PlayerClass::Soldier => "gfx/limbo/ic_soldier",
        PlayerClass::Medic => "gfx/limbo/ic_medic",
        PlayerClass::Engineer => "gfx/limbo/ic_engineer",
        PlayerClass::FieldOps => "gfx/limbo/ic_fieldops",
        PlayerClass::CovertOps => "gfx/limbo/ic_covertops",
    }
}

/// Stock team flag emblem (`gfx/limbo/flag_*`).
#[must_use]
pub const fn team_flag_path(team: Team) -> Option<&'static str> {
    match team {
        Team::Axis => Some("gfx/limbo/flag_axis"),
        Team::Allies => Some("gfx/limbo/flag_allied"),
        Team::Spectator => None,
    }
}

/// Rank insignia for rank index `1..=10` (`gfx/hud/ranks/rank{rank+1}`); Private has none.
#[must_use]
pub fn rank_icon_path(rank: u8) -> Option<String> {
    (1..=10)
        .contains(&rank)
        .then(|| format!("gfx/hud/ranks/rank{}", rank + 1))
}

/// Fireteam letter icon (`Alpha` -> `fireteam1` ... `Foxtrot` -> `fireteam6`).
#[must_use]
pub fn fireteam_icon_path(name: &str) -> Option<String> {
    const NAMES: [&str; 6] = ["alpha", "bravo", "charlie", "delta", "echo", "foxtrot"];
    let lower = name.trim().to_ascii_lowercase();
    NAMES
        .iter()
        .position(|n| lower.starts_with(n))
        .map(|idx| format!("gfx/hud/fireteam/fireteam{}", idx + 1))
}

/// `cg_drawCrosshair` value to the stock crosshair shader (`crosshaira`..`crosshairj`).
/// Negative values disable the crosshair.
#[must_use]
pub fn crosshair_path(draw_crosshair: i32) -> Option<String> {
    (draw_crosshair >= 0).then(|| {
        let letter = char::from(b'a' + (draw_crosshair.rem_euclid(10)) as u8);
        format!("gfx/2d/crosshair{letter}")
    })
}

/// Weapon silhouette (`icons/iconw_*_select`) for a HUD weapon display name.
#[must_use]
pub fn weapon_icon_path(weapon_name: &str) -> Option<&'static str> {
    let n = weapon_name.to_ascii_lowercase();
    let n = n.as_str();
    let has = |needle: &str| n.contains(needle);
    let path = if n.is_empty() {
        return None;
    } else if has("ka-bar") || has("kabar") || has("kbar") {
        "icons/iconw_knife_kbar_1_select"
    } else if has("knife") {
        "icons/iconw_knife_1_select"
    } else if has("silenced") {
        match (has("akimbo"), has("colt")) {
            (true, true) => "icons/iconw_silencedakimbocolts_1_select",
            (true, false) => "icons/iconw_silencedakimbolugers_1_select",
            (false, true) => "icons/iconw_silencedcolt_1_select",
            (false, false) => "icons/iconw_silencedluger_1_select",
        }
    } else if has("akimbo") && has("colt") {
        "icons/iconw_akimbocolts_1_select"
    } else if has("akimbo") && has("luger") {
        "icons/iconw_akimbolugers_1_select"
    } else if has("luger") {
        "icons/iconw_luger_1_select"
    } else if has("colt") {
        "icons/iconw_colt_1_select"
    } else if has("mp 40") || has("mp40") {
        "icons/iconw_mp40_1_select"
    } else if has("mp 34") || has("mp34") {
        "icons/iconw_mp34_1_select"
    } else if has("thompson") {
        "icons/iconw_thompson_1_select"
    } else if has("sten") {
        "icons/iconw_sten_1_select"
    } else if has("fg 42") || has("fg42") {
        "icons/iconw_fg42_1_select"
    } else if has("m7") {
        "icons/iconw_m1_garand_gren_1_select"
    } else if has("gpg40") {
        "icons/iconw_kar98_gren_1_select"
    } else if has("garand") {
        "icons/iconw_m1_garand_1_select"
    } else if has("k43") {
        "icons/iconw_mauser_1_select"
    } else if has("kar98") {
        "icons/iconw_kar98_1_select"
    } else if has("panzer") {
        "icons/iconw_panzerfaust_1_select"
    } else if has("bazooka") {
        "icons/iconw_bazooka_1_select"
    } else if has("flamethrower") {
        "icons/iconw_flamethrower_1_select"
    } else if has("mg42") {
        "icons/iconw_mg42_1_select"
    } else if has("browning") {
        "icons/iconw_browning_1_select"
    } else if has("granatwerfer") {
        "icons/iconw_mortar_ax_1_select"
    } else if has("mortar") {
        "icons/iconw_mortar_1_select"
    } else if has("adrenaline") {
        "icons/iconw_syringe2_1_select"
    } else if has("syringe") {
        "icons/iconw_syringe_1_select"
    } else if has("medpack") || has("medkit") {
        "icons/iconw_medheal_select"
    } else if has("ammo") {
        "icons/iconw_ammopack_1_select"
    } else if has("pliers") {
        "icons/iconw_pliers_1_select"
    } else if has("dynamite") {
        "icons/iconw_dynamite_1_select"
    } else if has("landmine") {
        "icons/iconw_landmine_1_select"
    } else if has("detonator") {
        "icons/iconw_radio_1_select"
    } else if has("satchel") {
        "icons/iconw_satchel_1_select"
    } else if has("smoke") || has("airstrike") {
        "icons/iconw_smokegrenade_1_select"
    } else if has("binoc") {
        "icons/iconw_binoculars_1_select"
    } else if has("allied grenade") {
        "icons/iconw_pineapple_1_select"
    } else if has("grenade") {
        "icons/iconw_grenade_1_select"
    } else {
        return None;
    };
    Some(path)
}

/// Stock W:ET 2.60b silhouette standing in for an ET:Legacy-only weapon icon (`legacy_*.pk3`)
/// on installs that lack it. Applied by [`apply_vfs_image_slots_system`] for every slot.
#[must_use]
pub fn stock_weapon_icon_fallback(path: &str) -> Option<&'static str> {
    Some(match path {
        "icons/iconw_browning_1_select" => "icons/iconw_mg42_1_select",
        "icons/iconw_bazooka_1_select" => "icons/iconw_panzerfaust_1_select",
        "icons/iconw_mortar_ax_1_select" => "icons/iconw_mortar_1_select",
        "icons/iconw_mp34_1_select" => "icons/iconw_mp40_1_select",
        "icons/iconw_knife_kbar_1_select" => "icons/iconw_knife_1_select",
        "icons/iconw_akimbocolts_1_select" => "icons/iconw_colt_1_select",
        "icons/iconw_akimbolugers_1_select" => "icons/iconw_luger_1_select",
        "icons/iconw_silencedluger_1_select"
        | "icons/iconw_silencedcolt_1_select"
        | "icons/iconw_silencedakimbolugers_1_select"
        | "icons/iconw_silencedakimbocolts_1_select" => "icons/iconw_silencer_1_select",
        _ => return None,
    })
}

/// One decoded VFS image uploaded as a Bevy [`Image`] asset (GPU-only: the CPU pixels are
/// dropped after upload, `RenderAssetUsages::RENDER_WORLD`).
#[derive(Debug, Clone)]
pub struct UiVfsImage {
    /// Strong asset handle (straight alpha, for `bevy_ui` `ImageNode`).
    pub handle: Handle<Image>,
    /// Premultiplied-alpha handle for `bevy_egui` (equals [`Self::handle`] when already opaque
    /// or free of non-black transparent pixels). Otherwise a reserved handle whose texture is
    /// built lazily the first time egui registers it (see [`load_ui_vfs_assets_system`]).
    pub egui_handle: Handle<Image>,
    /// Source pixel size.
    pub size: UVec2,
}

impl UiVfsImage {
    /// An image whose egui handle is [`Self::handle`] (opaque / black-transparent art, tests).
    #[must_use]
    pub fn shared(handle: Handle<Image>, size: UVec2) -> Self {
        Self {
            egui_handle: handle.clone(),
            handle,
            size,
        }
    }
}

/// Maximum decoded UI image width or height (pixels) from untrusted VFS assets (#360).
const MAX_DECODED_IMAGE_DIM: u32 = 4096;
/// Maximum memory budget (bytes) allowed when decoding a single UI image (#360).
const MAX_DECODED_IMAGE_ALLOC: u64 = 64 * 1024 * 1024;
/// Maximum number of lazily loaded `levelshots/*` previews retained in [`UiVfsImages`] (#373).
pub const MAX_CACHED_LEVELSHOTS: usize = 48;

/// Stock UI images decoded from the currently mounted VFS (keyed by [`image_key`]).
#[derive(Resource, Debug, Default)]
pub struct UiVfsImages {
    images: HashMap<String, UiVfsImage>,
    /// Keys already looked up on demand and absent from the current VFS mount.
    missing: HashSet<String>,
    /// Address of the mounted `Arc<Vfs>` the images were loaded from (remount detection).
    source: Option<usize>,
    /// Separate egui handles whose premultiplied texture is built on first egui use, with the
    /// image key to re-decode from the VFS.
    egui_queue: HashMap<AssetId<Image>, String>,
    /// LRU order of lazily loaded `levelshots/*` keys for bounded VRAM eviction (#373).
    levelshot_order: VecDeque<String>,
}

impl UiVfsImages {
    /// Returns the loaded image for `path` (any extension / case), if present in the VFS.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&UiVfsImage> {
        if path.is_empty() {
            return None;
        }
        if let Some(image) = self.images.get(path) {
            return Some(image);
        }
        if is_canonical_key(path) {
            return None;
        }
        self.images.get(&image_key(path))
    }

    /// `true` if `path` was found and decoded.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.get(path).is_some()
    }

    /// Number of loaded images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// `true` if no VFS art is loaded (procedural fallback everywhere).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Registers an image (used by the loader and tests).
    pub fn insert(&mut self, path: &str, image: UiVfsImage) {
        let key = image_key(path);
        self.missing.remove(&key);
        if image.egui_handle != image.handle {
            self.egui_queue
                .entry(image.egui_handle.id())
                .or_insert_with(|| key.clone());
        }
        self.images.insert(key, image);
    }

    /// Registers an alternate key (e.g. a shader name) for an already-loaded image without
    /// overwriting or re-queueing its VFS decode source in [`Self::egui_queue`].
    fn insert_alias(&mut self, alias: &str, image: UiVfsImage) {
        let key = image_key(alias);
        self.missing.remove(&key);
        self.images.insert(key, image);
    }

    /// `true` while `path`'s premultiplied egui texture still waits for its first egui use.
    #[must_use]
    pub fn egui_pending(&self, path: &str) -> bool {
        self.get(path)
            .is_some_and(|i| self.egui_queue.contains_key(&i.egui_handle.id()))
    }

    /// Records `path` as absent in the current VFS mount so on-demand lookups skip re-reading disk.
    pub fn mark_missing(&mut self, path: &str) {
        let key = image_key(path);
        if !key.is_empty() {
            self.missing.insert(key);
        }
    }

    /// `true` if an earlier on-demand lookup confirmed `path` is missing in the current VFS.
    #[must_use]
    pub fn is_known_missing(&self, path: &str) -> bool {
        if self.missing.contains(path) {
            return true;
        }
        !is_canonical_key(path) && self.missing.contains(&image_key(path))
    }

    fn touch_levelshot(&mut self, key: &str) {
        if let Some(pos) = self.levelshot_order.iter().position(|k| k == key) {
            self.levelshot_order.remove(pos);
            self.levelshot_order.push_back(key.to_owned());
        }
    }

    fn insert_levelshot(&mut self, key: &str, image: UiVfsImage, images: &mut Assets<Image>) {
        let canonical = image_key(key);
        self.insert(&canonical, image);
        if let Some(pos) = self.levelshot_order.iter().position(|k| k == &canonical) {
            self.levelshot_order.remove(pos);
        }
        self.levelshot_order.push_back(canonical);
        while self.levelshot_order.len() > MAX_CACHED_LEVELSHOTS {
            if let Some(evicted_key) = self.levelshot_order.pop_front()
                && let Some(evicted) = self.images.remove(&evicted_key)
            {
                self.egui_queue.remove(&evicted.egui_handle.id());
                images.remove(evicted.handle.id());
                if evicted.egui_handle != evicted.handle {
                    images.remove(evicted.egui_handle.id());
                }
            }
        }
    }
}

/// Preferred large backdrop logo (always stock `ui/assets/et_logo_huge`; never ET:Legacy).
#[must_use]
pub fn preferred_huge_logo(_ui_images: &UiVfsImages) -> &'static str {
    "ui/assets/et_logo_huge"
}

/// Preferred compact menu logo (always stock `ui/assets/et_logo`; never ET:Legacy).
#[must_use]
pub fn preferred_small_logo(_ui_images: &UiVfsImages) -> &'static str {
    "ui/assets/et_logo"
}

/// Stock W:ET debriefing victory flag portrait (`ui/assets/portraits/{axis,allies}_win_flag`).
#[must_use]
pub fn team_win_flag_path(team: Team) -> Option<&'static str> {
    match team {
        Team::Axis => Some("ui/assets/portraits/axis_win_flag"),
        Team::Allies => Some("ui/assets/portraits/allies_win_flag"),
        Team::Spectator => None,
    }
}

/// Stock W:ET debriefing team wordmark (`ui/assets/portraits/text_{axis,allies}`).
#[must_use]
pub fn team_win_text_path(team: Team) -> Option<&'static str> {
    match team {
        Team::Axis => Some("ui/assets/portraits/text_axis"),
        Team::Allies => Some("ui/assets/portraits/text_allies"),
        Team::Spectator => None,
    }
}

/// Stock W:ET skill medal icon (`gfx/limbo/medals00`..`gfx/limbo/medals06`).
#[must_use]
pub fn skill_medal_path(skill: usize) -> Option<&'static str> {
    match skill {
        0 => Some("gfx/limbo/medals00"),
        1 => Some("gfx/limbo/medals01"),
        2 => Some("gfx/limbo/medals02"),
        3 => Some("gfx/limbo/medals03"),
        4 => Some("gfx/limbo/medals04"),
        5 => Some("gfx/limbo/medals05"),
        6 => Some("gfx/limbo/medals06"),
        _ => None,
    }
}

/// Preferred backdrop storm-cloud texture (`textures/skies_sd/wurzburg_clouds` from
/// `ui/assets/et_clouds`, falling back to `ui/assets/clouds`).
#[must_use]
pub fn preferred_clouds_path(ui_images: &UiVfsImages) -> &'static str {
    if ui_images.contains("textures/skies_sd/wurzburg_clouds") {
        "textures/skies_sd/wurzburg_clouds"
    } else {
        "ui/assets/clouds"
    }
}

/// Stock ET:Legacy mod icon (`ui/assets/mod_*`) for a server's `fs_game` string.
#[must_use]
pub fn mod_icon_path(fs_game: &str) -> &'static str {
    match fs_game.trim().to_ascii_lowercase().as_str() {
        "legacy" => "ui/assets/mod_legacy",
        "etmain" | "" => "ui/assets/mod_etmain",
        "etpub" => "ui/assets/mod_etpub",
        "jaymod" => "ui/assets/mod_jaymod",
        "nq" | "noquarter" => "ui/assets/mod_nq",
        "nitmod" => "ui/assets/mod_nitmod",
        "silent" => "ui/assets/mod_silent",
        "etjump" => "ui/assets/mod_etjump",
        "etrun" => "ui/assets/mod_etrun",
        "tcetest" | "tc" => "ui/assets/mod_tc",
        "tjmod" => "ui/assets/mod_tjmod",
        "etnam" => "ui/assets/mod_etnam",
        _ => "ui/assets/mod_unknown",
    }
}

/// Lazily loads and caches a map preview levelshot (`levelshots/<map>`, falling back to
/// `levelshots/<map>_cc`) in [`UiVfsImages`], returning the cache key if available.
///
/// The cache is bounded to [`MAX_CACHED_LEVELSHOTS`] entries with LRU eviction (#373).
pub fn ensure_levelshot_loaded(
    vfs: &Vfs,
    map_name: &str,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
) -> Option<String> {
    let clean = map_name
        .trim()
        .trim_end_matches(".bsp")
        .to_ascii_lowercase();
    if clean.is_empty() || clean.contains(['/', '\\', '.']) {
        return None;
    }
    for candidate in [
        format!("levelshots/{clean}"),
        format!("levelshots/{clean}_cc"),
    ] {
        if ui_images.contains(&candidate) {
            ui_images.touch_levelshot(&candidate);
            return Some(candidate);
        }
        if ui_images.is_known_missing(&candidate) {
            continue;
        }
        if let Some(loaded) = load_vfs_image(vfs, &candidate, images) {
            ui_images.insert_levelshot(&candidate, loaded, images);
            return Some(candidate);
        }
        ui_images.mark_missing(&candidate);
    }
    None
}

fn ui_image_decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODED_IMAGE_DIM);
    limits.max_image_height = Some(MAX_DECODED_IMAGE_DIM);
    limits.max_alloc = Some(MAX_DECODED_IMAGE_ALLOC);
    limits
}

fn decode_with_limits(bytes: &[u8], format: Option<ImageFormat>) -> Option<RgbaImage> {
    let mut reader = match format {
        Some(fmt) => ImageReader::with_format(std::io::Cursor::new(bytes), fmt),
        None => ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .ok()?,
    };
    reader.limits(ui_image_decode_limits());
    let rgba = reader.decode().ok()?.to_rgba8();
    if rgba.width() == 0
        || rgba.height() == 0
        || rgba.width() > MAX_DECODED_IMAGE_DIM
        || rgba.height() > MAX_DECODED_IMAGE_DIM
    {
        return None;
    }
    Some(rgba)
}

/// Decodes `.tga` / `.jpg` / `.png` bytes to RGBA8 (TGA has no magic, so use the extension),
/// enforcing dimension and allocation limits on untrusted assets (#360).
#[must_use]
pub fn decode_rgba(bytes: &[u8], path: &str) -> Option<RgbaImage> {
    if let Some((_, ext)) = path.rsplit_once('.')
        && let Some(format) = ImageFormat::from_extension(ext)
        && let Some(img) = decode_with_limits(bytes, Some(format))
    {
        return Some(img);
    }
    decode_with_limits(bytes, None)
}

/// `sRGB -> linear` for every 8-bit channel value (the exact `powf(2.4)` curve, computed once).
static SRGB_TO_LINEAR: LazyLock<[f32; 256]> = LazyLock::new(|| {
    std::array::from_fn(|c| {
        let s = c as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
});

#[inline]
fn linear_to_srgb_u8(l: f32) -> u8 {
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[inline]
fn smoothstep_f32(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// `PREMUL_SRGB[a * 256 + c]`: channel `c` premultiplied by alpha `a` in linear space and
/// re-encoded to sRGB. Built once from [`SRGB_TO_LINEAR`] with the same formula the per-pixel
/// path used, so the output is bit-identical without any per-pixel `powf`.
static PREMUL_SRGB: LazyLock<Box<[u8]>> = LazyLock::new(|| {
    let mut table = vec![0_u8; 256 * 256].into_boxed_slice();
    for (a, row) in table.as_chunks_mut::<256>().0.iter_mut().enumerate() {
        let af = a as f32 / 255.0;
        for (dst, linear) in row.iter_mut().zip(SRGB_TO_LINEAR.iter()) {
            *dst = linear_to_srgb_u8(linear * af);
        }
    }
    table
});

/// `true` when some translucent pixel has non-black RGB, i.e. egui (premultiplied blending)
/// needs its own premultiplied copy.
#[must_use]
pub fn needs_egui_premultiply(raw: &[u8]) -> bool {
    raw.as_chunks::<4>()
        .0
        .iter()
        .any(|p| p[3] < 255 && (p[0] | p[1] | p[2]) != 0)
}

/// Premultiplies sRGB RGB channels by alpha in linear space for `bevy_egui`'s
/// `PREMULTIPLIED_ALPHA_BLENDING` pipeline. Returns `None` when every pixel is already opaque
/// or has zero RGB wherever `a < 255` (allowing the straight-alpha handle to be reused).
#[must_use]
pub fn premultiply_srgb_for_egui(rgba: &RgbaImage) -> Option<Vec<u8>> {
    let raw = rgba.as_raw();
    if !needs_egui_premultiply(raw) {
        return None;
    }
    let lut = &*PREMUL_SRGB;
    let mut out = Vec::with_capacity(raw.len());
    for p in raw.as_chunks::<4>().0 {
        let a = p[3];
        if a == 255 {
            out.extend_from_slice(p);
        } else if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let row = &lut[usize::from(a) * 256..][..256];
            out.push(row[usize::from(p[0])]);
            out.push(row[usize::from(p[1])]);
            out.push(row[usize::from(p[2])]);
            out.push(a);
        }
    }
    Some(out)
}

fn build_ui_image(size: UVec2, pixels: Vec<u8>) -> Image {
    let expected = (size.x as usize)
        .saturating_mul(size.y as usize)
        .saturating_mul(4);
    let (width, height, data) = if size.x > 0 && size.y > 0 && pixels.len() == expected {
        (size.x, size.y, pixels)
    } else {
        (1, 1, vec![0, 0, 0, 0])
    };
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        // GPU-only: nothing reads UI art back on the CPU, so the pixels are freed after upload.
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image
}

/// Applies a mild luminance-preserving 3×3 unsharp mask to `img` so upscaled tactical maps
/// (`levelshots/<map>_cc`) remain crisp under high compass magnification without color halos.
fn sharpen_command_map(img: &mut RgbaImage, strength: f32) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w < 3 || h < 3 || strength <= 0.0 {
        return;
    }
    let src = img.as_raw().to_vec();
    let dst = img.as_mut();
    let row_stride = w * 4;
    for y in 1..(h - 1) {
        let row = y * row_stride;
        for x in 1..(w - 1) {
            let idx = row + x * 4;
            let c0 = f32::from(src[idx]);
            let c1 = f32::from(src[idx + 1]);
            let c2 = f32::from(src[idx + 2]);
            let mut b0 = 0.0_f32;
            let mut b1 = 0.0_f32;
            let mut b2 = 0.0_f32;
            for dy in -1_isize..=1 {
                let ny = (y as isize + dy) as usize * row_stride;
                for dx in -1_isize..=1 {
                    let ni = ny + (x as isize + dx) as usize * 4;
                    let wgt = match (dx == 0, dy == 0) {
                        (true, true) => 4.0,
                        (true, false) | (false, true) => 2.0,
                        (false, false) => 1.0,
                    };
                    b0 += f32::from(src[ni]) * wgt;
                    b1 += f32::from(src[ni + 1]) * wgt;
                    b2 += f32::from(src[ni + 2]) * wgt;
                }
            }
            let inv = 1.0 / 16.0;
            let luma_c = 0.299 * c0 + 0.587 * c1 + 0.114 * c2;
            let luma_b = (0.299 * b0 + 0.587 * b1 + 0.114 * b2) * inv;
            let delta = ((luma_c - luma_b) * strength).clamp(-28.0, 28.0);
            dst[idx] = (c0 + delta).clamp(0.0, 255.0).round() as u8;
            dst[idx + 1] = (c1 + delta).clamp(0.0, 255.0).round() as u8;
            dst[idx + 2] = (c2 + delta).clamp(0.0, 255.0).round() as u8;
        }
    }
}

/// Resolves and reads an image reference from `vfs` in layer-precedence order (so a higher-priority
/// pak shipping `.jpg` overrides a lower-priority pak's `.tga`), decoding it to RGBA.
///
/// When `base_only` is `true`, reads only from base `etmain` layers (excluding game mods and
/// non-stock third-party `.pk3`s).
fn read_and_decode_vfs_image_with(vfs: &Vfs, path: &str, base_only: bool) -> Option<RgbaImage> {
    let candidates = candidate_image_paths(path);
    if candidates.is_empty() {
        return None;
    }
    let mut failed: Option<String> = None;
    let first = if base_only {
        vfs.read_first_base_by_layer_precedence(&candidates)
    } else {
        vfs.read_first_by_layer_precedence(&candidates)
    };
    if let Ok((resolved, bytes)) = first {
        if let Some(rgba) = decode_rgba(&bytes, resolved) {
            return Some(rgba);
        }
        failed = Some(resolved.to_owned());
    }
    for candidate in &candidates {
        if failed
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(candidate))
        {
            continue;
        }
        let read = if base_only {
            vfs.read_base_bytes(candidate)
        } else {
            vfs.read_bytes(candidate)
        };
        if let Ok(bytes) = read
            && let Some(rgba) = decode_rgba(&bytes, candidate)
        {
            return Some(rgba);
        }
    }
    None
}

fn read_and_decode_vfs_image(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    read_and_decode_vfs_image_with(vfs, path, false)
}

fn read_and_decode_base_vfs_image(vfs: &Vfs, path: &str) -> Option<RgbaImage> {
    read_and_decode_vfs_image_with(vfs, path, true)
}

/// Loads a main-menu `et_clouds` backdrop texture from base `etmain` assets as non-sRGB
/// `Rgba8Unorm` with a full mip chain and hardware linear filtering (`Repeat` for clouds/lightning,
/// `ClampToEdge` for the vignette mask), allowing `et_clouds.wgsl` to filter and blend directly in
/// sRGB-encoded space (#373).
pub fn load_et_clouds_image(
    vfs: &Vfs,
    path: &str,
    repeat: bool,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    let rgba = read_and_decode_base_vfs_image(vfs, path)?;
    let size = UVec2::new(rgba.width(), rgba.height());
    let mut image = build_texture_image_from_raw(
        size.x,
        size.y,
        rgba.into_raw(),
        TextureFormat::Rgba8Unorm,
        true,
    );
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    let mut sampler = ImageSamplerDescriptor::linear();
    sampler.set_address_mode(if repeat {
        ImageAddressMode::Repeat
    } else {
        ImageAddressMode::ClampToEdge
    });
    image.sampler = ImageSampler::Descriptor(sampler);
    Some(UiVfsImage::shared(images.add(image), size))
}

/// Target resolution for upscaled stock crosshair textures (`gfx/2d/crosshair[a-j]` + `_alt`).
const CROSSHAIR_TARGET_DIM: u32 = 512;

/// `true` for stock or mod crosshair shader paths (`gfx/2d/crosshair*`).
#[must_use]
pub fn is_crosshair_image_path(path: &str) -> bool {
    let trimmed = path.trim_start_matches('/');
    trimmed
        .get(..16)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("gfx/2d/crosshair"))
}

/// Propagates RGB from opaque/translucent pixels into adjacent fully-transparent (`a == 0`)
/// neighbours so Catmull-Rom upscaling, GPU bilinear filtering, and mipmaps never bleed black
/// fringes around white or coloured crosshair strokes.
fn bleed_transparent_rgb(img: &mut RgbaImage, passes: usize) {
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 || passes == 0 {
        return;
    }
    let raw = img.as_mut();
    let mut filled = vec![false; w * h];
    for (i, px) in raw.as_chunks::<4>().0.iter().enumerate() {
        filled[i] = px[3] > 0;
    }
    let mut next_filled = filled.clone();
    let mut src = raw.to_vec();
    for pass in 0..passes {
        let mut changed = false;
        for y in 0..h {
            let y0 = y.saturating_sub(1);
            let y1 = (y + 1).min(h - 1);
            for x in 0..w {
                let idx = y * w + x;
                if filled[idx] {
                    continue;
                }
                let x0 = x.saturating_sub(1);
                let x1 = (x + 1).min(w - 1);
                let mut sr = 0.0_f32;
                let mut sg = 0.0_f32;
                let mut sb = 0.0_f32;
                let mut sw = 0.0_f32;
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let nidx = ny * w + nx;
                        if !filled[nidx] {
                            continue;
                        }
                        let base = nidx * 4;
                        let spatial = if nx == x || ny == y { 2.0 } else { 1.0 };
                        let weight = if pass == 0 {
                            spatial * (f32::from(src[base + 3]) / 255.0).max(0.05)
                        } else {
                            spatial
                        };
                        sr += f32::from(src[base]) * weight;
                        sg += f32::from(src[base + 1]) * weight;
                        sb += f32::from(src[base + 2]) * weight;
                        sw += weight;
                    }
                }
                if sw > 0.0 {
                    let dst_base = idx * 4;
                    raw[dst_base] = (sr / sw).clamp(0.0, 255.0).round() as u8;
                    raw[dst_base + 1] = (sg / sw).clamp(0.0, 255.0).round() as u8;
                    raw[dst_base + 2] = (sb / sw).clamp(0.0, 255.0).round() as u8;
                    next_filled[idx] = true;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
        filled.copy_from_slice(&next_filled);
        src.copy_from_slice(raw);
    }
}

/// Reconstructs low-resolution (`32x32` / `64x64`) stock crosshair textures into crisp
/// anti-aliased `512x512` assets via RGB edge bleeding, Catmull-Rom upscaling, and
/// local-peak-normalized contour tightening (preserving semi-transparent rings and soft glows
/// while keeping thin strokes, circles, dots, and baked dark outlines sharp).
#[must_use]
pub fn enhance_crosshair_rgba(mut rgba: RgbaImage) -> RgbaImage {
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return rgba;
    }
    bleed_transparent_rgb(&mut rgba, 6);
    let max_dim = w.max(h);
    if max_dim >= CROSSHAIR_TARGET_DIM {
        return rgba;
    }

    let scale = (CROSSHAIR_TARGET_DIM as f32 / max_dim as f32).clamp(1.0, 16.0);
    let tw = ((w as f32 * scale).round() as u32).clamp(1, CROSSHAIR_TARGET_DIM);
    let th = ((h as f32 * scale).round() as u32).clamp(1, CROSSHAIR_TARGET_DIM);

    // Pack local 3x3 source statistics into RGBA: [peak_alpha, alpha_edge, luma_min, luma_max].
    let src = rgba.as_raw();
    let (wu, hu) = (w as usize, h as usize);
    let mut stats_buf = vec![0_u8; wu * hu * 4];
    for y in 0..hu {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(hu - 1);
        for x in 0..wu {
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(wu - 1);
            let mut min_a = 255_u8;
            let mut max_a = 0_u8;
            let mut min_l = 255_u8;
            let mut max_l = 0_u8;
            let mut has_opaque = false;
            for ny in y0..=y1 {
                for nx in x0..=x1 {
                    let base = (ny * wu + nx) * 4;
                    let a = src[base + 3];
                    min_a = min_a.min(a);
                    max_a = max_a.max(a);
                    if a >= 96 {
                        let l = (0.299 * f32::from(src[base])
                            + 0.587 * f32::from(src[base + 1])
                            + 0.114 * f32::from(src[base + 2]))
                        .round()
                        .clamp(0.0, 255.0) as u8;
                        min_l = min_l.min(l);
                        max_l = max_l.max(l);
                        has_opaque = true;
                    }
                }
            }
            let edge_a = if max_a > 0 {
                smoothstep_f32(
                    0.25,
                    0.70,
                    f32::from(max_a - min_a) / f32::from(max_a).max(5.0),
                )
            } else {
                0.0
            };
            let (lmin, lmax) = if has_opaque { (min_l, max_l) } else { (0, 0) };
            let out = (y * wu + x) * 4;
            stats_buf[out] = max_a;
            stats_buf[out + 1] = (edge_a * 255.0).round() as u8;
            stats_buf[out + 2] = lmin;
            stats_buf[out + 3] = lmax;
        }
    }
    let stats_src = RgbaImage::from_raw(w, h, stats_buf).expect("exact crosshair stats buffer");
    let stats = image::imageops::resize(&stats_src, tw, th, image::imageops::FilterType::Triangle);
    let mut upscaled =
        image::imageops::resize(&rgba, tw, th, image::imageops::FilterType::CatmullRom);

    let hw_a = (1.15 / scale).clamp(0.04, 0.25);
    let hw_rgb = (1.35 / scale).clamp(0.06, 0.28);
    let stats_raw = stats.as_raw();
    let dst = upscaled.as_mut();
    for (i, px) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let sb = i * 4;
        let peak = f32::from(stats_raw[sb]) / 255.0;
        if peak < 0.015 {
            px[3] = 0;
            continue;
        }
        let edge_a = f32::from(stats_raw[sb + 1]) / 255.0;
        let a = f32::from(px[3]) / 255.0;
        let t = (a / peak).clamp(0.0, 1.0);
        let crisp_t = smoothstep_f32(0.5 - hw_a, 0.5 + hw_a, t);
        let a_out = ((t + (crisp_t - t) * edge_a) * peak).clamp(0.0, 1.0);
        px[3] = (a_out * 255.0).round() as u8;

        let lmin = f32::from(stats_raw[sb + 2]) / 255.0;
        let lmax = f32::from(stats_raw[sb + 3]) / 255.0;
        let lrange = lmax - lmin;
        if a_out > 0.15 && lrange > 0.35 {
            let edge_rgb = smoothstep_f32(0.35, 0.70, lrange);
            let r = f32::from(px[0]) / 255.0;
            let g = f32::from(px[1]) / 255.0;
            let b = f32::from(px[2]) / 255.0;
            let luma = 0.299 * r + 0.587 * g + 0.114 * b;
            let lt = ((luma - lmin) / lrange).clamp(0.0, 1.0);
            let crisp_lt = smoothstep_f32(0.5 - hw_rgb, 0.5 + hw_rgb, lt);
            let target = lmin + (lt + (crisp_lt - lt) * edge_rgb) * lrange;
            let delta = target - luma;
            px[0] = ((r + delta).clamp(0.0, 1.0) * 255.0).round() as u8;
            px[1] = ((g + delta).clamp(0.0, 1.0) * 255.0).round() as u8;
            px[2] = ((b + delta).clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    bleed_transparent_rgb(&mut upscaled, 2);
    upscaled
}

/// Builds a clamped, trilinear-filtered sRGB [`Image`] with a gamma-correct alpha-weighted
/// mipmap chain so transparent borders never darken at any downscale level.
#[must_use]
pub fn build_alpha_weighted_mip_image(rgba: RgbaImage) -> Image {
    let (width, height) = rgba.dimensions();
    if width == 0 || height == 0 {
        return build_ui_image(UVec2::ONE, vec![0, 0, 0, 0]);
    }
    let levels = mip_level_count(width, height);
    let mut data = Vec::with_capacity(mip_chain_total_bytes(width, height));
    data.extend_from_slice(rgba.as_raw());
    let mut w = width;
    let mut h = height;
    let mut prev_start = 0usize;
    let mut prev_len = (w as usize) * (h as usize) * 4;
    let lut = &*SRGB_TO_LINEAR;
    for _ in 1..levels {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        let next_len = (nw as usize) * (nh as usize) * 4;
        let prev_end = prev_start + prev_len;
        data.resize(prev_end + next_len, 0);
        let (prev_buf, dst) = data.split_at_mut(prev_end);
        let src = &prev_buf[prev_start..prev_end];
        let max_x = (w as usize).saturating_sub(1);
        let max_y = (h as usize).saturating_sub(1);
        let stride = (w as usize) * 4;
        for y in 0..(nh as usize) {
            let y0 = (y * 2).min(max_y) * stride;
            let y1 = (y * 2 + 1).min(max_y) * stride;
            let drow = y * (nw as usize) * 4;
            for x in 0..(nw as usize) {
                let x0 = (x * 2).min(max_x) * 4;
                let x1 = (x * 2 + 1).min(max_x) * 4;
                let coords = [y0 + x0, y0 + x1, y1 + x0, y1 + x1];
                let mut a_sum = 0.0_f32;
                let mut lr = 0.0_f32;
                let mut lg = 0.0_f32;
                let mut lb = 0.0_f32;
                let mut ur = 0.0_f32;
                let mut ug = 0.0_f32;
                let mut ub = 0.0_f32;
                for idx in coords {
                    let a = f32::from(src[idx + 3]) / 255.0;
                    let r = lut[usize::from(src[idx])];
                    let g = lut[usize::from(src[idx + 1])];
                    let b = lut[usize::from(src[idx + 2])];
                    a_sum += a;
                    lr += r * a;
                    lg += g * a;
                    lb += b * a;
                    ur += r;
                    ug += g;
                    ub += b;
                }
                let d = drow + x * 4;
                if a_sum > 1e-4 {
                    let inv = 1.0 / a_sum;
                    dst[d] = linear_to_srgb_u8(lr * inv);
                    dst[d + 1] = linear_to_srgb_u8(lg * inv);
                    dst[d + 2] = linear_to_srgb_u8(lb * inv);
                } else {
                    dst[d] = linear_to_srgb_u8(ur * 0.25);
                    dst[d + 1] = linear_to_srgb_u8(ug * 0.25);
                    dst[d + 2] = linear_to_srgb_u8(ub * 0.25);
                }
                dst[d + 3] = (a_sum * 0.25 * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        prev_start = prev_end;
        prev_len = next_len;
        w = nw;
        h = nh;
    }

    let mut image = Image::new_uninit(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.texture_descriptor.mip_level_count = levels;
    image.data = Some(data);
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: None,
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..Default::default()
    });
    image
}

/// Loads a stock or mod crosshair (`gfx/2d/crosshair*`), reconstructing classic `32x32` / `64x64`
/// assets into crisp anti-aliased `512x512` textures with halo-free trilinear mipmaps.
pub fn load_crosshair_image(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    let rgba = enhance_crosshair_rgba(read_and_decode_vfs_image(vfs, path)?);
    let size = UVec2::new(rgba.width(), rgba.height());
    let needs_egui = needs_egui_premultiply(rgba.as_raw());
    let handle = images.add(build_alpha_weighted_mip_image(rgba));
    if !needs_egui {
        return Some(UiVfsImage::shared(handle, size));
    }
    Some(UiVfsImage {
        handle,
        egui_handle: images.reserve_handle(),
        size,
    })
}

/// Loads a tactical command-map / compass background (`levelshots/<map>_cc`) exempt from
/// `r_picmip`, upscaling classic 512px maps 2× via Catmull-Rom with gentle luminance
/// sharpening, a full mipmap chain, and clamped linear/anisotropic filtering so the rotated
/// compass stays crisp without shimmering (#324, #373).
pub fn load_command_map_image(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    let mut rgba = read_and_decode_vfs_image(vfs, path)?;
    if rgba.width() > 0 && rgba.height() > 0 && rgba.width() <= 1024 && rgba.height() <= 1024 {
        rgba = image::imageops::resize(
            &rgba,
            rgba.width() * 2,
            rgba.height() * 2,
            image::imageops::FilterType::CatmullRom,
        );
        sharpen_command_map(&mut rgba, 0.45);
    }
    let size = UVec2::new(rgba.width(), rgba.height());
    let pixels = premultiply_srgb_for_egui(&rgba).unwrap_or_else(|| rgba.into_raw());
    let mut image =
        build_texture_image_from_raw(size.x, size.y, pixels, TextureFormat::Rgba8UnormSrgb, true);
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_command_map".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..Default::default()
    });
    Some(UiVfsImage::shared(images.add(image), size))
}

/// Uploads decoded RGBA pixels as a linear-filtered sRGB UI image. Whenever straight-alpha
/// transparent pixels contain non-black RGB, egui needs a premultiplied copy: with `lazy` the
/// handle is only reserved (built on first egui use once cached in [`UiVfsImages`]), otherwise
/// the copy is built now.
fn upload_rgba(images: &mut Assets<Image>, rgba: RgbaImage, lazy: bool) -> UiVfsImage {
    let size = UVec2::new(rgba.width(), rgba.height());
    if !needs_egui_premultiply(rgba.as_raw()) {
        return UiVfsImage::shared(images.add(build_ui_image(size, rgba.into_raw())), size);
    }
    if lazy {
        let handle = images.add(build_ui_image(size, rgba.into_raw()));
        return UiVfsImage {
            handle,
            egui_handle: images.reserve_handle(),
            size,
        };
    }
    let premul = premultiply_srgb_for_egui(&rgba);
    let handle = images.add(build_ui_image(size, rgba.into_raw()));
    let egui_handle = match premul {
        Some(pixels) => images.add(build_ui_image(size, pixels)),
        None => handle.clone(),
    };
    UiVfsImage {
        handle,
        egui_handle,
        size,
    }
}

/// `true` for stock multiplicative reticle masks (`gfx/misc/reticlesimple`,
/// `gfx/misc/binocsimple`) whose `.tga`/`.jpg` assets have no alpha channel and rely on Q3
/// `blendFunc filter` / `GL_ZERO GL_SRC_COLOR`.
fn is_known_filter_reticle_path(path: &str) -> bool {
    let key = image_key(path);
    matches!(
        key.as_str(),
        "gfx/misc/reticlesimple" | "gfx/misc/binocsimple"
    )
}

/// `true` when every pixel in `rgba` has full alpha (`255`).
fn is_fully_opaque(rgba: &RgbaImage) -> bool {
    rgba.as_raw().as_chunks::<4>().0.iter().all(|p| p[3] == 255)
}

/// Converts a Q3 multiplicative filter mask (`blendFunc filter` / `GL_ZERO GL_SRC_COLOR`:
/// white = transparent lens, black = opaque mask) into an equivalent straight-alpha texture
/// (`rgb = 0, alpha = 1 - linear_luma`) for `bevy_ui`'s standard `SRC_ALPHA, ONE_MINUS_SRC_ALPHA`
/// pipeline (`out = dst * linear_luma`).
#[must_use]
pub fn convert_filter_mask_to_alpha(mut rgba: RgbaImage) -> RgbaImage {
    let lut = &*SRGB_TO_LINEAR;
    for px in rgba.as_mut().as_chunks_mut::<4>().0 {
        let lum = 0.2126 * lut[px[0] as usize]
            + 0.7152 * lut[px[1] as usize]
            + 0.0722 * lut[px[2] as usize];
        px[0] = 0;
        px[1] = 0;
        px[2] = 0;
        px[3] = ((1.0 - lum).clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    rgba
}

/// `true` when the shader registered at `path` uses a multiplicative filter blend
/// (`GL_DST_COLOR GL_ZERO` or `GL_ZERO GL_SRC_COLOR`) on its primary mapped stage.
fn shader_uses_filter_mask(vfs: &MapVfsResource, path: &str) -> bool {
    let Some(shader) = vfs.shaders.get(path) else {
        return false;
    };
    shader
        .stages
        .iter()
        .find(|stage| {
            stage
                .map
                .as_ref()
                .and_then(|m| m.primary_texture())
                .is_some()
        })
        .and_then(|stage| stage.blend_func)
        .is_some_and(|bf| {
            matches!(
                bf,
                BlendFunc {
                    src: BlendFactor::DstColor,
                    dst: BlendFactor::Zero,
                } | BlendFunc {
                    src: BlendFactor::Zero,
                    dst: BlendFactor::SrcColor,
                }
            )
        })
}

fn load_vfs_image_with(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
    lazy: bool,
    base_only: bool,
) -> Option<UiVfsImage> {
    let rgba = read_and_decode_vfs_image_with(vfs, path, base_only)?;
    Some(upload_rgba(images, rgba, lazy))
}

fn load_vfs_ui_image_for_shader(
    vfs: &MapVfsResource,
    tex_path: &str,
    shader_filter: bool,
    known_filter_fallback: bool,
    images: &mut Assets<Image>,
    lazy: bool,
) -> Option<UiVfsImage> {
    let mut rgba = read_and_decode_vfs_image(&vfs.vfs, tex_path)?;
    if shader_filter || (known_filter_fallback && is_fully_opaque(&rgba)) {
        rgba = convert_filter_mask_to_alpha(rgba);
    }
    Some(upload_rgba(images, rgba, lazy))
}

/// Reads, decodes, and uploads one VFS image reference. A premultiplied egui copy, when
/// needed, is created lazily on first egui use for images cached in [`UiVfsImages`] (images
/// kept elsewhere are only meant for `bevy_ui` / 3D materials via [`UiVfsImage::handle`]).
pub fn load_vfs_image(vfs: &Vfs, path: &str, images: &mut Assets<Image>) -> Option<UiVfsImage> {
    load_vfs_image_with(vfs, path, images, true, false)
}

/// Reads, decodes, and uploads one base-game (`etmain`-only) UI image reference so game mods
/// cannot override menu or non-HUD UI artwork.
pub fn load_base_vfs_image(
    vfs: &Vfs,
    path: &str,
    images: &mut Assets<Image>,
) -> Option<UiVfsImage> {
    load_vfs_image_with(vfs, path, images, true, true)
}

fn resolve_shader_map_path<'a>(vfs: &'a MapVfsResource, path: &str) -> Option<&'a str> {
    let shader = vfs.shaders.get(path)?;
    shader
        .stages
        .iter()
        .filter_map(|stage| stage.map.as_ref()?.primary_texture())
        .next()
}

/// Returns the shared [`UiVfsImages`] entry for `path`, decoding and uploading it only on the
/// first request for the current mount, so modules never load the same VFS image twice.
///
/// Menu and non-HUD UI paths ([`is_menu_ui_image_path`]) are always read from base `etmain`
/// assets without consulting mod layers or mod shader scripts.
pub fn ensure_ui_image(
    vfs: &MapVfsResource,
    path: &str,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
) -> Option<UiVfsImage> {
    if is_menu_ui_image_path(path) {
        if ui_images.source != Some(Arc::as_ptr(&vfs.vfs) as usize) {
            return load_vfs_image_with(&vfs.vfs, path, images, false, true);
        }
        if let Some(image) = ui_images.get(path) {
            return Some(image.clone());
        }
        if ui_images.is_known_missing(path) {
            return None;
        }
        if let Some(image) = load_base_vfs_image(&vfs.vfs, path, images) {
            ui_images.insert(path, image.clone());
            return Some(image);
        }
        ui_images.mark_missing(path);
        return None;
    }

    let shader_filter = shader_uses_filter_mask(vfs, path);
    let known_filter_fallback = is_known_filter_reticle_path(path);
    if ui_images.source != Some(Arc::as_ptr(&vfs.vfs) as usize) {
        // The cache belongs to another mount and is about to be reset: load standalone, with
        // an eager egui copy since this image cannot be materialized through the cache.
        return load_vfs_ui_image_for_shader(
            vfs,
            path,
            shader_filter,
            known_filter_fallback,
            images,
            false,
        )
        .or_else(|| {
            let aliased = resolve_shader_map_path(vfs, path)?;
            load_vfs_ui_image_for_shader(
                vfs,
                aliased,
                shader_filter,
                known_filter_fallback,
                images,
                false,
            )
        });
    }
    if let Some(image) = ui_images.get(path) {
        return Some(image.clone());
    }
    if ui_images.is_known_missing(path) {
        return None;
    }
    if let Some(image) = load_vfs_ui_image_for_shader(
        vfs,
        path,
        shader_filter,
        known_filter_fallback,
        images,
        true,
    ) {
        ui_images.insert(path, image.clone());
        return Some(image);
    }
    if let Some(aliased) = resolve_shader_map_path(vfs, path) {
        // Filter-blend shaders transform the source texture into a black alpha mask, so keep
        // them isolated under `path` rather than overwriting the raw `aliased` texture slot.
        if shader_filter || known_filter_fallback {
            if let Some(img) = load_vfs_ui_image_for_shader(
                vfs,
                aliased,
                shader_filter,
                known_filter_fallback,
                images,
                true,
            ) {
                ui_images.insert(path, img.clone());
                return Some(img);
            }
            ui_images.mark_missing(path);
            return None;
        }
        let image = if let Some(existing) = ui_images.get(aliased) {
            existing.clone()
        } else if let Some(img) = load_vfs_image(&vfs.vfs, aliased, images) {
            ui_images.insert(aliased, img.clone());
            img
        } else {
            ui_images.mark_missing(path);
            return None;
        };
        // Keep `egui_queue` keyed by the resolved VFS file path (`aliased`), not the shader name,
        // so lazy egui premultiplication can re-decode it (e.g. `sprites/cm_medic_revive`).
        ui_images.insert_alias(path, image.clone());
        return Some(image);
    }
    ui_images.mark_missing(path);
    None
}

/// Builds the premultiplied egui textures of cached images that egui has registered
/// (`requested`), re-decoding their source from the VFS once. Returns how many were built.
pub fn materialize_requested_egui_images(
    vfs: &Vfs,
    images: &mut Assets<Image>,
    ui_images: &mut UiVfsImages,
    requested: impl Fn(AssetId<Image>) -> bool,
) -> usize {
    let mut built = 0;
    ui_images.egui_queue.retain(|&id, key| {
        if !requested(id) {
            return true;
        }
        if images.get(id).is_some() {
            return false;
        }
        let decoded = if is_menu_ui_image_path(key) {
            read_and_decode_base_vfs_image(vfs, key)
        } else {
            read_and_decode_vfs_image(vfs, key).map(|rgba| {
                if is_crosshair_image_path(key) {
                    enhance_crosshair_rgba(rgba)
                } else {
                    rgba
                }
            })
        };
        match decoded {
            Some(rgba) => {
                let size = UVec2::new(rgba.width(), rgba.height());
                let pixels = premultiply_srgb_for_egui(&rgba).unwrap_or_else(|| rgba.into_raw());
                let _ = images.insert(id, build_ui_image(size, pixels));
                built += 1;
            }
            None => warn!("UI: could not re-decode {key} for its egui texture"),
        }
        false
    });
    built
}

/// Loads a Q3/W:ET `fonts/*.dat` glyph table and its `.tga` atlas pages from the VFS.
pub fn load_vfs_font(
    vfs: &Vfs,
    dat_path: &str,
    images: &mut Assets<Image>,
) -> Option<LoadedEtFont> {
    let bytes = vfs.read_bytes(dat_path).ok()?;
    let info = parse_et_font_dat(&bytes)?;
    let mut pages = Vec::new();
    for page in info.pages() {
        let image = load_vfs_image(vfs, &page, images)?;
        pages.push((image.handle, image.size));
    }
    Some(LoadedEtFont { info, pages })
}

/// Loads a base-game (`etmain`-only) Q3/W:ET `fonts/*.dat` glyph table and its atlas pages so
/// game mods cannot override menu fonts.
pub fn load_base_vfs_font(
    vfs: &Vfs,
    dat_path: &str,
    images: &mut Assets<Image>,
) -> Option<LoadedEtFont> {
    let bytes = vfs.read_base_bytes(dat_path).ok()?;
    let info = parse_et_font_dat(&bytes)?;
    let mut pages = Vec::new();
    for page in info.pages() {
        let image = load_base_vfs_image(vfs, &page, images)?;
        pages.push((image.handle, image.size));
    }
    Some(LoadedEtFont { info, pages })
}

/// (Re)loads every stock UI image and the HUD glyph font whenever the mounted VFS changes, and
/// builds the premultiplied egui copies of cached images the first time egui registers them.
pub fn load_ui_vfs_assets_system(
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut fonts: ResMut<EtVfsFonts>,
    user_textures: Option<Res<EguiUserTextures>>,
) {
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == ui_images.source {
        // `EguiUserTextures` only changes when egui registers a new texture.
        if let (Some(vfs), Some(user)) = (vfs.as_deref(), user_textures.as_ref())
            && user.is_changed()
        {
            let requested = |id: AssetId<Image>| user.image_id(id).is_some();
            let waiting = ui_images.egui_queue.keys().any(|&id| requested(id));
            if waiting {
                // Building egui copies does not affect `bevy_ui` slots: skip change detection.
                materialize_requested_egui_images(
                    &vfs.vfs,
                    &mut images,
                    ui_images.bypass_change_detection(),
                    requested,
                );
            }
        }
        return;
    }

    ui_images.images.clear();
    ui_images.missing.clear();
    ui_images.egui_queue.clear();
    ui_images.levelshot_order.clear();
    ui_images.source = source;
    fonts.hud = None;
    fonts.hud_small = None;
    fonts.menu = None;
    fonts.menu_small = None;

    let Some(vfs) = vfs else {
        return;
    };
    for path in UI_VFS_IMAGE_PATHS {
        let loaded = match *path {
            "textures/skies_sd/wurzburg_clouds" | "ui/assets/clouds" => {
                load_et_clouds_image(&vfs.vfs, path, true, &mut images)
            }
            "ui/assets/background_mask" => load_et_clouds_image(&vfs.vfs, path, false, &mut images),
            p if is_crosshair_image_path(p) => load_crosshair_image(&vfs.vfs, path, &mut images),
            p if is_menu_ui_image_path(p) => load_base_vfs_image(&vfs.vfs, p, &mut images),
            _ => load_vfs_ui_image_for_shader(
                &vfs,
                path,
                shader_uses_filter_mask(&vfs, path),
                is_known_filter_reticle_path(path),
                &mut images,
                true,
            ),
        };
        if let Some(image) = loaded {
            ui_images.insert(path, image);
        }
    }
    fonts.hud = load_vfs_font(&vfs.vfs, ET_HUD_FONT_DAT, &mut images);
    fonts.hud_small = load_vfs_font(&vfs.vfs, ET_HUD_SMALL_FONT_DAT, &mut images);
    fonts.menu = load_base_vfs_font(&vfs.vfs, ET_MENU_FONT_DAT, &mut images);
    fonts.menu_small = load_base_vfs_font(&vfs.vfs, ET_MENU_SMALL_FONT_DAT, &mut images);
    info!(
        "UI: loaded {}/{} stock HUD/menu images from VFS (glyph fonts: ariblk27={}, \
         ariblk16={}, courbd30={}, courbd21={})",
        ui_images.len(),
        UI_VFS_IMAGE_PATHS.len(),
        fonts.hud.is_some(),
        fonts.hud_small.is_some(),
        fonts.menu.is_some(),
        fonts.menu_small.is_some(),
    );
}

/// `bevy_ui` image node fed from a VFS image (hidden while the image is missing).
#[derive(Component, Debug, Clone, PartialEq, Eq, Default)]
pub struct VfsImageSlot {
    /// Extension-less VFS path (empty = hidden).
    pub path: String,
}

impl VfsImageSlot {
    /// Creates a slot for `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }
}

/// Procedural fallback node shown only while the VFS image at `path` is missing.
#[derive(Component, Debug, Clone, PartialEq, Eq, Default)]
pub struct VfsFallback {
    /// Extension-less VFS path whose absence reveals this node.
    pub path: String,
}

impl VfsFallback {
    /// Creates a fallback bound to `path`.
    #[must_use]
    pub fn new(path: impl Into<String>) -> Self {
        Self { path: path.into() }
    }
}

/// Bundle for a stretched VFS image slot (initially invisible until the image resolves).
#[must_use]
pub fn vfs_image_bundle(path: impl Into<String>) -> (VfsImageSlot, ImageNode, Visibility) {
    (
        VfsImageSlot::new(path),
        ImageNode {
            color: Color::WHITE,
            image_mode: NodeImageMode::Stretch,
            ..default()
        },
        Visibility::Hidden,
    )
}

/// Binds [`VfsImageSlot`] images and toggles [`VfsFallback`] nodes.
#[allow(clippy::type_complexity)]
pub fn apply_vfs_image_slots_system(
    ui_images: Res<UiVfsImages>,
    mut slots: Query<(Ref<VfsImageSlot>, &mut ImageNode, &mut Visibility), Without<VfsFallback>>,
    mut fallbacks: Query<(Ref<VfsFallback>, &mut Visibility), Without<VfsImageSlot>>,
) {
    let force = ui_images.is_changed();
    for (slot, mut node, mut vis) in &mut slots {
        if !force && !slot.is_changed() {
            continue;
        }
        let image = ui_images.get(&slot.path).or_else(|| {
            stock_weapon_icon_fallback(&slot.path).and_then(|stock| ui_images.get(stock))
        });
        match image {
            Some(image) => {
                if node.image != image.handle {
                    node.image = image.handle.clone();
                }
                vis.set_if_neq(Visibility::Inherited);
            }
            None => {
                vis.set_if_neq(Visibility::Hidden);
            }
        }
    }
    for (fallback, mut vis) in &mut fallbacks {
        if !force && !fallback.is_changed() {
            continue;
        }
        let target = if ui_images.contains(&fallback.path) {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
        vis.set_if_neq(target);
    }
}

/// Returns the cached `egui::TextureId` for `handle` via a read-only lookup, registering a weak
/// handle only on the first miss so `EguiUserTextures` is not marked changed every frame and
/// strong handles are never leaked in `bevy_egui`.
#[inline]
pub fn register_egui_image(contexts: &mut EguiContexts, handle: &Handle<Image>) -> egui::TextureId {
    contexts
        .image_id(handle.id())
        .unwrap_or_else(|| contexts.add_image(EguiTextureHandle::Weak(handle.id())))
}

/// Registers (once) and returns the egui texture id for a VFS image, if loaded.
pub fn egui_texture(
    contexts: &mut EguiContexts,
    ui_images: &UiVfsImages,
    path: &str,
) -> Option<(egui::TextureId, egui::Vec2)> {
    let image = ui_images.get(path)?;
    let id = register_egui_image(contexts, &image.egui_handle);
    Some((id, egui::vec2(image.size.x as f32, image.size.y as f32)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_key_strips_known_extensions_and_case() {
        assert_eq!(image_key("gfx/hud/IC_Health.TGA"), "gfx/hud/ic_health");
        assert_eq!(
            image_key("\\icons\\iconw_MP40_1_select"),
            "icons/iconw_mp40_1_select"
        );
        assert_eq!(
            image_key("ui/assets/portraits/axis_win_flag.jpg"),
            "ui/assets/portraits/axis_win_flag"
        );
        // Unknown extensions / dotted directories are kept.
        assert_eq!(image_key("models/v1.0/skin"), "models/v1.0/skin");
        assert_eq!(image_key("fonts/ariblk_27.dat"), "fonts/ariblk_27.dat");
    }

    #[test]
    fn candidates_try_exact_then_all_extensions() {
        assert_eq!(
            candidate_image_paths("gfx/2d/compass"),
            vec![
                "gfx/2d/compass.tga",
                "gfx/2d/compass.jpg",
                "gfx/2d/compass.jpeg",
                "gfx/2d/compass.png"
            ]
        );
        let with_ext = candidate_image_paths("ui/assets/clouds.jpg");
        assert_eq!(with_ext[0], "ui/assets/clouds.jpg");
        assert_eq!(with_ext.len(), 4);
        assert!(with_ext.contains(&"ui/assets/clouds.tga".to_owned()));
        assert!(candidate_image_paths("  ").is_empty());
    }

    #[test]
    fn resolve_prefers_tga_but_accepts_jpg_override() {
        let only_jpg = |p: &str| p == "gfx/hud/ic_health.jpg";
        assert_eq!(
            resolve_image_path("gfx/hud/ic_health", only_jpg).as_deref(),
            Some("gfx/hud/ic_health.jpg")
        );
        let both = |p: &str| p.ends_with(".tga") || p.ends_with(".jpg");
        assert_eq!(
            resolve_image_path("gfx/hud/ic_health", both).as_deref(),
            Some("gfx/hud/ic_health.tga")
        );
        assert_eq!(resolve_image_path("gfx/hud/missing", |_| false), None);
    }

    #[test]
    fn hud_icon_path_helpers() {
        assert_eq!(
            class_icon_path(PlayerClass::FieldOps),
            "gfx/limbo/ic_fieldops"
        );
        assert_eq!(team_flag_path(Team::Axis), Some("gfx/limbo/flag_axis"));
        assert_eq!(team_flag_path(Team::Spectator), None);
        assert_eq!(rank_icon_path(0), None);
        assert_eq!(rank_icon_path(1).as_deref(), Some("gfx/hud/ranks/rank2"));
        assert_eq!(rank_icon_path(10).as_deref(), Some("gfx/hud/ranks/rank11"));
        assert_eq!(rank_icon_path(11), None);
        assert_eq!(
            fireteam_icon_path("Charlie").as_deref(),
            Some("gfx/hud/fireteam/fireteam3")
        );
        assert_eq!(fireteam_icon_path("Zulu"), None);
        assert_eq!(crosshair_path(0).as_deref(), Some("gfx/2d/crosshaira"));
        assert_eq!(crosshair_path(13).as_deref(), Some("gfx/2d/crosshaird"));
        assert_eq!(crosshair_path(-1), None);
    }

    #[test]
    fn weapon_names_map_to_stock_icons() {
        assert_eq!(weapon_icon_path("MP 40"), Some("icons/iconw_mp40_1_select"));
        assert_eq!(
            weapon_icon_path("Silenced Luger"),
            Some("icons/iconw_silencedluger_1_select")
        );
        assert_eq!(
            weapon_icon_path("Silenced Colt"),
            Some("icons/iconw_silencedcolt_1_select")
        );
        assert_eq!(
            weapon_icon_path("Akimbo Silenced Colts"),
            Some("icons/iconw_silencedakimbocolts_1_select")
        );
        assert_eq!(
            weapon_icon_path("Akimbo Silenced Lugers"),
            Some("icons/iconw_silencedakimbolugers_1_select")
        );
        assert_eq!(
            weapon_icon_path("Akimbo Colts"),
            Some("icons/iconw_akimbocolts_1_select")
        );
        assert_eq!(
            weapon_icon_path("Akimbo Lugers"),
            Some("icons/iconw_akimbolugers_1_select")
        );
        assert_eq!(
            weapon_icon_path("Ka-Bar Knife"),
            Some("icons/iconw_knife_kbar_1_select")
        );
        assert_eq!(weapon_icon_path("Knife"), Some("icons/iconw_knife_1_select"));
        assert_eq!(
            weapon_icon_path("M7 Rifle Grenade"),
            Some("icons/iconw_m1_garand_gren_1_select")
        );
        assert_eq!(
            weapon_icon_path("M1 Garand Scoped"),
            Some("icons/iconw_m1_garand_1_select")
        );
        assert_eq!(
            weapon_icon_path("K43 Scoped"),
            Some("icons/iconw_mauser_1_select")
        );
        assert_eq!(
            weapon_icon_path("Mobile MG42 (Bipod)"),
            Some("icons/iconw_mg42_1_select")
        );
        assert_eq!(
            weapon_icon_path("Allied Grenade"),
            Some("icons/iconw_pineapple_1_select")
        );
        assert_eq!(
            weapon_icon_path("Axis Grenade"),
            Some("icons/iconw_grenade_1_select")
        );
        assert_eq!(
            weapon_icon_path("Bazooka"),
            Some("icons/iconw_bazooka_1_select")
        );
        assert_eq!(weapon_icon_path("MP 34"), Some("icons/iconw_mp34_1_select"));
        assert_eq!(
            weapon_icon_path("Granatwerfer (Deployed)"),
            Some("icons/iconw_mortar_ax_1_select")
        );
        assert_eq!(weapon_icon_path(""), None);
        assert_eq!(weapon_icon_path("Railgun"), None);
        // Every mapped icon is part of the preload list.
        for name in [
            "Knife",
            "Thompson",
            "Panzerfaust",
            "Bazooka",
            "MP 34",
            "Granatwerfer",
            "Ka-Bar Knife",
            "Akimbo Colts",
            "Akimbo Silenced Lugers",
            "Silenced Colt",
            "Satchel Detonator",
            "Binoculars",
        ] {
            let path = weapon_icon_path(name).unwrap();
            assert!(UI_VFS_IMAGE_PATHS.contains(&path), "{path} not preloaded");
        }
    }

    #[test]
    fn stock_fallbacks_are_preloaded() {
        for path in UI_VFS_IMAGE_PATHS {
            if let Some(stock) = stock_weapon_icon_fallback(path) {
                assert!(UI_VFS_IMAGE_PATHS.contains(&stock), "{stock} not preloaded");
                assert_eq!(stock_weapon_icon_fallback(stock), None);
            }
        }
    }

    #[test]
    fn lookup_is_extension_and_case_insensitive() {
        let mut images = UiVfsImages::default();
        images.insert(
            "gfx/2d/Compass.tga",
            UiVfsImage::shared(Handle::default(), UVec2::new(256, 256)),
        );
        assert!(images.contains("gfx/2d/compass"));
        assert!(images.contains("GFX/2D/COMPASS.TGA"));
        assert!(!images.contains("gfx/2d/compass2"));
        assert!(!images.contains(""));
    }

    #[test]
    fn premultiply_clears_white_transparent_tga_pixels_for_egui() {
        let mut img = RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([255, 255, 255, 0]));
        img.put_pixel(1, 0, image::Rgba([255, 255, 255, 255]));
        let premul = premultiply_srgb_for_egui(&img).expect("needs premultiplication");
        assert_eq!(&premul[0..4], &[0, 0, 0, 0]);
        assert_eq!(&premul[4..8], &[255, 255, 255, 255]);

        let opaque = RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 50, 255]));
        assert!(premultiply_srgb_for_egui(&opaque).is_none());
    }

    #[test]
    fn menu_asset_helpers_never_select_etlegacy_logo() {
        let mut images = UiVfsImages::default();
        assert_eq!(preferred_huge_logo(&images), "ui/assets/et_logo_huge");
        assert_eq!(preferred_small_logo(&images), "ui/assets/et_logo");
        assert_eq!(preferred_clouds_path(&images), "ui/assets/clouds");

        let dummy = || UiVfsImage::shared(Handle::default(), UVec2::new(128, 128));
        // Even if ET:Legacy PK3s are mounted, ETGold never displays ET:Legacy logos (#317).
        images.insert("ui/assets/etl_logo_huge", dummy());
        images.insert("ui/assets/etl_logo", dummy());
        images.insert("textures/skies_sd/wurzburg_clouds", dummy());
        assert_eq!(preferred_huge_logo(&images), "ui/assets/et_logo_huge");
        assert_eq!(preferred_small_logo(&images), "ui/assets/et_logo");
        assert_eq!(
            preferred_clouds_path(&images),
            "textures/skies_sd/wurzburg_clouds"
        );

        assert_eq!(mod_icon_path("legacy"), "ui/assets/mod_legacy");
        assert_eq!(mod_icon_path("ETMAIN"), "ui/assets/mod_etmain");
        assert_eq!(mod_icon_path("noquarter"), "ui/assets/mod_nq");
        assert_eq!(mod_icon_path("custommod"), "ui/assets/mod_unknown");

        for path in [
            "ui/assets/filter_map",
            "ui/assets/filter_pass",
            "ui/assets/filter_bots",
            "ui/assets/check",
            "ui/assets/mod_legacy",
            "ui/assets/logo_sd",
        ] {
            assert!(UI_VFS_IMAGE_PATHS.contains(&path), "{path} not preloaded");
        }
    }

    /// The pre-LUT per-pixel implementation, kept as the reference for bit-exactness.
    fn reference_premultiply(c: u8, a: u8) -> u8 {
        let s = f32::from(c) / 255.0;
        let linear = if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        };
        let l = linear * (f32::from(a) / 255.0);
        let s = if l <= 0.003_130_8 {
            l * 12.92
        } else {
            1.055 * l.powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    #[test]
    fn premultiply_lut_matches_per_pixel_formula_exactly() {
        let mut img = RgbaImage::new(256, 254);
        for a in 1..255_u8 {
            for c in 0..=255_u8 {
                img.put_pixel(
                    u32::from(c),
                    u32::from(a - 1),
                    image::Rgba([c, 255 - c, c, a]),
                );
            }
        }
        let out = premultiply_srgb_for_egui(&img).expect("translucent colour needs premul");
        for (px, src) in out.as_chunks::<4>().0.iter().zip(img.pixels()) {
            let a = src.0[3];
            assert_eq!(px[0], reference_premultiply(src.0[0], a));
            assert_eq!(px[1], reference_premultiply(src.0[1], a));
            assert_eq!(px[2], reference_premultiply(src.0[2], a));
            assert_eq!(px[3], a);
        }
    }

    #[test]
    fn canonical_lookups_skip_normalization_but_still_miss() {
        let mut images = UiVfsImages::default();
        images.insert(
            "icons/iconw_MP40_1_select.tga",
            UiVfsImage::shared(Handle::default(), UVec2::ONE),
        );
        assert!(is_canonical_key("icons/iconw_mp40_1_select"));
        assert!(!is_canonical_key("icons/iconw_MP40_1_select"));
        assert!(!is_canonical_key("gfx/2d/compass.tga"));
        assert!(!is_canonical_key("/gfx/2d/compass"));
        assert!(images.contains("icons/iconw_mp40_1_select"));
        assert!(images.contains(weapon_icon_path("MP 40").unwrap()));
        assert!(!images.contains("icons/iconw_thompson_1_select"));
        images.mark_missing("gfx/2d/Nothing.tga");
        assert!(images.is_known_missing("gfx/2d/nothing"));
        for path in UI_VFS_IMAGE_PATHS {
            assert!(is_canonical_key(path), "{path} is not a canonical key");
        }
    }

    /// Temporary `base/etmain` VFS with a translucent glow (needs an egui premultiplied copy)
    /// and an opaque image.
    fn temp_ui_vfs(label: &str) -> (std::path::PathBuf, MapVfsResource, RgbaImage) {
        let root =
            std::env::temp_dir().join(format!("etgold-vfs-assets-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (base, home) = (root.join("base"), root.join("home"));
        std::fs::create_dir_all(base.join("etmain/gfx")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();
        let mut glow = RgbaImage::new(2, 1);
        glow.put_pixel(0, 0, image::Rgba([255, 255, 255, 0]));
        glow.put_pixel(1, 0, image::Rgba([255, 128, 0, 128]));
        glow.save(base.join("etmain/gfx/glow.png")).unwrap();
        RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]))
            .save(base.join("etmain/gfx/solid.png"))
            .unwrap();
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
        (root, MapVfsResource::new(vfs), glow)
    }

    #[test]
    fn egui_copy_is_created_lazily_on_first_egui_use() {
        let (root, res, glow) = temp_ui_vfs("lazy");
        let mut assets = Assets::<Image>::default();
        let mut ui = UiVfsImages {
            source: Some(Arc::as_ptr(&res.vfs) as usize),
            ..default()
        };

        let solid = ensure_ui_image(&res, "gfx/solid", &mut assets, &mut ui).unwrap();
        assert_eq!(
            solid.handle, solid.egui_handle,
            "opaque art shares one texture"
        );
        assert!(!ui.egui_pending("gfx/solid"));

        let img = ensure_ui_image(&res, "gfx/glow", &mut assets, &mut ui).unwrap();
        assert_ne!(img.handle, img.egui_handle);
        assert!(ui.egui_pending("gfx/glow"));
        assert_eq!(
            assets.len(),
            2,
            "no premultiplied duplicate until egui asks"
        );
        assert!(assets.get(&img.egui_handle).is_none());
        let straight = assets.get(&img.handle).unwrap();
        assert_eq!(straight.asset_usage, RenderAssetUsages::RENDER_WORLD);

        // Not requested by egui yet: nothing is built.
        let built = materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |_| false);
        assert_eq!(built, 0);
        assert!(ui.egui_pending("gfx/glow"));

        let egui_id = img.egui_handle.id();
        let built =
            materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id);
        assert_eq!(built, 1);
        assert!(!ui.egui_pending("gfx/glow"));
        let expected = premultiply_srgb_for_egui(&glow).unwrap();
        assert_eq!(
            assets.get(&img.egui_handle).unwrap().data.as_deref(),
            Some(&expected[..])
        );
        // Built once only.
        let again =
            materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id);
        assert_eq!(again, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ensure_ui_image_dedupes_cross_module_loads() {
        let (root, res, _) = temp_ui_vfs("dedupe");
        let mut assets = Assets::<Image>::default();
        let mut ui = UiVfsImages {
            source: Some(Arc::as_ptr(&res.vfs) as usize),
            ..default()
        };
        let first = ensure_ui_image(&res, "gfx/solid", &mut assets, &mut ui).unwrap();
        let second = ensure_ui_image(&res, "GFX/Solid.png", &mut assets, &mut ui).unwrap();
        assert_eq!(first.handle, second.handle);
        assert_eq!(assets.len(), 1, "decoded and uploaded once");
        assert!(ensure_ui_image(&res, "gfx/missing", &mut assets, &mut ui).is_none());
        assert!(ui.is_known_missing("gfx/missing"));
        assert!(ensure_ui_image(&res, "gfx/missing", &mut assets, &mut ui).is_none());
        assert_eq!(assets.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn decode_rgba_enforces_dimension_limits_and_rejects_empty() {
        let make_tga_header = |w: u16, h: u16| -> Vec<u8> {
            let mut hdr = vec![0u8; 18];
            hdr[2] = 2; // uncompressed true-color
            hdr[12..14].copy_from_slice(&w.to_le_bytes());
            hdr[14..16].copy_from_slice(&h.to_le_bytes());
            hdr[16] = 32;
            hdr[17] = 0x28;
            hdr
        };

        assert!(decode_rgba(&make_tga_header(0, 0), "empty.tga").is_none());
        assert!(decode_rgba(&make_tga_header(4097, 1), "wide.tga").is_none());
        assert!(decode_rgba(&make_tga_header(1, 4097), "tall.tga").is_none());

        let mut valid = make_tga_header(1, 1);
        valid.extend_from_slice(&[10, 20, 30, 255]);
        let decoded = decode_rgba(&valid, "ok.tga").expect("1x1 TGA within limits");
        assert_eq!(decoded.dimensions(), (1, 1));
    }

    #[test]
    fn build_ui_image_falls_back_on_invalid_dimensions_or_buffer() {
        let zero = build_ui_image(UVec2::ZERO, Vec::new());
        assert_eq!(zero.texture_descriptor.size.width, 1);
        assert_eq!(zero.texture_descriptor.size.height, 1);
        assert_eq!(zero.data.as_deref().map(<[u8]>::len), Some(4));

        let mismatch = build_ui_image(UVec2::new(4, 4), vec![0u8; 8]);
        assert_eq!(mismatch.texture_descriptor.size.width, 1);
        assert_eq!(mismatch.texture_descriptor.size.height, 1);
        assert_eq!(mismatch.data.as_deref().map(<[u8]>::len), Some(4));
    }

    #[test]
    fn command_map_and_et_clouds_loaders_build_mipmaps_and_expected_formats() {
        let (root, res, _) = temp_ui_vfs("mips");
        let mut assets = Assets::<Image>::default();

        let cmd = load_command_map_image(&res.vfs, "gfx/solid", &mut assets).expect("cmd map");
        // 2x2 upscaled 2x -> 4x4 => 3 mip levels (4, 2, 1).
        assert_eq!(cmd.size, UVec2::new(4, 4));
        let cmd_img = assets.get(&cmd.handle).expect("cmd map asset");
        assert_eq!(
            cmd_img.texture_descriptor.format,
            TextureFormat::Rgba8UnormSrgb
        );
        assert_eq!(cmd_img.texture_descriptor.mip_level_count, 3);
        assert_eq!(cmd_img.asset_usage, RenderAssetUsages::RENDER_WORLD);

        let clouds =
            load_et_clouds_image(&res.vfs, "gfx/solid", true, &mut assets).expect("clouds texture");
        let clouds_img = assets.get(&clouds.handle).expect("clouds asset");
        assert_eq!(
            clouds_img.texture_descriptor.format,
            TextureFormat::Rgba8Unorm
        );
        assert_eq!(clouds_img.texture_descriptor.mip_level_count, 2);
        let ImageSampler::Descriptor(desc) = &clouds_img.sampler else {
            panic!("expected sampler descriptor");
        };
        assert_eq!(desc.address_mode_u, ImageAddressMode::Repeat);

        let mask =
            load_et_clouds_image(&res.vfs, "gfx/solid", false, &mut assets).expect("mask texture");
        let mask_img = assets.get(&mask.handle).expect("mask asset");
        assert_eq!(
            mask_img.texture_descriptor.format,
            TextureFormat::Rgba8Unorm
        );
        let ImageSampler::Descriptor(mask_desc) = &mask_img.sampler else {
            panic!("expected sampler descriptor");
        };
        assert_eq!(mask_desc.address_mode_u, ImageAddressMode::ClampToEdge);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn levelshot_cache_evicts_lru_entries_beyond_cap() {
        let root =
            std::env::temp_dir().join(format!("etgold-levelshot-lru-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (base, home) = (root.join("base"), root.join("home"));
        std::fs::create_dir_all(base.join("etmain/levelshots")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let total = MAX_CACHED_LEVELSHOTS + 4;
        let sample = RgbaImage::from_pixel(2, 2, image::Rgba([64, 96, 128, 255]));
        for i in 0..total {
            sample
                .save(base.join(format!("etmain/levelshots/map{i}.png")))
                .unwrap();
        }
        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
        let mut assets = Assets::<Image>::default();
        let mut ui = UiVfsImages::default();

        for i in 0..MAX_CACHED_LEVELSHOTS {
            let key = ensure_levelshot_loaded(&vfs, &format!("map{i}"), &mut assets, &mut ui);
            assert_eq!(key.as_deref(), Some(format!("levelshots/map{i}").as_str()));
        }
        assert_eq!(ui.len(), MAX_CACHED_LEVELSHOTS);
        assert_eq!(assets.len(), MAX_CACHED_LEVELSHOTS);

        // Touch `map0` so `map1` becomes the least recently used entry.
        assert_eq!(
            ensure_levelshot_loaded(&vfs, "map0", &mut assets, &mut ui).as_deref(),
            Some("levelshots/map0")
        );

        for i in MAX_CACHED_LEVELSHOTS..total {
            let loaded = ensure_levelshot_loaded(&vfs, &format!("map{i}"), &mut assets, &mut ui);
            assert!(loaded.is_some());
        }
        assert_eq!(ui.len(), MAX_CACHED_LEVELSHOTS);
        assert_eq!(assets.len(), MAX_CACHED_LEVELSHOTS);
        assert!(
            ui.contains("levelshots/map0"),
            "touched entry must stay cached"
        );
        assert!(!ui.contains("levelshots/map1"), "LRU entry must be evicted");
        assert!(
            !ui.is_known_missing("levelshots/map1"),
            "evicted entry must remain reloadable"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shader_aliased_image_materializes_egui_copy_from_target_path() {
        let root = std::env::temp_dir().join(format!(
            "etgold-vfs-assets-shader-alias-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let (base, home) = (root.join("base"), root.join("home"));
        std::fs::create_dir_all(base.join("etmain/gfx")).unwrap();
        std::fs::create_dir_all(base.join("etmain/scripts")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let mut glow = RgbaImage::new(2, 1);
        glow.put_pixel(0, 0, image::Rgba([255, 255, 255, 0]));
        glow.put_pixel(1, 0, image::Rgba([255, 128, 0, 128]));
        glow.save(base.join("etmain/gfx/glow.png")).unwrap();
        std::fs::write(
            base.join("etmain/scripts/test_ui.shader"),
            "sprites/cm_medic_revive\n{\n\t{\n\t\tmap gfx/glow.png\n\t}\n}\n\
             sprites/cm_medic_revive_alt\n{\n\t{\n\t\tmap gfx/glow.png\n\t}\n}\n",
        )
        .unwrap();

        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
        let res = MapVfsResource::new(vfs);
        let mut assets = Assets::<Image>::default();
        let mut ui = UiVfsImages {
            source: Some(Arc::as_ptr(&res.vfs) as usize),
            ..default()
        };

        let img = ensure_ui_image(&res, "sprites/cm_medic_revive", &mut assets, &mut ui).unwrap();
        assert_ne!(img.handle, img.egui_handle);
        assert!(ui.egui_pending("sprites/cm_medic_revive"));

        let egui_id = img.egui_handle.id();
        let built =
            materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id);
        assert_eq!(
            built, 1,
            "must re-decode from gfx/glow, not the shader alias"
        );
        assert!(!ui.egui_pending("sprites/cm_medic_revive"));
        let expected = premultiply_srgb_for_egui(&glow).unwrap();
        assert_eq!(
            assets.get(&img.egui_handle).unwrap().data.as_deref(),
            Some(&expected[..])
        );

        // A second shader alias pointing at the same target reuses the materialized egui handle
        // without re-queueing it.
        let alt =
            ensure_ui_image(&res, "sprites/cm_medic_revive_alt", &mut assets, &mut ui).unwrap();
        assert_eq!(alt.egui_handle, img.egui_handle);
        assert!(!ui.egui_pending("sprites/cm_medic_revive_alt"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn enhance_crosshair_upscales_bleeds_and_builds_mip_chain() {
        assert!(is_crosshair_image_path("gfx/2d/crosshairb"));
        assert!(is_crosshair_image_path("GFX/2D/CrosshairB_Alt"));
        assert!(!is_crosshair_image_path("gfx/2d/compass"));

        // 64x64 stock-like crosshair: crisp white cross + transparent black background.
        let mut src = RgbaImage::from_pixel(64, 64, image::Rgba([0, 0, 0, 0]));
        for i in 24..40 {
            src.put_pixel(32, i, image::Rgba([255, 255, 255, 255]));
            src.put_pixel(i, 32, image::Rgba([255, 255, 255, 255]));
        }
        // Semi-transparent accent dot off to the side must keep its opacity.
        src.put_pixel(10, 10, image::Rgba([255, 255, 255, 128]));

        let enhanced = enhance_crosshair_rgba(src);
        assert_eq!(enhanced.dimensions(), (512, 512));
        // Centre of the cross stays opaque white.
        let center = enhanced.get_pixel(260, 260);
        assert_eq!(center.0, [255, 255, 255, 255]);
        // Semi-transparent dot centre keeps ~128 alpha instead of being thresholded away.
        let dot = enhanced.get_pixel(84, 84);
        assert!((96..=160).contains(&dot[3]), "dot alpha={}", dot[3]);
        // Transparent pixels adjacent to the white stroke carry bled white RGB (no dark halo).
        let near = enhanced.get_pixel(260, 180);
        assert_eq!(near[3], 0);
        assert_eq!([near[0], near[1], near[2]], [255, 255, 255]);

        let image = build_alpha_weighted_mip_image(enhanced);
        assert_eq!(image.texture_descriptor.mip_level_count, 10);
        let data = image.data.as_deref().unwrap();
        assert_eq!(data.len(), mip_chain_total_bytes(512, 512));
    }

    #[test]
    fn filter_blend_reticle_masks_convert_white_center_to_transparent_alpha() {
        let mut mask = RgbaImage::new(3, 1);
        mask.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
        mask.put_pixel(1, 0, image::Rgba([188, 188, 188, 255]));
        mask.put_pixel(2, 0, image::Rgba([255, 255, 255, 255]));
        let converted = convert_filter_mask_to_alpha(mask);
        assert_eq!(converted.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(converted.get_pixel(2, 0).0, [0, 0, 0, 0]);
        let mid = converted.get_pixel(1, 0).0;
        assert_eq!([mid[0], mid[1], mid[2]], [0, 0, 0]);
        assert!(
            (100..=155).contains(&mid[3]),
            "mid-grey sRGB must convert to partial vignette alpha, got {}",
            mid[3]
        );

        let root = std::env::temp_dir().join(format!(
            "etgold-vfs-assets-filter-mask-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let (base, home) = (root.join("base"), root.join("home"));
        std::fs::create_dir_all(base.join("etmain/gfx/misc")).unwrap();
        std::fs::create_dir_all(base.join("etmain/scripts")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();

        let mut scope_tex = RgbaImage::new(2, 1);
        scope_tex.put_pixel(0, 0, image::Rgba([0, 0, 0, 255]));
        scope_tex.put_pixel(1, 0, image::Rgba([255, 255, 255, 255]));
        scope_tex
            .save(base.join("etmain/gfx/misc/reticlesimple.png"))
            .unwrap();
        scope_tex
            .save(base.join("etmain/gfx/misc/binocsimple.png"))
            .unwrap();
        std::fs::write(
            base.join("etmain/scripts/reticle_test.shader"),
            "gfx/misc/reticlesimple\n{\n\t{\n\t\tmap gfx/misc/reticlesimple.png\n\
             \t\tblendFunc GL_ZERO GL_SRC_COLOR\n\t}\n}\n",
        )
        .unwrap();

        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "etmain")).unwrap();
        let res = MapVfsResource::new(vfs);
        let mut assets = Assets::<Image>::default();
        let mut ui = UiVfsImages {
            source: Some(Arc::as_ptr(&res.vfs) as usize),
            ..default()
        };

        // Explicit `blendFunc GL_ZERO GL_SRC_COLOR` shader converts white interior to alpha 0.
        let scope = ensure_ui_image(&res, "gfx/misc/reticlesimple", &mut assets, &mut ui).unwrap();
        let scope_px = assets.get(&scope.handle).unwrap().data.as_deref().unwrap();
        assert_eq!(&scope_px[0..4], &[0, 0, 0, 255]);
        assert_eq!(&scope_px[4..8], &[0, 0, 0, 0]);

        // Stock opaque `gfx/misc/binocsimple` without a shader script still converts safely.
        let binoc = ensure_ui_image(&res, "gfx/misc/binocsimple", &mut assets, &mut ui).unwrap();
        let binoc_px = assets.get(&binoc.handle).unwrap().data.as_deref().unwrap();
        assert_eq!(&binoc_px[0..4], &[0, 0, 0, 255]);
        assert_eq!(&binoc_px[4..8], &[0, 0, 0, 0]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn menu_ui_images_ignore_mods_while_hud_images_allow_mod_overrides() {
        assert!(is_menu_ui_image_path("ui/assets/et_logo_huge"));
        assert!(is_menu_ui_image_path("UI/Assets/ET_Logo.TGA"));
        assert!(is_menu_ui_image_path("textures/skies_sd/wurzburg_clouds"));
        assert!(is_menu_ui_image_path("textures/skies_sd/ydnar_lightning"));
        assert!(is_menu_ui_image_path("gfx/loading/camp_map"));
        assert!(is_menu_ui_image_path("ui/assets/portraits/text_win"));
        assert!(is_menu_ui_image_path("gfx/limbo/medals00"));
        assert!(!is_menu_ui_image_path("ui/assets/hudsprint"));
        assert!(!is_menu_ui_image_path("gfx/hud/ic_health"));
        assert!(!is_menu_ui_image_path("gfx/2d/crosshaira"));
        assert!(!is_menu_ui_image_path("icons/iconw_mp40_1_select"));

        let root = std::env::temp_dir().join(format!(
            "etgold-vfs-assets-mod-isolation-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let (base, home) = (root.join("base"), root.join("home"));
        std::fs::create_dir_all(base.join("etmain/ui/assets")).unwrap();
        std::fs::create_dir_all(base.join("etmain/gfx/hud")).unwrap();
        std::fs::create_dir_all(home.join("jaymod/ui/assets")).unwrap();
        std::fs::create_dir_all(home.join("jaymod/gfx/hud")).unwrap();
        std::fs::create_dir_all(home.join("jaymod/scripts")).unwrap();

        // Stock etmain translucent logo (non-black transparent pixel forces lazy egui copy) + HUD.
        let mut stock_logo = RgbaImage::new(2, 1);
        stock_logo.put_pixel(0, 0, image::Rgba([10, 20, 30, 0]));
        stock_logo.put_pixel(1, 0, image::Rgba([10, 20, 30, 255]));
        stock_logo
            .save(base.join("etmain/ui/assets/et_logo_huge.png"))
            .unwrap();
        RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 255]))
            .save(base.join("etmain/gfx/hud/ic_health.png"))
            .unwrap();

        // Mod overrides both the menu logo and the HUD health icon, plus adds a mod shader.
        let mut mod_logo = RgbaImage::new(2, 1);
        mod_logo.put_pixel(0, 0, image::Rgba([250, 0, 0, 0]));
        mod_logo.put_pixel(1, 0, image::Rgba([250, 0, 0, 255]));
        mod_logo
            .save(home.join("jaymod/ui/assets/et_logo_huge.png"))
            .unwrap();
        RgbaImage::from_pixel(2, 2, image::Rgba([250, 0, 0, 255]))
            .save(home.join("jaymod/gfx/hud/ic_health.png"))
            .unwrap();
        std::fs::write(
            home.join("jaymod/scripts/mod_ui.shader"),
            "ui/assets/et_logo_huge\n{\n\t{\n\t\tmap ui/assets/et_logo_huge.png\n\
             \t\tblendFunc GL_ZERO GL_SRC_COLOR\n\t}\n}\n",
        )
        .unwrap();

        let vfs = Vfs::mount(etgold_vfs::VfsConfig::new(&base, &home, "jaymod")).unwrap();
        let res = MapVfsResource::new(vfs);
        let mut assets = Assets::<Image>::default();
        let mut ui = UiVfsImages {
            source: Some(Arc::as_ptr(&res.vfs) as usize),
            ..default()
        };

        // Menu logo comes strictly from stock etmain (both straight handle and lazy egui copy).
        let logo = ensure_ui_image(&res, "ui/assets/et_logo_huge", &mut assets, &mut ui).unwrap();
        let logo_px = assets.get(&logo.handle).unwrap().data.as_deref().unwrap();
        assert_eq!(&logo_px[4..8], &[10, 20, 30, 255]);
        let egui_id = logo.egui_handle.id();
        assert_eq!(
            materialize_requested_egui_images(&res.vfs, &mut assets, &mut ui, |id| id == egui_id),
            1
        );
        let egui_px = assets
            .get(&logo.egui_handle)
            .unwrap()
            .data
            .as_deref()
            .unwrap();
        assert_eq!(&egui_px[4..8], &[10, 20, 30, 255]);

        // In-game HUD icon picks up the mod override.
        let health = ensure_ui_image(&res, "gfx/hud/ic_health", &mut assets, &mut ui).unwrap();
        let health_px = assets.get(&health.handle).unwrap().data.as_deref().unwrap();
        assert_eq!(&health_px[0..4], &[250, 0, 0, 255]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
