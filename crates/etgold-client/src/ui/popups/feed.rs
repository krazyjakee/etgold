//! Popup feed model: timed message queues, obituary text / icon selection and XP-gain stacking
//! (`cg_popupmessages.c`).

use super::*;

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
    pub(super) waiting: VecDeque<T>,
    pub(super) shown: VecDeque<FeedItem<T>>,
    pub(super) next_id: u64,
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
    #[cfg(test)]
    #[must_use]
    pub fn waiting_len(&self) -> usize {
        self.waiting.len()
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
    pub(super) queue: VecDeque<BigPopupRequest>,
    pub(super) current: Option<FeedItem<BigPopupRequest>>,
    pub(super) next_id: u64,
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
