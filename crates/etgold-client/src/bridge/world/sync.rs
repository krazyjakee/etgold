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
    ET_GAMEMODEL, ET_GENERAL, ET_MG42_BARREL, ET_MOVER, ET_PLAYER, EntityVisualKind, LiveEntity,
    LiveWorld, STATE_UNDERCONSTRUCTION, entity_visual_kind, model_rotation,
};
use crate::audio::ClearLoopingSoundsEvent;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster};
use crate::render::material::ModelMaterialCache;
use crate::render::model_fade::ModelFade;
use crate::render::models::Q3ModelAssetParams;
use crate::render::weapons::{EF_NODRAW, WeaponAssetCache};
use crate::render::{CharacterAnimState, CharacterCache, MapVfsResource, et_to_bevy_pos};
use crate::ui::CvarStore;
use crate::vfx::arty_flight::ArtyFlights;
use etgold_bsp::BspMap;
use etgold_cgame::InterpolatedEntity;
use etgold_net::EntityState;
use etgold_net::PlayerState;
use etgold_vfs::Vfs;

/// Reusable per-frame scratch buffers for [`sync_live_entities_system`].
#[derive(Default)]
pub struct LiveSyncScratch {
    interpolated: HashMap<i32, usize>,
    seen: HashSet<i32>,
    /// `(inline model index, entity number, pose)` of every brush drawn this frame.
    brush_poses: Vec<(usize, i32, Transform)>,
    /// Pose of the BSP-placed (pre-spawned) [`InlineBrushModel`] parts by model index.
    placed_brush_poses: HashMap<usize, Transform>,
    /// `EntitySync` index by entity number.
    syncs: HashMap<i32, usize>,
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
    mut anim_states: Query<&mut CharacterAnimState>,
    mut instances: LiveModelInstances,
    mut transforms: Query<(&mut Transform, &mut PvsCluster), With<LiveEntity>>,
    mut brushes: LiveBrushQueries<'_, '_>,
    mut dlights: ScriptedDlightQuery<'_, '_>,
    mut clear_loops: MessageWriter<ClearLoopingSoundsEvent>,
    (mut scratch, arty): (Local<LiveSyncScratch>, Option<Res<ArtyFlights>>),
) {
    let world = &mut *world;
    if !frame.active {
        if world.was_active {
            despawn_live_world(&mut commands, world, &mut brushes);
            // Release match-scoped GPU model/material caches on disconnect to menus (#372).
            weapons.sync_gpu_state(
                0,
                u64::from(model_assets.assets.textures.epoch()),
                model_assets.assets.settings.preset,
            );
            clear_loops.write(ClearLoopingSoundsEvent);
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
    let texture_epoch = u64::from(model_assets.assets.textures.epoch());
    weapons.sync_gpu_state(map_ptr, texture_epoch, model_assets.assets.settings.preset);
    world.assets.sync_map(map_bsp);
    world.assets.sync_texture_epoch(texture_epoch);
    let model_overrides = model_assets
        .render_cvars
        .as_deref()
        .is_none_or(|c| c.model_overrides);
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
                commands.entity(*entity).despawn();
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
    let scratch = &mut *scratch;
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
            .get(entity_num)
            .map(|&i| &interp_slice[i]);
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
                        scratch.syncs.get(&parent).and_then(|&idx| {
                            match &frame.output.render[idx] {
                                CGameRenderEvent::EntitySync { origin, .. } => Some(*origin),
                                _ => None,
                            }
                        })
                    })?;
                let p_bounds = scratch
                    .interpolated
                    .get(&parent)
                    .map(|&i| unpack_entity_bbox(&interp_slice[i].state, bsp))
                    .unwrap_or((glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0)));
                Some((p_origin, p_bounds))
            });
        let needs_spawn = match world.spawned.get(&e.num) {
            Some((entity, existing)) if existing.matches(&visual) => {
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
                false
            }
            Some((entity, _)) => {
                commands.entity(*entity).despawn();
                true
            }
            None => true,
        };
        if needs_spawn {
            let owned_visual = visual.into_owned();
            world.pvs_anchors.insert(e.num, e.origin);
            let pvs = match (bsp, pvs_bounds) {
                (Some(bsp), Some(bounds)) => {
                    live_pvs_with_parent(bsp, e.origin, bounds, parent_pvs_box)
                }
                _ => PvsCluster::from_clusters(Vec::new()),
            };
            // Projectiles, landmines and pickups are too small for the shadow cascades (#213).
            let shadow_caster = !matches!(kind, EntityVisualKind::Missile | EntityVisualKind::Item);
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
            debug!(entity_num = e.num, e_type = e.e_type, visual = ?owned_visual, "spawned live entity");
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
                if let Ok(mut anim) = anim_states.get_mut(*entity) {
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
    std::mem::swap(&mut world.model_frames, &mut scratch.model_frames);
    scratch.model_frames.clear();

    world.spawned.retain(|num, (entity, _)| {
        let keep = scratch.seen.contains(num);
        if !keep {
            // A plane the server freed (gone from the snapshot, not merely undrawn) flies on.
            match world.airstrike_planes.remove(num) {
                Some(flight)
                    if view.draw_airstrike_planes && !scratch.interpolated.contains_key(num) =>
                {
                    world.airstrike_flyouts.push(AirstrikeFlyout {
                        entity: *entity,
                        flight,
                    });
                }
                _ => commands.entity(*entity).despawn(),
            }
        }
        keep
    });
    let spawned = &world.spawned;
    world
        .airstrike_planes
        .retain(|num, _| spawned.contains_key(num));
    world.pvs_anchors.retain(|num, _| spawned.contains_key(num));
    world
        .item_spin_angles
        .retain(|num, _| spawned.contains_key(num));
    world
        .mounted_flashes
        .retain(|num, _| spawned.contains_key(num));
    world
        .rifle_grenade_dirs
        .retain(|num, _| scratch.seen_riflenades.contains(num));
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

/// Despawns everything [`LiveWorld`] spawned and re-shows the BSP-placed brushes once the
/// cgame stops (disconnect, map change).
fn despawn_live_world(
    commands: &mut Commands,
    world: &mut LiveWorld,
    brushes: &mut LiveBrushQueries<'_, '_>,
) {
    for (_, (entity, _)) in world.spawned.drain() {
        commands.entity(entity).despawn();
    }
    world.pvs_anchors.clear();
    for (_, entity) in world.dlights.drain() {
        commands.entity(entity).despawn();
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
