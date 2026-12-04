//! [`HudExtrasState`]: snapshot-derived values shared by the extra HUD components.

use std::fmt::Write as _;

use bevy::prelude::*;
use etgold_cgame::{
    CGameState, GT_WOLF_LMS, PlayerClass as CgClass, Team as CgTeam, TeamLandmineSupply, WeaponId,
};
use etgold_net::PlayerState;
use etgold_physics::STAT_SPRINTTIME;
use etgold_physics::pmove::{PERS_TEAM, STAT_AIRLEFT, STAT_HEALTH, STAT_PLAYER_CLASS};
use etgold_physics::{
    EntityFlags, GameProfile, HOLDBREATHTIME, PW_ADRENALINE, PmFlags, owns_weapon,
};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::viewmodels::{
    player_ammo_value, player_ammo_value_for, resolve_landmine_supply,
};
use crate::input::{InputKey, KeyBindTable};
use crate::ui::overlays::ResolvedCursorHint;
use crate::ui::state::{HudViewModel, UiScreen};

use super::charge::{ChargeBar, ChargeInputs, charge_bar};
use super::mortar::{MortarTracker, is_set_mortar};
use super::skills::{SkillColumn, skill_blocks, skill_columns};
use super::{BannerPrint, RANK_MINI_NAMES, SPRINTTIME, strip_banner_chat};

/// Snapshot-derived values of the components in this module.
#[derive(Resource, Debug, Clone, Default, PartialEq)]
pub struct HudExtrasState {
    /// The player HUD is drawn (`cg.snap->ps` on a team, alive, not a shoutcaster).
    pub player_hud: bool,
    /// Charge bar.
    pub charge: ChargeBar,
    /// `statsdisplay` columns (`None` hides them: LMS, spectator, dead).
    pub skills: Option<[SkillColumn; 3]>,
    /// `ranktext`.
    pub rank_text: String,
    /// `sprinttext`.
    pub sprint_text: String,
    /// `breathtext`.
    pub breath_text: String,
    /// `weaponchargetext`.
    pub charge_text: String,
    /// `cursorhintstext`.
    pub hint_text: String,
    /// `clipbar` fill fraction.
    pub clip_fraction: Option<f32>,
    /// Field Ops looking through binoculars: the "fire for effect" prompt.
    pub artillery_hint: Option<ArtilleryHint>,
}

/// On-screen prompt while a Field Ops looks through binoculars (ETGold addition): whether
/// pressing fire now calls an artillery strike on the crosshair, or how far the charge is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtilleryHint {
    /// Enough charge: `+attack` fires for effect.
    Ready,
    /// Still recharging (whole percent of the artillery cost).
    Charging(u8),
}

/// [`ArtilleryHint`] for a player whose charge bar is `bar` (`None` unless a Field Ops has the
/// binoculars up).
#[must_use]
pub fn artillery_hint(class: CgClass, e_flags: i32, bar: ChargeBar) -> Option<ArtilleryHint> {
    let zooming = e_flags as u32 & EntityFlags::ZOOMING.bits() != 0;
    if class != CgClass::FieldOps || !zooming {
        return None;
    }
    if bar.ready {
        return Some(ArtilleryHint::Ready);
    }
    let pct = if bar.needle > 0.0 {
        (bar.fraction / bar.needle * 100.0).clamp(0.0, 99.0)
    } else {
        bar.fraction.clamp(0.0, 0.99) * 100.0
    };
    Some(ArtilleryHint::Charging(pct.floor() as u8))
}

/// Text of `hint` with the key bound to `+attack` (Quake colour codes).
#[must_use]
pub fn artillery_hint_text(hint: ArtilleryHint, binds: Option<&KeyBindTable>) -> String {
    match hint {
        ArtilleryHint::Ready => {
            let key = binds
                .and_then(|b| b.key_for_command("+attack"))
                .map_or("FIRE", InputKey::to_quake_name);
            format!("^3FIRE FOR EFFECT\n^7Press ^3{key}^7 to call artillery on your aim")
        }
        ArtilleryHint::Charging(pct) => {
            format!("^1ARTILLERY NOT READY\n^7Fire support recharging: {pct}%")
        }
    }
}

impl HudExtrasState {
    fn reset_in_place(&mut self, player_hud: bool) {
        self.player_hud = player_hud;
        self.charge = ChargeBar::default();
        self.skills = None;
        self.rank_text.clear();
        self.sprint_text.clear();
        self.breath_text.clear();
        self.charge_text.clear();
        self.hint_text.clear();
        self.clip_fraction = None;
        self.artillery_hint = None;
    }

    fn copy_from(&mut self, src: &Self) {
        self.player_hud = src.player_hud;
        self.charge = src.charge;
        self.skills = src.skills;
        self.rank_text.clone_from(&src.rank_text);
        self.sprint_text.clone_from(&src.sprint_text);
        self.breath_text.clone_from(&src.breath_text);
        self.charge_text.clone_from(&src.charge_text);
        self.hint_text.clone_from(&src.hint_text);
        self.clip_fraction = src.clip_fraction;
        self.artillery_hint = src.artillery_hint;
    }
}

/// Team index into `CS_CHARGETIMES` (`[Axis, Allies]`).
fn team_slot(team: i32) -> Option<usize> {
    match team {
        1 => Some(0),
        2 => Some(1),
        _ => None,
    }
}

/// `CG_PlayerAmmoValue` clip fraction for `ps`'s weapon (`None` = not drawn), using default
/// skills and no game-manager landmine supply.
#[must_use]
pub fn clip_fraction(ps: &PlayerState) -> Option<f32> {
    let team = CgTeam::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from));
    let class = CgClass::from_i32(
        ps.stats
            .get(STAT_PLAYER_CLASS)
            .copied()
            .map_or(0, i32::from),
    )
    .unwrap_or_default();
    player_ammo_value_for(
        ps,
        GameProfile::Legacy,
        team,
        class,
        &[0; 7],
        None,
        None,
        -1,
    )
    .clip_fraction(ps.weapon)
}

/// Skill- and game-manager-aware `CG_DrawClipBar` fraction derived from the shared
/// [`player_ammo_value`] helper.
#[must_use]
pub fn clip_fraction_for(
    ps: &PlayerState,
    state: &CGameState,
    landmines: Option<TeamLandmineSupply>,
) -> Option<f32> {
    player_ammo_value(ps, state, landmines).clip_fraction(ps.weapon)
}

/// Writes `sprinttext`: remaining adrenaline seconds while `powerups[PW_ADRENALINE] > now_ms`,
/// otherwise sprint stamina percentage.
pub fn write_sprint_text(out: &mut String, ps: &PlayerState, now_ms: i32) {
    let adrenaline = ps.powerups.get(PW_ADRENALINE).copied().unwrap_or(0);
    if adrenaline > now_ms {
        let _ = write!(out, "{}", (adrenaline - now_ms) / 1000);
    } else {
        let sprint = ps.stats.get(STAT_SPRINTTIME).copied().map_or(0, i32::from);
        let _ = write!(out, "{:.0}", sprint as f32 / SPRINTTIME * 100.0);
    }
}

/// Recomputes [`HudExtrasState`], the mortar memory and the bannerprint every frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn update_hud_extras_state_system(
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    cursor_hint: Option<Res<ResolvedCursorHint>>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<HudExtrasState>,
    mut mortar: ResMut<MortarTracker>,
    mut banner: ResMut<BannerPrint>,
    mut was_live: Local<bool>,
    mut next: Local<HudExtrasState>,
) {
    let now_real = time.elapsed_secs_f64() * 1000.0;
    let (Some(frame), Some(session)) = (frame, session) else {
        return;
    };
    if !frame.active {
        if *was_live {
            *was_live = false;
            mortar.reset();
            banner.start_ms = None;
            if *state != HudExtrasState::default() {
                *state = HudExtrasState::default();
            }
        }
        return;
    }
    *was_live = true;
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }

    // `bp`: the bridge also appends the line to the chat log; it belongs to the banner.
    for alert in &frame.output.alerts {
        if alert.channel == etgold_cgame::HudAlertChannel::Banner {
            let text = alert.message.trim_end();
            if text.is_empty() {
                continue;
            }
            text.clone_into(&mut banner.text);
            banner.start_ms = Some(now_real);
        }
    }
    if banner.start_ms.is_some()
        && !banner.text.is_empty()
        && hud
            .chat_log
            .iter()
            .any(|c| c.sender.is_empty() && c.message == banner.text)
    {
        let text = banner.text.clone();
        if strip_banner_chat(hud.bypass_change_detection(), &text) {
            hud.set_changed();
        }
    }

    let cg = &session.cgame;
    let Some(snap) = cg.interpolator.snap() else {
        return;
    };
    let ps = &snap.player_state;
    let pred = cg.prediction.predicted_player_state();
    let gs = &cg.state;
    let now = frame.cg_time_ms;
    let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
    let team = ps.persistant.get(PERS_TEAM).copied().map_or(0, i32::from);
    let info = gs.players.get(&ps.client_num);
    let shoutcaster = gs.cast.is_shoutcaster(gs.local_client_num);
    let player_hud = team_slot(team).is_some() && stat(STAT_HEALTH) > 0 && !shoutcaster;

    // Mortar memory: update `now_ms` via `bypass_change_detection()` and skip `scan_snapshot`
    // while the followed/local player does not own or have a mortar deployed.
    let spectating = ps.client_num != gs.local_client_num
        || PmFlags::from_bits_truncate(ps.pm_flags as u32).contains(PmFlags::FOLLOW);
    let set_mortar = is_set_mortar(if spectating { ps.weapon } else { pred.weapon });
    let has_mortar = set_mortar
        || is_set_mortar(ps.weapon)
        || owns_weapon(ps.weapons, WeaponId::Mortar.as_i32())
        || owns_weapon(ps.weapons, WeaponId::Mortar2.as_i32())
        || owns_weapon(ps.weapons, WeaponId::MortarSet.as_i32())
        || owns_weapon(ps.weapons, WeaponId::Mortar2Set.as_i32());
    let mortar_active =
        has_mortar || mortar.mounted_angles.is_some() || is_set_mortar(mortar.weapon);
    let mut mortar_changed = false;
    {
        let m = mortar.bypass_change_detection();
        m.now_ms = now;
        if mortar_active {
            let prev_impact_time = m.impact_time;
            let prev_impact_pos = m.impact_pos;
            let prev_impact_oom = m.impact_out_of_map;
            let prev_fire_angles = m.fire_angles;
            let prev_fired_time = m.fired_time;
            let prev_last_fired = m.last_fired_weapon;
            let prev_weapon = m.weapon;
            let prev_mounted = m.mounted_angles;
            let prev_origin = m.origin;

            if m.origin != pred.origin {
                m.origin = pred.origin;
            }
            m.weapon_changed(ps.weapon);
            let profile = cg.events.profile();
            m.scan_player_events(ps, profile, (pred.viewangles.x, pred.viewangles.y));
            let snap_updated = m.scan_snapshot(snap, profile, ps.client_num, team);
            let local_mounted = cg
                .prediction
                .predicted_pmove_state()
                .ext
                .mounted_weapon_angles;
            let next_mounted = m.resolve_mounted_angles(
                spectating,
                ps.client_num,
                set_mortar,
                local_mounted,
                ps.viewangles,
            );
            if m.mounted_angles != next_mounted {
                m.mounted_angles = next_mounted;
            }
            mortar_changed = snap_updated
                || m.impact_time != prev_impact_time
                || m.impact_pos != prev_impact_pos
                || m.impact_out_of_map != prev_impact_oom
                || m.fire_angles != prev_fire_angles
                || m.fired_time != prev_fired_time
                || m.last_fired_weapon != prev_last_fired
                || m.weapon != prev_weapon
                || m.mounted_angles != prev_mounted
                || (set_mortar && m.origin != prev_origin);
        } else {
            m.last_event_sequence = Some((ps.client_num, ps.event_sequence));
        }
    }
    if mortar_changed {
        mortar.set_changed();
    }

    let next = &mut *next;
    next.reset_in_place(player_hud);
    if player_hud {
        let ps_class = CgClass::from_i32(stat(STAT_PLAYER_CLASS)).unwrap_or_default();
        let info_class = info.map_or(ps_class, |p| p.class);
        let skills = info.map_or([0; 7], |p| p.skill_levels);
        let table = gs.skill_levels.as_ref();
        let charge_times = gs
            .team_charge_times
            .and_then(|t| team_slot(team).map(|s| t[s]))
            .unwrap_or(gs.match_info.charge_config);
        next.charge = charge_bar(&ChargeInputs {
            ps_class,
            info_class,
            class_weapon_time: ps.class_weapon_time,
            now_ms: now,
            weapon: pred.weapon,
            e_flags: pred.e_flags,
            weapons: ps.weapons,
            skills,
            skill_table: table,
            charge_times,
        });
        // Quantize continuous charge fraction to 0.5% steps (sub-pixel on the 72 px bar) so
        // `HudExtrasState` doesn't fire `Changed` on every single frame during 30-45 s recharges.
        next.charge.fraction = (next.charge.fraction * 200.0).round() / 200.0;
        next.artillery_hint = artillery_hint(info_class, pred.e_flags, next.charge);
        if gs.match_info.gametype != GT_WOLF_LMS {
            let cols = skill_columns(info_class, ps.weapon, ps.e_flags);
            next.skills = Some(cols.map(|skill| SkillColumn {
                skill,
                blocks: skill_blocks(skills[skill], skill, table),
            }));
            if let Some(p) = info {
                let t = usize::from(p.team == CgTeam::Allies);
                let r = usize::from(p.rank).min(10);
                RANK_MINI_NAMES[t][r].clone_into(&mut next.rank_text);
            }
        }
        let air = stat(STAT_AIRLEFT);
        let underwater = air < HOLDBREATHTIME;
        if underwater {
            let _ = write!(
                next.breath_text,
                "{:.0}",
                air as f32 / HOLDBREATHTIME as f32 * 100.0
            );
        } else {
            write_sprint_text(&mut next.sprint_text, ps, now);
        }
        let _ = write!(
            next.charge_text,
            "{:.0}",
            (next.charge.fraction * 100.0).min(100.0)
        );
        if let Some(hint) = cursor_hint.as_deref()
            && hint.visible
            && !hint.text.is_empty()
        {
            next.hint_text.clone_from(&hint.text);
        }
        let landmines = resolve_landmine_supply(
            &mut hud.bypass_change_detection().feedback.landmine_supply,
            ps.weapon,
            snap.server_time,
            &snap.entities,
        );
        next.clip_fraction = clip_fraction_for(ps, gs, landmines);
    }
    if *state != *next {
        state.copy_from(next);
    }
}
