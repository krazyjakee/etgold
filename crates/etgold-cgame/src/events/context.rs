use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use etgold_physics::{ClipMap, GameProfile};
use glam::Vec3;

use crate::bg_public::ET_PLAYER;
use crate::classes::Team;
use crate::interp::InterpolatedEntity;
use crate::objectives::{MAX_CLIENTS, MAX_CLIENTS_NATIVE, ObjectiveMarker, PlayerInfo};
use crate::weapons::WeaponAssetTable;

/// Lookup context passed to [`EventDispatcher`] when decoding events.
pub struct EventContext<'a> {
    /// Sound configstring table (`CS_SOUNDS` offset 0..255 -> sound path).
    pub sound_table: &'a Vec<Option<String>>,
    /// Connected players table (`client_num -> PlayerInfo`).
    pub players: &'a BTreeMap<i32, PlayerInfo>,
    /// Current server timestamp in milliseconds.
    pub server_time_ms: i32,
    /// `CS_TARGETEFFECT`: debris shader name of the latest `target_effect` (empty for none).
    pub target_effect: &'a str,
    /// `cg.snap->ps.clientNum`: the viewed client (the followed player while spectating).
    pub local_client_num: i32,
    /// Team of [`Self::local_client_num`] (`cgs.clientinfo[cg.snap->ps.clientNum].team`).
    pub local_team: Team,
    /// Team of the local client itself (`cgs.clientinfo[cg.clientNum].team`).
    pub own_team: Team,
    /// `cg.refdef_current->vieworg` (Z-up): distant-echo "sound on a stick" placement.
    pub view_origin: Vec3,
    /// `cg.snap->ps.viewangles` (local muzzle point).
    pub view_angles: Vec3,
    /// `cg.snap->ps.weapon` (set MGs push the local muzzle 36 units out).
    pub view_weapon: i32,
    /// `cg.predictedPlayerState.eFlags` (local mounted-gun muzzle & zoom gating).
    pub view_e_flags: i32,
    /// `cg.predictedPlayerState.viewlocked_entNum` (`ET_MG42_BARREL` / `ET_AAGUN` entity slot).
    pub view_locked_ent_num: i32,
    /// `cg.predictedPlayerState.viewheight` in Quake units.
    pub view_height: f32,
    /// `CS_TAGCONNECTS` parent entity map (`entity_num -> tag_parent`, for tank MG Browning
    /// detection and mounted tank muzzle origin).
    pub tag_parents: &'a BTreeMap<i32, i32>,
    /// ET:Legacy sound indices (`G_SoundIndex`) carry the `GAMESOUND_MAX` cached sounds first.
    pub legacy_game_sounds: bool,
    /// Active server game dialect (`BG_ITEMLIST` vs `BG_ITEMLIST_ETMAIN` for pickup sounds).
    pub game_profile: GameProfile,
    /// `weapons/*.weap` sound overrides (`cg_weapons[]`).
    pub weapon_assets: &'a WeaponAssetTable,
    /// Command map objectives (`CS_OID_TRIGGERS` names) by index.
    pub objectives: &'a BTreeMap<u8, ObjectiveMarker>,
    /// `CS_STRINGS` by offset.
    pub cs_strings: &'a BTreeMap<i32, String>,
    /// This frame's interpolated entities (bullet shooters for `CG_CalcMuzzlePoint`).
    pub entities: &'a [InterpolatedEntity],
    /// World collision for `CG_Bullet` impact surfaces (none in unit tests).
    pub clipmap: Option<&'a ClipMap>,
}

static EMPTY_SOUNDS: Vec<Option<String>> = Vec::new();
static EMPTY_PLAYERS: BTreeMap<i32, PlayerInfo> = BTreeMap::new();
static EMPTY_OBJECTIVES: BTreeMap<u8, ObjectiveMarker> = BTreeMap::new();
static EMPTY_STRINGS: BTreeMap<i32, String> = BTreeMap::new();
static EMPTY_TAG_PARENTS: BTreeMap<i32, i32> = BTreeMap::new();
static EMPTY_WEAPON_ASSETS: WeaponAssetTable = WeaponAssetTable::new();

impl Default for EventContext<'_> {
    fn default() -> Self {
        Self {
            sound_table: &EMPTY_SOUNDS,
            players: &EMPTY_PLAYERS,
            server_time_ms: 0,
            target_effect: "",
            local_client_num: 0,
            local_team: Team::Spectator,
            own_team: Team::Spectator,
            view_origin: Vec3::ZERO,
            view_angles: Vec3::ZERO,
            view_weapon: 0,
            view_e_flags: 0,
            view_locked_ent_num: 0,
            view_height: 40.0,
            tag_parents: &EMPTY_TAG_PARENTS,
            legacy_game_sounds: false,
            game_profile: GameProfile::Legacy,
            weapon_assets: &EMPTY_WEAPON_ASSETS,
            objectives: &EMPTY_OBJECTIVES,
            cs_strings: &EMPTY_STRINGS,
            entities: &[],
            clipmap: None,
        }
    }
}

/// ET:Legacy `GAMESOUND_MAX`: `G_SoundIndex` offsets `CS_SOUNDS` indices by these cached sounds.
pub const GAMESOUND_MAX: i32 = 14;

/// ET:Legacy `cgs.cachedSounds[gameSounds]` (`CG_RegisterSounds`).
const CACHED_GAME_SOUNDS: [&str; GAMESOUND_MAX as usize] = [
    "",
    "sound/player/gurp1.wav",
    "sound/player/gurp2.wav",
    "sound/world/bubbles.wav",
    "sound/weapons/airstrike/airstrike_plane.wav",
    "",
    "",
    "",
    "sound/misc/vo_revive.wav",
    "sound/misc/referee.wav",
    "sound/misc/vote.wav",
    "sound/world/build.wav",
    "sound/world/chaircreak.wav",
    "sound/world/mg_constructed.wav",
];

static CACHED_GAME_SOUND_ARCS: LazyLock<[Option<Arc<str>>; GAMESOUND_MAX as usize]> =
    LazyLock::new(|| {
        std::array::from_fn(|i| {
            let s = CACHED_GAME_SOUNDS[i];
            (!s.is_empty()).then(|| Arc::from(s))
        })
    });

/// `CG_GetGameSound(index)`: the sound (file or `.sounds` script name) of a game sound index.
/// ET:Legacy servers number the `GAMESOUND_MAX` cached sounds first (`G_SoundIndex` adds
/// it); vanilla 2.60b indexes `CS_SOUNDS` directly.
#[must_use]
pub fn game_sound(sounds: &[Option<String>], legacy: bool, index: i32) -> Option<&str> {
    let slot = if legacy {
        if (0..GAMESOUND_MAX).contains(&index) {
            let cached = CACHED_GAME_SOUNDS[index as usize];
            return (!cached.is_empty()).then_some(cached);
        }
        index - GAMESOUND_MAX
    } else {
        index
    };
    usize::try_from(slot)
        .ok()
        .and_then(|i| sounds.get(i))
        .and_then(Option::as_deref)
        .filter(|s| !s.is_empty())
}

/// Zero-allocation [`game_sound`] variant returning a cached `Arc<str>` from `sound_arcs` (or the
/// static `GAMESOUND_*` cache), falling back to `Arc::from` if `sounds` was mutated directly.
#[must_use]
pub(crate) fn game_sound_arc(
    sounds: &[Option<String>],
    sound_arcs: &[Option<Arc<str>>],
    legacy: bool,
    index: i32,
) -> Option<Arc<str>> {
    let slot = if legacy {
        if (0..GAMESOUND_MAX).contains(&index) {
            return CACHED_GAME_SOUND_ARCS[index as usize].clone();
        }
        index - GAMESOUND_MAX
    } else {
        index
    };
    let idx = usize::try_from(slot).ok()?;
    let expected = sounds
        .get(idx)
        .and_then(Option::as_deref)
        .filter(|s| !s.is_empty())?;
    if let Some(cached) = sound_arcs.get(idx).and_then(Option::as_ref)
        && cached.as_ref() == expected
    {
        return Some(Arc::clone(cached));
    }
    Some(Arc::from(expected))
}

impl EventContext<'_> {
    /// [`game_sound`] against this context's sound table and dialect.
    #[must_use]
    pub fn game_sound(&self, index: i32) -> Option<&str> {
        game_sound(self.sound_table, self.legacy_game_sounds, index)
    }

    pub(super) fn team_of(&self, client_num: i32) -> Option<Team> {
        self.players.get(&client_num).map(|p| p.team)
    }

    pub(super) fn player_name(&self, client_num: i32) -> String {
        self.players
            .get(&client_num)
            .map_or_else(|| format!("Player {client_num}"), |p| p.name.clone())
    }

    pub(super) fn objective_name(&self, index: i32) -> &str {
        u8::try_from(index)
            .ok()
            .and_then(|i| self.objectives.get(&i))
            .map_or("", |o| o.name.as_str())
    }

    pub(super) fn cs_string(&self, index: i32) -> &str {
        self.cs_strings.get(&index).map_or("", String::as_str)
    }

    /// Returns `true` when `entity_num` refers to a player slot (`0..64` always, or `64..128` in
    /// ETGold Native mode when present in `players` or as an `ET_PLAYER` entity).
    pub(super) fn is_client_entity(&self, entity_num: i32) -> bool {
        if (0..i32::from(MAX_CLIENTS)).contains(&entity_num) {
            return true;
        }
        (i32::from(MAX_CLIENTS)..i32::from(MAX_CLIENTS_NATIVE)).contains(&entity_num)
            && (self.players.contains_key(&entity_num)
                || match self
                    .entities
                    .binary_search_by_key(&entity_num, |e| e.number)
                {
                    Ok(idx) => self.entities[idx].e_type == ET_PLAYER,
                    Err(_) => self
                        .entities
                        .iter()
                        .any(|e| e.number == entity_num && e.e_type == ET_PLAYER),
                })
    }
}
