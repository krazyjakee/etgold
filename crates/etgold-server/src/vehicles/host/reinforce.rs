//! ET reinforcement waves: players in limbo respawn together when their team's deployment cycle
//! wraps (`g_redlimbotime` for Axis, `g_bluelimbotime` for Allies, 30 s by default), each team
//! shifted by the random `CS_REINFSEEDS` offset. The server publishes exactly what cgame's
//! reinforcement countdown reads (`CG_CalculateReinfTime`): both cvars in `CS_SERVERINFO`,
//! `CS_REINFSEEDS` and `CS_LEVEL_START_TIME`, so the HUD timer is the real wave.

use etgold_cvar::CvarFlags;
use etgold_physics::bg_rules::{
    MAX_REINFSEEDS, REINF_BLUEDELT, REINF_RANGE, REINF_REDDELT, REINF_SEEDS,
};
use etgold_physics::{EntityFlags, PmFlags, PmType, STAT_HEALTH};

use super::NativeVehicleGameHost;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::combat::GIB_HEALTH;
use crate::vehicles::player::publish_player_info;
use crate::vehicles::{PW_INVULNERABLE, clamp_i16};

/// `CS_LEVEL_START_TIME` (`11`): `level.startTime` (`SP_worldspawn`). The territory bridge
/// re-publishes it when a round starts, so the wave clock always reads it back.
pub(in crate::vehicles) const CS_LEVEL_START_TIME: u16 = 11;
/// `CS_REINFSEEDS` (`31`): reinforcement seeds (`G_loadMatchGame`).
pub(in crate::vehicles) const CS_REINFSEEDS: u16 = 31;
/// `g_redlimbotime` / `g_bluelimbotime` default deployment cycle (ms).
pub(in crate::vehicles) const DEFAULT_LIMBO_TIME_MS: i32 = 30_000;

/// `GS_PLAYING`.
const GS_PLAYING: i32 = 0;
/// `GS_INTERMISSION`: the round is over, nobody is reinforced.
const GS_INTERMISSION: i32 = 3;

/// Wave clock inputs (`level.startTime`, `level.dw{Red,Blue}ReinfOffset`, the limbo-time cvars,
/// `g_forcerespawn` and `g_gamestate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vehicles) struct ReinforceState {
    /// `level.startTime` as published in `CS_LEVEL_START_TIME`.
    pub level_start_ms: i32,
    /// `level.dwRedReinfOffset` (Axis).
    pub axis_offset_ms: i32,
    /// `level.dwBlueReinfOffset` (Allies).
    pub allies_offset_ms: i32,
    /// `g_redlimbotime` (Axis).
    pub axis_limbo_ms: i32,
    /// `g_bluelimbotime` (Allies).
    pub allies_limbo_ms: i32,
    /// `g_forcerespawn` (seconds; `0` = wounded bodies wait for a medic or a tap out forever,
    /// `-1` = limbo players respawn instantly).
    pub force_respawn_s: i32,
    /// `g_gamestate` (`gamestate` cvar; unset reads as `GS_PLAYING`).
    pub gamestate: i32,
}

impl Default for ReinforceState {
    fn default() -> Self {
        Self {
            level_start_ms: 0,
            axis_offset_ms: 0,
            allies_offset_ms: 0,
            axis_limbo_ms: DEFAULT_LIMBO_TIME_MS,
            allies_limbo_ms: DEFAULT_LIMBO_TIME_MS,
            force_respawn_s: 0,
            gamestate: GS_PLAYING,
        }
    }
}

impl ReinforceState {
    /// `(offset, deployment cycle)` of `team`; spectators and unassigned players have none.
    const fn team_cycle(&self, team: EntityTeam) -> Option<(i32, i32)> {
        match team {
            EntityTeam::Axis => Some((self.axis_offset_ms, self.axis_limbo_ms)),
            EntityTeam::Allies => Some((self.allies_offset_ms, self.allies_limbo_ms)),
            EntityTeam::Neutral => None,
        }
    }

    /// `testtime = (offset + level.timeCurrent - level.startTime) % g_*limbotime`
    /// (g_active.c:SpectatorClientEndFrame). Euclidean, so it stays in range before level start.
    pub(in crate::vehicles) fn wave_phase(&self, team: EntityTeam, now: i32) -> Option<i32> {
        let (offset, cycle) = self.team_cycle(team)?;
        let elapsed = i64::from(offset) + i64::from(now) - i64::from(self.level_start_ms);
        i32::try_from(elapsed.rem_euclid(i64::from(cycle.max(1)))).ok()
    }

    pub(super) fn bot_remaining_ms(&self, team: EntityTeam, now: i32) -> Option<u32> {
        if self.gamestate == GS_INTERMISSION {
            return Some(u32::MAX);
        }
        if self.force_respawn_s == -1 || self.gamestate != GS_PLAYING {
            return Some(0);
        }
        Some(self.next_wave_ms(team, now)?.saturating_sub(now) as u32)
    }

    /// Level time of `team`'s next wave strictly after `now` (the frame on which
    /// [`Self::wave_phase`] wraps back below its previous value).
    pub(in crate::vehicles) fn next_wave_ms(&self, team: EntityTeam, now: i32) -> Option<i32> {
        let (_, cycle) = self.team_cycle(team)?;
        let phase = self.wave_phase(team, now)?;
        Some(now.saturating_add(cycle.max(1) - phase))
    }
}

/// g_match.c:G_loadMatchGame: pick a random seed slot per team and eight seeded values, and return
/// the `CS_REINFSEEDS` string with the `(Axis, Allies)` wave offsets it encodes
/// (`1000 * aRandomValues[slot] / aReinfSeeds[slot]`), exactly what `CG_ParseReinforcementTimes`
/// decodes. `rand` is the C `rand()` (non-negative).
pub(in crate::vehicles) fn reinforce_seeds(mut rand: impl FnMut() -> i32) -> (String, i32, i32) {
    let allies_slot = rand().rem_euclid(MAX_REINFSEEDS as i32) as usize;
    let axis_slot = rand().rem_euclid(MAX_REINFSEEDS as i32) as usize;
    let allies_token =
        ((allies_slot as i32) << REINF_BLUEDELT) + rand().rem_euclid(1 << REINF_BLUEDELT);
    let axis_token = ((axis_slot as i32) << REINF_REDDELT) + rand().rem_euclid(1 << REINF_REDDELT);
    let mut seeds = format!("{allies_token} {axis_token}");
    let mut values = [0i32; MAX_REINFSEEDS];
    for (value, seed) in values.iter_mut().zip(REINF_SEEDS) {
        *value = rand().rem_euclid(REINF_RANGE) * seed;
        seeds.push_str(&format!(" {value}"));
    }
    let offset = |slot: usize| 1000 * values[slot] / REINF_SEEDS[slot];
    (seeds, offset(axis_slot), offset(allies_slot))
}

/// A positive millisecond cvar, else the ET default (a zero cycle would divide by zero).
fn limbo_time_cvar(engine: &dyn GameEngineBridge, name: &str) -> i32 {
    engine
        .cvar_string(name)
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_LIMBO_TIME_MS)
}

impl NativeVehicleGameHost {
    /// `G_InitGame` part of the wave clock: register `g_redlimbotime` / `g_bluelimbotime`
    /// (`CVAR_SERVERINFO | CVAR_LATCH`, so cgame reads them from `CS_SERVERINFO`) and
    /// `g_forcerespawn`, publish `CS_LEVEL_START_TIME` (`SP_worldspawn`) and roll the
    /// `CS_REINFSEEDS` offsets (`G_loadMatchGame`). Uses its own generator seeded from
    /// `random_seed` so the host's gameplay RNG sequence is unchanged.
    pub(super) fn reinforce_init(
        &mut self,
        level_time: i32,
        random_seed: i32,
        engine: &mut dyn GameEngineBridge,
    ) {
        let latched = (CvarFlags::SERVERINFO | CvarFlags::LATCH).bits();
        let _ = engine.cvar_register("g_redlimbotime", "30000", latched);
        let _ = engine.cvar_register("g_bluelimbotime", "30000", latched);
        let _ = engine.cvar_register("g_forcerespawn", "0", CvarFlags::ARCHIVE.bits());

        // xorshift32 (never seeded with zero), 31-bit draws like `rand()`.
        let mut state = (random_seed as u32 ^ 0x5bd1_e995) | 1;
        let (seeds, axis_offset_ms, allies_offset_ms) = reinforce_seeds(|| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 1) as i32
        });
        engine.set_configstring(CS_LEVEL_START_TIME, &level_time.to_string());
        engine.set_configstring(CS_REINFSEEDS, &seeds);
        self.reinforce = ReinforceState {
            level_start_ms: level_time,
            axis_offset_ms,
            allies_offset_ms,
            ..ReinforceState::default()
        };
        self.refresh_reinforce_settings(engine);
    }

    /// Re-read the cvars (map scripts and admins may change them mid-round) and the published
    /// level start time (the territory bridge restarts the round clock when a match begins).
    fn refresh_reinforce_settings(&mut self, engine: &dyn GameEngineBridge) {
        let w = &mut self.reinforce;
        w.axis_limbo_ms = limbo_time_cvar(engine, "g_redlimbotime");
        w.allies_limbo_ms = limbo_time_cvar(engine, "g_bluelimbotime");
        w.force_respawn_s = engine
            .cvar_string("g_forcerespawn")
            .trim()
            .parse::<i32>()
            .unwrap_or(0);
        w.gamestate = engine
            .cvar_string("gamestate")
            .trim()
            .parse::<i32>()
            .unwrap_or(GS_PLAYING);
        if let Ok(start) = engine
            .get_configstring(CS_LEVEL_START_TIME)
            .trim()
            .parse::<i32>()
        {
            w.level_start_ms = start;
        }
    }

    /// Per-frame limbo / reinforcement upkeep:
    /// * g_active.c:ClientThink_real: with `g_forcerespawn > 0` a wounded body that waited that
    ///   long after `respawnTime` goes to limbo (by default it waits for a medic or a tap out).
    /// * g_active.c:SpectatorClientEndFrame: a limbo player respawns (`reinforce`) on the frame
    ///   their team's `testtime` wraps below `pers.lastReinforceTime`; instantly with
    ///   `g_forcerespawn -1`, or once `respawnTime` has passed outside `GS_PLAYING` (warmup).
    pub(super) fn reinforce_frame(&mut self, level_time: i32, engine: &mut dyn GameEngineBridge) {
        self.refresh_reinforce_settings(engine);
        let waves = self.reinforce;
        let force_ms = waves.force_respawn_s.saturating_mul(1000);
        let mut to_limbo = Vec::new();
        let mut to_respawn = Vec::new();
        for (&cid, p) in &mut self.players {
            if p.spectator || p.health > 0 {
                continue;
            }
            if !p.pm_ps.pm_flags.contains(PmFlags::LIMBO) {
                if force_ms > 0
                    && p.respawn_at_ms > 0
                    && level_time.saturating_sub(p.respawn_at_ms) > force_ms
                {
                    to_limbo.push(cid);
                }
                continue;
            }
            let respawn = if waves.gamestate == GS_INTERMISSION {
                false
            } else if waves.force_respawn_s == -1
                || (waves.gamestate != GS_PLAYING && p.respawn_at_ms <= level_time)
            {
                true
            } else if let Some(testtime) = waves.wave_phase(p.team, level_time) {
                let wrapped = testtime < p.last_reinforce_ms;
                p.last_reinforce_ms = testtime;
                wrapped
            } else {
                false
            };
            if respawn {
                to_respawn.push(cid);
            }
        }
        for cid in to_limbo {
            self.force_limbo(cid, level_time);
        }
        for cid in to_respawn {
            // `reinforce` -> `respawn` -> `ClientSpawn`.
            let world = engine.collision_world();
            self.respawn_player_in_world(cid, level_time, world);
            // The latched class/weapons are now live (`ClientSpawn` -> `ClientUserinfoChanged`).
            if let Some(p) = self.players.get(&cid) {
                publish_player_info(engine, cid, p);
            }
        }
    }

    /// Level time of `team`'s next reinforcement wave after `now`.
    #[cfg(test)]
    pub(in crate::vehicles) fn next_reinforce_ms(&self, team: EntityTeam, now: i32) -> Option<i32> {
        self.reinforce.next_wave_ms(team, now)
    }

    /// g_client.c:ClientBegin "start players in limbo mode if they change teams during the
    /// match": dead (`PM_DEAD`, `EF_DEAD`) in limbo until the new team's next wave, with
    /// `limbo(ent, qfalse)`'s no-corpse rule. The Native host's "no body" state is the gibbed one
    /// (health at `GIB_HEALTH`: off snapshots, untouchable, never revived). `respawnTime` is the
    /// join time (`ClientSpawn`), and `pers.lastReinforceTime` restarts at 0 (`SetTeam`).
    pub(in crate::vehicles) fn limbo_after_team_join(&mut self, client: i32, now: i32) {
        let Some(p) = self.players.get_mut(&client) else {
            return;
        };
        if p.spectator {
            return;
        }
        p.health = GIB_HEALTH;
        p.pm_ps.stats[STAT_HEALTH] = p.health;
        p.wire_ps.stats[STAT_HEALTH] = clamp_i16(p.health);
        p.pm_ps.pm_type = PmType::Dead;
        p.wire_ps.pm_type = PmType::Dead as i32;
        p.pm_ps
            .eflags
            .remove(EntityFlags::FIRING | EntityFlags::ZOOMING);
        p.pm_ps.eflags.insert(EntityFlags::DEAD);
        p.wire_ps.e_flags = (p.wire_ps.e_flags
            & !((EntityFlags::FIRING | EntityFlags::ZOOMING).bits() as i32))
            | EntityFlags::DEAD.bits() as i32;
        p.pm_ps.pm_flags.insert(PmFlags::LIMBO);
        p.wire_ps.pm_flags |= PmFlags::LIMBO.bits() as i32;
        p.wire_ps.powerups[PW_INVULNERABLE] = 0;
        p.died_at_ms = now;
        p.respawn_at_ms = now;
        p.last_reinforce_ms = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::{REINF_SEEDS, ReinforceState, reinforce_seeds};
    use crate::interest::EntityTeam;

    /// `CG_ParseReinforcementTimes`, as cgame decodes `CS_REINFSEEDS`: `[Axis, Allies]` offsets.
    fn cgame_decode(value: &str) -> [i32; 2] {
        let tokens: Vec<i32> = value
            .split(' ')
            .map(|t| t.parse().expect("integer token"))
            .collect();
        let allies_slot = (tokens[0] >> 3) as usize;
        let axis_slot = (tokens[1] / 4) as usize;
        let offset = |slot: usize| tokens[2 + slot] / REINF_SEEDS[slot] * 1000;
        [offset(axis_slot), offset(allies_slot)]
    }

    #[test]
    fn reinforce_seeds_round_trip_through_the_cgame_decoder() {
        for seed in [1u32, 7, 0xdead_beef, 0x1234_5678] {
            let mut state = seed | 1;
            let (cs, axis, allies) = reinforce_seeds(|| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 1) as i32
            });
            assert_eq!(cs.split(' ').count(), 10, "{cs}");
            assert_eq!(cgame_decode(&cs), [axis, allies], "{cs}");
            assert!((0..16_000).contains(&axis) && (0..16_000).contains(&allies));
            assert_eq!((axis % 1000, allies % 1000), (0, 0));
        }
        // Fixed draws: Allies slot 6 (seed 1), Axis slot 2 (seed 13), values `i * seed`.
        let mut draws = [6, 2, 5, 3, 0, 1, 2, 3, 4, 5, 6, 7].into_iter();
        let (cs, axis, allies) = reinforce_seeds(|| draws.next().expect("draw"));
        assert_eq!(cs, "53 11 0 3 26 21 8 25 6 119");
        assert_eq!((axis, allies), (2_000, 6_000));
    }

    #[test]
    fn wave_phase_wraps_on_the_team_cycle() {
        let w = ReinforceState {
            level_start_ms: 1_000,
            axis_offset_ms: 12_000,
            allies_offset_ms: 7_000,
            axis_limbo_ms: 30_000,
            allies_limbo_ms: 20_000,
            ..ReinforceState::default()
        };
        // Axis: (12000 + 1000 - 1000) % 30000 = 12000 at level start -> wave at 19 s.
        assert_eq!(w.wave_phase(EntityTeam::Axis, 1_000), Some(12_000));
        assert_eq!(w.next_wave_ms(EntityTeam::Axis, 1_000), Some(19_000));
        assert_eq!(w.bot_remaining_ms(EntityTeam::Axis, 18_500), Some(500));
        assert_eq!(w.bot_remaining_ms(EntityTeam::Allies, 18_500), Some(15_500));
        assert_eq!(w.bot_remaining_ms(EntityTeam::Axis, 19_000), Some(30_000));
        assert_eq!(w.wave_phase(EntityTeam::Axis, 19_000), Some(0));
        assert_eq!(w.next_wave_ms(EntityTeam::Axis, 19_000), Some(49_000));
        // Allies: (7000 + 0) % 20000 -> wave at 14 s, then every 20 s.
        assert_eq!(w.next_wave_ms(EntityTeam::Allies, 1_000), Some(14_000));
        assert_eq!(w.next_wave_ms(EntityTeam::Allies, 14_500), Some(34_000));
        assert_eq!(w.wave_phase(EntityTeam::Neutral, 5_000), None);
        // Before level start the phase stays in range.
        assert!(
            w.wave_phase(EntityTeam::Axis, -50_000)
                .is_some_and(|t| (0..30_000).contains(&t))
        );
    }
}
