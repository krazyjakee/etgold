//! Cgame alert / chat / kill-feed / popup feeds, level-ups and hit markers (`cg_servercmds.c`).

use bevy::prelude::*;
use etgold_cgame::{
    CGameHitEvent, CGameOutput, CGameState, HudAlertChannel, LocationGrid, MeansOfDeath, PopupIcon,
    Team as CgTeam, rank_title,
};
use etgold_net::{PlayerState, Snapshot};

use super::{FeedbackTracker, MAX_CHAT_LINES, PMF_LIMBO, ui_team};
use crate::bridge::ClientGameSession;
use crate::ui::chat::{IncomingChat, format_chat_line, hidden_by_team_chats_only};
use crate::ui::damage::{damage_angle, damage_kick};
use crate::ui::state::{
    BigPopupKind, BigPopupRequest, DamageHit, HitKind, ObituaryInfo, PopupKind, PopupRequest,
    XpGainRequest,
};
use crate::ui::{ChatEntry, HudViewModel};

/// Drops the oldest chat lines beyond [`MAX_CHAT_LINES`] in place; returns `true` if any were
/// removed.
pub(super) fn trim_chat_log(chat_log: &mut Vec<ChatEntry>) -> bool {
    let excess = chat_log.len().saturating_sub(MAX_CHAT_LINES);
    if excess > 0 {
        chat_log.drain(..excess);
        true
    } else {
        false
    }
}

fn apply_cgame_feeds_inner(hud: &mut HudViewModel, out: &CGameOutput) -> (Vec<String>, bool) {
    const SKIP_NOTIFY: &str = "[skipnotify]";
    let mut console = Vec::new();
    let mut hud_changed = false;
    for alert in &out.alerts {
        let message = alert.message.trim_end();
        if message.is_empty() {
            continue;
        }
        let ttl = (alert.duration_ms.max(0) as f32 / 1000.0).max(1.0);
        match alert.channel {
            HudAlertChannel::CenterPrint => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
                if hud.center_print.as_deref() != Some(message) {
                    hud.center_print = Some(message.to_owned());
                    hud_changed = true;
                }
                hud.center_print_ttl = ttl;
            }
            HudAlertChannel::ObjectivePrint => {
                // `CG_ObjectivePrint` ("You are near ..."): never covers a server centerprint,
                // never printed to console. Refreshing TTL for an already-shown identical hint
                // leaves `hud_changed = false` so Bevy HUD change detection does not churn (#104).
                if hud
                    .center_print
                    .as_deref()
                    .is_none_or(|current| current == message)
                {
                    if hud.center_print.as_deref() != Some(message) {
                        hud.center_print = Some(message.to_owned());
                        hud_changed = true;
                    }
                    hud.center_print_ttl = alert.duration_ms.max(0) as f32 / 1000.0;
                }
            }
            HudAlertChannel::Chat => {
                // Chat lines are printed formatted by `apply_cgame_hud_feeds`.
                if !out.chat.iter().any(|c| c.text.trim_end() == message) {
                    console.push(message.to_owned());
                }
            }
            HudAlertChannel::Popup | HudAlertChannel::Objective => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
                hud.feedback.popups.push(PopupRequest::Message {
                    kind: if alert.channel == HudAlertChannel::Objective {
                        PopupKind::Mission
                    } else {
                        alert.icon.map_or(PopupKind::Message, popup_kind)
                    },
                    text: message.to_owned(),
                });
                hud_changed = true;
            }
            // `bp` renders in the HUD `banner` component (`CG_DrawBannerPrint`), not the chat.
            HudAlertChannel::Banner => {
                console.push(format!("{SKIP_NOTIFY}{message}"));
            }
        }
    }
    hud_changed |= trim_chat_log(&mut hud.chat_log);
    (console, hud_changed)
}

/// Applies a cgame frame's centre prints and popup / objective alerts to the HUD; returns
/// console lines.
///
/// Text the HUD already shows (centerprints, popups) is printed with `[skipnotify]` so it stays
/// out of the console notify overlay; plain `print` text keeps notifying. `chat` / `tchat`
/// lines, obituaries and XP gains need the cgame state and are handled by
/// [`apply_cgame_hud_feeds`].
pub fn apply_cgame_feeds(hud: &mut HudViewModel, out: &CGameOutput) -> Vec<String> {
    apply_cgame_feeds_inner(hud, out).0
}

/// Like [`apply_cgame_feeds`], but mutates `hud` through `bypass_change_detection()` and marks it
/// changed via `set_changed()` only when center-print text, popups, or chat log actually changed
/// (skipping change-detection churn on TTL refreshes and console-only alerts, #104).
pub fn apply_cgame_feeds_checked(
    hud: &mut ResMut<'_, HudViewModel>,
    out: &CGameOutput,
) -> Vec<String> {
    let (console, changed) = apply_cgame_feeds_inner(hud.bypass_change_detection(), out);
    if changed {
        hud.set_changed();
    }
    console
}

/// `cpm` icon type (`popupMessageType_t`) → popup stack kind.
fn popup_kind(icon: PopupIcon) -> PopupKind {
    match icon {
        PopupIcon::Connect | PopupIcon::Disconnect => PopupKind::Connect,
        PopupIcon::Team => PopupKind::TeamJoin,
        PopupIcon::Dynamite
        | PopupIcon::Construction
        | PopupIcon::Mines
        | PopupIcon::Objective
        | PopupIcon::Destruction => PopupKind::Mission,
        PopupIcon::AmmoPickup | PopupIcon::HealthPickup | PopupIcon::WeaponPickup => {
            PopupKind::Pickup
        }
        PopupIcon::Death | PopupIcon::DeathHeadshot => PopupKind::Death,
        PopupIcon::Message => PopupKind::Message,
        PopupIcon::Announce => PopupKind::Announce,
    }
}

/// Local-player context for chat / obituary formatting.
#[derive(Debug, Clone, Default)]
pub struct FeedContext {
    /// `cg_teamChatsOnly`.
    pub team_chats_only: bool,
    /// `cg_teamChatMention`.
    pub mention: bool,
    /// `cg_teamChatTime` in seconds.
    pub chat_ttl_secs: f32,
    /// Command-map grid for team chat locations.
    pub grid: Option<LocationGrid>,
}

/// Result of [`apply_cgame_hud_feeds`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HudFeedOutput {
    /// Console lines (formatted chat).
    pub console: Vec<String>,
    /// A chat line mentioned the local player (`cg_teamChatMention` sound).
    pub mentioned: bool,
}

/// Formats `chat` / `tchat` (channels, sender + location for team chat, mentions,
/// `cg_teamChatsOnly`), queues obituaries / XP gains for the popup stacks and the
/// `"You killed ..."` centre print (`CG_Obituary`).
pub fn apply_cgame_hud_feeds(
    hud: &mut HudViewModel,
    out: &CGameOutput,
    state: &CGameState,
    ctx: &FeedContext,
) -> HudFeedOutput {
    let mut result = HudFeedOutput::default();
    let local = state.local_client_num;
    let local_player = state.players.get(&local);
    let local_name = local_player.map_or("", |p| p.name.as_str());
    let local_team = local_player.map_or(CgTeam::Spectator, |p| p.team);
    let spectator = matches!(local_team, CgTeam::Spectator | CgTeam::Free);

    for chat in &out.chat {
        let sender = chat.client_num.and_then(|c| state.players.get(&c));
        // `tchat` carries the cgame's `CG_BuildLocationString`; fall back to the `tinfo` grid.
        let location = chat.location.clone().or_else(|| {
            let c = chat.client_num?;
            let grid = ctx.grid?;
            let info = state.team_info.get(&c)?;
            Some(grid.cell(info.location.x, info.location.y))
        });
        let formatted = format_chat_line(
            &IncomingChat {
                text: chat.text.trim_end(),
                client_num: chat.client_num,
                team_only: chat.team_only,
                sender_name: sender.map_or("console", |p| p.name.as_str()),
                location: location.as_deref(),
            },
            local,
            local_name,
            ctx.mention,
        );
        result
            .console
            .push(format!("[skipnotify]{}", formatted.text));
        if hidden_by_team_chats_only(formatted.channel, ctx.team_chats_only, spectator) {
            continue;
        }
        result.mentioned |= formatted.mentioned;
        hud.chat_log.push(ChatEntry {
            channel: formatted.channel,
            sender: String::new(),
            message: formatted.text,
            ttl_secs: ctx.chat_ttl_secs,
        });
    }
    trim_chat_log(&mut hud.chat_log);

    for kill in &out.kill_feed {
        let player = |c: i32| state.players.get(&c);
        let victim_team = player(kill.victim_client_num).map_or(CgTeam::Spectator, |p| p.team);
        let victim = player(kill.victim_client_num)
            .map_or_else(|| kill.victim_name.clone(), |p| p.name.clone());
        let attacker = kill.attacker_client_num.map(|a| {
            let p = player(a);
            (
                a,
                p.map_or_else(
                    || kill.attacker_name.clone().unwrap_or_default(),
                    |p| p.name.clone(),
                ),
                p.map_or(CgTeam::Spectator, |p| p.team),
            )
        });
        // `CG_PriorityCenterPrint` for the local player's kills.
        if let Some((a, _, a_team)) = &attacker
            && *a == local
            && *a != kill.victim_client_num
        {
            let text = if *a_team == victim_team {
                if kill.means_of_death == MeansOfDeath::SwapPlaces {
                    format!("You swapped places with {victim}")
                } else {
                    format!("^1You killed teammate^7 {victim}")
                }
            } else {
                format!("You killed {victim}")
            };
            hud.center_print = Some(text);
            hud.center_print_ttl = 1.5;
        }
        hud.feedback
            .popups
            .push(PopupRequest::Obituary(ObituaryInfo {
                means_of_death: kill.means_of_death,
                victim_client: kill.victim_client_num,
                victim,
                victim_team: ui_team(victim_team),
                attacker: attacker.map(|(a, n, t)| (a, n, ui_team(t))),
                headshot: kill.headshot,
                local_client: local,
                local_team: ui_team(local_team),
            }));
    }

    for xp in &out.xp_gains {
        hud.feedback.xp_gains.push(XpGainRequest {
            skill: xp.skill,
            points: xp.points,
            reason: xp.reason.clone(),
        });
    }
    result
}

/// Skill names (`skillTable[].skillNames`).
const SKILL_NAMES: [&str; 7] = [
    "Battle Sense",
    "Engineering",
    "First Aid",
    "Signals",
    "Light Weapons",
    "Heavy Weapons",
    "Covert Ops",
];

/// `cgs.media.skillPics[]`.
const SKILL_ICONS: [&str; 7] = [
    "gfx/limbo/ic_battlesense",
    "gfx/limbo/ic_engineer",
    "gfx/limbo/ic_medic",
    "gfx/limbo/ic_fieldops",
    "gfx/limbo/ic_lightweap",
    "gfx/limbo/ic_soldier",
    "gfx/limbo/ic_covertops",
];

/// Rank / skill level-ups of the local player (`CG_NewClientInfo` -> `CG_AddPMItemBig`):
/// compares against the previous `(client, rank, skills)` and updates it.
pub fn detect_level_ups(
    previous: &mut Option<(i32, u8, [u8; 7])>,
    state: &CGameState,
) -> Vec<BigPopupRequest> {
    let Some(p) = state.local_player() else {
        return Vec::new();
    };
    let mut skills = [0_u8; 7];
    for (dst, src) in skills.iter_mut().zip(p.skill_levels.iter()) {
        *dst = *src;
    }
    let current = (p.client_num, p.rank, skills);
    let mut out = Vec::new();
    if let Some((client, rank, old_skills)) = *previous
        && client == current.0
    {
        if current.1 > rank {
            out.push(BigPopupRequest {
                kind: BigPopupKind::Rank,
                text: format!("Promoted to rank {}!", rank_title(p.team, current.1)),
                icon: crate::ui::vfs_assets::rank_icon_path(current.1).unwrap_or_default(),
            });
        }
        for (i, (new, old)) in skills.iter().zip(old_skills.iter()).enumerate() {
            if new > old {
                out.push(BigPopupRequest {
                    kind: BigPopupKind::Skill,
                    text: format!("Increased {} skill to level {new}!", SKILL_NAMES[i]),
                    icon: SKILL_ICONS[i].to_owned(),
                });
            }
        }
    }
    *previous = Some(current);
    out
}

/// Filters cgame hit confirmations (`EV_BULLET` `modelindex` and `EV_PLAYER_HIT` `eventParm`)
/// using ET:Legacy's `CG_PlayHitSound` rules (`cg_event.c:2036-2046`).
pub(super) fn filter_viewed_hits(
    hits: &[CGameHitEvent],
    viewed_client: i32,
    local_client: i32,
    local_team: CgTeam,
    pm_flags: i32,
) -> impl Iterator<Item = HitKind> + '_ {
    let skip_followed_hits = viewed_client != local_client
        && local_team != CgTeam::Spectator
        && pm_flags & PMF_LIMBO == 0;
    hits.iter()
        .filter(move |hit| !skip_followed_hits && hit.attacker_client_num == viewed_client)
        .map(|hit| HitKind::from(hit.kind))
}

/// Attacker hit feedback (`EV_BULLET` and `EV_PLAYER_HIT` from `CGameOutput::hits`) for the
/// viewed player and `CG_DamageFeedback` on `damageEvent` changes.
pub(super) fn apply_hit_and_damage(
    hud: &mut HudViewModel,
    tracker: &mut FeedbackTracker,
    snap: &Snapshot,
    predicted: &PlayerState,
    hits: &[CGameHitEvent],
    session: &ClientGameSession,
) {
    let ps = &snap.player_state;
    if !hits.is_empty() {
        let local_client = session.cgame.state.local_client_num;
        let local_team = session
            .cgame
            .state
            .players
            .get(&local_client)
            .map_or(CgTeam::Spectator, |p| p.team);
        hud.feedback.hits.extend(filter_viewed_hits(
            hits,
            ps.client_num,
            local_client,
            local_team,
            ps.pm_flags,
        ));
    }
    let previous = tracker.last_damage_event.replace(ps.damage_event);
    if previous.is_some_and(|p| p != ps.damage_event) && ps.damage_count > 0 {
        hud.feedback.damage.push(DamageHit {
            angle_deg: damage_angle(
                ps.damage_yaw,
                ps.damage_pitch,
                predicted.viewangles.x,
                predicted.viewangles.y,
            ),
            kick: damage_kick(ps.damage_count, hud.health),
        });
    }
}

#[cfg(test)]
mod checked_feeds_tests {
    use etgold_cgame::CGameHudAlert;

    use super::*;

    #[derive(Resource, Default)]
    struct PendingAlerts(CGameOutput);

    #[derive(Resource, Default)]
    struct HudChangedCount(usize);

    fn drive_feeds(mut hud: ResMut<HudViewModel>, alerts: Res<PendingAlerts>) {
        if !alerts.0.alerts.is_empty() {
            let _ = apply_cgame_feeds_checked(&mut hud, &alerts.0);
        }
    }

    fn count_hud_changes(hud: Res<HudViewModel>, mut count: ResMut<HudChangedCount>) {
        if hud.is_changed() {
            count.0 += 1;
        }
    }

    #[test]
    fn checked_feeds_skips_hud_change_detection_on_identical_objective_print_refresh() {
        let mut app = App::new();
        app.init_resource::<HudViewModel>()
            .init_resource::<PendingAlerts>()
            .init_resource::<HudChangedCount>()
            .add_systems(Update, (drive_feeds, count_hud_changes).chain());

        // Initial frame consumes resource-added change tick.
        app.update();
        let baseline = app.world().resource::<HudChangedCount>().0;

        // First ObjectivePrint sets text -> marks HudViewModel changed.
        app.world_mut().resource_mut::<PendingAlerts>().0 = CGameOutput {
            alerts: vec![CGameHudAlert {
                channel: HudAlertChannel::ObjectivePrint,
                message: "You are near the Old City Wall".to_owned(),
                team: None,
                duration_ms: 250,
                icon: None,
            }],
            ..CGameOutput::default()
        };
        app.update();
        assert_eq!(app.world().resource::<HudChangedCount>().0, baseline + 1);
        assert_eq!(
            app.world()
                .resource::<HudViewModel>()
                .center_print
                .as_deref(),
            Some("You are near the Old City Wall")
        );

        // Refreshing the identical ObjectivePrint updates TTL without tripping is_changed().
        app.world_mut()
            .resource_mut::<HudViewModel>()
            .bypass_change_detection()
            .center_print_ttl = 0.05;
        app.update();
        assert_eq!(app.world().resource::<HudChangedCount>().0, baseline + 1);
        let ttl = app.world().resource::<HudViewModel>().center_print_ttl;
        assert!((ttl - 0.25).abs() < 1e-6);

        // Changing to a Popup alert marks HudViewModel changed again.
        app.world_mut().resource_mut::<PendingAlerts>().0 = CGameOutput {
            alerts: vec![CGameHudAlert {
                channel: HudAlertChannel::Popup,
                message: "Objective captured!".to_owned(),
                team: None,
                duration_ms: 3000,
                icon: Some(PopupIcon::Objective),
            }],
            ..CGameOutput::default()
        };
        app.update();
        assert_eq!(app.world().resource::<HudChangedCount>().0, baseline + 2);
    }
}
