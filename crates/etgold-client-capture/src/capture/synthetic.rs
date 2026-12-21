//! Offline synthetic scene entity & weather injection for `--scene` captures (#43).
//!
//! Feeds Bevy-free [`SyntheticSceneBundle`] records from `etgold-cgame` into the exact same
//! `CGameState` configstrings, `CGameRuntime::latest_entities()`, `LiveFrame`, `vfx::routing`,
//! `vfx::entity_fx`, `vfx::modfx`, `vfx::weather`, and `bridge::world` pipeline used by live
//! server play — without touching `etgold-net` or `etgold-physics`.

use std::collections::HashSet;
use std::sync::Arc;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_cgame::{
    SceneEntity, SceneWeather, SceneWeatherKind, SyntheticSceneBundle, WeaponId,
    build_continuous_effect_entity, build_synthetic_fire_shot, build_synthetic_scene,
    emit_builtin_scene_effect, resolve_character_anim, stock_character_path,
};
use etgold_models::animscript::BodyPart;
use tracing::{debug, warn};

use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::PresentationClock;
use crate::render::bsp_loader::MapVfsResource;
use crate::render::characters::CharacterCache;
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::weapons::MuzzleAnchors;
use crate::vfx::modfx::ModFx;
use crate::vfx::particles::VfxQuality;
use crate::vfx::weather::{SceneWeatherOverride, WeatherKind};

/// Base timestamp (ms) added to `scene_time_ms` when synthesizing `LiveFrame::cg_time_ms`,
/// keeping `cg_time_ms` strictly positive so weapon flash and smoke-plume age deltas never
/// underflow at `scene_time_ms == 0`.
const SYNTHETIC_BASE_TIME_MS: i32 = 10_000;
/// Periodic firing cadence (ms) for `firing = true` non-flamethrower synthetic players while
/// time advances (`FixedStep` or `Live` mode).
const SYNTHETIC_FIRE_CADENCE_MS: u64 = 120;

/// Runtime state for offline synthetic scene entities (`[[entity]]`) and `[weather]` (#43).
#[derive(Resource, Default)]
pub(super) struct SyntheticSceneState {
    /// Active weather override for the current scene shot.
    weather: Option<SceneWeather>,
    /// Last weather override actually written into [`SceneWeatherOverride`], so `None` does not
    /// clobber map-scenario snow managed by `bridge::scenario::sync_scene`.
    applied_weather: Option<SceneWeather>,
    /// Synthesized Bevy-free bundle for the current shot (`None` when shot has no `[[entity]]`).
    bundle: Option<SyntheticSceneBundle>,
    /// Configstring indices currently installed in `session.cgame.state`.
    applied_configstrings: Vec<u16>,
    /// Whether `session.cgame.state` configstrings must be refreshed from `bundle`.
    configstrings_dirty: bool,
    /// Whether `session.cgame.latest_entities` currently holds synthetic entities.
    has_injected_entities: bool,
    /// Whether `.char` animations and model/skin VFS existence have been validated for this shot.
    assets_validated: bool,
    /// Per-effect trigger flags parallel to `bundle.effects` (reset on clock epoch reset).
    effects_fired: Vec<bool>,
    /// Per-player last fire timestamp (`scene_time_ms`) parallel to `bundle.players`.
    player_last_fire_ms: Vec<Option<u64>>,
    /// Direct `.etgfx` entities spawned via [`ModFx::spawn_named_effect`] during the current shot.
    spawned_modfx: Vec<Entity>,
    /// Whether `spawned_modfx` should be despawned on the next pass.
    needs_modfx_cleanup: bool,
    /// Frames elapsed since shot activation or last [`PresentationClock`] epoch reset.
    frames_since_epoch: u32,
    /// Elapsed milliseconds in `Live` (non-deterministic) clock mode since shot activation.
    live_elapsed_ms: f64,
    /// Deterministic PRNG state for direct `.etgfx` effect spawns.
    modfx_seed: u32,
    /// Warnings generated for the active shot, drained into `SceneManifestEntry::warnings`.
    pending_warnings: Vec<String>,
    /// Deduplication set for `pending_warnings` within the active shot.
    seen_warnings: HashSet<String>,
}

impl SyntheticSceneState {
    /// Activates synthetic entities and optional weather override for a new scene render item.
    pub(super) fn activate(&mut self, entities: &[SceneEntity], weather: Option<SceneWeather>) {
        self.weather = weather;
        self.bundle = (!entities.is_empty()).then(|| build_synthetic_scene(entities));
        self.configstrings_dirty = true;
        self.assets_validated = false;
        self.needs_modfx_cleanup = true;
        self.pending_warnings.clear();
        self.seen_warnings.clear();
        self.reset_playback_counters();
    }

    /// Updates only the weather override without touching synthetic entities (for live `--watch`
    /// `state weather ...` commands).
    pub(super) fn set_weather(&mut self, weather: Option<SceneWeather>) {
        self.weather = weather;
    }

    /// Clears all synthetic entities and weather overrides when a `--scene` run completes.
    pub(super) fn deactivate(&mut self) {
        self.weather = None;
        self.bundle = None;
        self.configstrings_dirty = true;
        self.assets_validated = false;
        self.needs_modfx_cleanup = true;
        self.pending_warnings.clear();
        self.seen_warnings.clear();
        self.reset_playback_counters();
    }

    /// Moves any newly recorded synthetic scene warnings into `dst` (deduplicated).
    pub(super) fn drain_warnings(&mut self, dst: &mut Vec<String>) {
        for warning in self.pending_warnings.drain(..) {
            if !dst.contains(&warning) {
                dst.push(warning);
            }
        }
    }

    fn reset_playback_counters(&mut self) {
        let effect_count = self.bundle.as_ref().map_or(0, |b| b.effects.len());
        let player_count = self.bundle.as_ref().map_or(0, |b| b.players.len());
        self.effects_fired.clear();
        self.effects_fired.resize(effect_count, false);
        self.player_last_fire_ms.clear();
        self.player_last_fire_ms.resize(player_count, None);
        self.frames_since_epoch = 0;
        self.live_elapsed_ms = 0.0;
    }

    fn push_warning(&mut self, msg: String) {
        if self.seen_warnings.insert(msg.clone()) {
            warn!("{msg}");
            self.pending_warnings.push(msg);
        }
    }
}

/// Converts a scene `[weather]` override to `(WeatherKind, intensity)`.
#[must_use]
const fn to_weather_override(weather: SceneWeather) -> (WeatherKind, f32) {
    let kind = match weather.kind {
        SceneWeatherKind::None => WeatherKind::None,
        SceneWeatherKind::Rain => WeatherKind::Rain,
        SceneWeatherKind::Snow => WeatherKind::Snow,
    };
    (kind, weather.intensity)
}

/// `Update` (after `scene_batch_system`, before `update_atmosphere_system`): syncs the active
/// `--scene` `[weather]` override into [`SceneWeatherOverride`].
pub(super) fn sync_scene_weather_system(
    mut state: ResMut<SyntheticSceneState>,
    weather_override: Option<ResMut<SceneWeatherOverride>>,
) {
    let Some(mut weather_override) = weather_override else {
        return;
    };
    if state.weather == state.applied_weather {
        return;
    }
    let desired = state.weather.map(to_weather_override);
    if weather_override.override_weather != desired {
        weather_override.override_weather = desired;
    }
    state.applied_weather = state.weather;
}

#[derive(SystemParam)]
pub(super) struct SyntheticInjectParams<'w, 's> {
    commands: Commands<'w, 's>,
    time: Res<'w, Time>,
    clock: Option<Res<'w, PresentationClock>>,
    state: ResMut<'w, SyntheticSceneState>,
    session: Option<ResMut<'w, ClientGameSession>>,
    frame: Option<ResMut<'w, LiveFrame>>,
    vfs: Option<Res<'w, MapVfsResource>>,
    collision: Option<Res<'w, MapCollision>>,
    characters: Option<ResMut<'w, CharacterCache>>,
    anchors: Option<Res<'w, MuzzleAnchors>>,
    modfx: Option<Res<'w, ModFx>>,
    quality: Option<Res<'w, VfxQuality>>,
    last_clock_epoch: Local<'s, u64>,
}

fn despawn_modfx_entities(commands: &mut Commands, entities: &mut Vec<Entity>) {
    for entity in entities.drain(..) {
        commands.entity(entity).try_despawn();
    }
}

fn sync_configstrings(state: &mut SyntheticSceneState, session: &mut ClientGameSession) {
    if !state.configstrings_dirty {
        return;
    }
    state.configstrings_dirty = false;
    for idx in state.applied_configstrings.drain(..) {
        session.cgame.state.apply_configstring(idx, "");
    }
    if let Some(bundle) = &state.bundle {
        for (&idx, value) in &bundle.configstrings {
            session.cgame.state.apply_configstring(idx, value);
            state.applied_configstrings.push(idx);
        }
        debug!(
            configstrings = state.applied_configstrings.len(),
            players = bundle.players.len(),
            models = bundle.models.len(),
            effects = bundle.effects.len(),
            dlights = bundle.dlights.len(),
            "Applied synthetic scene configstrings"
        );
    }
}

fn validate_and_resolve_assets(
    state: &mut SyntheticSceneState,
    vfs: &Arc<etgold_vfs::Vfs>,
    characters: Option<&mut CharacterCache>,
) {
    if state.assets_validated {
        return;
    }
    state.assets_validated = true;

    let Some(mut bundle) = state.bundle.take() else {
        return;
    };
    let mut warnings: Vec<String> = Vec::new();

    if let Some(char_cache) = characters {
        char_cache.sync_vfs(vfs);
        for player in &mut bundle.players {
            let char_path = player
                .character_path
                .as_deref()
                .or_else(|| stock_character_path(player.team, player.class));
            let Some(path) = char_path else {
                continue;
            };
            let Some(loaded) = char_cache.get_or_load(vfs, path) else {
                warnings.push(format!(
                    "synthetic player #{}: failed to load character '{path}'; \
                     falling back to team capsule",
                    player.client_num
                ));
                continue;
            };
            let weapon = player.entity.weapon;
            let e_flags = player.entity.e_flags;
            let (legs_anim, legs_warn) = resolve_character_anim(
                &loaded,
                BodyPart::Legs,
                player.legs_ref.as_ref(),
                weapon,
                e_flags,
                player.client_num,
            );
            let (torso_anim, torso_warn) = resolve_character_anim(
                &loaded,
                BodyPart::Torso,
                player.torso_ref.as_ref(),
                weapon,
                e_flags,
                player.client_num,
            );
            if let Some(w) = legs_warn {
                warnings.push(w);
            }
            if let Some(w) = torso_warn {
                warnings.push(w);
            }
            player.entity.state.legs_anim = legs_anim;
            player.entity.state.torso_anim = torso_anim;
        }
    }

    for model in &bundle.models {
        if !vfs.exists(&model.model_path) {
            warnings.push(format!(
                "synthetic model #{} '{}': missing from VFS; rendering ERROR marker (#27)",
                model.entity_num, model.model_path
            ));
        }
        if let Some(skin) = model.skin_path.as_deref()
            && !vfs.exists(skin)
        {
            warnings.push(format!(
                "synthetic model #{} skin '{}': missing from VFS; using default model shader",
                model.entity_num, skin
            ));
        }
    }

    state.bundle = Some(bundle);
    for warning in warnings {
        state.push_warning(warning);
    }
}

/// `PostUpdate` (after `net_frame_system`, before `record_fire_hands_system`,
/// `route_cgame_output_system`, fragment systems, and `sync_live_entities_system`): populates
/// `LiveFrame`, `CGameRuntime::latest_entities()`, and direct `.etgfx` spawns for active offline
/// `--scene` synthetic entities (#43).
pub(super) fn inject_synthetic_scene_system(mut p: SyntheticInjectParams<'_, '_>) {
    let (Some(mut session), Some(mut frame)) = (p.session, p.frame) else {
        return;
    };

    // Never interfere with a real server connection or demo playback.
    if session.is_connected() || frame.active {
        if p.state.needs_modfx_cleanup {
            p.state.needs_modfx_cleanup = false;
            despawn_modfx_entities(&mut p.commands, &mut p.state.spawned_modfx);
        }
        return;
    }

    let epoch_reset =
        PresentationClock::take_epoch_reset(p.clock.as_deref(), &mut p.last_clock_epoch);
    if p.state.needs_modfx_cleanup || epoch_reset {
        p.state.needs_modfx_cleanup = false;
        despawn_modfx_entities(&mut p.commands, &mut p.state.spawned_modfx);
    }
    if epoch_reset {
        p.state.reset_playback_counters();
        if let Some(seed) = p
            .clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("synthetic_modfx", 0))
        {
            p.state.modfx_seed = seed;
        }
    } else if p.state.modfx_seed == 0 {
        p.state.modfx_seed = p
            .clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("synthetic_modfx", 0))
            .unwrap_or(0x9E37_79B9);
    }

    sync_configstrings(&mut p.state, &mut session);

    if p.state.bundle.is_none() {
        if p.state.has_injected_entities {
            session.cgame.clear_synthetic_entities();
            p.state.has_injected_entities = false;
        }
        return;
    }

    // Keep the cgame link clipmap synced to the loaded offline BSP so `vfx::routing` traces
    // bullet impacts and blast scorch decals flush onto map geometry just like live play.
    if let Some(clip) = p.collision.as_deref().and_then(|c| c.clip.as_ref()) {
        let same_clip = session
            .link
            .clipmap
            .as_ref()
            .is_some_and(|cur| Arc::ptr_eq(cur, clip));
        if !same_clip {
            session.link.clipmap = Some(Arc::clone(clip));
        }
    }

    if let Some(vfs_res) = p.vfs.as_deref() {
        validate_and_resolve_assets(&mut p.state, &vfs_res.vfs, p.characters.as_deref_mut());
    }

    let clock_paused = p.clock.as_deref().is_some_and(PresentationClock::is_paused);
    let is_deterministic = p
        .clock
        .as_deref()
        .is_some_and(PresentationClock::is_deterministic);
    let scene_time_ms: u64 = if is_deterministic {
        let secs = p
            .clock
            .as_deref()
            .map_or(0.0, PresentationClock::elapsed_secs_f64);
        (secs * 1000.0).round().max(0.0) as u64
    } else {
        if !clock_paused {
            p.state.live_elapsed_ms += p.time.delta_secs_f64() * 1000.0;
        }
        p.state.live_elapsed_ms.round().max(0.0) as u64
    };

    let cg_time_ms = SYNTHETIC_BASE_TIME_MS
        .saturating_add(i32::try_from(scene_time_ms).unwrap_or(i32::MAX - SYNTHETIC_BASE_TIME_MS));
    p.state.frames_since_epoch = p.state.frames_since_epoch.saturating_add(1);

    let Some(bundle) = p.state.bundle.take() else {
        return;
    };

    let mut frame_entities =
        Vec::with_capacity(bundle.players.len() + bundle.models.len() + bundle.effects.len());
    frame.output.clear();

    for player in &bundle.players {
        frame_entities.push(player.entity.clone());
        frame.output.render.push(player.render_event.clone());
    }
    for model in &bundle.models {
        frame_entities.push(model.entity.clone());
        frame.output.render.push(model.render_event.clone());
    }
    for dlight in &bundle.dlights {
        frame.output.render.push(dlight.clone());
    }

    // Drive `firing = true` weapons through the exact live `CGameShotEvent` path once
    // `HeldWeapon` + `MuzzleAnchors` are populated (or after 2 frames as fallback).
    // Flamethrowers emit continuously via `EF_FIRING` in `vfx::entity_fx`.
    if !clock_paused {
        for (idx, player) in bundle.players.iter().enumerate() {
            if !player.firing || player.weapon == WeaponId::Flamethrower {
                continue;
            }
            let has_anchor = p
                .anchors
                .as_deref()
                .is_some_and(|a| a.entities.contains_key(&player.client_num));
            if !has_anchor && p.state.frames_since_epoch < 2 {
                continue;
            }
            let last_ms = p.state.player_last_fire_ms.get(idx).copied().flatten();
            let should_fire = match last_ms {
                None => true,
                Some(prev) => scene_time_ms.saturating_sub(prev) >= SYNTHETIC_FIRE_CADENCE_MS,
            };
            if should_fire {
                frame.output.shots.push(build_synthetic_fire_shot(player));
                if let Some(slot) = p.state.player_last_fire_ms.get_mut(idx) {
                    *slot = Some(scene_time_ms);
                }
            }
        }
    }

    // Trigger timed `kind = "effect"` entries (`.etgfx` effect blocks first, then built-in
    // effects/events; unknown names warn and record into the shot manifest without failing).
    let quality = p.quality.as_deref().copied().unwrap_or_default();
    let mut effect_warnings: Vec<String> = Vec::new();
    for (idx, effect) in bundle.effects.iter().enumerate() {
        if clock_paused || scene_time_ms < effect.spec.at_ms {
            continue;
        }
        let elapsed_since_fire = scene_time_ms.saturating_sub(effect.spec.at_ms);

        // Continuous live entities (`smoke_grenade`, `smoke_marker_*`) remain in the entity list
        // every frame once triggered so `vfx::entity_fx` sustains their plumes.
        if let Some(builtin) = effect.builtin
            && builtin.is_continuous_entity()
            && !p
                .modfx
                .as_deref()
                .is_some_and(|m| m.has_effect(&effect.spec.etgfx))
        {
            if let Some((mut interp, render_ev)) =
                build_continuous_effect_entity(effect, elapsed_since_fire)
            {
                let fire_cg_ms = SYNTHETIC_BASE_TIME_MS
                    .saturating_add(i32::try_from(effect.spec.at_ms).unwrap_or(0));
                interp.state.time = fire_cg_ms;
                frame_entities.push(interp);
                frame.output.render.push(render_ev);
            }
            if let Some(flag) = p.state.effects_fired.get_mut(idx) {
                *flag = true;
            }
            continue;
        }

        let already_fired = p.state.effects_fired.get(idx).copied().unwrap_or(false);
        if already_fired {
            continue;
        }
        if let Some(flag) = p.state.effects_fired.get_mut(idx) {
            *flag = true;
        }

        if let Some(modfx) = p.modfx.as_deref()
            && modfx.has_effect(&effect.spec.etgfx)
        {
            let pos_bevy = et_to_bevy_pos(effect.spec.pos);
            let dir_bevy = et_to_bevy_normal(effect.spec.dir);
            if let Some(entity) = modfx.spawn_named_effect(
                &mut p.commands,
                &effect.spec.etgfx,
                pos_bevy,
                dir_bevy,
                effect.spec.scale,
                quality,
                &mut p.state.modfx_seed,
            ) {
                p.state.spawned_modfx.push(entity);
            }
            continue;
        }

        if let Some(builtin) = effect.builtin {
            emit_builtin_scene_effect(builtin, &effect.spec, &mut frame.output);
        } else {
            effect_warnings.push(format!(
                "synthetic effect #{}: unknown .etgfx / built-in effect '{}' (skipped)",
                effect.entity_num, effect.spec.etgfx
            ));
        }
    }

    p.state.bundle = Some(bundle);
    for warning in effect_warnings {
        p.state.push_warning(warning);
    }

    // Populate `CGameRuntime::latest_entities` and `LiveFrame` so `bridge::world`,
    // `vfx::routing`, `vfx::entity_fx`, `render::characters`, and `render::weapons` render all
    // synthetic entities through the exact live code path.
    session.cgame.set_synthetic_entities(frame_entities);
    p.state.has_injected_entities = true;

    frame.active = true;
    frame.synthetic = true;
    frame.cg_time_ms = cg_time_ms;
    frame.cg_time_sub_ms = 0.0;
    frame.local_client_num = 0;
    frame.interrupted = false;
    frame.interrupted_remaining_secs = None;
}
