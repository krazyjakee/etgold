use std::collections::BTreeMap;
use std::fmt::Write as _;

use etgold_net::{EntityState, Trajectory, TrajectoryType};
use glam::Vec3;

use super::types::{
    BuiltinSceneEffect, ENTITYNUM_WORLD, MAX_SCENE_PLAYERS, SMOKE_GRENADE_INITIAL_RAW_RADIUS,
    SMOKE_GRENADE_MAX_RAW_RADIUS, SYNTHETIC_DLIGHT_BASE_ENTITY, SYNTHETIC_EFFECT_BASE_ENTITY,
    SYNTHETIC_MODEL_BASE_ENTITY, SYNTHETIC_PLAYER_BASE_ENTITY, SceneAnimRef, SceneEffectEntity,
    SceneEntity,
};
use crate::bg_public::{
    EF_CROUCHING, EF_DEAD, EF_FIRING, EF_PRONE, ET_GAMEMODEL, ET_MISSILE, ET_PLAYER,
};
use crate::classes::{PlayerClass, Team};
use crate::engine_api::{
    CGameDecalEvent, CGameLightEvent, CGameOutput, CGameRenderEvent, CGameShotEvent, CGameVfxEvent,
    DecalKind, ShotHand, VfxKind,
};
use crate::interp::InterpolatedEntity;
use crate::objectives::{
    CS_CHARACTERS, CS_MODELS, CS_PLAYERS, CS_SKINS, MAX_CHARACTERS, MAX_CS_SKINS, MAX_MODELS,
};
use crate::weapons::WeaponId;

/// Synthesized `ET_PLAYER` record ready for injection into `CGameRuntime` / `LiveFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticPlayerRecord {
    /// Assigned client slot (`1..=63`).
    pub client_num: i32,
    /// Player team.
    pub team: Team,
    /// Player class.
    pub class: PlayerClass,
    /// Held weapon.
    pub weapon: WeaponId,
    /// Whether the player is firing.
    pub firing: bool,
    /// Optional custom `.char` override path.
    pub character_path: Option<String>,
    /// Requested legs animation selector (resolved against loaded `.char` at runtime).
    pub legs_ref: Option<SceneAnimRef>,
    /// Requested torso animation selector (resolved against loaded `.char` at runtime).
    pub torso_ref: Option<SceneAnimRef>,
    /// Interpolated entity state (`ET_PLAYER`).
    pub entity: InterpolatedEntity,
    /// Matching `CGameRenderEvent::EntitySync`.
    pub render_event: CGameRenderEvent,
}

/// Synthesized `ET_GAMEMODEL` prop record ready for injection into `CGameRuntime` / `LiveFrame`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticModelRecord {
    /// Assigned entity slot (`64..`).
    pub entity_num: i32,
    /// Requested VFS model path.
    pub model_path: String,
    /// Optional VFS `.skin` path.
    pub skin_path: Option<String>,
    /// Interpolated entity state (`ET_GAMEMODEL`).
    pub entity: InterpolatedEntity,
    /// Matching `CGameRenderEvent::EntitySync`.
    pub render_event: CGameRenderEvent,
}

/// Synthesized timed effect record (`kind = "effect"`).
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticTimedEffect {
    /// Assigned entity slot (`256..`) for continuous missile effects (smoke grenade / marker).
    pub entity_num: i32,
    /// Validated scene effect specification.
    pub spec: SceneEffectEntity,
    /// Matching built-in effect kind, if `spec.etgfx` names one.
    pub builtin: Option<BuiltinSceneEffect>,
}

/// Complete Bevy-free bundle of synthetic configstrings, entities, timed effects, and dynamic
/// lights built from a shot's `[[entity]]` list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyntheticSceneBundle {
    /// Synthesized Protocol 84 configstrings (`CS_PLAYERS`, `CS_MODELS`, `CS_SKINS`,
    /// `CS_CHARACTERS`).
    pub configstrings: BTreeMap<u16, String>,
    /// Synthetic player records (`ET_PLAYER`).
    pub players: Vec<SyntheticPlayerRecord>,
    /// Synthetic prop model records (`ET_GAMEMODEL`).
    pub models: Vec<SyntheticModelRecord>,
    /// Timed effects (`.etgfx` or built-in).
    pub effects: Vec<SyntheticTimedEffect>,
    /// Persistent dynamic light render events (`CGameRenderEvent::ScriptedLight`).
    pub dlights: Vec<CGameRenderEvent>,
}

fn sanitize_userinfo_value(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\\' && c != '"' && c != ';' && !c.is_control())
        .collect()
}

/// Builds the complete Bevy-free [`SyntheticSceneBundle`] (configstrings, `EntityState` /
/// `InterpolatedEntity`, `CGameRenderEvent::EntitySync`, `CGameRenderEvent::ScriptedLight`, and
/// timed effect descriptors) for `entities`.
#[must_use]
pub fn build_synthetic_scene(entities: &[SceneEntity]) -> SyntheticSceneBundle {
    let mut bundle = SyntheticSceneBundle::default();
    let mut next_player_slot = SYNTHETIC_PLAYER_BASE_ENTITY;
    let mut next_model_entity = SYNTHETIC_MODEL_BASE_ENTITY;
    let mut next_effect_entity = SYNTHETIC_EFFECT_BASE_ENTITY;
    let mut next_dlight_entity = SYNTHETIC_DLIGHT_BASE_ENTITY;

    let mut model_slots: BTreeMap<String, u16> = BTreeMap::new();
    let mut skin_slots: BTreeMap<String, u16> = BTreeMap::new();
    let mut char_slots: BTreeMap<String, u16> = BTreeMap::new();

    for entity in entities {
        match entity {
            SceneEntity::Player(p) => {
                if next_player_slot > MAX_SCENE_PLAYERS as i32 {
                    continue;
                }
                let client_num = next_player_slot;
                next_player_slot += 1;

                let char_slot = p.character.as_ref().and_then(|path| {
                    let key = path.to_ascii_lowercase();
                    if let Some(&slot) = char_slots.get(&key) {
                        return Some(slot);
                    }
                    let next = u16::try_from(char_slots.len()).ok()?;
                    if next >= MAX_CHARACTERS {
                        return None;
                    }
                    char_slots.insert(key, next);
                    bundle
                        .configstrings
                        .insert(CS_CHARACTERS + next, path.clone());
                    Some(next)
                });

                let display_name = p
                    .name
                    .as_deref()
                    .map(sanitize_userinfo_value)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| format!("Synthetic{client_num}"));
                let mut player_cs = format!(
                    r"\n\{}\t\{}\c\{}\r\{}\w\{}",
                    display_name,
                    p.team as i32,
                    p.class as i32,
                    p.rank.min(10),
                    p.weapon.as_i32(),
                );
                if let Some(ch) = char_slot {
                    let _ = write!(player_cs, r"\ch\{ch}");
                }
                bundle
                    .configstrings
                    .insert(CS_PLAYERS + client_num as u16, player_cs);

                let mut e_flags = 0i32;
                if p.firing {
                    e_flags |= EF_FIRING;
                }
                if p.crouch {
                    e_flags |= EF_CROUCHING;
                }
                if p.prone {
                    e_flags |= EF_PRONE;
                }
                if p.dead {
                    e_flags |= EF_DEAD;
                }
                let legs_anim = match &p.legs {
                    Some(SceneAnimRef::Index(idx)) => i32::from(*idx),
                    _ => 0,
                };
                let torso_anim = match &p.torso {
                    Some(SceneAnimRef::Index(idx)) => i32::from(*idx),
                    _ => 0,
                };
                let state = EntityState {
                    number: client_num,
                    e_type: ET_PLAYER,
                    e_flags,
                    pos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: p.pos,
                        ..Trajectory::default()
                    },
                    apos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: p.angles,
                        ..Trajectory::default()
                    },
                    origin: p.pos,
                    angles: p.angles,
                    ground_entity_num: ENTITYNUM_WORLD,
                    client_num,
                    weapon: p.weapon.as_i32(),
                    legs_anim,
                    torso_anim,
                    team_num: p.team as i32,
                    ..EntityState::default()
                };
                let interp = InterpolatedEntity {
                    number: client_num,
                    e_type: ET_PLAYER,
                    e_flags,
                    origin: p.pos,
                    angles: p.angles,
                    velocity: Vec3::ZERO,
                    inline_model_index: None,
                    model_index: 0,
                    weapon: p.weapon.as_i32(),
                    client_num,
                    team_num: p.team as i32,
                    teleported: false,
                    state,
                };
                let render_event = CGameRenderEvent::EntitySync {
                    entity_num: client_num,
                    origin: p.pos,
                    angles_deg: p.angles,
                    inline_model: None,
                    model_path: None,
                    weapon: Some(p.weapon),
                    e_type: ET_PLAYER,
                };
                bundle.players.push(SyntheticPlayerRecord {
                    client_num,
                    team: p.team,
                    class: p.class,
                    weapon: p.weapon,
                    firing: p.firing,
                    character_path: p.character.clone(),
                    legs_ref: p.legs.clone(),
                    torso_ref: p.torso.clone(),
                    entity: interp,
                    render_event,
                });
            }
            SceneEntity::Model(m) => {
                let entity_num = next_model_entity;
                next_model_entity += 1;

                let model_index = {
                    let key = m.model.to_ascii_lowercase();
                    if let Some(&slot) = model_slots.get(&key) {
                        i32::from(slot)
                    } else {
                        let next = (model_slots.len() + 1) as u16;
                        if next < MAX_MODELS {
                            model_slots.insert(key, next);
                            bundle
                                .configstrings
                                .insert(CS_MODELS + next, m.model.clone());
                            i32::from(next)
                        } else {
                            0
                        }
                    }
                };
                let skin_index = m
                    .skin
                    .as_ref()
                    .and_then(|skin_path| {
                        let key = skin_path.to_ascii_lowercase();
                        if let Some(&slot) = skin_slots.get(&key) {
                            return Some(i32::from(slot));
                        }
                        let next = (skin_slots.len() + 1) as u16;
                        if next < MAX_CS_SKINS {
                            skin_slots.insert(key, next);
                            bundle
                                .configstrings
                                .insert(CS_SKINS + next, skin_path.clone());
                            Some(i32::from(next))
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);

                let scale_vec = Vec3::splat(m.scale);
                let state = EntityState {
                    number: entity_num,
                    e_type: ET_GAMEMODEL,
                    pos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: m.pos,
                        ..Trajectory::default()
                    },
                    apos: Trajectory {
                        tr_type: TrajectoryType::Stationary,
                        tr_base: m.angles,
                        ..Trajectory::default()
                    },
                    origin: m.pos,
                    angles: m.angles,
                    angles2: scale_vec,
                    modelindex: model_index,
                    modelindex2: skin_index,
                    ..EntityState::default()
                };
                let interp = InterpolatedEntity {
                    number: entity_num,
                    e_type: ET_GAMEMODEL,
                    e_flags: 0,
                    origin: m.pos,
                    angles: m.angles,
                    velocity: Vec3::ZERO,
                    inline_model_index: None,
                    model_index,
                    weapon: 0,
                    client_num: 0,
                    team_num: 0,
                    teleported: false,
                    state,
                };
                let render_event = CGameRenderEvent::EntitySync {
                    entity_num,
                    origin: m.pos,
                    angles_deg: m.angles,
                    inline_model: None,
                    model_path: Some(m.model.as_str().into()),
                    weapon: None,
                    e_type: ET_GAMEMODEL,
                };
                bundle.models.push(SyntheticModelRecord {
                    entity_num,
                    model_path: m.model.clone(),
                    skin_path: m.skin.clone(),
                    entity: interp,
                    render_event,
                });
            }
            SceneEntity::Effect(eff) => {
                let entity_num = next_effect_entity;
                next_effect_entity += 1;
                bundle.effects.push(SyntheticTimedEffect {
                    entity_num,
                    builtin: BuiltinSceneEffect::parse(&eff.etgfx),
                    spec: eff.clone(),
                });
            }
            SceneEntity::Dlight(light) => {
                let entity_num = next_dlight_entity;
                next_dlight_entity += 1;
                bundle.dlights.push(CGameRenderEvent::ScriptedLight {
                    entity_num,
                    origin: light.pos,
                    color: light.color,
                    intensity: light.intensity,
                    radius: light.radius,
                });
            }
        }
    }

    bundle
}

/// Builds a [`CGameShotEvent`] matching live `EventDispatcher::fire_weapon` for a `firing = true`
/// synthetic player.
#[must_use]
pub fn build_synthetic_fire_shot(player: &SyntheticPlayerRecord) -> CGameShotEvent {
    CGameShotEvent {
        shooter_entity_num: player.client_num,
        weapon: player.weapon,
        hand: ShotHand::Main,
        e_flags: player.entity.e_flags,
        origin: player.entity.origin,
        last_shot: false,
        mounted: false,
    }
}

/// Builds the live-equivalent `ET_MISSILE` entity and `EntitySync` render event for a continuous
/// built-in effect (`smoke_grenade`, `smoke_marker_axis`, `smoke_marker_allies`) once
/// `clock_ms >= effect.spec.at_ms`.
#[must_use]
pub fn build_continuous_effect_entity(
    effect: &SyntheticTimedEffect,
    elapsed_since_fire_ms: u64,
) -> Option<(InterpolatedEntity, CGameRenderEvent)> {
    let builtin = effect.builtin?;
    let (weapon, team_num, effect1_time) = match builtin {
        BuiltinSceneEffect::SmokeGrenade => {
            let raw_radius = match effect.spec.radius {
                Some(r) => ((r / 0.60).round() as i32).clamp(24, SMOKE_GRENADE_MAX_RAW_RADIUS),
                None => {
                    let span = (SMOKE_GRENADE_MAX_RAW_RADIUS - SMOKE_GRENADE_INITIAL_RAW_RADIUS)
                        as f32;
                    let frac = (elapsed_since_fire_ms as f32 / 1_000.0).clamp(0.0, 1.0);
                    let raw = SMOKE_GRENADE_INITIAL_RAW_RADIUS as f32 + span * frac;
                    let scaled = (raw * effect.spec.scale).round() as i32;
                    scaled.clamp(24, SMOKE_GRENADE_MAX_RAW_RADIUS)
                }
            };
            (WeaponId::SmokeGrenade, Team::Allies as i32, raw_radius)
        }
        BuiltinSceneEffect::SmokeMarkerAxis => (WeaponId::SmokeMarker, Team::Axis as i32, 0),
        BuiltinSceneEffect::SmokeMarkerAllies => (WeaponId::SmokeMarker, Team::Allies as i32, 0),
        _ => return None,
    };

    let pos = effect.spec.pos;
    let state = EntityState {
        number: effect.entity_num,
        e_type: ET_MISSILE,
        pos: Trajectory {
            tr_type: TrajectoryType::Stationary,
            tr_base: pos,
            ..Trajectory::default()
        },
        origin: pos,
        weapon: weapon.as_i32(),
        team_num,
        effect1_time,
        ..EntityState::default()
    };
    let interp = InterpolatedEntity {
        number: effect.entity_num,
        e_type: ET_MISSILE,
        e_flags: 0,
        origin: pos,
        angles: Vec3::ZERO,
        velocity: Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: weapon.as_i32(),
        client_num: 0,
        team_num,
        teleported: false,
        state,
    };
    let render_event = CGameRenderEvent::EntitySync {
        entity_num: effect.entity_num,
        origin: pos,
        angles_deg: Vec3::ZERO,
        inline_model: None,
        model_path: None,
        weapon: Some(weapon),
        e_type: ET_MISSILE,
    };
    Some((interp, render_event))
}

/// Emits the live-equivalent [`CGameVfxEvent`], [`CGameDecalEvent`], and [`CGameLightEvent`]
/// batch into `out` for a one-shot built-in scene effect, matching `EventDispatcher`.
pub fn emit_builtin_scene_effect(
    effect: BuiltinSceneEffect,
    spec: &SceneEffectEntity,
    out: &mut CGameOutput,
) {
    let origin = spec.pos;
    let normal = spec.dir.try_normalize().unwrap_or(Vec3::Z);
    let user_scale = spec.scale;

    let push_explosion =
        |out: &mut CGameOutput, kind: VfxKind, base_scale: f32, scorch_radius: f32| {
            let scale = match spec.radius {
                Some(r) => (r / 128.0).clamp(0.25, 4.0) * base_scale,
                None => base_scale * user_scale,
            };
            out.vfx.push(CGameVfxEvent {
                kind,
                origin,
                direction_or_end: normal,
                scale,
                color: [1.0, 0.65, 0.2, 1.0],
                duration_ms: 650,
            });
            out.decals.push(CGameDecalEvent {
                kind: DecalKind::BlastScorch,
                origin,
                normal,
                radius: spec
                    .radius
                    .map_or(scorch_radius * user_scale, |r| (r * 0.3).clamp(12.0, 96.0)),
            });
            out.lights.push(CGameLightEvent {
                origin,
                color: [1.0, 0.55, 0.18],
                radius: 380.0 * base_scale.min(1.5),
                duration_ms: 300,
            });
        };

    match effect {
        BuiltinSceneEffect::ExplosionGrenade => {
            push_explosion(out, VfxKind::Explosion, 1.0, 30.0);
        }
        BuiltinSceneEffect::ExplosionLandmine => {
            push_explosion(out, VfxKind::Explosion, 1.1, 36.0);
        }
        BuiltinSceneEffect::ExplosionRocket => {
            push_explosion(out, VfxKind::Explosion, 1.25, 42.0);
        }
        BuiltinSceneEffect::ExplosionSatchel => {
            push_explosion(out, VfxKind::Explosion, 1.5, 52.0);
        }
        BuiltinSceneEffect::ExplosionDynamite => {
            push_explosion(out, VfxKind::Explosion, 1.75, 72.0);
        }
        BuiltinSceneEffect::ExplosionMortar => {
            push_explosion(out, VfxKind::MortarBlast, 1.9, 64.0);
        }
        BuiltinSceneEffect::ExplosionArtillery => {
            push_explosion(out, VfxKind::Explosion, 2.05, 82.0);
        }
        BuiltinSceneEffect::ExplosionAirstrike => {
            push_explosion(out, VfxKind::Explosion, 2.25, 96.0);
        }
        BuiltinSceneEffect::SmokeGrenade
        | BuiltinSceneEffect::SmokeMarkerAxis
        | BuiltinSceneEffect::SmokeMarkerAllies => {
            // Handled via `build_continuous_effect_entity` (`ET_MISSILE`).
        }
        BuiltinSceneEffect::SmokePuff => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::SmokePlume,
                origin,
                direction_or_end: normal,
                scale: spec
                    .radius
                    .map_or(2.0 * user_scale, |r| (r / 32.0).clamp(0.1, 16.0)),
                color: [0.75, 0.75, 0.75, 0.85],
                duration_ms: 3000,
            });
        }
        BuiltinSceneEffect::BulletImpact => {
            out.decals.push(CGameDecalEvent {
                kind: DecalKind::BulletHole,
                origin,
                normal,
                radius: 3.0 * user_scale,
            });
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::ImpactSparks,
                origin,
                direction_or_end: normal,
                scale: 0.8 * user_scale,
                color: [1.0, 0.85, 0.4, 1.0],
                duration_ms: 200,
            });
        }
        BuiltinSceneEffect::Sparks => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::ImpactSparks,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [1.0, 0.92, 0.65, 1.0],
                duration_ms: 250,
            });
        }
        BuiltinSceneEffect::Debris => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::ImpactSparks,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.55, 0.50, 0.45, 1.0],
                duration_ms: 400,
            });
        }
        BuiltinSceneEffect::Flame => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::FlameStream,
                origin,
                direction_or_end: normal,
                scale: 1.2 * user_scale,
                color: [1.0, 0.55, 0.15, 0.95],
                duration_ms: 350,
            });
            out.lights.push(CGameLightEvent {
                origin,
                color: [1.0, 0.55, 0.15],
                radius: 320.0,
                duration_ms: 350,
            });
        }
        BuiltinSceneEffect::Blood => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::BloodImpact,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.7, 0.05, 0.05, 0.95],
                duration_ms: 250,
            });
            out.decals.push(CGameDecalEvent {
                kind: DecalKind::BloodSplatter,
                origin,
                normal,
                radius: 8.0 * user_scale,
            });
        }
        BuiltinSceneEffect::Gibs => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::Gibs,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.65, 0.08, 0.08, 1.0],
                duration_ms: 500,
            });
        }
        BuiltinSceneEffect::WaterSplash => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::WaterSplash,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.85, 0.92, 1.0, 0.8],
                duration_ms: 400,
            });
        }
        BuiltinSceneEffect::Brass => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::BrassEject,
                origin,
                direction_or_end: normal,
                scale: user_scale,
                color: [0.95, 0.78, 0.35, 1.0],
                duration_ms: 450,
            });
        }
        BuiltinSceneEffect::HealthPickup => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::HealthPickup,
                origin,
                direction_or_end: Vec3::Z,
                scale: user_scale,
                color: [1.0, 1.0, 1.0, 1.0],
                duration_ms: 0,
            });
        }
        BuiltinSceneEffect::AmmoPickup => {
            out.vfx.push(CGameVfxEvent {
                kind: VfxKind::AmmoPickup,
                origin,
                direction_or_end: Vec3::Z,
                scale: user_scale,
                color: [1.0, 1.0, 1.0, 1.0],
                duration_ms: 0,
            });
        }
    }
}
