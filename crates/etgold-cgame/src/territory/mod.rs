//! Client-side Territory / Frontline / Conquest state decoder, command-map overlay model,
//! time-interpolated HUD capture bar, and event announcements.
//!
//! This module is 100% pure Rust (Bevy-free) and preserves native id Tech 3 **right-handed Z-up
//! `f32`** Quake units (`glam::Vec3`). Convert to Bevy Y-up only at the render boundary.
//!
//! Wire format matches `etgold-server` over reserved Protocol 84 / `EtGoldNative` configstring
//! slots `943..960`:
//! - `943` ([`CS_TERRITORY_META`]): mode preset, region/link counts, tickets, scores, active front,
//!   winner, and dominance hold progress / duration (`hd`) / regions needed (`hn`).
//! - `944..954` ([`CS_TERRITORY_REGIONS_BASE`]): chunked region ownership, progress, flags, bounds.
//! - `954..958` ([`CS_TERRITORY_LINKS_BASE`]): chunked undirected adjacency links (`a-b`).
//! - `958..960` ([`CS_TERRITORY_CAPPOINTS_BASE`]): time-based capture-point telemetry for smooth
//!   client-side capture bar interpolation without a stream of server progress packets.

mod announcer;
mod hud_state;
#[cfg(test)]
mod tests;
mod types;
mod wire_decode;

use crate::objectives::{CS_MAX, CS_PLAYERS_EXT};

/// Active territory game-mode preset decoded from [`CS_TERRITORY_META`].
pub type TerritoryPreset = etgold_net::TerritoryMode;

pub use etgold_net::territory::{
    CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_END, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
    CS_TERRITORY_REGIONS_BASE, GT_WOLF_CONQUEST, GT_WOLF_FRONTLINE, GT_WOLF_TERRITORY,
    MAX_TERRITORY_CAPPOINT_SLOTS, MAX_TERRITORY_LINK_SLOTS, MAX_TERRITORY_REGION_SLOTS,
    REGION_EXT_FLAG_INACTIVE, REGION_FLAG_ATTACKABLE_ALLIES, REGION_FLAG_ATTACKABLE_AXIS,
    REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF, REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_ALLIES,
    REGION_FLAG_HQ_AXIS, REGION_FLAG_RALLY_POINT, TERRITORY_WIRE_VERSION,
    is_territory_configstring,
};

const _: () = assert!(
    CS_TERRITORY_META >= CS_MAX && CS_TERRITORY_END <= CS_PLAYERS_EXT,
    "territory configstring range must fit strictly within CS_MAX..=CS_PLAYERS_EXT"
);

pub use announcer::{
    DOMINANCE_COUNTDOWN_MS, DOMINANCE_FINAL_WARNING_MS, TerritoryCue, TerritoryCueClock,
    TerritoryVoice,
};
pub use hud_state::TerritoryHudState;
pub use types::{
    ActiveCaptureZoneHud, CapturePointView, FireteamRallyStatus, TerritoryAnnouncement,
    TerritoryAnnouncementKind, TerritoryLinkView, TerritoryMapOverlay, TerritoryMapOverlayRef,
    TerritoryRegionView,
};
