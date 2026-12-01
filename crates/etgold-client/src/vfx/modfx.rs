//! Server-pk3 `.etgfx` presentation (#31 effects, #32 bindings, #33 atmosphere).
//!
//! [`ModFx`] holds the merged [`EtgfxSet`] of the mounted VFS (reloaded whenever the VFS
//! changes: connect, map change, finished download) and every `effect` compiled into a
//! `bevy_hanabi` [`EffectAsset`]. Only pure-listed pk3s contribute on `sv_pure 1` servers, so the
//! server owns this content; ET:Legacy ignores `.etgfx` files entirely.
//!
//! - [`spawn_mod_fx_system`] fires `on <event>` bindings from the stock [`SpawnVfxEvent`] stream
//!   and spawns their effects at the event origin.
//! - A binding's `suppress` list hides that stock effect for [`SUPPRESS_WINDOW_SECS`] within
//!   [`SUPPRESS_RADIUS`] units of where the binding fired, so `on gib { suppress blood }` hides
//!   the gib's own blood and `on blood { suppress blood }` hides the puff itself. The stock
//!   handlers ask [`ModFx::suppresses_vfx`] / [`ModFx::suppresses_decal`].
//! - [`ModFx::atmosphere_for_map`] feeds `atmosphere` blocks to the weather code.
//!
//! `cg_modEffects 0` turns all of it off (stock presentation only).
//!
//! The IR is id Tech 3 Z-up; effects are compiled into Bevy Y-up here, and [`SpawnVfxEvent`]
//! positions are already Bevy Y-up.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, AlphaMode as HanabiAlphaMode, Attribute, ColorBlendMask, ColorBlendMode,
    ColorOverLifetimeModifier, EffectAsset, EffectMaterial, EffectProperties, EffectSpawner,
    ExprWriter, Gradient, ImageSampleMapping, LinearDragModifier, OrientMode, OrientModifier,
    ParticleEffect, ParticleTextureModifier, ScalarType, SetAttributeModifier,
    SetPositionSphereModifier, SetVelocitySphereModifier, ShapeDimension, SimulationSpace,
    SizeOverLifetimeModifier, SlotDimension, SpawnerSettings, VectorType,
};
use etgold_cgame::etgfx::{
    AtmosphereDef, BlendMode, EffectDef, EtgfxEvent, EtgfxSet, Orientation, StockEffect,
    VelocityShape,
};

use crate::render::bsp_loader::MapVfsResource;
use crate::ui::CvarStore;
use crate::vfx::HanabiTextureBindGeneration;
use crate::vfx::decals::DecalKind;
use crate::vfx::particles::{
    EphemeralVfx, ExplosionKind, SpawnVfxEvent, VfxEntityRing, VfxQuality, scaled_burst_count,
};
use crate::vfx::sprites::{load_vfs_sprite, procedural_radial_sprite};

/// `cg_modEffects`: `1` (default) runs server `.etgfx` effects, bindings and atmosphere
/// overrides; `0` keeps stock presentation only.
pub const MOD_EFFECTS_CVAR: &str = "cg_modEffects";
/// Most `.etgfx` emitters alive at once; the oldest is dropped beyond this.
pub const MAX_MOD_FX_EMITTERS: usize = 64;
/// How long a fired binding's `suppress` list hides matching stock effects.
pub const SUPPRESS_WINDOW_SECS: f64 = 0.25;
/// How far (game units) from a fired binding its `suppress` list reaches.
pub const SUPPRESS_RADIUS: f32 = 192.0;
/// Upper bound of the per-event spread / count multiplier ([`EventOccurrence::power`]).
const MAX_POWER: f32 = 3.0;
/// Most simultaneous suppression windows kept (oldest dropped).
const MAX_SUPPRESS_WINDOWS: usize = 64;
/// Hard cap on one emitter's particle capacity.
const MAX_EMITTER_CAPACITY: u32 = 4096;
const POWER_PROP: &str = "power";
const DIR_PROP: &str = "dir";

/// One compiled `effect` block.
#[derive(Debug, Clone)]
struct CompiledEffect {
    asset: Handle<EffectAsset>,
    material: EffectMaterial,
    count: (u32, u32),
    capacity: u32,
    /// Seconds an emitter lives: its longest particle lifetime plus a margin.
    lifetime_secs: f32,
}

/// A fired binding's `suppress` list, live for [`SUPPRESS_WINDOW_SECS`].
#[derive(Debug, Clone)]
struct SuppressWindow {
    pos: Vec3,
    until: f64,
    stock: Vec<StockEffect>,
}

/// Merged `.etgfx` content of the mounted VFS and its compiled effects.
#[derive(Resource, Debug, Default)]
pub struct ModFx {
    vfs_key: usize,
    set: Arc<EtgfxSet>,
    effects: HashMap<String, CompiledEffect>,
    enabled: bool,
    /// Bumped whenever the set or `cg_modEffects` changes (atmosphere re-evaluation).
    generation: u64,
    windows: Vec<SuppressWindow>,
    now: f64,
}

impl ModFx {
    /// Whether `.etgfx` content is active (`cg_modEffects` on and something loaded).
    #[must_use]
    pub fn active(&self) -> bool {
        self.enabled && !self.set.is_empty()
    }

    fn lookup_effect(&self, name: &str) -> Option<&CompiledEffect> {
        if let Some(effect) = self.effects.get(name) {
            return Some(effect);
        }
        let needle = name.trim();
        self.effects
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(needle))
            .map(|(_, v)| v)
    }

    /// Returns `true` when `cg_modEffects` is enabled and a compiled `.etgfx` `effect` block with
    /// the given name (case-insensitive) is currently loaded.
    #[must_use]
    pub fn has_effect(&self, name: &str) -> bool {
        self.enabled && self.lookup_effect(name).is_some()
    }

    /// Spawns one named compiled `.etgfx` `effect` block directly (used by offline `--scene`
    /// synthetic `kind = "effect"` entities, #43). Returns the spawned [`Entity`] if found.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn_named_effect(
        &self,
        commands: &mut Commands,
        name: &str,
        pos_bevy: Vec3,
        dir_bevy: Vec3,
        power: f32,
        quality: VfxQuality,
        seed: &mut u32,
    ) -> Option<Entity> {
        if !self.enabled {
            return None;
        }
        let effect = self.lookup_effect(name)?;
        if !pos_bevy.is_finite() {
            return None;
        }
        let dir = dir_bevy.try_normalize().unwrap_or(Vec3::Y);
        let power = if power.is_finite() {
            power.clamp(0.1, MAX_POWER)
        } else {
            1.0
        };
        *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let (lo, hi) = effect.count;
        let pick = lo + (*seed >> 8) % (hi - lo + 1);
        let count = scaled_burst_count(pick as f32 * power, quality, effect.capacity);
        let props = EffectProperties::default().with_properties([
            (POWER_PROP.to_owned(), power.into()),
            (DIR_PROP.to_owned(), dir.into()),
        ]);
        let entity = commands
            .spawn((
                ParticleEffect::new(effect.asset.clone()),
                EffectSpawner::new(&SpawnerSettings::once(count.into())),
                props,
                effect.material.clone(),
                Transform::from_translation(pos_bevy),
                EphemeralVfx {
                    remaining_sec: effect.lifetime_secs,
                },
            ))
            .id();
        Some(entity)
    }

    /// Changes whenever the loaded set or `cg_modEffects` changes.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The atmosphere block overriding `map`'s weather, if any applies (#33).
    #[must_use]
    pub fn atmosphere_for_map(
        &self,
        map: &str,
        map_has_atmosphere: bool,
    ) -> Option<&AtmosphereDef> {
        if !self.enabled {
            return None;
        }
        self.set.atmosphere_for_map(map, map_has_atmosphere)
    }

    /// Whether a fired binding currently hides `stock` at `pos` (Bevy Y-up).
    #[must_use]
    pub fn suppresses(&self, stock: StockEffect, pos: Vec3) -> bool {
        self.active()
            && self.windows.iter().any(|w| {
                w.until >= self.now
                    && w.stock.contains(&stock)
                    && w.pos.distance_squared(pos) <= SUPPRESS_RADIUS * SUPPRESS_RADIUS
            })
    }

    /// Whether the stock handling of `event` is hidden by a fired binding.
    #[must_use]
    pub fn suppresses_vfx(&self, event: &SpawnVfxEvent) -> bool {
        stock_of(event).is_some_and(|(stock, pos)| self.suppresses(stock, pos))
    }

    /// Whether a stock decal of `kind` at `pos` is hidden by a fired binding (`blood`).
    #[must_use]
    pub fn suppresses_decal(&self, kind: DecalKind, pos: Vec3) -> bool {
        kind == DecalKind::Blood && self.suppresses(StockEffect::Blood, pos)
    }
}

/// One stock VFX occurrence seen as an `.etgfx` event.
#[derive(Debug, Clone, PartialEq)]
pub struct EventOccurrence {
    pub event: EtgfxEvent,
    /// Filter words the occurrence matches (`health`, `ammo`, `grenade`, ...).
    pub filters: Vec<&'static str>,
    /// Origin (Bevy Y-up).
    pub pos: Vec3,
    /// Event direction (Bevy Y-up, unit): surface normal or up.
    pub dir: Vec3,
    /// Spread / count multiplier (`1` = a standard grenade-sized event).
    pub power: f32,
}

/// Filter word of an explosion kind (`on explosion <word>`).
#[must_use]
pub const fn explosion_filter(kind: ExplosionKind) -> &'static str {
    match kind {
        ExplosionKind::Grenade => "grenade",
        ExplosionKind::Landmine => "landmine",
        ExplosionKind::Panzerfaust => "panzerfaust",
        ExplosionKind::Satchel => "satchel",
        ExplosionKind::Dynamite => "dynamite",
        ExplosionKind::Artillery => "artillery",
        ExplosionKind::Airstrike => "airstrike",
    }
}

/// The `.etgfx` event a stock VFX occurrence fires, if any. `death` / `spawn` have no client
/// VFX source yet.
#[must_use]
pub fn occurrence_of(event: &SpawnVfxEvent) -> Option<EventOccurrence> {
    let occ = match event {
        SpawnVfxEvent::ItemPickup { pos, health } => EventOccurrence {
            event: EtgfxEvent::ItemPickup,
            filters: vec![if *health { "health" } else { "ammo" }],
            pos: *pos,
            dir: Vec3::Y,
            power: 1.0,
        },
        SpawnVfxEvent::Explosion { pos, radius, kind } => EventOccurrence {
            event: EtgfxEvent::Explosion,
            filters: vec![explosion_filter(*kind)],
            pos: *pos,
            dir: Vec3::Y,
            power: (radius / 128.0).clamp(0.5, 3.0) * kind.scale_factor().clamp(0.5, 2.5),
        },
        SpawnVfxEvent::GibBurst { pos, normal, scale } => EventOccurrence {
            event: EtgfxEvent::Gib,
            filters: Vec::new(),
            pos: *pos,
            dir: *normal,
            power: scale.clamp(0.25, 2.0),
        },
        SpawnVfxEvent::PlayerGibs { chunks, .. } if !chunks.is_empty() => EventOccurrence {
            event: EtgfxEvent::Gib,
            filters: Vec::new(),
            pos: chunks.iter().map(|c| c.pos).sum::<Vec3>() / chunks.len() as f32,
            dir: Vec3::Y,
            power: 1.2,
        },
        SpawnVfxEvent::BloodPuff { pos, normal, scale } => EventOccurrence {
            event: EtgfxEvent::Blood,
            filters: Vec::new(),
            pos: *pos,
            dir: *normal,
            power: scale.clamp(0.25, 2.0),
        },
        _ => return None,
    };
    let dir = occ.dir.try_normalize().unwrap_or(Vec3::Y);
    (occ.pos.is_finite() && occ.power.is_finite()).then_some(EventOccurrence {
        dir,
        power: occ.power.clamp(0.1, MAX_POWER),
        ..occ
    })
}

/// The stock effect category and position of a stock VFX occurrence (for `suppress`).
#[must_use]
pub fn stock_of(event: &SpawnVfxEvent) -> Option<(StockEffect, Vec3)> {
    Some(match event {
        SpawnVfxEvent::BloodPuff { pos, .. } => (StockEffect::Blood, *pos),
        SpawnVfxEvent::GibBurst { pos, .. } => (StockEffect::Gibs, *pos),
        SpawnVfxEvent::PlayerGibs { chunks, .. } => (StockEffect::Gibs, chunks.first()?.pos),
        SpawnVfxEvent::Explosion { pos, .. } => (StockEffect::Explosion, *pos),
        SpawnVfxEvent::SmokePlume { pos, .. } | SpawnVfxEvent::SmokePuff { pos, .. } => {
            (StockEffect::Smoke, *pos)
        }
        SpawnVfxEvent::ImpactSparks { pos, .. } | SpawnVfxEvent::ToolSparks { pos, .. } => {
            (StockEffect::Sparks, *pos)
        }
        SpawnVfxEvent::WaterSplash { pos, .. } => (StockEffect::Splash, *pos),
        _ => return None,
    })
}

/// The image a `sprite` shader name samples: the first image stage of a scripted shader. The
/// name itself is tried next by the caller (implicit texture).
fn sprite_texture(shaders: &etgold_shader::ShaderLibrary, name: &str) -> Option<String> {
    shaders.get(name.trim()).and_then(|def| {
        def.stages
            .iter()
            .find_map(|stage| stage.map.as_ref().and_then(|m| m.primary_texture()))
            .map(str::to_owned)
    })
}

/// id Tech 3 Z-up vector to Bevy Y-up (`render::coords`).
const fn et_to_bevy(v: Vec3) -> Vec3 {
    Vec3::new(v.x, v.z, -v.y)
}

/// Builds the `bevy_hanabi` asset of one `effect` block, sampling the texture slot `slot`.
#[must_use]
pub fn build_effect_asset(def: &EffectDef, slot: &str, capacity: u32) -> EffectAsset {
    let writer = ExprWriter::new();
    let power = writer.add_property(POWER_PROP, 1.0.into());
    let dir = writer.add_property(DIR_PROP, Vec3::Y.into());

    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: (writer.lit(def.spawn_radius.max(0.01)) * writer.prop(power)).expr(),
        dimension: ShapeDimension::Volume,
    };
    let speed = def.velocity.speed();
    let speed_expr = || {
        writer
            .lit(speed.min)
            .uniform(writer.lit(speed.max.max(speed.min)))
            * writer.prop(power)
    };
    let velocity = match def.velocity {
        VelocityShape::Cone { half_angle_deg, .. } if half_angle_deg < 89.0 => {
            let spread = half_angle_deg.to_radians().tan();
            let jitter = writer.rand(VectorType::VEC3F) * writer.lit(2.0) - writer.lit(Vec3::ONE);
            Some(
                ((writer.prop(dir) + jitter * writer.lit(spread)).normalized() * speed_expr())
                    .expr(),
            )
        }
        VelocityShape::Direction { dir: d, .. } => {
            let d = et_to_bevy(d).try_normalize().unwrap_or(Vec3::Y);
            Some((writer.lit(d) * speed_expr()).expr())
        }
        // Spheres, and cones of 89° and wider, spray in every direction.
        VelocityShape::Sphere { .. } | VelocityShape::Cone { .. } => None,
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let lifetime = def.lifetime;
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer
            .lit(lifetime.min)
            .uniform(writer.lit(lifetime.max.max(lifetime.min)))
            .expr(),
    );
    let gravity = (def.gravity != 0.0)
        .then(|| AccelModifier::new(writer.lit(Vec3::new(0.0, def.gravity, 0.0)).expr()));
    let drag = (def.drag > 0.0).then(|| LinearDragModifier::new(writer.lit(def.drag).expr()));
    let sphere_velocity = velocity.is_none().then(|| SetVelocitySphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        speed: speed_expr().expr(),
    });
    // Keeps the rand node used even for fixed shapes so every effect has the same layout cost.
    let _ = writer.rand(ScalarType::Float);

    let mut module = writer.finish();
    module.add_texture_slot(slot, SlotDimension::D2);
    let texture_slot = module.texture_layout().get_slot_by_name(slot).unwrap_or(0) as u32;

    let mut color = Gradient::new();
    let keys = if def.gradient.is_empty() {
        &EffectDef::DEFAULT_GRADIENT[..]
    } else {
        &def.gradient[..]
    };
    for key in keys {
        color.add_key(key.t.clamp(0.0, 1.0), Vec4::from_array(key.rgba));
    }
    let mut size = Gradient::new();
    size.add_key(0.0, Vec3::splat(def.size.start));
    size.add_key(0.5, Vec3::splat(def.size.mid));
    size.add_key(1.0, Vec3::splat(def.size.end));

    let alpha_mode = match def.blend {
        BlendMode::Alpha => HanabiAlphaMode::Blend,
        BlendMode::Add => HanabiAlphaMode::Add,
        BlendMode::Premultiplied => HanabiAlphaMode::Premultiply,
        BlendMode::Multiply => HanabiAlphaMode::Multiply,
    };
    let orient = match def.orient {
        Orientation::Billboard => OrientMode::FaceCameraPosition,
        Orientation::AlongVelocity => OrientMode::AlongVelocity,
    };

    let mut asset = EffectAsset::new(capacity, SpawnerSettings::once(1.0.into()), module)
        .with_name(format!("etgfx:{}", def.name))
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(alpha_mode)
        .init(init_pos)
        .init(init_age)
        .init(init_lifetime);
    asset = match (velocity, sphere_velocity) {
        (Some(v), _) => asset.init(SetAttributeModifier::new(Attribute::VELOCITY, v)),
        (None, Some(s)) => asset.init(s),
        (None, None) => asset,
    };
    if let Some(gravity) = gravity {
        asset = asset.update(gravity);
    }
    if let Some(drag) = drag {
        asset = asset.update(drag);
    }
    asset
        .render(ColorOverLifetimeModifier {
            gradient: color,
            blend: ColorBlendMode::Overwrite,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size,
            screen_space_size: false,
        })
        .render(OrientModifier::new(orient))
        .render(ParticleTextureModifier {
            texture_slot,
            sample_mapping: ImageSampleMapping::Modulate,
        })
}

/// `Startup`: registers `cg_modEffects` (archived, default `1`).
pub fn register_mod_fx_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        let _ = cvars
            .0
            .register(MOD_EFFECTS_CVAR, "1", etgold_cvar::CvarFlags::ARCHIVE);
    }
}

/// `Update`: reloads `.etgfx` content whenever the mounted VFS changes, compiles its effects,
/// and applies `cg_modEffects`.
pub fn reload_mod_fx_system(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    vfs: Option<Res<MapVfsResource>>,
    cvars: Option<Res<CvarStore>>,
    mut modfx: ResMut<ModFx>,
    mut assets: ResMut<Assets<EffectAsset>>,
    mut images: ResMut<Assets<Image>>,
    mut bind_gen: Option<ResMut<HanabiTextureBindGeneration>>,
) {
    let now =
        crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    modfx.now = now;
    modfx.windows.retain(|w| w.until >= now);
    let enabled = cvars
        .as_deref()
        .and_then(|c| c.0.get_str(MOD_EFFECTS_CVAR))
        .is_none_or(|v| v.trim().parse::<f32>() != Ok(0.0));
    if enabled != modfx.enabled {
        modfx.enabled = enabled;
        modfx.generation += 1;
    }
    let key = vfs.as_deref().map_or(0, |v| Arc::as_ptr(&v.vfs) as usize);
    if key == modfx.vfs_key {
        return;
    }
    modfx.vfs_key = key;
    modfx.generation += 1;
    for old in modfx.effects.drain().map(|(_, e)| e) {
        assets.remove(&old.asset);
    }
    let Some(vfs) = vfs else {
        modfx.set = Arc::default();
        return;
    };
    let set = EtgfxSet::load_from_vfs(&vfs.vfs);
    if !set.is_empty() {
        info!(
            effects = set.effects().len(),
            atmospheres = set.atmospheres().len(),
            "loaded .etgfx mod scripts"
        );
    }
    let mut effects = HashMap::with_capacity(set.effects().len());
    for (idx, def) in set.effects().iter().enumerate() {
        let sprite = def
            .sprite
            .as_deref()
            .and_then(|name| {
                let texture = sprite_texture(&vfs.shaders, name);
                let candidates: Vec<&str> = texture.as_deref().into_iter().chain([name]).collect();
                let image = load_vfs_sprite(&vfs, &candidates, false);
                if image.is_none() {
                    warn!(effect = %def.name, sprite = name, "etgfx sprite not found, using a dot");
                }
                image
            })
            .unwrap_or_else(|| procedural_radial_sprite(0.1));
        let capacity = ((def.count.max as f32) * MAX_POWER).ceil() as u32;
        let capacity = capacity.clamp(1, MAX_EMITTER_CAPACITY);
        let slot = format!("etgold_etgfx_{idx}");
        effects.insert(
            def.name.clone(),
            CompiledEffect {
                asset: assets.add(build_effect_asset(def, &slot, capacity)),
                material: EffectMaterial {
                    images: vec![images.add(sprite)],
                },
                count: (def.count.min, def.count.max.max(def.count.min)),
                capacity,
                lifetime_secs: def.lifetime.max.max(def.lifetime.min) + 0.5,
            },
        );
    }
    modfx.set = Arc::new(set);
    modfx.effects = effects;
    if let Some(bind_gen) = bind_gen.as_deref_mut() {
        bind_gen.bump();
    }
}

/// `Update` (before the stock VFX handler): fires `.etgfx` bindings for this frame's stock VFX
/// events, spawning their effects and opening their `suppress` windows.
pub fn spawn_mod_fx_system(
    mut commands: Commands,
    mut events: MessageReader<SpawnVfxEvent>,
    mut modfx: ResMut<ModFx>,
    (quality, clock): (
        Option<Res<VfxQuality>>,
        Option<Res<crate::render::PresentationClock>>,
    ),
    mut ring: Local<Option<VfxEntityRing>>,
    (mut seed, mut last_clock_epoch): (Local<u32>, Local<u64>),
) {
    let epoch_reset =
        crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch);
    if epoch_reset {
        if let Some(ring) = ring.as_mut() {
            for entity in ring.drain() {
                commands.entity(entity).try_despawn();
            }
        }
        modfx.windows.clear();
        if let Some(s) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("modfx", 0))
        {
            *seed = s;
        }
    } else if *seed == 0
        && let Some(s) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("modfx", 0))
    {
        *seed = s;
    }
    if !modfx.active() {
        events.clear();
        return;
    }
    let quality = quality.as_deref().copied().unwrap_or_default();
    let ring = ring.get_or_insert_with(|| VfxEntityRing::new(MAX_MOD_FX_EMITTERS));
    let set = Arc::clone(&modfx.set);
    let now = modfx.now;
    for occ in events.read().filter_map(occurrence_of) {
        for binding in set.matching_bindings(occ.event, &occ.filters) {
            if !binding.suppress.is_empty() {
                if modfx.windows.len() >= MAX_SUPPRESS_WINDOWS {
                    modfx.windows.remove(0);
                }
                modfx.windows.push(SuppressWindow {
                    pos: occ.pos,
                    until: now + SUPPRESS_WINDOW_SECS,
                    stock: binding.suppress.clone(),
                });
            }
            for name in &binding.spawns {
                let Some(effect) = modfx.effects.get(name) else {
                    continue;
                };
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (lo, hi) = effect.count;
                let pick = lo + (*seed >> 8) % (hi - lo + 1);
                let count = pick as f32 * occ.power.min(MAX_POWER);
                let count = scaled_burst_count(count, quality, effect.capacity);
                let props = EffectProperties::default().with_properties([
                    (POWER_PROP.to_owned(), occ.power.into()),
                    (DIR_PROP.to_owned(), occ.dir.into()),
                ]);
                let entity = commands
                    .spawn((
                        ParticleEffect::new(effect.asset.clone()),
                        EffectSpawner::new(&SpawnerSettings::once(count.into())),
                        props,
                        effect.material.clone(),
                        Transform::from_translation(occ.pos),
                        EphemeralVfx {
                            remaining_sec: effect.lifetime_secs,
                        },
                    ))
                    .id();
                if let Some(evicted) = ring.push(entity) {
                    commands.entity(evicted).try_despawn();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pickups_explosions_gibs_and_blood_become_events() {
        let pickup = occurrence_of(&SpawnVfxEvent::ItemPickup {
            pos: Vec3::ONE,
            health: true,
        })
        .expect("pickup");
        assert_eq!(pickup.event, EtgfxEvent::ItemPickup);
        assert_eq!(pickup.filters, vec!["health"]);

        let blast = occurrence_of(&SpawnVfxEvent::Explosion {
            pos: Vec3::ZERO,
            radius: 128.0,
            kind: ExplosionKind::Dynamite,
        })
        .expect("explosion");
        assert_eq!(blast.filters, vec!["dynamite"]);
        assert!(blast.power > 1.0 && blast.power <= MAX_POWER);

        let blood = occurrence_of(&SpawnVfxEvent::BloodPuff {
            pos: Vec3::ZERO,
            normal: Vec3::ZERO,
            scale: 1.0,
        })
        .expect("blood");
        assert_eq!(blood.dir, Vec3::Y, "degenerate normals point up");
        assert!(
            occurrence_of(&SpawnVfxEvent::ItemPickup {
                pos: Vec3::NAN,
                health: false,
            })
            .is_none()
        );
    }

    #[test]
    fn suppression_is_local_and_short_lived() {
        let mut modfx = ModFx {
            enabled: true,
            set: Arc::new(EtgfxSet::from_sources([(
                "scripts/t.etgfx",
                "effect a { count 1 }\non gib { spawn a\nsuppress blood }",
            )])),
            now: 10.0,
            ..ModFx::default()
        };
        modfx.windows.push(SuppressWindow {
            pos: Vec3::ZERO,
            until: 10.2,
            stock: vec![StockEffect::Blood],
        });
        assert!(modfx.suppresses(StockEffect::Blood, Vec3::new(50.0, 0.0, 0.0)));
        assert!(!modfx.suppresses(StockEffect::Blood, Vec3::new(500.0, 0.0, 0.0)));
        assert!(!modfx.suppresses(StockEffect::Gibs, Vec3::ZERO));
        assert!(modfx.suppresses_decal(DecalKind::Blood, Vec3::ZERO));
        modfx.now = 11.0;
        assert!(!modfx.suppresses(StockEffect::Blood, Vec3::ZERO));
        modfx.now = 10.0;
        modfx.enabled = false;
        assert!(!modfx.suppresses(StockEffect::Blood, Vec3::ZERO));
    }

    #[test]
    fn effect_blocks_compile() {
        let set = EtgfxSet::from_sources([(
            "scripts/t.etgfx",
            "effect a { count 10 20\nvelocity cone 30 50 100\ngravity -200\ndrag 1\nblend add }\n\
             effect b { velocity direction 0 0 1 80\norient velocity }\n\
             effect c { color 0 1 0 0 1\ncolor 1 0 0 1 0 }",
        )]);
        assert_eq!(set.effects().len(), 3);
        for (i, def) in set.effects().iter().enumerate() {
            let asset = build_effect_asset(def, &format!("slot_{i}"), 64);
            assert_eq!(asset.capacity(), 64);
        }
    }
}
