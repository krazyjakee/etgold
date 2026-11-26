//! `weapons/<name>.weap` weapon definitions (`CG_RegisterWeaponFromWeaponFile`) and
//! `weapon.cfg` first-person animation tables (`CG_ParseWeaponConfig`).
//!
//! Parses the `client { ... }` keys including models, skins, flash colour, `weaponLink` parts,
//! weapon sounds (`flashSound`, `reloadSound`, `overheatSound`, ...), and HUD/limbo icons
//! (`weaponIcon`, `weaponSelectedIcon`, `weaponSimpleIcon`, `weaponCardIcon`, ...).

use etgold_vfs::Vfs;

use crate::error::ModelError;

/// `W_MAX_PARTS`: number of `weaponLink` part slots.
pub const W_MAX_PARTS: usize = 7;
/// `weaponInfo_t::modModels` slots (`modModel <n> "<path>"`).
pub const MAX_MOD_MODELS: usize = 6;
/// `MAX_WP_ANIMATIONS` (`weapAnimNumber_t`).
pub const MAX_WP_ANIMATIONS: usize = 13;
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

/// `weapAnimNumber_t`.
pub mod weap_anim {
    /// `WEAP_IDLE1`.
    pub const IDLE1: usize = 0;
    /// `WEAP_IDLE2`.
    pub const IDLE2: usize = 1;
    /// `WEAP_ATTACK1`.
    pub const ATTACK1: usize = 2;
    /// `WEAP_ATTACK2`.
    pub const ATTACK2: usize = 3;
    /// `WEAP_ATTACK_LASTSHOT`.
    pub const ATTACK_LASTSHOT: usize = 4;
    /// `WEAP_DROP`.
    pub const DROP: usize = 5;
    /// `WEAP_RAISE`.
    pub const RAISE: usize = 6;
    /// `WEAP_RELOAD1`.
    pub const RELOAD1: usize = 7;
    /// `WEAP_RELOAD2`.
    pub const RELOAD2: usize = 8;
    /// `WEAP_RELOAD3`.
    pub const RELOAD3: usize = 9;
    /// `WEAP_ALTSWITCHFROM`.
    pub const ALTSWITCHFROM: usize = 10;
    /// `WEAP_ALTSWITCHTO`.
    pub const ALTSWITCHTO: usize = 11;
    /// `WEAP_DROP2`.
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
    /// `flashScale`.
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
    /// `pickupSound`.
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
    /// `overheatSound`.
    pub overheat: Option<String>,
    /// `reloadSound`.
    pub reload: Option<String>,
    /// `reloadFastSound` (skill-accelerated reload).
    pub reload_fast: Option<String>,
    /// `spinupSound`.
    pub spinup: Option<String>,
    /// `spindownSound`.
    pub spindown: Option<String>,
    /// `switchSound`.
    pub switch: Option<String>,
    /// `noAmmoSound` (dry-fire click).
    pub no_ammo: Option<String>,
    /// `missileSound` (projectile flight loop).
    pub missile: Option<String>,
    /// `missileFallSound` (falling shell whistle).
    pub missile_fall: Option<String>,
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
    /// Surface-indexed `missileBouncingSound` variants for `surface`.
    #[must_use]
    pub fn bouncing_sounds(&self, surface: SoundSurface) -> &[String] {
        &self.missile_bouncing[surface.as_index()]
    }

    /// Surface-indexed `impactSound` variants for `surface`.
    #[must_use]
    pub fn impact_sounds(&self, surface: SoundSurface) -> &[String] {
        &self.impact[surface.as_index()]
    }
}

/// HUD and limbo icon shaders / scales declared in a `.weap` `client { ... }` block.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeaponIcons {
    /// `weaponIcon`.
    pub icon: Option<String>,
    /// `weaponIconScale` (`1` or `2` in stock data).
    pub icon_scale: Option<f32>,
    /// `weaponSelectedIcon`.
    pub selected_icon: Option<String>,
    /// `weaponSimpleIcon`.
    pub simple_icon: Option<String>,
    /// `weaponSimpleIconScale` (`[w, h]`).
    pub simple_icon_scale: Option<[f32; 2]>,
    /// `weaponCardIcon`.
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
    /// `flashDlightColor`.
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

/// One `weapon.cfg` animation (`animation_t` with the `newfmt` bits).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WeaponAnimation {
    /// First hands-model frame.
    pub first_frame: usize,
    /// Number of frames.
    pub num_frames: usize,
    /// Milliseconds per frame (`1000 / fps`).
    pub frame_lerp_ms: i32,
    /// Looping frames at the end of the sequence (`0` = hold the last frame).
    pub loop_frames: usize,
    /// Parts animated during this sequence (bit `i` = part `i`).
    pub part_anim_bits: u32,
    /// Whether the gun model itself animates.
    pub animated_weapon: bool,
    /// Parts hidden during this sequence (bit `i` = part `i`).
    pub hide_bits: u32,
}

impl WeaponAnimation {
    /// Whether part `index` is hidden for this sequence (`CG_GetPartFramesFromWeap` draw bits).
    #[must_use]
    pub const fn hides_part(&self, index: usize) -> bool {
        index < 32 && self.hide_bits & (1 << index) != 0
    }

    /// Whether part `index` follows the hands animation for this sequence.
    #[must_use]
    pub const fn animates_part(&self, index: usize) -> bool {
        index < 32 && self.part_anim_bits & (1 << index) != 0
    }
}

/// Part frame for a hands frame (`CG_GetPartFramesFromWeap`): animated parts store their
/// sequences back to back, so the offset is the length of every earlier sequence animating
/// this part. Returns `0` (rest pose) when the part is static in sequence `anim`.
#[must_use]
pub fn part_frame(
    anims: &[WeaponAnimation],
    anim: usize,
    part: usize,
    hands_frame: usize,
) -> usize {
    let Some(current) = anims.get(anim) else {
        return 0;
    };
    if !current.animates_part(part) {
        return 0;
    }
    let offset: usize = anims
        .iter()
        .take(anim)
        .filter(|a| a.animates_part(part))
        .map(|a| a.num_frames)
        .sum();
    offset + hands_frame.saturating_sub(current.first_frame)
}

struct Token {
    text: String,
    line: usize,
    quoted: bool,
}

impl Token {
    fn is_open(&self) -> bool {
        !self.quoted && self.text == "{"
    }

    fn is_close(&self) -> bool {
        !self.quoted && self.text == "}"
    }

    fn is_brace(&self) -> bool {
        !self.quoted && (self.text == "{" || self.text == "}")
    }
}

/// `COM_Parse`-style tokens (whitespace separated, standalone `{`/`}`, `//` and `/* */` comments,
/// quoted strings).
fn tokenize(text: &str) -> Vec<Token> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
        } else if c <= b' ' {
            i += 1;
        } else if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < b.len() && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                if b[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(b.len());
        } else if c == b'{' || c == b'}' {
            out.push(Token {
                text: String::from(c as char),
                line,
                quoted: false,
            });
            i += 1;
        } else if c == b'"' {
            let start = i + 1;
            i += 1;
            while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                i += 1;
            }
            out.push(Token {
                text: String::from_utf8_lossy(&b[start..i]).into_owned(),
                line,
                quoted: true,
            });
            if i < b.len() && b[i] == b'"' {
                i += 1;
            }
        } else {
            let start = i;
            while i < b.len()
                && b[i] > b' '
                && b[i] != b'{'
                && b[i] != b'}'
                && b[i] != b'"'
                && !(b[i] == b'/' && matches!(b.get(i + 1), Some(b'/' | b'*')))
            {
                i += 1;
            }
            out.push(Token {
                text: String::from_utf8_lossy(&b[start..i]).into_owned(),
                line,
                quoted: false,
            });
        }
    }
    out
}

struct Tokens {
    toks: Vec<Token>,
    pos: usize,
    diagnostics: Vec<WeaponParseDiagnostic>,
}

impl Tokens {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn next(&mut self) -> Option<&Token> {
        let tok = self.toks.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn line(&self) -> usize {
        self.toks
            .get(self.pos.saturating_sub(1))
            .map_or(0, |t| t.line)
    }

    fn warn(&mut self, line: usize, message: impl Into<String>) {
        self.diagnostics.push(WeaponParseDiagnostic {
            line,
            message: message.into(),
        });
    }

    fn err(&self, message: impl Into<String>) -> ModelError {
        ModelError::ParseText {
            format: "weap",
            line: self.line(),
            message: message.into(),
        }
    }

    fn expect_open(&mut self) -> Result<(), ModelError> {
        if self.next().is_some_and(Token::is_open) {
            Ok(())
        } else {
            Err(self.err("expected '{'"))
        }
    }

    fn opt_open(&mut self, key: &str, key_line: usize) -> Result<bool, ModelError> {
        if self.peek().is_some_and(Token::is_open) {
            self.pos += 1;
            Ok(true)
        } else {
            self.warn(key_line, format!("expected '{{' after '{key}'"));
            self.skip_value(key_line)?;
            Ok(false)
        }
    }

    fn opt_string(&mut self, key: &str, key_line: usize) -> Option<String> {
        let tok = self.peek()?;
        if tok.is_brace() || (tok.line != key_line && !tok.quoted) {
            self.warn(key_line, format!("expected value after '{key}'"));
            return None;
        }
        let s = tok.text.clone();
        self.pos += 1;
        Some(s)
    }

    fn opt_float_component(
        &mut self,
        key: &str,
        key_line: usize,
        first_component: bool,
    ) -> Option<f32> {
        let Some(tok) = self.peek() else {
            self.warn(key_line, format!("expected number after '{key}'"));
            return None;
        };
        if tok.is_brace()
            || (tok.line != key_line && !tok.quoted)
            || self.toks.get(self.pos + 1).is_some_and(Token::is_open)
        {
            self.warn(key_line, format!("expected number after '{key}'"));
            return None;
        }
        if let Ok(v) = tok.text.parse::<f32>()
            && v.is_finite()
        {
            self.pos += 1;
            return Some(v);
        }
        let tok_line = tok.line;
        let tok_text = tok.text.clone();
        let next_numeric_on_line = self
            .toks
            .get(self.pos + 1)
            .is_some_and(|n| n.line == key_line && !n.quoted && n.text.parse::<f32>().is_ok());
        if first_component || next_numeric_on_line {
            self.pos += 1;
        }
        self.warn(
            tok_line,
            format!("expected number after '{key}', found '{tok_text}'"),
        );
        None
    }

    fn skip_rest_of_numeric_line(&mut self, key_line: usize) {
        while self
            .peek()
            .is_some_and(|t| t.line == key_line && !t.quoted && t.text.parse::<f32>().is_ok())
        {
            self.pos += 1;
        }
    }

    fn opt_float(&mut self, key: &str, key_line: usize) -> Option<f32> {
        self.opt_float_component(key, key_line, true)
    }

    fn opt_i32(&mut self, key: &str, key_line: usize) -> Option<i32> {
        let Some(tok) = self.peek() else {
            self.warn(key_line, format!("expected integer after '{key}'"));
            return None;
        };
        if tok.is_brace()
            || (tok.line != key_line && !tok.quoted)
            || self.toks.get(self.pos + 1).is_some_and(Token::is_open)
        {
            self.warn(key_line, format!("expected integer after '{key}'"));
            return None;
        }
        if let Ok(v) = tok.text.parse::<i32>() {
            self.pos += 1;
            return Some(v);
        }
        let tok_line = tok.line;
        let tok_text = tok.text.clone();
        self.pos += 1;
        self.warn(
            tok_line,
            format!("expected integer after '{key}', found '{tok_text}'"),
        );
        None
    }

    fn opt_vec2(&mut self, key: &str, key_line: usize) -> Option<[f32; 2]> {
        let Some(a) = self.opt_float_component(key, key_line, true) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        let Some(b) = self.opt_float_component(key, key_line, false) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        Some([a, b])
    }

    fn opt_vec3(&mut self, key: &str, key_line: usize) -> Option<[f32; 3]> {
        let Some(a) = self.opt_float_component(key, key_line, true) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        let Some(b) = self.opt_float_component(key, key_line, false) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        let Some(c) = self.opt_float_component(key, key_line, false) else {
            self.skip_rest_of_numeric_line(key_line);
            return None;
        };
        Some([a, b, c])
    }

    /// `CG_RW_ParseWeaponSound`: either one sound path, or ET:Legacy's counted form
    /// `<n> "<prefix>"` expanding to `<prefix>1.wav` .. `<prefix><n>.wav` (capped at
    /// [`MAX_WEAPON_SOUNDS`]).
    fn parse_weapon_sounds(&mut self, key: &str, key_line: usize) -> Vec<String> {
        let Some(first) = self.peek() else {
            self.warn(key_line, format!("expected value after '{key}'"));
            return Vec::new();
        };
        if first.is_brace() || (first.line != key_line && !first.quoted) {
            self.warn(key_line, format!("expected value after '{key}'"));
            return Vec::new();
        }
        let first_text = first.text.clone();
        let first_line = first.line;
        let first_quoted = first.quoted;
        self.pos += 1;

        if !first_quoted && let Ok(count) = first_text.parse::<i32>() {
            let Some(prefix) = self.opt_string(key, key_line) else {
                return Vec::new();
            };
            if count <= 0 {
                self.warn(
                    first_line,
                    format!("non-positive sound count {count} after '{key}'"),
                );
                return Vec::new();
            }
            let count = count as usize;
            if count > MAX_WEAPON_SOUNDS {
                self.warn(
                    first_line,
                    format!(
                        "sound count {count} after '{key}' exceeds maximum {MAX_WEAPON_SOUNDS}; \
                         clamping"
                    ),
                );
            }
            let Some(prefix) = opt_model(prefix) else {
                return Vec::new();
            };
            return (1..=count.min(MAX_WEAPON_SOUNDS))
                .map(|i| format!("{prefix}{i}.wav"))
                .collect();
        }
        opt_model(first_text).into_iter().collect()
    }

    fn skip_braced_block(&mut self) -> Result<(), ModelError> {
        let mut depth = 0_usize;
        while let Some(tok) = self.next() {
            if tok.is_open() {
                depth += 1;
            } else if tok.is_close() {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
        Err(self.err("unexpected end of block"))
    }

    /// Skip the value(s) of an unknown key: a balanced `{ ... }` block, a bare flag with no value
    /// on the same line, or one token followed by trailing numeric tokens (plus an optional quoted
    /// path after a numeric count, or an attached `{ ... }` block).
    fn skip_value(&mut self, key_line: usize) -> Result<(), ModelError> {
        let Some(first) = self.peek() else {
            return Ok(());
        };
        if first.is_close() {
            return Ok(());
        }
        if first.is_open() {
            return self.skip_braced_block();
        }
        if first.line != key_line && !first.quoted {
            return Ok(());
        }
        let first_numeric = !first.quoted && first.text.parse::<f32>().is_ok();
        self.pos += 1;
        if first_numeric {
            self.skip_rest_of_numeric_line(key_line);
            if self.peek().is_some_and(|t| t.line == key_line && t.quoted) {
                self.pos += 1;
            }
        }
        if self.peek().is_some_and(Token::is_open) {
            return self.skip_braced_block();
        }
        Ok(())
    }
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
    t: &mut Tokens,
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
        let key = tok.text.clone();
        if let Some(surface) = SoundSurface::from_name(&key) {
            let sounds = t.parse_weapon_sounds(&key, key_line);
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

fn parse_part(t: &mut Tokens, part_line: usize) -> Result<Option<WeaponPart>, ModelError> {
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
    t: &mut Tokens,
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

fn parse_client(t: &mut Tokens, weap: &mut WeaponFile) -> Result<(), ModelError> {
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
                if let Some(s) = t
                    .parse_weapon_sounds("missileFallSound", key_line)
                    .into_iter()
                    .next()
                {
                    weap.sounds.missile_fall = Some(s);
                }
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

/// Parse `weapon.cfg` (`CG_ParseWeaponConfig`). Lenient: returns every animation line found
/// (stock files often stop before `WEAP_DROP2`).
pub fn parse_weapon_config(text: &str) -> Result<Vec<WeaponAnimation>, ModelError> {
    let toks = tokenize(text);
    let mut idx = 0;
    let mut newfmt = false;
    while let Some(tok) = toks.get(idx) {
        if tok.text.eq_ignore_ascii_case("newfmt") {
            newfmt = true;
            idx += 1;
        } else if tok.text.as_bytes().first().is_some_and(u8::is_ascii_digit) {
            break;
        } else {
            return Err(ModelError::ParseText {
                format: "weapon.cfg",
                line: tok.line,
                message: format!("unknown token '{}'", tok.text),
            });
        }
    }
    let fields = if newfmt { 7 } else { 4 };
    let num = |s: &str, line: usize| -> Result<f32, ModelError> {
        s.parse::<f32>().map_err(|_| ModelError::ParseText {
            format: "weapon.cfg",
            line,
            message: format!("expected number, found '{s}'"),
        })
    };
    let mut anims = Vec::new();
    while anims.len() < MAX_WP_ANIMATIONS && idx + fields <= toks.len() {
        let mut v = [0.0_f32; 7];
        for (slot, tok) in v.iter_mut().zip(&toks[idx..idx + fields]) {
            *slot = num(&tok.text, tok.line)?;
        }
        idx += fields;
        let num_frames = v[1].max(0.0) as usize;
        let fps = if v[2] == 0.0 { 1.0 } else { v[2] };
        let loop_frames = (v[3].max(0.0) as usize).min(num_frames);
        anims.push(WeaponAnimation {
            first_frame: v[0].max(0.0) as usize,
            num_frames,
            frame_lerp_ms: (1000.0 / fps) as i32,
            loop_frames,
            part_anim_bits: if newfmt { v[4] as u32 } else { 0 },
            animated_weapon: newfmt && v[5] != 0.0,
            hide_bits: if newfmt { v[6] as u32 } else { 0 },
        });
    }
    Ok(anims)
}

/// Load a `weapon.cfg` animation table from the VFS.
pub fn load_weapon_config(vfs: &Vfs, path: &str) -> Result<Vec<WeaponAnimation>, ModelError> {
    let bytes = vfs.read_bytes(path)?;
    parse_weapon_config(&String::from_utf8_lossy(&bytes))
}

/// First-person weapon animation lerp state (`lerpFrame_t` driven by `CG_RunWeapLerpFrame`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WeapLerpFrame {
    /// Active animation index (without the toggle bit).
    pub animation: Option<usize>,
    /// `animationNumber` including `ANIM_TOGGLEBIT`.
    pub animation_number: i32,
    /// Previous frame.
    pub old_frame: usize,
    /// Current frame.
    pub frame: usize,
    /// `oldFrameTime` (ms).
    pub old_frame_time: i32,
    /// `frameTime` (ms).
    pub frame_time: i32,
    /// `animationTime` (ms).
    pub animation_time: i32,
    /// `backlerp` (`1.0` = fully `old_frame`).
    pub backlerp: f32,
}

/// `ANIM_TOGGLEBIT` for weapon animations.
const WEAP_TOGGLEBIT: i32 = crate::animscript::ANIM_TOGGLEBIT;

impl WeapLerpFrame {
    fn set_animation(&mut self, anims: &[WeaponAnimation], number: i32) {
        self.animation_number = number;
        let idx = (number & !WEAP_TOGGLEBIT).max(0) as usize;
        let idx = if idx < anims.len() { idx } else { 0 };
        self.animation = Some(idx);
        self.animation_time = self.frame_time + anims.get(idx).map_or(0, |a| a.frame_lerp_ms);
    }

    fn clear(&mut self, anims: &[WeaponAnimation], number: i32, now_ms: i32) {
        self.frame_time = now_ms;
        self.old_frame_time = now_ms;
        self.set_animation(anims, number);
        let first = self
            .animation
            .and_then(|a| anims.get(a))
            .map_or(0, |a| a.first_frame);
        self.old_frame = first;
        self.frame = first;
    }

    /// Advance to `now_ms` playing `new_animation` (`ps->weapAnim`).
    pub fn run(&mut self, anims: &[WeaponAnimation], new_animation: i32, now_ms: i32) {
        if anims.is_empty() {
            *self = Self::default();
            return;
        }
        if self.animation.is_none() {
            self.clear(anims, new_animation, now_ms);
        } else if new_animation != self.animation_number {
            if (new_animation & !WEAP_TOGGLEBIT) as usize == weap_anim::RAISE {
                self.clear(anims, new_animation, now_ms);
            } else {
                self.set_animation(anims, new_animation);
            }
        }
        let Some(anim) = self.animation.and_then(|a| anims.get(a)).copied() else {
            return;
        };
        if now_ms >= self.frame_time {
            self.old_frame = self.frame;
            self.old_frame_time = self.frame_time;
            if anim.frame_lerp_ms <= 0 {
                return;
            }
            if now_ms < self.animation_time {
                self.frame_time = self.animation_time;
            } else {
                self.frame_time = self.old_frame_time + anim.frame_lerp_ms;
            }
            let mut f =
                ((self.frame_time - self.animation_time) / anim.frame_lerp_ms).max(0) as usize;
            if f >= anim.num_frames {
                f -= anim.num_frames;
                if anim.loop_frames > 0 {
                    f %= anim.loop_frames;
                    f += anim.num_frames - anim.loop_frames;
                } else {
                    f = anim.num_frames.saturating_sub(1);
                    self.frame_time = now_ms;
                }
            }
            self.frame = anim.first_frame + f;
            if now_ms > self.frame_time {
                self.frame_time = now_ms;
            }
        }
        if self.frame_time > now_ms + 200 {
            self.frame_time = now_ms;
        }
        if self.old_frame_time > now_ms {
            self.old_frame_time = now_ms;
        }
        self.backlerp = if self.frame_time == self.old_frame_time {
            0.0
        } else {
            1.0 - (now_ms - self.old_frame_time) as f32
                / (self.frame_time - self.old_frame_time) as f32
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MP40: &str = r#"weaponDef
{
	// This basically fills out weaponInfo_t
	client {
		standModel			"models/weapons2/mp40/mp40_stand.mdc"	// stand
		pickupModel			"models/weapons2/mp40/mp40.md3"
		weaponConfig		"models/weapons2/mp40/weapon.cfg"
		handsModel			"models/weapons2/mp40/v_mp40_hand.mdc"
		flashDlightColor	1.0 0.6 0.23
		flashSound			"sound/weapons/mp40/mp40_fire.wav"
		weaponSelectedIcon	"icons/iconw_mp40_1_select"
		//missileModel		""
		ejectBrassFunc		"MachineGunEjectBrass"
		firstPerson {
			model			"models/weapons2/mp40/v_mp40.md3"
			flashModel		"models/weapons2/mp40/v_mp40_flash.mdc"
			weaponLink
			{
				part 0
				{
					tag		"tag_barrel"
					model	"models/weapons2/mp40/v_mp40_barrel.mdc"
				}
				part 2
				{
					tag		"tag_barrel3"
					model	"models/weapons2/mp40/v_mp40_barrel3.mdc"
					axisskin	"models/weapons2/mp40/mp40_axis.skin"
					alliedskin	"models/weapons2/mp40/mp40_allied.skin"
				}
			}
		}
		thirdPerson {
			model			"models/weapons2/mp40/ss_mp40.md3"
			flashmodel		"models/weapons2/mp40/mp40_flash.mdc"
		}
	}
}"#;

    #[test]
    fn parses_stock_style_weap() {
        let w = WeaponFile::parse(MP40).unwrap();
        assert_eq!(
            w.hands_model.as_deref(),
            Some("models/weapons2/mp40/v_mp40_hand.mdc")
        );
        assert_eq!(
            w.pickup_model.as_deref(),
            Some("models/weapons2/mp40/mp40.md3")
        );
        assert_eq!(
            w.stand_model.as_deref(),
            Some("models/weapons2/mp40/mp40_stand.mdc")
        );
        assert_eq!(
            w.weapon_config.as_deref(),
            Some("models/weapons2/mp40/weapon.cfg")
        );
        assert_eq!(w.missile_model, None);
        assert_eq!(w.flash_dlight_color, Some([1.0, 0.6, 0.23]));
        assert_eq!(
            w.sounds.flash,
            vec!["sound/weapons/mp40/mp40_fire.wav".to_owned()]
        );
        assert_eq!(
            w.icons.selected_icon.as_deref(),
            Some("icons/iconw_mp40_1_select")
        );
        assert_eq!(
            w.first_person.model.as_deref(),
            Some("models/weapons2/mp40/v_mp40.md3")
        );
        assert_eq!(
            w.first_person.flash_model.as_deref(),
            Some("models/weapons2/mp40/v_mp40_flash.mdc")
        );
        assert_eq!(w.first_person.parts.len(), 2);
        assert_eq!(w.first_person.parts[1].index, 2);
        assert_eq!(w.first_person.parts[1].tag, "tag_barrel3");
        assert_eq!(
            w.first_person.parts[1].axis_skin.as_deref(),
            Some("models/weapons2/mp40/mp40_axis.skin")
        );
        assert_eq!(
            w.third_person.model.as_deref(),
            Some("models/weapons2/mp40/ss_mp40.md3")
        );
        assert_eq!(
            w.third_person.flash_model.as_deref(),
            Some("models/weapons2/mp40/mp40_flash.mdc")
        );
    }

    #[test]
    fn parses_missile_and_rejects_structural_garbage() {
        let w = WeaponFile::parse(
            "weaponDef { client { missileModel \"models/ammo/grenade1.md3\" droppedAnglesHack } }",
        )
        .unwrap();
        assert_eq!(w.missile_model.as_deref(), Some("models/ammo/grenade1.md3"));
        assert!(w.dropped_angles_hack);
        assert!(WeaponFile::parse("client { }").is_err());
        assert!(WeaponFile::parse("weaponDef { client { ").is_err());
        let bad_part = WeaponFile::parse_with_diagnostics(
            "weaponDef { client { firstPerson { weaponLink { part 9 { } } } } }",
        )
        .unwrap();
        assert!(bad_part.file.first_person.parts.is_empty());
        assert_eq!(bad_part.diagnostics.len(), 1);
    }

    #[test]
    fn keeps_mod_models_brass_and_dyn_fov_fields() {
        // Stock `landmine.weap` marker flags, plus the brass / ET:Legacy FOV view keys.
        let w = WeaponFile::parse(
            r#"weaponDef { client {
                ejectBrassFunc "MachineGunEjectBrass"
                modModel 0 "models/multiplayer/mine_marker/allied_marker.md3"
                modModel 1 "models/multiplayer/mine_marker/axis_marker.md3"
                firstPerson {
                    model "models/weapons2/thompson/v_thompson.md3"
                    flashScale 0.8
                    ejectBrassOffset 16 -4 24
                    dynFov90 -1 2 0.5
                    dynFov120 -2 4 1
                }
            } }"#,
        )
        .unwrap();
        assert_eq!(
            w.mod_models[0].as_deref(),
            Some("models/multiplayer/mine_marker/allied_marker.md3")
        );
        assert_eq!(
            w.mod_models[1].as_deref(),
            Some("models/multiplayer/mine_marker/axis_marker.md3")
        );
        assert!(w.mod_models[2..].iter().all(Option::is_none));
        assert_eq!(w.eject_brass_func.as_deref(), Some("MachineGunEjectBrass"));
        assert_eq!(w.first_person.flash_scale, Some(0.8));
        assert_eq!(w.first_person.eject_brass_offset, Some([16.0, -4.0, 24.0]));
        assert_eq!(w.first_person.dyn_fov_90, Some([-1.0, 2.0, 0.5]));
        assert_eq!(w.first_person.dyn_fov_120, Some([-2.0, 4.0, 1.0]));
        let oob = WeaponFile::parse_with_diagnostics(
            "weaponDef { client { modModel 6 \"x.md3\" flashSound \"sound/ok.wav\" } }",
        )
        .unwrap();
        assert!(
            oob.file.mod_models.iter().all(Option::is_none),
            "modModel slots are 0..6"
        );
        assert_eq!(oob.file.sounds.flash, vec!["sound/ok.wav".to_owned()]);
        assert_eq!(oob.diagnostics.len(), 1);
    }

    #[test]
    fn parses_all_sound_and_icon_fields_and_ignores_empty_strings() {
        let script = r#"weaponDef
        {
            client {
                pickupSound         "sound/misc/w_pkup.wav"
                flashSound          "sound/mod/mp40_fire1.wav"
                flashSound          "sound/mod/mp40_fire2.wav"
                flashSound          ""
                flashEchoSound      "sound/mod/mp40_far1.wav"
                lastShotSound       "sound/mod/mp40_last.wav"
                readySound          "sound/mod/idle.wav"
                firingSound         "sound/mod/firing.wav"
                overheatSound       "sound/mod/heat.wav"
                reloadSound         "sound/mod/reload.wav"
                reloadFastSound     "sound/mod/reload_fast.wav"
                spinupSound         "sound/mod/spinup.wav"
                spindownSound       "sound/mod/spindown.wav"
                switchSound         "sound/mod/switch.wav"
                noAmmoSound         "sound/mod/dry.wav"
                missileSound        "sound/mod/fly.wav"
                missileFallSound    "sound/mod/fall.wav"
                weaponIcon          "icons/mod_mp40"
                weaponIconScale     2
                weaponSelectedIcon  "icons/mod_mp40_select"
                weaponSimpleIcon    "simpleicons/mod_mp40"
                weaponSimpleIconScale 2 1
                weaponCardIcon      "gfx/limbo/mod_card"
                weaponCardScale     1 1
                weaponCardPointS    0 1
                weaponCardPointT    0.625 0.75
                impactSound {
                    default 5 "sound/weapons/impact/stone"
                }
            }
        }"#;
        let w = WeaponFile::parse(script).unwrap();
        assert_eq!(w.sounds.pickup.as_deref(), Some("sound/misc/w_pkup.wav"));
        assert_eq!(
            w.sounds.flash,
            vec![
                "sound/mod/mp40_fire1.wav".to_owned(),
                "sound/mod/mp40_fire2.wav".to_owned(),
            ]
        );
        assert_eq!(
            w.sounds.flash_echo,
            vec!["sound/mod/mp40_far1.wav".to_owned()]
        );
        assert_eq!(
            w.sounds.last_shot,
            vec!["sound/mod/mp40_last.wav".to_owned()]
        );
        assert_eq!(w.sounds.ready.as_deref(), Some("sound/mod/idle.wav"));
        assert_eq!(w.sounds.firing.as_deref(), Some("sound/mod/firing.wav"));
        assert_eq!(w.sounds.overheat.as_deref(), Some("sound/mod/heat.wav"));
        assert_eq!(w.sounds.reload.as_deref(), Some("sound/mod/reload.wav"));
        assert_eq!(
            w.sounds.reload_fast.as_deref(),
            Some("sound/mod/reload_fast.wav")
        );
        assert_eq!(w.sounds.spinup.as_deref(), Some("sound/mod/spinup.wav"));
        assert_eq!(w.sounds.spindown.as_deref(), Some("sound/mod/spindown.wav"));
        assert_eq!(w.sounds.switch.as_deref(), Some("sound/mod/switch.wav"));
        assert_eq!(w.sounds.no_ammo.as_deref(), Some("sound/mod/dry.wav"));
        assert_eq!(w.sounds.missile.as_deref(), Some("sound/mod/fly.wav"));
        assert_eq!(w.sounds.missile_fall.as_deref(), Some("sound/mod/fall.wav"));
        assert_eq!(w.icons.icon.as_deref(), Some("icons/mod_mp40"));
        assert_eq!(w.icons.icon_scale, Some(2.0));
        assert_eq!(
            w.icons.selected_icon.as_deref(),
            Some("icons/mod_mp40_select")
        );
        assert_eq!(w.icons.simple_icon.as_deref(), Some("simpleicons/mod_mp40"));
        assert_eq!(w.icons.simple_icon_scale, Some([2.0, 1.0]));
        assert_eq!(w.icons.card_icon.as_deref(), Some("gfx/limbo/mod_card"));
        assert_eq!(w.icons.card_scale, Some([1.0, 1.0]));
        assert_eq!(w.icons.card_point_s, Some([0.0, 1.0]));
        assert_eq!(w.icons.card_point_t, Some([0.625, 0.75]));
    }

    #[test]
    fn parses_counted_sounds_quoted_paths_unknown_blocks_and_malformed_optional_fields() {
        let script = r#"weaponDef
        {
            server {
                customNested {
                    depth 2 "ignored"
                }
            }
            client{
                unknownFlag
                unknownVec 1 2 3
                unknownBlock header {
                    nested { a b c }
                }
                flashSound          2 "sound/mod/fire"
                flashSound          "sound/mod/extra fire.wav"
                flashEchoSound      2 "sound/mod/echo_"
                lastShotSound       9 "sound/mod/last_"
                missileFallSound    3 "sound/weapons/artillery/artillery_fly_"
                reloadSound         "sound/mod/custom reload.wav"
                flashDlightColor    1.0 bad 0.2
                weaponIconScale     not_a_number
                weaponIcon          "icons/mod_custom"
                weaponSelectedIcon  "icons/mod_custom_sel"
                modModel 6          "models/out_of_range.md3"
                modModel 0          "models/valid_mod.md3"
                firstPerson {
                    model           "models/weapons2/mod/v_mod.md3"
                    flashScale      bogus
                    ejectBrassOffset 1 2
                    weaponLink {
                        part 9 {
                            tag     "tag_bad"
                            model   "models/bad.md3"
                        }
                        unexpectedKey "ignored"
                        part 0 {
                            tag     "tag_barrel"
                            model   "models/weapons2/mod/v_barrel.md3"
                        }
                    }
                }
                thirdPerson "not_a_block"
            }
        }"#;
        let parsed = WeaponFile::parse_with_diagnostics(script).unwrap();
        let w = &parsed.file;
        assert_eq!(
            w.sounds.flash,
            vec![
                "sound/mod/fire1.wav".to_owned(),
                "sound/mod/fire2.wav".to_owned(),
                "sound/mod/extra fire.wav".to_owned(),
            ]
        );
        assert_eq!(
            w.sounds.flash_echo,
            vec![
                "sound/mod/echo_1.wav".to_owned(),
                "sound/mod/echo_2.wav".to_owned(),
            ]
        );
        assert_eq!(w.sounds.last_shot.len(), MAX_WEAPON_SOUNDS);
        assert_eq!(w.sounds.last_shot[0], "sound/mod/last_1.wav");
        assert_eq!(w.sounds.last_shot[4], "sound/mod/last_5.wav");
        assert_eq!(
            w.sounds.missile_fall.as_deref(),
            Some("sound/weapons/artillery/artillery_fly_1.wav")
        );
        assert_eq!(
            w.sounds.reload.as_deref(),
            Some("sound/mod/custom reload.wav")
        );
        assert_eq!(w.flash_dlight_color, None);
        assert_eq!(w.icons.icon_scale, None);
        assert_eq!(w.icons.icon.as_deref(), Some("icons/mod_custom"));
        assert_eq!(
            w.icons.selected_icon.as_deref(),
            Some("icons/mod_custom_sel")
        );
        assert_eq!(w.mod_models[0].as_deref(), Some("models/valid_mod.md3"));
        assert_eq!(
            w.first_person.model.as_deref(),
            Some("models/weapons2/mod/v_mod.md3")
        );
        assert_eq!(w.first_person.flash_scale, None);
        assert_eq!(w.first_person.eject_brass_offset, None);
        assert_eq!(w.first_person.parts.len(), 1);
        assert_eq!(w.first_person.parts[0].index, 0);
        assert_eq!(w.first_person.parts[0].tag, "tag_barrel");
        assert_eq!(
            w.first_person.parts[0].model,
            "models/weapons2/mod/v_barrel.md3"
        );
        assert_eq!(w.third_person.model, None);
        assert!(
            parsed.diagnostics.len() >= 7,
            "expected diagnostics for clamped count and malformed optional fields, got {:?}",
            parsed.diagnostics
        );
    }

    const CFG: &str = "newfmt\n// header\n0 1 20 1 0 0 0 // IDLE1\n0 1 20 1 0 0 0\n1 3 20 2 1 0 0\n1 3 20 2 0 0 0\n1 3 20 2 0 0 0\n7 5 20 0 0 0 0\n12 4 16 0 0 0 0\n17 48 20 1 3 0 4\n";

    #[test]
    fn parses_weapon_config_bits() {
        let anims = parse_weapon_config(CFG).unwrap();
        assert_eq!(anims.len(), 8);
        assert_eq!(anims[weap_anim::RAISE].first_frame, 12);
        assert_eq!(anims[weap_anim::RAISE].frame_lerp_ms, 62);
        assert_eq!(anims[weap_anim::ATTACK1].loop_frames, 2);
        assert!(anims[weap_anim::RELOAD1].animates_part(0));
        assert!(anims[weap_anim::RELOAD1].animates_part(1));
        assert!(anims[weap_anim::RELOAD1].hides_part(2));
        assert!(!anims[weap_anim::RELOAD1].hides_part(0));
        assert!(parse_weapon_config("bogus 1 2").is_err());
    }

    #[test]
    fn part_frames_offset_by_earlier_animated_sequences() {
        let anims = parse_weapon_config(CFG).unwrap();
        // Part 0 animates in ATTACK1 (3 frames) and RELOAD1.
        assert_eq!(part_frame(&anims, weap_anim::ATTACK1, 0, 2), 1);
        assert_eq!(part_frame(&anims, weap_anim::RELOAD1, 0, 20), 3 + 3);
        assert_eq!(part_frame(&anims, weap_anim::RELOAD1, 1, 20), 3);
        assert_eq!(part_frame(&anims, weap_anim::IDLE1, 0, 0), 0);
    }

    #[test]
    fn lerp_frame_plays_and_holds_last_frame() {
        let anims = parse_weapon_config(CFG).unwrap();
        let mut lf = WeapLerpFrame::default();
        lf.run(&anims, weap_anim::RAISE as i32, 1000);
        assert_eq!(lf.frame, 12);
        for t in (1000..2000).step_by(16) {
            lf.run(&anims, weap_anim::RAISE as i32, t);
            assert!((12..16).contains(&lf.frame));
            assert!((0.0..=1.0).contains(&lf.backlerp));
        }
        assert_eq!(lf.frame, 15);
        // Switching animation (toggle bit) starts the new sequence.
        let reload = weap_anim::RELOAD1 as i32 | WEAP_TOGGLEBIT;
        for t in (2000..2400).step_by(16) {
            lf.run(&anims, reload, t);
        }
        assert!((17..17 + 48).contains(&lf.frame));
        // No animations: rest pose.
        lf.run(&[], 0, 3000);
        assert_eq!(lf.frame, 0);
    }

    #[test]
    fn parses_missile_metadata_and_surface_sound_tables() {
        let script = r#"weaponDef {
            client {
                missileModel        "models/multiplayer/satchel/satchel_world.md3"
                missileAlliedSkin   "models/multiplayer/satchel/satchel_allied.skin"
                missileAxisSkin     "models/multiplayer/satchel/satchel_axis.skin"
                missileTrailFunc    "GrenadeTrail"
                missileDlight       200
                missileDlightColor  0.75 0.3 0.0
                impactSoundRange    800
                impactSoundVolume   64
                missileBouncingSound {
                    default 2 "sound/weapons/grenade/bounce_hard"
                    wood    "sound/custom/wood_bounce.wav"
                    gravel  2 "sound/custom/gravel_bounce_"
                    bogusSurface "sound/ignored.wav"
                }
                impactSound {
                    default 2 "sound/weapons/impact/stone"
                    far     "sound/weapons/rocket/rocket_expl_far.wav"
                    metal   "sound/custom/metal_hit.wav"
                    water   "sound/weapons/grenade/gren_expl_water.wav"
                    flesh   "sound/custom/flesh_hit.wav"
                }
            }
        }"#;
        let parsed = WeaponFile::parse_with_diagnostics(script).unwrap();
        let w = &parsed.file;
        assert_eq!(
            w.missile_allied_skin.as_deref(),
            Some("models/multiplayer/satchel/satchel_allied.skin")
        );
        assert_eq!(
            w.missile_axis_skin.as_deref(),
            Some("models/multiplayer/satchel/satchel_axis.skin")
        );
        assert_eq!(w.missile_trail_func.as_deref(), Some("GrenadeTrail"));
        assert_eq!(w.missile_dlight, Some(200.0));
        assert_eq!(w.missile_dlight_color, Some([0.75, 0.3, 0.0]));
        assert_eq!(w.sounds.impact_range, Some(800));
        assert_eq!(w.sounds.impact_volume, Some(64));
        assert_eq!(
            w.sounds.bouncing_sounds(SoundSurface::Default),
            &[
                "sound/weapons/grenade/bounce_hard1.wav".to_owned(),
                "sound/weapons/grenade/bounce_hard2.wav".to_owned(),
            ]
        );
        assert_eq!(
            w.sounds.bouncing_sounds(SoundSurface::Wood),
            &["sound/custom/wood_bounce.wav".to_owned()]
        );
        assert_eq!(
            w.sounds.bouncing_sounds(SoundSurface::Gravel),
            &[
                "sound/custom/gravel_bounce_1.wav".to_owned(),
                "sound/custom/gravel_bounce_2.wav".to_owned(),
            ]
        );
        assert_eq!(
            w.sounds.impact_sounds(SoundSurface::Default),
            &[
                "sound/weapons/impact/stone1.wav".to_owned(),
                "sound/weapons/impact/stone2.wav".to_owned(),
            ]
        );
        assert_eq!(
            w.sounds.impact_sounds(SoundSurface::Far),
            &["sound/weapons/rocket/rocket_expl_far.wav".to_owned()]
        );
        assert_eq!(
            w.sounds.impact_sounds(SoundSurface::Metal),
            &["sound/custom/metal_hit.wav".to_owned()]
        );
        assert_eq!(
            w.sounds.impact_sounds(SoundSurface::Water),
            &["sound/weapons/grenade/gren_expl_water.wav".to_owned()]
        );
        assert_eq!(
            w.sounds.impact_sounds(SoundSurface::Flesh),
            &["sound/custom/flesh_hit.wav".to_owned()]
        );
        assert_eq!(parsed.diagnostics.len(), 1);
        assert!(parsed.diagnostics[0].message.contains("bogusSurface"));
    }
}
