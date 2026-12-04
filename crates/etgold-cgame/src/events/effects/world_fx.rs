use etgold_net::EntityState;
use glam::Vec3;

use super::super::sounds::{fx_sound_path, start_fixed_sound, start_sound, vcontrol_volume};
use super::super::target_fx::{DebrisMaterial, push_target_effect};
use super::super::{EntityEvent, EventContext, EventDispatcher, decode_byte_dir};
use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameOutput, CGameVfxEvent, CHAN_AUTO, CHAN_VOICE, DecalKind,
    ScriptSpeakerAction, VfxKind,
};

impl EventDispatcher {
    pub(super) fn emit_world_fx_event(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match event {
            EntityEvent::Smoke => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 2.0,
                    color: [0.75, 0.75, 0.75, 0.85],
                    duration_ms: 3000,
                });
            }
            EntityEvent::Spark | EntityEvent::SparksElectric => {
                // `CG_ParticleSparks` / `EV_SPARKS_ELECTRIC`: pure ambient/electric sparks
                // (distinct hot-gold tint so `vfx::routing` routes them directly to sparks
                // without re-tracing into BSP stone dust or 3D debris chunks).
                let dir = if ent.angles.length_squared() > 0.0 {
                    ent.angles.normalize_or_zero()
                } else {
                    decode_byte_dir(parm)
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: dir,
                    scale: 1.0,
                    color: [1.0, 0.92, 0.65, 1.0],
                    duration_ms: 250,
                });
            }
            EntityEvent::BuildDecayedSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/world/build_abort.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::AlertSpeaker => {
                if let Ok(speaker_index) = usize::try_from(ent.other_entity_num) {
                    let action = match ent.other_entity_num2 {
                        1 => ScriptSpeakerAction::Off,
                        2 => ScriptSpeakerAction::On,
                        _ => ScriptSpeakerAction::Toggle,
                    };
                    out.audio.push(CGameAudioEvent::AlertSpeaker {
                        speaker_index,
                        action,
                    });
                }
            }
            EntityEvent::FxSound => {
                let sound_path = fx_sound_path(parm, self.rand());
                start_sound(
                    out,
                    ent.number,
                    CHAN_VOICE,
                    0,
                    sound_path,
                    origin,
                    vcontrol_volume(255),
                );
            }
            EntityEvent::Explode => {
                // `CG_Explode` -> `CG_Explodef` (`cg_event.c:708, 1155`): `func_explosive`
                // shattering into material debris (wood/glass/metal/gibs/brick/stone/fabric in
                // `ent.frame`, mass in `ent.density`, sound via `CG_GetSoundFx`). Never a
                // fireball explosion, scorch crater, or dynamic light.
                let dir = decode_byte_dir(parm);
                let dir = if dir == Vec3::ZERO { Vec3::Z } else { dir };
                let material = DebrisMaterial::from_fx_type(ent.frame);
                let mass = ent.density.max(0) as f32;
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: dir,
                    scale: (0.8 + mass / 250.0).clamp(0.8, 2.5),
                    color: material.tint(),
                    duration_ms: 700,
                });
                let sound = if ent.dl_intensity < 0 {
                    None
                } else if ent.dl_intensity == 0 {
                    Some(fx_sound_path(ent.frame, self.rand()))
                } else {
                    ctx.game_sound(ent.dl_intensity)
                };
                if let Some(sound) = sound {
                    start_fixed_sound(out, sound, origin, 1.0);
                }
            }
            EntityEvent::Rubble => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::MortarBlast,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.3,
                    color: [0.65, 0.6, 0.52, 0.9],
                    duration_ms: 700,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris1.wav".into(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.9,
                    max_distance: 1536.0,
                });
            }
            EntityEvent::Debris => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.4,
                    color: [0.72, 0.66, 0.56, 0.95],
                    duration_ms: 550,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris2.wav".into(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1280.0,
                });
            }
            EntityEvent::Shard => {
                let sound_path = match ent.other_entity_num2 {
                    0 => "sound/world/boardbreak.wav",
                    2 => "sound/world/metalbreak.wav",
                    _ => "sound/world/glassbreak1.wav",
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.1,
                    color: [0.85, 0.92, 1.0, 0.9],
                    duration_ms: 400,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: sound_path.into(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.85,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Junk => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::ImpactSparks,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.0,
                    color: [0.65, 0.62, 0.58, 0.95],
                    duration_ms: 450,
                });
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path: "sound/world/debris3.wav".into(),
                    origin,
                    entity_num: Some(ent.number),
                    volume: 0.8,
                    max_distance: 1024.0,
                });
            }
            EntityEvent::Effect => {
                // `CG_Effect`: `eventParm` carries the `target_effect` spawnflags, not a dir.
                push_target_effect(parm, ent, origin, ctx.target_effect, out);
            }
            EntityEvent::Emitter => {
                let dir = if ent.angles2.length_squared() > 0.0 {
                    ent.angles2.normalize_or_zero()
                } else {
                    Vec3::Z
                };
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: dir,
                    scale: 1.1,
                    color: [0.85, 0.85, 0.85, 0.7],
                    duration_ms: 1200,
                });
            }
            EntityEvent::OilParticles => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::WaterSplash,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 0.8,
                    color: [0.12, 0.1, 0.08, 0.9],
                    duration_ms: 500,
                });
            }
            EntityEvent::OilSlick => {
                out.decals.push(CGameDecalEvent {
                    kind: DecalKind::BlastScorch,
                    origin,
                    normal: Vec3::Z,
                    radius: 32.0,
                });
            }
            EntityEvent::SnowFlurry => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale: 1.4,
                    color: [0.95, 0.97, 1.0, 0.75],
                    duration_ms: 1200,
                });
            }
            EntityEvent::Dust => {
                out.vfx.push(CGameVfxEvent {
                    kind: VfxKind::SmokePlume,
                    origin,
                    direction_or_end: decode_byte_dir(parm),
                    scale: 1.3,
                    color: [0.78, 0.72, 0.62, 0.7],
                    duration_ms: 1100,
                });
            }
            _ => unreachable!("non-world-fx event routed to emit_world_fx_event: {event:?}"),
        }
    }
}
