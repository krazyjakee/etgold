//! Overhead world icons: camera-facing billboard sprites floated over players
//! (ET:Legacy `cg_players.c` `CG_PlayerSprites` / `CG_PlayerFloatSprite`).
//!
//! * Voice-chat sprites (`sprites/voiceChat`, `sprites/voiceMedic`, `sprites/voiceAmmo`, ... from
//!   the sender's `.voice` script) for `cg_voiceSpriteTime` (doubled for medic / ammo calls, the
//!   medic call is cleared once the caller is healed back to max health).
//! * Revive cross over wounded teammates for a living medic (`sprites/medic_revive`), spawn
//!   shield, connection-trouble, talk balloon, objective carrier and disguised-teammate markers.
//! * `cg_dynamicIcons*`: icons shrink when players crowd together (`CG_PlayerDistanceScaling`).
//!
//! Sprites come from the VFS (shader's first stage image, else the shader name as an image path)
//! with a procedural fallback. Fireteam sprites are drawn by `ui/fireteam.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::RenderAssetUsages;
use bevy::camera::visibility::RenderLayers;
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_cgame::bg_public::{ET_PLAYER, PW_INVULNERABLE, PW_OPS_DISGUISED};
use etgold_cgame::items::{PW_BLUEFLAG, PW_REDFLAG};
use etgold_cgame::{CGameModule, PlayerClass, Team};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_net::{PlayerState, decode_entity_vehicle_seat};
use etgold_physics::{EntityFlags, MASK_SOLID, PERS_TEAM, STAT_HEALTH, STAT_PLAYER_CLASS};

use super::characters::EF_DEAD;
use super::coords::{bevy_to_et_pos, et_to_bevy_pos};
use super::fog::MapCollision;
use super::image_quality::TextureLoadFlags;
use super::sky::SkyPortalCamera;
use super::{LoadedMapAssets, MapVfsResource, TextureCache};
use crate::audio::settings::voice_cvars;
use crate::audio::voice::resolve_voice_chat;
use crate::audio::{VoiceChatEvent, VoiceChatLists};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::bridge::world::LiveEntity;
use crate::ui::CvarStore;
use crate::vfx::smoke::{ActiveSmokePlume, smoke_occludes_sightline};

#[cfg(test)]
mod tests;

/// `EF_TALK`: draw a talk balloon.
const EF_TALK: i32 = EntityFlags::TALK.bits() as i32;
/// `EF_CONNECTION`: connection trouble sprite.
const EF_CONNECTION: i32 = 0x0000_0400;

/// `cgs.media.medicIcon`.
const VOICE_MEDIC_SHADER: &str = "sprites/voiceMedic";
/// `RT_SPRITE` radius used by `CG_PlayerFloatSprite`.
const FLOAT_SPRITE_RADIUS: f32 = 6.66;
/// Sprite slot offsets along the view right axis (`hPos`).
const H_POS: [f32; 9] = [0.0, -13.0, 13.0, 0.0, -13.0, 13.0, 0.0, -13.0, 13.0];
/// Sprite slot offsets in height (`vPos`).
const V_POS: [f32; 9] = [0.0, 0.0, 0.0, 13.0, 13.0, 13.0, 26.0, 26.0, 26.0];
/// Default eye height used for the enemy flag-carrier head visibility trace.
const HEAD_HEIGHT: f32 = 40.0;

/// The viewing (local / predicted) player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SpriteViewer {
    /// `ps.persistant[PERS_TEAM]`.
    pub team: Team,
    /// `ps.stats[STAT_PLAYER_CLASS]`.
    pub class: Option<PlayerClass>,
    /// `ps.stats[STAT_HEALTH]`.
    pub health: i32,
}

impl SpriteViewer {
    /// Builds the viewer from the predicted player state.
    #[must_use]
    fn from_player_state(ps: &PlayerState) -> Self {
        let stat = |i: usize| ps.stats.get(i).copied().map_or(0, i32::from);
        Self {
            team: Team::from_i32(ps.persistant.get(PERS_TEAM).copied().map_or(3, i32::from)),
            class: PlayerClass::from_i32(stat(STAT_PLAYER_CLASS)),
            health: stat(STAT_HEALTH),
        }
    }
}

/// Number of fixed static overhead icon kinds cached in [`OverheadSpriteState::static_materials`].
const STATIC_ICON_COUNT: usize = 6;

/// Allocation-free icon tag stored in reusable scratch buffers by [`player_sprites_into`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverheadIconSlot {
    /// Carrying an objective (`sprites/objective`).
    Objective,
    /// Spawn protection (`sprites/shield`).
    Invulnerable,
    /// Wounded teammate a medic can revive (`sprites/medic_revive`).
    Revive,
    /// Connection trouble (`gfx/2d/net`).
    Disconnect,
    /// Voice chat sprite (shader borrowed from [`OverheadVoiceSprites`]).
    Voice,
    /// Typing a chat message (`sprites/balloon3`).
    Talk,
    /// Disguised teammate, don't shoot (`gfx/2d/friendlycross`).
    Disguised,
}

impl OverheadIconSlot {
    /// Fixed array index (`0..STATIC_ICON_COUNT`) for static icons, or `None` for dynamic voice
    /// sprites.
    #[inline]
    #[must_use]
    pub const fn static_index(self) -> Option<usize> {
        match self {
            Self::Objective => Some(0),
            Self::Invulnerable => Some(1),
            Self::Revive => Some(2),
            Self::Disconnect => Some(3),
            Self::Talk => Some(4),
            Self::Disguised => Some(5),
            Self::Voice => None,
        }
    }

    /// Shader path for fixed static icons (`None` for [`Self::Voice`]).
    #[inline]
    #[must_use]
    pub const fn static_shader(self) -> Option<&'static str> {
        match self {
            Self::Objective => Some("sprites/objective"),
            Self::Invulnerable => Some("sprites/shield"),
            Self::Revive => Some("sprites/medic_revive"),
            Self::Disconnect => Some("gfx/2d/net"),
            Self::Talk => Some("sprites/balloon3"),
            Self::Disguised => Some("gfx/2d/friendlycross"),
            Self::Voice => None,
        }
    }
}

/// The player an icon floats over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct SpriteTargetRef<'a> {
    /// `cgs.clientinfo[].team`.
    pub team: Team,
    /// `currentState.eFlags`.
    pub e_flags: i32,
    /// `currentState.powerups`.
    pub powerups: i32,
    /// Active voice chat sprite shader (`cent->voiceChatSpriteTime > cg.time`).
    pub voice_sprite: Option<&'a str>,
    /// For enemy objective carriers: whether their head is visible (trace).
    pub head_visible: bool,
}

/// Base height of an icon above the origin (`56`, `8` once dead; the objective icon is placed
/// before the dead adjustment).
#[must_use]
const fn icon_height(icon_is_objective: bool, dead: bool) -> f32 {
    if dead && !icon_is_objective {
        8.0
    } else {
        56.0
    }
}

/// `CG_PlayerSprites`: populates `icons` in slot order (max 9, `CG_PlayerFloatSprite` drops the
/// rest). Fireteam sprites are drawn by `ui/fireteam.rs`; shoutcaster-only icons are omitted.
fn player_sprites_into(
    viewer: &SpriteViewer,
    target: SpriteTargetRef<'_>,
    icons: &mut Vec<OverheadIconSlot>,
) {
    icons.clear();
    let same_team = viewer.team == target.team;
    let has = |pw: usize| target.powerups & (1 << pw) != 0;
    let dead = target.e_flags & EF_DEAD != 0;

    if has(PW_REDFLAG as usize) || has(PW_BLUEFLAG as usize) {
        // Enemy carriers only show while their head is in sight.
        if same_team || viewer.team == Team::Spectator || target.head_visible {
            icons.push(OverheadIconSlot::Objective);
        }
    }

    if viewer.team == Team::Spectator {
        if target.e_flags & EF_CONNECTION != 0 {
            icons.push(OverheadIconSlot::Disconnect);
            return;
        }
        if has(PW_INVULNERABLE) {
            icons.push(OverheadIconSlot::Invulnerable);
        }
        return;
    }

    if has(PW_INVULNERABLE) {
        icons.push(OverheadIconSlot::Invulnerable);
    }
    // A living medic sees a revive icon over dead teammates not yet in limbo.
    if dead && viewer.class == Some(PlayerClass::Medic) && viewer.health > 0 && same_team {
        icons.push(OverheadIconSlot::Revive);
    }
    if target.e_flags & EF_CONNECTION != 0 {
        icons.push(OverheadIconSlot::Disconnect);
    }
    if same_team && target.voice_sprite.is_some() {
        icons.push(OverheadIconSlot::Voice);
    }
    if target.e_flags & EF_TALK != 0 && same_team {
        icons.push(OverheadIconSlot::Talk);
    }
    if has(PW_OPS_DISGUISED) && same_team {
        icons.push(OverheadIconSlot::Disguised);
    }
    icons.truncate(H_POS.len());
}

/// `CG_PlayerFloatSprite` offset of slot `slot` (ET space): `(right, up)` from the origin.
/// `crouched` is `currentState.animMovetype != 0` (others are lowered by 18 units).
#[must_use]
fn sprite_slot_offset(slot: usize, height: f32, crouched: bool) -> Option<(f32, f32)> {
    let h = *H_POS.get(slot)?;
    let mut z = height + V_POS[slot];
    if crouched {
        z -= 18.0;
    }
    Some((h, z))
}

/// `CG_GetPlayerMaxHealth`: `100 + 10` per teammate medic (max 125), `+15` with Battle Sense
/// level 3, `x1.12` for medics.
#[must_use]
fn player_max_health(team_medics: usize, battle_sense_level: u8, is_medic: bool) -> i32 {
    let mut max = 100;
    for _ in 0..team_medics {
        max += 10;
        if max >= 125 {
            max = 125;
            break;
        }
    }
    if battle_sense_level >= 3 {
        max += 15;
    }
    if is_medic {
        max = (max as f32 * 1.12) as i32;
    }
    max
}

/// Dynamic icon cvars (`cg_dynamicIcons*`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct DynamicIconCvars {
    /// `cg_dynamicIcons`.
    pub enabled: bool,
    /// `cg_dynamicIconsDistance`.
    pub distance: i32,
    /// `cg_dynamicIconsSize`.
    pub size: i32,
    /// `cg_dynamicIconsMinScale`.
    pub min_scale: f32,
    /// `cg_dynamicIconsMaxScale`.
    pub max_scale: f32,
}

impl Default for DynamicIconCvars {
    fn default() -> Self {
        Self {
            enabled: false,
            distance: 400,
            size: 20,
            min_scale: 0.5,
            max_scale: 1.0,
        }
    }
}

impl DynamicIconCvars {
    /// Reads the cvars (ET:Legacy defaults when unset).
    #[must_use]
    pub fn from_registry(reg: &CvarRegistry) -> Self {
        let d = Self::default();
        Self {
            enabled: reg.get_i32("cg_dynamicIcons").unwrap_or(0) != 0,
            distance: reg.get_i32("cg_dynamicIconsDistance").unwrap_or(d.distance),
            size: reg.get_i32("cg_dynamicIconsSize").unwrap_or(d.size),
            min_scale: reg
                .get_f32("cg_dynamicIconsMinScale")
                .unwrap_or(d.min_scale),
            max_scale: reg
                .get_f32("cg_dynamicIconsMaxScale")
                .unwrap_or(d.max_scale),
        }
    }

    /// Icon scale for a player at `pos` among `others` (`1.0` when disabled).
    #[must_use]
    pub fn icon_scale(&self, pos: glam::Vec3, others: impl IntoIterator<Item = glam::Vec3>) -> f32 {
        if !self.enabled {
            return 1.0;
        }
        player_distance_scaling(pos, others, self.distance, self.min_scale, self.max_scale)
            * (self.size as f32 / 20.0)
    }
}

/// `CG_PlayerDistanceScaling`: the smallest `distance / cg_dynamicIconsDistance` (2D) to any
/// other player, clamped to `min_scale..=max_scale`.
#[must_use]
fn player_distance_scaling(
    pos: glam::Vec3,
    others: impl IntoIterator<Item = glam::Vec3>,
    distance: i32,
    min_scale: f32,
    max_scale: f32,
) -> f32 {
    if min_scale == max_scale || distance <= 0 {
        return max_scale;
    }
    // Nearest neighbour by squared distance, one `sqrt` at the end; `sqrt` is
    // monotonic, so this equals the per-pair `distance / cg_dynamicIconsDistance` minimum.
    let a = glam::Vec2::new(pos.x, pos.y);
    let nearest_sq = others
        .into_iter()
        .map(|other| a.distance_squared(glam::Vec2::new(other.x, other.y)))
        .fold(f32::INFINITY, f32::min);
    let scale = nearest_sq.sqrt() / distance as f32;
    if scale < max_scale {
        scale.max(min_scale)
    } else {
        max_scale
    }
}

/// One client's voice sprite (`cent->voiceChatSprite*`).
#[derive(Debug, Clone, PartialEq)]
struct VoiceSprite {
    /// Sprite shader.
    pub shader: String,
    /// Expiry (real seconds).
    pub until_secs: f64,
    /// `voiceChatSpriteUninterruptible`: a medic call made at full health.
    pub uninterruptible: bool,
}

/// Voice sprites per client slot, with the sprite shader (`CG_PlayVoiceChat`).
#[derive(Resource, Debug, Default, Clone)]
struct OverheadVoiceSprites {
    /// Client slot -> sprite.
    pub sprites: HashMap<i32, VoiceSprite>,
}

impl OverheadVoiceSprites {
    /// Starts a voice sprite for `duration_ms` (already doubled for medic / ammo calls).
    pub fn start(
        &mut self,
        client: i32,
        shader: &str,
        duration_ms: i32,
        now: f64,
        at_max_health: bool,
    ) {
        let medic = shader.eq_ignore_ascii_case(VOICE_MEDIC_SHADER);
        self.sprites.insert(
            client,
            VoiceSprite {
                shader: shader.to_owned(),
                until_secs: now + f64::from(duration_ms.max(0)) / 1000.0,
                uninterruptible: medic && at_max_health,
            },
        );
    }

    /// The active sprite shader of `client` at `now`.
    #[must_use]
    pub fn active(&self, client: i32, now: f64) -> Option<&str> {
        self.sprites
            .get(&client)
            .filter(|s| s.until_secs > now)
            .map(|s| s.shader.as_str())
    }

    /// `CG_PlayerSprites` special case: a medic call ends once the caller is back at max health
    /// (unless it was made at max health; that latch clears once health dips).
    fn update_medic_call(&mut self, client: i32, health: i32, max_health: i32, now: f64) {
        let Some(s) = self.sprites.get_mut(&client) else {
            return;
        };
        if s.until_secs <= now || !s.shader.eq_ignore_ascii_case(VOICE_MEDIC_SHADER) {
            return;
        }
        if health == max_health {
            if !s.uninterruptible {
                s.until_secs = now;
            }
        } else {
            s.uninterruptible = false;
        }
    }
}

/// Teammate health (`tinfo`) and max health of `client`, when known.
#[must_use]
fn client_health(state: &etgold_cgame::CGameState, client: i32) -> Option<(i32, i32)> {
    let health = state.team_info.get(&client)?.health;
    let info = state.players.get(&client)?;
    let medics = state
        .players
        .values()
        .filter(|p| p.team == info.team && p.class == PlayerClass::Medic)
        .count();
    let max = player_max_health(
        medics,
        info.skill_levels[0],
        info.class == PlayerClass::Medic,
    );
    Some((health, max))
}

/// Records voice sprites from received voice chats (with the `.voice` sprite shader).
fn record_voice_sprites_system(
    time: Res<Time<Real>>,
    mut events: MessageReader<VoiceChatEvent>,
    lists: Res<VoiceChatLists>,
    cvars: Option<Res<CvarStore>>,
    session: Option<Res<ClientGameSession>>,
    mut sprites: ResMut<OverheadVoiceSprites>,
) {
    if events.is_empty() {
        return;
    }
    let cv = cvars.map(|c| voice_cvars(&c.0)).unwrap_or_default();
    let now = time.elapsed_secs_f64();
    for ev in events.read() {
        let chat = &ev.chat;
        let Some(out) = resolve_voice_chat(ev, &lists, cv) else {
            continue;
        };
        let (Some(ms), Some(variant)) = (
            out.sprite_ms,
            lists
                .for_team(ev.sender_team)
                .lookup(&chat.voice_id, chat.random, chat.vsay_num),
        ) else {
            continue;
        };
        let at_max = session
            .as_ref()
            .and_then(|s| client_health(&s.cgame.state, chat.client_num))
            .is_some_and(|(h, max)| h == max);
        sprites.start(chat.client_num, &variant.sprite, ms, now, at_max);
    }
}

/// Marks a spawned overhead sprite billboard.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverheadSpriteBillboard {
    /// Player entity number.
    pub entity_num: i32,
    /// Slot index.
    pub slot: usize,
}

/// Cached sprite materials and spawned billboards.
#[derive(Resource, Default)]
struct OverheadSpriteState {
    vfs: Option<usize>,
    /// Loaded map (`Arc<BspMap>` address): map switches drop cached materials.
    map_id: Option<usize>,
    /// [`TextureCache::epoch`] (`vid_restart` invalidation).
    texture_epoch: u32,
    quad: Option<Handle<Mesh>>,
    /// Direct O(1) cache for the 6 fixed static overhead icon materials (avoids per-frame string
    /// hashing into [`Self::materials`]).
    static_materials: [Option<Handle<StandardMaterial>>; STATIC_ICON_COUNT],
    /// Dynamic voice-chat sprite materials keyed by lowercased shader name.
    materials: HashMap<String, Handle<StandardMaterial>>,
    spawned: HashMap<(i32, usize), (Entity, Handle<StandardMaterial>)>,
    /// Hidden billboards kept for reuse: an icon blinking behind smoke or moving
    /// between players re-shows one of these instead of despawning / respawning entities.
    free: Vec<Entity>,
}

impl OverheadSpriteState {
    fn clear_materials(&mut self) {
        self.static_materials = Default::default();
        self.materials.clear();
    }
}

/// Hidden overhead billboards kept for reuse; extras are despawned.
const MAX_FREE_OVERHEAD_BILLBOARDS: usize = 64;

/// Procedural sprite: a tinted disc with a white cross (medic / revive) or dot.
fn procedural_sprite(shader: &str) -> Image {
    const SIZE: u32 = 32;
    let lower = shader.to_ascii_lowercase();
    let (color, cross) = if lower.contains("medic") || lower.contains("revive") {
        ([200u8, 30, 30], true)
    } else if lower.contains("ammo") {
        ([200, 170, 40], false)
    } else if lower.contains("shield") || lower.contains("friendly") {
        ([60, 160, 60], false)
    } else if lower.contains("net") {
        ([220, 120, 20], false)
    } else {
        ([60, 110, 210], false)
    };
    let mut data = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / SIZE as f32 * 2.0 - 1.0;
            let r = (dx * dx + dy * dy).sqrt();
            let glyph = if cross {
                (dx.abs() < 0.18 && dy.abs() < 0.6) || (dy.abs() < 0.18 && dx.abs() < 0.6)
            } else {
                r < 0.3
            };
            let px = if r > 1.0 {
                [0, 0, 0, 0]
            } else if r > 0.85 || glyph {
                [255, 255, 255, 255]
            } else {
                [color[0], color[1], color[2], 220]
            };
            data.extend_from_slice(&px);
        }
    }
    Image::new(
        Extent3d {
            width: SIZE,
            height: SIZE,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::RENDER_WORLD,
    )
}

/// Image path for a sprite shader: its first stage image, else the shader name.
#[must_use]
fn sprite_image_path(vfs: Option<&MapVfsResource>, shader: &str) -> String {
    vfs.and_then(|v| v.shaders.get(shader))
        .and_then(|def| {
            def.stages
                .iter()
                .find_map(|st| st.map.as_ref()?.primary_texture().map(str::to_owned))
        })
        .unwrap_or_else(|| shader.to_owned())
}

fn build_sprite_material(
    shader: &str,
    vfs: Option<&MapVfsResource>,
    textures: Option<&mut TextureCache>,
    images: &mut Assets<Image>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    let path = sprite_image_path(vfs, shader);
    let texture = match (vfs, textures) {
        (Some(v), Some(cache)) => cache
            .load_diffuse_if_present(&v.vfs, images, &path, true, TextureLoadFlags::default())
            .unwrap_or_else(|| images.add(procedural_sprite(shader))),
        _ => images.add(procedural_sprite(shader)),
    };
    materials.add(StandardMaterial {
        base_color_texture: Some(texture),
        unlit: true,
        alpha_mode: AlphaMode::Blend,
        double_sided: true,
        cull_mode: None,
        ..default()
    })
}

fn sprite_material(
    state: &mut OverheadSpriteState,
    shader: &str,
    vfs: Option<&MapVfsResource>,
    textures: Option<&mut TextureCache>,
    images: &mut Assets<Image>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    // Icon shaders are lowercase literals: only fold case (allocating) when needed.
    let folded;
    let key = if shader.bytes().any(|b| b.is_ascii_uppercase()) {
        folded = shader.to_ascii_lowercase();
        folded.as_str()
    } else {
        shader
    };
    if let Some(h) = state.materials.get(key) {
        return h.clone();
    }
    let key = key.to_owned();
    let handle = build_sprite_material(shader, vfs, textures, images, materials);
    state.materials.insert(key, handle.clone());
    handle
}

fn icon_material(
    state: &mut OverheadSpriteState,
    icon: OverheadIconSlot,
    voice_shader: Option<&str>,
    vfs: Option<&MapVfsResource>,
    textures: Option<&mut TextureCache>,
    images: &mut Assets<Image>,
    materials: &mut Assets<StandardMaterial>,
) -> Handle<StandardMaterial> {
    if let (Some(idx), Some(shader)) = (icon.static_index(), icon.static_shader()) {
        if let Some(handle) = &state.static_materials[idx] {
            return handle.clone();
        }
        let handle = build_sprite_material(shader, vfs, textures, images, materials);
        state.static_materials[idx] = Some(handle.clone());
        return handle;
    }
    sprite_material(
        state,
        voice_shader.unwrap_or_default(),
        vfs,
        textures,
        images,
        materials,
    )
}

#[derive(Debug, Clone, Copy)]
struct OverheadPlayerSnapshot {
    number: i32,
    client_num: i32,
    origin: glam::Vec3,
    e_flags: i32,
    powerups: i32,
    anim_movetype: i32,
    seated: bool,
}

/// Reusable per-frame scratch buffers and cached cvar state for [`update_overhead_sprites_system`].
#[derive(Default)]
struct OverheadSpriteScratch {
    plumes: Vec<ActiveSmokePlume>,
    players: Vec<OverheadPlayerSnapshot>,
    seated_origins: HashMap<i32, glam::Vec3>,
    icons: Vec<OverheadIconSlot>,
    wanted: HashMap<(i32, usize), (Transform, Handle<StandardMaterial>)>,
    last_cvar_gen: Option<u64>,
    dynamic: DynamicIconCvars,
}

/// Bundled asset resources for [`update_overhead_sprites_system`] (keeps parameter count within
/// Bevy's 16-parameter system tuple limit).
#[derive(bevy::ecs::system::SystemParam)]
struct OverheadSpriteAssets<'w> {
    meshes: ResMut<'w, Assets<Mesh>>,
    images: ResMut<'w, Assets<Image>>,
    materials: ResMut<'w, Assets<StandardMaterial>>,
    textures: Option<ResMut<'w, TextureCache>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
}

/// Places / spawns / despawns the overhead sprite billboards for the live snapshot.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn update_overhead_sprites_system(
    mut commands: Commands,
    time: Res<Time<Real>>,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    cvars: Option<Res<CvarStore>>,
    vfs: Option<Res<MapVfsResource>>,
    collision: Option<Res<MapCollision>>,
    mut voice: ResMut<OverheadVoiceSprites>,
    mut state: ResMut<OverheadSpriteState>,
    mut assets: OverheadSpriteAssets,
    cameras: Query<
        (&Camera, &Transform),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
            Without<OverheadSpriteBillboard>,
        ),
    >,
    mut billboards: Query<(
        &mut Transform,
        &mut MeshMaterial3d<StandardMaterial>,
        &mut Visibility,
        &mut OverheadSpriteBillboard,
    )>,
    live_entities: Query<(&LiveEntity, &Transform), Without<OverheadSpriteBillboard>>,
    smoke_plumes: Query<&ActiveSmokePlume>,
    mut scratch: Local<OverheadSpriteScratch>,
) {
    let state = &mut *state;
    let scratch = &mut *scratch;
    let vfs_ptr = vfs.as_ref().map(|v| Arc::as_ptr(&v.vfs) as usize);
    let map_ptr = assets
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map(|b| Arc::as_ptr(b) as usize);
    let texture_epoch = assets.textures.as_deref().map_or(0, TextureCache::epoch);
    if vfs_ptr != state.vfs || map_ptr != state.map_id || texture_epoch != state.texture_epoch {
        state.vfs = vfs_ptr;
        state.map_id = map_ptr;
        state.texture_epoch = texture_epoch;
        state.clear_materials();
    }
    let active = frame.as_ref().is_some_and(|f| f.active);
    let camera = cameras
        .iter()
        .filter(|(c, _)| c.is_active)
        .min_by_key(|(c, _)| c.order)
        .map(|(_, t)| *t);
    let (Some(session), Some(frame), Some(camera), true) = (session, frame, camera, active) else {
        for (_, (entity, _)) in state.spawned.drain() {
            commands.entity(entity).try_despawn();
        }
        for entity in state.free.drain(..) {
            commands.entity(entity).try_despawn();
        }
        if !active {
            state.clear_materials();
        }
        return;
    };

    let now = time.elapsed_secs_f64();
    let cg = &session.cgame;
    let viewer = SpriteViewer::from_player_state(cg.prediction.predicted_player_state());
    let dynamic = if let Some(c) = cvars.as_deref() {
        let cvar_gen = c.0.generation();
        if scratch.last_cvar_gen != Some(cvar_gen) {
            scratch.dynamic = DynamicIconCvars::from_registry(&c.0);
            scratch.last_cvar_gen = Some(cvar_gen);
        }
        scratch.dynamic
    } else {
        DynamicIconCvars::default()
    };
    let eye = bevy_to_et_pos(camera.translation);
    let right = *camera.right();
    scratch.plumes.clear();
    scratch.plumes.extend(smoke_plumes.iter().copied());
    scratch.players.clear();
    let mut any_seated = false;
    scratch.players.extend(
        cg.interpolated_entities()
            .iter()
            .filter(|e| e.e_type == ET_PLAYER && e.number == e.client_num)
            .map(|e| {
                let seated = decode_entity_vehicle_seat(&e.state).is_some();
                if seated {
                    any_seated = true;
                }
                OverheadPlayerSnapshot {
                    number: e.number,
                    client_num: e.client_num,
                    origin: e.origin,
                    e_flags: e.e_flags,
                    powerups: e.state.powerups,
                    anim_movetype: e.state.anim_movetype,
                    seated,
                }
            }),
    );
    // Seated riders are re-anchored onto the drawn (smoothed / sprung) vehicle hull by
    // `sync_vehicle_entities_system`; pull their live Transform so overhead sprites ride rigidly
    // with the character instead of jittering at raw snapshot origin.
    scratch.seated_origins.clear();
    if any_seated {
        for (live, tf) in &live_entities {
            scratch
                .seated_origins
                .insert(live.entity_num, bevy_to_et_pos(tf.translation));
        }
        for p in &mut scratch.players {
            if p.seated
                && let Some(&drawn_origin) = scratch.seated_origins.get(&p.number)
            {
                p.origin = drawn_origin;
            }
        }
    }

    // Pre-count medics per team once per frame (O(P) instead of O(P^2)).
    let mut axis_medics = 0usize;
    let mut allies_medics = 0usize;
    for p in cg.state.players.values() {
        if p.class == PlayerClass::Medic {
            match p.team {
                Team::Axis => axis_medics += 1,
                Team::Allies => allies_medics += 1,
                _ => {}
            }
        }
    }

    let quad = state
        .quad
        .get_or_insert_with(|| assets.meshes.add(Rectangle::new(1.0, 1.0)))
        .clone();

    scratch.wanted.clear();
    for ent in &scratch.players {
        if ent.client_num == frame.local_client_num {
            continue;
        }
        let Some(info) = cg.state.players.get(&ent.client_num) else {
            continue;
        };
        if info.team == Team::Spectator {
            continue;
        }
        if let Some(ti) = cg.state.team_info.get(&ent.client_num) {
            let team_medics = match info.team {
                Team::Axis => axis_medics,
                Team::Allies => allies_medics,
                _ => 0,
            };
            let max = player_max_health(
                team_medics,
                info.skill_levels[0],
                info.class == PlayerClass::Medic,
            );
            voice.update_medic_call(ent.client_num, ti.health, max, now);
        }
        let head = ent.origin + glam::Vec3::new(0.0, 0.0, HEAD_HEIGHT);
        let head_bevy = et_to_bevy_pos(head);
        let carrier = ent.powerups & ((1 << PW_REDFLAG) | (1 << PW_BLUEFLAG)) != 0;
        let same_team = viewer.team == info.team;
        // `player_sprites` only consults `head_visible` for enemy carriers: teammates and
        // spectators always see the objective icon, so skip their smoke / BSP traces.
        let enemy_carrier = carrier && !same_team && viewer.team != Team::Spectator;
        let head_visible = enemy_carrier
            && !smoke_occludes_sightline(&scratch.plumes, camera.translation, head_bevy)
            && collision
                .as_ref()
                .and_then(|c| c.clip.as_ref())
                .is_none_or(|clip| {
                    clip.box_trace(eye, head, glam::Vec3::ZERO, glam::Vec3::ZERO, 0, MASK_SOLID)
                        .fraction
                        >= 1.0
                });
        // Voice sprites only show over teammates (borrowed `&str`, zero per-frame `String` alloc).
        let voice_sprite = if same_team {
            voice.active(ent.client_num, now)
        } else {
            None
        };
        let target = SpriteTargetRef {
            team: info.team,
            e_flags: ent.e_flags,
            powerups: ent.powerups,
            voice_sprite,
            head_visible,
        };
        player_sprites_into(&viewer, target, &mut scratch.icons);
        if scratch.icons.is_empty() {
            continue;
        }
        let scale = dynamic.icon_scale(
            ent.origin,
            scratch
                .players
                .iter()
                .filter(|o| o.number != ent.number)
                .map(|o| o.origin),
        );
        let dead = ent.e_flags & EF_DEAD != 0;
        for (slot, &icon) in scratch.icons.iter().enumerate() {
            let height = icon_height(icon == OverheadIconSlot::Objective, dead);
            let Some((h, z)) = sprite_slot_offset(slot, height, ent.anim_movetype != 0) else {
                break;
            };
            let pos = et_to_bevy_pos(ent.origin + glam::Vec3::new(0.0, 0.0, z)) + right * h;
            if smoke_occludes_sightline(&scratch.plumes, camera.translation, pos) {
                continue;
            }
            let transform = Transform::from_translation(pos)
                .with_rotation(camera.rotation)
                .with_scale(Vec3::splat(2.0 * FLOAT_SPRITE_RADIUS * scale));
            // Fast path: reuse cached static icon material without mut-derefing `Assets<Image>`
            // or `Assets<StandardMaterial>` on steady gameplay frames.
            let material = if let Some(idx) = icon.static_index()
                && let Some(cached) = &state.static_materials[idx]
            {
                cached.clone()
            } else {
                icon_material(
                    state,
                    icon,
                    voice_sprite,
                    vfs.as_deref(),
                    assets.textures.as_deref_mut(),
                    &mut assets.images,
                    &mut assets.materials,
                )
            };
            scratch
                .wanted
                .insert((ent.number, slot), (transform, material));
        }
    }

    let OverheadSpriteState { spawned, free, .. } = state;
    spawned.retain(|key, (entity, _)| {
        if scratch.wanted.contains_key(key) {
            return true;
        }
        match billboards.get_mut(*entity) {
            Ok((_, _, mut vis, _)) if free.len() < MAX_FREE_OVERHEAD_BILLBOARDS => {
                vis.set_if_neq(Visibility::Hidden);
                free.push(*entity);
            }
            _ => commands.entity(*entity).try_despawn(),
        }
        false
    });
    for (key, (transform, material)) in scratch.wanted.drain() {
        if let Some((entity, current)) = spawned.get_mut(&key) {
            if let Ok((mut t, mut m, _, _)) = billboards.get_mut(*entity) {
                t.set_if_neq(transform);
                if *current != material {
                    m.0 = material.clone();
                    *current = material;
                }
            }
            continue;
        }
        let marker = OverheadSpriteBillboard {
            entity_num: key.0,
            slot: key.1,
        };
        let mut reused = None;
        while let Some(entity) = free.pop() {
            if let Ok((mut t, mut m, mut vis, mut tag)) = billboards.get_mut(entity) {
                t.set_if_neq(transform);
                if m.0 != material {
                    m.0 = material.clone();
                }
                vis.set_if_neq(Visibility::Inherited);
                tag.set_if_neq(marker);
                reused = Some(entity);
                break;
            }
        }
        let entity = reused.unwrap_or_else(|| {
            commands
                .spawn((
                    Name::new("OverheadSprite"),
                    marker,
                    Mesh3d(quad.clone()),
                    MeshMaterial3d(material.clone()),
                    transform,
                    Visibility::Inherited,
                    // Overhead sprites face the main camera and follow the local viewer's team/role
                    // rules; keep them on layer 0 so multiview PIPs never render them.
                    RenderLayers::layer(0),
                    NotShadowCaster,
                    NotShadowReceiver,
                ))
                .id()
        });
        spawned.insert(key, (entity, material));
    }
}

/// Registers the `cg_dynamicIcons*` cvars (ET:Legacy names / defaults).
fn register_overhead_cvars(reg: &mut CvarRegistry) {
    let a = CvarFlags::ARCHIVE;
    let _ = reg.register_i32("cg_dynamicIcons", 0, a);
    let _ = reg.register_i32("cg_dynamicIconsDistance", 400, a);
    let _ = reg.register_i32("cg_dynamicIconsSize", 20, a);
    let _ = reg.register_f32("cg_dynamicIconsMaxScale", 1.0, a);
    let _ = reg.register_f32("cg_dynamicIconsMinScale", 0.5, a);
}

fn register_overhead_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_overhead_cvars(&mut cvars.0);
    }
}

/// Overhead player sprites plugin.
pub struct OverheadSpritesPlugin;

impl Plugin for OverheadSpritesPlugin {
    fn build(&self, app: &mut App) {
        app.add_message::<VoiceChatEvent>()
            .init_resource::<VoiceChatLists>()
            .init_resource::<OverheadVoiceSprites>()
            .init_resource::<OverheadSpriteState>()
            .add_systems(Startup, register_overhead_cvars_system)
            .add_systems(
                PostUpdate,
                (record_voice_sprites_system, update_overhead_sprites_system)
                    .chain()
                    .after(crate::bridge::world::sync_live_camera_system)
                    .after(crate::render::vehicles::sync_vehicle_entities_system)
                    .before(TransformSystems::Propagate),
            );
    }
}
