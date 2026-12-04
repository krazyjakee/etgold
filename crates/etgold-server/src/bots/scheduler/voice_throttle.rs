use std::collections::HashMap;

use crate::bots::path::BotTeam;

/// Default per-bot voice cooldown base (ms) scaled inversely with team bot count.
pub const DEFAULT_VOICE_BASE_COOLDOWN_MS: u64 = 4_000;
/// Default global team voice channel cooldown base (ms).
pub const DEFAULT_TEAM_VOICE_COOLDOWN_MS: u64 = 1_500;

/// Scale-aware inverse-bot-count voice-chat throttle preventing radio spam at 64–256 players.
#[derive(Debug, Clone)]
pub struct BotVoiceThrottle {
    base_bot_cooldown_ms: u64,
    base_team_cooldown_ms: u64,
    last_bot_voice_ms: HashMap<usize, u64>,
    last_team_voice_ms: HashMap<BotTeam, u64>,
}

impl Default for BotVoiceThrottle {
    fn default() -> Self {
        Self::new(
            DEFAULT_VOICE_BASE_COOLDOWN_MS,
            DEFAULT_TEAM_VOICE_COOLDOWN_MS,
        )
    }
}

impl BotVoiceThrottle {
    /// Create a voice throttle with base per-bot and per-team cooldowns (ms).
    #[must_use]
    pub fn new(base_bot_cooldown_ms: u64, base_team_cooldown_ms: u64) -> Self {
        Self {
            base_bot_cooldown_ms: base_bot_cooldown_ms.max(250),
            base_team_cooldown_ms: base_team_cooldown_ms.max(250),
            last_bot_voice_ms: HashMap::new(),
            last_team_voice_ms: HashMap::new(),
        }
    }

    /// Compute the scaled per-bot cooldown (ms) inversely proportional to `team_bot_count`
    /// (frequency `~ 1 / team_bot_count`, clamped to `[base, 120_000 ms]`).
    #[must_use]
    pub fn scaled_bot_cooldown_ms(&self, team_bot_count: usize) -> u64 {
        let scale = (team_bot_count.max(8) as u64).div_ceil(8);
        self.base_bot_cooldown_ms.saturating_mul(scale).min(120_000)
    }

    /// Attempt to emit a team voice chat message (`vsay_team`) for `bot_slot` on `team`.
    ///
    /// Returns `true` and updates cooldown timestamps if permitted; returns `false` if throttled.
    pub fn try_emit(
        &mut self,
        team: BotTeam,
        bot_slot: usize,
        team_bot_count: usize,
        now_ms: u64,
    ) -> bool {
        let bot_cd = self.scaled_bot_cooldown_ms(team_bot_count);
        if self
            .last_bot_voice_ms
            .get(&bot_slot)
            .is_some_and(|&last| now_ms.saturating_sub(last) < bot_cd)
        {
            return false;
        }
        if self
            .last_team_voice_ms
            .get(&team)
            .is_some_and(|&last| now_ms.saturating_sub(last) < self.base_team_cooldown_ms)
        {
            return false;
        }
        self.last_bot_voice_ms.insert(bot_slot, now_ms);
        self.last_team_voice_ms.insert(team, now_ms);
        true
    }

    /// Reset all voice cooldowns (e.g. on map change).
    pub fn clear(&mut self) {
        self.last_bot_voice_ms.clear();
        self.last_team_voice_ms.clear();
    }
}
