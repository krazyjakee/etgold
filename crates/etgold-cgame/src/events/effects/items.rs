use etgold_net::EntityState;
use etgold_physics::{
    FOOTSTEP_CARPET, FOOTSTEP_GRASS, FOOTSTEP_GRAVEL, FOOTSTEP_METAL, FOOTSTEP_ROOF, FOOTSTEP_SNOW,
    FOOTSTEP_SPLASH, FOOTSTEP_TOTAL, FOOTSTEP_WOOD,
};
use glam::Vec3;

use super::super::popup::popup_message_text;
use super::super::sounds::{FOOTSTEP_SOUND_NAMES, play_local_script, start_sound, vcontrol_volume};
use super::super::{EntityEvent, EventContext, EventDispatcher};
use crate::classes::Team;
use crate::engine_api::{
    CGameAudioEvent, CGameDecalEvent, CGameHudAlert, CGameOutput, CGameVfxEvent, CHAN_AUTO,
    CHAN_BODY, CHAN_VOICE, CHAN_WEAPON, DecalKind, HudAlertChannel, PopupIcon, SND_CUTOFF_ALL,
    VfxKind,
};
use crate::items::{ItemDef, ItemType, item_by_index_for_profile};
use crate::weapons::WeaponId;

/// The pickup presentation kind for `item`: health (`IT_HEALTH` / `item_health*`, including
/// Medic packs) or ammo (`IT_AMMO` / Field Ops ammo packs); `None` for everything else.
fn pickup_vfx_kind(item: &ItemDef) -> Option<VfxKind> {
    if item.item_type == ItemType::Health || item.classname.starts_with("item_health") {
        Some(VfxKind::HealthPickup)
    } else if item.item_type == ItemType::Ammo || item.weapon == WeaponId::AmmoPack {
        Some(VfxKind::AmmoPickup)
    } else {
        None
    }
}

/// Emits the client-side pickup presentation event for a health / ammo pickup at the picking
/// player's `origin` (stock ET draws nothing; `.etgfx` `item_pickup` bindings use it).
fn push_pickup_vfx(out: &mut CGameOutput, item: Option<&ItemDef>, origin: Vec3) {
    let Some(kind) = item.and_then(pickup_vfx_kind) else {
        return;
    };
    out.vfx.push(CGameVfxEvent {
        kind,
        origin,
        direction_or_end: Vec3::Z,
        scale: 1.0,
        color: [1.0, 1.0, 1.0, 1.0],
        duration_ms: 0,
    });
}

impl EventDispatcher {
    pub(super) fn emit_item_and_player_event(
        &mut self,
        event: EntityEvent,
        parm: i32,
        ent: &EntityState,
        origin: Vec3,
        ctx: &EventContext<'_>,
        out: &mut CGameOutput,
    ) {
        match event {
            EntityEvent::Footstep
            | EntityEvent::FootstepMetal
            | EntityEvent::FootstepWood
            | EntityEvent::FootstepGrass
            | EntityEvent::FootstepGravel
            | EntityEvent::FootstepRoof
            | EntityEvent::FootstepSnow
            | EntityEvent::FootstepCarpet
            | EntityEvent::Footsplash
            | EntityEvent::Footwade
            | EntityEvent::Swim => {
                // `EV_FOOTSTEP` carries the `footstep_t` surface in `eventParm`;
                // `FOOTSTEP_TOTAL` means silent. Vanilla's per-surface `EV_FOOTSTEP_*` name it.
                if event == EntityEvent::Footstep && parm == FOOTSTEP_TOTAL {
                    return;
                }
                let surface = match event {
                    EntityEvent::Footstep => parm,
                    EntityEvent::FootstepMetal => FOOTSTEP_METAL,
                    EntityEvent::FootstepWood => FOOTSTEP_WOOD,
                    EntityEvent::FootstepGrass => FOOTSTEP_GRASS,
                    EntityEvent::FootstepGravel => FOOTSTEP_GRAVEL,
                    EntityEvent::FootstepRoof => FOOTSTEP_ROOF,
                    EntityEvent::FootstepSnow => FOOTSTEP_SNOW,
                    EntityEvent::FootstepCarpet => FOOTSTEP_CARPET,
                    _ => FOOTSTEP_SPLASH,
                };
                // `cgs.media.footsteps[surface][footstepcnt]` on `CHAN_BODY`: four clips per
                // surface (`EV_FOOTSPLASH` cycles its own counter); `FOOTSTEP_NORMAL` is the
                // character's (stone) footsteps.
                let variant = if event == EntityEvent::Footsplash {
                    self.splash_footstep_cnt
                } else {
                    self.footstep_cnt
                };
                let name = usize::try_from(surface)
                    .ok()
                    .and_then(|s| FOOTSTEP_SOUND_NAMES.get(s))
                    .unwrap_or(&FOOTSTEP_SOUND_NAMES[0]);
                let path = format!("sound/player/footsteps/{name}{}.wav", variant + 1);
                start_sound(out, ent.number, CHAN_BODY, 0, &path, origin, 1.0);
                if surface == FOOTSTEP_SNOW {
                    out.decals.push(CGameDecalEvent {
                        kind: DecalKind::Footprint,
                        origin,
                        normal: Vec3::Z,
                        radius: 6.0,
                    });
                }
            }
            EntityEvent::FallShort
            | EntityEvent::FallMedium
            | EntityEvent::FallFar
            | EntityEvent::FallNdie
            | EntityEvent::FallDmg10
            | EntityEvent::FallDmg15
            | EntityEvent::FallDmg25
            | EntityEvent::FallDmg50 => {
                // `cgs.media.landSound[eventParm]` (the `footstep_t` landed on; `FOOTSTEP_TOTAL`
                // = silent) on `CHAN_AUTO`, plus `landHurt` for the damaging falls.
                if parm != FOOTSTEP_TOTAL {
                    let name = usize::try_from(parm)
                        .ok()
                        .and_then(|s| FOOTSTEP_SOUND_NAMES.get(s))
                        .unwrap_or(&FOOTSTEP_SOUND_NAMES[0]);
                    let path = format!("sound/player/footsteps/{name}_jump.wav");
                    start_sound(out, ent.number, CHAN_AUTO, 0, &path, origin, 1.0);
                }
                if event != EntityEvent::FallShort {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        "sound/player/land_hurt.wav",
                        origin,
                        1.0,
                    );
                }
            }
            EntityEvent::WaterTouch
            | EntityEvent::WaterLeave
            | EntityEvent::WaterUnder
            | EntityEvent::WaterClear => {
                // `watrInSound` / `watrOutSound` / `watrUnSound` on `CHAN_AUTO`; surfacing after
                // running out of air (`eventParm`) also gasps.
                let sound = match event {
                    EntityEvent::WaterTouch => "sound/player/water_in.wav",
                    EntityEvent::WaterUnder => "sound/player/water_un.wav",
                    _ => "sound/player/water_out.wav",
                };
                start_sound(out, ent.number, CHAN_AUTO, 0, sound, origin, 1.0);
                if event == EntityEvent::WaterClear && parm != 0 {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        "sound/player/gasp.wav",
                        origin,
                        1.0,
                    );
                }
                // Feet crossing the surface (`scale` 1.0) or the head going under / coming back
                // up (`scale` 0.5); the client sizes the splash from the player's speed.
                let (kind, scale) = match event {
                    EntityEvent::WaterTouch => (VfxKind::WaterEnter, 1.0),
                    EntityEvent::WaterUnder => (VfxKind::WaterEnter, 0.5),
                    EntityEvent::WaterLeave => (VfxKind::WaterExit, 1.0),
                    _ => (VfxKind::WaterExit, 0.5),
                };
                out.vfx.push(CGameVfxEvent {
                    kind,
                    origin,
                    direction_or_end: Vec3::Z,
                    scale,
                    color: [0.85, 0.92, 1.0, 0.8],
                    duration_ms: 400,
                });
            }
            EntityEvent::ItemPickup
            | EntityEvent::ItemPickupQuiet
            | EntityEvent::GlobalItemPickup => {
                let item = item_by_index_for_profile(parm, ctx.game_profile);
                if event != EntityEvent::ItemPickupQuiet
                    && let Some(item) = item
                    && !item.pickup_sound.is_empty()
                {
                    start_sound(
                        out,
                        ent.number,
                        CHAN_AUTO,
                        0,
                        item.pickup_sound,
                        origin,
                        1.0,
                    );
                }
                push_pickup_vfx(out, item, origin);
            }
            EntityEvent::GeneralSound | EntityEvent::GeneralSoundVolume => {
                // `trap_S_StartSoundVControl(NULL, es->number, CHAN_VOICE, sound, 255 /
                // onFireStart)`; script names play through `.sounds`.
                if let Some(path) = ctx.game_sound(parm) {
                    let volume = if event == EntityEvent::GeneralSoundVolume {
                        vcontrol_volume(ent.on_fire_start)
                    } else {
                        1.0
                    };
                    start_sound(out, ent.number, CHAN_VOICE, 0, path, origin, volume);
                }
            }
            EntityEvent::GlobalSound
            | EntityEvent::GlobalClientSound
            | EntityEvent::GlobalTeamSound => {
                // `EV_GLOBAL_TEAM_SOUND` is for the viewed player's team (`es->teamNum`),
                // `EV_GLOBAL_CLIENT_SOUND` for the viewed client only (`es->teamNum` holds it).
                let audible = match event {
                    EntityEvent::GlobalTeamSound => ctx.local_team as i32 == ent.team_num,
                    EntityEvent::GlobalClientSound => ctx.local_client_num == ent.team_num,
                    _ => true,
                };
                if audible && let Some(path) = ctx.game_sound(parm) {
                    out.audio.push(CGameAudioEvent::Global {
                        sound_path: path.into(),
                        volume: 1.0,
                    });
                }
            }
            EntityEvent::StopStreamingSound => {
                // `trap_S_StartSoundEx(NULL, es->number, CHAN_WEAPON, 0, SND_CUTOFF_ALL)`: kill
                // the weapon sound (a reload in progress), nothing else.
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    SND_CUTOFF_ALL,
                    "",
                    origin,
                    1.0,
                );
            }
            EntityEvent::PlayerRevive => {
                // `cg_event.c:3028-3044`: record `cg.lastReviveTime` when the viewed client is the
                // reviver so the 650 ms syringe visual recovery shader activates.
                if ent.client_num == ctx.local_client_num {
                    self.last_revive_time_ms = Some(ctx.server_time_ms);
                }
                start_sound(
                    out,
                    ent.number,
                    CHAN_VOICE,
                    0,
                    "sound/misc/vo_revive.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::MedicCall => {
                // `sndMedicCall[team]` of the calling client on `CHAN_AUTO` (speech: the voice
                // bus); nothing for spectators.
                let team = ctx
                    .team_of(ent.number)
                    .unwrap_or_else(|| Team::from_i32(ent.team_num));
                let sound_path = match team {
                    Team::Axis => Some("sound/chat/axis/medic.wav"),
                    Team::Allies => Some("sound/chat/allies/medic.wav"),
                    _ => None,
                };
                if let Some(sound_path) = sound_path {
                    start_sound(out, ent.number, CHAN_AUTO, 0, sound_path, origin, 1.0);
                }
            }
            EntityEvent::DisguiseSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_WEAPON,
                    0,
                    "sound/misc/body_pickup.wav",
                    origin,
                    1.0,
                );
            }
            EntityEvent::ShoveSound => {
                start_sound(
                    out,
                    ent.number,
                    CHAN_AUTO,
                    0,
                    "sound/weapons/impact/flesh1.wav",
                    origin,
                    vcontrol_volume(255),
                );
            }
            EntityEvent::PopupMessage => {
                // `CG_GetPMItemText` / `CG_PlayPMItemSound`: `effect1Time` is the
                // `popupMessageType_t`, `effect2Time` the action (or team), `effect3Time` the
                // `CS_OID_TRIGGERS` / `CS_STRINGS` index (or client), `density` the flag state.
                if let Some(message) = popup_message_text(ent, ctx) {
                    out.alerts.push(CGameHudAlert {
                        channel: HudAlertChannel::Popup,
                        message,
                        team: None,
                        duration_ms: 4000,
                        icon: PopupIcon::from_i32(ent.effect1_time),
                    });
                }
                self.play_popup_sound(ent, ctx, out);
            }
            EntityEvent::ArtyMessage | EntityEvent::AirstrikeMessage => {
                // `G_GlobalClientEvent` only reaches the calling Field Ops (`SVF_SINGLECLIENT`);
                // the HQ text comes as chat (`G_HQSay`). `density`: 0 denied, 1 aborted (can't
                // see target), 2 firing; `effect1Time` set = don't buffer the voice-over.
                let kind = if event == EntityEvent::ArtyMessage {
                    "ffe"
                } else {
                    "airstrike"
                };
                let suffix = match ent.density {
                    0 => Some("_denied"),
                    1 => Some("_abort"),
                    2 => Some(""),
                    _ => None,
                };
                if let Some(suffix) = suffix {
                    let team = if ctx.local_team == Team::Axis {
                        "axis"
                    } else {
                        "allies"
                    };
                    let script = format!("{team}_hq_{kind}{suffix}");
                    play_local_script(out, &script, ent.effect1_time == 0);
                }
            }
            EntityEvent::FlagIndicator => {
                out.alerts.push(CGameHudAlert {
                    channel: HudAlertChannel::Objective,
                    message: "Objective flag status updated".to_owned(),
                    team: None,
                    duration_ms: 3000,
                    icon: Some(PopupIcon::Objective),
                });
            }
            _ => {
                unreachable!(
                    "non-item/player event routed to emit_item_and_player_event: {event:?}"
                )
            }
        }
    }
}
