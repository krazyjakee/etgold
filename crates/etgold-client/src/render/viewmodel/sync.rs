use std::sync::Arc;

use bevy::prelude::*;
use etgold_cgame::bg_public::EF_ZOOMING;
use etgold_cgame::{CGameModule, CGameRenderEvent};
use etgold_models::weap::weap_anim;
use etgold_models::{TagPose, angles_to_axis, part_frame};
use etgold_physics::weapon::{WP_AMMO, WP_SATCHEL_DET};
use etgold_physics::{PERS_HWEAPON_USE, PERS_TEAM};

use super::assets::{
    DEFAULT_GUN_FOV_OFFSET, MOUNTED_TANK_BROWNING_KEY, MOUNTED_TANK_FLASH_SCALE,
    MOUNTED_TANK_MG42_KEY, PMF_FOLLOW, PartRig, TEAM_ALLIES, TEAM_AXIS, VIEWMODEL_DEPTH_SCALE,
    ViewModelRig, ViewModelScratch, WEAPON_RAISING, WP_MEDIC_SYRINGE, viewmodel_shader_variant,
};
use super::pose::{
    RifleGrenadeAttachment, ViewModelHideInput, angle_normalize_180, apply_lean_weapon_adjust,
    apply_viewmodel_muzzle_dlight_dir, apply_viewmodel_muzzle_dlight_flat, barrel_heat_glow,
    clamp_rifle_grenade_detach_frames, depth_compress, effective_weap_anim,
    etl_dynamic_gun_fov_shift, first_person_brass_point, first_person_flash_offset,
    flash_scale_with_old, garand_reload_part_pose, gun_fov_z_offset, gun_offset_cvars,
    has_barrel_heat_glow, heated_base_color, is_set_mortar, is_set_weapon_for,
    mounted_tank_mg_motion, mounted_tank_uses_browning, mounted_tank_viewmodel_visible,
    mounted_tank_weapon, offset_tag_forward, part_hidden, prone_crawl_retraction_offset,
    resolve_mounted_weapon_angles_for, rifle_grenade_attachment, rifle_grenade_muzzle_pose,
    satchel_det_indicator, set_weapon_gun_pose, set_weapon_part_pose, viewmodel_hidden,
    viewmodel_skin_team,
};
use super::rig::spawn_viewmodel_root;
use crate::bridge::ClientGameSession;
use crate::bridge::net_loop::LiveFrame;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::characters::EF_FIRING;
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::fog::MapCollision;
use crate::render::lighting::{lightgrid_et_tint, sample_viewmodel_lightgrid_et};
use crate::render::material::LightgridVariantKey;
use crate::render::models::{Q3ModelAssetParams, et_axis_to_bevy_rotation, tag_pose_to_bevy};
use crate::render::visual_lab::CachedEffectiveVisualLab;
use crate::render::weapons::{
    EF_PRONE_MOVING, FirstPersonBrass, MUZZLE_FLASH_TIME_MS, MuzzleAnchors, WeaponAssetCache,
    entity_fired_this_frame, et_anchor_to_bevy, muzzle_flash_active, muzzle_flash_dlight_jitter,
    muzzle_flash_roll_deg, weapon_draws_muzzle_flash_model,
};
use crate::ui::CvarStore;
use crate::vfx::particles::{muzzle_flash_dlight_color, should_draw_muzzle_flash};

/// Poses `entity` on `pose` (when known) and shows it only when `visible`.
fn place(
    nodes: &mut Query<(&mut Transform, &mut Visibility)>,
    entity: Entity,
    pose: Option<&TagPose>,
    visible: bool,
) {
    if let Ok((mut t, mut v)) = nodes.get_mut(entity) {
        if let Some(pose) = pose {
            t.set_if_neq(tag_pose_to_bevy(pose));
        }
        v.set_if_neq(if visible {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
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
    collision: Option<Res<MapCollision>>,
    cached_vl: Option<Res<CachedEffectiveVisualLab>>,
    mut rig: ResMut<ViewModelRig>,
    mut cache: ResMut<WeaponAssetCache>,
    mut anchors: ResMut<MuzzleAnchors>,
    mut asset_params: Q3ModelAssetParams,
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
    if !frame.active || frame.synthetic {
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
    // The model cache can survive a death or a follow switch. Its animation clock,
    // muzzle flash and posture history belong to one life, even with the same model.
    let life = (
        ps.client_num,
        ps.persistant[etgold_cgame::bg_public::PERS_SPAWN_COUNT],
    );
    if rig.life.replace(life) != Some(life) {
        rig.lerp = Default::default();
        rig.fired_ms = None;
        rig.prone_crawl = Default::default();
        rig.spectated_mounted = None;
    }
    let draw_gun = if let Some(c) = cvars.as_deref() {
        let cvar_gen = c.0.generation();
        if scratch.last_cvar_gen != Some(cvar_gen) {
            scratch.draw_gun = c.0.get_i32("cg_drawGun").unwrap_or(1);
            scratch.gun_offset = gun_offset_cvars(&c.0);
            scratch.gun_fov_offset =
                c.0.get_i32("cg_gunFovOffset")
                    .unwrap_or(DEFAULT_GUN_FOV_OFFSET);
            scratch.cg_fov = c.0.get_f32("cg_fov").filter(|v| v.is_finite());
            scratch.muzzle_flash = c.0.get_i32("cg_muzzleFlash").unwrap_or(1);
            scratch.muzzle_flash_dlight = c.0.get_i32("cg_muzzleFlashDlight").unwrap_or(0);
            scratch.muzzle_flash_old = c.0.get_i32("cg_muzzleFlashOld").unwrap_or(0);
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
        }) => Some((*weapon as i32, model_path.as_ref(), *offset, *angles_deg)),
        _ => None,
    };
    let has_snap = session.cgame.interpolator.snap().is_some();
    // Native vehicle mounted MG seat (`SeatRole::Gunner`): W:ET's first-person tank MG. The
    // seated vehicle's snapshot state carries the firing bit and the team that picks MG42 /
    // Browning (seated players run no `bg_pmove`, so `EF_FIRING` is not maintained).
    let native_gunner_vehicle = session
        .cgame
        .prediction
        .seated_vehicle()
        .filter(|s| s.role == etgold_physics::SeatRole::Gunner)
        .map(|s| {
            session
                .cgame
                .interpolator
                .snap()
                .and_then(|snap| {
                    snap.entities
                        .iter()
                        .find(|es| es.number == s.vehicle_entity_num)
                })
                .and_then(etgold_net::VehicleNetState::from_entity_state)
        });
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
        native_gunner: native_gunner_vehicle.is_some(),
    };
    let mounted_tank = mounted_tank_viewmodel_visible(&hide_input);
    let native_gunner_vehicle = native_gunner_vehicle.flatten();
    // Clear stale weapon rigs and anchors when unarmed (preserving explicit mounted-tank).
    let unarmed = !mounted_tank && (effective_weapon <= 0 || vm.is_some_and(|v| v.0 <= 0));
    if unarmed {
        rig.clear_active(&mut commands, &mut nodes);
        rig.spectated_mounted = None;
        rig.hide(&mut nodes);
        return;
    }
    let game_profile = session.cgame.game_profile();
    let Some((_, fallback_model, offset, sway)) = vm.filter(|_| !viewmodel_hidden(&hide_input))
    else {
        if !mounted_tank && !is_set_weapon_for(game_profile, effective_weapon) {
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
        let browning = match &native_gunner_vehicle {
            Some(net) => mounted_tank_uses_browning(None, net.team_num),
            None => mounted_tank_uses_browning(tank_density, viewed_team),
        };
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
    cache.sync_game_profile(game_profile);
    let vfs_id = Arc::as_ptr(&vfs.vfs) as usize;
    let map_ptr = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref())
        .map_or(0, |bsp| Arc::as_ptr(bsp) as usize);
    let texture_epoch = asset_params.textures.epoch();
    let preset = asset_params.settings.preset;
    if rig.vfs_id != vfs_id
        || rig.map_ptr != map_ptr
        || rig.texture_epoch != texture_epoch
        || rig.preset != preset
        || rig.game_profile != game_profile
    {
        rig.despawn_content(&mut commands);
        rig.vfs_id = vfs_id;
        rig.map_ptr = map_ptr;
        rig.texture_epoch = texture_epoch;
        rig.preset = preset;
        rig.game_profile = game_profile;
    }
    if rig.key != Some((rig_weapon, team, shader_variant)) {
        // The viewmodel tints its own (uncached) materials in place from the eye position.
        let mut ctx = asset_params.ctx(Some(&vfs), None);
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

    // `mountedWeaponAngles` of deployed mortars & bipod MGs (`cg_weapons.c:1724-1744`).
    let local_mounted = session
        .cgame
        .prediction
        .predicted_pmove_state()
        .ext
        .mounted_weapon_angles;
    let mounted_angles = (!mounted_tank)
        .then(|| {
            resolve_mounted_weapon_angles_for(
                game_profile,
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

    // Track `fired_ms` before lighting and parts so the viewmodel self-illumination dlight,
    // `WP_PANZERFAUST` visor part 1 (`firedTime + 700 ms`, `cg_weapons.c:1942-1948`), and muzzle
    // flash model trigger on the exact shot frame.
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
    let native_mg_firing = native_gunner_vehicle.as_ref().is_some_and(|n| n.mg_firing);
    let tank_firing = mounted_tank && (ps.e_flags & EF_FIRING != 0 || native_mg_firing);
    if fired_event
        || (tank_firing
            && fired_ms.is_none_or(|t| {
                let dt = now_ms.wrapping_sub(t);
                !(0..MUZZLE_FLASH_TIME_MS * 2).contains(&dt)
            }))
    {
        *fired_ms = Some(now_ms);
    }
    let fired_elapsed_ms = fired_ms.map(|t| now_ms.wrapping_sub(t));
    let flash_window = muzzle_flash_active(*fired_ms, now_ms);

    // Muzzle-flash dynamic self-illumination on the viewmodel gun & hands
    // (`R_SetupEntityLighting`, `tr_light.c:458-473`, `cg_weapons.c:2637-2641`, `2947-2950`).
    let view_axis = angles_to_axis(*view_angles);
    let clip = collision.as_deref().and_then(|c| c.clip.as_deref());
    let underwater = clip.is_some_and(|clip| {
        clip.point_contents(*eye + view_axis.x_axis * 16.0, 0)
            & etgold_physics::contents::MASK_WATER
            != 0
    });
    let raw_dlight_rgb = if mounted_tank {
        Some([1.0, 0.6, 0.23])
    } else {
        assets.file.flash_dlight_color
    };
    let muzzle_dlight = if flash_window && (mounted_tank || weapon_draws_muzzle_flash_model(weapon))
    {
        muzzle_flash_dlight_color(
            content.has_flash_model,
            raw_dlight_rgb,
            true,
            (scratch.muzzle_flash, scratch.muzzle_flash_dlight),
            underwater,
        )
        .map(|color| {
            let lin = color.to_linear();
            let jitter = muzzle_flash_dlight_jitter(now_ms, ps.client_num);
            (Vec3::new(lin.red, lin.green, lin.blue), jitter)
        })
    } else {
        None
    };
    let muzzle_dlight_q = muzzle_dlight.map_or(0, |(_, jitter)| {
        ((jitter - 1.0) * 64.0).round().clamp(1.0, 255.0) as u8
    });

    // Sample the BSP lightgrid at the player's eye position to shade viewmodel hands and weapon
    // (their only lighting: ET's `rgbGen lightingDiffuse` ambient + directed shading plus muzzle
    // flash dlight, falling back to the flat tint on maps without a lightgrid). Mounted tank MGs
    // also add barrel heat.
    let has_barrel_heat = mounted_tank || has_barrel_heat_glow(weapon);
    let heat_glow = if has_barrel_heat {
        barrel_heat_glow(ps.cur_weap_heat)
    } else {
        0.0
    };
    let heat_q = (heat_glow * 31.0).round().clamp(0.0, 31.0) as u8;
    let lightgrid = loaded_map
        .as_ref()
        .and_then(|m| m.bsp.as_deref())
        .map(|bsp| {
            let overbright = asset_params.settings.lightmap_overbright;
            let dir_sample = sample_viewmodel_lightgrid_et(bsp, *eye, overbright);
            let key = match dir_sample {
                Some((ambient, directed, dir)) => {
                    LightgridVariantKey::directional(ambient, directed, dir)
                }
                None => LightgridVariantKey::flat(lightgrid_et_tint(bsp, *eye)),
            };
            (bsp, dir_sample, key)
        });
    let stale = match &lightgrid {
        Some((_, _, key)) => {
            content.last_lightgrid != Some(*key)
                || content.last_heat_q != Some(heat_q)
                || content.last_muzzle_dlight_q != Some(muzzle_dlight_q)
        }
        None => {
            (has_barrel_heat && content.last_heat_q != Some(heat_q))
                || content.last_muzzle_dlight_q != Some(muzzle_dlight_q)
        }
    };
    if stale {
        let forward_bevy = et_to_bevy_normal(view_axis.x_axis).normalize_or(Vec3::NEG_Z);
        let (tint, heated_dir) = match lightgrid {
            Some((bsp, dir_sample, key)) => {
                content.last_lightgrid = Some(key);
                let heat = Vec3::new(heat_glow * 1.1, heat_glow * 0.22, heat_glow * 0.03);
                let dir = dir_sample.map(|(amb, directed, dir)| {
                    let base = (amb + heat, directed, dir);
                    if let Some((flash_lin, jitter)) = muzzle_dlight {
                        apply_viewmodel_muzzle_dlight_dir(base, flash_lin, jitter, forward_bevy)
                    } else {
                        base
                    }
                });
                let base_tint = lightgrid_et_tint(bsp, *eye);
                let final_tint = if let Some((flash_lin, jitter)) = muzzle_dlight {
                    apply_viewmodel_muzzle_dlight_flat(base_tint, flash_lin, jitter)
                } else {
                    base_tint
                };
                (final_tint, dir)
            }
            None => {
                let final_tint = if let Some((flash_lin, jitter)) = muzzle_dlight {
                    apply_viewmodel_muzzle_dlight_flat(Color::WHITE, flash_lin, jitter)
                } else {
                    Color::WHITE
                };
                (final_tint, None)
            }
        };
        for (mat, base_tint) in &content.lit_materials {
            mat.apply_lightgrid(
                heated_base_color(*base_tint, heat_glow),
                tint,
                heated_dir,
                &mut asset_params.materials,
                &mut asset_params.q3_materials,
            );
        }
        content.last_heat_q = Some(heat_q);
        content.last_muzzle_dlight_q = Some(muzzle_dlight_q);
    }

    // Hand / mounted tank MG pose (`CG_CalculateWeaponPosition` / `CG_AddViewWeapon`).
    let effective_fov = scratch.cg_fov.unwrap_or(session.cgame.view.settings.fov);
    let fov_z = gun_fov_z_offset(effective_fov, scratch.gun_fov_offset);
    let hand = if mounted_tank {
        let (mg_offset, mg_sway, _) =
            mounted_tank_mg_motion(now_ms, *fired_ms, tank_firing, ps.cur_weap_heat);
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
        let weap_offset = assets
            .file
            .offset
            .map_or(glam::Vec3::ZERO, glam::Vec3::from);
        hand_origin += view_axis
            * (offset + weap_offset + scratch.gun_offset + glam::Vec3::new(0.0, 0.0, fov_z));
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
    // override; skipped for mounted tank MG).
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
    // Every `weaponLink` part plays its own frames of the hands' animation (`part_frame`).
    let part_anim = lerp.animation.unwrap_or(weap_anim::IDLE1);
    let meshes = &mut asset_params.meshes;
    let mut animate_part = |part: &mut PartRig| {
        let po = part_frame(&assets.anims, part_anim, part.index, old);
        let pf = part_frame(&assets.anims, part_anim, part.index, cur);
        let (positions, normals) = (&mut scratch.positions, &mut scratch.normals);
        part.anim.update(
            meshes,
            po,
            pf,
            backlerp,
            smooth_animations,
            positions,
            normals,
        );
        (po, pf)
    };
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
                assets.viewmodel_override.map_or(weapon, |w| w.as_i32()),
                part.index,
                ps.weaponstate,
                anim_index,
                cur,
                fired_elapsed_ms,
            );
        let visible = !hidden && (tag.is_some() || !has_hands);
        place(&mut nodes, part.node, tag.as_ref(), visible);
        if visible {
            let (po, pf) = animate_part(part);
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
                for (light_nodes, tag_idx) in [
                    (sd.rlight_nodes, sd.tag_rlight),
                    (sd.glight_nodes, sd.tag_glight),
                ] {
                    if let Some((in_node, out_node)) = light_nodes {
                        let tag = part.anim.tag(tag_idx, po, pf, backlerp);
                        place(&mut nodes, in_node, tag.as_ref(), tag.is_some() && in_range);
                        place(
                            &mut nodes,
                            out_node,
                            tag.as_ref(),
                            tag.is_some() && !in_range,
                        );
                    }
                }
                if let Some(needle_node) = sd.needle_node {
                    let needle = part.anim.tag(sd.tag_needle, po, pf, backlerp).map(|tag| {
                        tag.compose(&TagPose {
                            origin: glam::Vec3::ZERO,
                            axis: angles_to_axis(glam::Vec3::new(0.0, needle_yaw, 0.0)),
                        })
                    });
                    place(&mut nodes, needle_node, needle.as_ref(), needle.is_some());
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
            place(&mut nodes, part.node, leg_pose.as_ref(), leg_pose.is_some());
            if leg_pose.is_some() {
                animate_part(part);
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
        place(&mut nodes, node, pose.as_ref(), pose.is_some());
    }

    let fov_y_deg = (effective_fov.to_radians() * 0.5)
        .tan()
        .mul_add(0.75, 0.0)
        .atan()
        .to_degrees()
        * 2.0;
    let fp_flash_offset = if mounted_tank {
        0.0
    } else {
        first_person_flash_offset(weapon, fov_y_deg, anim_index)
    };
    let flash_tag = content
        .flash_tag
        .map(|tag| offset_tag_forward(tag, fp_flash_offset));
    let draw_1p_flash = if mounted_tank {
        // `cg_weapons.c:2941`: tank mounted MG 1P flash requires `cg_muzzleFlash == 1`.
        scratch.muzzle_flash == 1
    } else {
        should_draw_muzzle_flash(scratch.muzzle_flash, true)
    };
    let flash_on = draw_1p_flash
        && content.has_flash_model
        && (mounted_tank || weapon_draws_muzzle_flash_model(weapon))
        && flash_window;
    // `cent->akimboFire`: `EV_FIRE_WEAPONB` fired the hands' `tag_flash` / `tag_brass`.
    let fire_hand = match direct_shot {
        Some(shot) if shot.hand == etgold_cgame::ShotHand::AkimboLeft => 1,
        Some(shot) if shot.hand == etgold_cgame::ShotHand::Main && !shot.last_shot => 0,
        _ => usize::from(anchors.akimbo_fire(ps.client_num)),
    };
    // `angles[ROLL] = crandom() * 10`.
    let roll = muzzle_flash_roll_deg(now_ms, ps.client_num);
    let flash_pose = |tag: &TagPose| {
        let rolled = tag.compose(&TagPose {
            origin: glam::Vec3::ZERO,
            axis: angles_to_axis(glam::Vec3::new(0.0, 0.0, roll)),
        });
        let scale = if mounted_tank {
            MOUNTED_TANK_FLASH_SCALE
        } else {
            flash_scale_with_old(
                assets.file.first_person.flash_scale,
                scratch.muzzle_flash_old,
            )
        };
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

    let gun = match &gun_local_pose {
        Some(tag) => hand.compose(tag),
        None => hand,
    };
    // The leaned eye can be closer to a wall than the tip of the depth-compressed rig.
    // Scale both the root translation and the mesh about the eye to preserve its projection.
    let clearance = if ps.leanf.abs() > 0.0
        && let (Some(bounds), Some(clip)) = (content.rifle_bounds, clip)
    {
        bounds
            .clearance(clip, et_to_bevy_pos(*eye), tag_pose_to_bevy(&gun))
            .fraction
    } else {
        1.0
    };
    if clearance <= 0.0 {
        rig.hide(&mut nodes);
        return;
    }
    let depth_scale = VIEWMODEL_DEPTH_SCALE.min(clearance);
    if let Ok((mut t, mut v)) = nodes.get_mut(root) {
        t.set_if_neq(Transform {
            translation: et_to_bevy_pos(depth_compress(*eye, hand.origin, depth_scale)),
            rotation: et_axis_to_bevy_rotation(hand.axis),
            scale: Vec3::splat(depth_scale),
        });
        v.set_if_neq(Visibility::Inherited);
    }

    // World-space effects use the uncompressed tag up to the same wall.
    let bevy_muzzle = |pose: TagPose| {
        let origin = if clearance < 1.0 {
            depth_compress(*eye, pose.origin, clearance)
        } else {
            pose.origin
        };
        et_anchor_to_bevy(origin, pose.axis.x_axis)
    };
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
            if let Some(local) = content.mounted_brass {
                return hand.origin + hand.axis * local;
            }
            let tag = content
                .hands
                .as_ref()
                .and_then(|h| h.tag(i, old, cur, backlerp));
            let origin = tag.map_or(hand.origin, |t| hand.compose(&t).origin);
            first_person_brass_point(origin, view_axis, offset)
        });
        let brass_weapon = if mounted_tank {
            mounted_tank_weapon(rig_weapon == MOUNTED_TANK_BROWNING_KEY)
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
