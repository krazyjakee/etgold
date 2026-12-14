use etgold_net::EntityState;
use etgold_physics::bg_classes::{
    WP_BAZOOKA, WP_CARBINE, WP_FG42, WP_FG42_SCOPE, WP_FLAMETHROWER, WP_GARAND, WP_GARAND_SCOPE,
    WP_GPG40, WP_K43, WP_K43_SCOPE, WP_KAR98, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_BROWNING_SET,
    WP_MOBILE_MG42, WP_MOBILE_MG42_SET, WP_MORTAR, WP_MORTAR_SET, WP_MORTAR2, WP_MORTAR2_SET,
    WP_MP34, WP_MP40, WP_PANZERFAUST, WP_STEN, WP_THOMPSON,
};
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
    pub ground_entity: i32,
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

/// `LaunchItem` -> `G_MagicSink`: a dropped weapon disappears this long after it was dropped.
pub(in crate::vehicles) const WEAPON_DROP_LIFETIME_MS: i32 = 30_000;

/// `weaponTable[].item`: the ET:Legacy `bg_itemlist` index (`ET_ITEM` `modelindex`) of every
/// weapon a class can carry as its primary, i.e. everything `G_DropWeapon` can drop.
pub(in crate::vehicles) const fn weapon_item_index(weapon: i32) -> Option<i32> {
    Some(match weapon {
        WP_THOMPSON => 13,
        WP_STEN => 15,
        WP_MP34 => 16,
        WP_MP40 => 20,
        WP_PANZERFAUST => 21,
        WP_BAZOOKA => 22,
        WP_FLAMETHROWER => 29,
        WP_K43 => 39,
        WP_K43_SCOPE => 40,
        WP_KAR98 => 41,
        WP_GPG40 => 42,
        WP_M7 => 43,
        WP_CARBINE => 44,
        WP_GARAND => 45,
        WP_GARAND_SCOPE => 46,
        WP_FG42 => 47,
        WP_FG42_SCOPE => 48,
        WP_MORTAR => 49,
        WP_MORTAR_SET => 50,
        WP_MORTAR2 => 51,
        WP_MORTAR2_SET => 52,
        WP_MOBILE_MG42 => 57,
        WP_MOBILE_MG42_SET => 58,
        WP_MOBILE_BROWNING_SET => 59,
        WP_MOBILE_BROWNING => 60,
        _ => return None,
    })
}

/// Weapon dropped by `G_DropWeapon` (`LaunchItem` with `FL_DROPPED_ITEM`).
#[derive(Debug, Clone)]
pub(in crate::vehicles) struct DroppedWeapon {
    pub entity_num: i32,
    /// Client that dropped it.
    pub owner: i32,
    pub weapon: i32,
    /// `ent->count`: rounds in the clip (plus the reserve for clipless weapons).
    pub count: i32,
    /// `ent->delay`: rifle grenades dropped with a KAR98 / Carbine.
    pub alt_ammo: i32,
    /// Yaw of the dropping player (`G_SetAngle`).
    pub yaw: f32,
    pub path: Path,
    pub origin: Vec3,
    pub last_step_ms: i32,
    pub expire_at_ms: i32,
}

impl DroppedWeapon {
    pub(in crate::vehicles) fn entity_state(&self) -> EntityState {
        let angles = Vec3::new(0.0, self.yaw, 0.0);
        let mut es = EntityState {
            number: self.entity_num,
            e_type: ET_ITEM,
            modelindex: weapon_item_index(self.weapon).unwrap_or(0),
            client_num: self.owner,
            // `otherEntityNum2 = 1` marks a dropped item; `s.time` is the sink time.
            other_entity_num2: 1,
            time: self.expire_at_ms,
            ground_entity_num: if self.path.is_moving() {
                ENTITYNUM_NONE
            } else {
                ENTITYNUM_WORLD
            },
            angles,
            ..Default::default()
        };
        es.pos = self.path.to_wire();
        es.apos = Path::stationary(angles, 0).to_wire();
        es.origin = self.origin;
        es
    }
}
