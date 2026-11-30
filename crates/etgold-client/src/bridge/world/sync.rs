//! Live entity reconciliation (`sync_live_entities_system`), live PVS cluster updates, and
//! inline BSP brush / construction-blueprint synchronization.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use etgold_bsp::BspMap;
use etgold_cgame::classes::SkillCategory;
use etgold_cgame::entity_const::{
    EF_MOUNTEDTANK, EF_NODRAW, EF_SPINNING, EF_TAGCONNECT, ET_AAGUN, ET_ALARMBOX, ET_BEAM_2,
    ET_CONSTRUCTIBLE_MARKER, ET_CORPSE, ET_EXPLOSIVE, ET_FLAMEBARREL, ET_GAMEMODEL, ET_GENERAL,
    ET_MG42_BARREL, ET_MOVER, PERS_TEAM, PW_OPS_DISGUISED, STAT_PLAYER_CLASS,
    STATE_UNDERCONSTRUCTION,
};
use etgold_cgame::objectives::MAX_CHARACTERS;
use etgold_cgame::{
    CGameModule, CGameRenderEvent, ItemType, Team as CgTeam, beam_endpoints_at, item_by_index_for,
};
use etgold_net::{ENTITYNUM_NONE, TrajectoryType};
use tracing::debug;

use super::anim::FrameAnim;
use super::classify::{
    CONSTRUCTION_SHADER, EntityRenderModel, EntityVisualKind, FLAMEBARREL_MODEL, LandmineLook,
    LandmineViewer, MINE_FLAG_FRAME_MS, MINE_FLAG_FRAMES, PROPELLER_FRAME_MS, PROPELLER_FRAMES,
    WP_DYNAMITE, WP_LANDMINE, airstrike_plane, beam_color_rgb, beam_shader_name,
    beam_tile_u_bucket, cabinet_stock_count, constructible_stages, corpse_character, cs_model_ref,
    custom_player_character, dropped_item_custom_shader, entity_model_scale, entity_visual_kind,
    external_model_available, frame_third_person, game_character, game_model_skin,
    held_weapon_skin_team, is_mds_model_path, landmine_look, mine_flag_slot, missile_team_skin,
    player_character, playerstate_powerup_bits, resolve_entity_render_model,
    resolve_item_presentation, unpack_packed_rgb,
};
use super::devtools::unpack_entity_bbox;
use super::lights_fade::{ScriptedDlightQuery, collect_frame_lights, sync_scripted_dlights};
use super::orientation::{
    MG42_MUZZLE_FLASH_MODEL, MountedFlashState, is_riflenade_weapon, mine_flag_rotation,
    missile_model_rotation, model_rotation, mounted_barrel_render_angles, mounted_flash_spec,
};
use super::spawn::{LiveVisual, LiveVisualRef, MAX_DYNAMIC_SPOTLIGHTS, spawn_visual};
use super::tags::{TagAttachCtx, resolve_mounted_tank_tag_origin, resolve_tag_attachment};
use super::{
    LiveBrushInstance, LiveBrushInstanceQuery, LiveBrushQueries, LiveEntity, LiveModelInstances,
    LiveSyncScratch, LiveWorld, WorldModelAssets,
};
use crate::audio::ClearLoopingSoundsEvent;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, PvsCluster, spawn_inline_model_part};
use crate::render::characters::LeanInput;
use crate::render::models::{
    Q3ModelAssetCtx, et_scale_to_bevy, model_material_q3, tag_model_deform_entity,
};
use crate::render::weapons::{
    MUZZLE_FLASH_TIME_MS, MuzzleAnchor, WeaponAssetCache, entity_fired_this_frame,
};
use crate::render::{CharacterAnimState, CharacterCache, MapVfsResource, et_to_bevy_pos};

/// Unions two [`PvsCluster`] sets: an empty set means "outside clustered BSP / always visible",
/// so unioning with it stays visible everywhere.
pub(super) fn merge_pvs_clusters(mut base: PvsCluster, extra: PvsCluster) -> PvsCluster {
    if base.clusters.is_empty() || extra.clusters.is_empty() {
        return PvsCluster::from_clusters(Vec::new());
    }
    base.clusters.extend(extra.clusters);
    base.clusters.sort_unstable();
    base.clusters.dedup();
    PvsCluster::from_clusters(base.clusters)
}

/// Padding (Quake units) of a live entity's PVS box: its clusters stay conservative while it
/// drifts up to [`LIVE_PVS_REFRESH_DIST`] from where they were computed.
const LIVE_PVS_PAD: f32 = 64.0;
/// Distance a live entity moves before its [`PvsCluster`] is recomputed.
const LIVE_PVS_REFRESH_DIST: f32 = 32.0;

/// PVS clusters of a live entity at ET `origin` with local `(mins, maxs)`, padded by
/// [`LIVE_PVS_PAD`]; outside the clustered world it stays visible from everywhere.
fn live_pvs_cluster(
    bsp: &BspMap,
    origin: glam::Vec3,
    (mins, maxs): (glam::Vec3, glam::Vec3),
) -> PvsCluster {
    let pad = glam::Vec3::splat(LIVE_PVS_PAD);
    PvsCluster::from_clusters(bsp.box_clusters(origin + mins - pad, origin + maxs + pad))
}

/// PVS clusters of a live entity, unioned with its `CS_TAGCONNECTS` parent's PVS clusters so a
/// rider (e.g. a player manning a tank) stays visible whenever its parent is visible.
fn live_pvs_with_parent(
    bsp: &BspMap,
    origin: glam::Vec3,
    bounds: (glam::Vec3, glam::Vec3),
    parent_box: Option<(glam::Vec3, (glam::Vec3, glam::Vec3))>,
) -> PvsCluster {
    let own = live_pvs_cluster(bsp, origin, bounds);
    match parent_box {
        Some((p_origin, p_bounds)) => {
            merge_pvs_clusters(own, live_pvs_cluster(bsp, p_origin, p_bounds))
        }
        None => own,
    }
}

/// Recomputes `pvs` in place once the entity moved [`LIVE_PVS_REFRESH_DIST`] from its anchor,
/// writing (and so flagging `Changed<PvsCluster>`) only when the clusters differ.
fn refresh_live_pvs(
    bsp: &BspMap,
    anchors: &mut HashMap<i32, glam::Vec3>,
    entity_num: i32,
    origin: glam::Vec3,
    bounds: (glam::Vec3, glam::Vec3),
    parent_box: Option<(glam::Vec3, (glam::Vec3, glam::Vec3))>,
    pvs: &mut Mut<PvsCluster>,
) {
    let anchor = anchors.entry(entity_num).or_insert(origin);
    if anchor.distance_squared(origin) <= LIVE_PVS_REFRESH_DIST * LIVE_PVS_REFRESH_DIST {
        return;
    }
    *anchor = origin;
    let next = live_pvs_with_parent(bsp, origin, bounds, parent_box);
    if pvs.clusters != next.clusters {
        **pvs = next;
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
    mut scratch: Local<LiveSyncScratch>,
) {
    let world = &mut *world;
    if !frame.active {
        if world.was_active {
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
            // Release match-scoped GPU model/material caches on disconnect to menus.
            world.assets.sync_map(None);
            weapons.sync_gpu_state(
                0,
                u64::from(model_assets.textures.epoch()),
                model_assets.settings.preset,
            );
            clear_loops.write(ClearLoopingSoundsEvent);
            world.was_active = false;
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
    let texture_epoch = u64::from(model_assets.textures.epoch());
    weapons.sync_gpu_state(map_ptr, texture_epoch, model_assets.settings.preset);
    world.assets.sync_map(map_bsp);
    world.assets.sync_texture_epoch(texture_epoch);
    let mut ctx = Q3ModelAssetCtx {
        meshes: &mut model_assets.meshes,
        materials: &mut model_assets.materials,
        q3_materials: &mut model_assets.q3_materials,
        material_animations: &mut model_assets.material_animations,
        images: &mut model_assets.images,
        textures: &mut model_assets.textures,
        vfs: vfs.as_ref().map(|r| &*r.vfs),
        shaders: vfs.as_ref().map(|r| &*r.shaders),
        settings: &model_assets.settings,
        material_cache: Some(&mut *model_assets.material_cache),
    };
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
    let mine_viewer = LandmineViewer {
        team: viewed.map_or_else(|| i32::from(ps.persistant[PERS_TEAM]), |p| p.team as i32),
        battle_sense: viewed.map_or(0, |p| p.skill_levels[SkillCategory::BattleSense as usize]),
        shoutcaster: session
            .cgame
            .state
            .cast
            .shoutcasters
            .contains(&frame.local_client_num),
        spectator_hidden: legacy && local_team == CgTeam::Spectator as i32,
    };
    let draw_airstrike_planes = model_assets
        .cvars
        .as_deref()
        .and_then(|c| c.0.get_i32("cg_drawAirstrikePlanes"))
        .is_none_or(|v| v != 0);
    let dynamic_lights = model_assets
        .render_cvars
        .as_deref()
        .is_none_or(|c| c.dynamic_lights);
    let mut spotlight_lights = 0usize;
    let third_person = frame_third_person(&frame.output.render);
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
            vfs: vfs.as_ref().map(|r| &*r.vfs),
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
        // The view body: the local client, or the followed player (`ps->clientNum`).
        let is_local = *entity_num == frame.local_client_num || *entity_num == ps.client_num;
        if is_local && !third_person {
            continue;
        }
        // Riders of a `CS_TAGCONNECTS` parent tag use the resolved pose, or are not drawn.
        let attached = scratch.attached.get(entity_num).copied();
        let (origin, angles_deg) = match &attached {
            Some(Some((origin, angles))) => (origin, angles),
            Some(None) => continue,
            None => (origin, angles_deg),
        };
        let ent = scratch
            .interpolated
            .get(entity_num)
            .map(|&i| &interp_slice[i]);
        let state = ent.map(|e| &e.state);
        let e_flags = ent.map_or(0, |e| e.e_flags);
        let translation = et_to_bevy_pos(*origin);
        let kind = match entity_visual_kind(*e_type) {
            // Vanilla 2.60b numbers `ET_EVENTS` at `61`.
            EntityVisualKind::AirstrikePlane if !legacy => EntityVisualKind::Hidden,
            kind => kind,
        };
        let under_construction = state.is_some_and(|s| s.powerups == STATE_UNDERCONSTRUCTION);

        // Inline brush models (`cgs.inlineDrawModel`): movers, explosives, constructibles. Like
        // `CG_Mover` / `CG_Explosive` / `CG_Constructible`, brushes ignore `EF_NODRAW` (the game
        // only sets it on items).
        let brush_pose =
            Transform::from_translation(translation).with_rotation(model_rotation(*angles_deg));
        if kind == EntityVisualKind::Constructible {
            // `CG_Constructible`: the built stage (`modelindex`) is drawn as is; the next stage
            // (`modelindex2`) wears `genericConstructionShader` while `STATE_UNDERCONSTRUCTION`.
            for (index, blueprint) in state.into_iter().flat_map(constructible_stages).flatten() {
                let pose = (index, *entity_num, brush_pose);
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
        // their inline BSP brush, never both at once.
        let resolved_model = if kind == EntityVisualKind::Model {
            match resolve_entity_render_model(
                &session,
                *e_type,
                state,
                *inline_model,
                model_path.as_deref(),
                |p| external_model_available(&mut world.assets, &mut weapons, ctx.vfs, p),
            ) {
                EntityRenderModel::InlineBrush(index) => {
                    let pose = (index, *entity_num, brush_pose);
                    if under_construction && matches!(*e_type, ET_MOVER | ET_ALARMBOX) {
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
        if e_flags & EF_NODRAW != 0 {
            continue;
        }
        // `CG_Mover` / `CG_General` under construction: `customShader` on the model.
        let model_shader = (under_construction
            && matches!(
                *e_type,
                ET_MOVER
                    | ET_ALARMBOX
                    | ET_CONSTRUCTIBLE_MARKER
                    | ET_GENERAL
                    | ET_GAMEMODEL
                    | ET_MG42_BARREL
                    | ET_AAGUN
            ))
        .then_some(CONSTRUCTION_SHADER);
        let mut frame_anim = None;

        let mut scale = Vec3::ONE;
        let mut pending_translation = None;
        let mut weapon_assets_holder = None;
        let mut character_team = None;
        let mut dynamite = None;
        let (mut visual, rotation) = match kind {
            // Flame chunks and smoker columns are drawn by `vfx::entity_fx`.
            EntityVisualKind::Hidden
            | EntityVisualKind::Constructible
            | EntityVisualKind::FlamethrowerChunk
            | EntityVisualKind::Smoke => continue,
            EntityVisualKind::Character => {
                let mut undressed = false;
                let (path, team, rank, powerups) = if *e_type == ET_CORPSE {
                    let s = state.map_or((0, 0), |s| (s.modelindex, s.modelindex2));
                    let team = if s.0 % 4 == CgTeam::Axis as i32 {
                        CgTeam::Axis
                    } else {
                        CgTeam::Allies
                    };
                    // `time2 == 1`: a Covert Ops took this corpse's uniform.
                    undressed = state.is_some_and(|s| s.time2 == 1);
                    // `BODY_CHARACTER` (`onFireStart`) indexes `CS_CHARACTERS`.
                    let custom = state
                        .filter(|s| (0..i32::from(MAX_CHARACTERS)).contains(&s.on_fire_start))
                        .and_then(|s| game_character(&session, s.on_fire_start));
                    let path = custom.or_else(|| corpse_character(s.0, s.1));
                    (path, team, 0, 0)
                } else if is_local {
                    let team = match ps.persistant[PERS_TEAM] {
                        1 => CgTeam::Axis,
                        2 => CgTeam::Allies,
                        _ => continue,
                    };
                    let class = ps.stats[STAT_PLAYER_CLASS].max(0) as usize;
                    // `CG_CharacterForPlayerstate`: the predicted disguise powerups.
                    let powerups = playerstate_powerup_bits(&ps.powerups);
                    let player = session.cgame.state.players.get(&ps.client_num);
                    let rank = player.map_or(0, |p| {
                        if powerups & (1 << PW_OPS_DISGUISED) != 0 {
                            p.disguised_rank
                        } else {
                            p.rank
                        }
                    });
                    let path = custom_player_character(&session, ps.client_num, powerups)
                        .or_else(|| player_character(team, class, powerups));
                    (path, team, rank, powerups)
                } else {
                    let player = session.cgame.state.players.get(entity_num);
                    let team = player.map_or(CgTeam::Free, |p| p.team);
                    if team == CgTeam::Spectator {
                        continue;
                    }
                    let class = player.map_or(0, |p| p.class as usize);
                    let powerups = state.map_or(0, |s| s.powerups);
                    let rank = player.map_or(0, |p| {
                        if powerups & (1 << PW_OPS_DISGUISED) != 0 {
                            p.disguised_rank
                        } else {
                            p.rank
                        }
                    });
                    let path = custom_player_character(&session, *entity_num, powerups)
                        .or_else(|| player_character(team, class, powerups));
                    (path, team, rank, powerups)
                };
                let held_weapon = if is_local && ent.is_none() {
                    ps.weapon
                } else {
                    ent.map_or(0, |e| e.weapon)
                };
                character_team = Some(held_weapon_skin_team(team, held_weapon, powerups));
                match path {
                    Some(path) => (
                        LiveVisualRef::Character {
                            path: Cow::Borrowed(path),
                            rank,
                            undressed,
                        },
                        Quat::IDENTITY,
                    ),
                    None => {
                        let yaw_only = glam::Vec3::new(0.0, angles_deg.y, 0.0);
                        (LiveVisualRef::Player(team), model_rotation(yaw_only))
                    }
                }
            }
            EntityVisualKind::Item => {
                let legacy = session.cgame.state.game_profile.is_legacy();
                let Some(item) = state.and_then(|s| item_by_index_for(s.modelindex, legacy)) else {
                    continue;
                };
                let model2 = state.and_then(|s| cs_model_ref(&session, s.modelindex2));
                let weapon_file = if item.item_type == ItemType::Weapon
                    && let Some(vfs) = ctx.vfs
                {
                    Some(
                        &weapon_assets_holder
                            .insert(weapons.weapon(vfs, item.weapon as i32))
                            .file,
                    )
                } else {
                    None
                };
                let ground_entity_num = state.map_or(ENTITYNUM_NONE, |s| s.ground_entity_num);
                let item_frame = state.map_or(0, |s| s.frame);
                let last_spin = (item.item_type == ItemType::Weapon && e_flags & EF_SPINNING != 0)
                    .then(|| world.item_spin_angles.entry(*entity_num).or_insert(None));
                let Some(pres) = resolve_item_presentation(
                    item.item_type,
                    item.model(),
                    model2,
                    weapon_file,
                    e_flags,
                    ground_entity_num,
                    item_frame,
                    *angles_deg,
                    frame.cg_time_ms,
                    last_spin,
                ) else {
                    continue;
                };
                scale = pres.scale;
                let custom_shader = dropped_item_custom_shader(
                    item.item_type,
                    item.weapon,
                    state.map_or(0, |s| s.modelindex2),
                    state.map_or(0, |s| s.density),
                    weapon_file,
                );
                let visual = if is_mds_model_path(pres.model) {
                    LiveVisualRef::MdsModel(pres.model)
                } else if let Some(stand) = pres.stand {
                    LiveVisualRef::OnStand {
                        model: pres.model,
                        stand,
                        stand_frame: pres.stand_frame,
                    }
                } else {
                    LiveVisualRef::Model {
                        path: pres.model,
                        skin: None,
                        shader: custom_shader,
                        animated: false,
                    }
                };
                (visual, model_rotation(pres.angles_deg))
            }
            EntityVisualKind::Missile => {
                let w = weapon.map_or_else(|| ent.map_or(0, |e| e.weapon), |w| w as i32);
                let mut translation = translation;
                let mut look = LandmineLook::Mine;
                if w == WP_LANDMINE
                    && let Some(e) = ent
                {
                    look = landmine_look(
                        e.state.effect1_time,
                        e.team_num,
                        e.state.modelindex2 != 0,
                        e.state.density - 1 == ps.client_num,
                        origin.distance(ps.origin),
                        &mine_viewer,
                    );
                    if look == LandmineLook::Hidden {
                        continue;
                    }
                    // Armed / buried mines sit 8 units into the ground; the marker flag is
                    // raised back by 8 (`CG_DrawMineMarkerFlag`).
                    if matches!(e.state.effect1_time, 1 | 2) && look != LandmineLook::Flag {
                        translation.y -= 8.0;
                    }
                }
                if w == WP_DYNAMITE {
                    dynamite = Some(state.map_or(0, |s| s.effect1_time));
                }
                let assets = ctx
                    .vfs
                    .map(|vfs| &**weapon_assets_holder.insert(weapons.weapon(vfs, w)));
                pending_translation = Some(translation);
                let velocity_et = ent.map_or(glam::Vec3::ZERO, |e| e.velocity);
                let riflenade_state = if is_riflenade_weapon(w) {
                    scratch.seen_riflenades.insert(*entity_num);
                    Some(world.rifle_grenade_dirs.entry(*entity_num).or_default())
                } else {
                    None
                };
                let missile_rot = missile_model_rotation(
                    w,
                    *angles_deg,
                    *origin,
                    velocity_et,
                    state,
                    frame.cg_time_ms,
                    riflenade_state,
                );
                let (visual, rot) = match (look, assets) {
                    (LandmineLook::Flag, Some(assets)) => {
                        let team = ent.map_or(0, |e| e.team_num);
                        match assets.file.mod_models[mine_flag_slot(team)].as_deref() {
                            Some(flag) => {
                                frame_anim = Some(FrameAnim::Loop {
                                    first: 0,
                                    count: MINE_FLAG_FRAMES,
                                    frame_ms: MINE_FLAG_FRAME_MS,
                                    offset: state.map_or(0, |s| s.frame),
                                    stop_at_end: false,
                                    hold_last: false,
                                    restart_token: 0,
                                });
                                (LiveVisualRef::model(flag), mine_flag_rotation(*angles_deg))
                            }
                            None => (
                                LiveVisualRef::Missile {
                                    path: assets.file.missile_model.as_deref(),
                                    skin: missile_team_skin(team, &assets.file),
                                    shader: None,
                                },
                                missile_rot,
                            ),
                        }
                    }
                    _ => {
                        let (path, skin) = if *e_type == ET_FLAMEBARREL {
                            (Some(FLAMEBARREL_MODEL), None)
                        } else {
                            let team = ent.map_or(0, |e| e.team_num);
                            (
                                assets.and_then(|a| a.file.missile_model.as_deref()),
                                assets.and_then(|a| missile_team_skin(team, &a.file)),
                            )
                        };
                        let shader = (look == LandmineLook::Ghost).then_some(CONSTRUCTION_SHADER);
                        (LiveVisualRef::Missile { path, skin, shader }, missile_rot)
                    }
                };
                (visual, rot)
            }
            EntityVisualKind::Cabinet(health) => {
                let stock =
                    state.map_or(0, |s| cabinet_stock_count(s.on_fire_start, s.on_fire_end)) as u8;
                (
                    LiveVisualRef::Cabinet { health, stock },
                    model_rotation(*angles_deg),
                )
            }
            EntityVisualKind::AirstrikePlane => {
                // `CG_MovePlane`: removable, and hidden once `time < 0`.
                if !draw_airstrike_planes || state.is_some_and(|s| s.time < 0) {
                    continue;
                }
                let axis = ent.is_some_and(|e| e.team_num == CgTeam::Axis as i32);
                let (path, plane_scale) = airstrike_plane(bsp, axis);
                if plane_scale != glam::Vec3::ZERO {
                    scale = et_scale_to_bevy(plane_scale);
                }
                frame_anim = Some(FrameAnim::Loop {
                    first: 0,
                    count: PROPELLER_FRAMES,
                    frame_ms: PROPELLER_FRAME_MS,
                    offset: state.map_or(0, |s| s.frame),
                    stop_at_end: false,
                    hold_last: false,
                    restart_token: 0,
                });
                (LiveVisualRef::model(path), model_rotation(*angles_deg))
            }
            EntityVisualKind::Model => {
                let s = state;
                let Some(path) = resolved_model else {
                    continue;
                };
                if let Some(s) = s
                    && (*e_type == ET_GAMEMODEL || (*e_type == ET_MOVER && s.density & 1 != 0))
                {
                    scale = entity_model_scale(s.angles2);
                }
                // Mounted guns track the viewed gunner's predicted view (`CG_General`,
                // `cg_ents.c:404-429`), including when spectating (`ps.client_num`).
                let angles = mounted_barrel_render_angles(
                    *e_type,
                    s.map_or(-1, |s| s.other_entity_num),
                    *angles_deg,
                    ps.client_num,
                    ps.viewlocked,
                    ps.viewangles,
                );
                let visual = if is_mds_model_path(path) {
                    LiveVisualRef::MdsModel(path)
                } else {
                    // `CG_General`: `ET_GAMEMODEL` `customSkin = gameModelSkins[modelindex2]`.
                    let skin = s
                        .filter(|s| *e_type == ET_GAMEMODEL && s.modelindex2 > 0)
                        .and_then(|s| game_model_skin(&session, s.modelindex2));
                    // `CG_Explosive` always draws frame 0.
                    frame_anim = Some(match s {
                        Some(s) if *e_type != ET_EXPLOSIVE => FrameAnim::for_entity(*e_type, s),
                        _ => FrameAnim::Fixed(0),
                    });
                    LiveVisualRef::Model {
                        path,
                        skin,
                        shader: model_shader,
                        animated: false,
                    }
                };
                (visual, model_rotation(angles))
            }
            EntityVisualKind::Beam => {
                let (start_et, end_et) = match state {
                    Some(s) => {
                        beam_endpoints_at(s, frame.cg_time_ms, session.cgame.interpolator.splines())
                    }
                    None => (*origin, *origin + glam::Vec3::X * 32.0),
                };
                let start_bevy = et_to_bevy_pos(start_et);
                let end_bevy = et_to_bevy_pos(end_et);
                let delta = end_bevy - start_bevy;
                let len = delta.length();
                if len < 0.5 {
                    continue;
                }
                // `CG_Beam_2` (`ET_BEAM_2`): `frame = 2` (`spanWidth = 2`), `radius = 8` UV tile;
                // `CG_Beam` (`ET_BEAM`): `frame = 0` (`spanWidth = 1`), `256`-unit UV tile.
                let (radius, tile_period) = if *e_type == ET_BEAM_2 {
                    (2.0_f32, 8.0_f32)
                } else {
                    (1.0_f32, 256.0_f32)
                };
                let color_rgb = state.map_or([255, 255, 255], |s| beam_color_rgb(s.angles2));
                let shader = beam_shader_name(&session, *e_type, state);
                let tile_u = beam_tile_u_bucket(len, tile_period);
                pending_translation = Some((start_bevy + end_bevy) * 0.5);
                scale = Vec3::new(radius, len, radius);
                let dir = delta / len;
                let rot = Quat::from_rotation_arc(Vec3::Y, dir);
                (
                    LiveVisualRef::Beam {
                        shader,
                        color_rgb,
                        tile_u,
                    },
                    rot,
                )
            }
            EntityVisualKind::Spotlight => {
                let color_rgb = unpack_packed_rgb(
                    state.map_or(0, |s| s.dl_intensity | s.constant_light),
                    [255, 245, 210],
                );
                let radius = state
                    .map(|s| s.frame as f32)
                    .filter(|&r| r >= 8.0)
                    .unwrap_or(48.0)
                    .clamp(16.0, 256.0);
                let length = state
                    .map(|s| s.density as f32)
                    .filter(|&l| l >= 32.0)
                    .unwrap_or(512.0)
                    .clamp(64.0, 2048.0);
                let rot = if let Some(s) = state
                    && (s.origin2 - *origin).length_squared() > 1.0
                {
                    let dir = (et_to_bevy_pos(s.origin2) - translation).normalize_or_zero();
                    if dir.length_squared() > 1e-4 {
                        Quat::from_rotation_arc(Vec3::X, dir)
                    } else {
                        model_rotation(*angles_deg)
                    }
                } else {
                    model_rotation(*angles_deg)
                };
                let emit_light = dynamic_lights && spotlight_lights < MAX_DYNAMIC_SPOTLIGHTS;
                if emit_light {
                    spotlight_lights += 1;
                }
                (
                    LiveVisualRef::Spotlight {
                        color_rgb,
                        radius_q: radius.round() as u16,
                        length_q: length.round() as u16,
                        emit_light,
                    },
                    rot,
                )
            }
            EntityVisualKind::Corona => {
                let raw_scale = state.map_or(255, |s| s.density);
                let corona_scale = if raw_scale == 0 {
                    1.0
                } else {
                    ((raw_scale & 0x3FF) as f32 / 255.0).clamp(0.15, 4.0)
                };
                let color_rgb =
                    unpack_packed_rgb(state.map_or(0, |s| s.dl_intensity), [255, 240, 210]);
                scale = Vec3::splat(corona_scale);
                (LiveVisualRef::Corona { color_rgb }, Quat::IDENTITY)
            }
        };
        let effective_anim =
            frame_anim.unwrap_or_else(|| FrameAnim::Fixed(state.map_or(0, |s| s.frame)));
        if let LiveVisualRef::Model { animated, .. } = &mut visual {
            *animated = !matches!(effective_anim, FrameAnim::Fixed(0));
        }
        let transform = Transform::from_translation(pending_translation.unwrap_or(translation))
            .with_rotation(rotation)
            .with_scale(scale);
        scratch.seen.insert(*entity_num);

        // PVS box of the entity: beams and spotlight cones reach far beyond it.
        // Tag-attached riders (e.g. players manning a tank) also inherit their parent's PVS
        // clusters so they stay visible whenever the parent vehicle is visible.
        let long_range = matches!(kind, EntityVisualKind::Beam | EntityVisualKind::Spotlight);
        let pvs_bounds = (!long_range).then(|| {
            state.map_or((glam::Vec3::splat(-8.0), glam::Vec3::splat(8.0)), |s| {
                unpack_entity_bbox(s, bsp)
            })
        });
        let parent_pvs_box = attached
            .is_some()
            .then(|| session.cgame.state.tag_parents.get(entity_num).copied())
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
        let needs_spawn = match world.spawned.get(entity_num) {
            Some((entity, existing)) if existing.matches(&visual) => {
                if let Ok((mut t, mut pvs)) = transforms.get_mut(*entity) {
                    t.set_if_neq(transform);
                    if let (Some(bsp), Some((mins, maxs))) = (bsp, pvs_bounds) {
                        refresh_live_pvs(
                            bsp,
                            &mut world.pvs_anchors,
                            *entity_num,
                            *origin,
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
            world.pvs_anchors.insert(*entity_num, *origin);
            let pvs = match (bsp, pvs_bounds) {
                (Some(bsp), Some(bounds)) => {
                    live_pvs_with_parent(bsp, *origin, bounds, parent_pvs_box)
                }
                _ => PvsCluster::from_clusters(Vec::new()),
            };
            // Projectiles, landmines and pickups are too small for the shadow cascades.
            let shadow_caster = !matches!(kind, EntityVisualKind::Missile | EntityVisualKind::Item);
            let entity = spawn_visual(
                &mut commands,
                &mut world.assets,
                &mut ctx,
                &mut characters,
                &mut weapons,
                &owned_visual,
                *entity_num,
                transform,
                pvs,
                shadow_caster,
            );
            debug!(entity_num, e_type, visual = ?owned_visual, "spawned live entity");
            world.spawned.insert(*entity_num, (entity, owned_visual));
        }
        // Networked animation state for the character rig (inserted on spawn, so it is
        // available from the next frame). The local body comes from the predicted playerstate
        // (`BG_PlayerStateToEntityState`).
        if let Some((entity, LiveVisual::Character { .. })) = world.spawned.get(entity_num)
            && let Ok(mut anim) = anim_states.get_mut(*entity)
        {
            // Lean (`CG_PredictLean`): the predicted `ps->leanf` for the view body, ET:Legacy's
            // `STAT_PS_FLAGS` lean bits in `constantLight` for everyone else.
            let lean = if is_local && ent.is_none() {
                LeanInput::Offset(ps.leanf)
            } else if legacy {
                LeanInput::Flags(state.map_or(0, |s| s.constant_light))
            } else {
                LeanInput::None
            };
            anim.set_presentation(
                character_team.unwrap_or_default(),
                *e_type == ET_CORPSE,
                lean,
            );
            if is_local && ent.is_none() {
                anim.set_entity_state(
                    ps.legs_anim,
                    ps.torso_anim,
                    ps.viewangles,
                    ps.movement_dir as f32,
                    ps.e_flags,
                    ps.weapon,
                    ps.velocity,
                );
            } else if let Some(ent) = ent {
                // When `next_snap` is temporarily absent for a `TR_INTERPOLATE` player,
                // `ent.velocity` drops to zero; fall back to the server's `pos.trDelta` velocity
                // so travel lean and locomotion speed do not snap to zero on a late snapshot.
                let velocity = if ent.velocity == glam::Vec3::ZERO
                    && ent.state.pos.tr_type == TrajectoryType::Interpolate
                    && ent.state.pos.tr_delta.is_finite()
                {
                    ent.state.pos.tr_delta
                } else {
                    ent.velocity
                };
                if ent.teleported {
                    anim.reset_velocity_smoothing();
                }
                anim.set_entity_state(
                    ent.state.legs_anim,
                    ent.state.torso_anim,
                    *angles_deg,
                    ent.state.angles2.y,
                    ent.e_flags,
                    ent.weapon,
                    velocity,
                );
            }
        }
        // Update animated `.mds` skeletal entity frames in place when `state.frame` advances,
        // reusing the instance's pose and vertex scratch. Hidden (PVS-culled or otherwise
        // invisible) instances keep their old frame and catch up once visible.
        if let Some((entity, LiveVisual::MdsModel(_))) = world.spawned.get(entity_num)
            && let Some(s) = state
            && let Ok((mut inst, visible)) = instances.mds.get_mut(*entity)
            && visible.get()
        {
            let target_frame =
                (s.frame.max(0) as usize).min(inst.model.frames.len().saturating_sub(1));
            if target_frame != inst.last_frame && inst.skin_frame(target_frame, ctx.meshes) {
                inst.last_frame = target_frame;
            }
        }
        // Animated `.md3` / `.mdc` vertex models: `s.frame`, `torsoAnim` loops, propellers and
        // mine flags. Hidden instances keep their pose until visible again.
        if let Some((entity, LiveVisual::Model { .. })) = world.spawned.get(entity_num)
            && let Ok((mut inst, visible)) = instances.vertex.get_mut(*entity)
        {
            if visible.get() {
                let drawn = inst.animate(effective_anim, frame.cg_time_ms, ctx.meshes);
                scratch.model_frames.insert(*entity_num, drawn);
            } else if let Some(last) = world.model_frames.get(entity_num) {
                scratch.model_frames.insert(*entity_num, *last);
            }
        }
        if let Some(effect1_time) = dynamite {
            scratch.dynamite.push((*entity_num, *origin, effect1_time));
        }
        // Attach `mg42muzzleflash` and `MuzzleAnchor` to `ET_MG42_BARREL`, `ET_AAGUN`, and
        // third-person `EF_MOUNTEDTANK` gunners so 3D flashes and muzzle anchors work even
        // though handheld weapons are hidden while mounted.
        let flash_e_flags = if is_local && ent.is_none() {
            ps.e_flags
        } else {
            ent.map_or(0, |e| e.e_flags)
        };
        let flash_spec = mounted_flash_spec(
            *entity_num,
            *e_type,
            flash_e_flags,
            state.map_or(-1, |s| s.other_entity_num),
            ps.client_num,
            third_person,
        );
        if let Some(spec) = flash_spec
            && let Some(&(parent, _)) = world.spawned.get(entity_num)
        {
            let fired_now = entity_fired_this_frame(&frame.output, spec.shooter_entity)
                || entity_fired_this_frame(&frame.output, *entity_num);
            if let Some(entry) = world
                .mounted_flashes
                .get_mut(entity_num)
                .filter(|f| f.parent == parent)
            {
                if fired_now {
                    entry.fired_ms = Some(frame.cg_time_ms);
                }
                let want_vis = entry.fired_ms.is_some_and(|t| {
                    frame.cg_time_ms.wrapping_sub(t) < MUZZLE_FLASH_TIME_MS.max(1)
                        || t == frame.cg_time_ms
                });
                if entry.visible != want_vis {
                    entry.visible = want_vis;
                    commands.entity(entry.node).insert(if want_vis {
                        Visibility::Inherited
                    } else {
                        Visibility::Hidden
                    });
                }
                if entry.anchor_entity != spec.anchor_entity {
                    entry.anchor_entity = spec.anchor_entity;
                    commands.entity(entry.node).insert(MuzzleAnchor {
                        entity_num: spec.anchor_entity,
                        left_hand: false,
                    });
                }
                if (entry.scale - spec.scale).abs() > 1e-4 {
                    entry.scale = spec.scale;
                    commands.entity(entry.node).insert(
                        Transform::from_translation(et_to_bevy_pos(spec.local_pos_et))
                            .with_scale(Vec3::splat(spec.scale)),
                    );
                }
            } else {
                if let Some(old) = world.mounted_flashes.remove(entity_num) {
                    commands.entity(old.node).try_despawn();
                }
                let node = commands
                    .spawn((
                        Name::new("MountedMuzzleFlash"),
                        Transform::from_translation(et_to_bevy_pos(spec.local_pos_et))
                            .with_scale(Vec3::splat(spec.scale)),
                        if fired_now {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        },
                        MuzzleAnchor {
                            entity_num: spec.anchor_entity,
                            left_hand: false,
                        },
                        ChildOf(parent),
                    ))
                    .id();
                if let Some(parts) = weapons.static_parts(MG42_MUZZLE_FLASH_MODEL, None, &mut ctx) {
                    for (mesh, material) in parts.iter() {
                        let child = material
                            .spawn_mesh(&mut commands, mesh.clone(), Transform::IDENTITY, node)
                            .insert(NotShadowCaster)
                            .id();
                        tag_model_deform_entity(
                            &mut commands,
                            child,
                            mesh,
                            ctx.material_animations,
                        );
                    }
                }
                world.mounted_flashes.insert(
                    *entity_num,
                    MountedFlashState {
                        parent,
                        node,
                        anchor_entity: spec.anchor_entity,
                        visible: fired_now,
                        scale: spec.scale,
                        fired_ms: fired_now.then_some(frame.cg_time_ms),
                    },
                );
            }
        } else if let Some(old) = world.mounted_flashes.remove(entity_num) {
            commands.entity(old.node).try_despawn();
        }
    }
    std::mem::swap(&mut world.model_frames, &mut scratch.model_frames);
    scratch.model_frames.clear();

    world.spawned.retain(|num, (entity, _)| {
        let keep = scratch.seen.contains(num);
        if !keep {
            commands.entity(*entity).despawn();
        }
        keep
    });
    world
        .pvs_anchors
        .retain(|num, _| world.spawned.contains_key(num));
    world
        .rifle_grenade_dirs
        .retain(|num, _| scratch.seen_riflenades.contains(num));
    world
        .item_spin_angles
        .retain(|num, _| world.spawned.contains_key(num));
    world
        .mounted_flashes
        .retain(|num, _| world.spawned.contains_key(num));

    // Scripted `CS_DLIGHTS` light styles are gated by `r_dynamiclight`, while dynamite fuse glow
    // (`CG_DynamiteTrail`, `REF_FORCE_DLIGHT`) is always emitted even under `r_dynamiclight 0`.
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

    // Brush entities only render while present in the snapshot, at their networked pose
    // (`CG_Mover` draws `cgs.inlineDrawModel[modelindex]` once per entity): the first entity of a
    // BSP-placed `*N` drives the pre-spawned parts, every other one gets its own live instance.
    let bsp_key = model_assets
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    if world.placed_brushes_map != Some(bsp_key) || !brushes.added.is_empty() {
        world.placed_brushes.clear();
        world
            .placed_brushes
            .extend(brushes.placed.iter().map(|(brush, _, _)| brush.model_index));
        world.placed_brushes_map = Some(bsp_key);
    }
    let extra = assign_brush_poses(
        &mut scratch.brush_poses,
        &world.placed_brushes,
        &mut scratch.placed_brush_poses,
    );
    for (brush, mut transform, mut vis) in &mut brushes.placed {
        if let Some(pose) = scratch.placed_brush_poses.get(&brush.model_index) {
            transform.set_if_neq(*pose);
            vis.set_if_neq(Visibility::Inherited);
        } else {
            vis.set_if_neq(Visibility::Hidden);
        }
    }
    sync_construction_brushes(
        &mut commands,
        &mut ctx,
        model_assets.loaded_map.as_deref(),
        world,
        &scratch.construction_brushes,
        &mut brushes.instances,
    );
    sync_live_brush_instances(
        &mut commands,
        &mut model_assets.meshes,
        model_assets.loaded_map.as_deref(),
        world,
        &scratch.brush_poses[..extra],
        &mut brushes.instances,
    );
}

/// Spawns / places / despawns the [`CONSTRUCTION_SHADER`] overlays of `poses` (`CG_Mover` /
/// `CG_Constructible` `customShader` while `STATE_UNDERCONSTRUCTION`): the brush's own surfaces
/// are replaced by the translucent blueprint, never drawn opaquely underneath it.
fn sync_construction_brushes(
    commands: &mut Commands,
    ctx: &mut Q3ModelAssetCtx<'_>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    poses: &[(usize, i32, Transform)],
    instances: &mut LiveBrushInstanceQuery<'_, '_>,
) {
    if !world.construction_brushes.is_empty() {
        if poses.is_empty() {
            for (_, overlay) in world.construction_brushes.drain() {
                commands.entity(overlay).try_despawn();
            }
        } else {
            world.active_brush_keys.clear();
            world
                .active_brush_keys
                .extend(poses.iter().map(|&(m, e, _)| (e, m)));
            let active = &world.active_brush_keys;
            world.construction_brushes.retain(|key, overlay| {
                let keep = active.contains(key);
                if !keep {
                    commands.entity(*overlay).try_despawn();
                }
                keep
            });
        }
    }
    for &(model_index, entity_num, pose) in poses {
        if let Some(&overlay) = world.construction_brushes.get(&(entity_num, model_index)) {
            if let Ok((_, mut transform)) = instances.get_mut(overlay) {
                transform.set_if_neq(pose);
            }
            continue;
        }
        let Some(parts) = loaded_map.and_then(|m| m.inline_models.get(&model_index)) else {
            continue;
        };
        let Some(material) = model_material_q3(ctx, CONSTRUCTION_SHADER) else {
            continue;
        };
        let overlay = commands
            .spawn((
                Name::new(format!("Construction_{entity_num}_{model_index}")),
                LiveBrushInstance {
                    entity_num,
                    model_index,
                },
                pose,
                Visibility::Inherited,
            ))
            .id();
        for part in parts {
            material
                .spawn_mesh(commands, part.mesh.clone(), Transform::IDENTITY, overlay)
                .insert(NotShadowCaster);
        }
        world
            .construction_brushes
            .insert((entity_num, model_index), overlay);
    }
}

/// Sorts `poses` by `(model index, entity number)` (deduplicated) and splits them: the first
/// entity of every model in `placed` is written to `placed_poses`; the remaining poses (extra
/// instances and unplaced models) are moved to the front of `poses`. Returns their count.
pub(super) fn assign_brush_poses(
    poses: &mut Vec<(usize, i32, Transform)>,
    placed: &HashSet<usize>,
    placed_poses: &mut HashMap<usize, Transform>,
) -> usize {
    poses.sort_by_key(|(model, entity, _)| (*model, *entity));
    poses.dedup_by_key(|(model, entity, _)| (*model, *entity));
    placed_poses.clear();
    let mut extra = 0;
    for i in 0..poses.len() {
        let (model, _, pose) = poses[i];
        if placed.contains(&model) && !placed_poses.contains_key(&model) {
            placed_poses.insert(model, pose);
        } else {
            poses.swap(extra, i);
            extra += 1;
        }
    }
    extra
}

/// Spawns / places / despawns the live-only inline brush instances of `extra` from
/// [`LoadedMapAssets::inline_models`].
pub(super) fn sync_live_brush_instances(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    loaded_map: Option<&LoadedMapAssets>,
    world: &mut LiveWorld,
    extra: &[(usize, i32, Transform)],
    instances: &mut LiveBrushInstanceQuery<'_, '_>,
) {
    let map_key = loaded_map
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    if world.brush_instances_map != map_key {
        // The previous map's parts were despawned with its `MapEntity`s.
        world.brush_instances.clear();
        world.brush_instances_map = map_key;
    }
    if !world.brush_instances.is_empty() {
        if extra.is_empty() {
            for (_, mut parts) in world.brush_instances.drain() {
                for part in parts.drain(..) {
                    commands.entity(part).try_despawn();
                }
            }
        } else {
            world.active_brush_keys.clear();
            world
                .active_brush_keys
                .extend(extra.iter().map(|&(m, e, _)| (e, m)));
            let active = &world.active_brush_keys;
            world.brush_instances.retain(|key, parts| {
                let keep = active.contains(key);
                if !keep {
                    for part in parts.drain(..) {
                        commands.entity(part).try_despawn();
                    }
                }
                keep
            });
        }
    }
    for &(model_index, entity_num, pose) in extra {
        let key = (entity_num, model_index);
        if let Some(parts) = world.brush_instances.get(&key) {
            for &part in parts {
                if let Ok((_, mut transform)) = instances.get_mut(part) {
                    transform.set_if_neq(pose);
                }
            }
            continue;
        }
        let parts = loaded_map
            .and_then(|m| m.inline_models.get(&model_index))
            .map(|parts| {
                parts
                    .iter()
                    .enumerate()
                    .map(|(part_idx, part)| {
                        let mut ec = spawn_inline_model_part(
                            commands,
                            meshes,
                            model_index,
                            part_idx,
                            part,
                            pose,
                        );
                        ec.insert(LiveBrushInstance {
                            entity_num,
                            model_index,
                        });
                        ec.id()
                    })
                    .collect()
            })
            .unwrap_or_default();
        world.brush_instances.insert(key, parts);
    }
}
