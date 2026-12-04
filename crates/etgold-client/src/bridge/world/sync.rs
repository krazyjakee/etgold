//! The per-frame live entity reconciliation system (`CG_AddCEntity`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::ecs::system::SystemParam;
use bevy::prelude::*;
use etgold_cgame::bg_public::EF_MOUNTEDTANK;
use etgold_cgame::classes::SkillCategory;
use etgold_cgame::{CGameModule, CGameRenderEvent, EF_TAGCONNECT, Team as CgTeam};
use etgold_physics::PERS_TEAM;
use tracing::debug;

use super::airstrike::AirstrikeFlyout;
use super::airstrike::airstrike_visual;
use super::airstrike::fly_out_airstrike_planes;
use super::anim::{FrameAnim, MdsModelInstance, VertexModelInstance};
use super::assets::{
    EntityRenderModel, LiveVisual, LiveVisualRef, entity_model_scale, external_model_available,
    is_mds_model_path, resolve_entity_render_model,
};
use super::brushes::place_brush_entities;
use super::brushes::{LiveBrushQueries, constructible_stages};
use super::camera::frame_third_person;
use super::characters::character_visual;
use super::characters::update_character_anim;
use super::configstrings::game_model_skin;
use super::effects::MAX_DYNAMIC_SPOTLIGHTS;
use super::effects::beam_visual;
use super::effects::corona_visual;
use super::effects::spotlight_visual;
use super::items::cabinet_stock_count;
use super::items::item_visual;
use super::lights::{FrameLight, ScriptedDlightQuery, collect_frame_lights, sync_scripted_dlights};
use super::missiles::LandmineViewer;
use super::missiles::missile_visual;
use super::mounted::sync_mounted_flash;
use super::mounted::{
    TankBitsFrame, collect_tank_bits, mounted_barrel_render_angles, mounted_gunner_origin,
    resolve_mounted_tank_tag_origin, sync_tank_bits,
};
use super::pvs::{live_pvs_with_parent, refresh_live_pvs, unpack_entity_bbox};
use super::spawn::spawn_visual;
use super::tags::{TagAttachCtx, resolve_tag_attachment};
use super::{
    CONSTRUCTION_SHADER, ET_AAGUN, ET_ALARMBOX, ET_CONSTRUCTIBLE_MARKER, ET_EXPLOSIVE,
    ET_GAMEMODEL, ET_GENERAL, ET_MG42_BARREL, ET_MOVER, ET_PLAYER, EntityIndexMap, EntitySeenSet,
    EntityVisualKind, LiveEntity, LiveWorld, STATE_UNDERCONSTRUCTION, entity_visual_kind,
    model_rotation,
};
use crate::audio::ClearLoopingSoundsEvent;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster, PvsCullByLayers};
use crate::render::characters::CharacterRig;
use crate::render::material::ModelMaterialCache;
use crate::render::model_fade::ModelFade;
use crate::render::models::Q3ModelAssetParams;
use crate::render::presets::VisualPreset;
use crate::render::weapons::{EF_NODRAW, WeaponAssetCache};
use crate::render::{CharacterAnimState, CharacterCache, MapVfsResource, et_to_bevy_pos};
use crate::ui::CvarStore;
use crate::vfx::arty_flight::ArtyFlights;
use etgold_bsp::BspMap;
use etgold_cgame::InterpolatedEntity;
use etgold_net::EntityState;
use etgold_net::PlayerState;
use etgold_vfs::Vfs;

/// Grace window (seconds) a character rig stays hidden in place after leaving the snapshot so
/// PVS/snapshot flicker re-shows the existing rig in O(1) without despawning or respawning (#93).
pub(super) const PVS_DESPAWN_GRACE_SECS: f64 = 1.0;

/// Maximum number of hidden pooled character rigs retained per `(char_path, rank, undressed)` key
/// once their PVS grace period expires (#93).
pub(super) const MAX_POOLED_RIGS_PER_KEY: usize = 6;

/// Sentinel client / entity number written onto parked pooled rigs so gib/hat/weapon queries
/// never match an inactive pooled rig (#93).
const POOLED_CLIENT_NUM: i32 = i32::MIN;

/// Pool key for reusable character rigs: every baked child attachment (`body` / `undressed`,
/// `head`, `md3_*` accessories, `rank` badge) is uniquely determined by these three fields.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RigPoolKey {
    path: String,
    rank: u8,
    undressed: bool,
}

/// A character rig temporarily hidden after leaving the snapshot, awaiting either PVS re-entry
/// (re-shown in O(1)) or expiry into the bounded rig pool (#93).
struct GraceHiddenRig {
    entity: Entity,
    visual: LiveVisual,
    hidden_since_secs: f64,
}

/// Map / VFS / render-preset context under which pooled and grace-hidden rigs remain valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PoolContext {
    map_ptr: usize,
    vfs_id: usize,
    texture_epoch: u64,
    preset: VisualPreset,
}

/// Manages PVS-grace hidden character rigs and the bounded per-`.char` rig reuse pool (#93).
#[derive(Default)]
struct CharacterRigPool {
    /// Entities recently absent from the snapshot, keyed by server entity number.
    grace_hidden: HashMap<i32, GraceHiddenRig>,
    /// Rigs retired by a visual mismatch mid-frame, parked at end of frame so held-weapon
    /// cleanup runs before the rig can be popped for another entity.
    pending_pool: Vec<(Entity, LiveVisual)>,
    /// Bounded pool of hidden, disarmed character rigs ready to re-arm in O(1).
    pooled: HashMap<RigPoolKey, Vec<Entity>>,
    /// Map/VFS/material context that owns the currently retained rigs.
    context: Option<PoolContext>,
}

impl CharacterRigPool {
    /// Clears and returns all retained rigs if the map, VFS, texture epoch, or visual preset
    /// changed so stale rigs never leak across maps or material reloads (#93).
    fn sync_context(&mut self, ctx: PoolContext) -> Vec<Entity> {
        let stale = if self.context.is_some_and(|prev| prev != ctx) {
            self.drain_all()
        } else {
            Vec::new()
        };
        self.context = Some(ctx);
        stale
    }

    /// Moves a character rig into the PVS grace map; returns any displaced entity for despawn.
    fn hide_for_grace(
        &mut self,
        entity_num: i32,
        entity: Entity,
        visual: LiveVisual,
        now_secs: f64,
    ) -> Option<Entity> {
        self.grace_hidden
            .insert(
                entity_num,
                GraceHiddenRig {
                    entity,
                    visual,
                    hidden_since_secs: now_secs,
                },
            )
            .map(|old| old.entity)
    }

    /// Takes a grace-hidden character rig back when `entity_num` re-enters the snapshot.
    fn take_grace(&mut self, entity_num: i32) -> Option<GraceHiddenRig> {
        self.grace_hidden.remove(&entity_num)
    }

    /// Queues a mismatched character rig to be parked in the pool at the end of the frame.
    fn push_pending_pool(&mut self, entity: Entity, visual: LiveVisual) {
        self.pending_pool.push((entity, visual));
    }

    /// Drains any pending mid-frame retired rigs into `out`.
    fn drain_pending_into(&mut self, out: &mut Vec<(Entity, LiveVisual)>) {
        out.append(&mut self.pending_pool);
    }

    /// Extracts all grace-hidden rigs whose [`PVS_DESPAWN_GRACE_SECS`] window has elapsed.
    fn collect_expired_grace(&mut self, now_secs: f64, out: &mut Vec<(Entity, LiveVisual)>) {
        if self.grace_hidden.is_empty() {
            return;
        }
        let expired_nums: Vec<i32> = self
            .grace_hidden
            .iter()
            .filter_map(|(&num, entry)| {
                let expired = !now_secs.is_finite()
                    || !entry.hidden_since_secs.is_finite()
                    || now_secs < entry.hidden_since_secs
                    || now_secs - entry.hidden_since_secs >= PVS_DESPAWN_GRACE_SECS;
                expired.then_some(num)
            })
            .collect();
        for num in expired_nums {
            if let Some(entry) = self.grace_hidden.remove(&num) {
                out.push((entry.entity, entry.visual));
            }
        }
    }

    /// Parks `entity` in the bounded pool for `key`; returns `false` when the bucket is full.
    fn try_park_in_pool(&mut self, entity: Entity, key: RigPoolKey) -> bool {
        let bucket = self.pooled.entry(key).or_default();
        if bucket.len() >= MAX_POOLED_RIGS_PER_KEY {
            return false;
        }
        bucket.push(entity);
        true
    }

    /// Pops a hidden pooled rig matching `(path, rank, undressed)` for O(1) re-arming.
    fn pop_pooled(&mut self, path: &str, rank: u8, undressed: bool) -> Option<Entity> {
        if self.pooled.is_empty() {
            return None;
        }
        let key = RigPoolKey {
            path: path.to_owned(),
            rank,
            undressed,
        };
        let bucket = self.pooled.get_mut(&key)?;
        let entity = bucket.pop();
        if bucket.is_empty() {
            self.pooled.remove(&key);
        }
        entity
    }

    /// Drains every grace-hidden, pending, and pooled rig entity (used on disconnect / map
    /// unload so no character rigs leak across maps, #93).
    fn drain_all(&mut self) -> Vec<Entity> {
        let mut entities = Vec::with_capacity(
            self.grace_hidden.len() + self.pending_pool.len() + self.pooled.len(),
        );
        for (_, entry) in self.grace_hidden.drain() {
            entities.push(entry.entity);
        }
        for (entity, _) in self.pending_pool.drain(..) {
            entities.push(entity);
        }
        for (_, mut bucket) in self.pooled.drain() {
            entities.append(&mut bucket);
        }
        self.context = None;
        entities
    }
}

/// Reusable per-frame scratch buffers for [`sync_live_entities_system`].
#[derive(Default)]
pub struct LiveSyncScratch {
    interpolated: EntityIndexMap,
    seen: EntitySeenSet,
    /// `(inline model index, entity number, pose)` of every brush drawn this frame.
    brush_poses: Vec<(usize, i32, Transform)>,
    /// Pose of the BSP-placed (pre-spawned) [`InlineBrushModel`] parts by model index.
    placed_brush_poses: HashMap<usize, Transform>,
    /// `EntitySync` index by entity number.
    syncs: EntityIndexMap,
    /// Resolved `CS_TAGCONNECTS` poses (`None`: hidden, like `CG_AddEntityToTag` failing).
    attached: HashMap<i32, Option<(glam::Vec3, glam::Vec3)>>,
    /// Entities with a scripted dlight this frame.
    lit: HashSet<i32>,
    /// `(model index, entity number, pose)` of brushes drawn with [`CONSTRUCTION_SHADER`].
    construction_brushes: Vec<(usize, i32, Transform)>,
    /// Animated vertex model frames drawn this frame (swapped into [`LiveWorld`]).
    model_frames: HashMap<i32, (i32, i32, f32)>,
    /// `(entity number, ET origin, effect1Time)` of dynamite this frame.
    dynamite: Vec<(i32, glam::Vec3, i32)>,
    /// Scripted (`CS_DLIGHTS`) and dynamite (`CG_DynamiteTrail`) lights this frame.
    lights: Vec<FrameLight>,
    /// Rifle grenade entity numbers seen this frame (prunes [`LiveWorld::rifle_grenade_dirs`]).
    seen_riflenades: HashSet<i32>,
    /// Tank-top MG nests resolved this frame.
    tank_bits: Vec<TankBitsFrame>,
    /// Scratch buffer of entity numbers absent from this frame's snapshot.
    missing_entities: Vec<i32>,
    /// Scratch buffer of grace-expired / retired character rigs processed at end of frame.
    expired_rigs: Vec<(Entity, LiveVisual)>,
    /// PVS grace hidden rigs and bounded per-`.char` character rig reuse pool (#93).
    rig_pool: CharacterRigPool,
}

/// Character rig and visibility queries bundled so [`sync_live_entities_system`] stays within
/// Bevy's 16-parameter system tuple limit while managing PVS grace hiding and rig pooling (#93).
#[derive(SystemParam)]
pub struct LiveCharacterRigQueries<'w, 's> {
    anim_states: Query<'w, 's, &'static mut CharacterAnimState>,
    rigs: Query<'w, 's, &'static mut CharacterRig>,
    visibilities: Query<'w, 's, &'static mut Visibility, With<LiveEntity>>,
    time: Option<Res<'w, Time>>,
}

/// Bundled asset resources for [`sync_live_entities_system`].
#[derive(SystemParam)]
pub struct WorldModelAssets<'w> {
    assets: Q3ModelAssetParams<'w>,
    material_cache: ResMut<'w, ModelMaterialCache>,
    /// BSP for live entity PVS clusters (#214).
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    /// `r_dynamiclight` (#286).
    render_cvars: Option<Res<'w, crate::render::image_quality::RenderCvarState>>,
    /// `cg_drawAirstrikePlanes`.
    cvars: Option<Res<'w, CvarStore>>,
}

/// Per-entity animated model instances of [`sync_live_entities_system`].
#[derive(SystemParam)]
pub struct LiveModelInstances<'w, 's> {
    mds: Query<'w, 's, (&'static mut MdsModelInstance, &'static InheritedVisibility)>,
    vertex: Query<
        'w,
        's,
        (
            &'static mut VertexModelInstance,
            &'static InheritedVisibility,
        ),
    >,
}

/// Per-frame read-only inputs shared by the per-type visual resolvers.
pub(super) struct FrameView<'a> {
    pub(super) session: &'a ClientGameSession,
    /// The predicted local / followed playerstate (`cg.predictedPlayerState`).
    pub(super) ps: &'a PlayerState,
    pub(super) cg_time_ms: i32,
    pub(super) legacy: bool,
    pub(super) vfs: Option<&'a Vfs>,
    pub(super) bsp: Option<&'a BspMap>,
    pub(super) arty: Option<&'a ArtyFlights>,
    pub(super) mine_viewer: LandmineViewer,
    /// `cg_drawAirstrikePlanes`.
    pub(super) draw_airstrike_planes: bool,
    /// `cg_muzzleFlash` (`0` off, `1` 1P+3P, `2` 3P only).
    pub(super) muzzle_flash: i32,
    /// `cg.renderingThirdPerson`.
    pub(super) third_person: bool,
}

/// One `EntitySync` being reconciled.
pub(super) struct SyncedEntity<'a> {
    pub(super) num: i32,
    pub(super) e_type: i32,
    /// ET render origin (tag-attached rider pose, or a gunner clamped behind their gun).
    pub(super) origin: glam::Vec3,
    pub(super) angles_deg: glam::Vec3,
    /// Bevy position of `origin`.
    pub(super) translation: Vec3,
    pub(super) ent: Option<&'a InterpolatedEntity>,
    pub(super) state: Option<&'a EntityState>,
    pub(super) e_flags: i32,
    /// The view body: the local client, or the followed player (`ps->clientNum`).
    pub(super) is_local: bool,
}

impl SyncedEntity<'_> {
    /// Whether this is the view body without a snapshot entity, drawn from the predicted
    /// playerstate (`BG_PlayerStateToEntityState`).
    pub(super) const fn predicted(&self) -> bool {
        self.is_local && self.ent.is_none()
    }
}

/// What a per-type visual resolver sets besides the visual and its rotation.
pub(super) struct VisualExtras {
    pub(super) scale: Vec3,
    /// Bevy translation replacing [`SyncedEntity::translation`].
    pub(super) translation: Option<Vec3>,
    /// ET velocity of an incoming artillery shell drawn on its visual arc.
    pub(super) bent_shell: Option<glam::Vec3>,
    pub(super) frame_anim: Option<FrameAnim>,
    pub(super) fade: Option<f32>,
    /// Team whose skin a character's held weapon wears.
    pub(super) character_team: Option<i32>,
    /// `effect1Time` of a dynamite stick (fuse light).
    pub(super) dynamite: Option<i32>,
}

impl Default for VisualExtras {
    fn default() -> Self {
        Self {
            scale: Vec3::ONE,
            translation: None,
            bent_shell: None,
            frame_anim: None,
            fade: None,
            character_team: None,
            dynamite: None,
        }
    }
}

/// `PostUpdate`: spawns, moves, and despawns live entities and brush movers from
/// `CGameRenderEvent::EntitySync`.
#[allow(clippy::too_many_arguments)]
pub fn sync_live_entities_system(
    mut commands: Commands,
    mut frame: ResMut<LiveFrame>,
    session: Res<ClientGameSession>,
    vfs: Option<Res<MapVfsResource>>,
    mut world: ResMut<LiveWorld>,
    mut model_assets: WorldModelAssets,
    mut characters: ResMut<CharacterCache>,
    mut weapons: ResMut<WeaponAssetCache>,
    mut char_rigs: LiveCharacterRigQueries<'_, '_>,
    mut instances: LiveModelInstances,
    mut transforms: Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    mut brushes: LiveBrushQueries<'_, '_>,
    mut dlights: ScriptedDlightQuery<'_, '_>,
    mut clear_loops: MessageWriter<ClearLoopingSoundsEvent>,
    (mut scratch, arty): (Local<LiveSyncScratch>, Option<Res<ArtyFlights>>),
) {
    let world = &mut *world;
    let scratch = &mut *scratch;
    if !frame.active {
        if world.was_active {
            despawn_live_world(&mut commands, world, &mut brushes, &mut scratch.rig_pool);
            // Release match-scoped GPU model/material caches on disconnect to menus (#372).
            weapons.sync_gpu_state(
                0,
                u64::from(model_assets.assets.textures.epoch()),
                model_assets.assets.settings.preset,
            );
            clear_loops.write(ClearLoopingSoundsEvent);
        } else {
            for entity in scratch.rig_pool.drain_all() {
                commands.entity(entity).try_despawn();
            }
        }
        return;
    }
    world.was_active = true;

    if let Some(vfs) = &vfs {
        weapons.sync_vfs(&vfs.vfs);
        world.assets.sync_vfs(&vfs.vfs);
    }
    let map_bsp = model_assets
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref());
    let map_ptr = map_bsp.map_or(0, |b| Arc::as_ptr(b) as usize);
    let vfs_id = vfs.as_deref().map_or(0, |v| Arc::as_ptr(&v.vfs) as usize);
    let texture_epoch = u64::from(model_assets.assets.textures.epoch());
    let preset = model_assets.assets.settings.preset;
    weapons.sync_gpu_state(map_ptr, texture_epoch, preset);
    world.assets.sync_map(map_bsp);
    if let Some(loaded) = model_assets.loaded_map.as_deref() {
        world
            .assets
            .sync_prefetched_gamemodels(&loaded.prefetched_gamemodels);
    }
    world.assets.sync_texture_epoch(texture_epoch);
    let pool_ctx = PoolContext {
        map_ptr,
        vfs_id,
        texture_epoch,
        preset,
    };
    for stale in scratch.rig_pool.sync_context(pool_ctx) {
        commands.entity(stale).try_despawn();
    }
    let now_secs = char_rigs.time.as_deref().map_or_else(
        || f64::from(frame.cg_time_ms) * 0.001,
        Time::elapsed_secs_f64,
    );
    let model_overrides = model_assets
        .render_cvars
        .as_deref()
        .is_none_or(|c| c.model_overrides);
    let mut overrides_despawned = false;
    if world.assets.sync_model_overrides(model_overrides) {
        // Despawn live static props so they immediately respawn with or without `.glb` overrides
        // (#36).
        world.spawned.retain(|_, (entity, visual)| {
            let static_prop = matches!(
                visual,
                LiveVisual::Model {
                    animated: false,
                    ..
                } | LiveVisual::Missile { path: Some(_), .. }
                    | LiveVisual::OnStand { .. }
                    | LiveVisual::Cabinet { .. }
            );
            if static_prop {
                commands.entity(*entity).try_despawn();
                overrides_despawned = true;
                false
            } else {
                true
            }
        });
    }
    let mut ctx = model_assets
        .assets
        .ctx(vfs.as_deref(), Some(&mut *model_assets.material_cache));
    let bsp = model_assets
        .loaded_map
        .as_ref()
        .and_then(|m| m.bsp.as_deref());
    let interp_slice = session.cgame.interpolated_entities();
    scratch.interpolated.clear();
    for (idx, e) in interp_slice.iter().enumerate() {
        scratch.interpolated.insert(e.number, idx);
    }
    let ps = session.cgame.prediction.predicted_player_state();
    let legacy = session.cgame.state.game_profile.is_legacy();
    let viewed = session.cgame.state.players.get(&ps.client_num);
    let local_info = session.cgame.state.players.get(&frame.local_client_num);
    let local_team =
        local_info.map_or_else(|| i32::from(ps.persistant[PERS_TEAM]), |p| p.team as i32);
    let third_person = frame_third_person(&frame.output.render);
    let view = FrameView {
        session: &session,
        ps,
        cg_time_ms: frame.cg_time_ms,
        legacy,
        vfs: ctx.vfs,
        bsp,
        arty: arty.as_deref(),
        mine_viewer: LandmineViewer {
            team: viewed.map_or_else(|| i32::from(ps.persistant[PERS_TEAM]), |p| p.team as i32),
            battle_sense: viewed.map_or(0, |p| p.skill_levels[SkillCategory::BattleSense as usize]),
            shoutcaster: session
                .cgame
                .state
                .cast
                .shoutcasters
                .contains(&frame.local_client_num),
            spectator_hidden: legacy && local_team == CgTeam::Spectator as i32,
        },
        draw_airstrike_planes: model_assets
            .cvars
            .as_deref()
            .and_then(|c| c.0.get_i32("cg_drawAirstrikePlanes"))
            .is_none_or(|v| v != 0),
        muzzle_flash: model_assets
            .cvars
            .as_deref()
            .and_then(|c| c.0.get_i32("cg_muzzleFlash"))
            .unwrap_or(1),
        third_person,
    };
    let dynamic_lights = model_assets
        .render_cvars
        .as_deref()
        .is_none_or(|c| c.dynamic_lights);
    let mut spotlight_lights = 0usize;
    scratch.seen.clear();
    scratch.brush_poses.clear();
    scratch.construction_brushes.clear();
    scratch.dynamite.clear();
    scratch.seen_riflenades.clear();

    // `CS_TAGCONNECTS` attachments (`attachtotag`): place riders on their parent's tag.
    scratch.syncs.clear();
    scratch.attached.clear();
    for (idx, ev) in frame.output.render.iter().enumerate() {
        if let CGameRenderEvent::EntitySync { entity_num, .. } = ev {
            scratch.syncs.insert(*entity_num, idx);
        }
    }
    let camera_angles = frame
        .output
        .render
        .iter()
        .rev()
        .find_map(|ev| match ev {
            CGameRenderEvent::CameraUpdate { angles_deg, .. } => Some(*angles_deg),
            _ => None,
        })
        .unwrap_or(ps.viewangles);
    let mounted_camera_tag = {
        let tag_ctx = TagAttachCtx {
            render: &frame.output.render,
            session: &session,
            interp: interp_slice,
            interp_index: &scratch.interpolated,
            syncs: &scratch.syncs,
            vfs: ctx.vfs,
            frames: &world.model_frames,
        };
        for e in interp_slice {
            if e.e_flags & EF_TAGCONNECT != 0
                && session.cgame.state.tag_parents.contains_key(&e.number)
            {
                let pose = resolve_tag_attachment(
                    &tag_ctx,
                    &mut world.assets,
                    &mut scratch.attached,
                    e.number,
                    0,
                );
                scratch.attached.insert(e.number, pose);
            }
        }
        collect_tank_bits(
            &tag_ctx,
            &mut world.assets,
            &mut scratch.attached,
            (ps.client_num, ps.e_flags, ps.viewangles),
            &mut scratch.tank_bits,
        );
        (!third_person && (ps.e_flags & EF_MOUNTEDTANK != 0))
            .then(|| {
                resolve_mounted_tank_tag_origin(
                    &tag_ctx,
                    &mut world.assets,
                    &mut scratch.attached,
                    ps.client_num,
                    camera_angles,
                )
            })
            .flatten()
    };
    sync_tank_bits(
        &mut commands,
        world,
        &mut weapons,
        &mut ctx,
        &mut transforms,
        &scratch.tank_bits,
        (ps.client_num, third_person),
    );
    // ET:Legacy `CG_CalcViewValues` (`cg_view.c:1435`): lock first-person `EF_MOUNTEDTANK` cameras
    // directly onto the rendered tank's `mountedMG42Player.origin` (`tag_player` ->
    // `mg42nestbase.md3` -> `mg42nest.md3`) so the view and mounted tank MG viewmodel sit at the
    // cupola height and never drift or jitter relative to the tank / turret underneath.
    if let Some(tag_origin) = mounted_camera_tag {
        let delta = tag_origin - session.cgame.latest_view_base_origin();
        if delta != glam::Vec3::ZERO && delta.is_finite() && delta.length_squared() < 128.0 * 128.0
        {
            for ev in frame.output.render.iter_mut().rev() {
                if let CGameRenderEvent::CameraUpdate { origin, .. } = ev {
                    *origin += delta;
                    break;
                }
            }
        }
    }

    for ev in &frame.output.render {
        let CGameRenderEvent::EntitySync {
            entity_num,
            origin,
            angles_deg,
            inline_model,
            model_path,
            weapon,
            e_type,
        } = ev
        else {
            continue;
        };
        let is_local = *entity_num == frame.local_client_num || *entity_num == ps.client_num;
        if is_local && !third_person {
            continue;
        }
        // Riders of a `CS_TAGCONNECTS` parent tag use the resolved pose, or are not drawn.
        let attached = scratch.attached.get(entity_num).copied();
        let (origin, angles_deg) = match &attached {
            Some(Some((origin, angles))) => (*origin, *angles),
            Some(None) => continue,
            None => (*origin, *angles_deg),
        };
        let ent = scratch
            .interpolated
            .get(*entity_num)
            .map(|i| &interp_slice[i]);
        let mut e = SyncedEntity {
            num: *entity_num,
            e_type: *e_type,
            origin,
            angles_deg,
            translation: Vec3::ZERO,
            ent,
            state: ent.map(|e| &e.state),
            e_flags: ent.map_or(0, |e| e.e_flags),
            is_local,
        };
        let body_flags = if e.predicted() { ps.e_flags } else { e.e_flags };
        // `CG_Player`: stationary MG42 / AA gunners are drawn clamped behind their gun.
        if e.e_type == ET_PLAYER {
            e.origin = mounted_gunner_origin(e.num, body_flags, origin, angles_deg, interp_slice);
        }
        e.translation = et_to_bevy_pos(e.origin);
        let state = e.state;
        let kind = match entity_visual_kind(e.e_type) {
            // Vanilla 2.60b numbers `ET_EVENTS` at `61`.
            EntityVisualKind::AirstrikePlane if !legacy => EntityVisualKind::Hidden,
            kind => kind,
        };
        let under_construction = state.is_some_and(|s| s.powerups == STATE_UNDERCONSTRUCTION);

        // Inline brush models (`cgs.inlineDrawModel`): movers, explosives, constructibles. Like
        // `CG_Mover` / `CG_Explosive` / `CG_Constructible`, brushes ignore `EF_NODRAW` (the game
        // only sets it on items).
        let brush_pose =
            Transform::from_translation(e.translation).with_rotation(model_rotation(angles_deg));
        if kind == EntityVisualKind::Constructible {
            // `CG_Constructible`: the built stage (`modelindex`) is drawn as is; the next stage
            // (`modelindex2`) wears `genericConstructionShader` while `STATE_UNDERCONSTRUCTION`.
            for (index, blueprint) in state.into_iter().flat_map(constructible_stages).flatten() {
                let pose = (index, e.num, brush_pose);
                if blueprint {
                    scratch.construction_brushes.push(pose);
                } else {
                    scratch.brush_poses.push(pose);
                }
            }
            continue;
        }
        // `CG_Mover` / `CG_Explosive` / `CG_General`: resolve the single render model once so
        // ordinary movers and breakables draw either their visible secondary external model OR
        // their inline BSP brush, never both at once (#382).
        let resolved_model = if kind == EntityVisualKind::Model {
            match resolve_entity_render_model(
                &session,
                e.e_type,
                state,
                *inline_model,
                model_path.as_deref(),
                |p| external_model_available(&mut world.assets, &mut weapons, ctx.vfs, p),
            ) {
                EntityRenderModel::InlineBrush(index) => {
                    let pose = (index, e.num, brush_pose);
                    if under_construction && matches!(e.e_type, ET_MOVER | ET_ALARMBOX) {
                        // `CG_Mover`: the whole entity is drawn with the construction shader.
                        scratch.construction_brushes.push(pose);
                    } else {
                        scratch.brush_poses.push(pose);
                    }
                    continue;
                }
                EntityRenderModel::External(path) => Some(path),
                EntityRenderModel::None => continue,
            }
        } else {
            None
        };
        // `CG_Item` / `CG_Player`: "if set to invisible, skip".
        if e.e_flags & EF_NODRAW != 0 {
            continue;
        }

        let mut x = VisualExtras::default();
        let mut weapon_assets = None;
        let resolved = match kind {
            // Flame chunks and smoker columns are drawn by `vfx::entity_fx` (#287 / #288).
            EntityVisualKind::Hidden
            | EntityVisualKind::Constructible
            | EntityVisualKind::FlamethrowerChunk
            | EntityVisualKind::Smoke => None,
            EntityVisualKind::Character => character_visual(&view, &e, &mut x),
            EntityVisualKind::Item => item_visual(
                &view,
                &e,
                &mut weapons,
                &mut weapon_assets,
                &mut world.item_spin_angles,
                &mut x,
            ),
            EntityVisualKind::Missile => missile_visual(
                &view,
                &e,
                weapon.map_or_else(|| ent.map_or(0, |e| e.weapon), |w| w as i32),
                &mut weapons,
                &mut weapon_assets,
                (&mut scratch.seen_riflenades, &mut world.rifle_grenade_dirs),
                &mut x,
            ),
            EntityVisualKind::Cabinet(health) => {
                let stock =
                    state.map_or(0, |s| cabinet_stock_count(s.on_fire_start, s.on_fire_end)) as u8;
                Some((
                    LiveVisualRef::Cabinet { health, stock },
                    model_rotation(angles_deg),
                ))
            }
            EntityVisualKind::AirstrikePlane => {
                airstrike_visual(&view, &e, &mut world.airstrike_planes, &mut x)
            }
            EntityVisualKind::Model => resolved_model.map(|path| {
                // `CG_Mover` / `CG_General` under construction: `customShader` on the model.
                let shader = (under_construction
                    && matches!(
                        e.e_type,
                        ET_MOVER
                            | ET_ALARMBOX
                            | ET_CONSTRUCTIBLE_MARKER
                            | ET_GENERAL
                            | ET_GAMEMODEL
                            | ET_MG42_BARREL
                            | ET_AAGUN
                    ))
                .then_some(CONSTRUCTION_SHADER);
                model_visual(&view, &e, path, shader, &mut x)
            }),
            EntityVisualKind::Beam => beam_visual(&view, &e, &mut x),
            EntityVisualKind::Spotlight => {
                let emit_light = dynamic_lights && spotlight_lights < MAX_DYNAMIC_SPOTLIGHTS;
                if emit_light {
                    spotlight_lights += 1;
                }
                Some(spotlight_visual(&e, emit_light))
            }
            EntityVisualKind::Corona => Some(corona_visual(&e, &mut x)),
        };
        let Some((mut visual, rotation)) = resolved else {
            continue;
        };
        let effective_anim = x
            .frame_anim
            .unwrap_or_else(|| FrameAnim::Fixed(state.map_or(0, |s| s.frame)));
        if let LiveVisualRef::Model { animated, .. } = &mut visual {
            *animated = !matches!(effective_anim, FrameAnim::Fixed(0));
        }
        let transform = Transform::from_translation(x.translation.unwrap_or(e.translation))
            .with_rotation(rotation)
            .with_scale(x.scale);
        scratch.seen.insert(e.num);

        // PVS box of the entity (#214): beams and spotlight cones reach far beyond it.
        // Tag-attached riders (e.g. players manning a tank) also inherit their parent's PVS
        // clusters so they stay visible whenever the parent vehicle is visible (#318).
        // Bent artillery shells start far outside the map: never PVS-cull them.
        let long_range = matches!(kind, EntityVisualKind::Beam | EntityVisualKind::Spotlight)
            || x.bent_shell.is_some();
        let pvs_bounds = (!long_range).then(|| {
            state.map_or((glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0)), |s| {
                unpack_entity_bbox(s, bsp)
            })
        });
        let parent_pvs_box = attached
            .is_some()
            .then(|| session.cgame.state.tag_parents.get(&e.num).copied())
            .flatten()
            .and_then(|parent| {
                let p_origin = scratch
                    .attached
                    .get(&parent)
                    .copied()
                    .flatten()
                    .map(|(o, _)| o)
                    .or_else(|| {
                        scratch
                            .syncs
                            .get(parent)
                            .and_then(|idx| match &frame.output.render[idx] {
                                CGameRenderEvent::EntitySync { origin, .. } => Some(*origin),
                                _ => None,
                            })
                    })?;
                let p_bounds = scratch
                    .interpolated
                    .get(parent)
                    .map(|i| unpack_entity_bbox(&interp_slice[i].state, bsp))
                    .unwrap_or((glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0)));
                Some((p_origin, p_bounds))
            });
        let mut needs_spawn = true;
        if let Some((entity, existing)) = world.spawned.get(&e.num) {
            if existing.matches(&visual) {
                if let Ok((mut t, mut pvs)) = transforms.get_mut(*entity) {
                    t.set_if_neq(transform);
                    if let (Some(bsp), Some((mins, maxs))) = (bsp, pvs_bounds) {
                        refresh_live_pvs(
                            bsp,
                            &mut world.pvs_anchors,
                            e.num,
                            e.origin,
                            (mins, maxs),
                            parent_pvs_box,
                            &mut pvs,
                        );
                    }
                }
                needs_spawn = false;
            } else if let Some((old_entity, old_visual)) = world.spawned.remove(&e.num) {
                if matches!(old_visual, LiveVisual::Character { .. }) {
                    hide_live_character_entity(
                        &mut commands,
                        &mut char_rigs.visibilities,
                        old_entity,
                    );
                    scratch.rig_pool.push_pending_pool(old_entity, old_visual);
                } else {
                    commands.entity(old_entity).try_despawn();
                }
            }
        } else if let Some(grace) = scratch.rig_pool.take_grace(e.num) {
            if grace.visual.matches(&visual) {
                // Entity flickered out and returned within `PVS_DESPAWN_GRACE_SECS`: re-show the
                // existing character rig in O(1) without rebuilding meshes or child entities (#93).
                world.pvs_anchors.insert(e.num, e.origin);
                let pvs = match (bsp, pvs_bounds) {
                    (Some(bsp), Some(bounds)) => {
                        live_pvs_with_parent(bsp, e.origin, bounds, parent_pvs_box)
                    }
                    _ => PvsCluster::from_clusters(Vec::new()),
                };
                show_live_character_entity(
                    &mut commands,
                    &mut char_rigs.visibilities,
                    grace.entity,
                );
                if let Ok((mut t, mut pvs_c)) = transforms.get_mut(grace.entity) {
                    t.set_if_neq(transform);
                    *pvs_c = pvs;
                } else {
                    commands.entity(grace.entity).insert((transform, pvs));
                }
                world.spawned.insert(e.num, (grace.entity, grace.visual));
                needs_spawn = false;
            } else {
                scratch
                    .rig_pool
                    .push_pending_pool(grace.entity, grace.visual);
            }
        }
        if needs_spawn {
            let owned_visual = visual.into_owned();
            world.pvs_anchors.insert(e.num, e.origin);
            let pvs = match (bsp, pvs_bounds) {
                (Some(bsp), Some(bounds)) => {
                    live_pvs_with_parent(bsp, e.origin, bounds, parent_pvs_box)
                }
                _ => PvsCluster::from_clusters(Vec::new()),
            };
            let reused = match &owned_visual {
                LiveVisual::Character {
                    path,
                    rank,
                    undressed,
                } => try_rearm_pooled_character(
                    &mut commands,
                    &mut scratch.rig_pool,
                    &mut char_rigs,
                    &mut transforms,
                    path,
                    *rank,
                    *undressed,
                    e.num,
                    transform,
                    pvs.clone(),
                ),
                _ => None,
            };
            let entity = if let Some(pooled) = reused {
                debug!(
                    entity_num = e.num,
                    e_type = e.e_type,
                    visual = ?owned_visual,
                    "re-armed pooled character rig"
                );
                pooled
            } else {
                // Projectiles, landmines and pickups are too small for the shadow cascades (#213).
                let shadow_caster =
                    !matches!(kind, EntityVisualKind::Missile | EntityVisualKind::Item);
                let entity = spawn_visual(
                    &mut commands,
                    &mut world.assets,
                    &mut ctx,
                    &mut characters,
                    &mut weapons,
                    &owned_visual,
                    e.num,
                    transform,
                    pvs,
                    shadow_caster,
                );
                debug!(
                    entity_num = e.num,
                    e_type = e.e_type,
                    visual = ?owned_visual,
                    "spawned live entity"
                );
                entity
            };
            world.spawned.insert(e.num, (entity, owned_visual));
        }
        let spawned = world.spawned.get(&e.num);
        if let Some(alpha) = x.fade
            && let Some((entity, _)) = spawned
        {
            commands.entity(*entity).insert(ModelFade(alpha));
        }
        match spawned {
            // Networked animation state for the character rig (inserted on spawn, so it is
            // available from the next frame).
            Some((entity, LiveVisual::Character { .. })) => {
                if let Ok(mut anim) = char_rigs.anim_states.get_mut(*entity) {
                    let team = x.character_team.unwrap_or_default();
                    update_character_anim(&mut anim, &view, &e, team);
                }
            }
            // Update animated `.mds` skeletal entity frames in place when `state.frame`
            // advances, reusing the instance's pose and vertex scratch (#205). Hidden
            // (PVS-culled or otherwise invisible) instances keep their old frame and catch up
            // once visible.
            Some((entity, LiveVisual::MdsModel(_))) => {
                if let Some(s) = state
                    && let Ok((mut inst, visible)) = instances.mds.get_mut(*entity)
                    && visible.get()
                {
                    let target_frame =
                        (s.frame.max(0) as usize).min(inst.model.frames.len().saturating_sub(1));
                    if target_frame != inst.last_frame && inst.skin_frame(target_frame, ctx.meshes)
                    {
                        inst.last_frame = target_frame;
                    }
                }
            }
            // Animated `.md3` / `.mdc` vertex models (#275): `s.frame`, `torsoAnim` loops,
            // propellers and mine flags. Hidden instances keep their pose until visible again.
            Some((entity, LiveVisual::Model { .. })) => {
                if let Ok((mut inst, visible)) = instances.vertex.get_mut(*entity) {
                    if visible.get() {
                        let drawn = inst.animate(effective_anim, frame.cg_time_ms, ctx.meshes);
                        scratch.model_frames.insert(e.num, drawn);
                    } else if let Some(last) = world.model_frames.get(&e.num) {
                        scratch.model_frames.insert(e.num, *last);
                    }
                }
            }
            _ => {}
        }
        if let Some(effect1_time) = x.dynamite {
            scratch.dynamite.push((e.num, e.origin, effect1_time));
        }
        sync_mounted_flash(
            &mut commands,
            world,
            &mut weapons,
            &mut ctx,
            &frame.output,
            &scratch.tank_bits,
            &view,
            &e,
            body_flags,
        );
    }
    if !world.model_frames.is_empty() || !scratch.model_frames.is_empty() {
        std::mem::swap(&mut world.model_frames, &mut scratch.model_frames);
        scratch.model_frames.clear();
    }

    scratch.missing_entities.clear();
    for &num in world.spawned.keys() {
        if !scratch.seen.contains(num) {
            scratch.missing_entities.push(num);
        }
    }
    let despawned_any = !scratch.missing_entities.is_empty() || overrides_despawned;
    for num in scratch.missing_entities.drain(..) {
        let Some((entity, visual)) = world.spawned.remove(&num) else {
            continue;
        };
        if matches!(visual, LiveVisual::Character { .. }) {
            // Delay despawning character rigs for `PVS_DESPAWN_GRACE_SECS` (hiding them via
            // `Visibility::Hidden` + `PvsCullByLayers`) so PVS/snapshot flicker re-shows the
            // existing rig in O(1) (#93).
            hide_live_character_entity(&mut commands, &mut char_rigs.visibilities, entity);
            let replaced = scratch
                .rig_pool
                .hide_for_grace(num, entity, visual, now_secs);
            if let Some(replaced) = replaced {
                commands.entity(replaced).try_despawn();
            }
            continue;
        }
        // A plane the server freed (gone from the snapshot, not merely undrawn) flies on.
        match world.airstrike_planes.remove(&num) {
            Some(flight)
                if view.draw_airstrike_planes && !scratch.interpolated.contains_key(&num) =>
            {
                world
                    .airstrike_flyouts
                    .push(AirstrikeFlyout { entity, flight });
            }
            _ => commands.entity(entity).try_despawn(),
        }
    }
    scratch.expired_rigs.clear();
    scratch
        .rig_pool
        .collect_expired_grace(now_secs, &mut scratch.expired_rigs);
    scratch
        .rig_pool
        .drain_pending_into(&mut scratch.expired_rigs);
    for (entity, visual) in scratch.expired_rigs.drain(..) {
        park_or_despawn_character_rig(
            &mut commands,
            &mut scratch.rig_pool,
            &mut char_rigs,
            &mut transforms,
            entity,
            visual,
        );
    }
    if despawned_any {
        let spawned = &world.spawned;
        if !world.airstrike_planes.is_empty() {
            world
                .airstrike_planes
                .retain(|num, _| spawned.contains_key(num));
        }
        if !world.pvs_anchors.is_empty() {
            world.pvs_anchors.retain(|num, _| spawned.contains_key(num));
        }
        if !world.item_spin_angles.is_empty() {
            world
                .item_spin_angles
                .retain(|num, _| spawned.contains_key(num));
        }
        if !world.mounted_flashes.is_empty() {
            world.mounted_flashes.retain(|num, state| {
                let keep = spawned.contains_key(num);
                if !keep {
                    commands.entity(state.node).try_despawn();
                }
                keep
            });
        }
    }
    if !world.rifle_grenade_dirs.is_empty() {
        world
            .rifle_grenade_dirs
            .retain(|num, _| scratch.seen_riflenades.contains(num));
    }
    fly_out_airstrike_planes(
        &mut commands,
        &mut world.airstrike_flyouts,
        &mut transforms,
        &mut instances.vertex,
        ctx.meshes,
        frame.cg_time_ms,
        view.draw_airstrike_planes,
    );

    // Scripted `CS_DLIGHTS` light styles are gated by `r_dynamiclight`, while dynamite fuse glow
    // (`CG_DynamiteTrail`, `REF_FORCE_DLIGHT`) is always emitted even under `r_dynamiclight 0`
    // (#396).
    collect_frame_lights(
        &frame.output.render,
        &scratch.dynamite,
        &mut world.dynamite_seen,
        frame.cg_time_ms,
        dynamic_lights,
        &mut scratch.lights,
    );
    sync_scripted_dlights(
        &mut commands,
        &scratch.lights,
        ps.origin,
        &mut world.dlights,
        &mut dlights,
        &mut scratch.lit,
    );

    // Synthetic offline `--scene` frames (#43) only inject scene entities (`[[entity]]`) and
    // leave the map's BSP-placed inline brush models visible in their default offline poses.
    if !frame.synthetic {
        place_brush_entities(
            &mut commands,
            &mut ctx,
            model_assets.loaded_map.as_deref(),
            world,
            (
                &mut scratch.brush_poses,
                &mut scratch.placed_brush_poses,
                &scratch.construction_brushes,
            ),
            &mut brushes,
        );
    }
}

/// Hides a character root while in PVS grace or the rig pool and inserts [`PvsCullByLayers`] so
/// `pvs_visibility_system` cannot unhide it on cluster transitions (#93).
fn hide_live_character_entity(
    commands: &mut Commands,
    visibilities: &mut Query<&mut Visibility, With<LiveEntity>>,
    entity: Entity,
) {
    if let Ok(mut vis) = visibilities.get_mut(entity) {
        vis.set_if_neq(Visibility::Hidden);
    } else {
        commands.entity(entity).insert(Visibility::Hidden);
    }
    commands.entity(entity).insert(PvsCullByLayers);
}

/// Restores a character root's visibility when re-entering from PVS grace or the rig pool (#93).
fn show_live_character_entity(
    commands: &mut Commands,
    visibilities: &mut Query<&mut Visibility, With<LiveEntity>>,
    entity: Entity,
) {
    if let Ok(mut vis) = visibilities.get_mut(entity) {
        vis.set_if_neq(Visibility::Inherited);
    } else {
        commands.entity(entity).insert(Visibility::Inherited);
    }
    commands.entity(entity).remove::<PvsCullByLayers>();
}

/// Re-arms a hidden pooled character rig matching `(path, rank, undressed)` in O(1), resetting
/// its animation state, rig cadence/pose keys, transform, PVS cluster, and entity number (#93).
#[allow(clippy::too_many_arguments)]
fn try_rearm_pooled_character(
    commands: &mut Commands,
    rig_pool: &mut CharacterRigPool,
    char_rigs: &mut LiveCharacterRigQueries<'_, '_>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    path: &str,
    rank: u8,
    undressed: bool,
    entity_num: i32,
    transform: Transform,
    pvs: PvsCluster,
) -> Option<Entity> {
    while let Some(pooled) = rig_pool.pop_pooled(path, rank, undressed) {
        let Ok(mut anim) = char_rigs.anim_states.get_mut(pooled) else {
            commands.entity(pooled).try_despawn();
            continue;
        };
        *anim = CharacterAnimState::new(path, entity_num);
        if let Ok(mut rig) = char_rigs.rigs.get_mut(pooled) {
            rig.reset_for_rearm();
        }
        show_live_character_entity(commands, &mut char_rigs.visibilities, pooled);
        if let Ok((mut t, mut pvs_c)) = transforms.get_mut(pooled) {
            *t = transform;
            *pvs_c = pvs;
        } else {
            commands.entity(pooled).insert((transform, pvs));
        }
        commands
            .entity(pooled)
            .insert(LiveEntity { entity_num })
            .remove::<ModelFade>();
        return Some(pooled);
    }
    None
}

/// Parks an expired or mismatched skeletal character rig into the bounded per-`.char` pool (or
/// despawns it when the bucket is full or the entity was a non-skeletal fallback capsule, #93).
fn park_or_despawn_character_rig(
    commands: &mut Commands,
    rig_pool: &mut CharacterRigPool,
    char_rigs: &mut LiveCharacterRigQueries<'_, '_>,
    transforms: &mut Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    entity: Entity,
    visual: LiveVisual,
) {
    let LiveVisual::Character {
        path,
        rank,
        undressed,
    } = visual
    else {
        commands.entity(entity).try_despawn();
        return;
    };
    let Ok(mut anim) = char_rigs.anim_states.get_mut(entity) else {
        commands.entity(entity).try_despawn();
        return;
    };
    let Ok(mut rig) = char_rigs.rigs.get_mut(entity) else {
        commands.entity(entity).try_despawn();
        return;
    };
    let key = RigPoolKey {
        path: path.clone(),
        rank,
        undressed,
    };
    if !rig_pool.try_park_in_pool(entity, key) {
        commands.entity(entity).try_despawn();
        return;
    }
    // Disarm the pooled rig so held-weapon cleanup despawns old holders (`weapon = 0`),
    // gib/hat queries ignore it (`client_num = POOLED_CLIENT_NUM`, parked far off-map),
    // and PVS cannot unhide it (`Visibility::Hidden` + `PvsCullByLayers`).
    *anim = CharacterAnimState::new(&path, POOLED_CLIENT_NUM);
    rig.reset_for_rearm();
    hide_live_character_entity(commands, &mut char_rigs.visibilities, entity);
    let parked_tf = Transform::from_translation(Vec3::new(0.0, -100_000.0, 0.0));
    if let Ok((mut t, mut pvs)) = transforms.get_mut(entity) {
        *t = parked_tf;
        *pvs = PvsCluster::from_clusters(Vec::new());
    }
    commands
        .entity(entity)
        .insert(LiveEntity {
            entity_num: POOLED_CLIENT_NUM,
        })
        .remove::<ModelFade>();
}

/// Despawns everything [`LiveWorld`] spawned (plus any PVS-grace or pooled character rigs) and
/// re-shows the BSP-placed brushes once the cgame stops (disconnect, map change).
fn despawn_live_world(
    commands: &mut Commands,
    world: &mut LiveWorld,
    brushes: &mut LiveBrushQueries<'_, '_>,
    rig_pool: &mut CharacterRigPool,
) {
    for (_, (entity, _)) in world.spawned.drain() {
        commands.entity(entity).try_despawn();
    }
    for entity in rig_pool.drain_all() {
        commands.entity(entity).try_despawn();
    }
    world.pvs_anchors.clear();
    for (_, entity) in world.dlights.drain() {
        commands.entity(entity).try_despawn();
    }
    for (_, _, mut vis) in &mut brushes.placed {
        vis.set_if_neq(Visibility::Inherited);
    }
    for (_, parts) in world.brush_instances.drain() {
        for part in parts {
            commands.entity(part).try_despawn();
        }
    }
    for (_, overlay) in world.construction_brushes.drain() {
        commands.entity(overlay).try_despawn();
    }
    world.placed_brushes.clear();
    world.placed_brushes_map = None;
    world.model_frames.clear();
    world.dynamite_seen.clear();
    world.rifle_grenade_dirs.clear();
    world.item_spin_angles.clear();
    world.mounted_flashes.clear();
    for (_, bits) in world.tank_bits.drain() {
        for node in [bits.base, bits.upper, bits.gun] {
            commands.entity(node).try_despawn();
        }
    }
    world.airstrike_planes.clear();
    for flyout in world.airstrike_flyouts.drain(..) {
        commands.entity(flyout.entity).try_despawn();
    }
    world.assets.sync_map(None);
    world.was_active = false;
}

/// `CG_General` / `CG_Mover` / `CG_Explosive` / `CG_Trap` external model `path`.
fn model_visual<'a>(
    view: &FrameView<'a>,
    e: &SyncedEntity<'_>,
    path: &'a str,
    shader: Option<&'a str>,
    x: &mut VisualExtras,
) -> (LiveVisualRef<'a>, Quat) {
    let s = e.state;
    if let Some(s) = s
        && (e.e_type == ET_GAMEMODEL || (e.e_type == ET_MOVER && s.density & 1 != 0))
    {
        x.scale = entity_model_scale(s.angles2);
    }
    // Mounted guns track the viewed gunner's predicted view (`CG_General`,
    // `cg_ents.c:404-429`), including when spectating (`ps.client_num`, #399).
    let angles = mounted_barrel_render_angles(
        e.e_type,
        s.map_or(-1, |s| s.other_entity_num),
        e.angles_deg,
        view.ps.client_num,
        view.ps.viewlocked,
        view.ps.viewangles,
    );
    let visual = if is_mds_model_path(path) {
        LiveVisualRef::MdsModel(path)
    } else {
        // `CG_General`: `ET_GAMEMODEL` `customSkin = gameModelSkins[modelindex2]`.
        let skin = s
            .filter(|s| e.e_type == ET_GAMEMODEL && s.modelindex2 > 0)
            .and_then(|s| game_model_skin(view.session, s.modelindex2));
        // `CG_Explosive` always draws frame 0.
        x.frame_anim = Some(match s {
            Some(s) if e.e_type != ET_EXPLOSIVE => FrameAnim::for_entity(e.e_type, s),
            _ => FrameAnim::Fixed(0),
        });
        LiveVisualRef::Model {
            path,
            skin,
            shader,
            animated: false,
        }
    };
    (visual, model_rotation(angles))
}

#[cfg(test)]
mod pvs_pool_tests {
    use bevy::ecs::system::SystemState;

    use super::*;

    fn char_visual(path: &str, rank: u8, undressed: bool) -> LiveVisual {
        LiveVisual::Character {
            path: path.to_owned(),
            rank,
            undressed,
        }
    }

    #[test]
    fn pvs_grace_hides_and_reuses_rig_within_window_then_expires_to_bounded_pool() {
        let mut world = World::new();
        let e1 = world
            .spawn((
                LiveEntity { entity_num: 3 },
                Visibility::Inherited,
                PvsCluster::from_clusters(Vec::new()),
            ))
            .id();

        let mut pool = CharacterRigPool::default();
        let path = "characters/temperate/axis/soldier.char";
        let vis = char_visual(path, 2, false);

        // Hiding for PVS grace immediately hides visibility and guards against PVS un-hiding.
        {
            let mut state: SystemState<(Commands, Query<&mut Visibility, With<LiveEntity>>)> =
                SystemState::new(&mut world);
            let (mut commands, mut visibilities) = state.get_mut(&mut world).unwrap();
            hide_live_character_entity(&mut commands, &mut visibilities, e1);
            state.apply(&mut world);
        }
        assert_eq!(world.get::<Visibility>(e1), Some(&Visibility::Hidden));
        assert!(world.get::<PvsCullByLayers>(e1).is_some());

        assert!(pool.hide_for_grace(3, e1, vis.clone(), 10.0).is_none());

        // Within the 1.0 s grace window, the rig does not expire and PVS re-entry reclaims it.
        let mut expired = Vec::new();
        pool.collect_expired_grace(10.0 + PVS_DESPAWN_GRACE_SECS * 0.5, &mut expired);
        assert!(expired.is_empty());

        let reclaimed = pool
            .take_grace(3)
            .expect("re-entering within grace window must reclaim existing rig");
        assert_eq!(reclaimed.entity, e1);
        assert_eq!(reclaimed.visual, vis);

        {
            let mut state: SystemState<(Commands, Query<&mut Visibility, With<LiveEntity>>)> =
                SystemState::new(&mut world);
            let (mut commands, mut visibilities) = state.get_mut(&mut world).unwrap();
            show_live_character_entity(&mut commands, &mut visibilities, e1);
            state.apply(&mut world);
        }
        assert_eq!(world.get::<Visibility>(e1), Some(&Visibility::Inherited));
        assert!(world.get::<PvsCullByLayers>(e1).is_none());

        // Leaving again and exceeding PVS_DESPAWN_GRACE_SECS expires the rig into the bounded pool.
        assert!(pool.hide_for_grace(3, e1, vis, 12.0).is_none());
        pool.collect_expired_grace(12.0 + PVS_DESPAWN_GRACE_SECS, &mut expired);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, e1);

        let key = RigPoolKey {
            path: path.to_owned(),
            rank: 2,
            undressed: false,
        };
        assert!(pool.try_park_in_pool(e1, key.clone()));
        // Mismatched rank / undressed must not pop this rig.
        assert_eq!(pool.pop_pooled(path, 0, false), None);
        assert_eq!(pool.pop_pooled(path, 2, true), None);
        // Exact key pops the pooled rig in O(1).
        assert_eq!(pool.pop_pooled(path, 2, false), Some(e1));
        assert_eq!(pool.pop_pooled(path, 2, false), None);

        // Pool stays strictly bounded at MAX_POOLED_RIGS_PER_KEY per key.
        for _ in 0..MAX_POOLED_RIGS_PER_KEY {
            let e = world.spawn_empty().id();
            assert!(pool.try_park_in_pool(e, key.clone()));
        }
        let overflow = world.spawn_empty().id();
        assert!(!pool.try_park_in_pool(overflow, key));
    }

    #[test]
    fn rig_pool_drains_cleanly_on_map_reset_and_context_change() {
        let mut world = World::new();
        let e_grace = world.spawn_empty().id();
        let e_pending = world.spawn_empty().id();
        let e_pooled = world.spawn_empty().id();

        let path = "characters/temperate/allied/medic.char";
        let ctx_map_a = PoolContext {
            map_ptr: 0x1000,
            vfs_id: 0x2000,
            texture_epoch: 1,
            preset: VisualPreset::EtGold,
        };
        let ctx_map_b = PoolContext {
            map_ptr: 0x3000,
            ..ctx_map_a
        };

        let mut pool = CharacterRigPool::default();
        assert!(pool.sync_context(ctx_map_a).is_empty());
        pool.hide_for_grace(1, e_grace, char_visual(path, 0, false), 5.0);
        pool.push_pending_pool(e_pending, char_visual(path, 0, false));
        let pool_key = RigPoolKey {
            path: path.to_owned(),
            rank: 0,
            undressed: false,
        };
        assert!(pool.try_park_in_pool(e_pooled, pool_key));

        // Unchanged map/VFS/preset retains all rigs.
        assert!(pool.sync_context(ctx_map_a).is_empty());

        // Map change drains every grace-hidden, pending, and pooled rig so nothing leaks.
        let drained = pool.sync_context(ctx_map_b);
        assert_eq!(drained.len(), 3);
        assert!(drained.contains(&e_grace));
        assert!(drained.contains(&e_pending));
        assert!(drained.contains(&e_pooled));
        assert!(pool.take_grace(1).is_none());
        assert_eq!(pool.pop_pooled(path, 0, false), None);

        // Disconnect (`drain_all`) also clears everything cleanly.
        let e_after = world.spawn_empty().id();
        pool.hide_for_grace(4, e_after, char_visual(path, 1, true), 9.0);
        assert_eq!(pool.drain_all(), vec![e_after]);
        assert!(pool.drain_all().is_empty());
    }

    #[test]
    fn dense_entity_slot_tables_handle_native_range_overflow_and_generation_wrap() {
        let mut map = EntityIndexMap::default();
        let mut seen = EntitySeenSet::default();

        // Native 0..8192 entity numbers and out-of-range fallback numbers both round-trip.
        let cases = [(0, 10), (63, 20), (8191, 40), (-1, 50), (9000, 60)];
        for &(num, idx) in &cases {
            map.insert(num, idx);
            seen.insert(num);
        }
        for &(num, idx) in &cases {
            assert_eq!(map.get(num), Some(idx));
            assert!(map.contains_key(&num));
            assert!(seen.contains(num));
        }
        assert_eq!(map.get(500), None);
        assert!(!seen.contains(500));

        // O(1) generation clear invalidates all previous entries without re-allocating.
        map.clear();
        seen.clear();
        for &(num, _) in &cases {
            assert_eq!(map.get(num), None);
            assert!(!seen.contains(num));
        }

        // Generation wraparound (`u32::MAX` -> `0` -> `1`) zeroes dense stamps cleanly.
        map.insert(42, 7);
        seen.insert(42);
        map.generation = u32::MAX;
        seen.generation = u32::MAX;
        map.clear();
        seen.clear();
        assert_eq!(map.generation, 1);
        assert_eq!(seen.generation, 1);
        assert_eq!(map.get(42), None);
        assert!(!seen.contains(42));
        map.insert(42, 9);
        seen.insert(42);
        assert_eq!(map.get(42), Some(9));
        assert!(seen.contains(42));
    }
}
