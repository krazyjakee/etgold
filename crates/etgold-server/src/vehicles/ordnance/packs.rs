use etgold_net::EntityState;
use etgold_physics::{ENTITYNUM_NONE, ENTITYNUM_WORLD};
use glam::Vec3;

use super::projectiles::Path;

pub(in crate::vehicles) const ET_ITEM: i32 = 2;

/// `EV_ITEM_PICKUP` (`eventParm` = `bg_itemlist` index).
pub(in crate::vehicles) const EV_ITEM_PICKUP: i32 = 28;
/// `EV_PLAYER_REVIVE` (`clientNum` = reviver).
pub(in crate::vehicles) const EV_PLAYER_REVIVE: i32 = 133;

/// `item_health` in `bg_itemlist`.
pub(in crate::vehicles) const ITEM_HEALTH: i32 = 2;
/// `weapon_magicammo` in `bg_itemlist`.
pub(in crate::vehicles) const ITEM_WEAPON_MAGICAMMO: i32 = 36;

/// Health / ammo packs one client may have lying around (oldest is removed beyond this).
pub(in crate::vehicles) const MAX_PACKS_PER_CLIENT: usize = 6;

/// `ITEM_RADIUS` box of a dropped pack.
pub(in crate::vehicles) const ITEM_MINS: Vec3 = Vec3::new(-10.0, -10.0, 0.0);
pub(in crate::vehicles) const ITEM_MAXS: Vec3 = Vec3::new(10.0, 10.0, 20.0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) enum PackKind {
    Health,
    Ammo,
}

impl PackKind {
    pub(in crate::vehicles) const fn item_index(self) -> i32 {
        match self {
            Self::Health => ITEM_HEALTH,
            Self::Ammo => ITEM_WEAPON_MAGICAMMO,
        }
    }
}

/// Dropped health / ammo pack (`LaunchItem`).
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct DroppedPack {
    pub entity_num: i32,
    pub owner: i32,
    pub kind: PackKind,
    pub path: Path,
    pub origin: Vec3,
    pub last_step_ms: i32,
    pub spawned_ms: i32,
    pub expire_at_ms: i32,
}

impl DroppedPack {
    pub(in crate::vehicles) fn entity_state(&self) -> EntityState {
        let mut es = EntityState {
            number: self.entity_num,
            e_type: ET_ITEM,
            modelindex: self.kind.item_index(),
            client_num: self.owner,
            // `otherEntityNum2 = 1` marks a dropped item in ET.
            other_entity_num2: 1,
            ground_entity_num: if self.path.is_moving() {
                ENTITYNUM_NONE
            } else {
                ENTITYNUM_WORLD
            },
            ..Default::default()
        };
        es.pos = self.path.to_wire();
        es.origin = self.origin;
        es
    }
}
