use etgold_cgame::bg_public::EF_MG42_ACTIVE;
use etgold_cgame::cursor_hints::{
    HINT_ACTIVATE, HINT_BAD_USER, HINT_BREAKABLE_DYNAMITE, HINT_BUILD, HINT_COMPLETED,
    HINT_CONSTRUCTIBLE, HINT_DYNAMITE, HINT_FORCENONE, HINT_KNIFE, HINT_LADDER, HINT_NONE,
};
use etgold_cgame::{InterpolatedEntity, WeaponId};
use etgold_physics::DynamicEntityCollider;

use crate::bridge::viewmodels::CrosshairView;
use crate::ui::virtual_screen::VirtualScreen;

use super::cursor_hint::{
    CursorHintInput, CursorHintResolver, cursor_hint_progress, cursor_hint_pulse,
    cursor_hint_visible, resolve_local_cursor_hint,
};
use super::reticle::{
    BLACK, QuadKind, ReticleInputs, ReticleQuad, ScopeStyle, binocular_reticle_quads, centred,
    mortar_reticle_quads, reticle_for, scope_reticle_quads, scope_style, select_reticle_weapon,
};
use super::reticle_nodes::same_reticle_topology;
use super::scope_material::{
    SCOPE_FLAG_SHOW_DOT, SCOPE_FLAG_SHOW_ZOOM_ARC, SCOPE_MODE_BINOC, SCOPE_MODE_SCOPE,
    ScopeReticleUniform, format_compass_bearing, optical_magnification, zoom_progress_fraction,
};
use super::*;

#[test]
fn cursor_hint_icons_match_et_legacy() {
    assert_eq!(cursor_hint_icon(HINT_NONE), HintIcon::None);
    assert_eq!(cursor_hint_icon(HINT_COMPLETED), HintIcon::Keep);
    let HintIcon::Paths(build) = cursor_hint_icon(HINT_CONSTRUCTIBLE) else {
        panic!("constructible has an icon");
    };
    assert_eq!(build, &["gfx/2d/buildHint"]);
    assert_eq!(
        cursor_hint_icon(HINT_BUILD),
        cursor_hint_icon(HINT_CONSTRUCTIBLE)
    );
    assert_eq!(
        cursor_hint_icon(HINT_DYNAMITE),
        cursor_hint_icon(HINT_BREAKABLE_DYNAMITE)
    );
    assert_eq!(
        cursor_hint_icon(HINT_LADDER),
        HintIcon::Paths(&["gfx/2d/ladderHint"])
    );
    // Unknown / activate fall back to the usable hand; legacy art first, stock W:ET second.
    assert_eq!(
        cursor_hint_icon(HINT_ACTIVATE),
        HintIcon::Paths(&["gfx/2d/legacy_usableHint", "gfx/2d/usableHint"])
    );
    assert_eq!(cursor_hint_icon(99), cursor_hint_icon(HINT_BAD_USER));
}

#[test]
fn use_actions_share_the_hand_and_locked_doors_keep_the_lock() {
    use etgold_cgame::cursor_hints::*;
    let hand = cursor_hint_icon(HINT_ACTIVATE);
    for hint in [
        HINT_DOOR,
        HINT_DOOR_ROTATING,
        HINT_BUTTON,
        HINT_MG42,
        HINT_TANK,
        HINT_UNIFORM,
        HINT_WEAPON,
    ] {
        assert_eq!(cursor_hint_icon(hint), hand);
    }
    assert_ne!(cursor_hint_icon(HINT_DOOR_LOCKED), hand);
}

#[test]
fn cursor_hint_progress_fills_and_fades() {
    assert_eq!(cursor_hint_progress(0), None);
    assert_eq!(cursor_hint_progress(255), Some(1.0));
    assert!((cursor_hint_progress(128).unwrap() - 128.0 / 255.0).abs() < 1e-6);
    assert_eq!(cursor_hint_progress(400), Some(1.0));
    assert!(cursor_hint_visible(1000.0, Some(980.0), 50.0));
    assert!(!cursor_hint_visible(1000.0, Some(900.0), 50.0));
    assert!(!cursor_hint_visible(1000.0, None, 50.0));
    // Progress bar colour lerps red -> green.
    let c = lerp_rgba([1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0], 0.25);
    assert_eq!(c, [0.75, 0.25, 0.0, 1.0]);
    let (extra, alpha) = cursor_hint_pulse(0, 1234.0);
    assert_eq!((extra, alpha), (0.0, 1.0));
    let (extra, _) = cursor_hint_pulse(1, 0.0);
    assert!((extra - 5.0).abs() < 1e-4);
    let (extra, _) = cursor_hint_pulse(2, 1450.0);
    assert!((extra - 4.5).abs() < 1e-4);
}

fn inputs(weapon: WeaponId) -> ReticleInputs {
    ReticleInputs {
        alive: true,
        weapon: weapon.as_i32(),
        ..Default::default()
    }
}

#[test]
fn reticle_choice_per_weapon_and_zoom() {
    let mut k43 = inputs(WeaponId::K43Scope);
    assert_eq!(reticle_for(&k43), Reticle::None);
    k43.scoped = true;
    assert_eq!(reticle_for(&k43), Reticle::Scope(ScopeStyle::Post));
    let mut fg = inputs(WeaponId::Fg42Scope);
    fg.scoped = true;
    assert_eq!(reticle_for(&fg), Reticle::Scope(ScopeStyle::Cross));
    fg.scope_style = 3;
    assert_eq!(reticle_for(&fg), Reticle::Scope(ScopeStyle::Dot));
    // Dead (not following) or third person: nothing.
    k43.alive = false;
    assert_eq!(reticle_for(&k43), Reticle::None);
    let mut binoc = inputs(WeaponId::Binoculars);
    binoc.binoculars = true;
    assert_eq!(reticle_for(&binoc), Reticle::Binoculars);
    binoc.third_person = true;
    assert_eq!(reticle_for(&binoc), Reticle::None);
    let mut mortar = inputs(WeaponId::MortarSet);
    assert_eq!(reticle_for(&mortar), Reticle::Mortar);
    mortar.weaponstate = WEAPON_RAISING;
    assert_eq!(reticle_for(&mortar), Reticle::None);
    assert_eq!(reticle_for(&inputs(WeaponId::Mortar)), Reticle::None);
    // Mounted MG while "zoomed": no scope.
    let mut mg = inputs(WeaponId::K43Scope);
    mg.scoped = true;
    mg.e_flags = EF_MG42_ACTIVE;
    assert_eq!(reticle_for(&mg), Reticle::None);
    assert_eq!(scope_style(0, Some(WeaponId::Thompson)), ScopeStyle::Plain);
    assert_eq!(scope_style(2, Some(WeaponId::Fg42Scope)), ScopeStyle::Post);
}

#[test]
fn scope_reticle_is_full_screen() {
    let q = scope_reticle_quads(
        ScopeStyle::Post,
        1920.0,
        1080.0,
        2.0,
        2.0,
        BLACK,
        BLACK,
        true,
    );
    let img = q
        .iter()
        .find(|q| q.kind == QuadKind::Image(RETICLE_SCOPE))
        .unwrap();
    assert!((img.rect.h - 1080.0).abs() < 1e-3);
    assert!((img.rect.x + img.rect.w * 0.5 - 960.0).abs() < 1e-3);
    // Masks cover both sides up to the screen edges.
    let left = &q[q.len() - 3];
    let right = &q[q.len() - 2];
    assert!((left.rect.w - img.rect.x).abs() < 1e-3);
    assert!((right.rect.x + right.rect.w - 1920.0).abs() < 1e-3);
    // Post style: left / right posts + bottom post; dot omitted when colours match.
    assert_eq!(q.iter().filter(|q| q.kind == QuadKind::Fill).count(), 4 + 2);
    let ring = scope_reticle_quads(
        ScopeStyle::Plain,
        800.0,
        600.0,
        2.0,
        2.0,
        BLACK,
        BLACK,
        false,
    );
    assert!(ring.iter().any(|q| q.kind == QuadKind::Ring));
    // Binocular reticle preserves 4:3 aspect with black pillar-box side masks on widescreen.
    for (vw, vh, expect_masks) in [
        (1024.0, 768.0, false),
        (1280.0, 720.0, true),
        (1920.0, 1080.0, true),
        (2560.0, 1080.0, true),
    ] {
        let binoc = binocular_reticle_quads(vw, vh, true);
        let img = binoc
            .iter()
            .find(|q| q.kind == QuadKind::Image(RETICLE_BINOC))
            .expect("binoc image quad");
        assert!((img.rect.w / img.rect.h - 4.0 / 3.0).abs() < 1e-3);
        assert!((img.rect.h - vh).abs() < 1e-3);
        assert!((img.rect.x + img.rect.w * 0.5 - vw * 0.5).abs() < 1e-2);
        if expect_masks {
            let left = &binoc[0];
            let right = &binoc[1];
            assert!((left.rect.w - img.rect.x).abs() < 1e-2);
            assert!((right.rect.x - (img.rect.x + img.rect.w)).abs() < 1e-2);
            assert!((right.rect.x + right.rect.w - vw).abs() < 1e-2);
            assert_eq!(binoc.len(), 11);
        } else {
            assert!((img.rect.x).abs() < 1e-3);
            assert_eq!(binoc.len(), 9);
        }
    }
    let none = crate::ui::hud_extras::MortarReticleMarkers::default();
    let mortar = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &none, true);
    assert!(mortar.iter().any(|q| matches!(q.kind, QuadKind::Text(..))));
}

#[test]
fn mortar_reticle_markers_keep_topology_and_show_extremes() {
    use crate::ui::hud_extras::MortarReticleMarkers;
    let none = MortarReticleMarkers::default();
    let empty = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &none, true);
    let marked = MortarReticleMarkers {
        mounted_angles: Some((0.0, 90.0)),
        last_fire: Some((-10.0, 100.0, 1.0)),
        requests: vec![(90.0, 1.0), (270.0, 0.5)],
    };
    let full = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &marked, true);
    assert!(same_reticle_topology(&empty, &full));
    let extends = [0.77, 0.73, 0.1, 1.0];
    let vs = VirtualScreen::new(1280.0, 720.0, 1.0);
    // Aiming straight at the deploy yaw: the yaw extremes sit 90 units either side.
    let right = centred(&vs, VRect::new(230.0, 252.0, 2.0, 18.0));
    let left = centred(&vs, VRect::new(410.0, 252.0, 2.0, 18.0));
    let marks: Vec<_> = full.iter().filter(|q| q.color == extends).collect();
    assert!(marks.iter().any(|q| (q.rect.x - right.x).abs() < 0.5));
    assert!(marks.iter().any(|q| (q.rect.x - left.x).abs() < 0.5));
    // Last fire mark (red) and a visible in-range target plus an out-of-range arrow.
    assert!(full.iter().any(|q| q.color == [0.77, 0.1, 0.1, 1.0]));
    let targets = full
        .iter()
        .filter(
            |q| matches!(q.kind, QuadKind::Image(p) if p == crate::ui::hud_extras::MORTAR_TARGET),
        )
        .filter(|q| q.color[3] > 0.0)
        .count();
    assert_eq!(targets, 1);
    let arrows = full
        .iter()
        .filter(|q| matches!(q.kind, QuadKind::Image(p) if p == crate::ui::hud_extras::MORTAR_TARGET_ARROW))
        .filter(|q| q.color[3] > 0.0)
        .count();
    assert_eq!(arrows, 1);
    assert!(empty.iter().filter(|q| q.color == extends).count() == 0);
}

#[test]
fn breath_bar_math() {
    assert_eq!(breath_fraction(HOLDBREATHTIME), 1.0);
    assert_eq!(breath_fraction(6000), 0.5);
    assert_eq!(breath_fraction(-5), 0.0);
    assert!(!breath_visible(1, 100, HOLDBREATHTIME));
    assert!(breath_visible(1, 100, 11_000));
    assert!(!breath_visible(TEAM_SPECTATOR, 100, 0));
    assert!(!breath_visible(2, 0, 0));
    let c = lerp_rgba(
        [1.0, 0.1, 0.0, 0.5],
        [0.0, 0.1, 1.0, 0.5],
        breath_fraction(6000),
    );
    assert_eq!(c, [0.5, 0.1, 0.5, 0.5]);
}

#[test]
fn powerup_and_objective_icons() {
    let mut pw = [0; 16];
    assert_eq!(powerup_icon(&pw, 1, 0), None);
    pw[PW_INVULNERABLE] = 5000;
    assert_eq!(powerup_icon(&pw, 1, 0), Some(("sprites/shield", false)));
    assert_eq!(powerup_icon(&pw, 1, PMF_LIMBO), None);
    pw[PW_ADRENALINE] = 9000;
    assert_eq!(powerup_icon(&pw, 1, 0), Some(("gfx/hud/adrenaline", true)));
    pw[PW_OPS_DISGUISED] = 1;
    assert_eq!(
        powerup_icon(&pw, TEAM_AXIS, 0),
        Some(("sprites/uniform_allied_hud", false))
    );
    assert_eq!(
        powerup_icon(&pw, 2, 0),
        Some(("sprites/uniform_axis_hud", false))
    );
    // Carrying the objective wins.
    pw[PW_REDFLAG as usize] = 1;
    assert_eq!(powerup_icon(&pw, 2, 0), Some(("sprites/objective", false)));
    assert_eq!(powerup_icon(&pw, TEAM_SPECTATOR, 0), None);
}

#[test]
fn weapon_icon_flash() {
    let main = [1.0, 1.0, 1.0, 0.8];
    assert_eq!(
        weapon_flash_color(1, WEAPON_FIRING, main),
        [1.0, 0.0, 0.0, 0.8]
    );
    assert_eq!(
        weapon_flash_color(1, WEAPON_RELOADING, main),
        [1.0, 1.0, 0.0, 0.8]
    );
    assert_eq!(
        weapon_flash_color(1, WEAPON_RAISING, main),
        [1.0, 1.0, 0.0, 0.8]
    );
    assert_eq!(weapon_flash_color(1, 0, main), main);
    assert_eq!(weapon_flash_color(0, WEAPON_FIRING, main), main);
}

#[test]
fn overlay_art_is_preloaded() {
    let paths = overlay_image_paths();
    assert!(paths.contains(&"gfx/2d/buildHint"));
    assert!(paths.contains(&"gfx/2d/usableHint"));
    assert!(paths.contains(&RETICLE_SCOPE));
    assert!(paths.contains(&"sprites/objective"));
}

fn hint_input(now_ms: f64, server_hint: i32, server_hint_val: i32) -> CursorHintInput {
    CursorHintInput {
        active: true,
        now_ms,
        hints_enabled: true,
        fade_ms: 50,
        hint_alpha: 1.0,
        team: 2,
        health: 100,
        client_num: 1,
        server_hint,
        server_hint_val,
        local_fallback: None,
    }
}

#[test]
fn cursor_hint_resolver_retains_progress_through_fade_and_handles_special_cases() {
    let mut r = CursorHintResolver::default();
    // Active server build hint with ~50% progress.
    let out = r.update(&hint_input(1000.0, HINT_CONSTRUCTIBLE, 128));
    assert!(out.visible);
    assert_eq!(out.icon_paths, Some(&["gfx/2d/buildHint"][..]));
    assert!((out.progress.unwrap() - 128.0 / 255.0).abs() < 1e-6);
    assert_eq!(out.text, "50");

    // Ordinary loss (`HINT_NONE`): retains icon, progress, and text within `cg_cursorHintsFade`.
    let faded = r.update(&hint_input(1030.0, HINT_NONE, 0));
    assert!(faded.visible);
    assert_eq!(faded.icon_paths, Some(&["gfx/2d/buildHint"][..]));
    assert!((faded.progress.unwrap() - 128.0 / 255.0).abs() < 1e-6);
    assert_eq!(faded.text, "50");

    // Past `cg_cursorHintsFade`: hidden cleanly.
    let expired = r.update(&hint_input(1050.0, HINT_NONE, 0));
    assert!(!expired.visible);
    assert!(expired.icon_paths.is_none());
    assert!(expired.progress.is_none());
    assert!(expired.text.is_empty());

    // `HINT_COMPLETED` preserves the previous icon while updating progress.
    let _ = r.update(&hint_input(2000.0, HINT_DYNAMITE, 200));
    let done = r.update(&hint_input(2010.0, HINT_COMPLETED, 255));
    assert!(done.visible);
    assert_eq!(done.icon_paths, Some(&["gfx/2d/dynamiteHint"][..]));
    assert_eq!(done.progress, Some(1.0));
    assert_eq!(done.text, "100");

    // Explicit `HINT_FORCENONE` suppresses immediately and ignores local fallback.
    let mut forced = hint_input(2020.0, HINT_FORCENONE, 0);
    forced.local_fallback = Some((HINT_LADDER, 50));
    let suppressed = r.update(&forced);
    assert!(!suppressed.visible);
    assert!(suppressed.icon_paths.is_none());
    assert!(suppressed.progress.is_none());
    assert!(suppressed.text.is_empty());

    // Disabling `cg_cursorHints` suppresses icon, bar, and text.
    let _ = r.update(&hint_input(3000.0, HINT_BUILD, 128));
    let mut disabled = hint_input(3010.0, HINT_BUILD, 128);
    disabled.hints_enabled = false;
    let off = r.update(&disabled);
    assert!(!off.visible && off.progress.is_none() && off.text.is_empty());

    // Spectators clear and suppress hints.
    let _ = r.update(&hint_input(4000.0, HINT_BUILD, 128));
    let mut spec = hint_input(4010.0, HINT_NONE, 0);
    spec.team = TEAM_SPECTATOR;
    let spec_out = r.update(&spec);
    assert!(!spec_out.visible && spec_out.icon_paths.is_none());

    // Session change resets cached hint so nothing leaks across maps/disconnects.
    let _ = r.update(&hint_input(5000.0, HINT_BUILD, 180));
    let mut inactive = hint_input(5010.0, HINT_NONE, 0);
    inactive.active = false;
    assert!(!r.update(&inactive).visible);
    let rejoined = r.update(&hint_input(5020.0, HINT_NONE, 0));
    assert!(!rejoined.visible && rejoined.icon_paths.is_none() && rejoined.text.is_empty());

    // Local fallback applies only when server sends `HINT_NONE`.
    let mut fallback = hint_input(6000.0, HINT_NONE, 0);
    fallback.local_fallback = Some((HINT_LADDER, 50));
    let fb_out = r.update(&fallback);
    assert!(fb_out.visible);
    assert_eq!(fb_out.icon_paths, Some(&["gfx/2d/ladderHint"][..]));
}

#[test]
fn local_cursor_hint_knife_fallback_checks_backstab_range_and_first_person() {
    let view = CrosshairView {
        origin: glam::Vec3::new(0.0, 0.0, 20.0),
        angles_deg: glam::Vec3::ZERO,
        third_person: false,
    };
    let target_ent = InterpolatedEntity {
        number: 4,
        e_type: 1,
        e_flags: 0,
        origin: glam::Vec3::new(40.0, 0.0, 0.0),
        angles: glam::Vec3::ZERO, // facing +X (same as attacker -> from behind)
        velocity: glam::Vec3::ZERO,
        inline_model_index: None,
        model_index: 0,
        weapon: 0,
        client_num: 4,
        team_num: 1,
        teleported: false,
        state: etgold_net::EntityState::default(),
    };
    let collider = DynamicEntityCollider::TempBox {
        entity_num: 4,
        origin: target_ent.origin,
        mins: glam::Vec3::new(-18.0, -18.0, -24.0),
        maxs: glam::Vec3::new(18.0, 18.0, 48.0),
        contents: etgold_physics::CONTENTS_BODY,
    };
    let entities = [target_ent.clone()];
    // Knife within 48 units from behind -> HINT_KNIFE with 100 ms fade.
    assert_eq!(
        resolve_local_cursor_hint(
            view,
            WeaponId::Knife.as_i32(),
            0,
            0.0,
            50,
            None,
            &entities,
            &[collider],
        ),
        Some((HINT_KNIFE, CH_KNIFE_FADE_MS))
    );
    // Third person never runs local fallbacks.
    let mut third = view;
    third.third_person = true;
    assert_eq!(
        resolve_local_cursor_hint(
            third,
            WeaponId::Knife.as_i32(),
            0,
            0.0,
            50,
            None,
            &entities,
            &[collider],
        ),
        None
    );
    // Target facing attacker (yaw 180) does not trigger backstab knife hint.
    let mut facing_ent = target_ent;
    facing_ent.angles.y = 180.0;
    assert_eq!(
        resolve_local_cursor_hint(
            view,
            WeaponId::Knife.as_i32(),
            0,
            0.0,
            50,
            None,
            &[facing_ent],
            &[collider],
        ),
        None
    );
}

#[test]
fn scope_reticle_uses_weapon_select_and_right_mortar_arrow_mirrors_horizontally() {
    // local player scoping into K43 uses `weapon_select` (`K43Scope`) before
    // `pred.weapon` finishes switching from `K43`.
    let local_weapon = select_reticle_weapon(
        true,
        false,
        WeaponId::K43.as_i32(),
        WeaponId::K43.as_i32(),
        WeaponId::K43Scope.as_i32(),
    );
    assert_eq!(local_weapon, WeaponId::K43Scope.as_i32());
    assert_eq!(
        reticle_for(&ReticleInputs {
            scoped: true,
            alive: true,
            weapon: local_weapon,
            ..Default::default()
        }),
        Reticle::Scope(ScopeStyle::Post)
    );
    // Following / demo playback uses `snap_weapon`.
    let follow_weapon = select_reticle_weapon(
        true,
        true,
        WeaponId::GarandScope.as_i32(),
        WeaponId::Garand.as_i32(),
        WeaponId::Thompson.as_i32(),
    );
    assert_eq!(follow_weapon, WeaponId::GarandScope.as_i32());

    // Right-side off-axis mortar request arrow is horizontally flipped (`flip_x == true`),
    // while the left-side arrow stays unflipped (`flip_x == false`).
    use crate::ui::hud_extras::{MORTAR_TARGET_ARROW, MortarReticleMarkers};
    let markers = MortarReticleMarkers {
        mounted_angles: Some((0.0, 90.0)),
        last_fire: None,
        // One request left of traverse (`160`), one request right of traverse (`20`).
        requests: vec![(160.0, 1.0), (20.0, 1.0)],
    };
    let quads = mortar_reticle_quads(1280.0, 720.0, 90.0, 0.0, &markers, true);
    let arrows: Vec<&ReticleQuad> = quads
        .iter()
        .filter(|q| q.kind == QuadKind::Image(MORTAR_TARGET_ARROW))
        .collect();
    assert_eq!(arrows.len(), 2);
    assert!(
        arrows[0].color[3] > 0.0 && !arrows[0].flip_x,
        "left arrow points left"
    );
    assert!(
        arrows[1].color[3] > 0.0 && arrows[1].flip_x,
        "right arrow mirrors to point right"
    );
}

#[test]
fn gpu_scope_optics_uniform_and_readout_math() {
    // Optical magnification grows monotonically as zoom FOV narrows.
    let wide = optical_magnification(90.0, 32.0);
    let mid = optical_magnification(90.0, 20.0);
    let tight = optical_magnification(90.0, 4.0);
    assert!(wide > 3.0 && mid > wide && tight > mid);
    assert!(optical_magnification(f32::NAN, 0.0).is_finite());

    // Variable zoom applies to K43, Garand, and Binoculars; FG42 is fixed-zoom.
    assert_eq!(
        zoom_progress_fraction(Some(WeaponId::K43Scope), 32.0),
        Some(0.0)
    );
    assert_eq!(
        zoom_progress_fraction(Some(WeaponId::GarandScope), 4.0),
        Some(1.0)
    );
    let half = zoom_progress_fraction(Some(WeaponId::Binoculars), 18.0).unwrap();
    assert!((half - 0.5).abs() < 1e-4);
    assert_eq!(
        zoom_progress_fraction(Some(WeaponId::Fg42Scope), 20.0),
        None
    );

    // Compass bearing matches Q3 yaw-to-North convention (90° yaw = North 000°).
    assert_eq!(format_compass_bearing(90.0), "N 000°");
    assert_eq!(format_compass_bearing(0.0), "E 090°");
    assert_eq!(format_compass_bearing(270.0), "S 180°");
    assert_eq!(format_compass_bearing(180.0), "W 270°");

    // Post style omits center dot when dot color matches reticle color, enables when distinct.
    let post_same = ScopeReticleUniform::for_scope(
        ScopeStyle::Post,
        1920.0,
        1080.0,
        2.0,
        2.0,
        BLACK,
        BLACK,
        0.25,
        Some(0.5),
    );
    assert_eq!(post_same.mode_style_flags.x, SCOPE_MODE_SCOPE);
    assert_eq!(post_same.mode_style_flags.y, 2);
    assert_eq!(post_same.mode_style_flags.z & SCOPE_FLAG_SHOW_DOT, 0);
    assert_ne!(post_same.mode_style_flags.z & SCOPE_FLAG_SHOW_ZOOM_ARC, 0);
    assert!((post_same.optics.x - 0.25).abs() < 1e-6);

    let post_dot = ScopeReticleUniform::for_scope(
        ScopeStyle::Post,
        1920.0,
        1080.0,
        2.0,
        3.0,
        BLACK,
        [1.0, 0.0, 0.0, 1.0],
        0.0,
        None,
    );
    assert_ne!(post_dot.mode_style_flags.z & SCOPE_FLAG_SHOW_DOT, 0);
    assert_eq!(post_dot.mode_style_flags.z & SCOPE_FLAG_SHOW_ZOOM_ARC, 0);

    let binoc = ScopeReticleUniform::for_binoculars(1920.0, 1080.0, Some(0.4));
    assert_eq!(binoc.mode_style_flags.x, SCOPE_MODE_BINOC);
    assert_ne!(binoc.mode_style_flags.z & SCOPE_FLAG_SHOW_ZOOM_ARC, 0);
}
