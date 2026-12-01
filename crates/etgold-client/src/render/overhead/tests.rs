use super::*;

fn player_sprites(viewer: &SpriteViewer, target: SpriteTargetRef) -> Vec<OverheadIconSlot> {
    let mut icons = Vec::new();
    player_sprites_into(viewer, target, &mut icons);
    icons
}

fn viewer(team: Team, class: PlayerClass, health: i32) -> SpriteViewer {
    SpriteViewer {
        team,
        class: Some(class),
        health,
    }
}

#[test]
fn sprite_order_follows_cg_player_sprites() {
    let medic = viewer(Team::Allies, PlayerClass::Medic, 100);
    let target = SpriteTargetRef {
        team: Team::Allies,
        e_flags: EF_DEAD | EF_CONNECTION | EF_TALK,
        powerups: (1 << PW_INVULNERABLE) | (1 << PW_OPS_DISGUISED),
        voice_sprite: Some(VOICE_MEDIC_SHADER),
        head_visible: false,
    };
    assert_eq!(
        player_sprites(&medic, target),
        vec![
            OverheadIconSlot::Invulnerable,
            OverheadIconSlot::Revive,
            OverheadIconSlot::Disconnect,
            OverheadIconSlot::Voice,
            OverheadIconSlot::Talk,
            OverheadIconSlot::Disguised,
        ]
    );
}

#[test]
fn revive_needs_a_living_teammate_medic() {
    let wounded = SpriteTargetRef {
        team: Team::Allies,
        e_flags: EF_DEAD,
        ..default()
    };
    assert_eq!(
        player_sprites(&viewer(Team::Allies, PlayerClass::Medic, 50), wounded),
        vec![OverheadIconSlot::Revive]
    );
    assert!(player_sprites(&viewer(Team::Allies, PlayerClass::Medic, 0), wounded).is_empty());
    assert!(
        player_sprites(&viewer(Team::Allies, PlayerClass::Soldier, 50), wounded).is_empty()
    );
    assert!(player_sprites(&viewer(Team::Axis, PlayerClass::Medic, 50), wounded).is_empty());
}

#[test]
fn voice_and_disguise_only_for_teammates() {
    let enemy = SpriteTargetRef {
        team: Team::Axis,
        e_flags: EF_TALK,
        powerups: 1 << PW_OPS_DISGUISED,
        voice_sprite: Some("sprites/voiceChat"),
        head_visible: false,
    };
    assert!(
        player_sprites(&viewer(Team::Allies, PlayerClass::Soldier, 100), enemy).is_empty()
    );
    // Enemy flag carrier only shows when the head is visible.
    let carrier = SpriteTargetRef {
        powerups: 1 << PW_REDFLAG,
        head_visible: true,
        ..enemy
    };
    assert_eq!(
        player_sprites(&viewer(Team::Allies, PlayerClass::Soldier, 100), carrier),
        vec![OverheadIconSlot::Objective]
    );
}

#[test]
fn spectators_see_connection_then_stop() {
    let spec = SpriteViewer {
        team: Team::Spectator,
        class: None,
        health: 0,
    };
    let target = SpriteTargetRef {
        team: Team::Axis,
        e_flags: EF_CONNECTION | EF_TALK,
        powerups: 1 << PW_INVULNERABLE,
        ..default()
    };
    assert_eq!(
        player_sprites(&spec, target),
        vec![OverheadIconSlot::Disconnect]
    );
}

#[test]
fn slots_stack_in_a_three_by_three_grid() {
    assert_eq!(sprite_slot_offset(0, 56.0, false), Some((0.0, 56.0)));
    assert_eq!(sprite_slot_offset(1, 56.0, false), Some((-13.0, 56.0)));
    assert_eq!(sprite_slot_offset(4, 8.0, false), Some((-13.0, 21.0)));
    assert_eq!(sprite_slot_offset(8, 56.0, true), Some((13.0, 64.0)));
    assert_eq!(sprite_slot_offset(9, 56.0, false), None);
    assert_eq!(icon_height(false, true), 8.0);
    assert_eq!(icon_height(true, true), 56.0);
}

#[test]
fn max_health_matches_cg_get_player_max_health() {
    assert_eq!(player_max_health(0, 0, false), 100);
    assert_eq!(player_max_health(2, 0, false), 120);
    assert_eq!(player_max_health(5, 0, false), 125);
    assert_eq!(player_max_health(1, 3, false), 125);
    assert_eq!(player_max_health(1, 0, true), 123);
}

#[test]
fn medic_call_lasts_until_healed() {
    let mut s = OverheadVoiceSprites::default();
    s.start(3, VOICE_MEDIC_SHADER, 12_000, 0.0, false);
    assert_eq!(s.active(3, 11.0), Some(VOICE_MEDIC_SHADER));
    assert_eq!(s.active(3, 12.5), None);
    s.update_medic_call(3, 60, 100, 1.0);
    assert!(s.active(3, 2.0).is_some());
    s.update_medic_call(3, 100, 100, 2.0);
    assert!(s.active(3, 2.0).is_none());

    // Called at full health: kept until health dips and recovers.
    s.start(4, VOICE_MEDIC_SHADER, 12_000, 0.0, true);
    s.update_medic_call(4, 100, 100, 1.0);
    assert!(s.active(4, 1.5).is_some());
    s.update_medic_call(4, 80, 100, 2.0);
    s.update_medic_call(4, 100, 100, 3.0);
    assert!(s.active(4, 3.5).is_none());
}

#[test]
fn dynamic_icons_scale_with_player_spacing() {
    let p = glam::Vec3::ZERO;
    let near = glam::Vec3::new(100.0, 0.0, 500.0); // height ignored
    let far = glam::Vec3::new(1000.0, 0.0, 0.0);
    assert!((player_distance_scaling(p, [far], 400, 0.5, 1.0) - 1.0).abs() < 1e-6);
    assert!(
        (player_distance_scaling(p, [glam::Vec3::new(300.0, 0.0, 0.0)], 400, 0.5, 1.0) - 0.75)
            .abs()
            < 1e-6
    );
    assert!((player_distance_scaling(p, [far, near], 400, 0.5, 1.0) - 0.5).abs() < 1e-6);
    assert!((player_distance_scaling(p, [near], 0, 0.5, 1.0) - 1.0).abs() < 1e-6);
    let off = DynamicIconCvars::default();
    assert!((off.icon_scale(p, [near]) - 1.0).abs() < 1e-6);
    let on = DynamicIconCvars {
        enabled: true,
        ..default()
    };
    assert!((on.icon_scale(p, [near]) - 0.5).abs() < 1e-6);
}

#[test]
fn tactical_smoke_occludes_overhead_markers_on_blocked_sightline() {
    use crate::vfx::{COVERT_SMOKE_CORE_OPACITY, SmokeKind};

    let smoke = ActiveSmokePlume {
        kind: SmokeKind::CovertSmoke,
        center: Vec3::new(0.0, 56.0, -250.0),
        occlusion_radius: 120.0,
        core_opacity: COVERT_SMOKE_CORE_OPACITY,
        elapsed_sec: 3.0,
        duration_sec: 15.0,
    };
    let eye = Vec3::new(0.0, 56.0, 0.0);
    let marker_behind = Vec3::new(0.0, 56.0, -500.0);
    let marker_inside = Vec3::new(20.0, 56.0, -250.0);
    let marker_clear = Vec3::new(300.0, 56.0, -500.0);

    assert!(smoke_occludes_sightline(&[smoke], eye, marker_behind));
    assert!(smoke_occludes_sightline(&[smoke], eye, marker_inside));
    assert!(!smoke_occludes_sightline(&[smoke], eye, marker_clear));
}
