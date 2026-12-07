//! Dormant `bevy_hanabi` warmup proxies for combat and weather effects.

use std::collections::HashSet;

use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::PipelineWarmupProxy;
use crate::render::visual_lab::VisualLabRuntimeAssets;
use crate::vfx::ambient::{AMBIENT_CEILING_SLOT, AmbientParticleAssets};
use crate::vfx::particles::{VfxEffectPresets, VfxQuality};
use crate::vfx::soft_particles::{SOFT_DEPTH_SLOT, SoftParticleDepth};
use crate::vfx::sprites::VfxSpriteKind;
use crate::vfx::weather::{
    WEATHER_CEILING_SLOT, WeatherAssets, WeatherConfig, WeatherEmitter, WeatherKind,
};

/// Optional `bevy_hanabi` VFX resources warmed during Phase-2 map pipeline warmup.
#[derive(SystemParam)]
pub struct HanabiWarmupAssets<'w, 's> {
    vfx_presets: Option<Res<'w, VfxEffectPresets>>,
    ambient_assets: Option<Res<'w, AmbientParticleAssets>>,
    visual_lab_runtime: Option<Res<'w, VisualLabRuntimeAssets>>,
    weather_assets: Option<Res<'w, WeatherAssets>>,
    weather_config: Option<Res<'w, WeatherConfig>>,
    vfx_quality: Option<Res<'w, VfxQuality>>,
    soft_depth: Option<Res<'w, SoftParticleDepth>>,
    effect_assets: Option<Res<'w, Assets<EffectAsset>>>,
    weather_emitters: Query<'w, 's, &'static EffectMaterial, With<WeatherEmitter>>,
}

fn resolve_hanabi_slot_image(
    slot_name: &str,
    presets: Option<&VfxEffectPresets>,
    soft_depth: Option<&SoftParticleDepth>,
    weather_ceiling: Option<&Handle<Image>>,
    ambient_ceiling: Option<&Handle<Image>>,
) -> Option<Handle<Image>> {
    if slot_name == SOFT_DEPTH_SLOT {
        return soft_depth.and_then(|d| d.image.clone());
    }
    if slot_name == WEATHER_CEILING_SLOT {
        return weather_ceiling.cloned();
    }
    if slot_name == AMBIENT_CEILING_SLOT {
        return ambient_ceiling.cloned();
    }
    let sprites = &presets?.sprites;
    VfxSpriteKind::ALL
        .into_iter()
        .find(|kind| kind.slot_name() == slot_name)
        .map(|kind| sprites.handle(kind).clone())
}

/// Key identifying the active combat VFX pipeline configuration `(VfxQuality, soft_depth_active)`.
pub(super) fn hanabi_combat_key(hanabi: &HanabiWarmupAssets<'_, '_>) -> (VfxQuality, bool) {
    let quality = hanabi.vfx_quality.as_deref().copied().unwrap_or_default();
    let soft_depth_active = hanabi
        .soft_depth
        .as_deref()
        .is_some_and(|d| d.image.is_some());
    (quality, soft_depth_active)
}

fn resolve_hanabi_material_images(
    asset: &EffectAsset,
    hanabi: &HanabiWarmupAssets<'_, '_>,
    images: Option<&Assets<Image>>,
    weather_ceiling: Option<&Handle<Image>>,
) -> Option<Vec<Handle<Image>>> {
    let slots = &asset.module().texture_layout().layout;
    let ambient_ceiling = hanabi.visual_lab_runtime.as_deref().and_then(|rt| {
        rt.ceiling_texture
            .as_ref()
            .or(rt.neutral_fallback.as_ref())
    });
    let mut material_images = Vec::with_capacity(slots.len());
    for slot in slots {
        let img = resolve_hanabi_slot_image(
            &slot.name,
            hanabi.vfx_presets.as_deref(),
            hanabi.soft_depth.as_deref(),
            weather_ceiling,
            ambient_ceiling,
        )?;
        if let Some(images) = images
            && !images.contains(&img)
        {
            return None;
        }
        material_images.push(img);
    }
    Some(material_images)
}

/// Collects deduplicated `bevy_hanabi` [`EffectAsset`] handles whose texture slots all resolve to
/// real persistent [`Handle<Image>`]s, ready for either staggered front-end warmup or immediate
/// map-load warmup.
pub(super) fn collect_hanabi_warmup_handles(
    hanabi: &HanabiWarmupAssets<'_, '_>,
    images: Option<&Assets<Image>>,
    include_combat: bool,
    include_weather: bool,
) -> Vec<Handle<EffectAsset>> {
    let Some(effect_assets) = hanabi.effect_assets.as_deref() else {
        return Vec::new();
    };
    let (quality, soft_depth_active) = hanabi_combat_key(hanabi);
    let weather_ceiling = hanabi
        .weather_emitters
        .iter()
        .find_map(|m| m.images.first());

    let mut handles: Vec<Handle<EffectAsset>> = Vec::new();
    if include_combat && let Some(presets) = hanabi.vfx_presets.as_deref() {
        let fx = &presets.fx;
        handles.extend([
            presets.explosion_embers.clone(),
            presets.impact_sparks.clone(),
            presets.tool_sparks.clone(),
            presets.blood_puff_for(quality),
            presets.blood_droplets.clone(),
            presets.blood_charred_bits.clone(),
            presets.gib_burst_for(quality),
            presets.gib_droplets.clone(),
            presets.gib_burnt_bits.clone(),
            presets.gib_burnt_soot.clone(),
            presets.gib_junction_blood_for(quality),
            fx.impact_dust.clone(),
            fx.impact_dirt.clone(),
            fx.impact_wood.clone(),
            fx.impact_snow.clone(),
            fx.impact_glass.clone(),
            fx.debris_tinted.clone(),
            fx.shockwave.clone(),
            fx.blast_dirt.clone(),
            fx.flame_pilot.clone(),
            fx.bubbles.clone(),
            fx.blood_trail.clone(),
            fx.water_spray.clone(),
            fx.water_column.clone(),
            fx.water_mist.clone(),
            fx.water_drips.clone(),
            fx.water_bullet_plume.clone(),
            fx.water_blast_plume.clone(),
            fx.underwater_blast_bubbles.clone(),
            fx.underwater_shockwave.clone(),
        ]);
        if soft_depth_active {
            handles.extend([
                presets.explosion_fireball_soft_depth.clone(),
                presets.flamethrower_jet_soft_depth.clone(),
                fx.fire_soft_depth.clone(),
                fx.flame_stream_soft_depth.clone(),
            ]);
        } else {
            handles.extend([
                presets.fireball_for(quality),
                presets.flamethrower_for(quality),
                fx.fire.clone(),
                fx.flame_stream.clone(),
            ]);
        }
    }
    if include_weather && let Some(weather) = hanabi.weather_assets.as_deref() {
        match hanabi
            .weather_config
            .as_deref()
            .map_or(WeatherKind::None, |c| c.kind)
        {
            WeatherKind::Rain => handles.push(weather.rain_effect.clone()),
            WeatherKind::Snow => handles.push(weather.snow_effect.clone()),
            WeatherKind::None => {}
        }
    }
    if include_weather && let Some(ambient) = hanabi.ambient_assets.as_deref() {
        handles.extend([
            ambient.spindrift.clone(),
            ambient.desert_dust.clone(),
            ambient.sunlit_motes.clone(),
            ambient.mist_wisps.clone(),
            ambient.fire_embers.clone(),
        ]);
    }

    let mut seen: HashSet<AssetId<EffectAsset>> = HashSet::new();
    let mut resolved = Vec::with_capacity(handles.len());
    for handle in handles {
        if !seen.insert(handle.id()) {
            continue;
        }
        let Some(asset) = effect_assets.get(&handle) else {
            continue;
        };
        if resolve_hanabi_material_images(asset, hanabi, images, weather_ceiling).is_some() {
            resolved.push(handle);
        }
    }
    resolved
}

/// Spawns one dormant `bevy_hanabi` warmup proxy (`spawn_count = 0`, `active = false`) if its
/// [`EffectAsset`] and texture slots are still resolved. Returns `true` when spawned.
pub(super) fn spawn_single_hanabi_warmup_proxy(
    commands: &mut Commands,
    hanabi: &HanabiWarmupAssets<'_, '_>,
    images: Option<&Assets<Image>>,
    handle: Handle<EffectAsset>,
) -> bool {
    let Some(effect_assets) = hanabi.effect_assets.as_deref() else {
        return false;
    };
    let Some(asset) = effect_assets.get(&handle) else {
        return false;
    };
    let weather_ceiling = hanabi
        .weather_emitters
        .iter()
        .find_map(|m| m.images.first());
    let Some(material_images) =
        resolve_hanabi_material_images(asset, hanabi, images, weather_ceiling)
    else {
        return false;
    };

    let dormant = SpawnerSettings::once(0.0.into());
    let mut ec = commands.spawn((
        Name::new("PipelineWarmupMap"),
        PipelineWarmupProxy,
        ParticleEffect::new(handle),
        EffectSpawner::new(&dormant).with_active(false),
        Transform::IDENTITY,
        Visibility::Inherited,
        NoFrustumCulling,
        RenderLayers::layer(0),
    ));
    if !asset.properties().is_empty() {
        ec.insert(EffectProperties::default());
    }
    if !material_images.is_empty() {
        ec.insert(EffectMaterial {
            images: material_images,
        });
    }
    true
}

/// Spawns dormant `bevy_hanabi` warmup proxies (`spawn_count = 0`, `active = false`) for active
/// combat and/or weather [`EffectAsset`]s so their compute + render pipelines compile during
/// startup / loading instead of stalling mid-combat.
///
/// Only effects whose texture slots all resolve to real persistent [`Handle<Image>`]s are warmed,
/// ensuring we never populate `bevy_hanabi`'s `PropertyBindGroups` cache with throwaway textures.
pub(super) fn spawn_hanabi_warmup_proxies(
    commands: &mut Commands,
    hanabi: &HanabiWarmupAssets<'_, '_>,
    images: Option<&Assets<Image>>,
    include_combat: bool,
    include_weather: bool,
) -> usize {
    let handles = collect_hanabi_warmup_handles(hanabi, images, include_combat, include_weather);
    let mut spawned = 0usize;
    for handle in handles {
        if spawn_single_hanabi_warmup_proxy(commands, hanabi, images, handle) {
            spawned += 1;
        }
    }
    spawned
}
