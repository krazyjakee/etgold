//! Player animation scripts (`animations/scripts/*.script`) and the run-time
//! state/event evaluator (ET:Legacy `bg_animation.c` / `bg_animgroup.c`).
//!
//! - [`CharacterAnimations`] flattens an `.anim` group in file order, so an index into it is
//!   exactly the networked `legsAnim` / `torsoAnim` value (minus [`ANIM_TOGGLEBIT`]).
//! - [`AnimScript::parse`] is a port of `BG_AnimParseAnimScript` (`defines`, `animations`,
//!   `canned_animations`, `statechanges`, `events`) including condition bitsets and defines.
//! - [`AnimScript::script_animation`] / [`AnimScript::script_event`] with [`PlayerAnimState`]
//!   port `BG_AnimScriptAnimation` / `BG_AnimScriptEvent` / `BG_PlayAnim` for local prediction.

use std::collections::HashMap;

use crate::anim::AnimGroup;
use crate::error::ModelError;

/// `ANIM_TOGGLEBIT` (`1 << (ANIM_BITS - 1)`, `ANIM_BITS = 10`).
pub const ANIM_TOGGLEBIT: i32 = 1 << 9;
/// Number of AI states (`MAX_AISTATES`).
pub const MAX_AISTATES: usize = 4;
/// Maximum commands per script item (`MAX_ANIMSCRIPT_ANIMCOMMANDS`).
pub const MAX_ANIMSCRIPT_ANIMCOMMANDS: usize = 8;

/// `animation_t::flags`: ladder animation.
pub const ANIMFL_LADDERANIM: u32 = 0x1;
/// `animation_t::flags`: firing animation.
pub const ANIMFL_FIRINGANIM: u32 = 0x2;
/// `animation_t::flags`: reversed playback.
pub const ANIMFL_REVERSED: u32 = 0x4;
/// `animation_t::flags`: reload animation.
pub const ANIMFL_RELOADINGANIM: u32 = 0x8;

/// AI state names (`animStateStr`).
pub const AI_STATE_NAMES: [&str; MAX_AISTATES] = ["RELAXED", "QUERY", "ALERT", "COMBAT"];

/// Movement type names (`animMoveTypesStr`), indexed by `scriptAnimMoveTypes_t`.
pub const MOVETYPE_NAMES: [&str; NUM_ANIM_MOVETYPES] = [
    "** UNUSED **",
    "IDLE",
    "IDLECR",
    "WALK",
    "WALKBK",
    "WALKCR",
    "WALKCRBK",
    "RUN",
    "RUNBK",
    "SWIM",
    "SWIMBK",
    "STRAFERIGHT",
    "STRAFELEFT",
    "TURNRIGHT",
    "TURNLEFT",
    "CLIMBUP",
    "CLIMBDOWN",
    "FALLEN",
    "PRONE",
    "PRONEBK",
    "IDLEPRONE",
    "FLAILING",
    "RADIO",
    "RADIOCR",
    "RADIOPRONE",
    "DEAD",
    "JUMP",
    "JUMPFORWARD",
    "MIDAIR",
];
/// `NUM_ANIM_MOVETYPES`.
pub const NUM_ANIM_MOVETYPES: usize = 29;

/// `scriptAnimMoveTypes_t` values.
pub mod movetype {
    #![allow(missing_docs)]
    pub const UNUSED: usize = 0;
    pub const IDLE: usize = 1;
    pub const IDLECR: usize = 2;
    pub const WALK: usize = 3;
    pub const WALKBK: usize = 4;
    pub const WALKCR: usize = 5;
    pub const WALKCRBK: usize = 6;
    pub const RUN: usize = 7;
    pub const RUNBK: usize = 8;
    pub const SWIM: usize = 9;
    pub const SWIMBK: usize = 10;
    pub const STRAFERIGHT: usize = 11;
    pub const STRAFELEFT: usize = 12;
    pub const TURNRIGHT: usize = 13;
    pub const TURNLEFT: usize = 14;
    pub const CLIMBUP: usize = 15;
    pub const CLIMBDOWN: usize = 16;
    pub const FALLEN: usize = 17;
    pub const PRONE: usize = 18;
    pub const PRONEBK: usize = 19;
    pub const IDLEPRONE: usize = 20;
    pub const FLAILING: usize = 21;
    pub const RADIO: usize = 22;
    pub const RADIOCR: usize = 23;
    pub const RADIOPRONE: usize = 24;
    pub const DEAD: usize = 25;
    pub const JUMP: usize = 26;
    pub const JUMPFORWARD: usize = 27;
    pub const MIDAIR: usize = 28;
}

/// Event names (`animEventTypesStr`), indexed by `scriptAnimEventTypes_t`.
pub const EVENT_NAMES: [&str; NUM_ANIM_EVENTTYPES] = [
    "PAIN",
    "DEATH",
    "FIREWEAPON",
    "FIREWEAPON2",
    "JUMP",
    "JUMPBK",
    "LAND",
    "DROPWEAPON",
    "RAISEWEAPON",
    "CLIMBMOUNT",
    "CLIMBDISMOUNT",
    "RELOAD",
    "REVIVE",
    "DO_ALT_WEAPON_MODE",
    "UNDO_ALT_WEAPON_MODE",
    "DO_ALT_WEAPON_MODE_PRONE",
    "UNDO_ALT_WEAPON_MODE_PRONE",
    "FIREWEAPONPRONE",
    "FIREWEAPON2PRONE",
    "RAISEWEAPONPRONE",
    "RELOADPRONE",
    "NOPOWER",
    "ACTIVATE",
];
/// `NUM_ANIM_EVENTTYPES`.
pub const NUM_ANIM_EVENTTYPES: usize = 23;

/// `scriptAnimEventTypes_t` values.
pub mod event {
    #![allow(missing_docs)]
    pub const PAIN: usize = 0;
    pub const DEATH: usize = 1;
    pub const FIREWEAPON: usize = 2;
    pub const FIREWEAPON2: usize = 3;
    pub const JUMP: usize = 4;
    pub const JUMPBK: usize = 5;
    pub const LAND: usize = 6;
    pub const DROPWEAPON: usize = 7;
    pub const RAISEWEAPON: usize = 8;
    pub const CLIMB_MOUNT: usize = 9;
    pub const CLIMB_DISMOUNT: usize = 10;
    pub const RELOAD: usize = 11;
    pub const REVIVE: usize = 12;
    pub const FIREWEAPONPRONE: usize = 17;
    pub const RELOADPRONE: usize = 20;
}

/// Body parts (`animBodyPartsStr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BodyPart {
    /// `ANIM_BP_LEGS`.
    Legs = 1,
    /// `ANIM_BP_TORSO`.
    Torso = 2,
    /// `ANIM_BP_BOTH`.
    Both = 3,
}

/// Condition indices (`scriptAnimConditions_t`).
pub mod cond {
    #![allow(missing_docs)]
    pub const WEAPON: usize = 0;
    pub const ENEMY_POSITION: usize = 1;
    pub const ENEMY_WEAPON: usize = 2;
    pub const UNDERWATER: usize = 3;
    pub const MOUNTED: usize = 4;
    pub const MOVETYPE: usize = 5;
    pub const UNDERHAND: usize = 6;
    pub const LEANING: usize = 7;
    pub const IMPACT_POINT: usize = 8;
    pub const CROUCHING: usize = 9;
    pub const STUNNED: usize = 10;
    pub const FIRING: usize = 11;
    pub const SHORT_REACTION: usize = 12;
    pub const ENEMY_TEAM: usize = 13;
    pub const PARACHUTE: usize = 14;
    pub const CHARGING: usize = 15;
    pub const SECONDLIFE: usize = 16;
    pub const HEALTH_LEVEL: usize = 17;
    pub const FLAILING_TYPE: usize = 18;
    pub const GEN_BITFLAG: usize = 19;
    pub const AISTATE: usize = 20;
    pub const SUICIDE: usize = 21;
    pub const FAST_RELOAD: usize = 22;
    pub const LADDER_PEEK: usize = 23;
}
/// `NUM_ANIM_CONDITIONS`.
pub const NUM_ANIM_CONDITIONS: usize = 24;

/// Condition names (`animConditionsStr`).
pub const CONDITION_NAMES: [&str; NUM_ANIM_CONDITIONS] = [
    "WEAPONS",
    "ENEMY_POSITION",
    "ENEMY_WEAPON",
    "UNDERWATER",
    "MOUNTED",
    "MOVETYPE",
    "UNDERHAND",
    "LEANING",
    "IMPACT_POINT",
    "CROUCHING",
    "STUNNED",
    "FIRING",
    "SHORT_REACTION",
    "ENEMY_TEAM",
    "PARACHUTE",
    "CHARGING",
    "SECONDLIFE",
    "HEALTH_LEVEL",
    "FLAILING_TYPE",
    "GEN_BITFLAG",
    "AISTATE",
    "SUICIDE",
    "FAST_RELOAD",
    "LADDER_PEEK",
];

/// `MOUNTED_MG42` condition value.
pub const MOUNTED_MG42: i32 = 1;
/// `ANIM_BITFLAG_ZOOMING`.
pub const ANIM_BITFLAG_ZOOMING: u32 = 0;

/// ET:Legacy weapon pickup names (`BG_InitWeaponStrings`), indexed by `weapon_t`.
pub const WEAPON_PICKUP_NAMES: [&str; 56] = [
    "(unknown)",
    "Knife",
    "Luger",
    "MP 40",
    "Grenade",
    "Panzerfaust",
    "Flamethrower",
    "Colt",
    "Thompson",
    "Pineapple",
    "Sten gun",
    "Syringe",
    "Ammo Pack",
    "Artillery",
    "Silenced Luger",
    "Dynamite Weapon",
    "smokeTrail",
    "nopickup(WP_MAPMORTAR)",
    "(unknown)",
    "medicheal",
    "Binoculars",
    "Special",
    "smokeGrenade",
    "K43 Rifle",
    "M1 Garand",
    "Scoped M1 Garand",
    "Landmine",
    "Satchel Charge",
    "Satchel Charge Detonator",
    "Smoke Bomb",
    "Mobile MG 42",
    "Scoped K43 Rifle",
    "FG 42 Paratroop Rifle",
    "BLANK",
    "Mortar",
    "Akimbo Colt",
    "Akimbo Luger",
    "GPG40",
    "M7",
    "Silenced Colt",
    "M1 Garand Scope",
    "K43 Rifle Scope",
    "FG 42 Paratroop Rifle Scope",
    "Mounted Mortar",
    "Adrenaline Syringe",
    "Silenced Akimbo Colt",
    "Silenced Akimbo Luger",
    "Mobile MG 42 Bipod",
    "Ka-Bar",
    "Mobile Browning",
    "Mobile Browning Bipod",
    "Granatwerfer",
    "Mounted Granatwerfer",
    "Bazooka",
    "MP34",
    "Airstrike",
];

/// `WP_BINOCULARS`.
pub const WP_BINOCULARS: i32 = 20;

const POSITION_NAMES: &[&str] = &["** UNUSED **", "BEHIND", "INFRONT", "RIGHT", "LEFT"];
const MOUNTED_NAMES: &[&str] = &["** UNUSED **", "MG42"];
const LEANING_NAMES: &[&str] = &["** UNUSED **", "RIGHT", "LEFT"];
const IMPACT_NAMES: &[&str] = &[
    "** UNUSED **",
    "HEAD",
    "CHEST",
    "GUT",
    "GROIN",
    "SHOULDER_RIGHT",
    "SHOULDER_LEFT",
    "KNEE_RIGHT",
    "KNEE_LEFT",
    "LEGS",
];
const TEAM_NAMES: &[&str] = &[
    "AXIS", "ALLIES", "MONSTER", "SPARE1", "SPARE2", "SPARE3", "SPARE4", "NEUTRAL",
];
const HEALTH_NAMES: &[&str] = &["1", "2", "3"];
const FLAIL_NAMES: &[&str] = &["** UNUSED **", "INAIR", "VCRASH", "HCRASH"];
const GEN_BITFLAG_NAMES: &[&str] = &["ZOOMING", "HOLDING"];
const PARSE_MODES: [&str; 5] = [
    "defines",
    "animations",
    "canned_animations",
    "statechanges",
    "events",
];
const BODY_PART_NAMES: [&str; 4] = ["** UNUSED **", "LEGS", "TORSO", "BOTH"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum CondType {
    BitFlags,
    Value,
}

#[derive(Clone, Copy)]
enum ValueTable {
    None,
    Weapons,
    Strings(&'static [&'static str]),
}

/// `animConditionsTable`.
fn condition_table(index: usize) -> (CondType, ValueTable) {
    use CondType::{BitFlags, Value};
    match index {
        cond::WEAPON | cond::ENEMY_WEAPON => (BitFlags, ValueTable::Weapons),
        cond::ENEMY_POSITION => (BitFlags, ValueTable::Strings(POSITION_NAMES)),
        cond::MOUNTED => (Value, ValueTable::Strings(MOUNTED_NAMES)),
        cond::MOVETYPE => (BitFlags, ValueTable::Strings(&MOVETYPE_NAMES)),
        cond::LEANING => (Value, ValueTable::Strings(LEANING_NAMES)),
        cond::IMPACT_POINT => (Value, ValueTable::Strings(IMPACT_NAMES)),
        cond::ENEMY_TEAM => (Value, ValueTable::Strings(TEAM_NAMES)),
        cond::HEALTH_LEVEL => (Value, ValueTable::Strings(HEALTH_NAMES)),
        cond::FLAILING_TYPE => (Value, ValueTable::Strings(FLAIL_NAMES)),
        cond::GEN_BITFLAG => (BitFlags, ValueTable::Strings(GEN_BITFLAG_NAMES)),
        cond::AISTATE => (Value, ValueTable::Strings(&AI_STATE_NAMES)),
        _ => (Value, ValueTable::None),
    }
}

fn index_for(token: &str, table: &[&str]) -> Option<usize> {
    table.iter().position(|s| s.eq_ignore_ascii_case(token))
}

/// One flattened animation (`animation_t`) in `.anim` group order.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterAnimation {
    /// Lower-cased animation name.
    pub name: String,
    /// Index into [`CharacterAnimations::mdx_paths`] (`animation_t::mdxFile`).
    pub mdx_index: usize,
    /// First frame in the `.mdx`.
    pub first_frame: i32,
    /// Number of frames.
    pub num_frames: i32,
    /// Raw looping frames (`-1` = loop every frame).
    pub loop_frames: i32,
    /// Milliseconds per frame (`100000 / fps*100`).
    pub frame_lerp: i32,
    /// Initial lerp in milliseconds (`40` for firing animations).
    pub initial_lerp: i32,
    /// Movement speed (`0` = stationary, `-1` = unknown).
    pub move_speed: i32,
    /// Transition blend in milliseconds (`animBlend`).
    pub anim_blend: i32,
    /// `BG_PlayAnim` priority.
    pub priority: i32,
    /// `ANIMFL_*` flags.
    pub flags: u32,
    /// Movetype bits learned from the script (`1 << movetype`).
    pub movetype: u32,
    /// `initialLerp + frameLerp * numFrames + animBlend`.
    pub duration: i32,
}

impl CharacterAnimation {
    /// `CG_CalcLoopFrames`.
    #[must_use]
    pub fn calc_loop_frames(&self) -> i32 {
        if self.loop_frames == -1 {
            self.num_frames
        } else {
            self.loop_frames
        }
    }
}

/// All animations of a character's `.anim` group, indexable by `legsAnim & !ANIM_TOGGLEBIT`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CharacterAnimations {
    /// `.mdx` skeleton path per `animfile` block.
    pub mdx_paths: Vec<String>,
    /// Animations in parse order (the networked animation index).
    pub animations: Vec<CharacterAnimation>,
}

impl CharacterAnimations {
    /// Flatten an [`AnimGroup`] like `BG_R_RegisterAnimationGroup` / `BG_RAG_ParseAnimation`.
    #[must_use]
    pub fn from_group(group: &AnimGroup) -> Self {
        let mut out = Self::default();
        for (mdx_index, file) in group.files.iter().enumerate() {
            out.mdx_paths.push(file.mdx_path.clone());
            for def in &file.animations {
                let mut pseudo_dec = (def.fps * 100.0).round() as i32;
                if pseudo_dec == 0 {
                    pseudo_dec = 100;
                }
                let lerp = 100_000 / pseudo_dec;
                let name = def.name.to_ascii_lowercase();
                let mut flags = 0;
                let mut initial_lerp = lerp;
                if def.reversed {
                    flags |= ANIMFL_REVERSED;
                }
                if name.starts_with("climb") {
                    flags |= ANIMFL_LADDERANIM;
                }
                if name.contains("firing") {
                    flags |= ANIMFL_FIRINGANIM;
                    initial_lerp = 40;
                }
                if name.contains("reload") {
                    flags |= ANIMFL_RELOADINGANIM;
                }
                let num_frames = def.num_frames as i32;
                let anim_blend = def.transition_frames as i32;
                out.animations.push(CharacterAnimation {
                    name,
                    mdx_index,
                    first_frame: def.first_frame as i32,
                    num_frames,
                    loop_frames: if def.loops_all_frames {
                        -1
                    } else {
                        def.looping_frames as i32
                    },
                    frame_lerp: lerp,
                    initial_lerp,
                    move_speed: def.move_speed as i32,
                    anim_blend,
                    priority: def.priority,
                    flags,
                    movetype: 0,
                    // duration uses the parse-time initialLerp (before the firing override).
                    duration: lerp + lerp * num_frames + anim_blend,
                });
            }
        }
        out
    }

    /// Index of animation `name` (case-insensitive, `BG_AnimationIndexForString`).
    #[must_use]
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.animations
            .iter()
            .position(|a| a.name.eq_ignore_ascii_case(name))
    }

    /// Animation for a networked index, ignoring [`ANIM_TOGGLEBIT`].
    #[must_use]
    pub fn get(&self, networked: i32) -> Option<&CharacterAnimation> {
        let idx = networked & !ANIM_TOGGLEBIT;
        usize::try_from(idx)
            .ok()
            .and_then(|i| self.animations.get(i))
    }

    /// Number of animations.
    #[must_use]
    pub fn len(&self) -> usize {
        self.animations.len()
    }

    /// Returns `true` when empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.animations.is_empty()
    }
}

/// One script condition (`animScriptCondition_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptCondition {
    /// Condition index ([`cond`]).
    pub index: usize,
    /// Bit set (bit-flag conditions) or value (value conditions, stored as `u64`).
    pub value: u64,
    /// `NOT` / `MINUS` prefix.
    pub negative: bool,
}

/// One animation in a script command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScriptAnimPart {
    /// Target body part.
    pub body_part: BodyPart,
    /// Animation index into [`CharacterAnimations`].
    pub anim_index: usize,
    /// Duration in milliseconds (default animation duration or explicit `duration`).
    pub duration: i32,
}

/// One script command line (`animScriptCommand_t`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptCommand {
    /// Up to two body-part animations (`legs x torso y`).
    pub parts: [Option<ScriptAnimPart>; 2],
    /// Optional sound script name.
    pub sound: Option<String>,
}

/// A condition block and its commands (`animScriptItem_t`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptItem {
    /// Conditions that must all pass (empty = `default`).
    pub conditions: Vec<ScriptCondition>,
    /// Commands (one picked per client / at random).
    pub commands: Vec<ScriptCommand>,
}

/// Per-client condition state (`animScriptData_t::clientConditions[client]`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnimConditions {
    /// Bit set or value per condition index.
    pub values: [u64; NUM_ANIM_CONDITIONS],
}

impl AnimConditions {
    /// `BG_UpdateConditionValue(..., checkConversion = qtrue)`.
    pub fn set(&mut self, condition: usize, value: i32) {
        let Some(slot) = self.values.get_mut(condition) else {
            return;
        };
        *slot = match condition_table(condition).0 {
            CondType::BitFlags => {
                if (0..64).contains(&value) {
                    1u64 << value
                } else {
                    0
                }
            }
            CondType::Value => value as u32 as u64,
        };
    }

    /// `BG_SetConditionBitFlag`.
    pub fn set_bit(&mut self, condition: usize, bit: u32) {
        if let Some(slot) = self.values.get_mut(condition)
            && bit < 64
        {
            *slot |= 1 << bit;
        }
    }

    /// `BG_ClearConditionBitFlag`.
    pub fn clear_bit(&mut self, condition: usize, bit: u32) {
        if let Some(slot) = self.values.get_mut(condition)
            && bit < 64
        {
            *slot &= !(1 << bit);
        }
    }

    /// `BG_GetConditionBitFlag`.
    #[must_use]
    pub fn has_bit(&self, condition: usize, bit: u32) -> bool {
        bit < 64
            && self
                .values
                .get(condition)
                .is_some_and(|v| v & (1 << bit) != 0)
    }

    /// Raw stored value.
    #[must_use]
    pub fn get(&self, condition: usize) -> u64 {
        self.values.get(condition).copied().unwrap_or(0)
    }

    /// `BG_EvaluateConditions`.
    #[must_use]
    pub fn evaluate(&self, item: &ScriptItem) -> bool {
        item.conditions.iter().all(|c| {
            let cur = self.get(c.index);
            let passed = match condition_table(c.index).0 {
                CondType::BitFlags => cur & c.value != 0,
                CondType::Value => cur == c.value,
            };
            passed != c.negative
        })
    }
}

/// Parsed player animation script.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimScript {
    /// `scriptAnims[aistate][movetype]`.
    pub anims: Vec<Vec<Vec<ScriptItem>>>,
    /// `scriptCannedAnims[movetype]`.
    pub canned: Vec<Vec<ScriptItem>>,
    /// `scriptEvents[event]`.
    pub events: Vec<Vec<ScriptItem>>,
    /// Defines per condition: `(name, bits)`.
    pub defines: Vec<Vec<(String, u64)>>,
    /// Non-fatal diagnostics (e.g. weapon names unknown to this build's weapon table).
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct Tok<'a> {
    text: &'a str,
    newline_before: bool,
    line: usize,
}

/// `COM_ParseExt` tokenizer: whitespace separated, `//` / `/* */` comments, quoted strings.
fn tokenize(text: &str) -> Vec<Tok<'_>> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut line = 1;
    let mut newline = true;
    while i < b.len() {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            newline = true;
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
        } else {
            let start;
            let end;
            if c == b'"' {
                start = i + 1;
                i += 1;
                while i < b.len() && b[i] != b'"' && b[i] != b'\n' {
                    i += 1;
                }
                end = i;
                if i < b.len() && b[i] == b'"' {
                    i += 1;
                }
            } else {
                start = i;
                while i < b.len() && b[i] > b' ' {
                    i += 1;
                }
                end = i;
            }
            out.push(Tok {
                text: &text[start..end],
                newline_before: newline,
                line,
            });
            newline = false;
        }
    }
    out
}

/// Token cursor with `COM_ParseExt(allowLineBreaks)`, `COM_RestoreParseSession` and
/// `text_p -= strlen(token)` (unget) semantics.
struct Cursor<'a, 't> {
    toks: &'t [Tok<'a>],
    pos: usize,
    nl_consumed: bool,
    saved: (usize, bool),
}

impl<'a> Cursor<'a, '_> {
    fn next(&mut self, allow_line_breaks: bool) -> Option<&'a str> {
        self.saved = (self.pos, self.nl_consumed);
        let tok = self.toks.get(self.pos)?;
        if !allow_line_breaks && tok.newline_before && !self.nl_consumed {
            self.nl_consumed = true;
            return None;
        }
        self.pos += 1;
        self.nl_consumed = false;
        Some(tok.text)
    }

    fn restore(&mut self) {
        (self.pos, self.nl_consumed) = self.saved;
    }

    fn unget(&mut self) {
        self.pos = self.pos.saturating_sub(1);
        self.nl_consumed = true;
    }

    fn line(&self) -> usize {
        self.toks
            .get(self.pos.saturating_sub(1))
            .or_else(|| self.toks.last())
            .map_or(0, |t| t.line)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Defines,
    Animation,
    Canned,
    StateChanges,
    Events,
}

#[derive(Clone, Copy)]
enum Slot {
    Anim(usize, usize),
    Canned(usize),
    Event(usize),
}

fn err(line: usize, message: impl Into<String>) -> ModelError {
    ModelError::ParseText {
        format: "animscript",
        line,
        message: message.into(),
    }
}

impl AnimScript {
    fn empty() -> Self {
        Self {
            anims: vec![vec![Vec::new(); NUM_ANIM_MOVETYPES]; MAX_AISTATES],
            canned: vec![Vec::new(); NUM_ANIM_MOVETYPES],
            events: vec![Vec::new(); NUM_ANIM_EVENTTYPES],
            defines: vec![Vec::new(); NUM_ANIM_CONDITIONS],
            warnings: Vec::new(),
        }
    }

    fn slot_mut(&mut self, slot: Slot) -> &mut Vec<ScriptItem> {
        match slot {
            Slot::Anim(state, mt) => &mut self.anims[state][mt],
            Slot::Canned(mt) => &mut self.canned[mt],
            Slot::Event(ev) => &mut self.events[ev],
        }
    }

    /// Parse a script (`BG_AnimParseAnimScript`). Animation references are resolved against
    /// `animations`, whose `movetype` bits and firing flags are updated exactly like the C code.
    pub fn parse(text: &str, animations: &mut CharacterAnimations) -> Result<Self, ModelError> {
        let toks = tokenize(text);
        let mut p = Cursor {
            toks: &toks,
            pos: 0,
            nl_consumed: false,
            saved: (0, false),
        };
        let mut script = Self::empty();
        let mut mode = Mode::Defines;
        let mut weapon_defines_dirty = false;
        let mut indexes: [i32; 3] = [-1; 3];
        let mut indent = 0usize;
        let mut current: Option<Slot> = None;
        let mut current_item: Option<(Slot, usize)> = None;
        let mut parse_movetype = movetype::UNUSED;
        let mut parse_event: Option<usize> = None;

        let num_anims = animations.animations.len();
        let mut anim_index_map: HashMap<&str, usize> = HashMap::with_capacity(num_anims);
        for (idx, anim) in animations.animations.iter().enumerate() {
            anim_index_map.entry(anim.name.as_str()).or_insert(idx);
        }
        let mut movetype_updates = vec![0u32; num_anims];
        let mut firing_updates = vec![false; num_anims];

        loop {
            let Some(token) = p.next(true) else {
                if indent != 0 {
                    return Err(err(p.line(), "unexpected end of file"));
                }
                break;
            };
            if let Some(m) = index_for(token, &PARSE_MODES) {
                if indent != 0 {
                    return Err(err(p.line(), format!("unexpected '{token}'")));
                }
                let next_mode = [
                    Mode::Defines,
                    Mode::Animation,
                    Mode::Canned,
                    Mode::StateChanges,
                    Mode::Events,
                ][m];
                if mode == Mode::Defines && next_mode != Mode::Defines && weapon_defines_dirty {
                    script.defines[cond::ENEMY_WEAPON] = script.defines[cond::WEAPON].clone();
                    weapon_defines_dirty = false;
                }
                mode = next_mode;
                parse_movetype = movetype::UNUSED;
                parse_event = None;
                continue;
            }
            match mode {
                Mode::StateChanges => {}
                Mode::Defines => {
                    if !token.eq_ignore_ascii_case("set") {
                        continue;
                    }
                    let line = p.line();
                    let ty = p
                        .next(false)
                        .ok_or_else(|| err(line, "expected condition type string"))?;
                    let ty = index_for(ty, &CONDITION_NAMES)
                        .ok_or_else(|| err(line, format!("unknown condition '{ty}'")))?;
                    let name = p
                        .next(false)
                        .ok_or_else(|| err(line, "expected condition define string"))?
                        .to_owned();
                    match p.next(false) {
                        Some("=") => {}
                        Some(other) => {
                            return Err(err(line, format!("expected '=', found '{other}'")));
                        }
                        None => return Err(err(line, "expected '=', found end of line")),
                    }
                    if ty == cond::ENEMY_WEAPON && weapon_defines_dirty {
                        script.defines[cond::ENEMY_WEAPON] = script.defines[cond::WEAPON].clone();
                        weapon_defines_dirty = false;
                    }
                    let bits = script.parse_condition_bits(&mut p, ty)?;
                    script.defines[ty].push((name, bits));
                    if ty == cond::WEAPON {
                        weapon_defines_dirty = true;
                    }
                }
                Mode::Animation | Mode::Canned | Mode::Events => {
                    let events = mode == Mode::Events;
                    let max_indent = if events { 2 } else { 3 };
                    if token == "{" {
                        if indent >= max_indent || indexes[indent] < 0 {
                            return Err(err(p.line(), "unexpected '{'"));
                        }
                        indent += 1;
                    } else if token == "}" {
                        if indent == 0 {
                            return Err(err(p.line(), "unexpected '}'"));
                        }
                        indent -= 1;
                        if (events && indent == 0) || (!events && indent == 1) {
                            current = None;
                        }
                        indexes[indent] = -1;
                    } else if events && indent == 0 && indexes[0] < 0 {
                        let ev = index_for(token, &EVENT_NAMES)
                            .ok_or_else(|| err(p.line(), format!("unknown event '{token}'")))?;
                        indexes[0] = ev as i32;
                        let slot = Slot::Event(ev);
                        script.slot_mut(slot).clear();
                        current = Some(slot);
                        parse_event = Some(ev);
                    } else if !events && indent == 0 && indexes[0] < 0 {
                        if !token.eq_ignore_ascii_case("state") {
                            return Err(err(p.line(), "expected 'state'"));
                        }
                        let line = p.line();
                        let st = p
                            .next(false)
                            .ok_or_else(|| err(line, "expected state type"))?;
                        indexes[0] = index_for(st, &AI_STATE_NAMES)
                            .ok_or_else(|| err(line, format!("unknown state '{st}'")))?
                            as i32;
                        if p.next(true) != Some("{") {
                            return Err(err(line, "expected '{'"));
                        }
                        indent += 1;
                    } else if !events && indent == 1 && indexes[1] < 0 {
                        let mt = index_for(token, &MOVETYPE_NAMES)
                            .ok_or_else(|| err(p.line(), format!("unknown movetype '{token}'")))?;
                        indexes[1] = mt as i32;
                        let slot = if mode == Mode::Animation {
                            parse_movetype = mt;
                            Slot::Anim(indexes[0] as usize, mt)
                        } else {
                            Slot::Canned(mt)
                        };
                        script.slot_mut(slot).clear();
                        current = Some(slot);
                    } else if indent == max_indent - 1 && indexes[indent] < 0 {
                        p.unget();
                        let line = p.line();
                        let item = script.parse_conditions(&mut p)?;
                        indexes[indent] = 1;
                        let slot =
                            current.ok_or_else(|| err(line, "condition outside a script"))?;
                        let list = script.slot_mut(slot);
                        list.push(item);
                        current_item = Some((slot, list.len() - 1));
                    } else if indent == max_indent {
                        p.unget();
                        let line = p.line();
                        let (slot, idx) =
                            current_item.ok_or_else(|| err(line, "command outside an item"))?;
                        let mut item = std::mem::take(&mut script.slot_mut(slot)[idx]);
                        let res = parse_commands(
                            &mut p,
                            &mut item,
                            animations,
                            &anim_index_map,
                            &mut movetype_updates,
                            &mut firing_updates,
                            parse_movetype,
                            parse_event,
                        );
                        script.slot_mut(slot)[idx] = item;
                        res?;
                    } else {
                        return Err(err(p.line(), format!("unexpected '{token}'")));
                    }
                }
            }
        }
        if weapon_defines_dirty {
            script.defines[cond::ENEMY_WEAPON] = script.defines[cond::WEAPON].clone();
        }
        drop(anim_index_map);
        for (idx, anim) in animations.animations.iter_mut().enumerate() {
            anim.movetype |= movetype_updates[idx];
            if firing_updates[idx] {
                anim.flags |= ANIMFL_FIRINGANIM;
                anim.initial_lerp = 40;
            }
        }
        Ok(script)
    }

    /// `BG_ParseConditions`.
    fn parse_conditions(&mut self, p: &mut Cursor<'_, '_>) -> Result<ScriptItem, ModelError> {
        let mut item = ScriptItem::default();
        let line = p.line();
        while let Some(mut token) = p.next(false) {
            if token.eq_ignore_ascii_case("default") {
                return Ok(item);
            }
            let negative = token.eq_ignore_ascii_case("NOT") || token.eq_ignore_ascii_case("MINUS");
            if negative {
                let Some(t) = p.next(false) else {
                    break;
                };
                token = t;
            }
            let name = token.strip_suffix(',').unwrap_or(token);
            let index = index_for(name, &CONDITION_NAMES)
                .ok_or_else(|| err(p.line(), format!("unknown condition '{token}'")))?;
            let value = match condition_table(index) {
                (CondType::BitFlags, _) => self.parse_condition_bits(p, index)?,
                (CondType::Value, ValueTable::Strings(table)) => {
                    let t = p.next(false).ok_or_else(|| {
                        err(p.line(), "expected condition value, found end of line")
                    })?;
                    let t = t.strip_suffix(',').unwrap_or(t);
                    index_for(t, table)
                        .ok_or_else(|| err(p.line(), format!("unknown condition value '{t}'")))?
                        as u64
                }
                (CondType::Value, _) => 1,
            };
            item.conditions.push(ScriptCondition {
                index,
                value,
                negative,
            });
        }
        if item.conditions.is_empty() {
            return Err(err(line, "no conditions found"));
        }
        Ok(item)
    }

    /// `BG_ParseConditionBits`: `a AND b MINUS c` up to a `,` or end of line.
    fn parse_condition_bits(
        &mut self,
        p: &mut Cursor<'_, '_>,
        cond_index: usize,
    ) -> Result<u64, ModelError> {
        let mut result = 0u64;
        let mut current = String::new();
        let mut minus = false;
        let mut end = false;
        while !end {
            let mut token = match p.next(false) {
                Some(t) => t,
                None => {
                    p.restore();
                    end = true;
                    if current.is_empty() {
                        break;
                    }
                    ""
                }
            };
            if token == "," {
                end = true;
            }
            if token.eq_ignore_ascii_case("none") {
                result |= 1;
                continue;
            }
            if token.eq_ignore_ascii_case("none,") {
                result |= 1;
                end = true;
                continue;
            }
            if token.eq_ignore_ascii_case("NOT") {
                token = "MINUS";
            }
            let is_op = token.eq_ignore_ascii_case("AND") || token.eq_ignore_ascii_case("MINUS");
            if !end && !is_op {
                if let Some(stripped) = token.strip_suffix(',') {
                    end = true;
                    token = stripped;
                }
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(token);
            }
            if is_op || end {
                if current.is_empty() {
                    if end {
                        return Err(err(p.line(), "unexpected end of condition"));
                    }
                    if token.eq_ignore_ascii_case("MINUS") {
                        minus = true;
                        continue;
                    }
                    return Err(err(p.line(), format!("unexpected '{token}'")));
                }
                let temp = self.resolve_condition_bits(&current, cond_index, p.line())?;
                if minus {
                    result &= !temp;
                } else {
                    result |= temp;
                }
                current.clear();
                if token.eq_ignore_ascii_case("MINUS") {
                    minus = true;
                }
            }
        }
        Ok(result)
    }

    fn resolve_condition_bits(
        &mut self,
        name: &str,
        cond_index: usize,
        line: usize,
    ) -> Result<u64, ModelError> {
        if name.eq_ignore_ascii_case("all") {
            return Ok(!0);
        }
        if let Some((_, bits)) = self.defines[cond_index]
            .iter()
            .find(|(d, _)| d.eq_ignore_ascii_case(name))
        {
            return Ok(*bits);
        }
        let found = match condition_table(cond_index).1 {
            ValueTable::Weapons => {
                let idx = index_for(name, &WEAPON_PICKUP_NAMES);
                if idx.is_none() {
                    // Weapon tables differ between etmain and legacy builds; keep going.
                    self.warnings
                        .push(format!("line {line}: unknown weapon '{name}'"));
                    return Ok(0);
                }
                idx
            }
            ValueTable::Strings(table) => index_for(name, table),
            ValueTable::None => None,
        };
        let idx = found.ok_or_else(|| err(line, format!("unknown token '{name}'")))?;
        Ok(if idx < 64 { 1u64 << idx } else { 0 })
    }

    fn first_valid<'s>(items: &'s [ScriptItem], conds: &AnimConditions) -> Option<&'s ScriptItem> {
        items.iter().find(|item| conds.evaluate(item))
    }

    /// Locomotion script item lookup (`BG_AnimScriptAnimation` / `BG_GetAnimScriptAnimation`):
    /// searches `ai_state` and every state above it, then picks `commands[client % n]`.
    #[must_use]
    pub fn script_animation(
        &self,
        conds: &AnimConditions,
        ai_state: usize,
        movetype: usize,
        client_num: i32,
    ) -> Option<&ScriptCommand> {
        let item = (ai_state..MAX_AISTATES)
            .find_map(|state| Self::first_valid(self.anims.get(state)?.get(movetype)?, conds))?;
        let n = item.commands.len();
        (n > 0).then(|| &item.commands[client_num.rem_euclid(n as i32) as usize])
    }

    /// `BG_GetAnimScriptAnimation`: legs animation index for a movetype (e.g. turn shuffles).
    #[must_use]
    pub fn get_animation(
        &self,
        conds: &AnimConditions,
        ai_state: usize,
        movetype: usize,
        client_num: i32,
    ) -> Option<usize> {
        self.script_animation(conds, ai_state, movetype, client_num)?
            .parts[0]
            .map(|p| p.anim_index)
    }

    /// Event script item lookup (`BG_AnimScriptEvent`); `pick` replaces `rand()`.
    #[must_use]
    pub fn script_event(
        &self,
        conds: &AnimConditions,
        event: usize,
        pick: usize,
    ) -> Option<&ScriptCommand> {
        let item = Self::first_valid(self.events.get(event)?, conds)?;
        let n = item.commands.len();
        (n > 0).then(|| &item.commands[pick % n])
    }
}

fn lookup_anim_index(
    map: &HashMap<&str, usize>,
    animations: &CharacterAnimations,
    name: &str,
) -> Option<usize> {
    if let Some(&idx) = map.get(name) {
        return Some(idx);
    }
    if name.len() <= 128 {
        let mut buf = [0u8; 128];
        for (dst, &src) in buf.iter_mut().zip(name.as_bytes()) {
            *dst = src.to_ascii_lowercase();
        }
        if let Ok(lower) = std::str::from_utf8(&buf[..name.len()])
            && let Some(&idx) = map.get(lower)
        {
            return Some(idx);
        }
    }
    animations.index_of(name)
}

/// `BG_ParseCommands`.
#[allow(clippy::too_many_arguments)]
fn parse_commands(
    p: &mut Cursor<'_, '_>,
    item: &mut ScriptItem,
    animations: &CharacterAnimations,
    anim_index_map: &HashMap<&str, usize>,
    movetype_updates: &mut [u32],
    firing_updates: &mut [bool],
    parse_movetype: usize,
    parse_event: Option<usize>,
) -> Result<(), ModelError> {
    let mut part = 0usize;
    while let Some(token) = p.next(part < 1) {
        if token == "}" {
            p.unget();
            break;
        }
        if part == 0 {
            if item.commands.len() >= MAX_ANIMSCRIPT_ANIMCOMMANDS {
                return Err(err(
                    p.line(),
                    format!(
                        "exceeded maximum number of animations ({MAX_ANIMSCRIPT_ANIMCOMMANDS})"
                    ),
                ));
            }
            item.commands.push(ScriptCommand::default());
        }
        if token.eq_ignore_ascii_case("NOOP") {
            continue;
        }
        let cmd_idx = item.commands.len() - 1;
        let body = match index_for(token, &BODY_PART_NAMES) {
            Some(1) => Some(BodyPart::Legs),
            Some(2) => Some(BodyPart::Torso),
            Some(3) => Some(BodyPart::Both),
            _ => None,
        };
        if let Some(body) = body {
            let line = p.line();
            let anim_name = p
                .next(false)
                .ok_or_else(|| err(line, "expected animation"))?;
            let anim_index = lookup_anim_index(anim_index_map, animations, anim_name)
                .ok_or_else(|| err(line, format!("unknown animation '{anim_name}'")))?;
            if parse_movetype != movetype::UNUSED && body != BodyPart::Torso {
                movetype_updates[anim_index] |= 1 << parse_movetype;
            }
            if matches!(
                parse_event,
                Some(event::FIREWEAPON | event::FIREWEAPONPRONE)
            ) {
                firing_updates[anim_index] = true;
            }
            let mut duration = animations.animations[anim_index].duration;
            match p.next(false) {
                Some(t) if t.eq_ignore_ascii_case("duration") => {
                    let v = p
                        .next(false)
                        .ok_or_else(|| err(line, "expected duration value"))?;
                    duration = v.parse::<i32>().unwrap_or(0);
                }
                _ => p.restore(),
            }
            if let Some(slot) = item.commands[cmd_idx].parts.get_mut(part.min(1)) {
                *slot = Some(ScriptAnimPart {
                    body_part: body,
                    anim_index,
                    duration,
                });
            }
            if body != BodyPart::Both {
                let was = part;
                part += 1;
                if was < 1 {
                    continue;
                }
            }
        } else {
            p.unget();
        }
        // optional parameters (sounds)
        while let Some(t) = p.next(false) {
            if t.eq_ignore_ascii_case("sound") {
                let line = p.line();
                let s = p.next(false).ok_or_else(|| err(line, "expected sound"))?;
                if s.contains(".wav") {
                    return Err(err(line, "wav files not supported, only sound scripts"));
                }
                item.commands[cmd_idx].sound = Some(s.to_owned());
            } else {
                return Err(err(p.line(), format!("unknown parameter '{t}'")));
            }
        }
        part = 0;
    }
    Ok(())
}

/// The animation-relevant subset of `playerState_t` used by `BG_PlayAnim`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayerAnimState {
    /// `legsAnim` (with [`ANIM_TOGGLEBIT`]).
    pub legs_anim: i32,
    /// `torsoAnim` (with [`ANIM_TOGGLEBIT`]).
    pub torso_anim: i32,
    /// `legsTimer` (ms).
    pub legs_timer: i32,
    /// `torsoTimer` (ms).
    pub torso_timer: i32,
    /// `EF_DEAD`.
    pub dead: bool,
    /// `weaponstate == WEAPON_FIRING`.
    pub weapon_firing: bool,
}

impl PlayerAnimState {
    /// `BG_PlayAnim`: returns the duration or `-1` when the legs/torso were not changed.
    pub fn play_anim(
        &mut self,
        anims: &CharacterAnimations,
        anim: usize,
        body_part: BodyPart,
        force_duration: i32,
        set_timer: bool,
        is_continue: bool,
    ) -> i32 {
        let Some(new) = anims.animations.get(anim) else {
            return -1;
        };
        let duration = if force_duration != 0 {
            force_duration
        } else {
            new.duration + 50
        };
        let anim_i = anim as i32;
        let mut was_set = false;
        if matches!(body_part, BodyPart::Both | BodyPart::Legs) {
            let cur_priority = anims.get(self.legs_anim).map_or(0, |a| a.priority);
            if self.legs_timer < 50 || new.priority >= cur_priority {
                if !is_continue || (self.legs_anim & !ANIM_TOGGLEBIT) != anim_i {
                    was_set = true;
                    self.legs_anim = ((self.legs_anim & ANIM_TOGGLEBIT) ^ ANIM_TOGGLEBIT) | anim_i;
                    if set_timer {
                        self.legs_timer = duration;
                    }
                } else if set_timer && new.loop_frames != 0 {
                    self.legs_timer = duration;
                }
            }
        }
        if matches!(body_part, BodyPart::Both | BodyPart::Torso) {
            let cur = anims.get(self.torso_anim);
            let mut cur_priority = cur.map_or(0, |a| a.priority);
            if cur.is_some_and(|a| a.loop_frames == -1) && !self.weapon_firing {
                cur_priority = -1;
            }
            if self.torso_timer < 50 || new.priority >= cur_priority {
                if !is_continue || (self.torso_anim & !ANIM_TOGGLEBIT) != anim_i {
                    self.torso_anim =
                        ((self.torso_anim & ANIM_TOGGLEBIT) ^ ANIM_TOGGLEBIT) | anim_i;
                    if set_timer {
                        self.torso_timer = duration;
                    }
                } else if set_timer && new.loop_frames != 0 {
                    self.torso_timer = duration;
                }
            }
        }
        if was_set { duration } else { -1 }
    }

    /// `BG_ExecuteCommand`: duration, or `-1` if no legs animation was set.
    pub fn execute_command(
        &mut self,
        anims: &CharacterAnimations,
        command: &ScriptCommand,
        set_timer: bool,
        is_continue: bool,
    ) -> i32 {
        let mut duration = -1;
        let mut played_legs = false;
        // ET uses animDuration[0] for both parts.
        let first_duration = command.parts[0].map(|p| p.duration);
        for part in command.parts.iter().flatten() {
            let d = first_duration.unwrap_or(part.duration) + 50;
            duration = d;
            let r = self.play_anim(
                anims,
                part.anim_index,
                part.body_part,
                d,
                set_timer,
                is_continue,
            );
            if matches!(part.body_part, BodyPart::Both | BodyPart::Legs) {
                played_legs = r > -1;
            }
        }
        if played_legs { duration } else { -1 }
    }

    /// `BG_AnimScriptAnimation`: `1` if an animation was set, `0` if not, `-1` if none found.
    #[allow(clippy::too_many_arguments)]
    pub fn script_animation(
        &mut self,
        script: &AnimScript,
        anims: &CharacterAnimations,
        conds: &mut AnimConditions,
        ai_state: usize,
        movetype: usize,
        client_num: i32,
        is_continue: bool,
    ) -> i32 {
        if self.dead
            && !matches!(
                movetype,
                movetype::FALLEN | movetype::FLAILING | movetype::DEAD
            )
        {
            return -1;
        }
        let Some(command) = script.script_animation(conds, ai_state, movetype, client_num) else {
            return -1;
        };
        conds.set(cond::MOVETYPE, movetype as i32);
        i32::from(self.execute_command(anims, command, false, is_continue) != -1)
    }

    /// `BG_AnimScriptEvent`: duration in ms, or `-1` when no event animation applies.
    pub fn script_event(
        &mut self,
        script: &AnimScript,
        anims: &CharacterAnimations,
        conds: &AnimConditions,
        event_type: usize,
        pick: usize,
        is_continue: bool,
    ) -> i32 {
        if event_type != event::DEATH && self.dead {
            return -1;
        }
        let Some(command) = script.script_event(conds, event_type, pick) else {
            return -1;
        };
        self.execute_command(anims, command, true, is_continue)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::AnimGroup;

    const GROUP: &str = r#"animgroup
{
    animfile "animations/human/base/body.mdx"
    {
        default_animation   0   32  0   20  0   0   0   0
        stand_mg            40  10  10  20  0   0   0   0
        stand_pistol        50  10  10  20  0   0   0   0
        walk_mg             60  12  12  20  -1  0   0   5
        crouch_mg           80  10  10  20  0   0   0   0
        firing_mg           100 4   -1  25  0   100 0   20
        legs_turn           120 8   0   20  0   0   0   0
        relaxed_idle_1      130 4   4   20  0   0   0   0
    }
    animfile "animations/human/base/prone_rifle.mdx"
    {
        prone_mg            0   20  20  15  0   0   0   0
    }
}"#;

    const SCRIPT: &str = r#"
// comment
DEFINES
set weapons guns = MP 40 AND Thompson AND Sten gun
set weapons pistols = Luger AND Colt
set movetype crouching = idlecr AND walkcr

ANIMATIONS
STATE COMBAT
{
    idle
    {
        weapons guns, firing
        {
            both firing_mg
        }
        weapons guns MINUS Sten gun, movetype crouching
        {
            legs crouch_mg torso default_animation
        }
        weapons pistols
        {
            both stand_pistol
        }
        weapons all, NOT crouching
        {
            both stand_mg
        }
        default
        {
            both relaxed_idle_1
        }
    }
    walk
    {
        default
        {
            legs walk_mg duration 300
        }
    }
    turnright
    {
        default
        {
            legs legs_turn
        }
    }
}
CANNED_ANIMATIONS
STATECHANGES
EVENTS
fireweapon
{
    weapons guns
    {
        torso firing_mg sound weaponFire
    }
}
"#;

    fn setup() -> (CharacterAnimations, AnimScript) {
        let group = AnimGroup::parse(GROUP, None).expect("group");
        let mut anims = CharacterAnimations::from_group(&group);
        let script = AnimScript::parse(SCRIPT, &mut anims).expect("script");
        (anims, script)
    }

    fn conds(weapon: i32, movetype: usize) -> AnimConditions {
        let mut c = AnimConditions::default();
        c.set(cond::WEAPON, weapon);
        c.set(cond::MOVETYPE, movetype as i32);
        c
    }

    #[test]
    fn tokenizer_tracks_newlines_comments_and_quotes() {
        let toks = tokenize("a b // c d\n  \"e f\" /* x\n y */ g\n");
        let texts: Vec<_> = toks.iter().map(|t| t.text).collect();
        assert_eq!(texts, ["a", "b", "e f", "g"]);
        assert!(toks[0].newline_before && !toks[1].newline_before && toks[2].newline_before);
        assert!(!toks[3].newline_before);
    }

    #[test]
    fn animation_table_flattens_group_order_and_lerps() {
        let (anims, _) = setup();
        assert_eq!(anims.len(), 9);
        assert_eq!(anims.index_of("prone_mg"), Some(8));
        let prone = &anims.animations[8];
        assert_eq!(prone.mdx_index, 1);
        assert_eq!(prone.frame_lerp, 66);
        let firing = &anims.animations[5];
        assert_eq!(firing.loop_frames, -1);
        assert_eq!(firing.calc_loop_frames(), 4);
        assert_eq!(firing.initial_lerp, 40);
        assert_eq!(firing.priority, 20);
        assert!(firing.flags & ANIMFL_FIRINGANIM != 0);
        // duration = lerp(40) + 40*4 + 100.
        assert_eq!(firing.duration, 40 + 160 + 100);
        assert_eq!(
            anims.get(5 | ANIM_TOGGLEBIT).map(|a| a.name.as_str()),
            Some("firing_mg")
        );
    }

    #[test]
    fn script_parses_defines_conditions_and_commands() {
        let (anims, script) = setup();
        assert!(script.warnings.is_empty(), "{:?}", script.warnings);
        let guns = &script.defines[cond::WEAPON][0];
        assert_eq!(guns.0, "guns");
        assert_eq!(guns.1, (1 << 3) | (1 << 8) | (1 << 10));
        assert_eq!(script.defines[cond::ENEMY_WEAPON].len(), 2);
        let idle = &script.anims[3][movetype::IDLE];
        assert_eq!(idle.len(), 5);
        // `weapons guns MINUS Sten gun, movetype crouching`
        assert_eq!(idle[1].conditions[0].value, (1 << 3) | (1 << 8));
        assert_eq!(
            idle[1].conditions[1].value,
            (1 << movetype::IDLECR) | (1 << movetype::WALKCR)
        );
        assert_eq!(
            idle[1].commands[0].parts[0].unwrap().body_part,
            BodyPart::Legs
        );
        assert_eq!(idle[1].commands[0].parts[1].unwrap().anim_index, 0);
        // NOT crouching
        assert!(idle[3].conditions[1].negative);
        assert_eq!(idle[3].conditions[0].value, !0);
        assert!(idle[4].conditions.is_empty());
        // explicit duration
        let walk = &script.anims[3][movetype::WALK][0].commands[0];
        assert_eq!(walk.parts[0].unwrap().duration, 300);
        // locomotion movetype bits learned from the script.
        assert!(anims.animations[3].movetype & (1 << movetype::WALK) != 0);
        // torso-only parts do not get movetype bits
        assert_eq!(anims.animations[0].movetype, 0);
        assert!(anims.animations[4].movetype & (1 << movetype::IDLE) != 0);
        // events
        let fire = &script.events[event::FIREWEAPON][0].commands[0];
        assert_eq!(fire.sound.as_deref(), Some("weaponFire"));
        assert_eq!(fire.parts[0].unwrap().body_part, BodyPart::Torso);
    }

    #[test]
    fn condition_evaluation_picks_first_matching_item() {
        let (anims, script) = setup();
        let name = |c: &AnimConditions, mt| {
            let idx = script.script_animation(c, 0, mt, 0).unwrap().parts[0]
                .unwrap()
                .anim_index;
            anims.animations[idx].name.clone()
        };
        let mut c = conds(3, movetype::IDLE);
        assert_eq!(name(&c, movetype::IDLE), "stand_mg");
        c.set(cond::FIRING, 1);
        assert_eq!(name(&c, movetype::IDLE), "firing_mg");
        let c = conds(3, movetype::IDLECR);
        assert_eq!(name(&c, movetype::IDLE), "crouch_mg");
        // Sten is subtracted from the crouch item; falls to `all, NOT crouching`.
        let c = conds(10, movetype::IDLECR);
        assert_eq!(name(&c, movetype::IDLE), "stand_mg");
        let mut c = conds(10, movetype::IDLECR);
        c.set(cond::CROUCHING, 1);
        assert_eq!(name(&c, movetype::IDLE), "relaxed_idle_1");
        let c = conds(7, movetype::IDLE);
        assert_eq!(name(&c, movetype::IDLE), "stand_pistol");
        assert_eq!(script.get_animation(&c, 0, movetype::TURNRIGHT, 3), Some(6));
        assert!(script.script_animation(&c, 0, movetype::SWIM, 0).is_none());
    }

    #[test]
    fn play_anim_flips_togglebit_and_respects_priority() {
        let (anims, script) = setup();
        let mut ps = PlayerAnimState::default();
        let mut c = conds(3, movetype::IDLE);
        assert_eq!(
            ps.script_animation(&script, &anims, &mut c, 0, movetype::WALK, 0, true),
            1
        );
        assert_eq!(ps.legs_anim, 3 | ANIM_TOGGLEBIT);
        assert!(c.has_bit(cond::MOVETYPE, movetype::WALK as u32));
        // continuing the same animation does not flip the bit again
        assert_eq!(
            ps.script_animation(&script, &anims, &mut c, 0, movetype::WALK, 0, true),
            0
        );
        assert_eq!(ps.legs_anim, 3 | ANIM_TOGGLEBIT);
        // fire event sets the torso with a timer
        let d = ps.script_event(&script, &anims, &c, event::FIREWEAPON, 0, false);
        assert_eq!(d, -1, "torso-only events report no legs animation");
        assert_eq!(ps.torso_anim & !ANIM_TOGGLEBIT, 5);
        assert_eq!(ps.torso_timer, 300 + 50);
        // a lower priority torso animation cannot interrupt while the timer runs
        ps.weapon_firing = true;
        let before = ps.torso_anim;
        assert_eq!(
            ps.play_anim(&anims, 1, BodyPart::Torso, 0, false, false),
            -1
        );
        assert_eq!(ps.torso_anim, before);
        // dead players only accept death movetypes
        ps.dead = true;
        assert_eq!(
            ps.script_animation(&script, &anims, &mut c, 0, movetype::IDLE, 0, false),
            -1
        );
    }

    #[test]
    fn parse_errors_are_reported_with_lines() {
        let group = AnimGroup::parse(GROUP, None).unwrap();
        let mut anims = CharacterAnimations::from_group(&group);
        let bad = "ANIMATIONS\nSTATE COMBAT\n{\n idle\n {\n default\n {\n both nope\n }\n }\n}\n";
        match AnimScript::parse(bad, &mut anims) {
            Err(ModelError::ParseText { line, message, .. }) => {
                assert_eq!(line, 8);
                assert!(message.contains("nope"));
            }
            other => panic!("expected parse error, got {other:?}"),
        }
        let unterminated = "ANIMATIONS\nSTATE COMBAT\n{\n idle\n {\n";
        assert!(AnimScript::parse(unterminated, &mut anims).is_err());
        // unknown weapons are only warnings
        let s =
            AnimScript::parse("DEFINES\nset weapons x = Raygun AND Luger\n", &mut anims).unwrap();
        assert_eq!(s.warnings.len(), 1);
        assert_eq!(s.defines[cond::WEAPON][0].1, 1 << 2);
    }
}
