use bevy::prelude::*;

use super::math::CompassCvarCache;
use crate::ui::command_map::{LiveMapView, MapIcon};
use crate::ui::compass_material::CompassMapMaterial;

mod build;
mod sync;

pub(super) use build::spawn_compass_hud_system;
pub(super) use sync::update_compass_hud_system;

/// Cached formatted strings for the primary-objective caption so steady frames allocate nothing.
#[derive(Default)]
struct CompassCaptionCache {
    dist_key: Option<(u32, bool)>,
    dist: String,
    label_valid: bool,
    label_tag: &'static str,
    label_name: String,
    label_max_chars: usize,
    label: String,
    scratch: String,
}

/// Reusable per-frame scratch buffers for the native `bevy_ui` compass updater.
#[derive(Default)]
pub(in crate::ui::compass) struct CompassNativeCache {
    live: LiveMapView,
    icons: Vec<MapIcon>,
    order: Vec<u32>,
    cvars: CompassCvarCache,
    caption: CompassCaptionCache,
}

/// Marker component on the root native `bevy_ui` compass container.
#[derive(Component)]
pub struct CompassHudRoot;

/// Pooled entity handles for one compass map icon slot.
#[derive(Clone, Copy)]
struct CompassIconSlotEntities {
    root: Entity,
    highlight_disc: Entity,
    highlight_ring: Entity,
    pulse_ring: Entity,
    select_ring: Entity,
    art: Entity,
    glyph_bg: Entity,
    glyph_text: Entity,
    rim_beacon: Entity,
}

/// Entity handles of the persistent native `bevy_ui` compass hierarchy.
#[derive(Resource)]
pub(in crate::ui::compass) struct CompassHudEntities {
    root: Entity,
    outer: Entity,
    decor: Entity,
    inner_map: Entity,
    icons_layer: Entity,
    cardinals_layer: Entity,
    cardinals: [Entity; 4],
    cardinal_texts: [Entity; 4],
    prompt_root: Entity,
    prompt_text: Entity,
    prompt_track: Entity,
    prompt_fill: Entity,
    caption_root: Entity,
    caption_tab_text: Entity,
    caption_bar: Entity,
    caption_dot: Entity,
    caption_name: Entity,
    caption_dist: Entity,
    material: Option<Handle<CompassMapMaterial>>,
    icon_pool: Vec<CompassIconSlotEntities>,
}
