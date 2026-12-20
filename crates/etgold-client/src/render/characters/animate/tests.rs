use bevy::prelude::*;

use super::attachments::{
    PLAYER_IMPOSTOR_FEET_Y, player_impostor_color, player_impostor_transform,
    resolve_native_tier_settings, should_use_player_impostor,
};
use crate::hardware_profile::{HardwareProfileState, HardwareTier};
use crate::render::characters::budget::{
    CharacterAnimLod, CharacterAnimLodBudget, RigView, character_pose_key_for_lod,
};
use crate::render::presets::{RenderSettings, VisualPreset};

fn profile_for(tier: HardwareTier) -> HardwareProfileState {
    let mut state = HardwareProfileState::default();
    state.recommendation.tier = tier;
    state
}

#[test]
fn runtime_native_tier_settings_honor_preset_and_tier_budgets() {
    let high_prof = profile_for(HardwareTier::High);
    let low_prof = profile_for(HardwareTier::Low);

    let etgold = RenderSettings::with_preset(VisualPreset::EtGold);
    let classic = RenderSettings::with_preset(VisualPreset::Classic);

    let high_etgold = resolve_native_tier_settings(Some(&high_prof), Some(&etgold));
    let high_classic = resolve_native_tier_settings(Some(&high_prof), Some(&classic));
    let low_etgold = resolve_native_tier_settings(Some(&low_prof), Some(&etgold));

    assert_eq!(high_etgold.max_smooth_anim_characters, 16);
    assert!(!high_etgold.player_impostors_enabled);
    assert!(high_classic.max_smooth_anim_characters <= 8);
    assert!(low_etgold.player_impostors_enabled);
    assert_eq!(low_etgold.max_smooth_anim_characters, 6);
}

#[test]
fn distant_runner_leaves_idle_billboard_and_keeps_changing_pose() {
    use etgold_models::LerpFrame;

    for tier in [HardwareTier::Software, HardwareTier::Low] {
        let budget = CharacterAnimLodBudget::from_tier(tier);
        let distant = budget.classify_distance(budget.freeze_distance + 100.0);
        let billboard = |lod| {
            should_use_player_impostor(lod, budget.impostor_silhouette, false, false, false)
        };
        assert!(billboard(distant.for_locomotion(false, true)));
        let running = distant.for_locomotion(false, false);
        assert!(!billboard(running));
        assert_eq!(running, CharacterAnimLod::Throttled);
        let pose = |frame| {
            let legs = LerpFrame {
                frame,
                old_frame: frame - 1,
                ..default()
            };
            character_pose_key_for_lod(
                &legs,
                &legs,
                glam::Vec3::ZERO,
                RigView::FULL,
                false,
                running,
                false,
                budget.impostor_silhouette,
            )
        };
        assert_ne!(pose(5), pose(7));
    }
}

#[test]
fn low_tier_selects_impostor_billboard_only_for_frozen_distant_live_players() {
    // Low tier with impostors enabled beyond freeze_distance -> billboard impostor active.
    assert!(should_use_player_impostor(
        CharacterAnimLod::Frozen,
        true,
        false,
        false,
        false
    ));
    // Mid/High tiers (`impostors_enabled == false`) keep skeletal frozen silhouette.
    assert!(!should_use_player_impostor(
        CharacterAnimLod::Frozen,
        false,
        false,
        false,
        false
    ));
    // Near/mid players, previews, smooth override, and ragdolls stay skeletal.
    assert!(!should_use_player_impostor(
        CharacterAnimLod::Throttled,
        true,
        false,
        false,
        false
    ));
    assert!(!should_use_player_impostor(
        CharacterAnimLod::Full,
        true,
        false,
        false,
        false
    ));
    assert!(!should_use_player_impostor(
        CharacterAnimLod::Frozen,
        true,
        true,
        false,
        false
    ));
    assert!(!should_use_player_impostor(
        CharacterAnimLod::Frozen,
        true,
        false,
        true,
        false
    ));
    assert!(!should_use_player_impostor(
        CharacterAnimLod::Frozen,
        true,
        false,
        false,
        true
    ));
}

#[test]
fn impostor_billboard_faces_camera_horizontally_and_flattens_when_dead() {
    let standing = player_impostor_transform(
        Vec3::new(0.0, 0.0, 0.0),
        Quat::IDENTITY,
        Vec3::new(500.0, 120.0, 0.0),
        false,
    );
    assert_eq!(
        standing.translation,
        Vec3::new(0.0, PLAYER_IMPOSTOR_FEET_Y, 0.0)
    );
    assert_eq!(standing.scale, Vec3::ONE);
    // Quad normal (+Z) rotates to point along +X toward the camera horizontally.
    let normal = standing.rotation * Vec3::Z;
    assert!((normal - Vec3::X).length() < 1e-4, "normal={normal:?}");

    let dead =
        player_impostor_transform(Vec3::ZERO, Quat::IDENTITY, Vec3::new(0.0, 0.0, 500.0), true);
    assert!(dead.scale.y < 0.5);
    assert_ne!(player_impostor_color(1), player_impostor_color(2));
}
