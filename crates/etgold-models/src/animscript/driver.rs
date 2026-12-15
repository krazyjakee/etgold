//! Server-side player animation driver: the `BG_AnimScriptAnimation` / `BG_AnimScriptEvent` /
//! `BG_UpdateConditionValue` call sites of ET:Legacy `bg_pmove.c` (`PM_Footsteps`,
//! `PM_PlayJumpAnim`, `PM_CrashLand`, `PM_CheckLadderMove`, `PM_Weapon`, weapon change/reload),
//! `g_combat.c` (`player_die`) and `g_weapon.c` (`ReviveEntity`).
//!
//! Instead of hooking every call inside `Pmove`, the host feeds one post-`Pmove`
//! [`PlayerAnimFrame`] per user command and reports the discrete events it observed (jump,
//! landing, fire, reload, weapon switch, death, revive). The resulting `legsAnim` / `torsoAnim`
//! (with [`super::ANIM_TOGGLEBIT`] semantics) and timers are what `BG_PlayerStateToEntityState`
//! puts on the wire.

use super::{
    ANIM_BITFLAG_ZOOMING, AnimConditions, AnimScript, CharacterAnimations, MOUNTED_MG42,
    PlayerAnimState, WP_BINOCULARS, cond, event, movetype,
};
use crate::anim::{AnimGroup, CharacterDef};

/// Character whose `animationgroup` / `animationscript` the stock player classes share.
pub const DEFAULT_CHARACTER_FILE: &str = "characters/temperate/axis/soldier.char";
/// Stock player animation group (`human_base.anim`).
pub const DEFAULT_ANIMATION_GROUP: &str = "animations/human_base.anim";
/// Stock player animation script (`human_base.script`).
pub const DEFAULT_ANIMATION_SCRIPT: &str = "animations/scripts/human_base.script";

const MAX_INCLUDE_DEPTH: usize = 8;

/// Maximum `#include` lines expanded for one top-level animation group. Depth alone does not
/// bound work: each nested file of an untrusted `.anim` / `.aninc` may include the same file many
/// times, so the expansion would otherwise grow exponentially (N includes per file → N⁸ copies).
const MAX_TOTAL_INCLUDES: usize = 64;

/// `IMPACTPOINT_LEGS` (`ANIM_COND_IMPACT_POINT` for fall damage).
const IMPACTPOINT_LEGS: i32 = 9;
/// `POSITION_BEHIND` (`ANIM_COND_ENEMY_POSITION`).
const POSITION_BEHIND: i32 = 1;
/// `POSITION_INFRONT` (`ANIM_COND_ENEMY_POSITION`).
const POSITION_INFRONT: i32 = 2;
/// `PM_CrashLand`: only play the landing animation when coming down harder than this.
const LAND_ANIM_SPEED: f32 = -220.0;
/// `PM_Footsteps`: keep the current animation while coasting faster than this without input.
const COAST_SPEED: f32 = 120.0;

/// A character's animation table plus its parsed script (`animModelInfo_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlayerAnimSet {
    /// Animations in networked index order.
    pub animations: CharacterAnimations,
    /// Parsed `.script`.
    pub script: AnimScript,
}

impl PlayerAnimSet {
    /// Load the player animation group and script like qagame's `BG_RegisterCharacter`:
    /// the paths come from [`DEFAULT_CHARACTER_FILE`] (falling back to the stock
    /// [`DEFAULT_ANIMATION_GROUP`] / [`DEFAULT_ANIMATION_SCRIPT`]), `#include`s in the group are
    /// resolved through `read`. `read` returns a file's text, or `None` when it is missing.
    pub fn load_with<F: FnMut(&str) -> Option<String>>(mut read: F) -> Result<Self, String> {
        let def = read(DEFAULT_CHARACTER_FILE).and_then(|text| CharacterDef::parse(&text).ok());
        let group_path = def
            .as_ref()
            .and_then(|d| d.animation_group.clone())
            .unwrap_or_else(|| DEFAULT_ANIMATION_GROUP.to_owned());
        let script_path = def
            .as_ref()
            .and_then(|d| d.animation_script.clone())
            .unwrap_or_else(|| DEFAULT_ANIMATION_SCRIPT.to_owned());
        let group_text =
            read(group_path.as_str()).ok_or_else(|| format!("{group_path}: not found"))?;
        let expanded = expand_includes(&group_text, &mut read, &mut Vec::new(), &mut 0)?;
        let group = AnimGroup::parse(&expanded, None).map_err(|e| format!("{group_path}: {e}"))?;
        let mut animations = CharacterAnimations::from_group(&group);
        if animations.is_empty() {
            return Err(format!("{group_path}: no animations"));
        }
        let script_text =
            read(script_path.as_str()).ok_or_else(|| format!("{script_path}: not found"))?;
        let script = AnimScript::parse(&script_text, &mut animations)
            .map_err(|e| format!("{script_path}: {e}"))?;
        Ok(Self { animations, script })
    }
}

/// Inline `#include "file"` lines (the `.aninc` files of an `.anim` group). `stack` holds the
/// normalised paths currently being expanded (cycles are rejected) and `total` counts every
/// expansion of this top-level load against [`MAX_TOTAL_INCLUDES`].
fn expand_includes(
    text: &str,
    read: &mut dyn FnMut(&str) -> Option<String>,
    stack: &mut Vec<String>,
    total: &mut usize,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("#include") {
            if stack.len() >= MAX_INCLUDE_DEPTH {
                return Err("maximum #include nesting depth exceeded".to_owned());
            }
            let path = rest.trim().trim_matches('"').trim();
            if !path.is_empty() {
                let key = path.replace('\\', "/").to_ascii_lowercase();
                if stack.contains(&key) {
                    return Err(format!("{path}: recursive #include"));
                }
                if *total >= MAX_TOTAL_INCLUDES {
                    return Err(format!("{path}: too many #include directives"));
                }
                *total += 1;
                let included = read(path).ok_or_else(|| format!("{path}: not found"))?;
                stack.push(key);
                let expanded = expand_includes(&included, read, stack, total);
                stack.pop();
                out.push_str(&expanded?);
            }
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    Ok(out)
}

/// The animation-relevant part of one player's state after a user command's `Pmove`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlayerAnimFrame {
    /// `ps->clientNum` (locomotion variants are `commands[clientNum % numCommands]`).
    pub client_num: i32,
    /// `ps->weapon`.
    pub weapon: i32,
    /// `EF_ZOOMING` (binoculars).
    pub zooming: bool,
    /// `EF_MG42_ACTIVE` / `EF_MOUNTEDTANK` (`ANIM_COND_MOUNTED`).
    pub mounted_mg: bool,
    /// `ps->persistant[PERS_HWEAPON_USE]` (stationary heavy weapon: always idle).
    pub heavy_weapon_use: bool,
    /// `ps->viewangles[PITCH]` (`ANIM_COND_UNDERHAND`).
    pub view_pitch: f32,
    /// `cmd.buttons & BUTTON_ATTACK` (`ANIM_COND_FIRING`).
    pub attack_held: bool,
    /// `ps->weaponstate == WEAPON_FIRING` (`BG_PlayAnim` torso priority).
    pub weapon_firing: bool,
    /// `pm->waterlevel`.
    pub water_level: i32,
    /// `ps->groundEntityNum != ENTITYNUM_NONE`.
    pub on_ground: bool,
    /// `PMF_LADDER`.
    pub on_ladder: bool,
    /// Ladder top peek: the view no longer faces a `SURF_LADDER` surface.
    pub ladder_peek: bool,
    /// `PM_Footsteps` midair probe: nothing within 25 units below.
    pub midair: bool,
    /// Horizontal speed (`pm->xyspeed`).
    pub xy_speed: f32,
    /// `ps->velocity[2]`.
    pub vertical_speed: f32,
    /// `cmd.forwardmove`.
    pub forward_move: i32,
    /// `cmd.rightmove`.
    pub right_move: i32,
    /// `cmd.buttons & BUTTON_WALKING`.
    pub walking: bool,
    /// `EF_PRONE` once the prone transition is over (`serverTime - proneTime > extendProneTime`).
    pub prone: bool,
    /// `PMF_DUCKED`.
    pub ducked: bool,
    /// `PMF_BACKWARDS_RUN`.
    pub backwards: bool,
    /// `EF_TALK` with a weapon that is neither set nor scoped (radio animations).
    pub radio: bool,
}

/// Per-player animation state: the `playerState_t` animation fields, the client's condition
/// table and the death-pose hold (`ps->pm_time` after `ANIM_ET_DEATH`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayerAnimator {
    /// `legsAnim` / `torsoAnim` / timers / `EF_DEAD`.
    pub state: PlayerAnimState,
    /// `globalScriptData->clientConditions[clientNum]`.
    pub conds: AnimConditions,
    /// Remaining death animation hold before the wounded (`fallen`) loop, ms.
    pub death_time_left: i32,
    /// `legsDeathAnim` / `torsoDeathAnim` saved before the revivable wounded loop takes over.
    death_anims: (i32, i32),
    /// Killer weapon and side noted for the next [`Self::death`] (`player_die`'s inflictor).
    pub killer: Option<(i32, Option<bool>)>,
    rng: u32,
}

impl PlayerAnimator {
    /// `ClientSpawn` clears the playerstate (animations and timers); conditions persist.
    pub fn reset(&mut self) {
        self.state = PlayerAnimState::default();
        self.death_time_left = 0;
        self.death_anims = (0, 0);
        self.killer = None;
    }

    /// Networked `legsAnim`.
    #[must_use]
    pub const fn legs_anim(&self) -> i32 {
        self.state.legs_anim
    }

    /// Networked `torsoAnim`.
    #[must_use]
    pub const fn torso_anim(&self) -> i32 {
        self.state.torso_anim
    }

    /// `rand()` stand-in for event command picks (xorshift32).
    fn next_rand(&mut self) -> usize {
        if self.rng == 0 {
            self.rng = 0x9e37_79b9;
        }
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x >> 1) as usize
    }

    /// `BG_AnimUpdatePlayerStateConditions` plus `PM_SetWaterLevel`'s `ANIM_COND_UNDERWATER`.
    pub fn update_conditions(&mut self, f: &PlayerAnimFrame) {
        let c = &mut self.conds;
        if f.zooming {
            c.set(cond::WEAPON, WP_BINOCULARS);
            c.set_bit(cond::GEN_BITFLAG, ANIM_BITFLAG_ZOOMING);
        } else {
            c.set(cond::WEAPON, f.weapon);
            c.values[cond::GEN_BITFLAG] &= !(1u64 << ANIM_BITFLAG_ZOOMING);
        }
        c.set(cond::MOUNTED, if f.mounted_mg { MOUNTED_MG42 } else { 0 });
        c.set(cond::UNDERHAND, i32::from(f.view_pitch > 0.0));
        c.set(cond::FIRING, i32::from(f.attack_held));
        // No skills on this host: `SK_LIGHT_WEAPONS_FASTER_RELOAD` is never available.
        c.set(cond::FAST_RELOAD, 0);
        c.set(cond::IMPACT_POINT, 0);
        c.set(cond::STUNNED, 0);
        c.set(cond::SUICIDE, 0);
        c.set(cond::UNDERWATER, i32::from(f.water_level > 2));
        self.state.weapon_firing = f.weapon_firing;
    }

    /// `PM_DropTimers` (animation counters).
    pub fn drop_timers(&mut self, msec: i32) {
        let msec = msec.max(0);
        for timer in [&mut self.state.legs_timer, &mut self.state.torso_timer] {
            if *timer > 0 {
                *timer = (*timer - msec).max(0);
            }
        }
    }

    /// `BG_AnimScriptEvent`: duration in ms, or `-1` when no legs animation was set.
    pub fn event(&mut self, set: &PlayerAnimSet, event_type: usize, is_continue: bool) -> i32 {
        let pick = self.next_rand();
        self.state.script_event(
            &set.script,
            &set.animations,
            &self.conds,
            event_type,
            pick,
            is_continue,
        )
    }

    /// `BG_AnimScriptAnimation` (players are `AISTATE_RELAXED`): `1` set, `0` kept, `-1` none.
    pub fn animation(
        &mut self,
        set: &PlayerAnimSet,
        move_type: usize,
        is_continue: bool,
        client_num: i32,
    ) -> i32 {
        self.state.script_animation(
            &set.script,
            &set.animations,
            &mut self.conds,
            0,
            move_type,
            client_num,
            is_continue,
        )
    }

    /// `PM_PlayJumpAnim`.
    pub fn jump(&mut self, set: &PlayerAnimSet, f: &PlayerAnimFrame) {
        if f.right_move != 0 && f.forward_move == 0 {
            self.conds.set(cond::MOVETYPE, movetype::JUMP as i32);
            self.event(set, event::JUMP, false);
        } else if !f.walking && f.forward_move > 0 {
            self.conds.set(cond::MOVETYPE, movetype::JUMPFORWARD as i32);
            self.event(set, event::JUMP, false);
        } else {
            self.conds.set(cond::MOVETYPE, movetype::JUMP as i32);
            self.event(set, event::JUMPBK, false);
        }
    }

    /// `PM_CrashLand`: `ANIM_ET_LAND` when coming down hard and no legs animation is held.
    pub fn land(&mut self, set: &PlayerAnimSet, previous_vertical_speed: f32) {
        if self.state.legs_timer == 0 && previous_vertical_speed < LAND_ANIM_SPEED {
            self.event(set, event::LAND, false);
        }
    }

    /// `PM_CrashLand` fall damage (`EV_FALL_DMG_*` while alive): `ANIM_ET_PAIN` on the legs.
    pub fn fall_pain(&mut self, set: &PlayerAnimSet) {
        self.conds.set(cond::IMPACT_POINT, IMPACTPOINT_LEGS);
        self.event(set, event::PAIN, false);
    }

    /// `PM_CheckLadderMove`: `mount` going down onto a ladder, otherwise the top dismount.
    pub fn climb(&mut self, set: &PlayerAnimSet, mount: bool) {
        let ev = if mount {
            event::CLIMB_MOUNT
        } else {
            event::CLIMB_DISMOUNT
        };
        self.event(set, ev, false);
    }

    /// `PM_Weapon` / `PM_MountedFire` fire animation. `akimbo_second` selects
    /// `ANIM_ET_FIREWEAPON2`; `automatic` weapons continue the current firing animation.
    pub fn fire(&mut self, set: &PlayerAnimSet, prone: bool, akimbo_second: bool, automatic: bool) {
        let ev = match (prone, akimbo_second) {
            (false, false) => event::FIREWEAPON,
            (false, true) => event::FIREWEAPON2,
            (true, false) => event::FIREWEAPONPRONE,
            (true, true) => event::FIREWEAPON2PRONE,
        };
        self.event(set, ev, automatic);
    }

    /// `PM_BeginWeaponReload` (non-throwable weapons).
    pub fn reload(&mut self, set: &PlayerAnimSet, prone: bool) {
        let ev = if prone {
            event::RELOADPRONE
        } else {
            event::RELOAD
        };
        self.event(set, ev, false);
    }

    /// `PM_BeginWeaponChange`: `ANIM_ET_DROPWEAPON`.
    pub fn drop_weapon(&mut self, set: &PlayerAnimSet) {
        self.event(set, event::DROPWEAPON, false);
    }

    /// `PM_FinishWeaponChange`: `ANIM_ET_RAISEWEAPON[PRONE]` with the new weapon condition.
    pub fn raise_weapon(&mut self, set: &PlayerAnimSet, weapon: i32, prone: bool) {
        self.conds.set(cond::WEAPON, weapon);
        let ev = if prone {
            event::RAISEWEAPONPRONE
        } else {
            event::RAISEWEAPON
        };
        self.event(set, ev, false);
    }

    /// Alt weapon mode switch (`ANIM_ET_[UN]DO_ALT_WEAPON_MODE[_PRONE]`).
    pub fn alt_weapon_mode(&mut self, set: &PlayerAnimSet, weapon: i32, undo: bool, prone: bool) {
        self.conds.set(cond::WEAPON, weapon);
        let ev = match (undo, prone) {
            (false, false) => event::DO_ALT_WEAPON_MODE,
            (false, true) => event::DO_ALT_WEAPON_MODE_PRONE,
            (true, false) => event::UNDO_ALT_WEAPON_MODE,
            (true, true) => event::UNDO_ALT_WEAPON_MODE_PRONE,
        };
        self.event(set, ev, false);
    }

    /// `PM_Footsteps` locomotion selection for a living player.
    pub fn footsteps(&mut self, set: &PlayerAnimSet, f: &PlayerAnimFrame) {
        let cn = f.client_num;
        // Stationary heavy weapon (`misc_mg42`): always idle.
        if f.heavy_weapon_use {
            self.animation(set, movetype::IDLE, true, cn);
            return;
        }
        if f.water_level > 2 || (f.water_level > 1 && !f.on_ground) {
            let mt = if f.backwards {
                movetype::SWIMBK
            } else {
                movetype::SWIM
            };
            self.animation(set, mt, true, cn);
            return;
        }
        if !f.on_ground {
            if f.on_ladder {
                self.conds.set(cond::LADDER_PEEK, i32::from(f.ladder_peek));
                if f.ladder_peek {
                    self.animation(set, movetype::IDLE, true, cn);
                }
                let mt = if f.vertical_speed >= 0.0 {
                    movetype::CLIMBUP
                } else {
                    movetype::CLIMBDOWN
                };
                self.animation(set, mt, true, cn);
            } else if f.midair {
                if !f.walking && f.forward_move > 0 {
                    self.conds.set(cond::MOVETYPE, movetype::JUMPFORWARD as i32);
                }
                self.animation(set, movetype::MIDAIR, true, cn);
            }
            return;
        }

        let mut result = -1;
        if f.forward_move == 0 && f.right_move == 0 {
            if f.xy_speed > COAST_SPEED {
                return;
            }
            if f.prone {
                let mt = if f.radio {
                    movetype::RADIOPRONE
                } else {
                    movetype::IDLEPRONE
                };
                result = self.animation(set, mt, true, cn);
            } else if f.ducked {
                let mt = if f.radio {
                    movetype::RADIOCR
                } else {
                    movetype::IDLECR
                };
                result = self.animation(set, mt, true, cn);
            }
            if result < 0 {
                let mt = if f.radio {
                    movetype::RADIO
                } else {
                    movetype::IDLE
                };
                self.animation(set, mt, true, cn);
            }
            return;
        }

        if f.prone {
            let mt = if f.backwards {
                movetype::PRONEBK
            } else {
                movetype::PRONE
            };
            result = self.animation(set, mt, true, cn);
        } else if f.ducked {
            let mt = if f.backwards {
                movetype::WALKCRBK
            } else {
                movetype::WALKCR
            };
            result = self.animation(set, mt, true, cn);
        } else {
            if f.right_move != 0 && f.forward_move == 0 {
                let mt = if f.right_move > 0 {
                    movetype::STRAFERIGHT
                } else {
                    movetype::STRAFELEFT
                };
                result = self.animation(set, mt, true, cn);
            }
            if result < 0 {
                let mt = match (f.backwards, f.walking) {
                    (true, false) => movetype::RUNBK,
                    (true, true) => movetype::WALKBK,
                    (false, false) => movetype::RUN,
                    (false, true) => movetype::WALK,
                };
                result = self.animation(set, mt, true, cn);
            }
        }
        if result < 0 {
            self.animation(set, movetype::IDLE, true, cn);
        }
    }

    /// Note the killer's weapon (`ANIM_COND_ENEMY_WEAPON`) and whether the inflictor is in front
    /// of the victim (`infront(self, inflictor)`, `None` when unknown) for the next
    /// [`Self::death`].
    pub fn note_killer(&mut self, enemy_weapon: i32, in_front: Option<bool>) {
        self.killer = Some((enemy_weapon, in_front));
    }

    /// `player_die` (normal death): `ANIM_ET_DEATH` with `ANIM_COND_ENEMY_WEAPON` and
    /// `ANIM_COND_ENEMY_POSITION` from [`Self::note_killer`]. Returns the hold in ms before the
    /// wounded loop (`ps->pm_time`).
    pub fn death(&mut self, set: &PlayerAnimSet) -> i32 {
        let (enemy_weapon, in_front) = self.killer.take().unwrap_or((0, None));
        self.conds.set(cond::ENEMY_WEAPON, enemy_weapon);
        self.conds.values[cond::ENEMY_POSITION] = 0;
        if let Some(front) = in_front {
            let position = if front {
                POSITION_INFRONT
            } else {
                POSITION_BEHIND
            };
            self.conds.set(cond::ENEMY_POSITION, position);
        }
        self.state.dead = true;
        self.state.weapon_firing = false;
        // `player_die` -> `BG_AnimScriptEvent(..., ANIM_ET_DEATH, qfalse, qtrue)` (`force = qtrue`):
        // clear active legs/torso timers so a prior high-priority animation (e.g. revive, pain,
        // reload) cannot block the death fall and leave a dead body standing upright.
        self.state.legs_timer = 0;
        self.state.torso_timer = 0;
        let duration = self.event(set, event::DEATH, false);
        self.death_anims = (self.state.legs_anim, self.state.torso_anim);
        self.death_time_left = duration.max(0);
        duration
    }

    /// `CopyToBodyQue`: restore the original death clips for the corpse's final frame.
    pub fn enter_limbo(&mut self) {
        if self.state.dead {
            (self.state.legs_anim, self.state.torso_anim) = self.death_anims;
            self.state.legs_timer = 0;
            self.state.torso_timer = 0;
            self.death_time_left = 0;
        }
    }

    /// `PM_Footsteps` / `PM_DropTimers` for `EF_DEAD`: hold the death animation, then play the
    /// wounded `fallen` loop until the player is in limbo.
    pub fn dead_frame(&mut self, set: &PlayerAnimSet, msec: i32, limbo: bool, client_num: i32) {
        if limbo {
            self.enter_limbo();
            return;
        }
        self.drop_timers(msec);
        if self.death_time_left > 0 {
            self.death_time_left = (self.death_time_left - msec.max(0)).max(0);
        }
        if self.state.dead && self.death_time_left == 0 {
            self.animation(set, movetype::FALLEN, true, client_num);
        }
    }

    /// `ReviveEntity`: the playerstate is respawned (animations cleared), then `ANIM_ET_REVIVE`.
    pub fn revive(&mut self, set: &PlayerAnimSet) -> i32 {
        self.reset();
        self.event(set, event::REVIVE, false)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ANIM_TOGGLEBIT;
    use super::*;

    const CHAR: &str = r#"characterDef
{
    mesh            "models/players/temperate/axis/soldier/body.mdm"
    animationgroup  "animations/test.anim"
    animationscript "animations/scripts/test.script"
}"#;

    const GROUP: &str = r#"animgroup
{
    animfile "animations/human/base/body.mdx"
    {
        #include "animations/human/base/body.aninc"
    }
}"#;

    const ANINC: &str = "
        // name first len loop fps speed transition reversed priority
        death_1         0   20  0   20  0   0   0   50
        wounded_idle    20  10  10  20  0   0   0   0
        stand_mg        30  10  10  20  0   0   0   0
        run_mg          40  10  10  20  100 0   0   0
        strafe_r        50  10  10  20  100 0   0   0
        firing_mg       60  4   -1  25  0   0   0   20
        jump_mg         70  10  0   20  0   0   0   10
        reload_mg       80  20  0   20  0   0   0   20
        revive          100 30  0   20  0   0   0   50
";

    const SCRIPT: &str = r#"
ANIMATIONS
STATE COMBAT
{
    idle
    {
        default
        {
            both stand_mg
        }
    }
    run
    {
        default
        {
            legs run_mg
        }
    }
    straferight
    {
        default
        {
            legs strafe_r
        }
    }
    fallen
    {
        default
        {
            both wounded_idle
        }
    }
}
EVENTS
fireweapon
{
    default
    {
        torso firing_mg
    }
}
jump
{
    default
    {
        legs jump_mg
    }
}
reload
{
    default
    {
        torso reload_mg
    }
}
death
{
    default
    {
        both death_1
    }
}
revive
{
    default
    {
        both revive
    }
}
"#;

    fn files(path: &str) -> Option<String> {
        match path {
            DEFAULT_CHARACTER_FILE => Some(CHAR.to_owned()),
            "animations/test.anim" => Some(GROUP.to_owned()),
            "animations/human/base/body.aninc" => Some(ANINC.to_owned()),
            "animations/scripts/test.script" => Some(SCRIPT.to_owned()),
            _ => None,
        }
    }

    fn set() -> PlayerAnimSet {
        PlayerAnimSet::load_with(files).expect("anim set")
    }

    fn name(set: &PlayerAnimSet, networked: i32) -> &str {
        set.animations
            .get(networked)
            .map_or("?", |a| a.name.as_str())
    }

    fn standing(weapon: i32) -> PlayerAnimFrame {
        PlayerAnimFrame {
            client_num: 3,
            weapon,
            on_ground: true,
            ..PlayerAnimFrame::default()
        }
    }

    #[test]
    fn loads_character_group_includes_and_script() {
        let set = set();
        assert_eq!(set.animations.len(), 9);
        assert_eq!(set.animations.index_of("revive"), Some(8));
        assert!(PlayerAnimSet::load_with(|_| None).is_err());
        // Without a `.char`, the stock paths are used.
        let stock = PlayerAnimSet::load_with(|path| match path {
            DEFAULT_CHARACTER_FILE => None,
            DEFAULT_ANIMATION_GROUP => Some(GROUP.to_owned()),
            DEFAULT_ANIMATION_SCRIPT => Some(SCRIPT.to_owned()),
            other => files(other),
        })
        .expect("stock paths");
        assert_eq!(stock.animations.len(), 9);
    }

    #[test]
    fn include_expansion_rejects_cycles_and_fan_out() {
        let mut total = 0;
        let mut self_include = |_: &str| Some("#include \"loop.aninc\"".to_owned());
        let cyclic = expand_includes(
            "#include \"loop.aninc\"",
            &mut self_include,
            &mut Vec::new(),
            &mut total,
        );
        assert!(cyclic.is_err_and(|e| e.contains("recursive")));

        // Eight `mid` includes, each including `leaf` eight times: 72 expansions > budget.
        let mut fan = |path: &str| match path {
            "leaf" => Some("idle".to_owned()),
            _ => Some("#include \"leaf\"\n".repeat(8)),
        };
        let mut total = 0;
        let text = "#include \"mid\"\n".repeat(8);
        let fanned = expand_includes(&text, &mut fan, &mut Vec::new(), &mut total);
        assert!(fanned.is_err_and(|e| e.contains("too many")));
        assert_eq!(total, MAX_TOTAL_INCLUDES);
    }

    #[test]
    fn locomotion_follows_pm_footsteps() {
        let set = set();
        let mut a = PlayerAnimator::default();
        let mut f = standing(3);
        a.update_conditions(&f);
        a.footsteps(&set, &f);
        assert_eq!(name(&set, a.legs_anim()), "stand_mg");
        assert_eq!(name(&set, a.torso_anim()), "stand_mg");
        assert_ne!(a.legs_anim() & ANIM_TOGGLEBIT, 0);

        f.forward_move = 127;
        f.xy_speed = 300.0;
        a.footsteps(&set, &f);
        assert_eq!(name(&set, a.legs_anim()), "run_mg");
        // `legs run_mg` leaves the torso on its idle.
        assert_eq!(name(&set, a.torso_anim()), "stand_mg");
        let legs = a.legs_anim();
        a.footsteps(&set, &f);
        assert_eq!(
            a.legs_anim(),
            legs,
            "continuing does not flip the toggle bit"
        );

        f.forward_move = 0;
        f.right_move = 127;
        a.footsteps(&set, &f);
        assert_eq!(name(&set, a.legs_anim()), "strafe_r");

        // Coasting fast without input keeps the current animation.
        f.right_move = 0;
        a.footsteps(&set, &f);
        assert_eq!(name(&set, a.legs_anim()), "strafe_r");
        f.xy_speed = 0.0;
        a.footsteps(&set, &f);
        assert_eq!(name(&set, a.legs_anim()), "stand_mg");
    }

    #[test]
    fn events_set_timers_and_toggle() {
        let set = set();
        let mut a = PlayerAnimator::default();
        let f = standing(3);
        a.update_conditions(&f);
        a.footsteps(&set, &f);
        a.fire(&set, false, false, true);
        assert_eq!(name(&set, a.torso_anim()), "firing_mg");
        assert!(a.state.torso_timer > 0);
        a.drop_timers(10_000);
        assert_eq!(a.state.torso_timer, 0);
        a.reload(&set, false);
        assert_eq!(name(&set, a.torso_anim()), "reload_mg");
        let running = PlayerAnimFrame {
            forward_move: 127,
            ..f
        };
        a.jump(&set, &running);
        assert_eq!(name(&set, a.legs_anim()), "jump_mg");
        assert!(a.state.legs_timer > 0);
    }

    #[test]
    fn death_holds_then_fallen_until_limbo_and_revive_clears() {
        let set = set();
        let mut a = PlayerAnimator::default();
        let f = standing(3);
        a.update_conditions(&f);
        a.footsteps(&set, &f);
        a.note_killer(3, Some(true));
        let hold = a.death(&set);
        assert!(a.killer.is_none());
        assert!(hold > 0);
        assert!(a.state.dead);
        assert_eq!(name(&set, a.legs_anim()), "death_1");
        // Locomotion is refused while dead.
        a.footsteps(&set, &f);
        assert_eq!(name(&set, a.legs_anim()), "death_1");
        a.dead_frame(&set, hold / 2, false, 3);
        assert_eq!(name(&set, a.legs_anim()), "death_1");
        a.dead_frame(&set, hold, false, 3);
        assert_eq!(name(&set, a.legs_anim()), "wounded_idle");
        a.dead_frame(&set, 50, true, 3);
        assert_eq!(name(&set, a.legs_anim()), "death_1");
        assert_eq!(name(&set, a.torso_anim()), "death_1");

        let mut b = PlayerAnimator::default();
        b.death(&set);
        b.dead_frame(&set, 100_000, true, 3);
        assert_eq!(
            name(&set, b.legs_anim()),
            "death_1",
            "limbo keeps the death pose"
        );

        a.revive(&set);
        assert!(!a.state.dead);
        assert_eq!(name(&set, a.legs_anim()), "revive");
        assert!(a.state.legs_timer > 0);
    }
}
