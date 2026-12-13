//! Omni-Bot difficulty tiers (`0..=6`), per-bot random difficulty mode, and independent combat
//! movement skill (`bot_moveskill`, `0..=4`).

/// Minimum Omni-Bot difficulty tier (`0` = Novice).
pub const MIN_BOT_DIFFICULTY_TIER: i32 = 0;

/// Maximum Omni-Bot difficulty tier (`6` = Insane).
pub const MAX_BOT_DIFFICULTY_TIER: i32 = 6;

/// Full Omni-Bot `0..=6` difficulty tier controlling steering, reaction latency, aim tracking
/// inertia, error cones, burst discipline, FOV, and target memory span.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotDifficulty {
    /// Tier 0: beginner — slow reaction, wide spread, narrow FOV, basic movement.
    Novice = 0,
    /// Tier 1: casual — relaxed aim tracking and cautious engagement.
    Easy = 1,
    /// Tier 2: standard — balanced human-like awareness and recoil control.
    Normal = 2,
    /// Tier 3 (Omni-Bot default): capable public-server combatant.
    #[default]
    Hard = 3,
    /// Tier 4: experienced player with brisk tracking and disciplined bursts.
    Expert = 4,
    /// Tier 5: veteran/master with sharp memory and tight aim discipline.
    Master = 5,
    /// Tier 6: competitive ceiling — fast reaction, tight error cone, full lead.
    Insane = 6,
}

impl BotDifficulty {
    /// All seven Omni-Bot difficulty tiers in ascending order (`0..=6`).
    pub const ALL: [Self; 7] = [
        Self::Novice,
        Self::Easy,
        Self::Normal,
        Self::Hard,
        Self::Expert,
        Self::Master,
        Self::Insane,
    ];

    /// Clamp an integer cvar value (`0..=6`) into a [`BotDifficulty`].
    #[inline]
    #[must_use]
    pub const fn from_i32(value: i32) -> Self {
        match value {
            ..=0 => Self::Novice,
            1 => Self::Easy,
            2 => Self::Normal,
            3 => Self::Hard,
            4 => Self::Expert,
            5 => Self::Master,
            6.. => Self::Insane,
        }
    }

    /// Numeric Omni-Bot / cvar representation (`0..=6`).
    #[inline]
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Human-readable tier name.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Novice => "Novice",
            Self::Easy => "Easy",
            Self::Normal => "Normal",
            Self::Hard => "Hard",
            Self::Expert => "Expert",
            Self::Master => "Master",
            Self::Insane => "Insane",
        }
    }

    /// Maximum view-angle turn rate (degrees/second) for smooth, human-like steering.
    #[inline]
    #[must_use]
    pub const fn max_turn_deg_per_sec(self) -> f32 {
        match self {
            Self::Novice => 170.0,
            Self::Easy => 225.0,
            Self::Normal => 295.0,
            Self::Hard => 375.0,
            Self::Expert => 450.0,
            Self::Master => 515.0,
            Self::Insane => 580.0,
        }
    }

    /// Minimum open-ground distance (Quake units) before this difficulty triggers sprint.
    #[inline]
    #[must_use]
    pub const fn sprint_min_distance(self) -> f32 {
        match self {
            Self::Novice => 384.0,
            Self::Easy => 320.0,
            Self::Normal => 240.0,
            Self::Hard => 180.0,
            Self::Expert => 144.0,
            Self::Master => 128.0,
            Self::Insane => 112.0,
        }
    }
}

/// Server-wide difficulty mode supporting Omni-Bot's `-1` (per-bot randomized/profile difficulty)
/// as well as fixed tiers `0..=6`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BotDifficultyMode {
    /// `-1`: each bot resolves its own tier from its profile skill range or deterministic seed.
    PerBotRandom,
    /// `0..=6`: all bots share this base difficulty tier.
    Fixed(BotDifficulty),
}

impl Default for BotDifficultyMode {
    fn default() -> Self {
        Self::Fixed(BotDifficulty::default())
    }
}

impl BotDifficultyMode {
    /// Convert a raw Omni-Bot / cvar integer (`-1` or `0..=6`) into a [`BotDifficultyMode`].
    #[inline]
    #[must_use]
    pub const fn from_i32(raw: i32) -> Self {
        if raw < 0 {
            Self::PerBotRandom
        } else {
            Self::Fixed(BotDifficulty::from_i32(raw))
        }
    }

    /// Numeric Omni-Bot / cvar representation (`-1` or `0..=6`).
    #[inline]
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        match self {
            Self::PerBotRandom => -1,
            Self::Fixed(diff) => diff.as_i32(),
        }
    }

    /// Resolve a concrete [`BotDifficulty`] for one bot using a deterministic `seed` and optional
    /// profile `[min, max]` difficulty range.
    #[must_use]
    pub const fn resolve_for_bot(
        self,
        seed: u64,
        profile_range: Option<(BotDifficulty, BotDifficulty)>,
    ) -> BotDifficulty {
        match self {
            Self::Fixed(diff) => diff,
            Self::PerBotRandom => {
                let (lo_raw, hi_raw) = match profile_range {
                    Some((a, b)) => {
                        let ai = a.as_i32();
                        let bi = b.as_i32();
                        if ai <= bi { (ai, bi) } else { (bi, ai) }
                    }
                    None => (BotDifficulty::Easy.as_i32(), BotDifficulty::Master.as_i32()),
                };
                let span = (hi_raw - lo_raw + 1) as u64;
                // Deterministic splitmix64 mixing step (no global RNG dependency).
                let mut z = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                z ^= z >> 31;
                let offset = (z % span) as i32;
                BotDifficulty::from_i32(lo_raw + offset)
            }
        }
    }
}

/// Independent Omni-Bot combat movement skill (`bot_moveskill`, `0..=4`) controlling strafing,
/// crouch-dodging, sprint-jumping, and explosive/hazard evasion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BotMoveSkill {
    /// `0`: stationary / minimal evasion — no combat strafing or crouch-dodging.
    None = 0,
    /// `1`: basic lateral strafing only.
    Basic = 1,
    /// `2`: brisk strafing plus periodic crouch-dodging in duels.
    Tactical = 2,
    /// `3` (Omni-Bot default): agile counter-strafing, sprint-strafing, and sprint-jumping.
    #[default]
    Agile = 3,
    /// `4`: competitive evasion — rapid strafing, crouch-dodge feints, sprint-jumping, and early
    /// hazard/cover retreat.
    Evasive = 4,
}

impl BotMoveSkill {
    /// All five `bot_moveskill` tiers in ascending order (`0..=4`).
    pub const ALL: [Self; 5] = [
        Self::None,
        Self::Basic,
        Self::Tactical,
        Self::Agile,
        Self::Evasive,
    ];

    /// Clamp an integer cvar value (`0..=4`) into a [`BotMoveSkill`].
    #[inline]
    #[must_use]
    pub const fn from_i32(value: i32) -> Self {
        match value {
            ..=0 => Self::None,
            1 => Self::Basic,
            2 => Self::Tactical,
            3 => Self::Agile,
            4.. => Self::Evasive,
        }
    }

    /// Numeric cvar representation (`0..=4`).
    #[inline]
    #[must_use]
    pub const fn as_i32(self) -> i32 {
        self as i32
    }

    /// Derive a sensible default [`BotMoveSkill`] when only a [`BotDifficulty`] is specified.
    #[inline]
    #[must_use]
    pub const fn default_for_difficulty(difficulty: BotDifficulty) -> Self {
        match difficulty {
            BotDifficulty::Novice => Self::None,
            BotDifficulty::Easy => Self::Basic,
            BotDifficulty::Normal => Self::Tactical,
            BotDifficulty::Hard => Self::Agile,
            BotDifficulty::Expert | BotDifficulty::Master | BotDifficulty::Insane => Self::Evasive,
        }
    }

    /// Return calibrated combat-movement parameters for this [`BotMoveSkill`] tier.
    #[inline]
    #[must_use]
    pub const fn profile(self) -> MoveSkillProfile {
        MoveSkillProfile::for_move_skill(self)
    }
}

/// Calibrated combat movement & evasion parameters for one [`BotMoveSkill`] (`0..=4`) tier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoveSkillProfile {
    pub strafe_enabled: bool,
    pub strafe_period_ms: i32,
    pub strafe_speed_scale: f32,
    pub crouch_dodge_enabled: bool,
    pub crouch_dodge_period_ms: i32,
    pub sprint_strafe_enabled: bool,
    pub sprint_jump_enabled: bool,
    pub sprint_jump_period_ms: i32,
    /// Multiplier on hazard clearance/evasion responsiveness (`0.40..=1.25`).
    pub evasion_reaction_scale: f32,
    /// Health threshold at or below which the bot retreats toward cover during combat.
    pub retreat_health_threshold: i32,
}

impl MoveSkillProfile {
    /// Return calibrated combat movement parameters for `move_skill` (`0..=4`).
    #[must_use]
    pub const fn for_move_skill(move_skill: BotMoveSkill) -> Self {
        match move_skill {
            BotMoveSkill::None => Self {
                strafe_enabled: false,
                strafe_period_ms: 0,
                strafe_speed_scale: 0.0,
                crouch_dodge_enabled: false,
                crouch_dodge_period_ms: 0,
                sprint_strafe_enabled: false,
                sprint_jump_enabled: false,
                sprint_jump_period_ms: 0,
                evasion_reaction_scale: 0.40,
                retreat_health_threshold: 20,
            },
            BotMoveSkill::Basic => Self {
                strafe_enabled: true,
                strafe_period_ms: 860,
                strafe_speed_scale: 0.65,
                crouch_dodge_enabled: false,
                crouch_dodge_period_ms: 0,
                sprint_strafe_enabled: false,
                sprint_jump_enabled: false,
                sprint_jump_period_ms: 0,
                evasion_reaction_scale: 0.65,
                retreat_health_threshold: 28,
            },
            BotMoveSkill::Tactical => Self {
                strafe_enabled: true,
                strafe_period_ms: 680,
                strafe_speed_scale: 0.85,
                crouch_dodge_enabled: true,
                crouch_dodge_period_ms: 1_400,
                sprint_strafe_enabled: false,
                sprint_jump_enabled: false,
                sprint_jump_period_ms: 0,
                evasion_reaction_scale: 0.85,
                retreat_health_threshold: 35,
            },
            BotMoveSkill::Agile => Self {
                strafe_enabled: true,
                strafe_period_ms: 520,
                strafe_speed_scale: 1.0,
                crouch_dodge_enabled: true,
                crouch_dodge_period_ms: 1_050,
                sprint_strafe_enabled: true,
                sprint_jump_enabled: true,
                sprint_jump_period_ms: 2_200,
                evasion_reaction_scale: 1.0,
                retreat_health_threshold: 42,
            },
            BotMoveSkill::Evasive => Self {
                strafe_enabled: true,
                strafe_period_ms: 380,
                strafe_speed_scale: 1.0,
                crouch_dodge_enabled: true,
                crouch_dodge_period_ms: 750,
                sprint_strafe_enabled: true,
                sprint_jump_enabled: true,
                sprint_jump_period_ms: 1_500,
                evasion_reaction_scale: 1.25,
                retreat_health_threshold: 50,
            },
        }
    }
}
