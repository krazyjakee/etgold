//! Seasonal themes (#20 / #21): the Christmas mode's client-only presentation layer.
//!
//! `cg_seasonal` (`0` off, `1` auto, `2` always) turns the theme on; `auto` follows the
//! 15 December – 6 January window (UTC date), and is also on whenever the connected server sets
//! the serverinfo key `etgold_season xmas`. While it is on:
//!
//! - health / ammo pickups burst into glitter and confetti, like a present being torn open,
//! - explosions throw an extra layer of confetti and glitter on top of the stock blast,
//! - blood is off (`cg_showblood` is overridden, not rewritten) and gibs burst into tinsel,
//! - maps without weather of their own get a light snowfall (respecting
//!   `cg_atmosphericEffects`).
//!
//! These are effects the client draws for itself, so they run on every server. Model and texture
//! swaps (hats, presents, sleigh; later phases) must check [`SeasonalTheme::model_swaps_allowed`],
//! which keeps them off on `sv_pure 1` servers unless the server opts in with the serverinfo key
//! `etgold_season xmas`.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use bevy::prelude::*;
use bevy_hanabi::{
    AccelModifier, Attribute, ColorBlendMask, ColorBlendMode, ColorOverLifetimeModifier,
    EffectAsset, EffectMaterial, EffectProperties, EffectSpawner, ExprWriter, Gradient,
    LinearDragModifier, OrientMode, OrientModifier, ParticleEffect, ScalarType,
    SetAttributeModifier, SetPositionSphereModifier, SetVelocitySphereModifier, ShapeDimension,
    SimulationSpace, SizeOverLifetimeModifier, SpawnerSettings, WriterExpr,
};
use etgold_cgame::CS_SERVERINFO;
use etgold_net::NetClient;
use etgold_vfs::Vfs;

use crate::bridge::ClientGameSession;
use crate::bridge::world::info_value;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::ui::CvarStore;
use crate::vfx::gore::GoreSettings;
use crate::vfx::particles::{
    EphemeralVfx, SpawnVfxEvent, VfxEffectPresets, VfxEntityRing, VfxQuality, scaled_burst_count,
};
use crate::vfx::sprites::{VfxSpriteKind, attach_sprite_slot};
use crate::vfx::weather::{
    ATMOSPHERIC_EFFECTS_CVAR, WeatherConfig, WeatherKind, atmospheric_effects_scale,
};

/// `cg_seasonal`: `0` off, `1` auto (date window), `2` always on.
pub const SEASONAL_CVAR: &str = "cg_seasonal";
/// Serverinfo key a `sv_pure 1` server sets (`etgold_season xmas`) to allow seasonal model swaps.
pub const SERVER_OPT_IN_KEY: &str = "etgold_season";
/// Snow density (as a [`WeatherConfig::intensity`]) of the seasonal snowfall on dry maps.
pub const SEASONAL_SNOW_INTENSITY: f32 = 0.35;
/// Most seasonal burst emitters alive at once; the oldest is dropped beyond this.
pub const MAX_SEASONAL_BURSTS: usize = 48;
/// How often (seconds) the `auto` mode re-reads the date.
const DATE_RECHECK_SECS: f64 = 60.0;
/// Initial-stage property scaling a burst's spread and speed.
const POWER_PROP: &str = "power";

/// The `cg_seasonal` setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeasonalMode {
    /// Never.
    Off,
    /// Inside the seasonal date window only.
    Auto,
    /// Always the Christmas theme.
    Christmas,
}

impl SeasonalMode {
    /// Parses `cg_seasonal` (`0` / `off`, `1` / `auto`, `2` / `xmas`); anything else is `Auto`.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        let v = value.trim();
        if v == "0" || v.eq_ignore_ascii_case("off") {
            Self::Off
        } else if v == "2" || v.eq_ignore_ascii_case("xmas") || v.eq_ignore_ascii_case("christmas")
        {
            Self::Christmas
        } else {
            Self::Auto
        }
    }
}

/// Whether `month` / `day` falls in the Christmas window (15 December – 6 January inclusive).
#[must_use]
pub const fn in_christmas_window(month: u32, day: u32) -> bool {
    (month == 12 && day >= 15) || (month == 1 && day <= 6)
}

/// `(year, month, day)` of the proleptic Gregorian date `days` after 1970-01-01
/// (Howard Hinnant's `civil_from_days`).
#[must_use]
pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Whether today (UTC) is inside the Christmas window; `false` if the clock is before 1970.
fn christmas_today() -> bool {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .is_some_and(|d| {
            let (_, month, day) = civil_from_days((d.as_secs() / 86_400) as i64);
            in_christmas_window(month, day)
        })
}

/// The active seasonal theme, read by effects now and by model swaps in later phases.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SeasonalTheme {
    /// The Christmas theme is on (`cg_seasonal` + date window).
    pub christmas: bool,
    /// Seasonal model / texture swaps may be shown: the theme is on and the server is not
    /// `sv_pure 1`, or it opted in with `etgold_season xmas`. Always allowed offline.
    pub model_swaps_allowed: bool,
}

/// Whether the current server lets seasonal model swaps show (see [`SeasonalTheme`]).
#[must_use]
pub fn server_allows_model_swaps(session: Option<&ClientGameSession>) -> bool {
    let Some(session) = session else {
        return true;
    };
    !session.vfs.as_deref().is_some_and(Vfs::is_pure) || server_requests_christmas(session)
}

/// Whether the connected server's serverinfo sets `etgold_season xmas`.
#[must_use]
pub fn server_requests_christmas(session: &ClientGameSession) -> bool {
    session
        .net
        .as_ref()
        .and_then(NetClient::gamestate)
        .and_then(|gs| gs.configstrings.get(&CS_SERVERINFO))
        .and_then(|info| info_value(info, SERVER_OPT_IN_KEY))
        .is_some_and(is_christmas_value)
}

/// `xmas` / `christmas`, ignoring case, blanks and `^N` colour codes (admins may paste coloured
/// values). Allocation-free: it runs every frame while connected.
#[must_use]
pub fn is_christmas_value(value: &str) -> bool {
    let mut plain = [0u8; 9];
    let mut len = 0;
    let mut bytes = value.bytes();
    while let Some(b) = bytes.next() {
        if b == b'^' {
            bytes.next();
        } else if !b.is_ascii_whitespace() {
            let Some(slot) = plain.get_mut(len) else {
                return false;
            };
            *slot = b.to_ascii_lowercase();
            len += 1;
        }
    }
    matches!(&plain[..len], b"xmas" | b"christmas")
}

/// Seasonal particle effect assets.
#[derive(Resource, Debug, Clone)]
pub struct SeasonalEffects {
    /// Tumbling paper confetti in red / green / gold / silver.
    pub confetti: Handle<EffectAsset>,
    /// Twinkling additive glitter sparks.
    pub glitter: Handle<EffectAsset>,
}

/// Seasonal theme systems, added by [`crate::vfx::EtVfxPlugin`].
pub struct SeasonalPlugin;

impl Plugin for SeasonalPlugin {
    fn build(&self, app: &mut App) {
        use crate::vfx::{gore, particles, weather};
        app.init_resource::<SeasonalTheme>()
            .add_systems(
                Startup,
                (register_seasonal_cvars_system, init_seasonal_effects),
            )
            .add_systems(
                Update,
                (
                    update_seasonal_theme_system,
                    apply_seasonal_gore_system
                        .after(update_seasonal_theme_system)
                        .after(gore::sync_gore_settings_system)
                        .before(particles::handle_spawn_vfx_events),
                    seasonal_snow_system
                        .after(update_seasonal_theme_system)
                        .after(weather::update_atmosphere_system)
                        .before(weather::tick_weather_particles),
                    spawn_seasonal_bursts_system.after(update_seasonal_theme_system),
                ),
            )
            .add_systems(
                Startup,
                (
                    crate::render::seasonal_hat::init_santa_hat_asset,
                    crate::render::seasonal_props::init_seasonal_prop_assets,
                ),
            )
            .add_systems(
                PostUpdate,
                (
                    crate::render::seasonal_hat::sync_seasonal_hats_system,
                    crate::render::seasonal_props::sync_seasonal_props_system,
                )
                    .before(crate::bridge::world::sync_live_entities_system),
            );
    }
}

/// `Startup`: registers `cg_seasonal` (archived, default `1` = auto).
pub fn register_seasonal_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        let _ = cvars
            .0
            .register(SEASONAL_CVAR, "1", etgold_cvar::CvarFlags::ARCHIVE);
    }
}

/// `Startup`: builds the seasonal particle effects.
pub fn init_seasonal_effects(mut commands: Commands, mut effects: ResMut<Assets<EffectAsset>>) {
    commands.insert_resource(SeasonalEffects {
        confetti: effects.add(build_confetti_effect()),
        glitter: effects.add(build_glitter_effect()),
    });
}

/// `Update`: resolves [`SeasonalTheme`] from `cg_seasonal`, the date and the server.
pub fn update_seasonal_theme_system(
    time: Res<Time>,
    cvars: Option<Res<CvarStore>>,
    session: Option<Res<ClientGameSession>>,
    mut theme: ResMut<SeasonalTheme>,
    mut date: Local<Option<(f64, bool)>>,
) {
    let mode = cvars
        .as_deref()
        .and_then(|c| c.0.get_str(SEASONAL_CVAR))
        .map_or(SeasonalMode::Auto, SeasonalMode::parse);
    let christmas = match mode {
        SeasonalMode::Off => false,
        SeasonalMode::Christmas => true,
        SeasonalMode::Auto => {
            let now = time.elapsed_secs_f64();
            let in_window = match *date {
                Some((checked, active)) if now - checked < DATE_RECHECK_SECS => active,
                _ => {
                    let active = christmas_today();
                    *date = Some((now, active));
                    active
                }
            };
            in_window || session.as_deref().is_some_and(server_requests_christmas)
        }
    };
    let next = SeasonalTheme {
        christmas,
        model_swaps_allowed: christmas && server_allows_model_swaps(session.as_deref()),
    };
    if *theme != next {
        if theme.christmas != next.christmas {
            tracing::info!(christmas = next.christmas, "seasonal theme changed");
        }
        *theme = next;
    }
}

/// `Update`: no blood while the Christmas theme is on (gibs burst into tinsel instead). The
/// cvars stay untouched; the real gore settings come back when the theme ends.
pub fn apply_seasonal_gore_system(
    theme: Res<SeasonalTheme>,
    cvars: Option<Res<CvarStore>>,
    mut gore: ResMut<GoreSettings>,
    mut overriding: Local<bool>,
) {
    if theme.christmas {
        if gore.show_blood {
            gore.show_blood = false;
        }
        *overriding = true;
    } else if std::mem::take(&mut *overriding)
        && let Some(cvars) = cvars
    {
        *gore = GoreSettings::from_cvars(&cvars.0);
    }
}

/// Map identity and whether the seasonal snowfall was switched on for it.
#[derive(Debug, Default)]
pub struct SeasonalSnowState {
    map_key: usize,
    forced: bool,
}

/// `Update`: a light snowfall on maps without weather of their own while the theme is on.
pub fn seasonal_snow_system(
    theme: Res<SeasonalTheme>,
    cvars: Option<Res<CvarStore>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut config: ResMut<WeatherConfig>,
    mut state: Local<SeasonalSnowState>,
) {
    let key = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |b| Arc::as_ptr(b) as usize);
    if key != state.map_key {
        // A new map brings a fresh `WeatherConfig`; its own weather is never ours to clear.
        state.map_key = key;
        state.forced = false;
    }
    let scale = cvars
        .as_deref()
        .and_then(|c| c.0.get_str(ATMOSPHERIC_EFFECTS_CVAR))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .map_or(1.0, atmospheric_effects_scale);
    let want = theme.christmas && key != 0 && scale > 0.0;
    if want && (config.kind == WeatherKind::None || state.forced) {
        let intensity = SEASONAL_SNOW_INTENSITY * scale;
        if config.kind != WeatherKind::Snow || (config.intensity - intensity).abs() > 1e-3 {
            config.kind = WeatherKind::Snow;
            config.intensity = intensity;
        }
        state.forced = true;
    } else if !want && std::mem::take(&mut state.forced) && config.kind == WeatherKind::Snow {
        config.kind = WeatherKind::None;
    }
}

/// Burst flavours, all in Bevy Y-up.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Burst {
    pos: Vec3,
    /// Spread / speed multiplier.
    power: f32,
    confetti: f32,
    glitter: f32,
}

/// The seasonal burst for one stock VFX event, if it gets one.
fn burst_for(event: &SpawnVfxEvent) -> Option<Burst> {
    let burst = match event {
        // The player's origin is about waist height; open the present a little above it.
        SpawnVfxEvent::ItemPickup { pos, health } => Burst {
            pos: *pos + Vec3::Y * 12.0,
            power: if *health { 1.0 } else { 0.75 },
            confetti: if *health { 70.0 } else { 40.0 },
            glitter: if *health { 90.0 } else { 50.0 },
        },
        SpawnVfxEvent::Explosion { pos, radius, kind } => {
            let s = (radius / 128.0).clamp(0.5, 3.0) * kind.scale_factor().clamp(0.5, 2.5);
            Burst {
                pos: *pos + Vec3::Y * 8.0,
                power: 1.0 + 0.6 * s,
                confetti: 90.0 * s,
                glitter: 60.0 * s,
            }
        }
        SpawnVfxEvent::GibBurst { pos, scale, .. } => Burst {
            pos: *pos,
            power: 0.9,
            confetti: 60.0 * scale.clamp(0.25, 2.0),
            glitter: 40.0 * scale.clamp(0.25, 2.0),
        },
        SpawnVfxEvent::PlayerGibs { chunks, .. } if !chunks.is_empty() => {
            let centroid = chunks.iter().map(|c| c.pos).sum::<Vec3>() / chunks.len() as f32;
            Burst {
                pos: centroid,
                power: 1.2,
                confetti: 110.0,
                glitter: 70.0,
            }
        }
        _ => return None,
    };
    burst.pos.is_finite().then_some(burst)
}

/// `Update`: seasonal confetti / glitter bursts on pickups, explosions and gibs.
pub fn spawn_seasonal_bursts_system(
    mut commands: Commands,
    theme: Res<SeasonalTheme>,
    mut events: MessageReader<SpawnVfxEvent>,
    effects: Option<Res<SeasonalEffects>>,
    presets: Option<Res<VfxEffectPresets>>,
    quality: Option<Res<VfxQuality>>,
    mut ring: Local<Option<VfxEntityRing>>,
) {
    let (true, Some(effects)) = (theme.christmas, effects) else {
        events.clear();
        return;
    };
    let quality = quality.as_deref().copied().unwrap_or_default();
    let ring = ring.get_or_insert_with(|| VfxEntityRing::new(MAX_SEASONAL_BURSTS));
    let glitter_material = presets.as_deref().map(|p| EffectMaterial {
        images: vec![p.sprites.spark.clone()],
    });
    for burst in events.read().filter_map(burst_for) {
        let props = || {
            EffectProperties::default()
                .with_properties([(POWER_PROP.to_owned(), burst.power.into())])
        };
        let confetti = commands
            .spawn((
                ParticleEffect::new(effects.confetti.clone()),
                EffectSpawner::new(&SpawnerSettings::once(
                    scaled_burst_count(burst.confetti, quality, CONFETTI_CAPACITY).into(),
                )),
                props(),
                Transform::from_translation(burst.pos),
                EphemeralVfx { remaining_sec: 5.0 },
            ))
            .id();
        let mut glitter = commands.spawn((
            ParticleEffect::new(effects.glitter.clone()),
            EffectSpawner::new(&SpawnerSettings::once(
                scaled_burst_count(burst.glitter, quality, GLITTER_CAPACITY).into(),
            )),
            props(),
            Transform::from_translation(burst.pos),
            EphemeralVfx { remaining_sec: 3.2 },
        ));
        if let Some(material) = glitter_material.clone() {
            glitter.insert(material);
        }
        let glitter = glitter.id();
        for entity in [confetti, glitter] {
            if let Some(evicted) = ring.push(entity) {
                commands.entity(evicted).try_despawn();
            }
        }
    }
}

const CONFETTI_CAPACITY: u32 = 384;
const GLITTER_CAPACITY: u32 = 256;

/// `rgb` lit at full alpha.
fn rgba(writer: &ExprWriter, rgb: [f32; 3]) -> WriterExpr {
    writer.lit(Vec4::new(rgb[0], rgb[1], rgb[2], 1.0))
}

/// One of four festive colours picked by `pick` (uniform `0..1`): red, green, gold, silver.
fn festive_color(writer: &ExprWriter, pick: WriterExpr, [r, g, y, s]: [[f32; 3]; 4]) -> WriterExpr {
    let red_green = rgba(writer, r).mix(rgba(writer, g), pick.clone().step(writer.lit(0.25)));
    let with_gold = red_green.mix(rgba(writer, y), pick.clone().step(writer.lit(0.5)));
    with_gold.mix(rgba(writer, s), pick.step(writer.lit(0.75)))
}

/// Paper confetti: flat tumbling rectangles that flutter down under drag.
#[must_use]
pub fn build_confetti_effect() -> EffectAsset {
    let writer = ExprWriter::new();
    let power = writer.add_property(POWER_PROP, 1.0.into());
    let init_pick =
        SetAttributeModifier::new(Attribute::F32_0, writer.rand(ScalarType::Float).expr());
    let init_spin = SetAttributeModifier::new(
        Attribute::F32_1,
        writer.lit(4.0).uniform(writer.lit(11.0)).expr(),
    );
    let init_phase = SetAttributeModifier::new(
        Attribute::F32_2,
        writer
            .lit(0.0)
            .uniform(writer.lit(std::f32::consts::TAU))
            .expr(),
    );
    let init_color = SetAttributeModifier::new(
        Attribute::HDR_COLOR,
        festive_color(
            &writer,
            writer.attr(Attribute::F32_0),
            [
                [0.95, 0.06, 0.08],
                [0.05, 0.7, 0.18],
                [1.35, 1.0, 0.25],
                [1.2, 1.2, 1.3],
            ],
        )
        .expr(),
    );
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: (writer.lit(4.0) * writer.prop(power)).expr(),
        dimension: ShapeDimension::Volume,
    };
    // Velocity points away from a centre below the burst, so the fountain leans upwards.
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::new(0.0, -3.0, 0.0)).expr(),
        speed: (writer.lit(90.0).uniform(writer.lit(260.0)) * writer.prop(power)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(2.6).uniform(writer.lit(4.4)).expr(),
    );
    let gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -170.0, 0.0)).expr());
    let drag = LinearDragModifier::new(writer.lit(2.6).expr());
    // Flipping paper: the quad's height swings through zero as it tumbles.
    let flip = (writer.attr(Attribute::AGE) * writer.attr(Attribute::F32_1)
        + writer.attr(Attribute::F32_2))
    .sin()
    .abs();
    let update_size = SetAttributeModifier::new(
        Attribute::SIZE3,
        writer
            .lit(1.7)
            .vec3(flip * writer.lit(1.1) + writer.lit(0.08), writer.lit(1.0))
            .expr(),
    );
    let rotation = (writer.attr(Attribute::F32_2)
        + writer.attr(Attribute::AGE) * writer.attr(Attribute::F32_1) * writer.lit(0.35))
    .expr();
    let mut fade = Gradient::new();
    fade.add_key(0.0, Vec4::ONE);
    fade.add_key(0.8, Vec4::ONE);
    fade.add_key(1.0, Vec4::new(1.0, 1.0, 1.0, 0.0));

    EffectAsset::new(
        CONFETTI_CAPACITY,
        SpawnerSettings::once(60.0.into()),
        writer.finish(),
    )
    .with_name("et_seasonal_confetti")
    .with_simulation_space(SimulationSpace::Global)
    .init(init_pick)
    .init(init_spin)
    .init(init_phase)
    .init(init_color)
    .init(init_pos)
    .init(init_vel)
    .init(init_age)
    .init(init_lifetime)
    .update(gravity)
    .update(drag)
    .update(update_size)
    .render(ColorOverLifetimeModifier {
        gradient: fade,
        blend: ColorBlendMode::Modulate,
        mask: ColorBlendMask::RGBA,
    })
    .render(OrientModifier::new(OrientMode::FaceCameraPosition).with_rotation(rotation))
}

/// Glitter: additive sparks that twinkle as they drift down.
#[must_use]
pub fn build_glitter_effect() -> EffectAsset {
    let writer = ExprWriter::new();
    let power = writer.add_property(POWER_PROP, 1.0.into());
    let init_pick =
        SetAttributeModifier::new(Attribute::F32_0, writer.rand(ScalarType::Float).expr());
    let init_twinkle = SetAttributeModifier::new(
        Attribute::F32_1,
        writer.lit(9.0).uniform(writer.lit(22.0)).expr(),
    );
    let init_pos = SetPositionSphereModifier {
        center: writer.lit(Vec3::ZERO).expr(),
        radius: (writer.lit(6.0) * writer.prop(power)).expr(),
        dimension: ShapeDimension::Volume,
    };
    let init_vel = SetVelocitySphereModifier {
        center: writer.lit(Vec3::new(0.0, -2.0, 0.0)).expr(),
        speed: (writer.lit(30.0).uniform(writer.lit(150.0)) * writer.prop(power)).expr(),
    };
    let init_age = SetAttributeModifier::new(Attribute::AGE, writer.lit(0.0).expr());
    let init_lifetime = SetAttributeModifier::new(
        Attribute::LIFETIME,
        writer.lit(1.2).uniform(writer.lit(2.8)).expr(),
    );
    let gravity = AccelModifier::new(writer.lit(Vec3::new(0.0, -60.0, 0.0)).expr());
    let drag = LinearDragModifier::new(writer.lit(3.2).expr());
    let twinkle = writer.lit(0.25)
        + writer.lit(0.75)
            * (writer.attr(Attribute::AGE) * writer.attr(Attribute::F32_1))
                .sin()
                .abs();
    let update_color = SetAttributeModifier::new(
        Attribute::HDR_COLOR,
        (festive_color(
            &writer,
            writer.attr(Attribute::F32_0),
            [
                [3.2, 0.35, 0.3],
                [0.45, 2.6, 0.7],
                [3.4, 2.4, 0.7],
                [3.0, 3.0, 3.3],
            ],
        ) * twinkle)
            .expr(),
    );
    let mut fade = Gradient::new();
    fade.add_key(0.0, Vec4::ONE);
    fade.add_key(0.7, Vec4::ONE);
    fade.add_key(1.0, Vec4::new(1.0, 1.0, 1.0, 0.0));
    let mut size = Gradient::new();
    size.add_key(0.0, Vec3::splat(1.6));
    size.add_key(0.6, Vec3::splat(1.1));
    size.add_key(1.0, Vec3::splat(0.2));
    let mut module = writer.finish();
    let sprite = attach_sprite_slot(&mut module, VfxSpriteKind::Spark);

    EffectAsset::new(GLITTER_CAPACITY, SpawnerSettings::once(60.0.into()), module)
        .with_name("et_seasonal_glitter")
        .with_simulation_space(SimulationSpace::Global)
        .with_alpha_mode(bevy_hanabi::AlphaMode::Add)
        .init(init_pick)
        .init(init_twinkle)
        .init(init_pos)
        .init(init_vel)
        .init(init_age)
        .init(init_lifetime)
        .update(gravity)
        .update(drag)
        .update(update_color)
        .render(ColorOverLifetimeModifier {
            gradient: fade,
            blend: ColorBlendMode::Modulate,
            mask: ColorBlendMask::RGBA,
        })
        .render(SizeOverLifetimeModifier {
            gradient: size,
            screen_space_size: false,
        })
        .render(OrientModifier::new(OrientMode::FaceCameraPosition))
        .render(sprite)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn christmas_window_runs_from_15_december_to_6_january() {
        assert!(!in_christmas_window(12, 14));
        assert!(in_christmas_window(12, 15));
        assert!(in_christmas_window(12, 31));
        assert!(in_christmas_window(1, 1));
        assert!(in_christmas_window(1, 6));
        assert!(!in_christmas_window(1, 7));
        assert!(!in_christmas_window(7, 20));
    }

    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        // 2026-12-15 and 2027-01-06.
        assert_eq!(civil_from_days(20_802), (2026, 12, 15));
        assert_eq!(civil_from_days(20_824), (2027, 1, 6));
    }

    #[test]
    fn seasonal_mode_parses_numbers_and_names() {
        assert_eq!(SeasonalMode::parse("0"), SeasonalMode::Off);
        assert_eq!(SeasonalMode::parse(" OFF "), SeasonalMode::Off);
        assert_eq!(SeasonalMode::parse("1"), SeasonalMode::Auto);
        assert_eq!(SeasonalMode::parse("2"), SeasonalMode::Christmas);
        assert_eq!(SeasonalMode::parse("Xmas"), SeasonalMode::Christmas);
        assert_eq!(SeasonalMode::parse("garbage"), SeasonalMode::Auto);
    }

    #[test]
    fn server_season_value_ignores_case_blanks_and_colour_codes() {
        assert!(is_christmas_value("xmas"));
        assert!(is_christmas_value("xmas^7"));
        assert!(is_christmas_value(" XMAS "));
        assert!(is_christmas_value("^1Christmas"));
        assert!(!is_christmas_value(""));
        assert!(!is_christmas_value("halloween"));
    }

    #[test]
    fn offline_play_always_allows_model_swaps() {
        assert!(server_allows_model_swaps(None));
    }

    #[test]
    fn bursts_follow_pickups_explosions_and_gibs_only() {
        let health = burst_for(&SpawnVfxEvent::ItemPickup {
            pos: Vec3::ZERO,
            health: true,
        })
        .expect("health pickup bursts");
        let ammo = burst_for(&SpawnVfxEvent::ItemPickup {
            pos: Vec3::ZERO,
            health: false,
        })
        .expect("ammo pickup bursts");
        assert!(health.confetti > ammo.confetti);
        assert!(
            burst_for(&SpawnVfxEvent::GibBurst {
                pos: Vec3::ONE,
                normal: Vec3::Y,
                scale: 1.0,
            })
            .is_some()
        );
        assert!(
            burst_for(&SpawnVfxEvent::ItemPickup {
                pos: Vec3::NAN,
                health: true,
            })
            .is_none()
        );
        assert!(
            burst_for(&SpawnVfxEvent::PlayerGibs {
                chunks: Vec::new(),
                on_fire: false,
            })
            .is_none()
        );
    }
}
