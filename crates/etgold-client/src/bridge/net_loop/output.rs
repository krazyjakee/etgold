//! `PostUpdate` cgame output routing: audio, voice chat, HUD feeds, VFX, decals, and splashes.

use bevy::prelude::*;
use etgold_cgame::{CGameAudioEvent, CGameModule};

use super::LiveFrame;
use super::connection::print_console;
use crate::audio::{PlaySoundEvent, ScriptSpeakerCommand};
use crate::bridge::{ClientGameSession, viewmodels};
use crate::ui::HudViewModel;
use crate::ui::console::ConsolePrintEvent;
use crate::vfx::gore::GoreSettings;
use crate::vfx::{SpawnDecalEvent, SpawnVfxEvent};

/// Maps a cgame [`CGameAudioEvent::AlertSpeaker`] into a Bevy [`ScriptSpeakerCommand`].
#[must_use]
pub fn script_speaker_command_from_cgame(ev: &CGameAudioEvent) -> Option<ScriptSpeakerCommand> {
    let &CGameAudioEvent::AlertSpeaker {
        speaker_index,
        action,
    } = ev
    else {
        return None;
    };
    Some(ScriptSpeakerCommand {
        index: speaker_index,
        action,
    })
}

/// Maps a cgame audio event into a [`PlaySoundEvent`], keeping sounds emitted by the local view
/// entity (`local_client_num`) non-spatial / head-locked (`origin: None`), matching W:ET
/// `S_Spatialize` (`if (ch->entnum == listener_number)`) so local gunfire and movement cues
/// never pan sideways when strafing.
#[must_use]
pub fn play_sound_from_cgame_for_listener(
    ev: &CGameAudioEvent,
    local_client_num: i32,
) -> Option<PlaySoundEvent> {
    let mut play = crate::audio::play_sound_from_cgame(ev)?;
    if local_client_num >= 0
        && let PlaySoundEvent::Entity {
            entity_num, origin, ..
        } = &mut play
        && *entity_num == local_client_num
    {
        *origin = None;
    }
    Some(play)
}

/// `PostUpdate`: routes cgame audio / VFX / decal output and HUD feeds (alerts, chat, kill feed).
/// Muzzle flashes carry the shooter's weapon and ride its `tag_flash`; impact sparks take the
/// struck surface's material; water splashes spawn splash rings.
#[allow(clippy::too_many_arguments)]
pub fn route_cgame_output_system(
    frame: Res<LiveFrame>,
    session: Res<ClientGameSession>,
    mut voice: MessageWriter<crate::audio::VoiceChatEvent>,
    mut hud: ResMut<HudViewModel>,
    mut console: MessageWriter<ConsolePrintEvent>,
    (mut sounds, mut speakers, mut vehicle_engines): (
        MessageWriter<PlaySoundEvent>,
        MessageWriter<ScriptSpeakerCommand>,
        Option<ResMut<crate::audio::VehicleEngineFeed>>,
    ),
    mut vfx: MessageWriter<SpawnVfxEvent>,
    mut decals: MessageWriter<SpawnDecalEvent>,
    gore: Option<Res<GoreSettings>>,
    (mut rng, mut last_clock_epoch, mut routed): (
        Local<u32>,
        Local<u64>,
        Local<crate::vfx::routing::RoutedVfx>,
    ),
    clock: Option<Res<crate::render::PresentationClock>>,
    anchors: Option<Res<crate::render::weapons::MuzzleAnchors>>,
    mut splashes: MessageWriter<crate::render::splash::WaterSplashEvent>,
    mut prev_local_camera: Local<Option<(glam::Vec3, glam::Vec3)>>,
) {
    if crate::render::PresentationClock::take_epoch_reset(clock.as_deref(), &mut last_clock_epoch)
        && let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("cgame_vfx_route", 0))
    {
        *rng = seed;
    } else if *rng == 0
        && let Some(seed) = clock
            .as_deref()
            .and_then(|c| c.derive_seed_u32("cgame_vfx_route", 0))
    {
        *rng = seed;
    }
    if !frame.active {
        *prev_local_camera = None;
        return;
    }
    let out = &frame.output;
    let gore = gore.map(|g| *g).unwrap_or_default();
    let clip = session.link.clipmap.clone();
    let ps = session.cgame.prediction.predicted_player_state();

    // Only touch the HUD when there are alerts, so change detection is not tripped every frame.
    if !out.alerts.is_empty() {
        for line in viewmodels::apply_cgame_feeds(&mut hud, out) {
            print_console(&mut console, &line);
        }
    }

    for ev in &out.audio {
        if let Some(cmd) = script_speaker_command_from_cgame(ev) {
            speakers.write(cmd);
            continue;
        }
        if let Some(feed) = vehicle_engines.as_deref_mut() {
            match ev {
                CGameAudioEvent::Looping {
                    entity_num,
                    sound_path,
                    origin,
                    volume,
                    range,
                } => {
                    if let Some(spec) = crate::audio::classify_vehicle_engine_loop(sound_path) {
                        feed.push_loop(crate::audio::ClassicEngineObservation {
                            entity_num: *entity_num,
                            spec,
                            origin_et: *origin,
                            volume: *volume,
                            range: *range,
                        });
                        continue;
                    }
                }
                CGameAudioEvent::StopEntity { entity_num } => {
                    feed.push_stop(*entity_num);
                }
                CGameAudioEvent::ChannelSound {
                    entity_num,
                    sound_path,
                    ..
                }
                | CGameAudioEvent::Spatial {
                    entity_num: Some(entity_num),
                    sound_path,
                    ..
                } => {
                    if let Some(cue) = crate::audio::classify_vehicle_rev_cue(sound_path) {
                        feed.push_rev_cue(*entity_num, cue);
                    }
                }
                _ => {}
            }
        }
        if let Some(play) = play_sound_from_cgame_for_listener(ev, ps.client_num) {
            if crate::audio::hq::replaces(&session.cgame.state, &play) {
                continue;
            }
            if let Some(debris) = crate::bridge::scenario::nearby_slide(&session.cgame.state, &play)
            {
                sounds.write(debris);
            }
            sounds.write(play);
        }
    }
    for chat in &out.voice_chat {
        let body =
            crate::audio::voice::sender_body_in_view(&out.render, chat.client_num, ps.client_num);
        voice.write(
            crate::audio::VoiceChatEvent::from_cgame(chat, &session.cgame.state)
                .with_sender_body(body),
        );
    }

    // Live predicted camera pose for zero-lag first-person muzzle / brass / barrel-smoke VFX.
    let (eye, view_angles, third_person) = out
        .render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            etgold_cgame::CGameRenderEvent::CameraUpdate {
                origin,
                angles_deg,
                third_person,
                ..
            } => Some((*origin, *angles_deg, *third_person)),
            _ => None,
        })
        .unwrap_or_else(|| {
            (
                ps.origin + glam::Vec3::Z * ps.viewheight as f32,
                ps.viewangles,
                false,
            )
        });

    // VFX / decal routing (`CG_Bullet` / `CG_MissileHitWall` client half): `vfx::routing`.
    let route_ctx = crate::vfx::routing::VfxRouteCtx {
        clip: clip.as_deref(),
        gore,
        anchors: anchors.as_deref(),
        entities: session.cgame.interpolated_entities(),
        local: crate::vfx::routing::LocalShooter {
            client_num: ps.client_num,
            weapon: ps.weapon,
            origin: ps.origin,
            eye,
            view_angles,
            velocity: ps.velocity,
            yaw: ps.viewangles.y,
            first_person: !third_person,
            prev_camera: *prev_local_camera,
            server_cursor_hint: ps.server_cursor_hint,
            e_flags: ps.e_flags,
        },
    };
    crate::vfx::routing::route_cgame_vfx_into(out, &route_ctx, &mut rng, &mut routed);
    *prev_local_camera = Some((eye, view_angles));
    vfx.write_batch(routed.vfx.drain(..));
    decals.write_batch(routed.decals.drain(..));
    splashes.write_batch(routed.splashes.drain(..));
}
