use etgold_net::decode_entity_vehicle_seat;
use etgold_physics::{
    VehicleDefId, VehicleDefRegistry, VehicleMoveState, vehicle_seat_world_transform_with_spec,
};

use crate::bg_public::{ET_PLAYER, ET_TRAP};
use crate::engine_api::{CGameAudioEvent, CGameFrameInput, CGameOutput, CGameRenderEvent};
use crate::interp::{InterpolatedEntity, find_interpolated_by_num};
use crate::lightstyles::DLIGHT_STYLE_RADIUS;
use crate::state::CGameRuntime;
use crate::vehicles::interpolated_vehicle_move_with_registry;
use crate::weapons::weapon_id_or_mod_fallback_for;

/// Look up and cache the decoded `(VehicleDefId, VehicleMoveState)` for `vehicle_num` so
/// multi-crew vehicles decode `VehicleNetState` at most once per frame.
fn lookup_vehicle_move<'a>(
    cache: &'a mut Vec<(i32, Option<(VehicleDefId, VehicleMoveState)>)>,
    rendered: &[InterpolatedEntity],
    registry: &VehicleDefRegistry,
    vehicle_num: i32,
) -> Option<&'a (VehicleDefId, VehicleMoveState)> {
    let idx = match cache.binary_search_by_key(&vehicle_num, |&(num, _)| num) {
        Ok(idx) => idx,
        Err(insert_at) => {
            let mv = find_interpolated_by_num(rendered, vehicle_num)
                .and_then(|ent| interpolated_vehicle_move_with_registry(ent, registry));
            cache.insert(insert_at, (vehicle_num, mv));
            insert_at
        }
    };
    cache[idx].1.as_ref()
}

impl CGameRuntime {
    /// Emit `EntitySync` for all interpolated entities (anchoring exposed vehicle crew onto their
    /// parent seat), evaluate scripted `CS_DLIGHTS` and `CS_SCREENFADE`, record killfeed history,
    /// refresh territory HUD state, and store `latest_entities`.
    pub(super) fn sync_entities_lights_and_hud(
        &mut self,
        interpolated: Vec<InterpolatedEntity>,
        time: i32,
        input: &CGameFrameInput,
        out: &mut CGameOutput,
    ) {
        self.frame_vehicle_moves_scratch.clear();
        for ent in &interpolated {
            // Index 0 is "no model" everywhere but on a No Quarter checkpoint, whose default
            // flag pole is built-in model 0 (`GAMEMODEL_WORLD_FLAGPOLE`).
            let has_model = ent.model_index > 0
                || (ent.model_index == 0
                    && ent.e_type == ET_TRAP
                    && !self.state.builtin_assets().models().is_empty());
            let model_path = if has_model {
                self.state.model_path_arc(ent.model_index as usize)
            } else {
                None
            };
            // Seated vehicle crew ride the interpolated hull's seat; crew inside an armoured
            // hull are hidden. Decoded vehicle poses are cached per entity for the frame so a
            // full truck decodes `VehicleNetState` once instead of once per passenger.
            let mut origin = ent.origin;
            if ent.e_type == ET_PLAYER
                && let Some(binding) = decode_entity_vehicle_seat(&ent.state)
                && let Some((def_id, vehicle)) = lookup_vehicle_move(
                    &mut self.frame_vehicle_moves_scratch,
                    &interpolated,
                    &self.state.vehicle_defs,
                    binding.vehicle_entity_num,
                )
                && let Some(spec) = self.state.vehicle_defs.get_spec(*def_id)
                && let Some(seat) = spec.seats.get(usize::from(binding.seat_index))
            {
                if !seat.exposed {
                    continue;
                }
                match vehicle_seat_world_transform_with_spec(vehicle, spec, binding.seat_index) {
                    Some(pose) => origin = pose.origin,
                    None => continue,
                }
            }
            out.render.push(CGameRenderEvent::EntitySync {
                entity_num: ent.number,
                origin,
                angles_deg: ent.angles,
                inline_model: ent.inline_model_index,
                model_path,
                weapon: weapon_id_or_mod_fallback_for(self.state.game_profile, ent.weapon),
                e_type: ent.e_type,
            });
        }

        // `CG_EntityEffects` light styles (`CS_DLIGHTS`) and `CG_DrawFlashFade` (`CS_SCREENFADE`).
        if self.light_styles_revision != Some(self.state.dlight_revision) {
            self.light_styles.setup(&self.state.dlight_styles, time);
            self.light_styles_revision = Some(self.state.dlight_revision);
        }
        for ent in &interpolated {
            let constant_light = ent.state.constant_light;
            if constant_light == 0 {
                continue;
            }
            let Some(light) = self.light_styles.light(ent.number, constant_light, time) else {
                continue;
            };
            out.render.push(CGameRenderEvent::ScriptedLight {
                entity_num: ent.number,
                origin: ent.origin,
                color: light.color,
                intensity: light.intensity,
                radius: DLIGHT_STYLE_RADIUS,
            });
            if let Some(sound_path) = light.sound.and_then(|i| self.state.game_sound_arc(i)) {
                out.audio.push(CGameAudioEvent::Spatial {
                    sound_path,
                    origin: ent.origin,
                    entity_num: Some(ent.number),
                    volume: 1.0,
                    max_distance: 1250.0,
                });
            }
        }

        let elapsed_ms = (input.dt_sec * 1000.0).round() as i32;
        let alpha = self
            .screen_fade
            .update(&self.state.screen_fade, time, elapsed_ms);
        out.render.push(CGameRenderEvent::ScreenFade { alpha });

        if !out.kill_feed.is_empty() {
            self.state.record_kill_feed(&out.kill_feed);
        }

        self.update_territory_after_frame(out);
        self.latest_entities = interpolated;
    }
}
