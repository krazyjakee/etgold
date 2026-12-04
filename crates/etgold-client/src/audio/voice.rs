//! Voice chat: `.voice` scripts (`CG_ParseVoiceChats`), team voice lists, `vchat` playback with
//! text / voice-sprite timers (`CG_VoiceChatLocal`, `CG_PlayVoiceChat`), and the
//! `VoiceChat` / `VoiceTeamChat` / `VoiceFireTeamChat` / `wm_sayPlayerClass` commands.

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_cgame::bg_public::ET_PLAYER;
use etgold_cgame::{
    CGameRenderEvent, CGameState, CGameVoiceChat, LOC_VCHAT, PlayerClass, Team, VoiceChatMode,
};
use etgold_cvar::CmdArgs;
use etgold_vfs::Vfs;

use crate::audio::scripts::tokenize_script;
use crate::render::coords::et_to_bevy_pos;

/// Axis voice script (`voiceChatLists[0]`).
pub const AXIS_VOICE_SCRIPT: &str = "scripts/wm_axis_chat.voice";
/// Allied voice script (`voiceChatLists[1]`).
pub const ALLIES_VOICE_SCRIPT: &str = "scripts/wm_allies_chat.voice";
/// `MAX_VOICESOUNDS`.
pub const MAX_VOICE_SOUNDS: usize = 64;
/// Default `cg_voiceSpriteTime` in ms.
pub const DEFAULT_VOICE_SPRITE_TIME_MS: i32 = 6000;
/// `MAX_CLIENTS`: entity numbers below this are classic player bodies.
const MAX_CLIENTS: i32 = etgold_cgame::MAX_CLIENTS as i32;
/// `NATIVE_MAX_CLIENTS`: entity numbers below this can be player bodies in `EtGoldNative`.
const NATIVE_MAX_CLIENTS: i32 = etgold_net::NATIVE_MAX_CLIENTS as i32;
/// Distance (ET units, ~25 m) within which a visible sender's voice chat comes from their body
/// instead of the radio (`cg_voiceChatsPositional`).
pub const VOICE_NEARBY_RADIUS: f32 = 1000.0;
/// Spatial range of a positional voice chat: full volume out to [`VOICE_NEARBY_RADIUS`]
/// (`range * FULL_VOLUME_RANGE_FRACTION`), so it is exactly as loud as the radio it replaces and
/// only fades gently if the sender walks away mid-line.
pub const VOICE_POSITIONAL_RANGE: f32 =
    VOICE_NEARBY_RADIUS / crate::audio::channels::FULL_VOLUME_RANGE_FRACTION;

/// One variant of a voice chat (`sounds[i]`, `chats[i]`, `sprite[i]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceVariant {
    /// Sound file.
    pub sound: String,
    /// Chat text.
    pub text: String,
    /// Sprite shader (`sprites/voiceChat` when omitted).
    pub sprite: String,
}

/// A voice chat id with its variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceChat {
    /// Id (`"Medic"`, `"PathCleared"`, ...).
    pub id: String,
    /// Variants.
    pub variants: Vec<VoiceVariant>,
}

/// A parsed `.voice` file (`voiceChatList_t`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VoiceChatList {
    /// `male` / `female` / `neuter`.
    pub gender: String,
    /// Chats in file order.
    pub chats: Vec<VoiceChat>,
}

impl VoiceChatList {
    /// `CG_GetVoiceChat`: picks `vsay_num` when valid, otherwise `random * numSounds`.
    #[must_use]
    pub fn lookup(&self, id: &str, random: f32, vsay_num: i32) -> Option<&VoiceVariant> {
        let chat = self.chats.iter().find(|c| c.id.eq_ignore_ascii_case(id))?;
        let n = chat.variants.len();
        if n == 0 {
            return None;
        }
        let idx = usize::try_from(vsay_num)
            .ok()
            .filter(|&i| i < n)
            .unwrap_or_else(|| ((random.clamp(0.0, 1.0) * n as f32) as usize).min(n - 1));
        chat.variants.get(idx)
    }
}

/// Parses a `.voice` script: gender keyword, then `Id { <sound> "<text>" [sprite] ... }`.
/// The optional sprite must be on the same line as its sound (`COM_ParseExt(p, qfalse)`).
///
/// # Errors
/// Fails when the gender or a `{` is missing, like the original.
pub fn parse_voice_script(text: &str) -> Result<VoiceChatList, String> {
    let tokens = tokenize_script(text);
    let mut i = 0;
    let Some(gender) = tokens.first() else {
        return Ok(VoiceChatList::default());
    };
    let gender = gender.text.to_ascii_lowercase();
    if !matches!(gender.as_str(), "male" | "female" | "neuter") {
        return Err("expected gender not found in voice chat file".into());
    }
    i += 1;
    let mut list = VoiceChatList {
        gender,
        chats: Vec::new(),
    };
    while i < tokens.len() {
        let id = tokens[i].text.clone();
        i += 1;
        if tokens.get(i).map(|t| t.text.as_str()) != Some("{") {
            return Err(format!("expected {{ after {id}"));
        }
        i += 1;
        let mut chat = VoiceChat {
            id,
            variants: Vec::new(),
        };
        while i < tokens.len() && tokens[i].text != "}" {
            let sound = &tokens[i];
            let Some(chat_text) = tokens.get(i + 1) else {
                break;
            };
            i += 2;
            let sprite = match tokens.get(i) {
                Some(t) if t.line == chat_text.line && t.text != "}" => {
                    i += 1;
                    t.text.clone()
                }
                _ => "sprites/voiceChat".to_owned(),
            };
            if chat.variants.len() < MAX_VOICE_SOUNDS {
                chat.variants.push(VoiceVariant {
                    sound: sound.text.clone(),
                    text: chat_text.text.clone(),
                    sprite,
                });
            }
        }
        i += 1; // '}'
        list.chats.push(chat);
    }
    Ok(list)
}

/// Team voice lists (`voiceChatLists`).
#[derive(Resource, Debug, Default, Clone)]
pub struct VoiceChatLists {
    /// `wm_axis_chat.voice`.
    pub axis: VoiceChatList,
    /// `wm_allies_chat.voice`.
    pub allies: VoiceChatList,
}

impl VoiceChatLists {
    /// `CG_VoiceChatListForClient`: Axis senders use the Axis list, everyone else Allies.
    #[must_use]
    pub fn for_team(&self, team: Team) -> &VoiceChatList {
        if team == Team::Axis {
            &self.axis
        } else {
            &self.allies
        }
    }

    /// Loads both team scripts (`CG_LoadVoiceChats`); missing files leave empty lists.
    pub fn load(&mut self, vfs: &Vfs) {
        let load = |path: &str| match vfs.read_text(path).map(|t| parse_voice_script(&t)) {
            Ok(Ok(list)) => list,
            Ok(Err(err)) => {
                tracing::warn!(path, %err, "invalid voice chat file");
                VoiceChatList::default()
            }
            Err(_) => {
                tracing::warn!(path, "voice chat file not found");
                VoiceChatList::default()
            }
        };
        self.axis = load(AXIS_VOICE_SCRIPT);
        self.allies = load(ALLIES_VOICE_SCRIPT);
    }
}

/// A received voice chat with the sender details the audio side needs.
///
/// Built by the net loop from [`etgold_cgame::CGameOutput::voice_chat`] with
/// [`VoiceChatEvent::from_cgame`].
#[derive(Message, Debug, Clone, PartialEq)]
pub struct VoiceChatEvent {
    /// The decoded `vchat` / `vtchat` / `vbchat` / `vschat`.
    pub chat: CGameVoiceChat,
    /// Sender team (selects the `.voice` list).
    pub sender_team: Team,
    /// Sender name (with color codes).
    pub sender_name: String,
    /// Sender class and latched class (for `IamX` "Next class" text).
    pub sender_class: (PlayerClass, PlayerClass),
    /// Local player's team (`cg_teamVoiceChatsOnly` lets spectators hear global chats).
    pub local_team: Team,
    /// Sender position in Bevy space (the team / fireteam `vtchat` / `vbchat` origin). Playback
    /// positions use the live [`Self::sender_body`] instead (this origin is sent for any team
    /// chat, however far away, and does not follow the sender).
    pub sender_pos: Option<Vec3>,
    /// Sender location for team / fireteam chats (`CG_BuildLocationString(.., LOC_VCHAT)`, with
    /// colour codes); `None` prints the blank `( )` location.
    pub sender_location: Option<String>,
    /// The sender's body when it is drawn this frame (in the snapshot, not the viewed client);
    /// see [`sender_body_in_view`].
    pub sender_body: Option<SenderBody>,
}

/// A voice chat sender's rendered body relative to the view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SenderBody {
    /// Body origin in Bevy space.
    pub pos: Vec3,
    /// Distance from the view origin (ET units).
    pub distance: f32,
}

/// The sender's body from this frame's `EntitySync` events, unless the sender is the viewed
/// client (their own chats stay on the radio) or not in the snapshot.
#[must_use]
pub fn sender_body_in_view(
    render: &[CGameRenderEvent],
    sender: i32,
    viewed_client: i32,
) -> Option<SenderBody> {
    if !(0..NATIVE_MAX_CLIENTS).contains(&sender) || sender == viewed_client {
        return None;
    }
    let mut view = None;
    let mut body = None;
    for ev in render {
        match ev {
            CGameRenderEvent::CameraUpdate { origin, .. } => view = Some(*origin),
            CGameRenderEvent::EntitySync {
                entity_num,
                origin,
                e_type,
                ..
            } if *entity_num == sender && (sender < MAX_CLIENTS || *e_type == ET_PLAYER) => {
                body = Some(*origin);
            }
            _ => {}
        }
    }
    let (view, body) = (view?, body?);
    let distance = view.distance(body);
    distance.is_finite().then(|| SenderBody {
        pos: et_to_bevy_pos(body),
        distance,
    })
}

/// Where a voice chat plays from: the sender's body when `cg_voiceChatsPositional` is on and
/// they are within [`VOICE_NEARBY_RADIUS`], otherwise `None` (the unpositioned radio,
/// `trap_S_StartLocalSound`). HQ messages always use the radio.
#[must_use]
pub fn positional_voice_origin(ev: &VoiceChatEvent, cvars: VoiceCvars) -> Option<Vec3> {
    if !cvars.positional || ev.chat.mode == VoiceChatMode::Hq {
        return None;
    }
    ev.sender_body
        .filter(|b| b.distance <= VOICE_NEARBY_RADIUS)
        .map(|b| b.pos)
}

impl VoiceChatEvent {
    /// Builds the event from cgame state.
    #[must_use]
    pub fn from_cgame(chat: &CGameVoiceChat, state: &CGameState) -> Self {
        let sender = state.players.get(&chat.client_num);
        let local = state.players.get(&state.local_client_num);
        // `CG_VoiceChatLocal`: `if (mode != SAY_ALL) loc = CG_BuildLocationString(clientNum,
        // origin, LOC_VCHAT)`, using the origin the server sent with the chat.
        let team_mode = matches!(chat.mode, VoiceChatMode::Team | VoiceChatMode::Fireteam);
        let sender_location = chat.origin.filter(|_| team_mode).and_then(|origin| {
            let local_num = state.local_client_num;
            let local_origin = state
                .team_info
                .get(&local_num)
                .map_or(glam::Vec3::ZERO, |t| t.location);
            let loc = state.map_locations.build_location_string(
                chat.client_num,
                origin,
                LOC_VCHAT,
                (local_num, local_origin),
            );
            (!loc.is_empty()).then_some(loc)
        });
        Self {
            chat: chat.clone(),
            sender_team: sender.map_or(Team::Allies, |p| p.team),
            sender_name: sender.map(|p| p.name.clone()).unwrap_or_default(),
            sender_class: sender.map_or((PlayerClass::Soldier, PlayerClass::Soldier), |p| {
                (p.class, p.latched_class)
            }),
            local_team: local.map_or(Team::Spectator, |p| p.team),
            sender_pos: chat.origin.map(et_to_bevy_pos),
            sender_location,
            sender_body: None,
        }
    }

    /// Sets [`Self::sender_body`].
    #[must_use]
    pub fn with_sender_body(mut self, body: Option<SenderBody>) -> Self {
        self.sender_body = body;
        self
    }
}

/// Voice chat cvars.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VoiceCvars {
    /// `cg_voiceChats`.
    pub voice_chats: bool,
    /// `cg_voiceText`.
    pub voice_text: bool,
    /// `cg_teamVoiceChatsOnly`.
    pub team_only: bool,
    /// `cg_voiceSpriteTime` (ms).
    pub sprite_time_ms: i32,
    /// `cg_voiceChatsPositional` (ETGold): nearby senders' chats come from their body.
    pub positional: bool,
}

impl Default for VoiceCvars {
    fn default() -> Self {
        Self {
            voice_chats: true,
            voice_text: true,
            team_only: false,
            sprite_time_ms: DEFAULT_VOICE_SPRITE_TIME_MS,
            positional: true,
        }
    }
}

/// What a received voice chat produces.
#[derive(Debug, Clone, PartialEq)]
pub struct VoiceChatOutcome {
    /// Sound to play (`None` when `cg_voiceChats 0`).
    pub sound: Option<String>,
    /// Chat line (`None` when voice-only or `cg_voiceText 0`).
    pub text: Option<String>,
    /// Voice sprite duration above the sender's head (ms).
    pub sprite_ms: Option<i32>,
}

/// `CG_VoiceChatLocal` + `CG_PlayVoiceChat` for one event. Returns `None` when the id is unknown
/// or the chat is filtered by `cg_teamVoiceChatsOnly`.
#[must_use]
pub fn resolve_voice_chat(
    ev: &VoiceChatEvent,
    lists: &VoiceChatLists,
    cvars: VoiceCvars,
) -> Option<VoiceChatOutcome> {
    let chat = &ev.chat;
    let variant =
        lists
            .for_team(ev.sender_team)
            .lookup(&chat.voice_id, chat.random, chat.vsay_num)?;
    if chat.mode == VoiceChatMode::All && cvars.team_only && ev.local_team != Team::Spectator {
        return None;
    }
    let text = if chat.custom_message.is_empty() {
        variant.text.as_str()
    } else {
        chat.custom_message.as_str()
    };
    let name = &ev.sender_name;
    let loc = ev.sender_location.as_deref().filter(|l| {
        let stripped = etgold_cvar::strip_colors(l);
        let trimmed = stripped.trim();
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("unknown")
    });
    let line = match chat.mode {
        VoiceChatMode::Team => {
            let (class, latched) = ev.sender_class;
            let next = if class != latched && chat.voice_id.starts_with("Iam") {
                format!(" Next class: {}", latched.display_name())
            } else {
                String::new()
            };
            match loc {
                Some(loc) => format!("^7({name}^7)^3({loc}^3): ^5{text}{next}"),
                None => format!("^7({name}^7): ^5{text}{next}"),
            }
        }
        VoiceChatMode::Fireteam => match loc {
            Some(loc) => format!("^7({name}^7)^3({loc}^3): ^3{text}"),
            None => format!("^7({name}^7): ^3{text}"),
        },
        _ => format!("^7{name}^3: ^2{text}"),
    };
    let sprite = variant.sprite.to_ascii_lowercase();
    let sprite_ms = (chat.client_num >= 0).then(|| {
        if sprite.contains("medic") || sprite.contains("ammo") {
            cvars.sprite_time_ms * 2
        } else {
            cvars.sprite_time_ms
        }
    });
    Some(VoiceChatOutcome {
        sound: cvars.voice_chats.then(|| variant.sound.clone()),
        text: (!chat.voice_only && cvars.voice_text).then_some(line),
        sprite_ms,
    })
}

/// `CG_SayPlayerClass_f` voice id for a class.
#[must_use]
pub const fn say_player_class_id(class: PlayerClass) -> &'static str {
    match class {
        PlayerClass::Medic => "IamMedic",
        PlayerClass::Engineer => "IamEngineer",
        PlayerClass::FieldOps => "IamFieldOps",
        PlayerClass::CovertOps => "IamCovertOps",
        PlayerClass::Soldier => "IamSoldier",
    }
}

/// Voice sprite expiry per client (`cent->voiceChatSpriteTime`, real-time seconds).
#[derive(Resource, Debug, Default, Clone)]
pub struct VoiceSpriteTimers {
    /// Client slot -> expiry (seconds since startup).
    pub until_secs: HashMap<i32, f64>,
}

impl VoiceSpriteTimers {
    /// Whether `client_num` shows a voice sprite at `now_secs`.
    #[must_use]
    pub fn is_active(&self, client_num: i32, now_secs: f64) -> bool {
        self.until_secs
            .get(&client_num)
            .is_some_and(|&t| t > now_secs)
    }
}

/// Server command for a voice console command (`CG_VoiceChat_f`, `CG_TeamVoiceChat_f`): `vsay`,
/// `vsay_team`. `VoiceFireTeamChat` needs the fireteam selection, see
/// [`crate::ui::fireteam::vsay_buddy_command`].
#[must_use]
pub fn voice_command_to_server(args: &CmdArgs) -> Option<String> {
    if args.argc() != 2 {
        return None;
    }
    let verb = match args.argv(0).to_ascii_lowercase().as_str() {
        "voicechat" => "vsay",
        "voiceteamchat" => "vsay_team",
        _ => return None,
    };
    Some(format!("{verb} {}", args.argv(1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VOICE: &str = r#"
male
// statements
PathCleared
{
	sound/chat/axis/11a.wav	"Path cleared."
	sound/chat/axis/11b.wav	"Path cleared!"
}

Medic
{
	sound/chat/axis/21a.wav	"Need a medic!"	sprites/medic
	sound/chat/axis/21b.wav	"Medic!"
}
"#;

    fn event(mode: VoiceChatMode, id: &str, random: f32, team: Team) -> VoiceChatEvent {
        VoiceChatEvent {
            chat: CGameVoiceChat {
                mode,
                client_num: 3,
                voice_id: id.to_owned(),
                voice_only: false,
                origin: None,
                random,
                vsay_num: -1,
                custom_message: String::new(),
            },
            sender_team: team,
            sender_name: "Bob".to_owned(),
            sender_class: (PlayerClass::Medic, PlayerClass::Medic),
            local_team: Team::Allies,
            sender_pos: None,
            sender_location: None,
            sender_body: None,
        }
    }

    fn camera(origin: glam::Vec3) -> CGameRenderEvent {
        CGameRenderEvent::CameraUpdate {
            origin,
            angles_deg: glam::Vec3::ZERO,
            fov_x_deg: 90.0,
            fov_y_deg: 73.7,
            leanf: 0.0,
            scoped: false,
            binoculars: false,
            zoom_sensitivity: 1.0,
            third_person: false,
        }
    }

    fn body(entity_num: i32, origin: glam::Vec3) -> CGameRenderEvent {
        CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg: glam::Vec3::ZERO,
            inline_model: None,
            model_path: None,
            weapon: None,
            e_type: 1,
        }
    }

    #[test]
    fn nearby_visible_senders_speak_from_their_body() {
        let render = [
            camera(glam::Vec3::ZERO),
            body(3, glam::Vec3::new(300.0, 400.0, 0.0)),
            body(5, glam::Vec3::new(5000.0, 0.0, 0.0)),
        ];
        let near = sender_body_in_view(&render, 3, 0).unwrap();
        assert!((near.distance - 500.0).abs() < 1e-3);
        assert_eq!(near.pos, Vec3::new(300.0, 0.0, -400.0));
        // The viewed client, absent bodies and non-client entities stay on the radio.
        assert!(sender_body_in_view(&render, 3, 3).is_none());
        assert!(sender_body_in_view(&render, 7, 0).is_none());
        assert!(sender_body_in_view(&render, 100, 0).is_none());
        assert!(sender_body_in_view(&render[1..], 3, 0).is_none());

        // Native slots 64..128 resolve when their EntitySync is an `ET_PLAYER`, not a mover.
        let native_render = [
            camera(glam::Vec3::ZERO),
            body(75, glam::Vec3::new(300.0, 400.0, 0.0)),
            CGameRenderEvent::EntitySync {
                entity_num: 76,
                origin: glam::Vec3::new(100.0, 0.0, 0.0),
                angles_deg: glam::Vec3::ZERO,
                inline_model: None,
                model_path: None,
                weapon: None,
                e_type: 0,
            },
            body(128, glam::Vec3::new(100.0, 0.0, 0.0)),
        ];
        assert!(sender_body_in_view(&native_render, 75, 0).is_some());
        assert!(sender_body_in_view(&native_render, 76, 0).is_none());
        assert!(sender_body_in_view(&native_render, 128, 0).is_none());

        let mut ev =
            event(VoiceChatMode::All, "Medic", 0.0, Team::Allies).with_sender_body(Some(near));
        let on = VoiceCvars::default();
        assert_eq!(positional_voice_origin(&ev, on), Some(near.pos));
        let off = VoiceCvars {
            positional: false,
            ..on
        };
        assert!(positional_voice_origin(&ev, off).is_none());
        ev.sender_body = sender_body_in_view(&render, 5, 0);
        assert!(ev.sender_body.is_some());
        assert!(
            positional_voice_origin(&ev, on).is_none(),
            "far senders use the radio"
        );
        ev.sender_body = Some(near);
        ev.chat.mode = VoiceChatMode::Hq;
        assert!(positional_voice_origin(&ev, on).is_none());
    }

    #[test]
    fn positional_voice_is_full_volume_inside_the_nearby_radius() {
        use crate::audio::channels::et_distance_gain;
        assert_eq!(
            et_distance_gain(VOICE_NEARBY_RADIUS, VOICE_POSITIONAL_RANGE),
            1.0
        );
        assert!(et_distance_gain(2.0 * VOICE_NEARBY_RADIUS, VOICE_POSITIONAL_RANGE) > 0.9);
    }

    #[test]
    fn parses_voice_scripts_with_optional_sprites() {
        let list = parse_voice_script(VOICE).unwrap();
        assert_eq!(list.gender, "male");
        assert_eq!(list.chats.len(), 2);
        let medic = &list.chats[1];
        assert_eq!(medic.variants[0].sprite, "sprites/medic");
        assert_eq!(medic.variants[1].sprite, "sprites/voiceChat");
        assert_eq!(medic.variants[1].text, "Medic!");
        assert_eq!(
            list.lookup("medic", 0.99, -1).unwrap().sound,
            "sound/chat/axis/21b.wav"
        );
        assert_eq!(
            list.lookup("Medic", 0.99, 0).unwrap().sound,
            "sound/chat/axis/21a.wav"
        );
        assert!(parse_voice_script("robot\nX { }").is_err());
    }

    #[test]
    fn axis_medic_uses_axis_list_and_cvars_gate_voice_and_text() {
        let lists = VoiceChatLists {
            axis: parse_voice_script(VOICE).unwrap(),
            allies: parse_voice_script(&VOICE.replace("axis", "allies")).unwrap(),
        };
        let ev = event(VoiceChatMode::Team, "Medic", 0.1, Team::Axis);
        let out = resolve_voice_chat(&ev, &lists, VoiceCvars::default()).unwrap();
        assert_eq!(out.sound.as_deref(), Some("sound/chat/axis/21a.wav"));
        assert_eq!(out.sprite_ms, Some(DEFAULT_VOICE_SPRITE_TIME_MS * 2));
        assert!(out.text.unwrap().contains("Need a medic!"));

        // cg_voiceChats 0 mutes the voice but keeps the text.
        let muted = VoiceCvars {
            voice_chats: false,
            ..VoiceCvars::default()
        };
        let out = resolve_voice_chat(&ev, &lists, muted).unwrap();
        assert!(out.sound.is_none());
        assert!(out.text.is_some());

        // cg_teamVoiceChatsOnly filters global chats for non-spectators.
        let global = event(VoiceChatMode::All, "PathCleared", 0.0, Team::Allies);
        let team_only = VoiceCvars {
            team_only: true,
            ..VoiceCvars::default()
        };
        assert!(resolve_voice_chat(&global, &lists, team_only).is_none());
        let out = resolve_voice_chat(&global, &lists, VoiceCvars::default()).unwrap();
        assert_eq!(out.sound.as_deref(), Some("sound/chat/allies/11a.wav"));
        assert_eq!(out.text.as_deref(), Some("^7Bob^3: ^2Path cleared."));
    }

    #[test]
    fn team_and_fireteam_vsay_print_the_sender_location() {
        let lists = VoiceChatLists {
            axis: parse_voice_script(VOICE).unwrap(),
            allies: parse_voice_script(VOICE).unwrap(),
        };
        let mut state = CGameState::default();
        state.map_locations.load_map_entities(vec![
            vec![
                ("classname", "worldspawn"),
                ("mapcoordsmins", "-4200 4200"),
                ("mapcoordsmaxs", "4200 -4200"),
            ],
            vec![
                ("classname", "target_location"),
                ("message", "Water Pump"),
                ("origin", "100 200 30"),
            ],
        ]);
        let chat = |mode| CGameVoiceChat {
            mode,
            client_num: 3,
            voice_id: "Medic".to_owned(),
            voice_only: false,
            origin: Some(glam::Vec3::new(110.0, 190.0, 30.0)),
            random: 0.0,
            vsay_num: 0,
            custom_message: String::new(),
        };
        let team = VoiceChatEvent::from_cgame(&chat(VoiceChatMode::Team), &state);
        assert_eq!(team.sender_location.as_deref(), Some("^3Water Pump"));
        assert_eq!(team.sender_pos, Some(Vec3::new(110.0, 30.0, -190.0)));
        let line = resolve_voice_chat(&team, &lists, VoiceCvars::default())
            .unwrap()
            .text
            .unwrap();
        assert_eq!(line, "^7(^7)^3(^3Water Pump^3): ^5Need a medic!");
        let ft = VoiceChatEvent::from_cgame(&chat(VoiceChatMode::Fireteam), &state);
        let line = resolve_voice_chat(&ft, &lists, VoiceCvars::default())
            .unwrap()
            .text
            .unwrap();
        assert_eq!(line, "^7(^7)^3(^3Water Pump^3): ^3Need a medic!");
        // SAY_ALL never shows a location; without an origin or named location, omit the tag.
        let global = VoiceChatEvent::from_cgame(&chat(VoiceChatMode::All), &state);
        assert!(global.sender_location.is_none());
        let mut no_origin = chat(VoiceChatMode::Team);
        no_origin.origin = None;
        let ev = VoiceChatEvent::from_cgame(&no_origin, &state);
        let line = resolve_voice_chat(&ev, &lists, VoiceCvars::default())
            .unwrap()
            .text
            .unwrap();
        assert_eq!(line, "^7(^7): ^5Need a medic!");
        // Maps with no named locations omit the location tag instead of printing "(Unknown)".
        state.map_locations.locations.clear();
        let unknown_ev = VoiceChatEvent::from_cgame(&chat(VoiceChatMode::Team), &state);
        assert!(unknown_ev.sender_location.is_none());
        let line = resolve_voice_chat(&unknown_ev, &lists, VoiceCvars::default())
            .unwrap()
            .text
            .unwrap();
        assert_eq!(line, "^7(^7): ^5Need a medic!");
    }

    #[test]
    fn voice_console_commands_map_to_vsay() {
        let cmd = |s: &str| voice_command_to_server(&CmdArgs::tokenize(s));
        assert_eq!(
            cmd("VoiceTeamChat PathCleared").as_deref(),
            Some("vsay_team PathCleared")
        );
        assert_eq!(cmd("voicechat Hi").as_deref(), Some("vsay Hi"));
        // Never the bare `vsay_buddy <id>` the server ignores.
        assert!(cmd("VoiceFireTeamChat Medic").is_none());
        assert!(cmd("VoiceChat").is_none());
        assert_eq!(say_player_class_id(PlayerClass::FieldOps), "IamFieldOps");
    }
}
