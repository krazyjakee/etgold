//! Dormant `bevy_hanabi` warmup proxies for combat and weather effects (#348).

use std::collections::HashSet;

use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use bevy_hanabi::{
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ParticleEffect, SpawnerSettings,
};

use super::PipelineWarmupProxy;
use crate::vfx::particles::{VfxEffectPresets, VfxQuality};
use crate::vfx::soft_particles::{SOFT_DEPTH_SLOT, SoftParticleDepth};
use crate::vfx::sprites::VfxSpriteKind;
use crate::vfx::weather::{
    WEATHER_CEILING_SLOT, WeatherAssets, WeatherConfig, WeatherEmitter, WeatherKind,
};

/// Optional `bevy_hanabi` VFX resources warmed during Phase-2 map pipeline warmup (#348).
#[derive(SystemParam)]
pub struct HanabiWarmupAssets<'w, 's> {
    vfx_presets: Option<Res<'w, VfxEffectPresets>>,
    weather_assets: Option<Res<'w, WeatherAssets>>,
    weather_config: Option<Res<'w, WeatherConfig>>,
    vfx_quality: Option<Res<'w, VfxQuality>>,
    soft_depth: Option<Res<'w, SoftParticleDepth>>,
    effect_assets: Option<Res<'w, Assets<EffectAsset>>>,
    images: Option<Res<'w, Assets<Image>>>,
    weather_emitters: Query<'w, 's, &'static EffectMaterial, With<WeatherEmitter>>,
}

fn resolve_hanabi_slot_image(
    slot_name: &str,
    presets: Option<&VfxEffectPresets>,
    soft_depth: Option<&SoftParticleDepth>,
    weather_ceiling: Option<&Handle<Image>>,
) -> Option<Handle<Image>> {
    if slot_name == SOFT_DEPTH_SLOT {
        return soft_depth.and_then(|d| d.image.clone());
    }
    if slot_name == WEATHER_CEILING_SLOT {
        return weather_ceiling.cloned();
    }
    let sprites = &presets?.sprites;
    if slot_name == VfxSpriteKind::BloodCloud.slot_name() {
        Some(sprites.blood_cloud.clone())
    } else if slot_name == VfxSpriteKind::BloodSplat.slot_name() {
        Some(sprites.blood_splat.clone())
    } else if slot_name == VfxSpriteKind::SmokePuff.slot_name() {
        Some(sprites.smoke_puff.clone())
    } else if slot_name == VfxSpriteKind::GroundSplash.slot_name() {
        Some(sprites.ground_splash.clone())
    } else if slot_name == VfxSpriteKind::Spark.slot_name() {
        Some(sprites.spark.clone())
    } else if slot_name == VfxSpriteKind::ExplosionFire.slot_name() {
        Some(sprites.explosion_fire.clone())
    } else {
        None
    }
}

/// Spawns dormant `bevy_hanabi` warmup proxies (`spawn_count = 0`, `active = false`) for active
/// combat & weather [`EffectAsset`]s so their compute + render pipelines compile during the
/// loading screen instead of stalling mid-combat (#348).
///
/// Only effects whose texture slots all resolve to real persistent [`Handle<Image>`]s are warmed,
/// ensuring we never populate `bevy_hanabi`'s `PropertyBindGroups` cache with throwaway textures.
pub(super) fn spawn_hanabi_warmup_proxies(
    commands: &mut Commands,
    hanabi: &HanabiWarmupAssets<'_, '_>,
) -> usize {
    let Some(effect_assets) = hanabi.effect_assets.as_deref() else {
        return 0;
    };
    let quality = hanabi.vfx_quality.as_deref().copied().unwrap_or_default();
    let soft_depth_active = hanabi
        .soft_depth
        .as_deref()
        .is_some_and(|d| d.image.is_some());
    let weather_ceiling = hanabi
        .weather_emitters
        .iter()
        .find_map(|m| m.images.first());

    let mut handles: Vec<Handle<EffectAsset>> = Vec::new();
    if let Some(presets) = hanabi.vfx_presets.as_deref() {
        let fx = &presets.fx;
        handles.extend([
            presets.explosion_embers.clone(),
            presets.muzzle_flash_for(quality),
            presets.impact_sparks.clone(),
            presets.tool_sparks.clone(),
            presets.blood_puff_for(quality),
            presets.blood_droplets.clone(),
            presets.gib_burst_for(quality),
            fx.impact_dust.clone(),
            fx.impact_dirt.clone(),
            fx.impact_wood.clone(),
            fx.impact_snow.clone(),
            fx.impact_glass.clone(),
            fx.debris_tinted.clone(),
            fx.shockwave.clone(),
            fx.blast_dirt.clone(),
            fx.rocket_trail.clone(),
            fx.bubbles.clone(),
            fx.blood_trail.clone(),
            fx.water_spray.clone(),
            fx.water_column.clone(),
            fx.water_mist.clone(),
            fx.water_drips.clone(),
        ]);
        if soft_depth_active {
            handles.extend([
                presets.explosion_fireball_soft_depth.clone(),
                presets.flamethrower_jet_soft_depth.clone(),
                if quality.soft_particles_enabled() {
                    presets.smoke_covert_enhanced_soft_depth.clone()
                } else {
                    presets.smoke_covert_classic_soft_depth.clone()
                },
                presets.smoke_burning_tank_soft_depth.clone(),
                fx.blast_smoke_soft_depth.clone(),
                fx.smoke_puff_soft_depth.clone(),
                fx.smoke_column_soft_depth.clone(),
                fx.smoker_soft_depth.clone(),
                fx.pyro_smoke_soft_depth.clone(),
                fx.fire_soft_depth.clone(),
                fx.flame_stream_soft_depth.clone(),
            ]);
        } else {
            handles.extend([
                presets.fireball_for(quality),
                presets.flamethrower_for(quality),
                if quality.soft_particles_enabled() {
                    presets.smoke_covert_enhanced.clone()
                } else {
                    presets.smoke_covert_classic.clone()
                },
                presets.smoke_burning_tank.clone(),
                fx.blast_smoke.clone(),
                fx.smoke_puff.clone(),
                fx.smoke_column.clone(),
                fx.smoker.clone(),
                fx.pyro_smoke.clone(),
                fx.fire.clone(),
                fx.flame_stream.clone(),
            ]);
        }
    }
    if let Some(weather) = hanabi.weather_assets.as_deref() {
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

    let dormant = SpawnerSettings::once(0.0.into());
    let mut seen: HashSet<AssetId<EffectAsset>> = HashSet::new();
    let mut spawned = 0usize;
    for handle in handles {
        if !seen.insert(handle.id()) {
            continue;
        }
        let Some(asset) = effect_assets.get(&handle) else {
            continue;
        };
        let slots = &asset.module().texture_layout().layout;
        let mut material_images = Vec::with_capacity(slots.len());
        let mut all_slots_resolved = true;
        for slot in slots {
            let Some(img) = resolve_hanabi_slot_image(
                &slot.name,
                hanabi.vfx_presets.as_deref(),
                hanabi.soft_depth.as_deref(),
                weather_ceiling,
            ) else {
                all_slots_resolved = false;
                break;
            };
            if let Some(images) = hanabi.images.as_deref()
                && !images.contains(&img)
            {
                all_slots_resolved = false;
                break;
            }
            material_images.push(img);
        }
        if !all_slots_resolved {
            continue;
        }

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
        spawned += 1;
    }
    spawned
}
