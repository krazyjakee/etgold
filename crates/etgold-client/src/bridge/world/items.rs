//! `CG_Item` dropped / spinning item presentation and `CG_Cabinet` supply stands.

use std::borrow::Cow;

use bevy::prelude::*;
use etgold_cgame::{ItemType, WeaponId};
use etgold_models::{Md3Model, TagTransform, WeaponFile};
use etgold_net::ENTITYNUM_NONE;

use super::assets::LiveVisualRef;
use super::assets::is_mds_model_path;
use super::configstrings::cs_model_ref;
use super::model_rotation;
use super::sync::FrameView;
use super::sync::SyncedEntity;
use super::sync::VisualExtras;
use crate::render::weapons::WeaponAssetCache;
use crate::render::weapons::WeaponAssets;
use etgold_cgame::item_by_index_for;
use std::collections::HashMap;
use std::sync::Arc;

/// Objective fallback when a dropped `IT_TEAM` item carries no `modelindex2`.
const OBJECTIVE_MODEL: &str = "models/multiplayer/secretdocs/secretdocs.md3";
/// `cabinetInfo[CT_HEALTH].modelName`.
const CABINET_HEALTH_MODEL: &str = "models/mapobjects/supplystands/stand_health.md3";
/// `cabinetInfo[CT_AMMO].modelName`.
const CABINET_AMMO_MODEL: &str = "models/mapobjects/supplystands/stand_ammo.md3";
/// `cabinetInfo[CT_HEALTH].itemnames`.
const CABINET_HEALTH_ITEM_MODEL: &str = "models/multiplayer/supplies/healthbox_wm.md3";
/// `cabinetInfo[CT_AMMO].itemnames`.
const CABINET_AMMO_ITEM_MODEL: &str = "models/multiplayer/supplies/ammobox_wm.md3";
/// Number of supply pack attachment tags on a health or ammo cabinet (`MAX_CABINET_TAGS`).
pub const MAX_CABINET_TAGS: usize = 6;
/// Sentinel `onFireStart` value for an infinite-stock supply cabinet (`CG_Cabinet`).
pub const CABINET_INFINITE_STOCK: i32 = -9999;
/// Native-only `entityState_t.density` marker on an `ET_CABINET_H` / `ET_CABINET_A` entity from
/// the native host (`etgold_server::objectives::NATIVE_CABINET_STATIC_STAND_DENSITY`): the stand
/// model is baked into the static `.egw` world, so only the supply packs are drawn.
pub const NATIVE_CABINET_STATIC_STAND_DENSITY: i32 = 0x2B6;
/// `cabinetInfo[CT_HEALTH].tagsnames`.
const CABINET_HEALTH_TAGS: [&str; MAX_CABINET_TAGS] = [
    "tag_Medikit_01",
    "tag_Medikit_02",
    "tag_Medikit_03",
    "tag_Medikit_04",
    "tag_Medikit_05",
    "tag_Medikit_06",
];
/// `cabinetInfo[CT_AMMO].tagsnames`.
const CABINET_AMMO_TAGS: [&str; MAX_CABINET_TAGS] = [
    "tag_ammo01",
    "tag_ammo02",
    "tag_ammo03",
    "tag_ammo04",
    "tag_ammo05",
    "tag_ammo06",
];
/// `EF_SPINNING` (`CG_Item` auto-rotating items).
pub const EF_SPINNING: i32 = 0x0000_0100;

/// Custom shader override for a dropped `ET_ITEM` (`CG_Item`, `cg_ents.c:912-929`, #395):
/// Field Ops Signals Lv1 ammo packs (`item->giWeapon == WP_AMMO`, `density == 2`, no alternate
/// `modelindex2`) apply `cg_weapons[WP_AMMO].modModels[0]`.
#[must_use]
pub fn dropped_item_custom_shader(
    item_type: ItemType,
    weapon: WeaponId,
    modelindex2: i32,
    density: i32,
    weapon_file: Option<&WeaponFile>,
) -> Option<&str> {
    if modelindex2 == 0
        && item_type == ItemType::Weapon
        && weapon == WeaponId::AmmoPack
        && density == 2
    {
        weapon_file.and_then(|f| f.mod_models[0].as_deref())
    } else {
        None
    }
}

/// `cg.autoAnglesSlow` (`cg_ents.c:3200-3202`): slow yaw rotation for `EF_SPINNING` items.
#[must_use]
pub fn auto_angles_slow(cg_time_ms: i32) -> glam::Vec3 {
    let yaw = (cg_time_ms & 4095) as f32 * (360.0 / 4095.0);
    glam::Vec3::new(0.0, yaw, 0.0)
}

/// Stand attachment tag name for a dropped weapon (`CG_Item`, `cg_ents.c:856-863`):
/// `"tag_stand{frame}"` when `frame != 0`, otherwise `"tag_stand"` (#404).
#[must_use]
pub fn stand_tag_name(frame: i32) -> Cow<'static, str> {
    if frame != 0 {
        Cow::Owned(format!("tag_stand{frame}"))
    } else {
        Cow::Borrowed("tag_stand")
    }
}

/// Resolves `"tag_stand{stand_frame}"` on `model`, falling back to `"tag_stand"` when
/// `stand_frame != 0` and the numbered tag is absent (#404).
#[must_use]
pub fn resolve_stand_tag(model: &Md3Model, stand_frame: i32) -> Option<TagTransform> {
    let primary = stand_tag_name(stand_frame);
    model.interpolate_tag(&primary, 0, 0, 0.0).or_else(|| {
        (stand_frame != 0)
            .then(|| model.interpolate_tag("tag_stand", 0, 0, 0.0))
            .flatten()
    })
}

/// Resolved presentation of a dropped / spinning `ET_ITEM` (`CG_Item`, `cg_ents.c:823-934`, #404).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ItemPresentation<'a> {
    pub model: &'a str,
    pub stand: Option<&'a str>,
    pub stand_frame: i32,
    pub angles_deg: glam::Vec3,
    pub scale: Vec3,
}

/// Resolves model path, stand placement, `EF_SPINNING` yaw, `droppedAnglesHack` roll, and `1.5x`
/// weapon item scale for an `ET_ITEM` (`CG_Item`, `cg_ents.c:823-934`, #404).
///
/// When `model2` (`state.modelindex2 != 0`) is present on an `ItemType::Weapon` item, it overrides
/// only the rendered model path while preserving `1.5x` scale, stand placement, and
/// `droppedAnglesHack`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn resolve_item_presentation<'a>(
    item_type: ItemType,
    default_model: Option<&'a str>,
    model2: Option<&'a str>,
    weapon_file: Option<&'a WeaponFile>,
    e_flags: i32,
    ground_entity_num: i32,
    frame: i32,
    angles_deg: glam::Vec3,
    cg_time_ms: i32,
    last_spin_angles: Option<&mut Option<glam::Vec3>>,
) -> Option<ItemPresentation<'a>> {
    let mut angles = angles_deg;
    let spinning = e_flags & EF_SPINNING != 0;
    if item_type == ItemType::Weapon {
        let pickup = weapon_file
            .and_then(|f| {
                f.pickup_model
                    .as_deref()
                    .or(f.third_person.model.as_deref())
            })
            .or(default_model);
        let model = model2.or(pickup)?;
        let stand = (!is_mds_model_path(model))
            .then(|| weapon_file.and_then(|f| f.stand_model.as_deref()))
            .flatten();
        if spinning {
            if ground_entity_num == ENTITYNUM_NONE {
                angles = auto_angles_slow(cg_time_ms);
                if let Some(saved) = last_spin_angles {
                    *saved = Some(angles);
                }
            } else if let Some(saved) = last_spin_angles.and_then(|s| *s) {
                angles = saved;
            }
        }
        if stand.is_none() && weapon_file.is_some_and(|f| f.dropped_angles_hack) {
            angles.z += 90.0;
        }
        Some(ItemPresentation {
            model,
            stand,
            stand_frame: if stand.is_some() { frame } else { 0 },
            angles_deg: angles,
            scale: Vec3::splat(1.5),
        })
    } else {
        if spinning {
            angles = auto_angles_slow(cg_time_ms);
        }
        let model = model2
            .or(default_model)
            .or_else(|| (item_type == ItemType::Team).then_some(OBJECTIVE_MODEL))?;
        Some(ItemPresentation {
            model,
            stand: None,
            stand_frame: 0,
            angles_deg: angles,
            scale: Vec3::ONE,
        })
    }
}

/// Stand model, supply pack model, and tag names for a health (`true`) or ammo (`false`) cabinet
/// (`CG_Cabinet`, #380).
#[must_use]
pub const fn cabinet_assets(health: bool) -> (&'static str, &'static str, &'static [&'static str]) {
    if health {
        (
            CABINET_HEALTH_MODEL,
            CABINET_HEALTH_ITEM_MODEL,
            &CABINET_HEALTH_TAGS,
        )
    } else {
        (
            CABINET_AMMO_MODEL,
            CABINET_AMMO_ITEM_MODEL,
            &CABINET_AMMO_TAGS,
        )
    }
}

/// Number of occupied supply tags (`0..=MAX_CABINET_TAGS`) on a health or ammo cabinet
/// (`CG_Cabinet`, #380): reads `onFireStart` / `onFireEnd` and handles the `-9999` infinite-stock
/// sentinel without dividing by zero or overflowing on untrusted values.
#[must_use]
pub fn cabinet_stock_count(on_fire_start: i32, on_fire_end: i32) -> usize {
    if on_fire_start == 0 || on_fire_end == 0 {
        return 0;
    }
    if on_fire_start == CABINET_INFINITE_STOCK {
        return MAX_CABINET_TAGS;
    }
    if on_fire_start < 0 || on_fire_end < 0 {
        return 0;
    }
    let ratio = on_fire_start as f32 / on_fire_end as f32;
    let scaled = (MAX_CABINET_TAGS as f32 * ratio).clamp(0.0, MAX_CABINET_TAGS as f32);
    (scaled as usize).clamp(1, MAX_CABINET_TAGS)
}

/// `CG_Item`: a dropped / spinning item's model, stand, scale and orientation.
pub(super) fn item_visual<'a>(
    view: &FrameView<'a>,
    e: &SyncedEntity<'_>,
    weapons: &mut WeaponAssetCache,
    weapon_assets: &'a mut Option<Arc<WeaponAssets>>,
    spin_angles: &mut HashMap<i32, Option<glam::Vec3>>,
    x: &mut VisualExtras,
) -> Option<(LiveVisualRef<'a>, Quat)> {
    let state = e.state;
    let item = state.and_then(|s| item_by_index_for(s.modelindex, view.legacy))?;
    let model2 = state.and_then(|s| cs_model_ref(view.session, s.modelindex2));
    let weapon_file = if item.item_type == ItemType::Weapon
        && let Some(vfs) = view.vfs
    {
        Some(
            &weapon_assets
                .insert(weapons.weapon(vfs, item.weapon as i32))
                .file,
        )
    } else {
        None
    };
    let last_spin = (item.item_type == ItemType::Weapon && e.e_flags & EF_SPINNING != 0)
        .then(|| spin_angles.entry(e.num).or_insert(None));
    let pres = resolve_item_presentation(
        item.item_type,
        item.model(),
        model2,
        weapon_file,
        e.e_flags,
        state.map_or(ENTITYNUM_NONE, |s| s.ground_entity_num),
        state.map_or(0, |s| s.frame),
        e.angles_deg,
        view.cg_time_ms,
        last_spin,
    )?;
    x.scale = pres.scale;
    let custom_shader = dropped_item_custom_shader(
        item.item_type,
        item.weapon,
        state.map_or(0, |s| s.modelindex2),
        state.map_or(0, |s| s.density),
        weapon_file,
    );
    let visual = if is_mds_model_path(pres.model) {
        LiveVisualRef::MdsModel(pres.model)
    } else if let Some(stand) = pres.stand {
        LiveVisualRef::OnStand {
            model: pres.model,
            stand,
            stand_frame: pres.stand_frame,
        }
    } else {
        LiveVisualRef::Model {
            path: pres.model,
            skin: None,
            shader: custom_shader,
            animated: false,
        }
    };
    Some((visual, model_rotation(pres.angles_deg)))
}
