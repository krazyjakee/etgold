//! Per-frame [`sync_viewmodel_system`] driving the first-person weapon rig from
//! `CGameRenderEvent::ViewModelUpdate`, `PlayerState`, lightgrid illumination, and muzzle/brass
//! anchors.

use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::entity_const::{EF_FIRING, TEAM_ALLIES, TEAM_AXIS};
use etgold_cgame::{CGameModule, CGameRenderEvent};
use etgold_models::weap::weap_anim;
use etgold_models::{TagPose, angles_to_axis, part_frame};
use etgold_physics::{PERS_HWEAPON_USE, PERS_TEAM};

use super::math::{
    RifleGrenadeAttachment, ViewModelHideInput, angle_normalize_180, apply_lean_weapon_adjust,
    barrel_heat_glow, clamp_rifle_grenade_detach_frames, depth_compress, effective_weap_anim,
    etl_dynamic_gun_fov_shift, flash_scale, garand_reload_part_pose, gun_fov_z_offset,
    gun_offset_cvars, heated_base_color, is_set_mortar, is_set_weapon, mounted_tank_mg_motion,
    mounted_tank_uses_browning, mounted_tank_viewmodel_visible, part_hidden,
    prone_crawl_retraction_offset, resolve_mounted_weapon_angles, rifle_grenade_attachment,
    rifle_grenade_muzzle_pose, satchel_det_indicator, set_weapon_gun_pose, set_weapon_part_pose,
    viewmodel_hidden, viewmodel_skin_team,
};
use super::rig::{
    ViewModelAssetParams, ViewModelRig, first_person_brass_point, spawn_viewmodel_root,
};
use super::{
    DEFAULT_GUN_FOV_OFFSET, MOUNTED_TANK_BROWNING_KEY, MOUNTED_TANK_MG42_KEY, PMF_FOLLOW,
    VIEWMODEL_DEPTH_SCALE, WEAPON_RAISING, WP_AMMO, WP_MEDIC_SYRINGE, WP_MOBILE_BROWNING,
    WP_MOBILE_MG42, WP_SATCHEL_DET,
};
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::coords::et_to_bevy_pos;
use crate::render::lighting::{lightgrid_et_tint, sample_viewmodel_lightgrid_et};
use crate::render::material::LightgridVariantKey;
use crate::render::models::{Q3ModelAssetCtx, et_axis_to_bevy_rotation, tag_pose_to_bevy};
use crate::render::weapons::{
    EF_PRONE_MOVING, EF_ZOOMING, FirstPersonBrass, MUZZLE_FLASH_TIME_MS, MuzzleAnchors,
    WeaponAssetCache, entity_fired_this_frame, et_anchor_to_bevy, held_ammo_custom_shader,
    syringe_custom_shader, weapon_draws_muzzle_flash_model,
};
use crate::ui::CvarStore;

/// Reusable scratch buffers and cached cvar state for [`sync_viewmodel_system`].
pub struct ViewModelScratch {
    pub(super) positions: Vec<glam::Vec3>,
    pub(super) normals: Vec<glam::Vec3>,
    pub(super) last_cvar_gen: Option<u64>,
    pub(super) draw_gun: i32,
    /// `cg_gun_x` / `cg_gun_y` / `cg_gun_z` (forward, left, up).
    pub(super) gun_offset: glam::Vec3,
    /// `cg_gunFovOffset` (`75` stock default; `0` enables ET:Legacy dynamic gun FOV).
    pub(super) gun_fov_offset: i32,
    /// `cg_fov` cvar value if registered (`None` falls back to `session.cgame.view.settings.fov`).
    pub(super) cg_fov: Option<f32>,
}

impl Default for ViewModelScratch {
    fn default() -> Self {
        Self {
            positions: Vec::new(),
            normals: Vec::new(),
            last_cvar_gen: None,
            draw_gun: 1,
            gun_offset: glam::Vec3::ZERO,
            gun_fov_offset: DEFAULT_GUN_FOV_OFFSET,
            cg_fov: None,
        }
    }
}

/// Selects the cached first-person custom shader variant (`0` default, `1` `modModels[0]`,
/// `2` `modModels[1]`) for `WP_AMMO` and `WP_MEDIC_SYRINGE`.
pub(super) fn viewmodel_shader_variant(
    weapon: i32,
    file: &etgold_models::WeaponFile,
    last_revive_ms: Option<i32>,
    now_ms: i32,
    skills: &[u8; 7],
    skill_table: Option<&etgold_cgame::SkillLevelTable>,
) -> u8 {
    let shader = if weapon == WP_AMMO {
        held_ammo_custom_shader(file, skills, skill_table)
    } else if weapon == WP_MEDIC_SYRINGE {
        syringe_custom_shader(file, last_revive_ms, now_ms, skills, skill_table)
    } else {
        None
    };
    match shader {
        Some(s) if file.mod_models[1].as_deref() == Some(s) => 2,
        Some(s) if file.mod_models[0].as_deref() == Some(s) => 1,
        _ => 0,
    }
}

/// `PostUpdate`: spawns / animates / hides the first-person viewmodel from the frame's
/// `ViewModelUpdate` + `CameraUpdate`, samples the BSP lightgrid at the eye position, and
/// publishes the muzzle (`tag_flash`) position.
#[allow(clippy::too_many_arguments)]
pub fn sync_viewmodel_system(
    mut commands: Commands,
    frame: Option<Res<LiveFrame>>,
    session: Option<Res<ClientGameSession>>,
    cvars: Option<Res<CvarStore>>,
    vfs: Option<Res<MapVfsResource>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    cached_vl: Option<Res<crate::render::visual_lab::CachedEffectiveVisualLab>>,
    mut rig: ResMut<ViewModelRig>,
    mut cache: ResMut<WeaponAssetCache>,
    mut anchors: ResMut<MuzzleAnchors>,
    mut asset_params: ViewModelAssetParams,
    mut nodes: Query<(&mut Transform, &mut Visibility)>,
    mut scratch: Local<ViewModelScratch>,
) {
    let rig = &mut *rig;
    let scratch = &mut *scratch;
    let (Some(frame), Some(session), Some(vfs)) = (frame, session, vfs) else {
        return;
    };
    anchors.first_person = None;
    anchors.first_person_b = None;
    anchors.first_person_brass = None;
    if !frame.active {
        if rig.content.is_some() {
            rig.release(&mut commands);
        }
        rig.hide(&mut nodes);
        return;
    }
    let mut camera = None;
    let mut update = None;
    for ev in frame.output.render.iter().rev() {
        match ev {
            CGameRenderEvent::CameraUpdate { .. } if camera.is_none() => camera = Some(ev),
            CGameRenderEvent::ViewModelUpdate { .. } if update.is_none() => update = Some(ev),
            _ => {}
        }
        if camera.is_some() && update.is_some() {
            break;
        }
    }
    let Some(CGameRenderEvent::CameraUpdate {
        origin: eye,
        angles_deg: view_angles,
        scoped,
        binoculars,
        third_person,
        ..
    }) = camera
    else {
        rig.hide(&mut nodes);
        return;
    };
    let ps = session.cgame.prediction.predicted_player_state();
    let snap_ps = session
        .cgame
        .interpolator
        .snap()
        .map_or(ps, |s| &s.player_state);
    let draw_gun = if let Some(c) = cvars.as_deref() {
        let cvar_gen = c.0.generation();
        if scratch.last_cvar_gen != Some(cvar_gen) {
            scratch.draw_gun = c.0.get_i32("cg_drawGun").unwrap_or(1);
            scratch.gun_offset = gun_offset_cvars(&c.0);
            scratch.gun_fov_offset =
                c.0.get_i32("cg_gunFovOffset")
                    .unwrap_or(DEFAULT_GUN_FOV_OFFSET);
            scratch.cg_fov = c.0.get_f32("cg_fov").filter(|v| v.is_finite());
            scratch.last_cvar_gen = Some(cvar_gen);
        }
        scratch.draw_gun
    } else {
        1
    };
    let vm = match update {
        Some(CGameRenderEvent::ViewModelUpdate {
            weapon,
            model_path,
            offset,
            angles_deg,
            ..
        }) => Some((*weapon as i32, model_path.as_str(), *offset, *angles_deg)),
        _ => None,
    };
    let has_snap = session.cgame.interpolator.snap().is_some();
    let effective_weapon = if has_snap {
        ps.weapon
    } else {
        vm.map_or(0, |v| v.0)
    };
    let hide_input = ViewModelHideInput {
        has_update: vm.is_some(),
        third_person: *third_person,
        scoped: *scoped,
        binoculars: *binoculars,
        team: i32::from(ps.persistant[PERS_TEAM]),
        pm_type: ps.pm_type,
        pm_flags: ps.pm_flags,
        e_flags: ps.e_flags,
        hweapon_use: ps.persistant[PERS_HWEAPON_USE] != 0,
        draw_gun,
        weapon: effective_weapon,
    };
    let mounted_tank = mounted_tank_viewmodel_visible(&hide_input);
    // #391: clear stale weapon rigs and anchors when unarmed (preserving explicit mounted-tank).
    let unarmed = !mounted_tank && (effective_weapon <= 0 || vm.is_some_and(|v| v.0 <= 0));
    if unarmed {
        rig.clear_active(&mut commands, &mut nodes);
        rig.spectated_mounted = None;
        rig.hide(&mut nodes);
        return;
    }
    let Some((_, fallback_model, offset, sway)) = vm.filter(|_| !viewmodel_hidden(&hide_input))
    else {
        if !mounted_tank && !is_set_weapon(effective_weapon) {
            rig.spectated_mounted = None;
        }
        rig.hide(&mut nodes);
        return;
    };
    let weapon = effective_weapon;

    cache.sync_vfs(&vfs.vfs);
    let root = *rig
        .root
        .get_or_insert_with(|| spawn_viewmodel_root(&mut commands));
    let following = ps.pm_flags & PMF_FOLLOW != 0;
    let spectating = snap_ps.client_num != session.cgame.state.local_client_num || following;
    let viewed_team = session
        .cgame
        .state
        .players
        .get(&ps.client_num)
        .map(|p| p.team as i32)
        .filter(|&t| t == TEAM_AXIS || t == TEAM_ALLIES)
        .unwrap_or(hide_input.team);
    let now_ms = frame.cg_time_ms;
    let (rig_weapon, team, shader_variant) = if mounted_tank {
        let tank_density = session
            .cgame
            .state
            .tag_parents
            .get(&ps.client_num)
            .and_then(|&parent| {
                session
                    .cgame
                    .interpolated_entities()
                    .iter()
                    .find(|e| e.number == parent)
            })
            .map(|e| e.state.density);
        let browning = mounted_tank_uses_browning(tank_density, viewed_team);
        if browning {
            (MOUNTED_TANK_BROWNING_KEY, TEAM_ALLIES, 0)
        } else {
            (MOUNTED_TANK_MG42_KEY, TEAM_AXIS, 0)
        }
    } else {
        // Sleeves, gloves and team gun skins follow the followed player's team and stolen uniform.
        let skin_base_team = if following {
            viewed_team
        } else {
            hide_input.team
        };
        let variant = if weapon == WP_AMMO || weapon == WP_MEDIC_SYRINGE {
            let assets = cache.weapon(&vfs.vfs, weapon);
            let gs = &session.cgame.state;
            let skills = gs
                .players
                .get(&ps.client_num)
                .map_or([0; 7], |p| p.skill_levels);
            viewmodel_shader_variant(
                weapon,
                &assets.file,
                gs.last_revive_time_ms,
                now_ms,
                &skills,
                gs.skill_levels.as_ref(),
            )
        } else {
            0
        };
        (
            weapon,
            viewmodel_skin_team(skin_base_team, weapon, &ps.powerups),
            variant,
        )
    };
    let vfs_id = Arc::as_ptr(&vfs.vfs) as usize;
    let texture_epoch = asset_params.textures.epoch();
    if rig.vfs_id != vfs_id || rig.texture_epoch != texture_epoch {
        rig.despawn_content(&mut commands);
        rig.vfs_id = vfs_id;
        rig.texture_epoch = texture_epoch;
    }
    if rig.key != Some((rig_weapon, team, shader_variant)) {
        let mut ctx = Q3ModelAssetCtx {
            meshes: &mut asset_params.meshes,
            materials: &mut asset_params.materials,
            q3_materials: &mut asset_params.q3_materials,
            material_animations: &mut asset_params.material_animations,
            images: &mut asset_params.images,
            textures: &mut asset_params.textures,
            vfs: Some(&*vfs.vfs),
            shaders: Some(&*vfs.shaders),
            settings: &asset_params.settings,
            // The viewmodel tints its own (uncached) materials in place from the eye position.
            material_cache: None,
        };
        rig.switch_to(
            &mut commands,
            &mut nodes,
            &mut cache,
            &mut ctx,
            &vfs.vfs,
            (rig_weapon, team, shader_variant),
            if mounted_tank { "" } else { fallback_model },
        );
    }

    // Resolve `mountedWeaponAngles` for deployed mortars & bipod MGs (`cg_weapons.c:1724-1744`,
    // #400).
    let local_mounted = session
        .cgame
        .prediction
        .predicted_pmove_state()
        .ext
        .mounted_weapon_angles;
    let mounted_angles = (!mounted_tank)
        .then(|| {
            resolve_mounted_weapon_angles(
                &mut rig.spectated_mounted,
                spectating,
                snap_ps.client_num,
                weapon,
                local_mounted,
                snap_ps.viewangles,
            )
        })
        .flatten();
    let set_active = !mounted_tank && mounted_angles.is_some() && ps.weaponstate != WEAPON_RAISING;
    let (delta_pitch, delta_yaw) = mounted_angles.map_or((0.0, 0.0), |m| {
        (
            angle_normalize_180(m.x - ps.viewangles.x),
            angle_normalize_180(m.y - ps.viewangles.y),
        )
    });

    let ViewModelRig {
        content,
        lerp,
        fired_ms,
        prone_crawl,
        ..
    } = rig;
    let Some(content) = content.as_mut() else {
        return;
    };
    let assets = Arc::clone(&content.assets);

    // Sample the BSP lightgrid at the player's eye position to shade viewmodel hands and weapon
    // (their only lighting: ET's `rgbGen lightingDiffuse` ambient + directed shading, falling
    // back to the flat tint on maps without a lightgrid). Mounted tank MGs also add barrel heat.
    let heat_glow = if mounted_tank {
        barrel_heat_glow(ps.cur_weap_heat)
    } else {
        0.0
    };
    let heat_q = (heat_glow * 31.0).round().clamp(0.0, 31.0) as u8;
    if let Some(bsp) = loaded_map.as_ref().and_then(|m| m.bsp.as_deref()) {
        let dir_sample =
            sample_viewmodel_lightgrid_et(bsp, *eye, asset_params.settings.lightmap_overbright);
        let key = match dir_sample {
            Some((ambient, directed, dir)) => {
                LightgridVariantKey::directional(ambient, directed, dir)
            }
            None => LightgridVariantKey::flat(lightgrid_et_tint(bsp, *eye)),
        };
        if content.last_lightgrid != Some(key) || content.last_heat_q != Some(heat_q) {
            let tint = lightgrid_et_tint(bsp, *eye);
            let heated_dir = dir_sample.map(|(ambient, directed, dir)| {
                (
                    ambient + Vec3::new(heat_glow * 1.1, heat_glow * 0.22, heat_glow * 0.03),
                    directed,
                    dir,
                )
            });
            for (mat, base_tint) in &content.lit_materials {
                mat.apply_lightgrid(
                    heated_base_color(*base_tint, heat_glow),
                    tint,
                    heated_dir,
                    &mut asset_params.materials,
                    &mut asset_params.q3_materials,
                );
            }
            content.last_lightgrid = Some(key);
            content.last_heat_q = Some(heat_q);
        }
    } else if mounted_tank && content.last_heat_q != Some(heat_q) {
        for (mat, base_tint) in &content.lit_materials {
            mat.apply_lightgrid(
                heated_base_color(*base_tint, heat_glow),
                Color::WHITE,
                None,
                &mut asset_params.materials,
                &mut asset_params.q3_materials,
            );
        }
        content.last_heat_q = Some(heat_q);
    }

    // Track `fired_ms` before evaluating parts so `WP_PANZERFAUST` visor part 1 hides after
    // `firedTime + 700 ms` (`cg_weapons.c:1942-1948`) and muzzle flash triggers cleanly.
    let direct_shot = frame
        .output
        .shots
        .iter()
        .rev()
        .find(|s| s.shooter_entity_num == ps.client_num && s.e_flags & EF_ZOOMING == 0);
    let fired_event = if direct_shot.is_some() {
        true
    } else if !frame.output.shots.is_empty() {
        false
    } else if anchors.frame_shooters_recorded {
        anchors.frame_shooters.contains(&ps.client_num)
    } else {
        entity_fired_this_frame(&frame.output, ps.client_num)
    };
    let tank_firing = mounted_tank && (ps.e_flags & EF_FIRING != 0);
    if fired_event
        || (tank_firing
            && fired_ms.is_none_or(|t| now_ms.wrapping_sub(t) >= MUZZLE_FLASH_TIME_MS * 2))
    {
        *fired_ms = Some(now_ms);
    }
    let fired_elapsed_ms = fired_ms.map(|t| now_ms.wrapping_sub(t));

    // Hand / mounted tank MG pose (`CG_CalculateWeaponPosition` / `CG_AddViewWeapon`).
    let view_axis = angles_to_axis(*view_angles);
    let effective_fov = scratch.cg_fov.unwrap_or(session.cgame.view.settings.fov);
    let fov_z = gun_fov_z_offset(effective_fov, scratch.gun_fov_offset);
    let hand = if mounted_tank {
        let (mg_offset, mg_sway, _) = mounted_tank_mg_motion(
            now_ms,
            *fired_ms,
            ps.e_flags & EF_FIRING != 0,
            ps.cur_weap_heat,
        );
        TagPose {
            origin: *eye
                + view_axis * (mg_offset + scratch.gun_offset + glam::Vec3::new(0.0, 0.0, fov_z)),
            axis: angles_to_axis(*view_angles + mg_sway),
        }
    } else {
        let mut hand_origin = *eye;
        let mut hand_angles = *view_angles;
        if set_active && let Some(mounted) = mounted_angles {
            hand_angles.x = mounted.x;
        }
        let prone_factor = prone_crawl.update(ps.e_flags & EF_PRONE_MOVING != 0, now_ms);
        hand_origin += view_axis * prone_crawl_retraction_offset(prone_factor);
        apply_lean_weapon_adjust(
            &mut hand_origin,
            &mut hand_angles,
            *view_angles,
            ps.leanf,
            weapon,
        );
        hand_origin += view_axis * (offset + scratch.gun_offset + glam::Vec3::new(0.0, 0.0, fov_z));
        hand_angles += sway;
        let hand_axis = angles_to_axis(hand_angles);
        if scratch.gun_fov_offset == 0 {
            hand_origin += etl_dynamic_gun_fov_shift(
                effective_fov,
                assets.file.first_person.dyn_fov_90,
                assets.file.first_person.dyn_fov_120,
                hand_axis,
            );
        }
        TagPose {
            origin: hand_origin,
            axis: hand_axis,
        }
    };

    // `CG_WeaponAnimation`: hands frames from `ps->weapAnim` (with binocular raise/lower
    // override, #403; skipped for mounted tank MG).
    let anim_raw = effective_weap_anim(
        ps.weap_anim,
        weapon,
        ps.pm_type,
        ps.weaponstate,
        session.cgame.weapon_selection.binoc_anim_override,
    );
    let (old, cur, backlerp) = if mounted_tank {
        (0, 0, 0.0)
    } else {
        lerp.run(&assets.anims, anim_raw, now_ms);
        (lerp.old_frame, lerp.frame, lerp.backlerp)
    };
    let anim_index = (anim_raw & !etgold_models::ANIM_TOGGLEBIT).max(0) as usize;
    let current_anim = (!mounted_tank)
        .then(|| lerp.animation.and_then(|a| assets.anims.get(a)).copied())
        .flatten();

    let smooth_animations = cached_vl.as_deref().is_some_and(|c| c.0.smooth_animations);
    let mut tag_weapon = None;
    if !mounted_tank && let Some(hands) = content.hands.as_mut() {
        hands.update(
            &mut asset_params.meshes,
            old,
            cur,
            backlerp,
            smooth_animations,
            &mut scratch.positions,
            &mut scratch.normals,
        );
        tag_weapon = hands.tag(content.hands_tag_weapon, old, cur, backlerp);
    }
    let gun_local_pose = tag_weapon.map(|tag| {
        if set_active {
            set_weapon_gun_pose(tag, weapon, delta_pitch)
        } else {
            tag
        }
    });
    if let Some(tag) = gun_local_pose.as_ref()
        && let Ok((mut t, _)) = nodes.get_mut(content.gun_node)
    {
        t.set_if_neq(tag_pose_to_bevy(tag));
    }

    let has_hands = content.hands.is_some();
    let set_mortar_active = set_active && is_set_mortar(weapon);
    let mut mortar_part3_legs: Option<(TagPose, Option<TagPose>, Option<TagPose>)> = None;
    for part in &mut content.parts {
        // Deployed mortar `W_PART_4` / `W_PART_5` attach to `W_PART_3`'s `tag_barrel4` /
        // `tag_barrel5` after `W_PART_3` is posed (`cg_weapons.c:1860-1866`, `2154-2173`).
        if set_mortar_active && matches!(part.index, 3 | 4) {
            continue;
        }
        let raw_tag = content
            .hands
            .as_ref()
            .and_then(|h| h.tag(part.hands_tag, old, cur, backlerp));
        let tag = raw_tag.map(|t| {
            let t = if set_active {
                set_weapon_part_pose(
                    t,
                    weapon,
                    part.index,
                    delta_pitch,
                    delta_yaw,
                    hand.axis,
                    view_axis,
                )
            } else {
                t
            };
            garand_reload_part_pose(t, weapon, part.index, ps.weaponstate)
        });
        let hidden = current_anim.is_some_and(|a| a.hides_part(part.index))
            || part_hidden(
                weapon,
                part.index,
                ps.weaponstate,
                anim_index,
                cur,
                fired_elapsed_ms,
            );
        let visible = !hidden && (tag.is_some() || !has_hands);
        if let Ok((mut t, mut v)) = nodes.get_mut(part.node) {
            if let Some(tag) = &tag {
                t.set_if_neq(tag_pose_to_bevy(tag));
            }
            v.set_if_neq(if visible {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
        if visible {
            let anim = lerp.animation.unwrap_or(weap_anim::IDLE1);
            let (po, pf) = (
                part_frame(&assets.anims, anim, part.index, old),
                part_frame(&assets.anims, anim, part.index, cur),
            );
            part.anim.update(
                &mut asset_params.meshes,
                po,
                pf,
                backlerp,
                smooth_animations,
                &mut scratch.positions,
                &mut scratch.normals,
            );
            if set_mortar_active
                && part.index == 2
                && let Some(part3_pose) = tag
            {
                let leg4 = part.anim.tag(part.mortar_leg_tags[0], po, pf, backlerp);
                let leg5 = part.anim.tag(part.mortar_leg_tags[1], po, pf, backlerp);
                mortar_part3_legs = Some((part3_pose, leg4, leg5));
            }
            if weapon == WP_SATCHEL_DET
                && part.index == 0
                && let Some(sd) = content.satchel_det
            {
                let (in_range, needle_yaw) =
                    satchel_det_indicator(session.cgame.state.satchel_charge_origin, ps.origin);
                if let Some((in_node, out_node)) = sd.rlight_nodes {
                    let rtag = part.anim.tag(sd.tag_rlight, po, pf, backlerp);
                    if let Ok((mut t, mut v)) = nodes.get_mut(in_node) {
                        if let Some(rtag) = &rtag {
                            t.set_if_neq(tag_pose_to_bevy(rtag));
                        }
                        v.set_if_neq(if rtag.is_some() && in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                    if let Ok((mut t, mut v)) = nodes.get_mut(out_node) {
                        if let Some(rtag) = &rtag {
                            t.set_if_neq(tag_pose_to_bevy(rtag));
                        }
                        v.set_if_neq(if rtag.is_some() && !in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                }
                if let Some((in_node, out_node)) = sd.glight_nodes {
                    let gtag = part.anim.tag(sd.tag_glight, po, pf, backlerp);
                    if let Ok((mut t, mut v)) = nodes.get_mut(in_node) {
                        if let Some(gtag) = &gtag {
                            t.set_if_neq(tag_pose_to_bevy(gtag));
                        }
                        v.set_if_neq(if gtag.is_some() && in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                    if let Ok((mut t, mut v)) = nodes.get_mut(out_node) {
                        if let Some(gtag) = &gtag {
                            t.set_if_neq(tag_pose_to_bevy(gtag));
                        }
                        v.set_if_neq(if gtag.is_some() && !in_range {
                            Visibility::Inherited
                        } else {
                            Visibility::Hidden
                        });
                    }
                }
                if let Some(needle_node) = sd.needle_node {
                    let ntag = part.anim.tag(sd.tag_needle, po, pf, backlerp);
                    if let Ok((mut t, mut v)) = nodes.get_mut(needle_node) {
                        if let Some(ntag) = ntag {
                            let rotated = ntag.compose(&TagPose {
                                origin: glam::Vec3::ZERO,
                                axis: angles_to_axis(glam::Vec3::new(0.0, needle_yaw, 0.0)),
                            });
                            t.set_if_neq(tag_pose_to_bevy(&rotated));
                            v.set_if_neq(Visibility::Inherited);
                        } else {
                            v.set_if_neq(Visibility::Hidden);
                        }
                    }
                }
            }
        }
    }
    if set_mortar_active {
        for part in &mut content.parts {
            if !matches!(part.index, 3 | 4) {
                continue;
            }
            let leg_pose = mortar_part3_legs.and_then(|(part3_pose, leg4, leg5)| {
                let leg_tag = if part.index == 3 { leg4 } else { leg5 };
                leg_tag.map(|lt| part3_pose.compose(&lt)).or_else(|| {
                    content
                        .hands
                        .as_ref()
                        .and_then(|h| h.tag(part.hands_tag, old, cur, backlerp))
                })
            });
            let visible = leg_pose.is_some();
            if let Ok((mut t, mut v)) = nodes.get_mut(part.node) {
                if let Some(pose) = &leg_pose {
                    t.set_if_neq(tag_pose_to_bevy(pose));
                }
                v.set_if_neq(if visible {
                    Visibility::Inherited
                } else {
                    Visibility::Hidden
                });
            }
            if visible {
                let anim = lerp.animation.unwrap_or(weap_anim::IDLE1);
                let (po, pf) = (
                    part_frame(&assets.anims, anim, part.index, old),
                    part_frame(&assets.anims, anim, part.index, cur),
                );
                part.anim.update(
                    &mut asset_params.meshes,
                    po,
                    pf,
                    backlerp,
                    smooth_animations,
                    &mut scratch.positions,
                    &mut scratch.normals,
                );
            }
        }
    }

    // Rifle grenade (`modModels[0]`): hands' `tag_scope` during attach/detach, gun's `tag_flash`
    // with muzzle offset when loaded outside attach/detach (`cg_weapons.c:2249-2326`).
    if let Some((tag_idx, node)) = content.rifle_grenade {
        let attachment = if mounted_tank {
            RifleGrenadeAttachment::Hidden
        } else {
            rifle_grenade_attachment(weapon, anim_index, ps, snap_ps)
        };
        let pose = match attachment {
            RifleGrenadeAttachment::Hidden => None,
            RifleGrenadeAttachment::HandsScope {
                clamp_detach_frames,
            } => {
                let (g_old, g_cur) = if clamp_detach_frames {
                    clamp_rifle_grenade_detach_frames(&assets.anims, old, cur)
                } else {
                    (old, cur)
                };
                content
                    .hands
                    .as_ref()
                    .and_then(|h| h.tag(tag_idx, g_old, g_cur, backlerp))
            }
            RifleGrenadeAttachment::GunMuzzle { offset } => content
                .flash_tag
                .map(|ft| {
                    rifle_grenade_muzzle_pose(
                        gun_local_pose.unwrap_or(TagPose::IDENTITY),
                        ft,
                        offset,
                    )
                })
                .or_else(|| {
                    content
                        .hands
                        .as_ref()
                        .and_then(|h| h.tag(tag_idx, old, cur, backlerp))
                }),
        };
        if let Ok((mut t, mut v)) = nodes.get_mut(node) {
            if let Some(pose) = &pose {
                t.set_if_neq(tag_pose_to_bevy(pose));
            }
            v.set_if_neq(if pose.is_some() {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            });
        }
    }

    let flash_tag = content.flash_tag;
    let flash_on = (mounted_tank || weapon_draws_muzzle_flash_model(weapon))
        && fired_ms.is_some_and(|t| t == now_ms || now_ms.wrapping_sub(t) < MUZZLE_FLASH_TIME_MS);
    // `cent->akimboFire`: `EV_FIRE_WEAPONB` fired the hands' `tag_flash` / `tag_brass`.
    let fire_hand = match direct_shot {
        Some(shot) if shot.hand == etgold_cgame::ShotHand::AkimboLeft => 1,
        Some(shot) if shot.hand == etgold_cgame::ShotHand::Main && !shot.last_shot => 0,
        _ => usize::from(anchors.akimbo_fire(ps.client_num)),
    };
    // `angles[ROLL] = crandom() * 10`.
    let roll = ((now_ms.wrapping_mul(7919)).rem_euclid(2001) as f32) / 100.0 - 10.0;
    let flash_pose = |tag: &TagPose| {
        let rolled = tag.compose(&TagPose {
            origin: glam::Vec3::ZERO,
            axis: angles_to_axis(glam::Vec3::new(0.0, 0.0, roll)),
        });
        let scale = flash_scale(assets.file.first_person.flash_scale);
        tag_pose_to_bevy(&rolled).with_scale(Vec3::splat(scale))
    };
    let akimbo_tags = content.akimbo.map(|a| {
        a.tags.map(|i| {
            content
                .hands
                .as_ref()
                .and_then(|h| h.tag(i, old, cur, backlerp))
        })
    });
    if let (Some(akimbo), Some(tags)) = (content.akimbo, akimbo_tags) {
        for hand in 0..2 {
            if let Ok((mut t, mut v)) = nodes.get_mut(akimbo.nodes[hand]) {
                match &tags[hand] {
                    Some(tag) if flash_on && hand == fire_hand => {
                        t.set_if_neq(flash_pose(tag));
                        v.set_if_neq(Visibility::Inherited);
                    }
                    _ => {
                        v.set_if_neq(Visibility::Hidden);
                    }
                }
            }
        }
    } else if let Some(tag) = flash_tag.as_ref()
        && let Ok((mut t, mut v)) = nodes.get_mut(content.flash_node)
    {
        if flash_on {
            t.set_if_neq(flash_pose(tag));
            v.set_if_neq(Visibility::Inherited);
        } else {
            v.set_if_neq(Visibility::Hidden);
        }
    }

    // Root: hand / mounted tank MG pose compressed toward the eye.
    if let Ok((mut t, mut v)) = nodes.get_mut(root) {
        t.set_if_neq(Transform {
            translation: et_to_bevy_pos(depth_compress(*eye, hand.origin, VIEWMODEL_DEPTH_SCALE)),
            rotation: et_axis_to_bevy_rotation(hand.axis),
            scale: Vec3::splat(VIEWMODEL_DEPTH_SCALE),
        });
        v.set_if_neq(Visibility::Inherited);
    }

    // Uncompressed muzzle for the muzzle flash VFX / dynamic light.
    let gun = match &gun_local_pose {
        Some(tag) => hand.compose(tag),
        None => hand,
    };
    let bevy_muzzle = |pose: TagPose| et_anchor_to_bevy(pose.origin, pose.axis.x_axis);
    if let Some(tags) = &akimbo_tags {
        if let Some(tag) = &tags[0] {
            let (pos, dir) = bevy_muzzle(hand.compose(tag));
            anchors.first_person = Some((ps.client_num, pos, dir));
        }
        anchors.first_person_b = tags[1].as_ref().map(|tag| bevy_muzzle(hand.compose(tag)));
    } else if let Some(tag) = &flash_tag {
        let (pos, dir) = bevy_muzzle(gun.compose(tag));
        anchors.first_person = Some((ps.client_num, pos, dir));
    }
    // `CG_MachineGunEjectBrass` (`isSelfFirstPerson`): the hands' `tag_brass` (`tag_brass2` for
    // the akimbo `EV_FIRE_WEAPON` hand) plus `firstPerson.ejectBrassOffset`.
    if let Some((func, offset)) = content.brass {
        let points = content.hands_tag_brass.map(|i| {
            let tag = content
                .hands
                .as_ref()
                .and_then(|h| h.tag(i, old, cur, backlerp));
            let origin = tag.map_or(hand.origin, |t| hand.compose(&t).origin);
            first_person_brass_point(origin, view_axis, offset)
        });
        let brass_weapon = if mounted_tank {
            if rig_weapon == MOUNTED_TANK_BROWNING_KEY {
                WP_MOBILE_BROWNING
            } else {
                WP_MOBILE_MG42
            }
        } else {
            weapon
        };
        anchors.first_person_brass = Some(FirstPersonBrass {
            client: ps.client_num,
            func,
            weapon: brass_weapon,
            e_flags: ps.e_flags,
            points,
            axis: view_axis,
            velocity: ps.velocity,
            origin: ps.origin,
            third_person_offset: assets
                .file
                .third_person
                .eject_brass_offset
                .map_or(glam::Vec3::ZERO, glam::Vec3::from),
        });
    }
}
