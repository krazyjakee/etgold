//! Player animation scripts (`animations/scripts/*.script`) and the run-time
//! state/event evaluator (ET:Legacy `bg_animation.c` / `bg_animgroup.c`).
//!
//! - [`CharacterAnimations`] flattens an `.anim` group in file order, so an index into it is
//!   exactly the networked `legsAnim` / `torsoAnim` value (minus [`ANIM_TOGGLEBIT`]).
//! - [`AnimScript::parse`] is a port of `BG_AnimParseAnimScript` (`defines`, `animations`,
//!   `canned_animations`, `statechanges`, `events`) including condition bitsets and defines.
//! - [`AnimScript::script_animation`] / [`AnimScript::script_event`] with [`PlayerAnimState`]
//!   port `BG_AnimScriptAnimation` / `BG_AnimScriptEvent` / `BG_PlayAnim` for local prediction.
//! - [`PlayerAnimator`] drives them from a post-`Pmove` player snapshot ([`PlayerAnimFrame`]) the
//!   way `bg_pmove.c` / `g_combat.c` / `g_weapon.c` do, for game hosts that network real
//!   `legsAnim` / `torsoAnim` values.

use crate::anim::AnimGroup;

mod driver;
mod parse;

pub use driver::{
    DEFAULT_ANIMATION_GROUP, DEFAULT_ANIMATION_SCRIPT, DEFAULT_CHARACTER_FILE, PlayerAnimFrame,
    PlayerAnimSet, PlayerAnimator,
};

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
pub const NUM_ANIM_MOVETYPES: usize = 29;

/// `scriptAnimMoveTypes_t` values.
pub mod movetype {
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
pub const NUM_ANIM_EVENTTYPES: usize = 23;

/// `scriptAnimEventTypes_t` values.
pub mod event {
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
    pub const DO_ALT_WEAPON_MODE: usize = 13;
    pub const UNDO_ALT_WEAPON_MODE: usize = 14;
    pub const DO_ALT_WEAPON_MODE_PRONE: usize = 15;
    pub const UNDO_ALT_WEAPON_MODE_PRONE: usize = 16;
    pub const FIREWEAPONPRONE: usize = 17;
    pub const FIREWEAPON2PRONE: usize = 18;
    pub const RAISEWEAPONPRONE: usize = 19;
    pub const RELOADPRONE: usize = 20;
    pub const NOPOWER: usize = 21;
    pub const ACTIVATE: usize = 22;
}

/// Body parts (`animBodyPartsStr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BodyPart {
    Legs = 1,
    Torso = 2,
    Both = 3,
}

/// Condition indices (`scriptAnimConditions_t`).
pub mod cond {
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
                let safe_fps = if def.fps.is_finite() && def.fps > 0.0 {
                    def.fps.clamp(0.1, 1000.0)
                } else {
                    1.0
                };
                let mut pseudo_dec = (safe_fps * 100.0).round() as i32;
                if pseudo_dec <= 0 {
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
                let first_frame = def.first_frame.min(65_536) as i32;
                let num_frames = def.num_frames.min(65_536) as i32;
                let anim_blend = def.transition_frames.min(65_536) as i32;
                out.animations.push(CharacterAnimation {
                    name,
                    mdx_index,
                    first_frame,
                    num_frames,
                    loop_frames: if def.loops_all_frames {
                        -1
                    } else {
                        def.looping_frames.min(65_536) as i32
                    },
                    frame_lerp: lerp,
                    initial_lerp,
                    move_speed: if def.move_speed.is_finite() {
                        def.move_speed.clamp(-10_000.0, 10_000.0) as i32
                    } else {
                        0
                    },
                    anim_blend,
                    priority: def.priority,
                    flags,
                    movetype: 0,
                    // duration uses the parse-time initialLerp (before the firing override).
                    duration: lerp
                        .saturating_add(lerp.saturating_mul(num_frames))
                        .saturating_add(anim_blend),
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

impl AnimScript {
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
            new.duration.saturating_add(50)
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
            let d = first_duration.unwrap_or(part.duration).saturating_add(50);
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
mod tests;
