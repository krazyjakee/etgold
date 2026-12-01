//! Popup message stack (Issue #90; ET:Legacy `cg_popupmessages.c`, `CG_Obituary`):
//!
//! * `popupmessages`: `cpm` / objective lines and obituaries (vanilla sentences per
//!   `MeansOfDeath`, or `attacker [weapon icon] victim` with `POPUP_WEAPON_ICON`), filtered by
//!   the `POPUP_FILTER_*` bits of `cg_popupFilter`, with stay / fade timing,
//! * `pmitemsbig`: rank / skill level-up popups shown one at a time with their sound,
//! * `xpgain`: XP gain stack that adds up repeated reasons (`CG_AddPMItemXP`).
//!
//! The bridge queues requests in [`HudFeedback`](crate::ui::state::HudFeedback); this module
//! owns timing and rendering. Missing VFS art just leaves the icon slot empty.

use std::collections::VecDeque;
use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::MeansOfDeath;
use etgold_cvar::CvarFlags;

use crate::audio::{AudioBus, PlaySoundEvent};
use crate::render::MapVfsResource;
use crate::ui::hud::{HudAnchor, HudRoot, HudSized, spawn_quake_text};
use crate::ui::hud_layout::HudComponentTag;
use crate::ui::state::{
    BigPopupKind, BigPopupRequest, CvarStore, HudViewModel, ObituaryInfo, PopupKind, PopupRequest,
    UiScreen, XpGainRequest,
};
use crate::ui::vfs_assets::{UiVfsImages, ensure_ui_image, vfs_image_bundle};
use crate::ui::virtual_screen::{VRect, et_textscale_to_virtual_px};

/// `POPUP_FILTER_CONNECT`.
pub const POPUP_FILTER_CONNECT: i32 = 1 << 0;
/// `POPUP_FILTER_TEAMJOIN`.
pub const POPUP_FILTER_TEAMJOIN: i32 = 1 << 1;
/// `POPUP_FILTER_MISSION`.
pub const POPUP_FILTER_MISSION: i32 = 1 << 2;
/// `POPUP_FILTER_PICKUP`.
pub const POPUP_FILTER_PICKUP: i32 = 1 << 3;
/// `POPUP_FILTER_DEATH`.
pub const POPUP_FILTER_DEATH: i32 = 1 << 4;
/// `POPUP_FILTER_ECHO` (`PM_MESSAGE`).
pub const POPUP_FILTER_ECHO: i32 = 1 << 5;
/// `POPUP_WEAPON_ICON`.
pub const POPUP_WEAPON_ICON: i32 = 1 << 6;
/// `POPUP_WEAPON_ICON_ALT` (unused: ETGold ships one icon set).
pub const POPUP_WEAPON_ICON_ALT: i32 = 1 << 7;
/// `POPUP_SWAP_VICTIM_KILLER`.
pub const POPUP_SWAP_VICTIM_KILLER: i32 = 1 << 8;
/// `POPUP_FORCE_COLORS`.
pub const POPUP_FORCE_COLORS: i32 = 1 << 9;
/// `POPUP_SCROLL_DOWN`.
pub const POPUP_SCROLL_DOWN: i32 = 1 << 10;
/// `POPUP_FILTER_ANNOUNCE`.
pub const POPUP_FILTER_ANNOUNCE: i32 = 1 << 11;
/// `POPUP_FILTER_ENEMY`.
pub const POPUP_FILTER_ENEMY: i32 = 1 << 12;
/// `POPUP_FILTER_OWN_TEAM`.
pub const POPUP_FILTER_OWN_TEAM: i32 = 1 << 13;
/// `POPUP_FILTER_SELF`.
pub const POPUP_FILTER_SELF: i32 = 1 << 14;
/// `POPUP_FILTER_SUICIDE`.
pub const POPUP_FILTER_SUICIDE: i32 = 1 << 15;
/// `POPUP_BIG_FILTER_SKILL`.
pub const POPUP_BIG_FILTER_SKILL: i32 = 1 << 0;
/// `POPUP_BIG_FILTER_RANK`.
pub const POPUP_BIG_FILTER_RANK: i32 = 1 << 1;
/// `POPUP_XPGAIN_SCROLL_DOWN`.
pub const POPUP_XPGAIN_SCROLL_DOWN: i32 = 1 << 0;
/// `POPUP_XPGAIN_NO_REASON`.
pub const POPUP_XPGAIN_NO_REASON: i32 = 1 << 1;
/// `POPUP_XPGAIN_NO_STACK`.
pub const POPUP_XPGAIN_NO_STACK: i32 = 1 << 2;
/// `POPUP_XPGAIN_NO_XP_ADD_UP`.
pub const POPUP_XPGAIN_NO_XP_ADD_UP: i32 = 1 << 3;

/// `NUM_PM_STACK_ITEMS`.
const MAX_POPUPS: usize = 32;
/// Rows drawn by the `popupmessages` component (96 units / ~line height).
const VISIBLE_POPUPS: usize = 6;
/// Rows drawn by the `xpgain` component.
const VISIBLE_XP: usize = 4;
const TS_POPUP: f32 = 0.22;

/// `popupmessages` (`CG_setDefaultHudValues`).
const POPUPS_RECT: VRect = VRect::new(4.0, 245.0, 422.0, 96.0);
/// `pmitemsbig`.
const BIG_RECT: VRect = VRect::new(347.0, 292.0, 290.0, 57.0);
/// `xpgain`.
const XP_RECT: VRect = VRect::new(400.0, 235.0, 178.0, 53.0);

/// Extra stock art used by the popups, crosshair bar and damage feedback (loaded from the VFS
/// next to [`crate::ui::vfs_assets::UI_VFS_IMAGE_PATHS`]).
pub const EXTRA_HUD_IMAGES: &[&str] = &[
    "gfx/hud/pm_death_crack",
    "gfx/hud/pm_slime",
    "gfx/hud/pm_lava",
    "gfx/hud/pm_crush",
    "gfx/hud/pm_falldown",
    "gfx/hud/pm_shove",
    "gfx/hud/pm_radiogreendot",
    "gfx/limbo/pm_dynamite",
    "gfx/limbo/ic_battlesense",
    "gfx/limbo/ic_lightweap",
    "sprites/objective",
];

/// Feed timing (`hudComponent_t` `feedTime` / `feedStayTime` / `feedFadeTime`, ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FeedTiming {
    /// Minimum spacing between two items appearing.
    pub feed_ms: f64,
    /// Full-alpha time.
    pub stay_ms: f64,
    /// Fade-out time.
    pub fade_ms: f64,
}

impl FeedTiming {
    /// `CG_DrawPMItems` alpha for an item shown at `shown_ms` (`None` once expired).
    #[must_use]
    pub fn alpha(&self, shown_ms: f64, now_ms: f64) -> Option<f32> {
        let fade_start = shown_ms + self.feed_ms + self.stay_ms;
        if now_ms <= fade_start {
            return Some(1.0);
        }
        let t = (now_ms - fade_start) / self.fade_ms.max(1.0);
        (t < 1.0).then_some((1.0 - t) as f32)
    }
}

/// One shown feed item.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedItem<T> {
    /// Unique id (render cache key).
    pub id: u64,
    /// `cg.pmTime` when it appeared.
    pub shown_ms: f64,
    /// Payload.
    pub item: T,
}

/// Waiting + shown item lists (`cg_pmWaitingList` / `cg_pmOldList`, `CG_UpdatePMList`).
#[derive(Debug, Clone)]
pub struct Feed<T> {
    waiting: VecDeque<T>,
    shown: VecDeque<FeedItem<T>>,
    next_id: u64,
}

impl<T> Default for Feed<T> {
    fn default() -> Self {
        Self {
            waiting: VecDeque::new(),
            shown: VecDeque::new(),
            next_id: 0,
        }
    }
}

impl<T> Feed<T> {
    /// Queues an item (`CG_AddPMItemEx`); it appears now when nothing is waiting and the newest
    /// item is older than `feed_ms`.
    pub fn push(&mut self, item: T, now_ms: f64, timing: &FeedTiming) {
        self.waiting.push_back(item);
        self.update(now_ms, timing);
    }

    /// Promotes one waiting item per `feed_ms` and drops expired ones (oldest first).
    pub fn update(&mut self, now_ms: f64, timing: &FeedTiming) {
        let ready = self
            .shown
            .back()
            .is_none_or(|n| now_ms > n.shown_ms + timing.feed_ms);
        if ready && let Some(item) = self.waiting.pop_front() {
            self.next_id += 1;
            self.shown.push_back(FeedItem {
                id: self.next_id,
                shown_ms: now_ms,
                item,
            });
        }
        self.shown
            .retain(|i| timing.alpha(i.shown_ms, now_ms).is_some());
        while self.shown.len() > MAX_POPUPS {
            self.shown.pop_front();
        }
    }

    /// Shown items, oldest first.
    pub fn shown(&self) -> impl DoubleEndedIterator<Item = &FeedItem<T>> {
        self.shown.iter()
    }

    /// Number of items not yet shown.
    #[must_use]
    pub fn waiting_len(&self) -> usize {
        self.waiting.len()
    }

    /// Drops everything.
    pub fn clear(&mut self) {
        self.waiting.clear();
        self.shown.clear();
    }
}

/// Rendered popup line: `text [weapon icon] text2` with an optional leading type icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PopupLine {
    /// Leading `pmImages[type]` icon.
    pub icon: Option<String>,
    /// First text part.
    pub text: String,
    /// Weapon icon between the parts (`POPUP_WEAPON_ICON`).
    pub weapon_icon: Option<String>,
    /// Second text part.
    pub text2: String,
}

/// `CG_CheckPMItemFilter`.
#[must_use]
pub const fn kind_filtered(kind: PopupKind, filter: i32) -> bool {
    let bit = match kind {
        PopupKind::Connect => POPUP_FILTER_CONNECT,
        PopupKind::TeamJoin => POPUP_FILTER_TEAMJOIN,
        PopupKind::Mission => POPUP_FILTER_MISSION,
        PopupKind::Pickup => POPUP_FILTER_PICKUP,
        PopupKind::Death => POPUP_FILTER_DEATH,
        PopupKind::Message => POPUP_FILTER_ECHO,
        PopupKind::Announce => POPUP_FILTER_ANNOUNCE,
    };
    filter & bit != 0
}

/// `CG_CheckPMItemFilter(PM_DEATH)` + `CG_CheckPopupMessageObituaryFilter`.
#[must_use]
pub fn obituary_filtered(ob: &ObituaryInfo, filter: i32) -> bool {
    if kind_filtered(PopupKind::Death, filter) {
        return true;
    }
    let Some((attacker, _, attacker_team)) = &ob.attacker else {
        return false;
    };
    let local = ob.local_client;
    (filter & POPUP_FILTER_ENEMY != 0 && *attacker_team != ob.local_team)
        || (filter & POPUP_FILTER_OWN_TEAM != 0
            && *attacker_team == ob.local_team
            && *attacker != local)
        || (filter & POPUP_FILTER_SELF != 0 && (*attacker == local || ob.victim_client == local))
        || (filter & POPUP_FILTER_SUICIDE != 0 && *attacker == ob.victim_client)
}

/// `modTable[mod]` obituary strings: `(obituaryKillMessage1, obituaryKillMessage2,
/// obituarySelfKillMessage, obituaryNoAttackerMessage)` (`bg_misc.c`).
#[must_use]
pub const fn obituary_messages(
    m: MeansOfDeath,
) -> (
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
) {
    use MeansOfDeath as M;
    const KILLED: &str = "was killed by";
    const SELF: &str = "killed himself";
    match m {
        M::Machinegun => ("was perforated by", "'s crew-served MG", SELF, None),
        M::Browning => (
            "was perforated by",
            "'s tank-mounted browning 30cal",
            SELF,
            None,
        ),
        M::Mg42 => ("was perforated by", "'s tank-mounted MG 42", SELF, None),
        M::Grenade => (
            "was blasted by",
            "'s explosion",
            "knew how to initiate an explosion",
            Some("has been blasted away by an explosion"),
        ),
        M::Knife => ("was stabbed by", "'s knife", SELF, None),
        M::Luger | M::Silencer => (KILLED, "'s Luger 9mm", SELF, None),
        M::Colt | M::SilencedColt => (KILLED, "'s .45ACP 1911", SELF, None),
        M::Mp40 => (KILLED, "'s MP 40", SELF, None),
        M::Thompson => (KILLED, "'s Thompson", SELF, None),
        M::Sten => (KILLED, "'s Sten", SELF, None),
        M::Garand | M::Carbine => (KILLED, "'s Garand", SELF, None),
        M::Fg42 => (KILLED, "'s FG 42", SELF, None),
        M::Fg42Scope => ("was sniped by", "'s FG 42", SELF, None),
        M::Panzerfaust => (
            "was blasted by",
            "'s Panzerfaust",
            "vaporized himself",
            None,
        ),
        M::GrenadeLauncher | M::GrenadePineapple => (
            "was exploded by",
            "'s grenade",
            "dove on his own grenade",
            None,
        ),
        M::Flamethrower => ("was cooked by", "'s flamethrower", "played with fire", None),
        M::MapMortar => (
            KILLED,
            "",
            SELF,
            Some("had an appointment with the map mortar"),
        ),
        M::MapMortarSplash => (KILLED, "", SELF, Some("took a map mortar shell shower")),
        M::Dynamite => (
            "was blasted by",
            "'s dynamite",
            "dynamited himself to pieces",
            None,
        ),
        M::Airstrike => (
            "was blasted by",
            "'s support fire",
            "obliterated himself",
            None,
        ),
        M::Artillery => (
            "was shelled by",
            "'s artillery support",
            "fired-for-effect on himself",
            None,
        ),
        M::Water => (KILLED, "", SELF, Some("drowned")),
        M::Slime => (KILLED, "", SELF, Some("slagged")),
        M::Lava => (KILLED, "", SELF, Some("was incinerated")),
        M::Crush => (KILLED, "", SELF, Some("was crushed")),
        M::Telefrag | M::TargetLaser => (KILLED, "", SELF, Some("was killed")),
        M::Falling => (KILLED, "", SELF, Some("rediscovered gravity")),
        M::Suicide => (KILLED, "", "committed suicide", None),
        M::TriggerHurt => (KILLED, "", SELF, Some("was mortally wounded")),
        M::Explosive => (
            KILLED,
            "",
            "died in his own explosion",
            Some("was pulverized by an explosion"),
        ),
        M::Kar98 | M::K43 => (KILLED, "'s K43", SELF, None),
        M::Gpg40 | M::M7 => (
            KILLED,
            "'s rifle grenade",
            "ate his own rifle grenade",
            None,
        ),
        M::Landmine => (
            "failed to spot",
            "'s Landmine",
            "failed to spot his own landmine",
            None,
        ),
        M::Satchel => (
            "was blasted by",
            "'s Satchel Charge",
            "embraced his own satchel explosion",
            None,
        ),
        M::MobileMg42 => ("was mown down by", "'s Mobile MG 42", SELF, None),
        M::GarandScope => ("was silenced by", "'s Garand", SELF, None),
        M::K43Scope => ("was silenced by", "'s K43", SELF, None),
        M::CrushConstruction => (
            "got caught in",
            "'s construction madness",
            "engineered himself into oblivion",
            None,
        ),
        M::CrushConstructionDeath => (
            "got burried under",
            "'s rubble",
            "buried himself alive",
            None,
        ),
        M::CrushConstructionDeathNoAttacker => {
            (KILLED, "", SELF, Some("got buried under a pile of rubble"))
        }
        M::Mortar | M::Mortar2 => (
            "never saw",
            "'s mortar round coming",
            "never saw his own mortar round coming",
            None,
        ),
        M::AkimboColt | M::AkimboSilencedColt => (KILLED, "'s Akimbo .45ACP 1911s", SELF, None),
        M::AkimboLuger | M::AkimboSilencedLuger => (KILLED, "'s Akimbo Luger 9mms", SELF, None),
        M::SmokeGrenade => (
            "stood on",
            "'s airstrike marker",
            "danced on his airstrike marker",
            None,
        ),
        M::SwapPlaces => ("swapped places with", "", "swapped places with", None),
        M::Shove => ("was thrown to his doom by", "", SELF, None),
        M::KnifeKabar => ("was stabbed by", "", SELF, None),
        M::MobileBrowning => ("was mown down by", "'s Mobile Browning", SELF, None),
        M::Bazooka => ("was blasted by", "'s Bazooka", "vaporized himself", None),
        M::Backstab => ("was backstabbed by", "'s knife arts", SELF, None),
        M::Mp34 => (KILLED, "'s MP 34", SELF, None),
        M::ModUnknown
        | M::Kicked
        | M::Syringe
        | M::Ammo
        | M::SmokeBomb
        | M::SwitchTeam
        | M::Unknown(_) => (KILLED, "", SELF, None),
    }
}

/// `CG_GetObituaryIcon`: the `modTable[mod].weaponIcon` weapon's `_select` icon, or the
/// `pm_*` special for world deaths, falling back to `gfx/hud/pm_death`. ET:Legacy-only icons
/// degrade to their stock 2.60b silhouette via `stock_weapon_icon_fallback`.
#[must_use]
pub const fn obituary_icon(m: MeansOfDeath) -> &'static str {
    use MeansOfDeath as M;
    match m {
        M::Machinegun | M::Mg42 | M::MobileMg42 => "icons/iconw_mg42_1_select",
        M::Browning | M::MobileBrowning => "icons/iconw_browning_1_select",
        M::Knife => "icons/iconw_knife_1_select",
        M::KnifeKabar => "icons/iconw_knife_kbar_1_select",
        M::Luger => "icons/iconw_luger_1_select",
        M::AkimboLuger => "icons/iconw_akimbolugers_1_select",
        M::Silencer => "icons/iconw_silencedluger_1_select",
        M::AkimboSilencedLuger => "icons/iconw_silencedakimbolugers_1_select",
        M::Colt => "icons/iconw_colt_1_select",
        M::AkimboColt => "icons/iconw_akimbocolts_1_select",
        M::SilencedColt => "icons/iconw_silencedcolt_1_select",
        M::AkimboSilencedColt => "icons/iconw_silencedakimbocolts_1_select",
        M::Mp40 => "icons/iconw_mp40_1_select",
        M::Mp34 => "icons/iconw_mp34_1_select",
        M::Thompson => "icons/iconw_thompson_1_select",
        M::Sten => "icons/iconw_sten_1_select",
        M::Garand | M::Carbine | M::GarandScope => "icons/iconw_m1_garand_1_select",
        M::Fg42 | M::Fg42Scope => "icons/iconw_fg42_1_select",
        M::Panzerfaust => "icons/iconw_panzerfaust_1_select",
        M::Bazooka => "icons/iconw_bazooka_1_select",
        M::GrenadeLauncher => "icons/iconw_grenade_1_select",
        M::GrenadePineapple => "icons/iconw_pineapple_1_select",
        M::Flamethrower => "icons/iconw_flamethrower_1_select",
        M::Dynamite => "icons/iconw_dynamite_1_select",
        M::Airstrike | M::SmokeGrenade | M::SmokeBomb => "icons/iconw_smokegrenade_1_select",
        M::Artillery => "icons/iconw_binoculars_1_select",
        M::Kar98 => "icons/iconw_kar98_1_select",
        M::K43 | M::K43Scope => "icons/iconw_mauser_1_select",
        M::Gpg40 => "icons/iconw_kar98_gren_1_select",
        M::M7 => "icons/iconw_m1_garand_gren_1_select",
        M::Landmine => "icons/iconw_landmine_1_select",
        M::Satchel => "icons/iconw_satchel_1_select",
        M::Mortar => "icons/iconw_mortar_1_select",
        M::Mortar2 => "icons/iconw_mortar_ax_1_select",
        M::CrushConstruction | M::CrushConstructionDeath | M::CrushConstructionDeathNoAttacker => {
            "icons/iconw_pliers_1_select"
        }
        M::Slime => "gfx/hud/pm_slime",
        M::Lava => "gfx/hud/pm_lava",
        M::Crush => "gfx/hud/pm_crush",
        M::Falling => "gfx/hud/pm_falldown",
        M::Shove => "gfx/hud/pm_shove",
        _ => "gfx/hud/pm_death",
    }
}

/// `CG_Obituary` popup line for one `popupmessages` style (`None` = no popup, e.g.
/// `MOD_SWITCHTEAM`).
#[must_use]
pub fn obituary_line(ob: &ObituaryInfo, style: i32) -> Option<PopupLine> {
    let m = ob.means_of_death;
    if m == MeansOfDeath::SwitchTeam {
        return None;
    }
    let death_icon = if ob.headshot {
        "gfx/hud/pm_death_crack"
    } else {
        "gfx/hud/pm_death"
    };
    let (msg1, msg2, self_msg, no_attacker) = obituary_messages(m);
    let victim = format!("{}^7", ob.victim);
    let weapon_icons = style & POPUP_WEAPON_ICON != 0;
    let line = |text: String, weapon_icon: Option<&str>, text2: String| PopupLine {
        icon: (!weapon_icons).then(|| death_icon.to_owned()),
        text,
        weapon_icon: weapon_icon.map(str::to_owned),
        text2,
    };

    let single = match &ob.attacker {
        None => Some(no_attacker.unwrap_or("died")),
        Some((a, _, _)) if *a == ob.victim_client => Some(self_msg),
        Some(_) => None,
    };
    if let Some(msg) = single {
        return Some(if weapon_icons {
            line(victim, Some(obituary_icon(m)), String::new())
        } else {
            line(format!("^3{victim} ^3{msg}."), None, String::new())
        });
    }

    let (_, attacker_name, attacker_team) = ob.attacker.as_ref()?;
    let attacker = format!("{attacker_name}^7");
    let team_kill = *attacker_team == ob.victim_team;
    Some(if weapon_icons {
        let (left, right) = if style & POPUP_SWAP_VICTIM_KILLER != 0 {
            (victim, attacker)
        } else {
            (attacker, victim)
        };
        let color = if team_kill { "^1" } else { "" };
        line(
            format!("{color}{left}"),
            Some(obituary_icon(m)),
            format!("{color}{right}"),
        )
    } else if team_kill {
        line(
            format!("{victim}^1 {msg1}^7 "),
            None,
            format!("{attacker}^1{msg2}"),
        )
    } else {
        line(
            format!("{victim} {msg1} "),
            None,
            format!("{attacker}{msg2}"),
        )
    })
}

/// XP gain stack entry.
#[derive(Debug, Clone, PartialEq)]
pub struct XpItem {
    /// Accumulated XP.
    pub points: f32,
    /// Reason (empty with `POPUP_XPGAIN_NO_REASON`).
    pub reason: String,
    /// Merged count (`(xN)`).
    pub count: u32,
    /// Bumped on every merge (render cache key).
    pub revision: u32,
}

impl XpItem {
    /// `CG_DrawPMItemsXPGain` text.
    #[must_use]
    pub fn text(&self) -> String {
        let points = if self.points.fract().abs() < 1e-3 {
            format!("{:+.0}", self.points)
        } else {
            format!("{:+.1}", self.points)
        };
        let mut s = format!("{points} XP");
        if !self.reason.is_empty() {
            s.push(' ');
            s.push_str(&self.reason);
            if self.count > 1 {
                s.push_str(&format!(" (x{})", self.count));
            }
        }
        s
    }
}

/// `CG_AddPMItemXP`: merges into the newest item when its reason matches (always for
/// `constructing` / `repairing`), otherwise queues a new item.
pub fn add_xp_gain(
    feed: &mut Feed<XpItem>,
    gain: &XpGainRequest,
    style: i32,
    now_ms: f64,
    timing: &FeedTiming,
) {
    let reason = gain.reason.trim();
    let force =
        reason.eq_ignore_ascii_case("constructing") || reason.eq_ignore_ascii_case("repairing");
    if style & POPUP_XPGAIN_NO_STACK == 0 || force {
        let newest = feed
            .waiting
            .back_mut()
            .or_else(|| feed.shown.back_mut().map(|i| &mut i.item));
        if let Some(item) = newest
            && item.reason == reason
        {
            if style & POPUP_XPGAIN_NO_XP_ADD_UP == 0
                || force
                || (item.points - gain.points).abs() > f32::EPSILON
            {
                item.points += gain.points;
            }
            if !force {
                item.count += 1;
            }
            item.revision += 1;
            if let Some(shown) = feed.shown.back_mut()
                && feed.waiting.is_empty()
            {
                shown.shown_ms = now_ms;
            }
            return;
        }
    }
    let reason = if style & POPUP_XPGAIN_NO_REASON != 0 {
        String::new()
    } else {
        reason.to_owned()
    };
    feed.push(
        XpItem {
            points: gain.points,
            reason,
            count: 1,
            revision: 0,
        },
        now_ms,
        timing,
    );
}

/// Big popup lane (`cg_pmWaitingListBig`): one item at a time.
#[derive(Debug, Clone, Default)]
pub struct BigLane {
    queue: VecDeque<BigPopupRequest>,
    current: Option<FeedItem<BigPopupRequest>>,
    next_id: u64,
}

impl BigLane {
    /// `pmitemsbig` timing.
    pub const TIMING: FeedTiming = FeedTiming {
        feed_ms: 2500.0,
        stay_ms: 2000.0,
        fade_ms: 2500.0,
    };

    /// Queues a popup; returns its kind when it is shown immediately (play its sound).
    pub fn push(&mut self, req: BigPopupRequest, now_ms: f64) -> Option<BigPopupKind> {
        self.queue.push_back(req);
        self.update(now_ms)
    }

    /// Advances the lane; returns the kind of a newly shown popup (`CG_PMItemBigSound`).
    pub fn update(&mut self, now_ms: f64) -> Option<BigPopupKind> {
        let t = Self::TIMING;
        let advance = match &self.current {
            None => true,
            Some(cur) => {
                (!self.queue.is_empty() && now_ms > cur.shown_ms + t.feed_ms)
                    || t.alpha(cur.shown_ms, now_ms).is_none()
            }
        };
        if !advance {
            return None;
        }
        self.current = self.queue.pop_front().map(|item| {
            self.next_id += 1;
            FeedItem {
                id: self.next_id,
                shown_ms: now_ms,
                item,
            }
        });
        self.current.as_ref().map(|c| c.item.kind)
    }

    /// Shown popup.
    #[must_use]
    pub const fn current(&self) -> Option<&FeedItem<BigPopupRequest>> {
        self.current.as_ref()
    }
}

/// Popup stack state.
#[derive(Resource, Debug, Default)]
pub struct PopupState {
    /// `popupmessages`.
    pub stack: Feed<PopupLine>,
    /// `pmitemsbig`.
    pub big: BigLane,
    /// `xpgain`.
    pub xp: Feed<XpItem>,
}

#[derive(Component)]
struct PopupStackRoot;
#[derive(Component)]
struct BigPopupRoot;
#[derive(Component)]
struct XpGainRoot;

/// Popup messages, big popups and XP gains.
pub struct PopupsPlugin;

impl Plugin for PopupsPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            register_popup_cvars(&mut cvars);
        }
        app.init_resource::<PopupState>()
            .add_systems(
                Startup,
                spawn_popup_roots_system.after(crate::ui::hud::spawn_hud_system),
            )
            .add_systems(
                Update,
                (
                    load_extra_hud_images_system
                        .after(crate::ui::vfs_assets::load_ui_vfs_assets_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                    update_popups_system
                        .before(crate::ui::hud::layout_hud_system)
                        .before(crate::ui::vfs_assets::apply_vfs_image_slots_system),
                ),
            );
    }
}

/// `cg_popupFilter`, `cg_popupTime` / `StayTime` / `FadeTime`, `cg_popupBigFilter`,
/// `cg_popupXPGainFilter` and `cg_popupXPGain*Time` (ET:Legacy component styles exposed as
/// cvars; defaults from `CG_setDefaultHudValues`, plus `POPUP_WEAPON_ICON`).
pub fn register_popup_cvars(cvars: &mut CvarStore) {
    let reg = &mut cvars.0;
    let _ = reg.register_i32("cg_popupFilter", POPUP_WEAPON_ICON, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupTime", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupStayTime", 2000, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupFadeTime", 2500, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupBigFilter", 0, CvarFlags::ARCHIVE);
    let _ = reg.register_i32(
        "cg_popupXPGainFilter",
        POPUP_XPGAIN_SCROLL_DOWN,
        CvarFlags::ARCHIVE,
    );
    let _ = reg.register_i32("cg_popupXPGainTime", 200, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupXPGainStayTime", 1000, CvarFlags::ARCHIVE);
    let _ = reg.register_i32("cg_popupXPGainFadeTime", 250, CvarFlags::ARCHIVE);
}

fn timing(cvars: &CvarStore, feed: &str, stay: &str, fade: &str, d: [i32; 3]) -> FeedTiming {
    let get = |name: &str, default: i32| f64::from(cvars.0.get_i32(name).unwrap_or(default).max(0));
    FeedTiming {
        feed_ms: get(feed, d[0]),
        stay_ms: get(stay, d[1]),
        fade_ms: get(fade, d[2]),
    }
}

/// Loads [`EXTRA_HUD_IMAGES`] into [`UiVfsImages`] whenever the VFS is (re)mounted.
fn load_extra_hud_images_system(
    vfs: Option<Res<MapVfsResource>>,
    mut images: ResMut<Assets<Image>>,
    mut ui_images: ResMut<UiVfsImages>,
    mut loaded_from: Local<Option<usize>>,
) {
    let source = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    if source == *loaded_from {
        return;
    }
    *loaded_from = source;
    let Some(vfs) = vfs else {
        return;
    };
    // Shared cache: art other modules already loaded (`sprites/objective`) is not decoded twice.
    for path in EXTRA_HUD_IMAGES {
        let _ = ensure_ui_image(&vfs, path, &mut images, &mut ui_images);
    }
}

fn spawn_popup_roots_system(mut commands: Commands, root: Query<Entity, With<HudRoot>>) {
    let Ok(root) = root.single() else {
        return;
    };
    commands.entity(root).with_children(|hud| {
        for (rect, marker, name) in [
            (POPUPS_RECT, 0, "popupmessages"),
            (BIG_RECT, 1, "pmitemsbig"),
            (XP_RECT, 2, "xpgain"),
        ] {
            let mut e = hud.spawn((
                HudComponentTag::new(name, rect),
                HudAnchor::auto(rect),
                Node {
                    position_type: PositionType::Absolute,
                    flex_direction: FlexDirection::Column,
                    justify_content: JustifyContent::FlexEnd,
                    overflow: Overflow::clip(),
                    ..default()
                },
            ));
            match marker {
                0 => e.insert(PopupStackRoot),
                1 => e.insert(BigPopupRoot),
                _ => e.insert(XpGainRoot),
            };
        }
    });
}

#[derive(Default)]
struct PopupLaneCache {
    /// Ordered item keys (matching spawned child order) and quantized fade alpha (`0..=16`).
    entries: Vec<(u64, u8)>,
    scroll_down: bool,
}

impl PopupLaneCache {
    fn same_items(&self, next: &[(u64, u8)], scroll_down: bool) -> bool {
        self.scroll_down == scroll_down
            && self.entries.len() == next.len()
            && self
                .entries
                .iter()
                .zip(next.iter())
                .all(|((a, _), (b, _))| a == b)
    }
}

fn apply_popup_alpha_recursive(
    entity: Entity,
    alpha: f32,
    children_q: &Query<&Children>,
    visuals_q: &mut Query<(
        Option<&mut TextColor>,
        Option<&mut TextShadow>,
        Option<&mut ImageNode>,
    )>,
) {
    if let Ok((text_color, shadow, image)) = visuals_q.get_mut(entity) {
        if let Some(mut tc) = text_color {
            let next = tc.0.with_alpha(alpha);
            if tc.0 != next {
                tc.0 = next;
            }
        }
        if let Some(mut sh) = shadow {
            let next = sh.color.with_alpha(0.8 * alpha);
            if sh.color != next {
                sh.color = next;
            }
        }
        if let Some(mut img) = image {
            let next = img.color.with_alpha(alpha);
            if img.color != next {
                img.color = next;
            }
        }
    }
    if let Ok(children) = children_q.get(entity) {
        let list: &[Entity] = children;
        for &child in list {
            apply_popup_alpha_recursive(child, alpha, children_q, visuals_q);
        }
    }
}

/// Drains the bridge queues, applies filters and timing, plays big-popup sounds and rebuilds the
/// three popup components when their content changes (updating fade alpha in-place).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_popups_system(
    mut commands: Commands,
    time: Res<Time>,
    screen: Option<Res<State<UiScreen>>>,
    cvars: Res<CvarStore>,
    mut hud: ResMut<HudViewModel>,
    mut state: ResMut<PopupState>,
    mut sounds: MessageWriter<PlaySoundEvent>,
    mut stack_root: Query<(Entity, &mut Node), (With<PopupStackRoot>, Without<XpGainRoot>)>,
    big_root: Query<Entity, With<BigPopupRoot>>,
    mut xp_root: Query<(Entity, &mut Node), (With<XpGainRoot>, Without<PopupStackRoot>)>,
    children_q: Query<&Children>,
    mut visuals_q: Query<(
        Option<&mut TextColor>,
        Option<&mut TextShadow>,
        Option<&mut ImageNode>,
    )>,
    mut last: Local<[PopupLaneCache; 3]>,
) {
    if screen.is_some_and(|s| *s.get() != UiScreen::InGame) {
        return;
    }

    let has_incoming = !hud.feedback.popups.is_empty()
        || !hud.feedback.big_popups.is_empty()
        || !hud.feedback.xp_gains.is_empty();
    let has_active = !state.stack.shown.is_empty()
        || !state.stack.waiting.is_empty()
        || state.big.current.is_some()
        || !state.big.queue.is_empty()
        || !state.xp.shown.is_empty()
        || !state.xp.waiting.is_empty();
    let has_rendered = last.iter().any(|l| !l.entries.is_empty());
    if !has_incoming && !has_active && !has_rendered {
        return;
    }

    let now = time.elapsed_secs_f64() * 1000.0;
    let filter = cvars
        .0
        .get_i32("cg_popupFilter")
        .unwrap_or(POPUP_WEAPON_ICON);
    let big_filter = cvars.0.get_i32("cg_popupBigFilter").unwrap_or(0);
    let xp_style = cvars
        .0
        .get_i32("cg_popupXPGainFilter")
        .unwrap_or(POPUP_XPGAIN_SCROLL_DOWN);
    let pm_timing = timing(
        &cvars,
        "cg_popupTime",
        "cg_popupStayTime",
        "cg_popupFadeTime",
        [0, 2000, 2500],
    );
    let xp_timing = timing(
        &cvars,
        "cg_popupXPGainTime",
        "cg_popupXPGainStayTime",
        "cg_popupXPGainFadeTime",
        [200, 1000, 250],
    );

    let mut new_big = Vec::new();
    let state = &mut *state;
    if has_incoming {
        let fb = &mut hud.feedback;
        for req in fb.popups.drain(..) {
            let line = match req {
                PopupRequest::Message { kind, text } => {
                    (!kind_filtered(kind, filter)).then(|| PopupLine {
                        icon: Some(
                            match kind {
                                PopupKind::Connect => "gfx/hud/pm_radiogreendot",
                                PopupKind::Mission => "sprites/objective",
                                _ => "",
                            }
                            .to_owned(),
                        )
                        .filter(|s| !s.is_empty()),
                        text,
                        weapon_icon: None,
                        text2: String::new(),
                    })
                }
                PopupRequest::Obituary(ob) => {
                    if obituary_filtered(&ob, filter) {
                        None
                    } else {
                        obituary_line(&ob, filter)
                    }
                }
            };
            if let Some(line) = line {
                state.stack.push(line, now, &pm_timing);
            }
        }
        for req in fb.big_popups.drain(..) {
            let filtered = match req.kind {
                BigPopupKind::Rank => big_filter & POPUP_BIG_FILTER_RANK != 0,
                BigPopupKind::Skill => big_filter & POPUP_BIG_FILTER_SKILL != 0,
            };
            if !filtered {
                new_big.extend(state.big.push(req, now));
            }
        }
        for gain in fb.xp_gains.drain(..) {
            add_xp_gain(&mut state.xp, &gain, xp_style, now, &xp_timing);
        }
    }
    state.stack.update(now, &pm_timing);
    state.xp.update(now, &xp_timing);
    new_big.extend(state.big.update(now));
    for kind in new_big {
        sounds.write(PlaySoundEvent::Global {
            path: match kind {
                BigPopupKind::Rank => "sound/misc/rank_up.wav",
                BigPopupKind::Skill => "sound/misc/skill_up.wav",
            }
            .to_owned(),
            volume: 1.0,
            bus: AudioBus::Effects,
        });
    }

    let quant = |a: f32| (a * 16.0).round() as u8;
    let font_px = et_textscale_to_virtual_px(TS_POPUP);

    // `popupmessages`.
    if !state.stack.shown.is_empty() || !last[0].entries.is_empty() {
        let down = filter & POPUP_SCROLL_DOWN != 0;
        let mut rows: Vec<(&FeedItem<PopupLine>, f32)> = state
            .stack
            .shown()
            .rev()
            .filter_map(|i| pm_timing.alpha(i.shown_ms, now).map(|a| (i, a)))
            .take(VISIBLE_POPUPS)
            .collect();
        if !down {
            rows.reverse();
        }
        let sig: Vec<(u64, u8)> = rows.iter().map(|(i, a)| (i.id, quant(*a))).collect();
        if let Ok((entity, mut node)) = stack_root.single_mut()
            && (sig != last[0].entries || last[0].scroll_down != down)
        {
            let desired_justify = if down {
                JustifyContent::FlexStart
            } else {
                JustifyContent::FlexEnd
            };
            if node.justify_content != desired_justify {
                node.justify_content = desired_justify;
            }
            if last[0].same_items(&sig, down)
                && let Ok(children) = children_q.get(entity)
                && children.len() == rows.len()
            {
                let child_list: &[Entity] = children;
                for ((&child, &(_, old_q)), &(_, new_q)) in child_list
                    .iter()
                    .zip(last[0].entries.iter())
                    .zip(sig.iter())
                {
                    if old_q != new_q {
                        apply_popup_alpha_recursive(
                            child,
                            f32::from(new_q) / 16.0,
                            &children_q,
                            &mut visuals_q,
                        );
                    }
                }
            } else {
                if children_q.get(entity).is_ok() {
                    commands.entity(entity).despawn_related::<Children>();
                }
                if !rows.is_empty() {
                    commands.entity(entity).with_children(|parent| {
                        for (item, alpha) in &rows {
                            spawn_popup_row(parent, &item.item, *alpha, font_px);
                        }
                    });
                }
            }
            last[0].entries = sig;
            last[0].scroll_down = down;
        }
    }

    // `pmitemsbig`.
    if state.big.current.is_some() || !last[1].entries.is_empty() {
        let big = state
            .big
            .current()
            .and_then(|c| BigLane::TIMING.alpha(c.shown_ms, now).map(|a| (c, a)));
        let sig: Vec<(u64, u8)> = big.iter().map(|(c, a)| (c.id, quant(*a))).collect();
        if let Ok(entity) = big_root.single()
            && sig != last[1].entries
        {
            if last[1].same_items(&sig, false)
                && let Some(&(_, new_q)) = sig.first()
                && children_q.get(entity).is_ok()
            {
                apply_popup_alpha_recursive(
                    entity,
                    f32::from(new_q) / 16.0,
                    &children_q,
                    &mut visuals_q,
                );
            } else {
                if children_q.get(entity).is_ok() {
                    commands.entity(entity).despawn_related::<Children>();
                }
                if let Some((cur, alpha)) = big {
                    commands.entity(entity).with_children(|parent| {
                        parent
                            .spawn(Node {
                                align_items: AlignItems::Center,
                                column_gap: Val::Px(4.0),
                                ..default()
                            })
                            .with_children(|row| {
                                let mut icon = row.spawn((
                                    Node::default(),
                                    HudSized { w: 48.0, h: 48.0 },
                                    vfs_image_bundle(cur.item.icon.clone()),
                                ));
                                icon.insert(ImageNode {
                                    color: Color::srgba(1.0, 1.0, 1.0, alpha),
                                    image_mode: NodeImageMode::Stretch,
                                    ..default()
                                });
                                spawn_quake_text(row, &cur.item.text, font_px, alpha);
                            });
                    });
                }
            }
            last[1].entries = sig;
        }
    }

    // `xpgain`.
    if !state.xp.shown.is_empty() || !last[2].entries.is_empty() {
        let down = xp_style & POPUP_XPGAIN_SCROLL_DOWN != 0;
        let mut rows: Vec<(&FeedItem<XpItem>, f32)> = state
            .xp
            .shown()
            .rev()
            .filter_map(|i| xp_timing.alpha(i.shown_ms, now).map(|a| (i, a)))
            .take(VISIBLE_XP)
            .collect();
        if !down {
            rows.reverse();
        }
        let sig: Vec<(u64, u8)> = rows
            .iter()
            .map(|(i, a)| ((i.id << 16) | u64::from(i.item.revision), quant(*a)))
            .collect();
        if let Ok((entity, mut node)) = xp_root.single_mut()
            && (sig != last[2].entries || last[2].scroll_down != down)
        {
            let desired_justify = if down {
                JustifyContent::FlexStart
            } else {
                JustifyContent::FlexEnd
            };
            if node.justify_content != desired_justify {
                node.justify_content = desired_justify;
            }
            if last[2].same_items(&sig, down)
                && let Ok(children) = children_q.get(entity)
                && children.len() == rows.len()
            {
                let child_list: &[Entity] = children;
                for ((&child, &(_, old_q)), &(_, new_q)) in child_list
                    .iter()
                    .zip(last[2].entries.iter())
                    .zip(sig.iter())
                {
                    if old_q != new_q {
                        apply_popup_alpha_recursive(
                            child,
                            f32::from(new_q) / 16.0,
                            &children_q,
                            &mut visuals_q,
                        );
                    }
                }
            } else {
                if children_q.get(entity).is_ok() {
                    commands.entity(entity).despawn_related::<Children>();
                }
                if !rows.is_empty() {
                    commands.entity(entity).with_children(|parent| {
                        for (item, alpha) in &rows {
                            spawn_quake_text(
                                parent,
                                &format!("^7{}", item.item.text()),
                                font_px,
                                *alpha,
                            );
                        }
                    });
                }
            }
            last[2].entries = sig;
            last[2].scroll_down = down;
        }
    }
}

fn spawn_popup_row(
    parent: &mut ChildSpawnerCommands<'_>,
    line: &PopupLine,
    alpha: f32,
    font_px: f32,
) {
    let tint = Color::srgba(1.0, 1.0, 1.0, alpha);
    let icon_node = |path: &str, w: f32| {
        (
            Node::default(),
            HudSized {
                w,
                h: font_px * 1.2,
            },
            vfs_image_bundle(path.to_owned()),
        )
    };
    parent
        .spawn(Node {
            align_items: AlignItems::Center,
            column_gap: Val::Px(3.0),
            ..default()
        })
        .with_children(|row| {
            if let Some(icon) = &line.icon {
                row.spawn(icon_node(icon, font_px * 1.2)).insert(ImageNode {
                    color: tint,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                });
            }
            spawn_quake_text(row, &line.text, font_px, alpha);
            if let Some(icon) = &line.weapon_icon {
                let w = if icon.starts_with("icons/iconw_") {
                    font_px * 2.4
                } else {
                    font_px * 1.2
                };
                row.spawn(icon_node(icon, w)).insert(ImageNode {
                    color: tint,
                    image_mode: NodeImageMode::Stretch,
                    ..default()
                });
            }
            if !line.text2.is_empty() {
                spawn_quake_text(row, &line.text2, font_px, alpha);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::state::Team;

    fn ob(m: MeansOfDeath, attacker: Option<(i32, &str, Team)>) -> ObituaryInfo {
        ObituaryInfo {
            means_of_death: m,
            victim_client: 2,
            victim: "Vic".to_owned(),
            victim_team: Team::Allies,
            attacker: attacker.map(|(c, n, t)| (c, n.to_owned(), t)),
            headshot: false,
            local_client: 1,
            local_team: Team::Axis,
        }
    }

    #[test]
    fn obituary_sentences_follow_mod_table() {
        let kill = obituary_line(&ob(MeansOfDeath::Mp40, Some((1, "Att", Team::Axis))), 0).unwrap();
        assert_eq!(kill.text, "Vic^7 was killed by ");
        assert_eq!(kill.text2, "Att^7's MP 40");
        assert_eq!(kill.icon.as_deref(), Some("gfx/hud/pm_death"));

        let tk = obituary_line(
            &ob(MeansOfDeath::Thompson, Some((3, "Mate", Team::Allies))),
            0,
        )
        .unwrap();
        assert_eq!(tk.text, "Vic^7^1 was killed by^7 ");
        assert_eq!(tk.text2, "Mate^7^1's Thompson");

        let fall = obituary_line(&ob(MeansOfDeath::Falling, None), 0).unwrap();
        assert_eq!(fall.text, "^3Vic^7 ^3rediscovered gravity.");
        let suicide = obituary_line(
            &ob(MeansOfDeath::Panzerfaust, Some((2, "Vic", Team::Allies))),
            0,
        )
        .unwrap();
        assert_eq!(suicide.text, "^3Vic^7 ^3vaporized himself.");
        assert!(obituary_line(&ob(MeansOfDeath::SwitchTeam, None), 0).is_none());
        let mut head = ob(MeansOfDeath::Luger, Some((1, "Att", Team::Axis)));
        head.headshot = true;
        assert_eq!(
            obituary_line(&head, 0).unwrap().icon.as_deref(),
            Some("gfx/hud/pm_death_crack")
        );
    }

    #[test]
    fn weapon_icon_style_shows_killer_icon_victim() {
        let o = ob(MeansOfDeath::K43Scope, Some((1, "Att", Team::Axis)));
        let line = obituary_line(&o, POPUP_WEAPON_ICON).unwrap();
        assert_eq!(line.text, "Att^7");
        assert_eq!(
            line.weapon_icon.as_deref(),
            Some("icons/iconw_mauser_1_select")
        );
        assert_eq!(line.text2, "Vic^7");
        assert!(line.icon.is_none());
        let swapped = obituary_line(&o, POPUP_WEAPON_ICON | POPUP_SWAP_VICTIM_KILLER).unwrap();
        assert_eq!(
            (swapped.text.as_str(), swapped.text2.as_str()),
            ("Vic^7", "Att^7")
        );
        assert_eq!(
            obituary_icon(MeansOfDeath::Mp40),
            "icons/iconw_mp40_1_select"
        );
        assert_eq!(obituary_icon(MeansOfDeath::Lava), "gfx/hud/pm_lava");
        assert_eq!(obituary_icon(MeansOfDeath::Telefrag), "gfx/hud/pm_death");
    }

    #[test]
    fn filters_drop_deaths_but_keep_cpm() {
        let o = ob(MeansOfDeath::Mp40, Some((1, "Att", Team::Axis)));
        assert!(obituary_filtered(&o, POPUP_FILTER_DEATH));
        assert!(!kind_filtered(PopupKind::Message, POPUP_FILTER_DEATH));
        assert!(kind_filtered(PopupKind::Message, POPUP_FILTER_ECHO));
        assert!(kind_filtered(PopupKind::Connect, POPUP_FILTER_CONNECT));
        // Attacker is the local player (axis = own team).
        assert!(obituary_filtered(&o, POPUP_FILTER_SELF));
        assert!(!obituary_filtered(&o, POPUP_FILTER_ENEMY));
        assert!(!obituary_filtered(&o, POPUP_FILTER_OWN_TEAM));
        let enemy = ob(MeansOfDeath::Mp40, Some((5, "Foe", Team::Allies)));
        assert!(obituary_filtered(&enemy, POPUP_FILTER_ENEMY));
        let suicide = ob(MeansOfDeath::Dynamite, Some((2, "Vic", Team::Allies)));
        assert!(obituary_filtered(&suicide, POPUP_FILTER_SUICIDE));
        assert!(!obituary_filtered(
            &ob(MeansOfDeath::Falling, None),
            POPUP_FILTER_ENEMY
        ));
    }

    #[test]
    fn popup_stack_stays_then_fades_then_expires() {
        let t = FeedTiming {
            feed_ms: 0.0,
            stay_ms: 2000.0,
            fade_ms: 2500.0,
        };
        assert_eq!(t.alpha(0.0, 1000.0), Some(1.0));
        assert!((t.alpha(0.0, 3250.0).unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(t.alpha(0.0, 4600.0), None);

        let mut feed = Feed::default();
        feed.push("a", 0.0, &t);
        feed.push("b", 0.0, &t);
        // One item appears per update (`cg.pmTime > t`).
        assert_eq!(feed.shown().count(), 1);
        feed.update(10.0, &t);
        assert_eq!(feed.shown().count(), 2);
        feed.update(4505.0, &t);
        assert_eq!(feed.shown().count(), 1);
        feed.update(9000.0, &t);
        assert_eq!(feed.shown().count(), 0);

        let spaced = FeedTiming {
            feed_ms: 200.0,
            ..t
        };
        let mut feed = Feed::default();
        feed.push(1, 0.0, &spaced);
        feed.push(2, 50.0, &spaced);
        assert_eq!(feed.waiting_len(), 1);
        feed.update(201.0, &spaced);
        assert_eq!(feed.waiting_len(), 0);
    }

    #[test]
    fn xp_gains_merge_by_reason() {
        let t = FeedTiming {
            feed_ms: 200.0,
            stay_ms: 1000.0,
            fade_ms: 250.0,
        };
        let gain = |p: f32, r: &str| XpGainRequest {
            skill: 0,
            points: p,
            reason: r.to_owned(),
        };
        let mut feed = Feed::default();
        add_xp_gain(&mut feed, &gain(3.0, "kill"), 0, 0.0, &t);
        add_xp_gain(&mut feed, &gain(3.0, "kill"), 0, 100.0, &t);
        let items: Vec<_> = feed.shown().collect();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].item.text(), "+6 XP kill (x2)");
        add_xp_gain(&mut feed, &gain(1.5, "revive"), 0, 150.0, &t);
        assert_eq!(feed.waiting_len(), 1);

        // No add-up keeps equal amounts, no-stack always queues, no-reason drops the text.
        let mut feed = Feed::default();
        add_xp_gain(
            &mut feed,
            &gain(3.0, "kill"),
            POPUP_XPGAIN_NO_XP_ADD_UP,
            0.0,
            &t,
        );
        add_xp_gain(
            &mut feed,
            &gain(3.0, "kill"),
            POPUP_XPGAIN_NO_XP_ADD_UP,
            1.0,
            &t,
        );
        assert_eq!(feed.shown().next().unwrap().item.text(), "+3 XP kill (x2)");
        let mut feed = Feed::default();
        add_xp_gain(
            &mut feed,
            &gain(-1.0, "tk"),
            POPUP_XPGAIN_NO_STACK | POPUP_XPGAIN_NO_REASON,
            0.0,
            &t,
        );
        add_xp_gain(
            &mut feed,
            &gain(-1.0, "tk"),
            POPUP_XPGAIN_NO_STACK | POPUP_XPGAIN_NO_REASON,
            1.0,
            &t,
        );
        assert_eq!(feed.shown().next().unwrap().item.text(), "-1 XP");
        assert_eq!(feed.waiting_len(), 1);
        // Constructing always stacks without a multiplier.
        let mut feed = Feed::default();
        add_xp_gain(
            &mut feed,
            &gain(0.5, "constructing"),
            POPUP_XPGAIN_NO_STACK,
            0.0,
            &t,
        );
        add_xp_gain(
            &mut feed,
            &gain(0.5, "constructing"),
            POPUP_XPGAIN_NO_STACK,
            1.0,
            &t,
        );
        assert_eq!(
            feed.shown().next().unwrap().item.text(),
            "+1 XP constructing"
        );
    }

    #[test]
    fn big_popups_show_one_at_a_time_with_sound() {
        let req = |kind| BigPopupRequest {
            kind,
            text: "Promoted".to_owned(),
            icon: String::new(),
        };
        let mut lane = BigLane::default();
        assert_eq!(
            lane.push(req(BigPopupKind::Rank), 0.0),
            Some(BigPopupKind::Rank)
        );
        assert_eq!(lane.push(req(BigPopupKind::Skill), 10.0), None);
        assert_eq!(lane.update(2000.0), None);
        assert_eq!(lane.update(2600.0), Some(BigPopupKind::Skill));
        assert_eq!(lane.update(2600.0 + 7001.0), None);
        assert!(lane.current().is_none());
    }
}
