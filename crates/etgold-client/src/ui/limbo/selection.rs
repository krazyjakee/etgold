//! Team / class / weapon selection state, server sync and `team_max*` / weapon limits.

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cgame::{
    CGameState, PlayerClass as CgClass, Team as CgTeam, TeamRestrictions, WeaponId,
};

use crate::ui::state::{LimboViewModel, PlayerClass, ServerGame, Team};
use crate::ui::theme::egui_colors;

use super::{GRID_COL_LABELS, GRID_ROW_LABELS};

/// Applies a team selection change to `limbo`, ensuring the primary weapon remains valid.
/// Returns `true` when the team changed.
pub(crate) fn select_team(limbo: &mut LimboViewModel, team: Team) -> bool {
    if limbo.selected_team == team {
        return false;
    }
    limbo.selected_team = team;
    ensure_valid_weapon(limbo);
    true
}

/// Applies a class selection change to `limbo`, ensuring the primary weapon remains valid.
/// Returns `true` when the class changed.
pub(crate) fn select_class(limbo: &mut LimboViewModel, class: PlayerClass) -> bool {
    if limbo.selected_class == class {
        return false;
    }
    limbo.selected_class = class;
    // `CG_LimboPanel_SetDefaultWeapon(SECONDARY_SLOT)` on a class change.
    limbo.secondary_manually_set = false;
    ensure_valid_weapon(limbo);
    true
}

pub(crate) fn ensure_valid_weapon(limbo: &mut LimboViewModel) {
    let valid = limbo.primary_weapons();
    if !valid.iter().any(|&w| w == limbo.selected_weapon)
        && let Some(&first) = valid.first()
    {
        limbo.selected_weapon = first.to_owned();
    }
}

/// UI team -> cgame team.
pub(crate) const fn cg_team(team: Team) -> CgTeam {
    match team {
        Team::Axis => CgTeam::Axis,
        Team::Allies => CgTeam::Allies,
        Team::Spectator => CgTeam::Spectator,
    }
}

/// UI class -> cgame class.
pub(crate) const fn cg_class(class: PlayerClass) -> CgClass {
    match class {
        PlayerClass::Soldier => CgClass::Soldier,
        PlayerClass::Medic => CgClass::Medic,
        PlayerClass::Engineer => CgClass::Engineer,
        PlayerClass::FieldOps => CgClass::FieldOps,
        PlayerClass::CovertOps => CgClass::CovertOps,
    }
}

pub(crate) const fn class_index(class: PlayerClass) -> usize {
    match class {
        PlayerClass::Soldier => 0,
        PlayerClass::Medic => 1,
        PlayerClass::Engineer => 2,
        PlayerClass::FieldOps => 3,
        PlayerClass::CovertOps => 4,
    }
}

/// `CG_LimboPanel_SelectLoadout` on opening: the menu starts from the team, (latched) class
/// and primary weapon the server has for the local player (`CS_PLAYERS` `t` / `lc` / `lw`)
/// and its spawn point, so edits that were cancelled are discarded and OK without changes
/// never switches loadout. The secondary stays when it is still valid for that loadout.
pub fn sync_limbo_from_server(limbo: &mut LimboViewModel, state: &CGameState) {
    let Some(local) = state.local_player() else {
        return;
    };
    let team = crate::bridge::viewmodels::ui_team(local.team);
    let changed_loadout = limbo.selected_team != team;
    limbo.selected_team = team;
    if team != Team::Spectator {
        let class = crate::bridge::viewmodels::ui_class(local.latched_class);
        let class_changed = limbo.selected_class != class;
        limbo.selected_class = class;
        // `CS_PLAYERS` weapons are the server's `weapon_t` (including mod weapons >= 50).
        let wire = if local.raw_latched_weapon != 0 {
            local.raw_latched_weapon
        } else {
            local.latched_weapon.as_i32()
        };
        let internal = limbo.server_game.weapon_from_wire(wire);
        if internal != 0
            && let Some(&label) = limbo.primary_weapons().iter().find(|&&w| {
                crate::bridge::limbo_primary_weapon_internal(
                    w,
                    limbo.server_game,
                    cg_team(limbo.selected_team),
                ) == Some(internal)
            })
        {
            label.clone_into(&mut limbo.selected_weapon);
        }
        if changed_loadout || class_changed {
            limbo.secondary_manually_set = false;
            limbo.selected_secondary = WeaponId::None;
        }
    }
    ensure_valid_weapon(limbo);
    limbo.selected_spawn_id = u32::from(state.limbo.selected_spawn_point);
}

/// The selected label's weapon on the menu's server game (`Panzerfaust` is the Bazooka on
/// ET:Legacy Allies).
pub(crate) fn weapon_number_in_game(limbo: &LimboViewModel, label: &str) -> Option<WeaponId> {
    crate::bridge::weapon_number(label).map(|w| {
        crate::bridge::cgame_cmds::game_primary_weapon(
            limbo.server_game,
            cg_team(limbo.selected_team),
            w,
        )
    })
}

/// A limbo count against a `CS_TEAMRESTRICTIONS` limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LimboLimit {
    /// Other players already using it (`CG_LimboPanel_ClassCount` / `TeamCount(weap)`).
    pub count: usize,
    /// Limit for the team's size (`CG_LimboPanel_MaxCount`), `None` when unlimited.
    pub max: Option<i32>,
    /// The selection is unavailable (`CG_LimboPanel_*IsDisabled`).
    pub disabled: bool,
}

/// Live team counts and `CS_TEAMRESTRICTIONS` limits for the limbo selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LimboAvailability {
    /// Players on Axis / Allies / Spectator, the local player included.
    pub team_counts: [usize; 3],
    /// Axis / Allies is full for the local player (`CG_LimboPanel_TeamIsFull`).
    pub team_full: [bool; 2],
    /// Per class (Soldier .. Covert Ops) on the selected team.
    pub classes: [LimboLimit; 5],
}

impl LimboAvailability {
    /// `CG_LimboPanel_TeamCount` / `ClassIsDisabled` / `TeamIsFull` for `limbo`'s team.
    #[must_use]
    pub fn compute(state: &CGameState, limbo: &LimboViewModel) -> Self {
        let local = state.local_client_num;
        let local_team = state.local_player().map(|p| p.team);
        let others = || {
            state
                .players
                .values()
                .filter(move |p| p.client_num != local)
        };
        let mut out = Self::default();
        for p in state.players.values() {
            let slot = match p.team {
                CgTeam::Axis => 0,
                CgTeam::Allies => 1,
                CgTeam::Spectator | CgTeam::Free => 2,
            };
            out.team_counts[slot] += 1;
        }
        let limits = &state.team_restrictions;
        for (slot, team) in [CgTeam::Axis, CgTeam::Allies].into_iter().enumerate() {
            let on_team = others().filter(|p| p.team == team).count();
            out.team_full[slot] = limits.max_players > 0
                && usize::try_from(limits.max_players).is_ok_and(|m| m <= on_team)
                && local_team != Some(team);
        }
        let team = cg_team(limbo.selected_team);
        if team == CgTeam::Spectator {
            for c in &mut out.classes {
                c.disabled = true;
            }
            return out;
        }
        let team_size = i32::try_from(1 + others().filter(|p| p.team == team).count()).unwrap_or(0);
        for class in PlayerClass::ALL {
            let cg = cg_class(class);
            let count = others()
                .filter(|p| p.team == team && (p.class == cg || p.latched_class == cg))
                .count();
            let max = limit_count(&limits.max_classes[class_index(class)], team_size);
            let own = state
                .local_player()
                .is_some_and(|p| p.team == team && p.class == cg);
            out.classes[class_index(class)] = LimboLimit {
                count,
                max,
                disabled: !own && max.is_some_and(|m| count as i32 >= m),
            };
        }
        out
    }
}

/// Native teams can exceed the Classic `MAX_CLIENTS` sentinel of 64.
fn limit_count(limit: &str, team_size: i32) -> Option<i32> {
    (limit.trim() != "-1").then(|| TeamRestrictions::max_count(limit, team_size))
}

/// `CG_LimboPanel_RealWeaponIsDisabled`: other players on `limbo`'s team carrying a heavy or
/// rifle-grenade `label` weapon against its `CS_TEAMRESTRICTIONS` `w0..w4` limit; `None` for
/// weapons that are never restricted.
#[must_use]
pub fn weapon_limit(state: &CGameState, limbo: &LimboViewModel, label: &str) -> Option<LimboLimit> {
    // No Quarter only lets Soldiers pick Venom when `jp_insanity & JP_INSANITY_VENOM (0x0100)`
    // is enabled on the server (`g_cmds.c:1994`); otherwise the server silently falls back to BAR
    // / StG 44.
    const JP_INSANITY_VENOM: i32 = 0x0100;
    if limbo.server_game == ServerGame::NoQuarter
        && label == "Venom"
        && (state.mod_flags.nq_insanity & JP_INSANITY_VENOM) == 0
    {
        return Some(LimboLimit {
            count: 0,
            max: Some(0),
            disabled: true,
        });
    }
    let weapon = weapon_number_in_game(limbo, label)?;
    let limits = &state.team_restrictions;
    // A picked-up enemy primary counts against the same team quota.
    use WeaponId as W;
    let (limit, group): (&str, &[WeaponId]) = match weapon {
        W::Panzerfaust | W::Bazooka => (&limits.max_rockets, &[W::Panzerfaust, W::Bazooka]),
        W::Mortar | W::Mortar2 => (&limits.max_mortars, &[W::Mortar, W::Mortar2]),
        W::MobileMg42 | W::MobileBrowning => {
            (&limits.max_machineguns, &[W::MobileMg42, W::MobileBrowning])
        }
        W::Flamethrower => (&limits.max_flamers, &[W::Flamethrower]),
        W::Kar98 | W::Carbine => (
            &limits.max_rifle_grenades,
            &[W::Kar98, W::Carbine, W::Gpg40, W::M7],
        ),
        _ => return None,
    };
    let team = cg_team(limbo.selected_team);
    if team == CgTeam::Spectator {
        return Some(LimboLimit {
            disabled: true,
            ..LimboLimit::default()
        });
    }
    let game = limbo.server_game;
    let local = state.local_client_num;
    let others: Vec<_> = state
        .players
        .values()
        .filter(|p| p.client_num != local && p.team == team)
        .collect();
    let internal = |w: WeaponId| WeaponId::from_i32(game.weapon_from_wire(w.as_i32()));
    let count = others
        .iter()
        .filter(|p| {
            [internal(p.weapon), internal(p.latched_weapon)]
                .into_iter()
                .flatten()
                .any(|w| group.contains(&w))
        })
        .count();
    let team_size = i32::try_from(1 + others.len()).unwrap_or(0);
    let max = limit_count(limit, team_size);
    Some(LimboLimit {
        count,
        max,
        disabled: max.is_some_and(|m| count as i32 >= m),
    })
}

/// `count/max` badge for a restricted selection (empty when unlimited).
#[must_use]
pub fn limit_badge(limit: &LimboLimit) -> String {
    limit
        .max
        .map_or_else(String::new, |max| format!("{}/{max}", limit.count))
}

/// Column label (`A`–`H`) for the tactical command map grid.
#[must_use]
pub fn grid_col_label(index: usize) -> Option<&'static str> {
    GRID_COL_LABELS.get(index).copied()
}

/// Row label (`1`–`8`) for the tactical command map grid.
#[must_use]
pub fn grid_row_label(index: usize) -> Option<&'static str> {
    GRID_ROW_LABELS.get(index).copied()
}

/// Compact `[S]`/`[M]`/`[E]`/`[F]`/`[C]` fallback emblem when stock `gfx/limbo/ic_*` art is absent.
#[must_use]
pub(crate) const fn class_fallback_badge(class: PlayerClass) -> &'static str {
    match class {
        PlayerClass::Soldier => "[S]",
        PlayerClass::Medic => "[M]",
        PlayerClass::Engineer => "[E]",
        PlayerClass::FieldOps => "[F]",
        PlayerClass::CovertOps => "[C]",
    }
}

/// Scales `natural` to fit inside `max_size` preserving its aspect ratio (at least 1x1).
#[must_use]
pub(crate) fn fit_image_size(natural: egui::Vec2, max_size: egui::Vec2) -> egui::Vec2 {
    if natural.x <= 0.0 || natural.y <= 0.0 {
        return max_size;
    }
    let scale = (max_size.x / natural.x).min(max_size.y / natural.y);
    egui::vec2((natural.x * scale).max(1.0), (natural.y * scale).max(1.0))
}

#[must_use]
pub(super) fn map_norm_to_screen(rect: egui::Rect, norm_pos: [f32; 2]) -> egui::Pos2 {
    egui::pos2(
        rect.left() + norm_pos[0].clamp(0.05, 0.95) * rect.width(),
        rect.top() + norm_pos[1].clamp(0.05, 0.95) * rect.height(),
    )
}

#[must_use]
pub(crate) const fn team_egui_color(team: Team) -> egui::Color32 {
    match team {
        Team::Axis => egui_colors::ACCENT_CRIMSON,
        Team::Allies => egui_colors::ACCENT_ALLIES,
        Team::Spectator => egui_colors::TEXT_MUTED,
    }
}

#[must_use]
pub(crate) fn selected_team_fill(team: Team) -> egui::Color32 {
    match team {
        // Muted Axis crimson steel plate (`13_limbo_menu.png`: `#694142`).
        Team::Axis => egui::Color32::from_rgb(0x69, 0x41, 0x42),
        // Muted Allies steel-blue plate (`#3b5472`).
        Team::Allies => egui::Color32::from_rgb(0x3b, 0x54, 0x72),
        // Muted Spectator olive-green plate (`13_limbo_menu.png`: `#4a5f4d`).
        Team::Spectator => egui::Color32::from_rgb(0x4a, 0x5f, 0x4d),
    }
}
