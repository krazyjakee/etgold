use super::*;

#[test]
fn difficulty_0_to_6_tiers_scale_monotonically_and_preserve_omnibot_ids() {
    assert_eq!(BotDifficulty::ALL.len(), 7);
    for (idx, &tier) in BotDifficulty::ALL.iter().enumerate() {
        assert_eq!(tier.as_i32(), idx as i32);
        assert_eq!(BotDifficulty::from_i32(idx as i32), tier);
    }
    assert_eq!(BotDifficulty::from_i32(-5), BotDifficulty::Novice);
    assert_eq!(BotDifficulty::from_i32(99), BotDifficulty::Insane);
    assert_eq!(BotDifficulty::default(), BotDifficulty::Hard);

    for pair in BotDifficulty::ALL.windows(2) {
        assert!(pair[1].max_turn_deg_per_sec() > pair[0].max_turn_deg_per_sec());
        assert!(pair[1].sprint_min_distance() < pair[0].sprint_min_distance());
    }
}

#[test]
fn difficulty_mode_handles_negative_one_random_and_profile_bounds() {
    assert_eq!(
        BotDifficultyMode::from_i32(-1),
        BotDifficultyMode::PerBotRandom
    );
    assert_eq!(BotDifficultyMode::PerBotRandom.as_i32(), -1);
    assert_eq!(
        BotDifficultyMode::from_i32(4),
        BotDifficultyMode::Fixed(BotDifficulty::Expert)
    );
    assert_eq!(
        BotDifficultyMode::Fixed(BotDifficulty::Normal)
            .resolve_for_bot(42, Some((BotDifficulty::Expert, BotDifficulty::Insane)),),
        BotDifficulty::Normal
    );

    let mut seen_distinct = std::collections::HashSet::new();
    for seed in 0..32u64 {
        let resolved = BotDifficultyMode::PerBotRandom
            .resolve_for_bot(seed, Some((BotDifficulty::Normal, BotDifficulty::Expert)));
        assert!((BotDifficulty::Normal..=BotDifficulty::Expert).contains(&resolved));
        seen_distinct.insert(resolved);
    }
    assert!(
        seen_distinct.len() >= 2,
        "per-bot random mode must vary across seeds"
    );
}

#[test]
fn moveskill_0_to_4_scales_strafing_crouch_sprint_jump_and_evasion() {
    assert_eq!(BotMoveSkill::ALL.len(), 5);
    for (idx, &skill) in BotMoveSkill::ALL.iter().enumerate() {
        assert_eq!(skill.as_i32(), idx as i32);
        assert_eq!(BotMoveSkill::from_i32(idx as i32), skill);
    }

    let p0 = BotMoveSkill::None.profile();
    let p1 = BotMoveSkill::Basic.profile();
    let p2 = BotMoveSkill::Tactical.profile();
    let p3 = BotMoveSkill::Agile.profile();
    let p4 = BotMoveSkill::Evasive.profile();

    assert!(!p0.strafe_enabled && !p0.crouch_dodge_enabled && !p0.sprint_jump_enabled);
    assert!(p1.strafe_enabled && !p1.crouch_dodge_enabled && !p1.sprint_jump_enabled);
    assert!(p2.strafe_enabled && p2.crouch_dodge_enabled && !p2.sprint_strafe_enabled);
    assert!(p3.strafe_enabled && p3.crouch_dodge_enabled && p3.sprint_jump_enabled);
    assert!(p4.strafe_period_ms < p3.strafe_period_ms);
    assert!(p4.sprint_jump_period_ms < p3.sprint_jump_period_ms);
    assert!(p4.evasion_reaction_scale > p3.evasion_reaction_scale);
    assert!(p3.evasion_reaction_scale > p2.evasion_reaction_scale);
    assert!(p2.evasion_reaction_scale > p1.evasion_reaction_scale);
    assert!(p1.evasion_reaction_scale > p0.evasion_reaction_scale);
}
