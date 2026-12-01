use etgold_net::EntityState;

use crate::classes::Team;
use crate::engine_api::CGameOutput;

use super::sounds::play_local_script;
use super::{EventContext, EventDispatcher};

/// `popupMessageType_t` values `CG_GetPMItemText` / `CG_PlayPMItemSound` decode.
pub(super) const PM_DYNAMITE: i32 = 0;
const PM_CONSTRUCTION: i32 = 1;
pub(super) const PM_MINES: i32 = 2;
pub(super) const PM_OBJECTIVE: i32 = 5;
pub(super) const PM_DESTRUCTION: i32 = 6;
const PM_TEAM: i32 = 7;
/// `teamFlagState_t`.
const TEAM_FLAG_STATE_STOLEN: i32 = 0;
const TEAM_FLAG_STATE_RETURNED: i32 = 1;

/// `CG_GetPMItemText`: the popup line of an `EV_POPUPMESSAGE`, `None` when nothing is shown.
pub(super) fn popup_message_text(ent: &EntityState, ctx: &EventContext<'_>) -> Option<String> {
    let (sub, index) = (ent.effect2_time, ent.effect3_time);
    let team_name = |t: i32| {
        if t == Team::Allies as i32 {
            "Allies"
        } else {
            "Axis"
        }
    };
    match ent.effect1_time {
        PM_DYNAMITE => match sub {
            0 => Some(format!("Planted at {}.", ctx.objective_name(index))),
            1 => Some(format!("Defused at {}.", ctx.objective_name(index))),
            _ => None,
        },
        PM_CONSTRUCTION => match sub {
            -1 => Some(ctx.cs_string(index).to_owned()),
            0 => Some(format!(
                "{} has been constructed.",
                ctx.objective_name(index)
            )),
            _ => None,
        },
        PM_DESTRUCTION => match sub {
            0 => Some(format!("{} has been damaged.", ctx.objective_name(index))),
            1 => Some(format!("{} has been destroyed.", ctx.objective_name(index))),
            _ => None,
        },
        // Not for spectators, nor for the team whose mine was spotted.
        PM_MINES => (!matches!(ctx.own_team, Team::Spectator) && ctx.own_team as i32 != sub)
            .then(|| format!("Spotted by {}", ctx.player_name(index))),
        PM_OBJECTIVE => match ent.density {
            TEAM_FLAG_STATE_STOLEN => Some(format!(
                "{} have stolen {}!",
                team_name(sub),
                ctx.cs_string(index)
            )),
            TEAM_FLAG_STATE_RETURNED => Some(format!(
                "{} have returned {}!",
                team_name(sub),
                ctx.cs_string(index)
            )),
            _ => None,
        },
        PM_TEAM => match ent.density {
            0 => {
                let team = match Team::from_i32(sub) {
                    Team::Axis => "Axis team",
                    Team::Allies => "Allied team",
                    _ => "Spectators",
                };
                Some(format!(
                    "{}^7 has joined the {team}^7!",
                    ctx.player_name(index)
                ))
            }
            1 => Some(format!("{}^7 disconnected", ctx.player_name(index))),
            _ => None,
        },
        _ => None,
    }
}

impl EventDispatcher {
    /// `CG_PlayPMItemSound`: the buffered HQ voice-over of a dynamite / landmine / flag popup.
    pub(super) fn play_popup_sound(
        &mut self,
        ent: &EntityState,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        let side = |team: i32| {
            if team == Team::Axis as i32 {
                "axis"
            } else {
                "allies"
            }
        };
        let script = match ent.effect1_time {
            PM_DYNAMITE => match ent.effect2_time {
                0 => Some(format!("{}_hq_dynamite_planted", side(ent.team_num))),
                1 => Some(format!("{}_hq_dynamite_defused", side(ent.team_num))),
                _ => None,
            },
            PM_MINES => {
                // At most one landmine-spotted cue every 10 s, never for spectators or the
                // mine's own team; the teams are inverted (the spotter's HQ speaks).
                let time = ctx.server_time_ms;
                let ready = self.mines_sound_until.is_none_or(|until| time > until);
                if ready
                    && ctx.own_team != Team::Spectator
                    && ctx.own_team as i32 != ent.effect2_time
                {
                    self.mines_sound_until = Some(time + 10_000);
                    let spotter = if ent.effect2_time == Team::Axis as i32 {
                        "allies"
                    } else {
                        "axis"
                    };
                    Some(format!("{spotter}_hq_mines_spotted"))
                } else {
                    None
                }
            }
            PM_OBJECTIVE => match ent.density {
                TEAM_FLAG_STATE_STOLEN => {
                    Some(format!("{}_hq_objective_taken", side(ent.effect2_time)))
                }
                TEAM_FLAG_STATE_RETURNED => {
                    Some(format!("{}_hq_objective_secure", side(ent.effect2_time)))
                }
                _ => None,
            },
            _ => None,
        };
        if let Some(script) = script {
            play_local_script(out, &script, true);
        }
    }
}
