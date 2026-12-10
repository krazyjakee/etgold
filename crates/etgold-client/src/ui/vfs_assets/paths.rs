//! UI image path tables and resolvers (icons, flags, medals, levelshots, logos).

use super::*;

/// Image extensions searched (in Q3 / W:ET priority order) for extension-less shader names.
pub const IMAGE_EXTENSIONS: [&str; 5] = ["tga", "jpg", "jpeg", "png", "webp"];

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
    // Debriefing victory banners & skill medals (`cg_debriefing.c`).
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
    "icons/iconw_bar_1_select",
    "icons/iconw_stg44_1_select",
    "icons/iconw_shotgun_1_select",
    "icons/iconw_venom_1_select",
    "icons/iconw_stenmkii_1_select",
    "icons/iconw_ppsh_1_select",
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
pub(super) const MENU_ONLY_EXTRA_PATHS: &[&str] = &[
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
pub(super) fn is_canonical_key(path: &str) -> bool {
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
    } else if has("stg 44") || has("stg44") {
        "icons/iconw_stg44_1_select"
    } else if has("shotgun") {
        "icons/iconw_shotgun_1_select"
    } else if has("venom") {
        "icons/iconw_venom_1_select"
    } else if has("ppsh") {
        "icons/iconw_ppsh_1_select"
    } else if has("johnson") {
        "icons/iconw_fg42_1_select"
    } else if has("portal") {
        "icons/iconw_colt_1_select"
    } else if n == "bar" || n.starts_with("bar ") {
        "icons/iconw_bar_1_select"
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
        "icons/iconw_stg44_1_select" | "icons/iconw_ppsh_1_select" => "icons/iconw_mp40_1_select",
        "icons/iconw_shotgun_1_select" => "icons/iconw_kar98_1_select",
        "icons/iconw_venom_1_select" => "icons/iconw_mg42_1_select",
        "icons/iconw_bar_1_select" => "icons/iconw_fg42_1_select",
        "icons/iconw_akimbocolts_1_select" => "icons/iconw_colt_1_select",
        "icons/iconw_akimbolugers_1_select" => "icons/iconw_luger_1_select",
        "icons/iconw_silencedluger_1_select"
        | "icons/iconw_silencedcolt_1_select"
        | "icons/iconw_silencedakimbolugers_1_select"
        | "icons/iconw_silencedakimbocolts_1_select" => "icons/iconw_silencer_1_select",
        _ => return None,
    })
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
    let lower = fs_game.trim().to_ascii_lowercase();
    match lower.as_str() {
        "legacy" => "ui/assets/mod_legacy",
        "etmain" | "" => "ui/assets/mod_etmain",
        "etpub" => "ui/assets/mod_etpub",
        "jaymod" => "ui/assets/mod_jaymod",
        "nq" | "noquarter" => "ui/assets/mod_nq",
        "nitmod" | "n!tmod" => "ui/assets/mod_nitmod",
        "silent" => "ui/assets/mod_silent",
        "etjump" => "ui/assets/mod_etjump",
        "etrun" => "ui/assets/mod_etrun",
        "tcetest" | "tc" => "ui/assets/mod_tc",
        "tjmod" => "ui/assets/mod_tjmod",
        "etnam" => "ui/assets/mod_etnam",
        _ if lower.starts_with("jaymod") => "ui/assets/mod_jaymod",
        _ if lower.starts_with("silent") => "ui/assets/mod_silent",
        _ if lower.starts_with("nitmod") || lower.starts_with("n!tmod") => "ui/assets/mod_nitmod",
        _ if lower.starts_with("etjump") => "ui/assets/mod_etjump",
        _ if lower.starts_with("noquarter")
            || lower.starts_with("nq_")
            || lower.starts_with("nq-")
            || lower.starts_with("nq ") =>
        {
            "ui/assets/mod_nq"
        }
        _ => "ui/assets/mod_unknown",
    }
}

pub(super) fn resolve_shader_map_path<'a>(vfs: &'a MapVfsResource, path: &str) -> Option<&'a str> {
    let shader = vfs.shaders.get(path)?;
    shader
        .stages
        .iter()
        .filter_map(|stage| stage.map.as_ref()?.primary_texture())
        .next()
}
