//! `weapons/<name>.weap` weapon definitions (`CG_RegisterWeaponFromWeaponFile`) and
//! `weapon.cfg` first-person animation tables (`CG_ParseWeaponConfig`).
//!
//! Parses the `client { ... }` keys including models, skins, flash colour, `weaponLink` parts,
//! weapon sounds (`flashSound`, `reloadSound`, `overheatSound`, ...), and HUD/limbo icons
//! (`weaponIcon`, `weaponSelectedIcon`, `weaponSimpleIcon`, `weaponCardIcon`, ...).

use etgold_vfs::Vfs;

use crate::error::ModelError;

mod config;
mod tokens;

pub use config::{
    WeapLerpFrame, WeaponAnimation, load_weapon_config, parse_weapon_config, part_frame,
};
use tokens::{Token, Tokens, tokenize};

/// `W_MAX_PARTS`: number of `weaponLink` part slots (stock W:ET uses `7`; No Quarter raises it
/// to `10` for 9-part models such as `weapons/shotgun.weap`).
pub const W_MAX_PARTS: usize = 10;
/// `weaponInfo_t::modModels` slots (`modModel <n> "<path>"`).
pub const MAX_MOD_MODELS: usize = 6;
/// `MAX_WP_ANIMATIONS` (`weapAnimNumber_t`, including No Quarter's `WEAP_FASTDROP` /
/// `WEAP_FASTRAISE` at slots 13–14).
pub const MAX_WP_ANIMATIONS: usize = 15;
/// `MAX_WEAPON_SOUNDS`: maximum sound variants per `.weap` sound key (ET:Legacy `cg_local.h`).
pub const MAX_WEAPON_SOUNDS: usize = 5;
/// `W_MAX_SND_SURF`: number of surface sound slots in `missileBouncingSound` / `impactSound`.
pub const W_MAX_SND_SURF: usize = 12;

/// Surface sound categories in ET:Legacy `soundSurface_t` (`cg_local.h` / `soundSurfaceTable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum SoundSurface {
    /// `W_SND_SURF_DEFAULT` (`"default"`).
    Default = 0,
    /// `W_SND_SURF_FAR` (`"far"`).
    Far = 1,
    /// `W_SND_SURF_METAL` (`"metal"`).
    Metal = 2,
    /// `W_SND_SURF_WOOD` (`"wood"`).
    Wood = 3,
    /// `W_SND_SURF_GRASS` (`"grass"`).
    Grass = 4,
    /// `W_SND_SURF_GRAVEL` (`"gravel"`).
    Gravel = 5,
    /// `W_SND_SURF_GLASS` (`"glass"`).
    Glass = 6,
    /// `W_SND_SURF_SNOW` (`"snow"`).
    Snow = 7,
    /// `W_SND_SURF_ROOF` (`"roof"`).
    Roof = 8,
    /// `W_SND_SURF_CARPET` (`"carpet"`).
    Carpet = 9,
    /// `W_SND_SURF_WATER` (`"water"`).
    Water = 10,
    /// `W_SND_SURF_FLESH` (`"flesh"`).
    Flesh = 11,
}

impl SoundSurface {
    /// All [`SoundSurface`] variants in `soundSurface_t` order.
    pub const ALL: [Self; W_MAX_SND_SURF] = [
        Self::Default,
        Self::Far,
        Self::Metal,
        Self::Wood,
        Self::Grass,
        Self::Gravel,
        Self::Glass,
        Self::Snow,
        Self::Roof,
        Self::Carpet,
        Self::Water,
        Self::Flesh,
    ];

    /// Case-insensitive lookup matching ET:Legacy `soundSurfaceTable[].surfaceName`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "default" => Some(Self::Default),
            "far" => Some(Self::Far),
            "metal" => Some(Self::Metal),
            "wood" => Some(Self::Wood),
            "grass" => Some(Self::Grass),
            "gravel" => Some(Self::Gravel),
            "glass" => Some(Self::Glass),
            "snow" => Some(Self::Snow),
            "roof" => Some(Self::Roof),
            "carpet" => Some(Self::Carpet),
            "water" => Some(Self::Water),
            "flesh" => Some(Self::Flesh),
            _ => None,
        }
    }

    /// Array index (`0..W_MAX_SND_SURF`).
    #[must_use]
    pub const fn as_index(self) -> usize {
        self as usize
    }

    /// Canonical `.weap` key name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Far => "far",
            Self::Metal => "metal",
            Self::Wood => "wood",
            Self::Grass => "grass",
            Self::Gravel => "gravel",
            Self::Glass => "glass",
            Self::Snow => "snow",
            Self::Roof => "roof",
            Self::Carpet => "carpet",
            Self::Water => "water",
            Self::Flesh => "flesh",
        }
    }
}

/// Weapon animation slot indices (`weapAnimNumber_t`).
pub mod weap_anim {
    pub const IDLE1: usize = 0;
    pub const IDLE2: usize = 1;
    pub const ATTACK1: usize = 2;
    pub const ATTACK2: usize = 3;
    pub const ATTACK_LASTSHOT: usize = 4;
    pub const DROP: usize = 5;
    pub const RAISE: usize = 6;
    pub const RELOAD1: usize = 7;
    pub const RELOAD2: usize = 8;
    pub const RELOAD3: usize = 9;
    pub const ALTSWITCHFROM: usize = 10;
    pub const ALTSWITCHTO: usize = 11;
    pub const DROP2: usize = 12;
}

/// One `weaponLink { part N { tag ... model ... } }` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WeaponPart {
    /// Part slot (`0..W_MAX_PARTS`).
    pub index: usize,
    /// Parent tag on the hands model (`tag_barrel`, `tag_barrel2`, ...).
    pub tag: String,
    /// Part model path.
    pub model: String,
    /// Default `.skin`.
    pub skin: Option<String>,
    /// Axis team `.skin`.
    pub axis_skin: Option<String>,
    /// Allied team `.skin`.
    pub allied_skin: Option<String>,
}

/// `firstPerson { ... }` / `thirdPerson { ... }` block.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeaponViewModel {
    /// Gun model (`weaponModel[type].model`).
    pub model: Option<String>,
    /// Default `.skin`.
    pub skin: Option<String>,
    /// Axis team `.skin`.
    pub axis_skin: Option<String>,
    /// Allied team `.skin`.
    pub allied_skin: Option<String>,
    /// Muzzle flash model, attached on `tag_flash`.
    pub flash_model: Option<String>,
    pub flash_scale: Option<f32>,
    /// `ejectBrassOffset` (`forward left up` from `tag_brass`).
    pub eject_brass_offset: Option<[f32; 3]>,
    /// ET:Legacy `dynFov90` viewmodel shift at `cg_fov 90` (`up forward right`).
    pub dyn_fov_90: Option<[f32; 3]>,
    /// ET:Legacy `dynFov120` viewmodel shift at `cg_fov 120` (`up forward right`).
    pub dyn_fov_120: Option<[f32; 3]>,
    /// `weaponLink` parts (first person only in stock data).
    pub parts: Vec<WeaponPart>,
}

/// Sound paths declared in a `.weap` `client { ... }` block (`weaponInfo_t` sound handles).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WeaponSounds {
    pub pickup: Option<String>,
    /// `flashSound` entries (primary fire; supports repeated lines or counted prefixes, up to
    /// [`MAX_WEAPON_SOUNDS`] variants).
    pub flash: Vec<String>,
    /// `flashEchoSound` entries (distant fire echo; up to [`MAX_WEAPON_SOUNDS`] variants).
    pub flash_echo: Vec<String>,
    /// `lastShotSound` entries (final clip round; up to [`MAX_WEAPON_SOUNDS`] variants).
    pub last_shot: Vec<String>,
    /// `readySound` (looping idle hum).
    pub ready: Option<String>,
    /// `firingSound` (looping firing hum).
    pub firing: Option<String>,
    pub overheat: Option<String>,
    pub reload: Option<String>,
    /// `reloadFastSound` (skill-accelerated reload).
    pub reload_fast: Option<String>,
    pub spinup: Option<String>,
    pub spindown: Option<String>,
    pub switch: Option<String>,
    /// `noAmmoSound` (dry-fire click).
    pub no_ammo: Option<String>,
    /// `missileSound` (projectile flight loop).
    pub missile: Option<String>,
    /// `missileFallSound` (falling shell whistle; ET supports up to `MAX_WEAPON_SOUNDS` variants).
    pub missile_fall: Vec<String>,
    /// `missileBouncingSound { <surface> ... }` per-[`SoundSurface`] bounce clips.
    pub missile_bouncing: [Vec<String>; W_MAX_SND_SURF],
    /// `impactSound { <surface> ... }` per-[`SoundSurface`] impact / explosion clips.
    pub impact: [Vec<String>; W_MAX_SND_SURF],
    /// `impactSoundRange` (distant `"far"` impact audio stick range in Quake units).
    pub impact_range: Option<i32>,
    /// `impactSoundVolume` (`trap_S_StartSoundVControl` scale `0..=255`, default `127`).
    pub impact_volume: Option<i32>,
}

impl WeaponSounds {
    /// Surface-indexed `impactSound` variants for `surface`.
    #[must_use]
    pub fn impact_sounds(&self, surface: SoundSurface) -> &[String] {
        &self.impact[surface.as_index()]
    }
}

/// HUD and limbo icon shaders / scales declared in a `.weap` `client { ... }` block.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeaponIcons {
    pub icon: Option<String>,
    /// `weaponIconScale` (`1` or `2` in stock data).
    pub icon_scale: Option<f32>,
    pub selected_icon: Option<String>,
    pub simple_icon: Option<String>,
    /// `weaponSimpleIconScale` (`[w, h]`).
    pub simple_icon_scale: Option<[f32; 2]>,
    pub card_icon: Option<String>,
    /// `weaponCardScale` (`[w, h]`).
    pub card_scale: Option<[f32; 2]>,
    /// `weaponCardPointS` (`[s0, s1]`).
    pub card_point_s: Option<[f32; 2]>,
    /// `weaponCardPointT` (`[t0, t1]`).
    pub card_point_t: Option<[f32; 2]>,
}

/// Parsed `client { ... }` contents of a `.weap` file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeaponFile {
    /// `standModel` (dropped weapons are placed on its `tag_stand`).
    pub stand_model: Option<String>,
    /// `offset <x> <y> <z>`: first-person view-space weapon offset (`CG_AddViewWeapon`).
    pub offset: Option<[f32; 3]>,
    /// `foreShorten <f>`: first-person depth foreshortening scale (`weaponInfo_t::foreShorten`).
    pub fore_shorten: Option<f32>,
    /// `pickupModel` (`weaponModel[W_PU_MODEL]`).
    pub pickup_model: Option<String>,
    /// `weaponConfig` (`weapon.cfg` animation table).
    pub weapon_config: Option<String>,
    /// `handsModel` (animated first-person hands carrying `tag_weapon` and the part tags).
    pub hands_model: Option<String>,
    /// `missileModel` for projectiles fired / thrown by this weapon.
    pub missile_model: Option<String>,
    /// `missileAlliedSkin` (`.skin` applied to Allied projectiles/planted explosives).
    pub missile_allied_skin: Option<String>,
    /// `missileAxisSkin` (`.skin` applied to Axis projectiles/planted explosives).
    pub missile_axis_skin: Option<String>,
    /// `missileTrailFunc` (`"GrenadeTrail"`, `"RocketTrail"`, `"PyroSmokeTrail"`, `"DynamiteTrail"`).
    pub missile_trail_func: Option<String>,
    /// `missileDlight` (projectile dynamic light radius in Quake units).
    pub missile_dlight: Option<f32>,
    /// `missileDlightColor` (projectile dynamic light RGB `[0.0..=1.0]`).
    pub missile_dlight_color: Option<[f32; 3]>,
    pub flash_dlight_color: Option<[f32; 3]>,
    /// `droppedAnglesHack` (roll dropped weapons onto their side).
    pub dropped_angles_hack: bool,
    /// `modModel <n>` models / shaders (`weaponInfo_t::modModels`): landmine team marker flags
    /// (`0` Allied, `1` Axis), rifle-grenade / scope attachments, satchel detonator parts.
    pub mod_models: [Option<String>; MAX_MOD_MODELS],
    /// `ejectBrassFunc` (`MachineGunEjectBrass` / `PanzerFaustEjectBrass`).
    pub eject_brass_func: Option<String>,
    /// Weapon sound overrides declared in `client { ... }`.
    pub sounds: WeaponSounds,
    /// HUD / limbo weapon icon overrides declared in `client { ... }`.
    pub icons: WeaponIcons,
    /// `firstPerson { ... }`.
    pub first_person: WeaponViewModel,
    /// `thirdPerson { ... }`.
    pub third_person: WeaponViewModel,
}

/// Non-fatal diagnostic emitted when an optional `.weap` field or sub-entry is malformed and
/// skipped while keeping the rest of the weapon definition intact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeaponParseDiagnostic {
    /// 1-based line number in the `.weap` script.
    pub line: usize,
    /// Human-readable description of the skipped field or entry.
    pub message: String,
}

/// Result of parsing a `.weap` script via [`WeaponFile::parse_with_diagnostics`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedWeaponFile {
    /// Extracted `client { ... }` weapon metadata.
    pub file: WeaponFile,
    /// Non-fatal diagnostics for malformed optional fields or entries.
    pub diagnostics: Vec<WeaponParseDiagnostic>,
}

fn opt_model(s: String) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

fn extend_sounds_capped(dest: &mut Vec<String>, incoming: Vec<String>) {
    for sound in incoming {
        if dest.len() >= MAX_WEAPON_SOUNDS {
            break;
        }
        dest.push(sound);
    }
}

/// `CG_RW_ParseSoundSurface`: parses `missileBouncingSound { ... }` and `impactSound { ... }`.
fn parse_sound_surface(
    t: &mut Tokens<'_>,
    block_name: &str,
    block_line: usize,
    dest: &mut [Vec<String>; W_MAX_SND_SURF],
) -> Result<(), ModelError> {
    if !t.opt_open(block_name, block_line)? {
        return Ok(());
    }
    loop {
        let Some(tok) = t.next() else {
            return Err(t.err(format!("unexpected end of {block_name} block")));
        };
        if tok.is_close() {
            break;
        }
        let key_line = tok.line;
        let key = tok.text;
        if let Some(surface) = SoundSurface::from_name(key) {
            let sounds = t.parse_weapon_sounds(key, key_line);
            if !sounds.is_empty() {
                let slot = &mut dest[surface.as_index()];
                slot.clear();
                extend_sounds_capped(slot, sounds);
            }
        } else {
            t.warn(key_line, format!("unknown surface '{key}' in {block_name}"));
            t.skip_value(key_line)?;
        }
    }
    Ok(())
}

fn parse_part(t: &mut Tokens<'_>, part_line: usize) -> Result<Option<WeaponPart>, ModelError> {
    let Some(index_tok) = t.opt_string("part", part_line) else {
        if t.peek().is_some_and(Token::is_open) {
            t.skip_braced_block()?;
        }
        return Ok(None);
    };
    let index = match index_tok.parse::<usize>() {
        Ok(index) if index < W_MAX_PARTS => index,
        Ok(index) => {
            t.warn(part_line, format!("part number {index} out of range"));
            if t.peek().is_some_and(Token::is_open) {
                t.skip_braced_block()?;
            }
            return Ok(None);
        }
        Err(_) => {
            t.warn(part_line, format!("bad part number '{index_tok}'"));
            if t.peek().is_some_and(Token::is_open) {
                t.skip_braced_block()?;
            }
            return Ok(None);
        }
    };
    if !t.opt_open("part", part_line)? {
        return Ok(None);
    }
    let mut part = WeaponPart {
        index,
        ..WeaponPart::default()
    };
    loop {
        let Some(tok) = t.next() else {
            return Err(t.err("unexpected end of part block"));
        };
        if tok.is_close() {
            break;
        }
        let key_line = tok.line;
        let key = tok.text.to_ascii_lowercase();
        match key.as_str() {
            "tag" => {
                if let Some(s) = t.opt_string("tag", key_line) {
                    part.tag = s;
                }
            }
            "model" => {
                if let Some(s) = t.opt_string("model", key_line) {
                    part.model = s;
                }
            }
            "skin" => {
                if let Some(s) = t.opt_string("skin", key_line) {
                    part.skin = opt_model(s);
                }
            }
            "axisskin" => {
                if let Some(s) = t.opt_string("axisSkin", key_line) {
                    part.axis_skin = opt_model(s);
                }
            }
            "alliedskin" => {
                if let Some(s) = t.opt_string("alliedSkin", key_line) {
                    part.allied_skin = opt_model(s);
                }
            }
            _ => t.skip_value(key_line)?,
        }
    }
    Ok(Some(part))
}

fn parse_view(
    t: &mut Tokens<'_>,
    block_name: &str,
    block_line: usize,
    view: &mut WeaponViewModel,
) -> Result<(), ModelError> {
    if !t.opt_open(block_name, block_line)? {
        return Ok(());
    }
    loop {
        let Some(tok) = t.next() else {
            return Err(t.err("unexpected end of view block"));
        };
        if tok.is_close() {
            break;
        }
        let key_line = tok.line;
        let key = tok.text.to_ascii_lowercase();
        match key.as_str() {
            "model" => {
                if let Some(s) = t.opt_string("model", key_line) {
                    view.model = opt_model(s);
                }
            }
            "skin" => {
                if let Some(s) = t.opt_string("skin", key_line) {
                    view.skin = opt_model(s);
                }
            }
            "axisskin" => {
                if let Some(s) = t.opt_string("axisSkin", key_line) {
                    view.axis_skin = opt_model(s);
                }
            }
            "alliedskin" => {
                if let Some(s) = t.opt_string("alliedSkin", key_line) {
                    view.allied_skin = opt_model(s);
                }
            }
            "flashmodel" => {
                if let Some(s) = t.opt_string("flashModel", key_line) {
                    view.flash_model = opt_model(s);
                }
            }
            "flashscale" => {
                if let Some(v) = t.opt_float("flashScale", key_line) {
                    view.flash_scale = Some(v);
                }
            }
            "ejectbrassoffset" => {
                if let Some(v) = t.opt_vec3("ejectBrassOffset", key_line) {
                    view.eject_brass_offset = Some(v);
                }
            }
            "dynfov90" => {
                if let Some(v) = t.opt_vec3("dynFov90", key_line) {
                    view.dyn_fov_90 = Some(v);
                }
            }
            "dynfov120" => {
                if let Some(v) = t.opt_vec3("dynFov120", key_line) {
                    view.dyn_fov_120 = Some(v);
                }
            }
            "weaponlink" => {
                if t.opt_open("weaponLink", key_line)? {
                    loop {
                        let Some(sub) = t.next() else {
                            return Err(t.err("unexpected end of weaponLink"));
                        };
                        if sub.is_close() {
                            break;
                        }
                        let sub_line = sub.line;
                        let sub_key = sub.text.to_ascii_lowercase();
                        match sub_key.as_str() {
                            "part" => {
                                if let Some(part) = parse_part(t, sub_line)? {
                                    view.parts.retain(|p| p.index != part.index);
                                    view.parts.push(part);
                                }
                            }
                            other => {
                                t.warn(sub_line, format!("unexpected '{other}' in weaponLink"));
                                t.skip_value(sub_line)?;
                            }
                        }
                    }
                    view.parts.sort_by_key(|p| p.index);
                }
            }
            _ => t.skip_value(key_line)?,
        }
    }
    Ok(())
}

fn parse_client(t: &mut Tokens<'_>, weap: &mut WeaponFile) -> Result<(), ModelError> {
    t.expect_open()?;
    loop {
        let Some(tok) = t.next() else {
            return Err(t.err("unexpected end of client block"));
        };
        if tok.is_close() {
            return Ok(());
        }
        let key_line = tok.line;
        let key = tok.text.to_ascii_lowercase();
        match key.as_str() {
            "standmodel" => {
                if let Some(s) = t.opt_string("standModel", key_line) {
                    weap.stand_model = opt_model(s);
                }
            }
            "offset" => {
                if let Some(v) = t.opt_vec3("offset", key_line) {
                    weap.offset = Some(v);
                }
            }
            "foreshorten" => {
                if let Some(v) = t.opt_float("foreShorten", key_line) {
                    weap.fore_shorten = Some(v);
                }
            }
            "pickupmodel" => {
                if let Some(s) = t.opt_string("pickupModel", key_line) {
                    weap.pickup_model = opt_model(s);
                }
            }
            "weaponconfig" => {
                if let Some(s) = t.opt_string("weaponConfig", key_line) {
                    weap.weapon_config = opt_model(s);
                }
            }
            "handsmodel" => {
                if let Some(s) = t.opt_string("handsModel", key_line) {
                    weap.hands_model = opt_model(s);
                }
            }
            "missilemodel" => {
                if let Some(s) = t.opt_string("missileModel", key_line) {
                    weap.missile_model = opt_model(s);
                }
            }
            "missilealliedskin" => {
                if let Some(s) = t.opt_string("missileAlliedSkin", key_line) {
                    weap.missile_allied_skin = opt_model(s);
                }
            }
            "missileaxisskin" => {
                if let Some(s) = t.opt_string("missileAxisSkin", key_line) {
                    weap.missile_axis_skin = opt_model(s);
                }
            }
            "missiletrailfunc" => {
                if let Some(s) = t.opt_string("missileTrailFunc", key_line) {
                    weap.missile_trail_func = opt_model(s);
                }
            }
            "missiledlight" => {
                if let Some(v) = t.opt_float("missileDlight", key_line) {
                    weap.missile_dlight = Some(v);
                }
            }
            "missiledlightcolor" => {
                if let Some(rgb) = t.opt_vec3("missileDlightColor", key_line) {
                    weap.missile_dlight_color = Some(rgb);
                }
            }
            "droppedangleshack" => weap.dropped_angles_hack = true,
            "flashdlightcolor" => {
                if let Some(rgb) = t.opt_vec3("flashDlightColor", key_line) {
                    weap.flash_dlight_color = Some(rgb);
                }
            }
            "pickupsound" => {
                if let Some(s) = t.opt_string("pickupSound", key_line).and_then(opt_model) {
                    weap.sounds.pickup = Some(s);
                }
            }
            "flashsound" => {
                let sounds = t.parse_weapon_sounds("flashSound", key_line);
                extend_sounds_capped(&mut weap.sounds.flash, sounds);
            }
            "flashechosound" => {
                let sounds = t.parse_weapon_sounds("flashEchoSound", key_line);
                extend_sounds_capped(&mut weap.sounds.flash_echo, sounds);
            }
            "lastshotsound" => {
                let sounds = t.parse_weapon_sounds("lastShotSound", key_line);
                extend_sounds_capped(&mut weap.sounds.last_shot, sounds);
            }
            "readysound" => {
                if let Some(s) = t.opt_string("readySound", key_line).and_then(opt_model) {
                    weap.sounds.ready = Some(s);
                }
            }
            "firingsound" => {
                if let Some(s) = t.opt_string("firingSound", key_line).and_then(opt_model) {
                    weap.sounds.firing = Some(s);
                }
            }
            "overheatsound" => {
                if let Some(s) = t.opt_string("overheatSound", key_line).and_then(opt_model) {
                    weap.sounds.overheat = Some(s);
                }
            }
            "reloadsound" => {
                if let Some(s) = t.opt_string("reloadSound", key_line).and_then(opt_model) {
                    weap.sounds.reload = Some(s);
                }
            }
            "reloadfastsound" => {
                if let Some(s) = t
                    .opt_string("reloadFastSound", key_line)
                    .and_then(opt_model)
                {
                    weap.sounds.reload_fast = Some(s);
                }
            }
            "spinupsound" => {
                if let Some(s) = t.opt_string("spinupSound", key_line).and_then(opt_model) {
                    weap.sounds.spinup = Some(s);
                }
            }
            "spindownsound" => {
                if let Some(s) = t.opt_string("spindownSound", key_line).and_then(opt_model) {
                    weap.sounds.spindown = Some(s);
                }
            }
            "switchsound" => {
                if let Some(s) = t.opt_string("switchSound", key_line).and_then(opt_model) {
                    weap.sounds.switch = Some(s);
                }
            }
            "noammosound" => {
                if let Some(s) = t.opt_string("noAmmoSound", key_line).and_then(opt_model) {
                    weap.sounds.no_ammo = Some(s);
                }
            }
            "missilesound" => {
                if let Some(s) = t.opt_string("missileSound", key_line).and_then(opt_model) {
                    weap.sounds.missile = Some(s);
                }
            }
            "missilefallsound" => {
                let sounds = t.parse_weapon_sounds("missileFallSound", key_line);
                extend_sounds_capped(&mut weap.sounds.missile_fall, sounds);
            }
            "missilebouncingsound" => {
                parse_sound_surface(
                    t,
                    "missileBouncingSound",
                    key_line,
                    &mut weap.sounds.missile_bouncing,
                )?;
            }
            "impactsound" => {
                parse_sound_surface(t, "impactSound", key_line, &mut weap.sounds.impact)?;
            }
            "impactsoundrange" => {
                if let Some(v) = t.opt_i32("impactSoundRange", key_line) {
                    weap.sounds.impact_range = Some(v);
                }
            }
            "impactsoundvolume" => {
                if let Some(v) = t.opt_i32("impactSoundVolume", key_line) {
                    weap.sounds.impact_volume = Some(v);
                }
            }
            "weaponicon" => {
                if let Some(s) = t.opt_string("weaponIcon", key_line).and_then(opt_model) {
                    weap.icons.icon = Some(s);
                }
            }
            "weaponiconscale" => {
                if let Some(v) = t.opt_float("weaponIconScale", key_line) {
                    weap.icons.icon_scale = Some(v);
                }
            }
            "weaponselectedicon" => {
                if let Some(s) = t
                    .opt_string("weaponSelectedIcon", key_line)
                    .and_then(opt_model)
                {
                    weap.icons.selected_icon = Some(s);
                }
            }
            "weaponsimpleicon" => {
                if let Some(s) = t
                    .opt_string("weaponSimpleIcon", key_line)
                    .and_then(opt_model)
                {
                    weap.icons.simple_icon = Some(s);
                }
            }
            "weaponsimpleiconscale" => {
                if let Some(v) = t.opt_vec2("weaponSimpleIconScale", key_line) {
                    weap.icons.simple_icon_scale = Some(v);
                }
            }
            "weaponcardicon" => {
                if let Some(s) = t.opt_string("weaponCardIcon", key_line).and_then(opt_model) {
                    weap.icons.card_icon = Some(s);
                }
            }
            "weaponcardscale" => {
                if let Some(v) = t.opt_vec2("weaponCardScale", key_line) {
                    weap.icons.card_scale = Some(v);
                }
            }
            "weaponcardpoints" => {
                if let Some(v) = t.opt_vec2("weaponCardPointS", key_line) {
                    weap.icons.card_point_s = Some(v);
                }
            }
            "weaponcardpointt" => {
                if let Some(v) = t.opt_vec2("weaponCardPointT", key_line) {
                    weap.icons.card_point_t = Some(v);
                }
            }
            "modmodel" => {
                // `CG_RW_ParseModModel`: `modModel <n> "<path>"`.
                if let Some(index_str) = t.opt_string("modModel", key_line) {
                    let path = t.opt_string("modModel", key_line);
                    match index_str.parse::<usize>() {
                        Ok(index) if index < MAX_MOD_MODELS => {
                            if let Some(path) = path {
                                weap.mod_models[index] = opt_model(path);
                            }
                        }
                        Ok(index) => {
                            t.warn(key_line, format!("modModel index {index} out of range"));
                        }
                        Err(_) => {
                            t.warn(
                                key_line,
                                format!("expected modModel index, found '{index_str}'"),
                            );
                        }
                    }
                }
            }
            "ejectbrassfunc" => {
                if let Some(s) = t.opt_string("ejectBrassFunc", key_line) {
                    weap.eject_brass_func = opt_model(s);
                }
            }
            "firstperson" => parse_view(t, "firstPerson", key_line, &mut weap.first_person)?,
            "thirdperson" => parse_view(t, "thirdPerson", key_line, &mut weap.third_person)?,
            _ => t.skip_value(key_line)?,
        }
    }
}

impl WeaponFile {
    /// Parse `.weap` text (`weaponDef { client { ... } }`), returning both the extracted metadata
    /// and any non-fatal diagnostics for skipped optional fields.
    pub fn parse_with_diagnostics(text: &str) -> Result<ParsedWeaponFile, ModelError> {
        let mut t = Tokens {
            toks: tokenize(text),
            pos: 0,
            diagnostics: Vec::new(),
        };
        if !t
            .next()
            .is_some_and(|tok| !tok.quoted && tok.text.eq_ignore_ascii_case("weaponDef"))
        {
            return Err(t.err("expected 'weaponDef'"));
        }
        t.expect_open()?;
        let mut weap = Self::default();
        loop {
            let Some(tok) = t.next() else {
                return Err(t.err("unexpected end of weaponDef"));
            };
            if tok.is_close() {
                return Ok(ParsedWeaponFile {
                    file: weap,
                    diagnostics: t.diagnostics,
                });
            }
            let key_line = tok.line;
            let key = tok.text.to_ascii_lowercase();
            match key.as_str() {
                "client" => parse_client(&mut t, &mut weap)?,
                _ => t.skip_value(key_line)?,
            }
        }
    }

    /// Parse `.weap` text (`weaponDef { client { ... } }`).
    pub fn parse(text: &str) -> Result<Self, ModelError> {
        Self::parse_with_diagnostics(text).map(|parsed| parsed.file)
    }

    /// Read and parse a `.weap` file from the VFS, preserving non-fatal parser diagnostics.
    pub fn load_from_vfs_with_diagnostics(
        vfs: &Vfs,
        path: &str,
    ) -> Result<ParsedWeaponFile, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        Self::parse_with_diagnostics(&String::from_utf8_lossy(&bytes))
    }

    /// Read and parse a `.weap` file from the VFS.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        Self::load_from_vfs_with_diagnostics(vfs, path).map(|parsed| parsed.file)
    }
}

#[cfg(test)]
mod tests;
