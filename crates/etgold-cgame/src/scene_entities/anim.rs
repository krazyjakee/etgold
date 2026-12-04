use etgold_models::LoadedCharacter;
use etgold_models::animscript::{
    ANIMFL_FIRINGANIM, AnimConditions, AnimScript, BodyPart, CharacterAnimations, EVENT_NAMES,
    MOVETYPE_NAMES, ScriptCommand, cond, event, movetype,
};

use super::types::SceneAnimRef;
use crate::bg_public::{EF_CROUCHING, EF_DEAD, EF_FIRING, EF_PRONE, EF_ZOOMING};

fn command_anim_for_part(cmd: &ScriptCommand, part: BodyPart) -> Option<usize> {
    cmd.parts
        .iter()
        .flatten()
        .find(|p| p.body_part == part || p.body_part == BodyPart::Both)
        .map(|p| p.anim_index)
}

fn script_movetype_anim(
    script: &AnimScript,
    conds: &AnimConditions,
    mt: usize,
    part: BodyPart,
    client_num: i32,
) -> Option<usize> {
    // Prefer ALERT (2) combat stance (matching live play), then fall back to RELAXED (0).
    for ai_state in [2usize, 0usize] {
        if let Some(cmd) = script.script_animation(conds, ai_state, mt, client_num)
            && let Some(idx) = command_anim_for_part(cmd, part)
        {
            return Some(idx);
        }
    }
    None
}

fn script_event_anim(
    script: &AnimScript,
    conds: &AnimConditions,
    ev: usize,
    part: BodyPart,
) -> Option<usize> {
    let cmd = script.script_event(conds, ev, 0)?;
    command_anim_for_part(cmd, part)
}

fn resolve_movetype_alias(name: &str) -> Option<usize> {
    let upper = name.trim().to_ascii_uppercase();
    if let Some(idx) = MOVETYPE_NAMES
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(i, &n)| (n == upper).then_some(i))
    {
        return Some(idx);
    }
    match upper.as_str() {
        "STAND" | "STANDING" => Some(movetype::IDLE),
        "CROUCH" | "CROUCHING" | "CROUCH_IDLE" => Some(movetype::IDLECR),
        "PRONE_IDLE" => Some(movetype::IDLEPRONE),
        "SPRINT" | "RUNNING" => Some(movetype::RUN),
        "WALKING" => Some(movetype::WALK),
        "CROUCH_WALK" => Some(movetype::WALKCR),
        "SWIMMING" => Some(movetype::SWIM),
        _ => None,
    }
}

fn resolve_event_alias(name: &str, prone: bool) -> Option<usize> {
    let upper = name.trim().to_ascii_uppercase();
    if let Some(idx) = EVENT_NAMES.iter().position(|&n| n == upper) {
        return Some(idx);
    }
    match upper.as_str() {
        "FIRING" | "FIRE" | "ATTACK" | "SHOOT" => Some(if prone {
            event::FIREWEAPONPRONE
        } else {
            event::FIREWEAPON
        }),
        "RELOADING" => Some(if prone {
            event::RELOADPRONE
        } else {
            event::RELOAD
        }),
        "DIE" | "DYING" => Some(event::DEATH),
        "RAISE" => Some(if prone {
            // `EVENT_NAMES[19] == "RAISEWEAPONPRONE"`
            19
        } else {
            event::RAISEWEAPON
        }),
        _ => None,
    }
}

/// Resolves a player's `legs` or `torso` animation selector against a character's `.anim` table
/// and `.script` (`BG_AnimScriptAnimation` / `BG_AnimScriptEvent` / `BG_AnimationIndexForString`).
///
/// Returns `(animation_index, Option<warning>)`. Unknown names or out-of-range numeric indices
/// fall back cleanly to the character's stance-appropriate idle animation and return a diagnostic
/// warning for logging and `manifest.json`.
#[must_use]
pub fn resolve_character_anim_tables(
    animations: &CharacterAnimations,
    script: Option<&AnimScript>,
    part: BodyPart,
    selector: Option<&SceneAnimRef>,
    weapon: i32,
    e_flags: i32,
    client_num: i32,
) -> (i32, Option<String>) {
    let part_label = match part {
        BodyPart::Legs => "legs",
        BodyPart::Torso => "torso",
        BodyPart::Both => "both",
    };
    let prone = e_flags & EF_PRONE != 0;
    let mut conds = AnimConditions::default();
    conds.set(cond::WEAPON, weapon);
    if e_flags & EF_CROUCHING != 0 {
        conds.set(cond::CROUCHING, 1);
    }
    if e_flags & EF_FIRING != 0 {
        conds.set(cond::FIRING, 1);
    }
    if e_flags & EF_ZOOMING != 0 {
        conds.set_bit(cond::GEN_BITFLAG, 0);
    }

    let idle_mt = if e_flags & EF_DEAD != 0 {
        movetype::DEAD
    } else if prone {
        movetype::IDLEPRONE
    } else if e_flags & EF_CROUCHING != 0 {
        movetype::IDLECR
    } else {
        movetype::IDLE
    };
    let idle_idx = script
        .and_then(|s| script_movetype_anim(s, &conds, idle_mt, part, client_num))
        .unwrap_or(0) as i32;

    match selector {
        None => {
            if part == BodyPart::Torso
                && e_flags & EF_FIRING != 0
                && let Some(idx) = script
                    .and_then(|s| {
                        let ev = if prone {
                            event::FIREWEAPONPRONE
                        } else {
                            event::FIREWEAPON
                        };
                        script_event_anim(s, &conds, ev, BodyPart::Torso)
                    })
                    .or_else(|| {
                        animations
                            .animations
                            .iter()
                            .position(|a| a.flags & ANIMFL_FIRINGANIM != 0)
                    })
            {
                return (idx as i32, None);
            }
            (idle_idx, None)
        }
        Some(SceneAnimRef::Index(idx)) => {
            if usize::from(*idx) < animations.len() {
                (i32::from(*idx), None)
            } else {
                (
                    idle_idx,
                    Some(format!(
                        "synthetic player #{client_num}: unknown {part_label} animation index \
                         {idx} (character has {} animations); falling back to idle",
                        animations.len()
                    )),
                )
            }
        }
        Some(SceneAnimRef::Name(raw_name)) => {
            let name = raw_name.trim();
            // 1. Direct clip name in `.anim` (`BG_AnimationIndexForString`).
            if let Some(idx) = animations.index_of(name) {
                return (idx as i32, None);
            }
            // 2. Script movetype (`IDLE`, `IDLECR`, `RUN`, `PRONE`, `DEAD`, ...).
            if let Some(mt) = resolve_movetype_alias(name) {
                if let Some(idx) =
                    script.and_then(|s| script_movetype_anim(s, &conds, mt, part, client_num))
                {
                    return (idx as i32, None);
                }
                if let Some(idx) = animations
                    .animations
                    .iter()
                    .position(|a| (a.movetype & (1u32 << mt)) != 0)
                {
                    return (idx as i32, None);
                }
            }
            // 3. Script event (`FIREWEAPON`, `RELOAD`, `DEATH`, aliases `firing`/`fire`/`reload`).
            if let Some(ev) = resolve_event_alias(name, prone) {
                if let Some(idx) = script.and_then(|s| script_event_anim(s, &conds, ev, part)) {
                    return (idx as i32, None);
                }
                if matches!(ev, event::FIREWEAPON | event::FIREWEAPONPRONE)
                    && let Some(idx) = animations
                        .animations
                        .iter()
                        .position(|a| a.flags & ANIMFL_FIRINGANIM != 0)
                {
                    return (idx as i32, None);
                }
            }
            (
                idle_idx,
                Some(format!(
                    "synthetic player #{client_num}: unknown {part_label} animation '{name}'; \
                     falling back to idle"
                )),
            )
        }
    }
}

/// Convenience wrapper around [`resolve_character_anim_tables`] for a [`LoadedCharacter`].
#[must_use]
pub fn resolve_character_anim(
    character: &LoadedCharacter,
    part: BodyPart,
    selector: Option<&SceneAnimRef>,
    weapon: i32,
    e_flags: i32,
    client_num: i32,
) -> (i32, Option<String>) {
    resolve_character_anim_tables(
        &character.animations,
        character.script.as_ref(),
        part,
        selector,
        weapon,
        e_flags,
        client_num,
    )
}
