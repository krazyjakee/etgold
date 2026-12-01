//! Engine trait boundary (`ClientEngineApi` / `CGameModule`) per Technical Specification ADR #2.
//!
//! Keeps `etgold-cgame` 100% Bevy-free and decoupled from rendering, audio, and OS I/O so game
//! logic can be tested headlessly and optionally swapped with a future native FFI host layer.

use std::borrow::Cow;
use std::collections::BTreeMap;

use etgold_net::{Gamestate, Snapshot, UserCmd};
use etgold_physics::{ClipMap, TraceResult};
use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::classes::Team;
use crate::events::MeansOfDeath;
use crate::interp::InterpolatedEntity;
use crate::weapons::WeaponId;

/// Errors returned by [`CGameModule`] lifecycle or frame operations.
#[derive(Debug, Error)]
pub enum CGameError {
    /// Module was ticked or updated before [`CGameModule::init`].
    #[error("cgame module is not initialized")]
    NotInitialized,
    /// Invalid or malformed server configstring payload.
    #[error("invalid configstring {index}: {reason}")]
    InvalidConfigstring {
        /// Configstring index (`0..1024`).
        index: u16,
        /// Human-readable reason.
        reason: String,
    },
    /// Invalid entity or snapshot payload.
    #[error("invalid snapshot data: {0}")]
    InvalidSnapshot(String),
}

/// High-level render command emitted by `cgame` for the engine renderer (native Z-up space).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CGameRenderEvent {
    /// Update the active first-person, third-person or spectator camera pose and field of view
    /// (`cg.refdef` from `CG_CalcViewValues`).
    CameraUpdate {
        /// Camera world origin in native id Tech 3 Z-up Quake units (bob, kicks, shake and the
        /// third-person offset already applied).
        origin: Vec3,
        /// Camera view angles `[pitch, yaw, roll]` in degrees.
        angles_deg: Vec3,
        /// Horizontal field of view in degrees after the ET:Legacy Hor+ widescreen correction
        /// for the viewport given to `CGameRuntime::set_viewport`.
        fov_x_deg: f32,
        /// Vertical field of view in degrees (`refdef.fov_y`): use this for the projection.
        fov_y_deg: f32,
        /// `ps.leanf` lean offset in units (`-28.0..=28.0`); its roll and eye offset are already
        /// in `origin` / `angles_deg`.
        leanf: f32,
        /// Whether the sniper scope overlay is active (`cg.zoomed`).
        scoped: bool,
        /// Whether the binocular overlay is active (`cg.zoomedBinoc`).
        binoculars: bool,
        /// Mouse sensitivity multiplier (`cg.zoomSensitivity`; `1.0` unzoomed, `0.0` frozen).
        zoom_sensitivity: f32,
        /// Third-person or death camera (`cg.renderingThirdPerson`): hide the viewmodel, draw
        /// the local body.
        third_person: bool,
    },
    /// Sync interpolated world entity transform and model state.
    EntitySync {
        /// Networked entity index.
        entity_num: i32,
        /// Interpolated world origin (Z-up).
        origin: Vec3,
        /// Interpolated world angles `[pitch, yaw, roll]` in degrees.
        angles_deg: Vec3,
        /// Inline BSP brush model index (`*1`, `*2`, ...) if this entity is a brush mover.
        inline_model: Option<usize>,
        /// Resolved model path from `CS_MODELS`, if any.
        model_path: Option<String>,
        /// Active weapon ID on this entity, if applicable.
        weapon: Option<WeaponId>,
        /// Entity type (`entityType_t`).
        e_type: i32,
    },
    /// Update first-person weapon viewmodel transform and spread.
    ViewModelUpdate {
        /// Active weapon (`WeaponId::None` when unarmed).
        weapon: WeaponId,
        /// Model path for the active weapon viewmodel (empty when unarmed).
        model_path: String,
        /// Local position offset (bob + recoil) in view space.
        offset: Vec3,
        /// Local angular offset `[pitch, yaw, roll]` (sway + recoil) in degrees.
        angles_deg: Vec3,
        /// Current crosshair spread radius in virtual pixels.
        crosshair_spread: f32,
    },
    /// A scripted `CS_DLIGHTS` light-style dlight on an entity this frame (`CG_AddLightstyle`);
    /// entities without one this frame have no light (switched off or out of the snapshot).
    ScriptedLight {
        /// Entity carrying the light.
        entity_num: i32,
        /// Light origin (`cent->lerpOrigin`, Z-up).
        origin: Vec3,
        /// Linear RGB colour from `constantLight` (`0.0..=1.0`).
        color: [f32; 3],
        /// Style brightness (`0.0..=20.0`; style `'m'` is about `0.86`).
        intensity: f32,
        /// Light radius in Quake units (`256`).
        radius: f32,
    },
    /// `CG_DrawFlashFade`: full-screen black fade (`CS_SCREENFADE`) at `alpha` (`0.0` = none).
    ScreenFade {
        /// Current fade alpha `0.0..=1.0` (`cgs.fadeAlphaCurrent`).
        alpha: f32,
    },
}

/// Action carried by [`CGameAudioEvent::AlertSpeaker`] (`EV_ALERT_SPEAKER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScriptSpeakerAction {
    /// Toggle speaker active state (`otherEntityNum2 == 0` or default).
    Toggle,
    /// Activate speaker (`otherEntityNum2 == 2`).
    On,
    /// Deactivate speaker (`otherEntityNum2 == 1`).
    Off,
}

/// `soundChannel_t` `CHAN_AUTO`: never overrides a playing sound.
pub const CHAN_AUTO: i32 = 0;
/// `soundChannel_t` `CHAN_LOCAL`: menu sounds.
pub const CHAN_LOCAL: i32 = 1;
/// `soundChannel_t` `CHAN_WEAPON`.
pub const CHAN_WEAPON: i32 = 2;
/// `soundChannel_t` `CHAN_VOICE`.
pub const CHAN_VOICE: i32 = 3;
/// `soundChannel_t` `CHAN_ITEM`.
pub const CHAN_ITEM: i32 = 4;
/// `soundChannel_t` `CHAN_BODY`.
pub const CHAN_BODY: i32 = 5;
/// `soundChannel_t` `CHAN_LOCAL_SOUND`: chat messages etc.
pub const CHAN_LOCAL_SOUND: i32 = 6;
/// `soundChannel_t` `CHAN_ANNOUNCER`: announcer voices.
pub const CHAN_ANNOUNCER: i32 = 7;

/// `S_StartSoundEx` flag `SND_OKTOCUT`: a later sound on the slot may cut this one.
pub const SND_OKTOCUT: u8 = 0x01;
/// `SND_REQUESTCUT`: this sound cuts an `SND_OKTOCUT` sound on the slot.
pub const SND_REQUESTCUT: u8 = 0x02;
/// `SND_CUTOFF`: cut off the sounds on the slot that allow it.
pub const SND_CUTOFF: u8 = 0x04;
/// `SND_CUTOFF_ALL`: cut off every sound on the slot (with an empty path: just stop them).
pub const SND_CUTOFF_ALL: u8 = 0x08;
/// `SND_NOCUT`: never cut this sound.
pub const SND_NOCUT: u8 = 0x10;
/// `SND_NO_ATTENUATION`: play at full volume regardless of distance.
pub const SND_NO_ATTENUATION: u8 = 0x20;
/// `SND_PAUSABLE`: stopped with the entity's channel sounds (reloads killed on death).
pub const SND_PAUSABLE: u8 = 0x40;

/// `SOUND_RANGE_DEFAULT`: attenuation range of `trap_S_StartSound` and speakers.
pub const SOUND_RANGE_DEFAULT: f32 = 1250.0;

/// Spatial audio playback command emitted by `cgame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CGameAudioEvent {
    /// Positional 3D sound effect emitted in world space.
    Spatial {
        /// Sound asset path (e.g. `"sound/weapons/mp40/mp40_fire.wav"`).
        sound_path: String,
        /// Source world origin (Z-up).
        origin: Vec3,
        /// Associated entity index, if attached to a moving entity.
        entity_num: Option<i32>,
        /// Normalized volume (`0.0..=1.0`).
        volume: f32,
        /// Attenuation radius in Quake units.
        max_distance: f32,
    },
    /// Non-positional 2D sound (announcer, UI click, global pickup, global team alert).
    Global {
        /// Sound asset path.
        sound_path: String,
        /// Normalized volume (`0.0..=1.0`).
        volume: f32,
    },
    /// `trap_S_StartSoundEx(origin, entnum, channel, sfx, flags)`: a sound on an explicit
    /// `(entity, soundChannel_t)` slot with `SND_*` cut flags. A new sound replaces the one on
    /// the same slot following the cut rules; an empty `sound_path` with [`SND_CUTOFF_ALL`]
    /// only stops the slot (`EV_STOPSTREAMINGSOUND`). Script names (no file extension)
    /// resolve through `.sounds`.
    ChannelSound {
        /// Entity owning the slot (`-1` = the local listener).
        entity_num: i32,
        /// `soundChannel_t` ([`CHAN_AUTO`] ..= [`CHAN_ANNOUNCER`]).
        channel: i32,
        /// `SND_*` flags ([`SND_OKTOCUT`] ...).
        flags: u8,
        /// Sound asset path or `.sounds` script name.
        sound_path: String,
        /// World origin (Z-up); `None` plays it locally (`S_StartLocalSound`).
        origin: Option<Vec3>,
        /// Normalized volume (`0.0..=1.0`, `trap_S_StartSoundVControl` volume / 255).
        volume: f32,
        /// Attenuation range in Quake units ([`SOUND_RANGE_DEFAULT`]).
        max_distance: f32,
    },
    /// Looping ambient or entity sound update (e.g. flamethrower, tank engine, dynamite beep).
    Looping {
        /// Source entity index.
        entity_num: i32,
        /// Sound asset path.
        sound_path: String,
        /// Source world origin (Z-up).
        origin: Vec3,
        /// Linear loop volume: `onFireStart / 255` for speakers, movers and brush models,
        /// else `1.0` (`DEFAULT_SPEAKER_VOLUME`).
        volume: f32,
        /// Attenuation range: an `ET_SPEAKER`'s `dmgFlags` when set, else
        /// [`SOUND_RANGE_DEFAULT`] (`DEFAULT_SPEAKER_RANGE`).
        range: f32,
    },
    /// Stop active streaming or looping sound on an entity.
    StopEntity {
        /// Target entity index.
        entity_num: i32,
    },
    /// Trigger a scripted `.sps` map speaker (`EV_ALERT_SPEAKER`).
    AlertSpeaker {
        /// Speaker index in `.sps` file order (`ent.other_entity_num`).
        speaker_index: usize,
        /// Toggle / On / Off action (`ent.other_entity_num2`).
        action: ScriptSpeakerAction,
    },
}

/// Visual effect category emitted for the particle / shader VFX backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VfxKind {
    /// Weapon muzzle flash burst.
    MuzzleFlash,
    /// Bullet tracer line from muzzle to impact.
    BulletTracer,
    /// High-energy rail / sniper trail.
    RailTrail,
    /// Impact sparks against metal or stone.
    ImpactSparks,
    /// Blood puff on flesh impact.
    BloodImpact,
    /// Explosive fireball + shockwave (grenade, panzerfaust, dynamite, satchel, mortar).
    Explosion,
    /// Mortar shell earth/debris plume.
    MortarBlast,
    /// Smoke cloud (Covert Ops smoke grenade, airstrike marker, or explosion smoke).
    SmokePlume,
    /// Flamethrower jet burst.
    FlameStream,
    /// Water splash ring.
    WaterSplash,
    /// Player gibs burst.
    Gibs,
    /// Ejected brass shell casing.
    BrassEject,
    /// A player's body breaking a water surface on the way in (`EV_WATER_TOUCH` /
    /// `EV_WATER_UNDER`). `origin` is the player origin; `scale` is `1.0` when the feet enter the
    /// water and `0.5` when the head goes under.
    WaterEnter,
    /// A player's body breaking a water surface on the way out (`EV_WATER_LEAVE` /
    /// `EV_WATER_CLEAR`). `origin` is the player origin; `scale` is `1.0` when the feet leave
    /// the water and `0.5` when the head comes back up.
    WaterExit,
    /// A player picked up a health item (`EV_ITEM_PICKUP*` of an `item_health*` / `IT_HEALTH`
    /// item, including Medic packs). `origin` is the player's origin. Stock ET draws nothing
    /// for this; the client's seasonal themes hang their pickup bursts on it.
    HealthPickup,
    /// A player picked up ammo (`IT_AMMO`, or a Field Ops `weapon_magicammo` pack). `origin` is
    /// the player's origin. Stock ET draws nothing for this.
    AmmoPickup,
}

/// Particle / VFX spawn command emitted by `cgame` (native Z-up space).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameVfxEvent {
    /// Effect classification.
    pub kind: VfxKind,
    /// Primary world origin (Z-up).
    pub origin: Vec3,
    /// Surface normal, direction vector, or secondary target endpoint (e.g. tracer end).
    pub direction_or_end: Vec3,
    /// Effect radius or scale multiplier.
    pub scale: f32,
    /// Optional RGBA tint color (`0.0..=1.0`).
    pub color: [f32; 4],
    /// Optional effect duration in milliseconds (`0` = one-shot).
    pub duration_ms: i32,
}

/// Persistent world surface decal kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DecalKind {
    /// Standard bullet hole on stone/wood/concrete.
    BulletHole,
    /// Metallic bullet scorch / dent.
    BulletHoleMetal,
    /// Explosive blast scorch mark.
    BlastScorch,
    /// Blood splatter decal.
    BloodSplatter,
    /// Footstep print (snow/mud).
    Footprint,
}

/// World-projected decal command emitted by `cgame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameDecalEvent {
    /// Decal type.
    pub kind: DecalKind,
    /// Impact point in native Z-up world coordinates.
    pub origin: Vec3,
    /// Outward surface normal.
    pub normal: Vec3,
    /// Decal radius in Quake units.
    pub radius: f32,
}

/// Transient dynamic combat light command emitted by `cgame`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameLightEvent {
    /// Light world origin (Z-up).
    pub origin: Vec3,
    /// Linear RGB color (`0.0..=1.0`).
    pub color: [f32; 3],
    /// Light radius in Quake units.
    pub radius: f32,
    /// Lifetime in milliseconds.
    pub duration_ms: i32,
}

/// Killfeed / obituary record emitted on `EV_OBITUARY`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CGameKillFeedEntry {
    /// Server timestamp when the kill occurred.
    pub timestamp_ms: i32,
    /// Attacker client slot (`None` for world / environment deaths).
    pub attacker_client_num: Option<i32>,
    /// Attacker display name (`None` for world deaths).
    pub attacker_name: Option<String>,
    /// Victim client slot.
    pub victim_client_num: i32,
    /// Victim display name.
    pub victim_name: String,
    /// Means of death (`MOD_*`).
    pub means_of_death: MeansOfDeath,
    /// Whether attacker and victim are the same client.
    pub is_suicide: bool,
    /// Headshot kill (`ent->loopSound` set, `PM_DEATH_HEADSHOT` icon in `CG_Obituary`).
    pub headshot: bool,
    /// Attacker weapon (`ent->weapon`, [`WeaponId::None`] when unknown).
    pub weapon: WeaponId,
}

/// HUD alert / centerprint / objective notification emitted by `cgame`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CGameHudAlert {
    /// Alert priority / display slot.
    pub channel: HudAlertChannel,
    /// Alert text (may contain Quake color codes).
    pub message: String,
    /// Associated team, if team-colored.
    pub team: Option<Team>,
    /// Display duration in milliseconds.
    pub duration_ms: i32,
    /// Popup icon (`cpm "text" <iconType>`), `None` for non-`cpm` alerts.
    pub icon: Option<PopupIcon>,
}

/// `popupMessageType_t` (`bg_public.h`): the icon of a top-left popup (`cgs.media.pmImages`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum PopupIcon {
    /// `PM_DYNAMITE`.
    Dynamite = 0,
    /// `PM_CONSTRUCTION`.
    Construction,
    /// `PM_MINES`.
    Mines,
    /// `PM_DEATH`.
    Death,
    /// `PM_MESSAGE` (default).
    #[default]
    Message,
    /// `PM_OBJECTIVE`.
    Objective,
    /// `PM_DESTRUCTION`.
    Destruction,
    /// `PM_TEAM`.
    Team,
    /// `PM_AMMOPICKUP`.
    AmmoPickup,
    /// `PM_HEALTHPICKUP`.
    HealthPickup,
    /// `PM_WEAPONPICKUP`.
    WeaponPickup,
    /// `PM_CONNECT`.
    Connect,
    /// `PM_DEATH_HEADSHOT`.
    DeathHeadshot,
    /// `PM_ANNOUNCE`.
    Announce,
    /// `PM_DISCONNECT`.
    Disconnect,
}

impl PopupIcon {
    /// Every `popupMessageType_t` value in wire order (`PM_NUM_TYPES` entries).
    pub const ALL: [Self; 15] = [
        Self::Dynamite,
        Self::Construction,
        Self::Mines,
        Self::Death,
        Self::Message,
        Self::Objective,
        Self::Destruction,
        Self::Team,
        Self::AmmoPickup,
        Self::HealthPickup,
        Self::WeaponPickup,
        Self::Connect,
        Self::DeathHeadshot,
        Self::Announce,
        Self::Disconnect,
    ];

    /// `popupMessageType_t` from its number, `None` outside `0..PM_NUM_TYPES`.
    #[must_use]
    pub fn from_i32(v: i32) -> Option<Self> {
        usize::try_from(v)
            .ok()
            .and_then(|i| Self::ALL.get(i).copied())
    }

    /// `cpm` icon selection (`CG_ServerCommand`): an empty / invalid `iconType` argument is
    /// `PM_MESSAGE`, and any text containing `" disconnected"` is `PM_DISCONNECT`.
    #[must_use]
    pub fn for_cpm(text: &str, icon_arg: &str) -> Self {
        if text.contains(" disconnected") {
            return Self::Disconnect;
        }
        if icon_arg.is_empty() {
            return Self::Message;
        }
        Self::from_i32(crate::objectives::c_atoi(icon_arg)).unwrap_or(Self::Message)
    }
}

/// Chat line received via the `chat` / `tchat` server commands (`CG_AddToTeamChat`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameChatMessage {
    /// Sending client slot, or `None` for console / server messages (`-1` in C).
    pub client_num: Option<i32>,
    /// Chat text (`Cmd_Argv(1)`, may contain Quake color codes).
    pub text: String,
    /// Whether this is a team chat line (`tchat`).
    pub team_only: bool,
    /// `tchat` sender origin (`Cmd_Argv(3..=5)`), `None` for `chat`.
    pub origin: Option<Vec3>,
    /// `tchat` sender location (`CG_BuildLocationString(.., LOC_TCHAT)` without the leading
    /// `^3`), `None` for `chat` and `[nol]` lines.
    pub location: Option<String>,
}

/// Target HUD channel for [`CGameHudAlert`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HudAlertChannel {
    /// Center-screen banner (`cp`).
    CenterPrint,
    /// Top-left popup notification (`cpm`).
    Popup,
    /// Objective status announcement (dynamite planted/defused, spawn captured).
    Objective,
    /// `CG_ObjectivePrint` ("You are near the Old City Wall"): re-sent every frame the
    /// predicted player is next to an objective trigger (`CG_TouchTriggerPrediction`) and
    /// fading out 250 ms after the last one.
    ObjectivePrint,
    /// Chat / console print line.
    Chat,
    /// Top-of-screen rotating banner (`bp`, `CG_AddToBannerPrint`).
    Banner,
}

/// Voice chat scope (`SAY_ALL` / `SAY_TEAM` / `SAY_BUDDY`, plus HQ system messages).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VoiceChatMode {
    /// `vchat` (everyone).
    All,
    /// `vtchat` (team).
    Team,
    /// `vbchat` (fireteam / buddies).
    Fireteam,
    /// `vschat` HQ system message (`HQMessages`).
    Hq,
}

/// Voice chat event (`CG_VoiceChat` / `vschat`) for the audio + voice sprite + chat systems.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameVoiceChat {
    /// Delivery scope.
    pub mode: VoiceChatMode,
    /// Sending client slot.
    pub client_num: i32,
    /// Voice chat id (`"Medic"`, `"FollowMe"`, ...) or, for [`VoiceChatMode::Hq`], the full
    /// voice script name (`"axis_hq_need_medic"`).
    pub voice_id: String,
    /// Play the sound without a chat line (`voiceOnly`).
    pub voice_only: bool,
    /// Sender origin for team / fireteam voice chats (location string, positional sprite).
    pub origin: Option<Vec3>,
    /// Server-chosen random number selecting the sound variant.
    pub random: f32,
    /// Explicit variant number (`vsayNum`, `-1` = random).
    pub vsay_num: i32,
    /// Custom chat text (or the HQ chat string), may be empty.
    pub custom_message: String,
}

/// Renderer shader remap (`remapShader`, `CS_SHADERSTATE` -> `trap_R_RemapShader`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameShaderRemap {
    /// Shader to replace on every surface that uses it.
    pub old_shader: String,
    /// Replacement shader.
    pub new_shader: String,
    /// Shader time offset in seconds.
    pub time_offset: f32,
}

/// XP gain / loss popup (`xpgain <skill> <points> "<reason>"`, `CG_AddPMItemXP`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameXpGain {
    /// Skill index (`SK_*`, icon selection).
    pub skill: i32,
    /// XP delta (negative = loss).
    pub points: f32,
    /// Reason text.
    pub reason: String,
}

/// Interactive prompt requested by the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CGamePrompt {
    /// `complaint <client>`: offer to file a teamkill complaint against `client_num`
    /// (answered with `vote yes` / `vote no`) until `expires_at_ms`.
    Complaint {
        /// Offending client slot.
        client_num: i32,
        /// Server time when the prompt disappears.
        expires_at_ms: i32,
    },
    /// `complaint <negative code>`: complaint result banner.
    ComplaintStatus {
        /// Status code (`-1` filed ... `-5` bot).
        code: i32,
        /// Display text.
        message: String,
    },
    /// `reqforcespawn`: open the tap-out popup (`UIMENU_WM_TAPOUT[_LMS]`); accepting sends
    /// `forcetapout`.
    TapOut {
        /// Last Man Standing variant.
        last_man_standing: bool,
    },
}

/// Which weapon hand or mounted emplacement fired a [`CGameShotEvent`] (#387).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ShotHand {
    /// Primary / right-hand weapon (`EV_FIRE_WEAPON`, `EV_FIRE_WEAPON_LASTSHOT`).
    #[default]
    Main,
    /// Left-hand akimbo pistol (`EV_FIRE_WEAPONB`).
    AkimboLeft,
    /// Mounted emplacement or tank machine gun (`EV_FIRE_WEAPON_MG42`,
    /// `EV_FIRE_WEAPON_MOUNTEDMG42`, `EV_FIRE_WEAPON_AAGUN`, or `BG_PlayerMounted`).
    Mounted,
}

/// Explicit per-shot presentation record carried across the `cgame` boundary (#387).
///
/// Retains the exact shooter entity, event-time weapon, firing hand, `eFlags`, and origin so
/// held-weapon flashes, first-person viewmodels, and VFX/brass routing never reconstruct shot
/// identity from spatial audio origins or re-read a later weapon state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameShotEvent {
    /// Shooter entity number (`ent.number` / `ps.client_num`).
    pub shooter_entity_num: i32,
    /// Weapon that fired at event time.
    pub weapon: WeaponId,
    /// Firing hand or mounted gun slot (`EV_FIRE_WEAPON` vs `EV_FIRE_WEAPONB` vs mounted).
    pub hand: ShotHand,
    /// Shooter `eFlags` at event time (`EF_ZOOMING`, `EF_MG42_ACTIVE`, `EF_AAGUN_ACTIVE`,
    /// `EF_MOUNTEDTANK`, etc.).
    pub e_flags: i32,
    /// World origin (Z-up) of the shot event.
    pub origin: Vec3,
    /// Whether this was a last-shot event (`EV_FIRE_WEAPON_LASTSHOT`).
    pub last_shot: bool,
    /// Whether this shot used a mounted weapon (`EV_FIRE_WEAPON_MG42`,
    /// `EV_FIRE_WEAPON_MOUNTEDMG42`, `EV_FIRE_WEAPON_AAGUN`, or `BG_PlayerMounted`).
    pub mounted: bool,
}

/// Hit-feedback classification matching ET:Legacy `hitEvent_t` (`bg_public.h`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HitEventKind {
    /// `HIT_TEAMSHOT = 1`.
    Team,
    /// `HIT_HEADSHOT = 2`.
    Head,
    /// `HIT_BODYSHOT = 3`.
    Body,
}

impl HitEventKind {
    /// Decodes an ET:Legacy `hitEvent_t` wire value (`EV_BULLET` `modelindex` or
    /// `EV_PLAYER_HIT` `eventParm`); `HIT_NONE` (`0`) and unknown values return `None`.
    #[must_use]
    pub const fn from_wire(value: i32) -> Option<Self> {
        match value {
            1 => Some(Self::Team),
            2 => Some(Self::Head),
            3 => Some(Self::Body),
            _ => None,
        }
    }
}

/// Attacker hit confirmation emitted by `EV_BULLET` (`es->otherEntityNum`, `es->modelindex`)
/// and `EV_PLAYER_HIT` (`es->clientNum`, `es->eventParm`) matching ET:Legacy `CG_PlayHitSound`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CGameHitEvent {
    /// Attacker client slot (`es->otherEntityNum` for `EV_BULLET`, `es->clientNum` for
    /// `EV_PLAYER_HIT`).
    pub attacker_client_num: i32,
    /// Hit classification (`HIT_TEAMSHOT`, `HIT_HEADSHOT`, or `HIT_BODYSHOT`).
    pub kind: HitEventKind,
}

/// Explicit player-gib record emitted by `EV_GIB_PLAYER` (`CG_GibPlayer`).
///
/// Carries the target body entity number, decoded damage direction, and heavy-direct-gib flag
/// so the client can sample the body's posed skeletal `gibTags[]` before `ET_INVISIBLE` removes
/// it, project `GIB_BLOOD_DOTS`, emit junction blood clouds, and knock off the helmet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CGameGibEvent {
    /// Body entity number (`es->otherEntityNum` on temp-entity `EV_GIB_PLAYER`, or `es->number`
    /// when attached directly to the player / corpse entity).
    pub body_entity_num: i32,
    /// World origin (Z-up) of the gib event (`es->pos.trBase`).
    pub origin: Vec3,
    /// Decoded damage direction (`ByteToDir(es->eventParm)`).
    pub dir: Vec3,
    /// `es->weapon != 0` on ET:Legacy temp-entity `EV_GIB_PLAYER` (`directHeavyScale = 1.75`).
    pub heavy_direct_gib: bool,
}

/// Aggregated typed output produced by a single `cgame` frame or event batch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CGameOutput {
    /// Render scene updates (camera, entities, viewmodel).
    pub render: Vec<CGameRenderEvent>,
    /// Spatial and global audio commands.
    pub audio: Vec<CGameAudioEvent>,
    /// Particle / VFX spawn commands.
    pub vfx: Vec<CGameVfxEvent>,
    /// Surface decal projection commands.
    pub decals: Vec<CGameDecalEvent>,
    /// Transient dynamic combat lights.
    pub lights: Vec<CGameLightEvent>,
    /// Explicit per-shot presentation records (`EV_FIRE_WEAPON*`, `EV_FIRE_WEAPON_MG42`, ...).
    pub shots: Vec<CGameShotEvent>,
    /// Attacker hit confirmations (`EV_BULLET` `modelindex` and `EV_PLAYER_HIT` `eventParm`).
    pub hits: Vec<CGameHitEvent>,
    /// Player gib records (`EV_GIB_PLAYER` -> `CG_GibPlayer`).
    pub gibs: Vec<CGameGibEvent>,
    /// Newly recorded obituary / killfeed entries.
    pub kill_feed: Vec<CGameKillFeedEntry>,
    /// HUD notifications and alerts.
    pub alerts: Vec<CGameHudAlert>,
    /// Chat lines received this frame / event batch.
    pub chat: Vec<CGameChatMessage>,
    /// Reliable client commands to queue to the server (e.g. `team`, `class`, `vote`).
    pub client_commands: Vec<String>,
    /// Voice chat events (`vchat`, `vtchat`, `vbchat`, `vschat`).
    pub voice_chat: Vec<CGameVoiceChat>,
    /// Renderer shader remaps (`remapShader`, `CS_SHADERSTATE`).
    pub shader_remaps: Vec<CGameShaderRemap>,
    /// XP popups (`xpgain`).
    pub xp_gains: Vec<CGameXpGain>,
    /// Server-requested prompts (`complaint`, `reqforcespawn`).
    pub prompts: Vec<CGamePrompt>,
    /// Local console commands for the host command buffer (`trap_SendConsoleCommand`), e.g.
    /// `+reload` / `-reload` from `weapalt`, `-zoom`, `+prone`, `followprev`.
    pub console_commands: Vec<String>,
}

impl CGameOutput {
    /// Create an empty [`CGameOutput`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all event buffers while retaining their heap allocations for the next frame.
    pub fn clear(&mut self) {
        self.render.clear();
        self.audio.clear();
        self.vfx.clear();
        self.decals.clear();
        self.lights.clear();
        self.shots.clear();
        self.hits.clear();
        self.gibs.clear();
        self.kill_feed.clear();
        self.alerts.clear();
        self.chat.clear();
        self.client_commands.clear();
        self.voice_chat.clear();
        self.shader_remaps.clear();
        self.xp_gains.clear();
        self.prompts.clear();
        self.console_commands.clear();
    }

    /// Returns `true` if no events or commands were emitted.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.render.is_empty()
            && self.audio.is_empty()
            && self.vfx.is_empty()
            && self.decals.is_empty()
            && self.lights.is_empty()
            && self.shots.is_empty()
            && self.hits.is_empty()
            && self.gibs.is_empty()
            && self.kill_feed.is_empty()
            && self.alerts.is_empty()
            && self.chat.is_empty()
            && self.client_commands.is_empty()
            && self.voice_chat.is_empty()
            && self.shader_remaps.is_empty()
            && self.xp_gains.is_empty()
            && self.prompts.is_empty()
            && self.console_commands.is_empty()
    }

    /// Append all events from `other` into `self`.
    pub fn extend(&mut self, mut other: Self) {
        self.render.append(&mut other.render);
        self.audio.append(&mut other.audio);
        self.vfx.append(&mut other.vfx);
        self.decals.append(&mut other.decals);
        self.lights.append(&mut other.lights);
        self.shots.append(&mut other.shots);
        self.hits.append(&mut other.hits);
        self.gibs.append(&mut other.gibs);
        self.kill_feed.append(&mut other.kill_feed);
        self.alerts.append(&mut other.alerts);
        self.chat.append(&mut other.chat);
        self.client_commands.append(&mut other.client_commands);
        self.voice_chat.append(&mut other.voice_chat);
        self.shader_remaps.append(&mut other.shader_remaps);
        self.xp_gains.append(&mut other.xp_gains);
        self.prompts.append(&mut other.prompts);
        self.console_commands.append(&mut other.console_commands);
    }
}

/// A cvar the cgame reads (`cg_cvars.c` registration table subset).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CGameCvarDef {
    /// Cvar name.
    pub name: &'static str,
    /// ET:Legacy default value.
    pub default: &'static str,
    /// `CVAR_ARCHIVE`.
    pub archive: bool,
    /// `CVAR_USERINFO` (sent to the server in the userinfo string).
    pub userinfo: bool,
    /// `CVAR_CHEAT`.
    pub cheat: bool,
}

const fn cvar(name: &'static str, default: &'static str) -> CGameCvarDef {
    CGameCvarDef {
        name,
        default,
        archive: true,
        userinfo: false,
        cheat: false,
    }
}

const fn cheat_cvar(name: &'static str, default: &'static str) -> CGameCvarDef {
    CGameCvarDef {
        name,
        default,
        archive: false,
        userinfo: false,
        cheat: true,
    }
}

const fn systeminfo_cvar(name: &'static str, default: &'static str) -> CGameCvarDef {
    CGameCvarDef {
        name,
        default,
        archive: false,
        userinfo: false,
        cheat: false,
    }
}

/// View, zoom and weapon-switching cvars read by `CGameRuntime::update_cvars`, with their
/// ET:Legacy defaults; hosts register any that are missing. `cg_uinfo` is written by the
/// cgame (`CVAR_ROM | CVAR_USERINFO`).
pub const CGAME_CVARS: &[CGameCvarDef] = &[
    cvar("cg_fov", "90"),
    cvar("cg_gunFovOffset", "75"),
    cvar("cg_bobbing", "0.0"),
    cheat_cvar("cg_thirdPerson", "0"),
    cheat_cvar("cg_thirdPersonRange", "80"),
    cheat_cvar("cg_thirdPersonAngle", "0"),
    cvar("cg_zoomDefaultSniper", "20"),
    cvar("cg_zoomStepSniper", "2"),
    cvar("cg_scopedSensitivityScaler", "0.6"),
    cvar("cg_weapzoomFov", "75"),
    cvar("cg_weapzoomInTimeMs", "100"),
    cvar("cg_weapzoomOutTimeMs", "100"),
    cvar("cg_weapzoomSensitivityScale", "1.0"),
    cvar("cg_weapzoomSensitivityOverride", "0"),
    cvar("cg_useWeapsForZoom", "1"),
    cvar("cg_cycleAllWeaps", "1"),
    cvar("cg_weapBankCollisions", "0"),
    cvar("cg_weapaltReloads", "0"),
    cvar("cg_weapaltSwitches", "1"),
    cvar("cg_weapaltMgAutoProne", "1"),
    cvar("cg_noAmmoAutoSwitch", "1"),
    cvar("cg_weaponCycleDelay", "150"),
    cvar("cg_weapSwitchNoAmmoSounds", "1"),
    cvar("cg_autoReload", "1"),
    cvar("cg_autoAction", "4"),
    cvar("cg_autoactivate", "1"),
    cvar("cg_predictItems", "1"),
    cvar("cg_activateLean", "0"),
    cvar("cg_locations", "3"),
    // Prediction (`CG_UpdateCvars`): `pmove_fixed` / `pmove_msec` are `CVAR_SYSTEMINFO` (the
    // server's values win), `cg_errordecay` is `CVAR_CHEAT`.
    systeminfo_cvar("pmove_fixed", "0"),
    systeminfo_cvar("pmove_msec", "8"),
    cheat_cvar("cg_errordecay", "100"),
    CGameCvarDef {
        name: "cg_uinfo",
        default: "0",
        archive: false,
        userinfo: true,
        cheat: false,
    },
];

/// Engine services exposed to [`CGameModule`] (ADR #2 syscall boundary).
///
/// Implemented by `etgold-client` (or headless test harnesses like [`RecordingEngineApi`]).
pub trait ClientEngineApi {
    /// Current client simulation timestamp in milliseconds.
    fn server_time_ms(&self) -> i32;

    /// Read a cvar value by name, if present.
    fn get_cvar(&self, name: &str) -> Option<String>;

    /// Read a cvar value by name, borrowing when the host keeps cvars in memory.
    fn get_cvar_cow(&self, name: &str) -> Option<Cow<'_, str>> {
        self.get_cvar(name).map(Cow::Owned)
    }

    /// Monotonic generation counter for the host's cvar table, when available.
    ///
    /// Returning `Some(gen)` lets [`crate::CGameRuntime::sync_cvars`] skip all cvar lookups and
    /// parses in O(1) on steady-state frames when `gen` has not changed.
    fn cvar_generation(&self) -> Option<u64> {
        None
    }

    /// Set a cvar value by name.
    fn set_cvar(&mut self, name: &str, value: &str);

    /// Read a server configstring by index (`0..1024`).
    fn get_configstring(&self, index: u16) -> Option<&str>;

    /// Access the loaded world BSP [`ClipMap`] for movement prediction and traces.
    fn clipmap(&self) -> &ClipMap;

    /// Sweep a box trace against static world geometry.
    fn box_trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.clipmap()
            .box_trace(start, end, mins, maxs, 0, content_mask)
    }

    /// Query combined `CONTENTS_*` flags at a Z-up world point.
    fn point_contents(&self, point: Vec3) -> u32 {
        self.clipmap().point_contents(point, 0)
    }

    /// Queue a reliable client command to send to the server (`clc_clientCommand`).
    fn send_client_command(&mut self, command: &str);

    /// Whether [`Self::submit_output`] consumes the frame output.
    ///
    /// Hosts that consume the [`CGameOutput`] returned by [`CGameModule::frame`] directly and
    /// leave [`Self::submit_output`] as a no-op can return `false` to skip cloning the entire
    /// frame output every frame.
    fn wants_submit_output(&self) -> bool {
        true
    }

    /// Submit a frame's typed [`CGameOutput`] to engine subsystems (renderer, audio, VFX, UI).
    fn submit_output(&mut self, output: CGameOutput);
}

/// Input bundle passed into [`CGameModule::frame`] each render/simulation frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CGameFrameInput {
    /// Target client render/interpolation time in server milliseconds (`cg.time`).
    pub cg_time_ms: i32,
    /// Sub-millisecond fraction in `[0.0, 1.0)` of [`Self::cg_time_ms`] for smooth entity and
    /// local-player interpolation at high render frame rates (`> 200 FPS`).
    pub sub_ms: f32,
    /// Fixed simulation / `usercmd` tick interval in milliseconds (`1000 / com_maxfps`, e.g. `8`
    /// at `125 Hz`). `0` or `1` disables decoupled local-player tick interpolation (legacy coupled
    /// behaviour).
    pub tick_interval_ms: i32,
    /// Live render-frame client view angles `[pitch, yaw, roll]` in degrees from raw mouse input
    /// so camera orientation updates with zero latency between physics ticks.
    pub live_view_angles_deg: Option<[f32; 3]>,
    /// Frame delta time in seconds for viewmodel springs and animations.
    pub dt_sec: f32,
    /// Raw look angular delta `[delta_pitch, delta_yaw]` in degrees for weapon sway.
    pub look_delta_deg: Vec2,
    /// Base player FOV (`cg_fov`, default `90.0`).
    pub base_fov_deg: f32,
}

impl Default for CGameFrameInput {
    fn default() -> Self {
        Self {
            cg_time_ms: 0,
            sub_ms: 0.0,
            tick_interval_ms: 0,
            live_view_angles_deg: None,
            dt_sec: 1.0 / 60.0,
            look_delta_deg: Vec2::ZERO,
            base_fov_deg: 90.0,
        }
    }
}

/// Core `cgame` module trait separating game rules from engine host (`vmMain` analogue).
pub trait CGameModule {
    /// Initialize module state for a new level / connection.
    fn init(&mut self, engine: &mut dyn ClientEngineApi) -> Result<(), CGameError>;

    /// Reset and release level-scoped module state.
    fn shutdown(&mut self);

    /// Apply an initial `svc_gamestate` (configstrings, client number, baselines).
    fn on_gamestate(&mut self, gamestate: &Gamestate) -> Result<(), CGameError>;

    /// Apply a single updated configstring (`cs <index> <value>`).
    fn on_configstring(&mut self, index: u16, value: &str) -> Result<(), CGameError>;

    /// Process a reliable server command string (`svc_serverCommand`).
    fn on_server_command(&mut self, command: &str) -> Result<CGameOutput, CGameError>;

    /// Ingest a newly decoded world snapshot (`svc_snapshot`).
    fn on_snapshot(&mut self, snapshot: Snapshot) -> Result<(), CGameError>;

    /// Record a newly sampled local `UserCmd` into the prediction ring buffer.
    fn push_usercmd(&mut self, cmd: UserCmd) -> i32;

    /// Advance interpolation, client-side prediction, weapon viewmodel, class HUD state,
    /// and event dispatch for a single frame, returning all emitted engine outputs.
    fn frame(
        &mut self,
        engine: &mut dyn ClientEngineApi,
        input: CGameFrameInput,
    ) -> Result<CGameOutput, CGameError>;

    /// Borrow the latest interpolated visible entities from the most recent frame.
    fn interpolated_entities(&self) -> &[InterpolatedEntity];
}

/// Headless in-memory [`ClientEngineApi`] implementation for unit/integration tests and tools.
#[derive(Debug, Clone)]
pub struct RecordingEngineApi {
    /// Simulated server time in milliseconds.
    pub time_ms: i32,
    /// World collision map.
    pub clipmap: ClipMap,
    /// Cvar key/value table.
    pub cvars: BTreeMap<String, String>,
    /// Configstring table.
    pub configstrings: BTreeMap<u16, String>,
    /// Captured reliable client commands.
    pub sent_commands: Vec<String>,
    /// Captured frame outputs submitted via [`ClientEngineApi::submit_output`].
    pub submitted_outputs: Vec<CGameOutput>,
}

impl Default for RecordingEngineApi {
    fn default() -> Self {
        Self::new(ClipMap::empty())
    }
}

impl RecordingEngineApi {
    /// Construct a new [`RecordingEngineApi`] wrapping `clipmap`.
    #[must_use]
    pub fn new(clipmap: ClipMap) -> Self {
        Self {
            time_ms: 0,
            clipmap,
            cvars: BTreeMap::new(),
            configstrings: BTreeMap::new(),
            sent_commands: Vec::new(),
            submitted_outputs: Vec::new(),
        }
    }
}

impl ClientEngineApi for RecordingEngineApi {
    fn server_time_ms(&self) -> i32 {
        self.time_ms
    }

    fn get_cvar(&self, name: &str) -> Option<String> {
        self.cvars.get(name).cloned()
    }

    fn get_cvar_cow(&self, name: &str) -> Option<Cow<'_, str>> {
        self.cvars.get(name).map(|v| Cow::Borrowed(v.as_str()))
    }

    fn set_cvar(&mut self, name: &str, value: &str) {
        self.cvars.insert(name.to_owned(), value.to_owned());
    }

    fn get_configstring(&self, index: u16) -> Option<&str> {
        self.configstrings.get(&index).map(String::as_str)
    }

    fn clipmap(&self) -> &ClipMap {
        &self.clipmap
    }

    fn send_client_command(&mut self, command: &str) {
        self.sent_commands.push(command.to_owned());
    }

    fn submit_output(&mut self, output: CGameOutput) {
        self.submitted_outputs.push(output);
    }
}
