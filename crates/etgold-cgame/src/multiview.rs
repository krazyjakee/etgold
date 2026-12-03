//! Multiview (ET:Legacy `cg_multiview.c` / `g_multiview.c`, `FEATURE_MULTIVIEW`).
//!
//! The server merges the snapshots of every player a spectator added with `mvadd` / `mvall`
//! (`SVF_PORTAL` cameras), publishes the merged client bitmask in
//! `ps.powerups[PW_MVCLIENTLIST]` and packs per-client HUD data (health, ammo, charge, ...)
//! into the spare `ps.ammo[]` / `ps.ammoclip[]` slots (`G_smvRunCamera`). This module holds the
//! pure client side: window bookkeeping (`CG_mvCreate` / `CG_mvFree` / `CG_mvProcessClientList`),
//! the `mv*` command texts, the packed-data decoder (`CG_mvUpdateClientInfo`), the window
//! layout math, and the `CS_MODINFO` `MV` / `CS_PLAYERS` `sc` (shoutcaster) flags.

use std::collections::{BTreeMap, BTreeSet};

use etgold_cvar::{InfoString, strip_colors};
use etgold_net::PlayerState;
use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::bg_public::{EF_CROUCHING, EF_ZOOMING};
use crate::objectives::{CS_MODINFO, PlayerInfo, configstring_to_client_num};

/// `PW_MVCLIENTLIST`: powerup slot carrying the merged-client bitmask.
pub const PW_MVCLIENTLIST: usize = 15;
/// `MAX_MVCLIENTS`: only client ids `0..32` fit the bitmask / packed ammo slots.
pub const MAX_MVCLIENTS: usize = 32;
/// `MULTIVIEW_MAXVIEWS`: server-side view slots per spectator.
pub const MULTIVIEW_MAXVIEWS: usize = 16;
/// Window open / close zoom duration (`w->targetTime = 100`).
pub const MV_WINDOW_ANIM_MS: i64 = 100;
/// `MAX_WEAPONS`.
const MAX_WEAPONS: usize = 64;
/// `DEFAULT_VIEWHEIGHT`.
pub const DEFAULT_VIEWHEIGHT: f32 = 40.0;
/// `CROUCH_VIEWHEIGHT`.
pub const CROUCH_VIEWHEIGHT: f32 = 16.0;
/// Mounted-gun FOV (`fCrewgun ? 55`).
pub const MV_CREWGUN_FOV: f32 = 55.0;
/// Picture-in-picture window size (`w->w = 128`, `w->h = 96`, 640x480 virtual units).
pub const MV_PIP_WIDTH: f32 = 128.0;
/// See [`MV_PIP_WIDTH`].
pub const MV_PIP_HEIGHT: f32 = 96.0;
/// PIP windows per row in [`pip_rect`].
pub const MV_PIP_COLUMNS: usize = 4;
/// Gap between tiled PIP windows.
pub const MV_PIP_GAP: f32 = 4.0;
/// Top of the lowest PIP row (above the chat area).
pub const MV_PIP_BASE_Y: f32 = 300.0;

/// Server / player flags relevant to multiview and shoutcasting, decoded from configstrings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CastInfo {
    /// `cgs.mvAllowed` (`CS_MODINFO` `MV`, the server's `g_multiview`).
    pub mv_allowed: bool,
    /// Clients with `clientinfo.shoutcaster` set (`CS_PLAYERS` `sc`).
    pub shoutcasters: BTreeSet<i32>,
}

impl CastInfo {
    /// Applies a configstring update (`CG_ParseModInfo`, `CG_NewClientInfo` `sc`).
    pub fn apply_configstring(&mut self, index: u16, value: &str) {
        if index == CS_MODINFO {
            let info = InfoString::parse(value);
            self.mv_allowed = info
                .get("MV")
                .and_then(|v| v.trim().parse::<i32>().ok())
                .is_some_and(|v| v != 0);
        } else if let Some(client) = configstring_to_client_num(index) {
            let info = InfoString::parse(value);
            let sc = info
                .get("sc")
                .and_then(|v| v.trim().parse::<i32>().ok())
                .unwrap_or(0);
            if sc > 0 && !value.trim().is_empty() {
                self.shoutcasters.insert(client);
            } else {
                self.shoutcasters.remove(&client);
            }
        }
    }

    /// `cgs.clientinfo[client].shoutcaster`.
    #[must_use]
    pub fn is_shoutcaster(&self, client: i32) -> bool {
        self.shoutcasters.contains(&client)
    }
}

/// `ps.powerups[PW_MVCLIENTLIST]` of the current snapshot.
#[must_use]
pub fn mv_client_list(ps: &PlayerState) -> u32 {
    ps.powerups.get(PW_MVCLIENTLIST).copied().unwrap_or(0) as u32
}

/// Per merged client HUD data unpacked from the viewer's playerstate (`CG_mvUpdateClientInfo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MvClientInfo {
    /// Health (`0..=255`).
    pub health: i32,
    /// Work progress on the current item in percent, `-1` when idle.
    pub hint_time: i32,
    /// Weapon heat in percent.
    pub weap_heat: i32,
    /// Reserve ammo of the held weapon.
    pub ammo: i32,
    /// Simplified weapon state (`WSTATE_IDLE/SWITCH/FIRE/RELOAD` = `0..=3`).
    pub weapon_state: i32,
    /// Using a mounted gun.
    pub crewgun: bool,
    /// Collapsed cursor hint (`BG_simpleHintsCollapse`).
    pub cursor_hint: i32,
    /// Ammo in the clip of the held weapon.
    pub ammoclip: i32,
    /// Class weapon charge in percent, `-1` when full.
    pub charge_time: i32,
    /// Stamina in percent, `-1` when full.
    pub sprint_time: i32,
}

/// `WSTATE_FIRE`.
pub const MV_WSTATE_FIRE: i32 = 2;

fn percent_or_idle(raw: i32, max: f32) -> i32 {
    if raw == 0 {
        -1
    } else {
        (100.0 * (raw - 1) as f32 / max) as i32
    }
}

impl MvClientInfo {
    /// Decodes merged client `pid` from the viewer's playerstate (`None` past `MAX_MVCLIENTS`).
    #[must_use]
    pub fn decode(ps: &PlayerState, pid: i32) -> Option<Self> {
        let pid = usize::try_from(pid).ok().filter(|&p| p < MAX_MVCLIENTS)?;
        let id = MAX_WEAPONS - 1 - pid * 2;
        let a0 = i32::from(ps.ammo[id] as u16);
        let a1 = i32::from(ps.ammo[id - 1] as u16);
        let c1 = i32::from(ps.ammoclip[id - 1] as u16);
        let health = a0 & 0xFF;
        Some(Self {
            health,
            hint_time: percent_or_idle((a0 >> 8) & 0x0F, 15.0),
            weap_heat: (100.0 * ((a0 >> 12) & 0x0F) as f32 / 15.0) as i32,
            ammo: a1 & 0x3FF,
            weapon_state: if health == 0 { 0 } else { (a1 >> 11) & 0x03 },
            crewgun: (a1 >> 13) & 0x01 != 0,
            cursor_hint: (a1 >> 14) & 0x03,
            ammoclip: c1 & 0x1FF,
            charge_time: percent_or_idle((c1 >> 9) & 0x0F, 15.0),
            sprint_time: percent_or_idle((c1 >> 13) & 0x07, 7.0),
        })
    }
}

/// Window zoom phase (`WSTATE_START` / `WSTATE_COMPLETE` / `WSTATE_SHUTDOWN`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MvWindowPhase {
    /// Zooming in.
    Opening,
    /// Fully open.
    Open,
    /// Zooming out; removed when the animation ends.
    Closing,
}

/// One multiview window (`cg_window_t` with `WFX_MULTIVIEW`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MvWindow {
    /// Viewed client (`mvInfo & MV_PID`).
    pub pid: i32,
    /// Zoom phase.
    pub phase: MvWindowPhase,
    /// Time the phase started (ms, real time).
    pub phase_start_ms: i64,
}

impl MvWindow {
    fn new(pid: i32, phase: MvWindowPhase, now_ms: i64) -> Self {
        Self {
            pid,
            phase,
            phase_start_ms: now_ms,
        }
    }
}

/// Rectangle in 640x480 virtual units (top-left origin).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MvRect {
    /// Left.
    pub x: f32,
    /// Top.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

/// A window to draw this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MvWindowLayout {
    /// Viewed client.
    pub pid: i32,
    /// Animated rectangle (virtual units).
    pub rect: MvRect,
    /// Zoom scale (`s`, `0..=1`).
    pub scale: f32,
    /// The main (full-screen) view.
    pub main: bool,
    /// `cg.mvCurrentActive` (selected window).
    pub active: bool,
    /// Phase.
    pub phase: MvWindowPhase,
}

/// Full-screen main view (`w = Ccg_WideX(SCREEN_WIDTH)`, `h = SCREEN_HEIGHT`).
#[must_use]
pub fn main_rect(virtual_width: f32) -> MvRect {
    MvRect {
        x: 0.0,
        y: 0.0,
        w: virtual_width.max(640.0),
        h: 480.0,
    }
}

/// Tiled picture-in-picture slot: rows of [`MV_PIP_COLUMNS`] 128x96 windows growing upward
/// from `y = 300` (ET:Legacy cascades them at `30 + 12 * pID, 300 + 5 * pID`, which overlaps).
#[must_use]
pub fn pip_rect(slot: usize) -> MvRect {
    let col = (slot % MV_PIP_COLUMNS) as f32;
    let row = (slot / MV_PIP_COLUMNS) as f32;
    MvRect {
        x: MV_PIP_GAP + col * (MV_PIP_WIDTH + MV_PIP_GAP),
        y: MV_PIP_BASE_Y - row * (MV_PIP_HEIGHT + MV_PIP_GAP),
        w: MV_PIP_WIDTH,
        h: MV_PIP_HEIGHT,
    }
}

/// Zoom-in / zoom-out animation of `CG_mvDraw`; returns the rectangle and its scale.
#[must_use]
pub fn animate_rect(rect: MvRect, phase: MvWindowPhase, elapsed_ms: i64) -> (MvRect, f32) {
    let t = (elapsed_ms.max(0) as f32 / MV_WINDOW_ANIM_MS as f32).min(1.0);
    let s = match phase {
        MvWindowPhase::Open => return (rect, 1.0),
        MvWindowPhase::Opening => t,
        MvWindowPhase::Closing => 1.0 - t,
    };
    (
        MvRect {
            x: rect.x + rect.w * 0.5 * (1.0 - s),
            y: rect.y + rect.h * 0.5 * (1.0 - s),
            w: rect.w * s,
            h: rect.h * s,
        },
        s,
    )
}

/// Horizontal FOV of a window (`CG_mvDraw`): binocular zoom while zooming alive, `55` on a
/// mounted gun, else `cg_fov`.
#[must_use]
pub fn mv_fov_x(e_flags: i32, info: &MvClientInfo, cg_fov: f32, binoc_zoom: f32) -> f32 {
    if info.health > 0 && e_flags & EF_ZOOMING != 0 {
        binoc_zoom
    } else if info.crewgun {
        MV_CREWGUN_FOV
    } else {
        cg_fov
    }
}

/// Vertical FOV (degrees) for a `width x height` window (`refdef.fov_y`).
#[must_use]
pub fn mv_fov_y(fov_x: f32, width: f32, height: f32) -> f32 {
    let x = width / (fov_x.to_radians() * 0.5).tan();
    (height.atan2(x) * 2.0).to_degrees()
}

/// Eye position of a merged player entity (`lerpOrigin` + crouch / stand view height).
#[must_use]
pub fn mv_view_origin(origin: Vec3, e_flags: i32) -> Vec3 {
    let h = if e_flags & EF_CROUCHING != 0 {
        CROUCH_VIEWHEIGHT
    } else {
        DEFAULT_VIEWHEIGHT
    };
    origin + Vec3::Z * h
}

/// `CG_findClientNum`: a slot number, or a case-insensitive color-stripped name.
#[must_use]
pub fn find_client_num(players: &BTreeMap<i32, PlayerInfo>, arg: &str) -> Option<i32> {
    let arg = arg.trim();
    if arg.is_empty() {
        return None;
    }
    if arg.bytes().all(|b| b.is_ascii_digit())
        && let Ok(id) = arg.parse::<i32>()
        && players.contains_key(&id)
    {
        return Some(id);
    }
    let wanted = strip_colors(arg);
    players
        .values()
        .find(|p| strip_colors(&p.name).eq_ignore_ascii_case(&wanted))
        .map(|p| p.client_num)
}

/// Client-side multiview window state (`cg.mvClientList`, `cg.mvCurrentMainview`, ...).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MultiviewState {
    /// Last processed `PW_MVCLIENTLIST`.
    pub client_list: u32,
    /// Main (full-screen) window.
    pub main: Option<MvWindow>,
    /// Picture-in-picture windows, in slot order.
    pub pips: Vec<MvWindow>,
    /// Selected window's client (`cg.mvCurrentActive`).
    pub active: Option<i32>,
}

impl MultiviewState {
    /// Merged client ids (ascending).
    pub fn merged_clients(&self) -> impl Iterator<Item = i32> + '_ {
        (0..MAX_MVCLIENTS as i32).filter(|&i| self.client_list & (1 << i) != 0)
    }

    /// `cg.mvTotalClients`.
    #[must_use]
    pub fn total_clients(&self) -> usize {
        self.client_list.count_ones() as usize
    }

    /// `CG_mvMergedClientLocate`.
    #[must_use]
    pub fn is_merged(&self, pid: i32) -> bool {
        (0..MAX_MVCLIENTS as i32).contains(&pid) && self.client_list & (1 << pid) != 0
    }

    /// Multiview is showing anything.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.main.is_some() || self.total_clients() > 0
    }

    /// Main view client while open (`cg.mvCurrentMainview`).
    #[must_use]
    pub fn main_pid(&self) -> Option<i32> {
        self.main.map(|w| w.pid)
    }

    /// `CG_mvClientLocate`.
    #[must_use]
    pub fn window(&self, pid: i32) -> Option<&MvWindow> {
        self.main
            .iter()
            .chain(self.pips.iter())
            .find(|w| w.pid == pid)
    }

    fn active_pip_index(&self) -> Option<usize> {
        let active = self.active?;
        self.pips
            .iter()
            .position(|w| w.pid == active && w.phase != MvWindowPhase::Closing)
    }

    /// `CG_mvCreate`: the first window becomes the main view, later ones PIPs.
    pub fn create(&mut self, pid: i32, now_ms: i64) {
        if self.window(pid).is_some() {
            return;
        }
        if self.main.is_none() {
            self.main = Some(MvWindow::new(pid, MvWindowPhase::Open, now_ms));
        } else if self.pips.len() + 1 < MULTIVIEW_MAXVIEWS {
            self.pips
                .push(MvWindow::new(pid, MvWindowPhase::Opening, now_ms));
        } else {
            return;
        }
        self.active = Some(pid);
    }

    /// `CG_mvFree`: starts the zoom-out of `pid`'s window.
    pub fn free(&mut self, pid: i32, now_ms: i64) {
        for w in self.main.iter_mut().chain(self.pips.iter_mut()) {
            if w.pid == pid && w.phase != MvWindowPhase::Closing {
                *w = MvWindow::new(pid, MvWindowPhase::Closing, now_ms);
            }
        }
    }

    /// `CG_mvProcessClientList`: opens / closes windows for a new `PW_MVCLIENTLIST`.
    /// `auto_windows` additionally opens up to that many PIP windows for newly merged clients
    /// (`0` = ET:Legacy behaviour: only the main view opens automatically).
    pub fn process_client_list(&mut self, list: u32, now_ms: i64, auto_windows: usize) {
        if list == self.client_list {
            return;
        }
        for i in 0..MAX_MVCLIENTS as i32 {
            let bit = 1u32 << i;
            if self.client_list & bit == list & bit {
                continue;
            }
            if list & bit == 0 {
                self.free(i, now_ms);
            } else if self.main.is_none()
                || self
                    .pips
                    .iter()
                    .filter(|w| w.phase != MvWindowPhase::Closing)
                    .count()
                    < auto_windows
            {
                self.create(i, now_ms);
            }
        }
        self.client_list = list;
    }

    /// Advances the zoom animations; finished closes are removed and a closed main view is
    /// replaced by another merged client (`CG_mvFindNonMainview`).
    pub fn tick(&mut self, now_ms: i64) {
        let done = |w: &MvWindow| now_ms - w.phase_start_ms >= MV_WINDOW_ANIM_MS;
        for w in &mut self.pips {
            if w.phase == MvWindowPhase::Opening && done(&*w) {
                w.phase = MvWindowPhase::Open;
            }
        }
        let before = self.pips.len();
        let active = self.active;
        self.pips
            .retain(|w| !(w.phase == MvWindowPhase::Closing && done(w)));
        if before != self.pips.len() && active.is_some_and(|a| self.window(a).is_none()) {
            self.active = self.main_pid();
        }

        let Some(main) = self.main else {
            return;
        };
        match main.phase {
            MvWindowPhase::Opening if done(&main) => {
                self.main = Some(MvWindow {
                    phase: MvWindowPhase::Open,
                    ..main
                });
            }
            MvWindowPhase::Closing if done(&main) => {
                let unwindowed = self
                    .merged_clients()
                    .find(|&pid| pid != main.pid && self.window(pid).is_none());
                let replacement = unwindowed.or_else(|| {
                    let idx = self
                        .pips
                        .iter()
                        .position(|w| w.phase != MvWindowPhase::Closing)?;
                    Some(self.pips.remove(idx).pid)
                });
                self.main =
                    replacement.map(|pid| MvWindow::new(pid, MvWindowPhase::Opening, now_ms));
                if self
                    .active
                    .is_none_or(|a| a == main.pid || self.window(a).is_none())
                {
                    self.active = self.main_pid();
                }
            }
            _ => {}
        }
    }

    /// `mvhide`: closes the selected PIP window (never the main view).
    pub fn hide_active(&mut self, now_ms: i64) -> bool {
        let Some(i) = self.active_pip_index() else {
            return false;
        };
        let pid = self.pips[i].pid;
        self.free(pid, now_ms);
        true
    }

    /// `mvshow`: opens a window for the first merged client without one.
    pub fn show_next(&mut self, now_ms: i64) -> bool {
        let Some(pid) = self.merged_clients().find(|&p| self.window(p).is_none()) else {
            return false;
        };
        self.create(pid, now_ms);
        true
    }

    /// `mvtoggle`: hides the selected PIP, or shows the next unwindowed client.
    pub fn toggle(&mut self, now_ms: i64) -> bool {
        self.hide_active(now_ms) || self.show_next(now_ms)
    }

    /// `mvswap`: swaps the selected PIP with the main view (`CG_mvMainviewSwap`).
    pub fn swap(&mut self) -> bool {
        let (Some(i), Some(main)) = (self.active_pip_index(), self.main.as_mut()) else {
            return false;
        };
        let pip = &mut self.pips[i];
        std::mem::swap(&mut main.pid, &mut pip.pid);
        self.active = Some(pip.pid);
        true
    }

    /// Selects the next open window (main, then PIPs in slot order).
    pub fn select_next(&mut self) {
        let order: Vec<i32> = self
            .main
            .iter()
            .chain(self.pips.iter())
            .filter(|w| w.phase != MvWindowPhase::Closing)
            .map(|w| w.pid)
            .collect();
        if order.is_empty() {
            self.active = None;
            return;
        }
        let next = self
            .active
            .and_then(|a| order.iter().position(|&p| p == a))
            .map_or(0, |i| (i + 1) % order.len());
        self.active = Some(order[next]);
    }

    /// `mvactivate` (`CG_mvToggleAll_f`) server command.
    #[must_use]
    pub fn toggle_all_command(&self) -> &'static str {
        if self.total_clients() > 0 {
            "mvnone"
        } else {
            "mvall"
        }
    }

    /// `mvnew <client>` (`CG_mvNew_f`) server command: `mvadd <pid>` unless already merged.
    #[must_use]
    pub fn add_command(&self, pid: i32) -> Option<String> {
        (pid >= 0 && !self.is_merged(pid)).then(|| format!("mvadd {pid}"))
    }

    /// `mvdel [client]` (`CG_mvDelete_f`) server command: the given or selected client.
    #[must_use]
    pub fn del_command(&self, pid: Option<i32>) -> Option<String> {
        let pid = pid.or(self.active)?;
        self.is_merged(pid).then(|| format!("mvdel {pid}"))
    }

    /// Windows to draw at `now_ms` for a `virtual_width`-wide 480-high canvas (PIPs keep their
    /// slot even while neighbours close).
    #[must_use]
    pub fn layout(&self, now_ms: i64, virtual_width: f32) -> Vec<MvWindowLayout> {
        let entry = |w: &MvWindow, rect: MvRect, main: bool| {
            let (rect, scale) = animate_rect(rect, w.phase, now_ms - w.phase_start_ms);
            MvWindowLayout {
                pid: w.pid,
                rect,
                scale,
                main,
                active: self.active == Some(w.pid),
                phase: w.phase,
            }
        };
        self.main
            .iter()
            .map(|w| entry(w, main_rect(virtual_width), true))
            .chain(
                self.pips
                    .iter()
                    .enumerate()
                    .map(|(slot, w)| entry(w, pip_rect(slot), false)),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ps_with(pid: usize, ammo0: u16, ammo1: u16, clip1: u16) -> PlayerState {
        let mut ps = PlayerState::default();
        let id = MAX_WEAPONS - 1 - pid * 2;
        ps.ammo[id] = ammo0 as i16;
        ps.ammo[id - 1] = ammo1 as i16;
        ps.ammoclip[id - 1] = clip1 as i16;
        ps
    }

    #[test]
    fn decodes_packed_client_info() {
        // health 87, hint 8/15, heat 15/15 | ammo 300, FIRE, crewgun, hint 1 | clip 30, charge 0, sprint 4/7.
        let a0 = 87 | (8 << 8) | (15 << 12);
        let a1 = 300 | (2 << 11) | (1 << 13) | (1 << 14);
        let c1 = 30 | (4 << 13);
        let ps = ps_with(5, a0, a1, c1);
        let info = MvClientInfo::decode(&ps, 5).unwrap();
        assert_eq!(info.health, 87);
        assert_eq!(info.hint_time, (100.0 * 7.0 / 15.0) as i32);
        assert_eq!(info.weap_heat, 100);
        assert_eq!(info.ammo, 300);
        assert_eq!(info.weapon_state, MV_WSTATE_FIRE);
        assert!(info.crewgun);
        assert_eq!(info.cursor_hint, 1);
        assert_eq!(info.ammoclip, 30);
        assert_eq!(info.charge_time, -1);
        assert_eq!(info.sprint_time, (100.0 * 3.0 / 7.0) as i32);
        assert!(MvClientInfo::decode(&ps, 32).is_none());
        assert!(MvClientInfo::decode(&ps, -1).is_none());
        // Slot 31 uses ammo[1] / ammo[0].
        assert_eq!(
            MvClientInfo::decode(&ps_with(31, 100, 0, 0), 31)
                .unwrap()
                .health,
            100
        );
    }

    #[test]
    fn cast_info_parses_modinfo_and_shoutcasters() {
        use crate::objectives::{CS_PLAYERS, CS_PLAYERS_EXT};

        let mut cast = CastInfo::default();
        cast.apply_configstring(CS_MODINFO, r"\X\0\MV\1\fp\0");
        assert!(cast.mv_allowed);
        cast.apply_configstring(CS_MODINFO, r"\MV\0");
        assert!(!cast.mv_allowed);
        cast.apply_configstring(CS_PLAYERS + 3, r"\n\Caster\t\3\sc\1");
        assert!(cast.is_shoutcaster(3));
        cast.apply_configstring(CS_PLAYERS + 3, r"\n\Caster\t\3\sc\0");
        assert!(!cast.is_shoutcaster(3));
        cast.apply_configstring(CS_PLAYERS + 4, r"\n\B\sc\1");
        cast.apply_configstring(CS_PLAYERS + 4, "");
        assert!(!cast.is_shoutcaster(4));
        // Native extended player configstrings (`CS_PLAYERS_EXT`, slots 64..128).
        cast.apply_configstring(CS_PLAYERS_EXT + 10, r"\n\NativeCaster\t\3\sc\1");
        assert!(cast.is_shoutcaster(74));
        cast.apply_configstring(CS_PLAYERS_EXT + 10, "");
        assert!(!cast.is_shoutcaster(74));
    }

    #[test]
    fn commands_map_to_server_text() {
        let mut mv = MultiviewState::default();
        assert_eq!(mv.toggle_all_command(), "mvall");
        assert_eq!(mv.add_command(4).as_deref(), Some("mvadd 4"));
        assert_eq!(mv.del_command(Some(4)), None);
        mv.process_client_list(0b1_0000, 0, 0);
        assert_eq!(mv.toggle_all_command(), "mvnone");
        assert_eq!(mv.add_command(4), None);
        assert_eq!(mv.del_command(Some(4)).as_deref(), Some("mvdel 4"));
        // No argument: the selected window.
        assert_eq!(mv.del_command(None).as_deref(), Some("mvdel 4"));
    }

    #[test]
    fn client_list_opens_main_then_auto_pips_and_closes() {
        let mut mv = MultiviewState::default();
        mv.process_client_list(0b1011, 0, 0);
        assert_eq!(mv.main_pid(), Some(0));
        assert!(mv.pips.is_empty(), "ET:Legacy only opens the main view");

        let mut mv = MultiviewState::default();
        mv.process_client_list(0b1011, 0, 4);
        assert_eq!(mv.main_pid(), Some(0));
        assert_eq!(mv.pips.iter().map(|w| w.pid).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(mv.layout(0, 640.0).len(), 3);

        // Client 1 leaves: its PIP zooms out, then disappears.
        mv.process_client_list(0b1001, 10, 4);
        assert_eq!(mv.pips[0].phase, MvWindowPhase::Closing);
        mv.tick(10 + MV_WINDOW_ANIM_MS);
        assert_eq!(mv.pips.iter().map(|w| w.pid).collect::<Vec<_>>(), [3]);
        assert_eq!(mv.pips[0].phase, MvWindowPhase::Open);

        // Main client leaves: the remaining PIP is promoted.
        mv.process_client_list(0b1000, 200, 4);
        mv.tick(200 + MV_WINDOW_ANIM_MS);
        assert_eq!(mv.main_pid(), Some(3));
        assert!(mv.pips.is_empty());
        assert_eq!(mv.active, Some(3));

        // Everything gone.
        mv.process_client_list(0, 400, 4);
        mv.tick(400 + MV_WINDOW_ANIM_MS);
        assert!(!mv.is_active());
        assert_eq!(mv.active, None);
    }

    #[test]
    fn closed_main_prefers_unwindowed_client() {
        let mut mv = MultiviewState::default();
        mv.process_client_list(0b111, 0, 1);
        assert_eq!(mv.pips.len(), 1);
        mv.process_client_list(0b110, 0, 1);
        mv.tick(MV_WINDOW_ANIM_MS);
        assert_eq!(mv.main_pid(), Some(2), "client 2 had no window");
        assert_eq!(mv.pips[0].pid, 1);
    }

    #[test]
    fn show_hide_toggle_swap() {
        let mut mv = MultiviewState::default();
        mv.process_client_list(0b111, 0, 0);
        assert!(!mv.hide_active(0), "the main view cannot be hidden");
        assert!(!mv.swap(), "needs two windows");
        assert!(mv.show_next(0));
        assert_eq!(mv.pips[0].pid, 1);
        assert_eq!(mv.active, Some(1));
        assert!(mv.swap());
        assert_eq!(mv.main_pid(), Some(1));
        assert_eq!(mv.pips[0].pid, 0);
        assert_eq!(mv.active, Some(0));
        assert!(mv.hide_active(5));
        mv.tick(5 + MV_WINDOW_ANIM_MS);
        assert!(mv.pips.is_empty());
        assert_eq!(mv.active, Some(1));
        // Toggle shows the next unwindowed client (0), then hides it again.
        assert!(mv.toggle(10));
        assert_eq!(mv.pips[0].pid, 0);
        assert!(mv.toggle(20));
        assert_eq!(mv.pips[0].phase, MvWindowPhase::Closing);
        mv.select_next();
        assert_eq!(mv.active, Some(1));
    }

    #[test]
    fn window_layout_math() {
        assert_eq!(
            main_rect(853.0),
            MvRect {
                x: 0.0,
                y: 0.0,
                w: 853.0,
                h: 480.0
            }
        );
        assert_eq!(
            pip_rect(0),
            MvRect {
                x: 4.0,
                y: 300.0,
                w: 128.0,
                h: 96.0
            }
        );
        assert_eq!(pip_rect(3).x, 4.0 + 3.0 * 132.0);
        assert_eq!(
            pip_rect(4),
            MvRect {
                x: 4.0,
                y: 200.0,
                w: 128.0,
                h: 96.0
            }
        );
        // 15 PIPs (MULTIVIEW_MAXVIEWS - 1) stay on screen.
        assert!(pip_rect(MULTIVIEW_MAXVIEWS - 2).y >= 0.0);

        let r = pip_rect(0);
        let (half, s) = animate_rect(r, MvWindowPhase::Opening, MV_WINDOW_ANIM_MS / 2);
        assert!((s - 0.5).abs() < 1e-6);
        assert_eq!(
            half,
            MvRect {
                x: 36.0,
                y: 324.0,
                w: 64.0,
                h: 48.0
            }
        );
        let (gone, s) = animate_rect(r, MvWindowPhase::Closing, MV_WINDOW_ANIM_MS);
        assert_eq!(s, 0.0);
        assert_eq!(gone.w, 0.0);
        assert_eq!(animate_rect(r, MvWindowPhase::Open, 0), (r, 1.0));
    }

    #[test]
    fn view_pose_and_fov() {
        assert_eq!(mv_view_origin(Vec3::ZERO, 0).z, DEFAULT_VIEWHEIGHT);
        assert_eq!(
            mv_view_origin(Vec3::ZERO, EF_CROUCHING).z,
            CROUCH_VIEWHEIGHT
        );
        let alive = MvClientInfo {
            health: 50,
            ..MvClientInfo::default()
        };
        assert_eq!(mv_fov_x(EF_ZOOMING, &alive, 90.0, 20.0), 20.0);
        assert_eq!(mv_fov_x(0, &alive, 90.0, 20.0), 90.0);
        let gun = MvClientInfo {
            crewgun: true,
            ..alive
        };
        assert_eq!(mv_fov_x(0, &gun, 90.0, 20.0), MV_CREWGUN_FOV);
        // 4:3 at fov_x 90 -> fov_y ~73.74.
        assert!((mv_fov_y(90.0, 640.0, 480.0) - 73.739_8).abs() < 1e-3);
    }

    #[test]
    fn finds_clients_by_number_or_name() {
        let mut players = BTreeMap::new();
        let p = PlayerInfo::parse_configstring(7, r"\n\^1Bo^7b\t\1").unwrap();
        players.insert(7, p);
        assert_eq!(find_client_num(&players, "7"), Some(7));
        assert_eq!(find_client_num(&players, "bob"), Some(7));
        assert_eq!(find_client_num(&players, "8"), None);
        assert_eq!(find_client_num(&players, "alice"), None);
    }
}
