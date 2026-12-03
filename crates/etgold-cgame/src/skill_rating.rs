//! ET:Legacy Bayesian skill rating state (`FEATURE_RATING`: `CS_MODINFO` `R`/`M`,
//! `sra` / `sr` scoreboard updates, and `imsr` intermission rating changes).

use std::collections::BTreeMap;

use etgold_cvar::{CmdArgs, InfoString, atof, atoi};
use serde::{Deserialize, Serialize};

use crate::classes::Team;
use crate::objectives::{MAX_CLIENTS_NATIVE, ScoreEntry};

/// Parse a float with C `atof` semantics, replacing `NaN` / `±inf` with `0.0` so
/// untrusted server commands can never inject non-finite floats into UI or state.
#[must_use]
pub(crate) fn parse_finite_f32(s: &str) -> f32 {
    let v = atof(s);
    if v.is_finite() { v } else { 0.0 }
}

/// Parse `imsr <rating> <delta> ...` (`CG_Debriefing_ParseSkillRating`) into
/// `(client_num, (rating, delta))` pairs in client-slot order (`0..MAX_CLIENTS_NATIVE`).
///
/// Capped at `MAX_CLIENTS_NATIVE` slots; empty, truncated, oversized, or non-finite/garbage
/// argument lists never panic.
#[must_use]
pub fn parse_imsr_pairs(args: &CmdArgs) -> Vec<(i32, (f32, f32))> {
    let count = (args.argc().saturating_sub(1) / 2).min(usize::from(MAX_CLIENTS_NATIVE));
    (0..count)
        .map(|i| {
            (
                i as i32,
                (
                    parse_finite_f32(args.argv(i * 2 + 1)),
                    parse_finite_f32(args.argv(i * 2 + 2)),
                ),
            )
        })
        .collect()
}

/// Signed map bias percentage for `team` from `CS_MODINFO` `M` (`CG_FormatMapBias`).
///
/// `map_prob` is the Axis win probability in `0.0..=1.0`; positive values favour `team`,
/// negative values favour the opposing team, and `0.0` is returned for non-playing teams
/// or non-finite inputs.
#[must_use]
pub fn map_bias_percent(map_prob: f32, team: Team) -> f32 {
    if !map_prob.is_finite() {
        return 0.0;
    }
    match team {
        Team::Axis => 100.0 * (map_prob - 0.5),
        Team::Allies => 100.0 * (0.5 - map_prob),
        Team::Spectator | Team::Free => 0.0,
    }
}

/// Client-side ET:Legacy skill rating state (`cgs.skillRating`, `cgs.mapProb`,
/// `cg.axisProb`, `cg.alliesProb`, `cg.rating[]`, and `imsr` debriefing ratings).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SkillRatingState {
    /// `cgs.skillRating` (`CS_MODINFO` `R`): `0` = off, `1` = on, `2` = on + map bias.
    pub enabled: i32,
    /// `cgs.mapProb` (`CS_MODINFO` `M` when `enabled > 1`): Axis win probability (`0.0..=1.0`).
    pub map_prob: f32,
    /// `cg.axisProb` (`sra`/`sr` arg 1): Axis team win probability percentage (`0.0..=100.0`).
    pub axis_prob: f32,
    /// `cg.alliesProb` (`sra`/`sr` arg 2): Allies team win probability percentage (`0.0..=100.0`).
    pub allies_prob: f32,
    /// `cg.rating[]`: latest `sra`/`sr` ratings in `level.sortedClients` order (up to `MAX_CLIENTS`).
    pub sorted_ratings: Vec<f32>,
    /// Scoreboard ratings mapped from `sorted_ratings` via `sc0`/`sc1` order, by `client_num`.
    pub client_ratings: BTreeMap<i32, f32>,
    /// Intermission `(rating, delta)` per `client_num` from `imsr`.
    pub debrief_ratings: BTreeMap<i32, (f32, f32)>,
}

impl SkillRatingState {
    /// Returns `true` when the server has skill rating enabled (`cgs.skillRating != 0`).
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled != 0
    }

    /// Apply `CS_MODINFO` (`CG_ParseModInfo`): reads `R` (`cgs.skillRating`) and, when
    /// `R > 1`, `M` (`cgs.mapProb`). Clears cached ratings if `R == 0`.
    pub fn apply_modinfo(&mut self, value: &str) {
        let info = InfoString::parse(value);
        self.enabled = info.get("R").map_or(0, atoi);
        if self.enabled > 1 {
            self.map_prob = info.get("M").map_or(0.0, parse_finite_f32);
        } else {
            self.map_prob = 0.0;
        }
        if !self.is_enabled() {
            self.axis_prob = 0.0;
            self.allies_prob = 0.0;
            self.sorted_ratings.clear();
            self.client_ratings.clear();
            self.debrief_ratings.clear();
        }
    }

    /// Parse `sra <axisProb> <alliesProb> <rating>...` (or legacy 2.76 `sr` where each
    /// rating is followed by a delta to skip) (`CG_ParseSkillRating`).
    ///
    /// Ignored when [`Self::is_enabled`] is `false`.
    pub fn parse_sra(&mut self, args: &CmdArgs, skip_delta: bool) {
        if !self.is_enabled() {
            return;
        }
        self.axis_prob = parse_finite_f32(args.argv(1));
        self.allies_prob = parse_finite_f32(args.argv(2));
        self.sorted_ratings.clear();
        let step = if skip_delta { 2 } else { 1 };
        let max_clients = usize::from(MAX_CLIENTS_NATIVE);
        let mut r = 3usize;
        while self.sorted_ratings.len() < max_clients && r < args.argc() {
            self.sorted_ratings.push(parse_finite_f32(args.argv(r)));
            r = r.saturating_add(step);
        }
    }

    /// Map [`Self::sorted_ratings`] onto `client_num` using the sorted `sc0` / `sc1`
    /// scoreboard entries (`cg.scores[i].rating = cg.rating[i]`).
    pub fn sync_from_scores(&mut self, scores: &[ScoreEntry]) {
        self.client_ratings.clear();
        if !self.is_enabled() {
            return;
        }
        for (entry, &rating) in scores.iter().zip(&self.sorted_ratings) {
            self.client_ratings.insert(entry.client_num, rating);
        }
    }

    /// Parse `imsr <rating> <delta> ...` (`CG_Debriefing_ParseSkillRating`).
    ///
    /// Ignored when [`Self::is_enabled`] is `false`.
    pub fn parse_imsr(&mut self, args: &CmdArgs) {
        if !self.is_enabled() {
            return;
        }
        self.debrief_ratings.clear();
        for (client_num, pair) in parse_imsr_pairs(args) {
            self.debrief_ratings.insert(client_num, pair);
        }
    }

    /// Latest scoreboard rating for `client_num`, if skill rating is enabled and known.
    #[must_use]
    pub fn client_rating(&self, client_num: i32) -> Option<f32> {
        self.is_enabled()
            .then(|| self.client_ratings.get(&client_num).copied())
            .flatten()
    }

    /// Latest intermission `(rating, delta)` for `client_num`, if skill rating is enabled
    /// and known.
    #[must_use]
    pub fn debrief_rating(&self, client_num: i32) -> Option<(f32, f32)> {
        self.is_enabled()
            .then(|| self.debrief_ratings.get(&client_num).copied())
            .flatten()
    }

    /// Team win probability percentage (`cg.axisProb` / `cg.alliesProb`) when enabled.
    #[must_use]
    pub fn team_win_prob(&self, team: Team) -> Option<f32> {
        if !self.is_enabled() {
            return None;
        }
        match team {
            Team::Axis => Some(self.axis_prob),
            Team::Allies => Some(self.allies_prob),
            Team::Spectator | Team::Free => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(s: &str) -> CmdArgs {
        CmdArgs::tokenize(s)
    }

    fn score(client_num: i32) -> ScoreEntry {
        ScoreEntry {
            client_num,
            ..ScoreEntry::default()
        }
    }

    #[test]
    fn modinfo_parses_r_and_m_and_resets_when_disabled() {
        let mut sr = SkillRatingState::default();
        assert!(!sr.is_enabled());
        assert_eq!(sr.map_prob, 0.0);

        // `R = 2` reads `M`.
        sr.apply_modinfo(r"\X\0\R\2\M\0.540\MV\1");
        assert_eq!(sr.enabled, 2);
        assert!(sr.is_enabled());
        assert!((sr.map_prob - 0.54).abs() < 1e-6);

        // Populate some ratings so we can verify reset on `R = 0`.
        sr.parse_sra(&tok("sra 52.3 47.7 21.5 18.25"), false);
        sr.sync_from_scores(&[score(4), score(1)]);
        sr.parse_imsr(&tok("imsr 10.0 0.5 18.25 -0.25"));
        assert_eq!(sr.client_rating(4), Some(21.5));
        assert_eq!(sr.debrief_rating(1), Some((18.25, -0.25)));

        // `R = 1` keeps ratings enabled, but does not use `M` (`map_prob` resets to 0).
        sr.apply_modinfo(r"\R\1\M\0.610");
        assert_eq!(sr.enabled, 1);
        assert!(sr.is_enabled());
        assert_eq!(sr.map_prob, 0.0);

        // `R = 0` disables skill rating and clears cached probabilities and ratings.
        sr.apply_modinfo(r"\R\0\M\0.700");
        assert!(!sr.is_enabled());
        assert_eq!(sr.map_prob, 0.0);
        assert_eq!(sr.axis_prob, 0.0);
        assert_eq!(sr.allies_prob, 0.0);
        assert!(sr.sorted_ratings.is_empty());
        assert!(sr.client_ratings.is_empty());
        assert!(sr.debrief_ratings.is_empty());

        // Non-finite or garbage `M` never produces NaN or Inf.
        sr.apply_modinfo(r"\R\2\M\1e999");
        assert_eq!(sr.map_prob, 0.0);
        sr.apply_modinfo(r"\R\2\M\NaN");
        assert_eq!(sr.map_prob, 0.0);
        sr.apply_modinfo(r"\R\garbage\M\0.5");
        assert!(!sr.is_enabled());
        assert_eq!(sr.map_prob, 0.0);
    }

    #[test]
    fn sra_and_sr_are_gated_and_map_sorted_clients() {
        let mut sr = SkillRatingState::default();
        // Disabled (`R == 0`): `sra` and `sr` are ignored.
        sr.parse_sra(&tok("sra 55.0 45.0 20.0 15.0"), false);
        sr.parse_sra(&tok("sr 55.0 45.0 20.0 0.5 15.0 -0.2"), true);
        assert_eq!(sr.axis_prob, 0.0);
        assert!(sr.sorted_ratings.is_empty());

        // Enable and parse `sra`.
        sr.apply_modinfo(r"\R\2\M\0.500");
        sr.parse_sra(&tok("sra 53.4 46.6 24.125 19.500 -1.250"), false);
        assert!((sr.axis_prob - 53.4).abs() < 1e-4);
        assert!((sr.allies_prob - 46.6).abs() < 1e-4);
        assert_eq!(sr.sorted_ratings, vec![24.125, 19.5, -1.25]);
        assert_eq!(sr.team_win_prob(Team::Axis), Some(53.4));
        assert_eq!(sr.team_win_prob(Team::Allies), Some(46.6));
        assert_eq!(sr.team_win_prob(Team::Spectator), None);

        // Map onto sorted client slots `[7, 2, 11]`.
        sr.sync_from_scores(&[score(7), score(2), score(11)]);
        assert_eq!(sr.client_rating(7), Some(24.125));
        assert_eq!(sr.client_rating(2), Some(19.5));
        assert_eq!(sr.client_rating(11), Some(-1.25));
        assert_eq!(sr.client_rating(0), None);

        // Legacy 2.76 `sr`: skips every second token (delta), handles odd trailing rating.
        sr.parse_sra(&tok("sr 48.0 52.0 22.0 +0.5 17.5 -0.3 12.25"), true);
        assert_eq!(sr.sorted_ratings, vec![22.0, 17.5, 12.25]);
        sr.sync_from_scores(&[score(7), score(2), score(11)]);
        assert_eq!(sr.client_rating(7), Some(22.0));
        assert_eq!(sr.client_rating(2), Some(17.5));
        assert_eq!(sr.client_rating(11), Some(12.25));
    }

    #[test]
    fn sra_sr_and_imsr_tolerate_malformed_truncated_oversized_and_garbage_args() {
        let mut sr = SkillRatingState::default();
        sr.apply_modinfo(r"\R\2");

        // Empty / short `sra` and `sr`.
        for cmd in ["sra", "sra 51.0", "sra 51.0 49.0", "sr", "sr 50.0"] {
            sr.parse_sra(&tok(cmd), cmd == "sr" || cmd.starts_with("sr "));
            assert!(sr.sorted_ratings.is_empty());
        }

        // Garbage / non-finite values are sanitized to finite floats.
        sr.parse_sra(&tok("sra nan inf 1e999 -1e999 abc 14.5"), false);
        assert_eq!(sr.axis_prob, 0.0);
        assert_eq!(sr.allies_prob, 0.0);
        assert_eq!(sr.sorted_ratings, vec![0.0, 0.0, 0.0, 14.5]);
        assert!(sr.sorted_ratings.iter().all(|v| v.is_finite()));

        // Oversized `sra` (> MAX_CLIENTS_NATIVE) is capped at MAX_CLIENTS_NATIVE.
        let mut huge_sra = String::from("sra 50.0 50.0");
        for i in 0..200 {
            huge_sra.push_str(&format!(" {i}.5"));
        }
        sr.parse_sra(&tok(&huge_sra), false);
        assert_eq!(sr.sorted_ratings.len(), usize::from(MAX_CLIENTS_NATIVE));
        assert_eq!(sr.sorted_ratings[0], 0.5);
        assert_eq!(sr.sorted_ratings[127], 127.5);

        // Oversized `sr` is bounded by `MAX_STRING_TOKENS` (256 tokens -> 127 rating/delta pairs
        // after `"sr" <axis> <allies>`) and `MAX_CLIENTS_NATIVE`.
        let mut huge_sr = String::from("sr 50.0 50.0");
        for i in 0..160 {
            huge_sr.push_str(&format!(" {i}.25 0.1"));
        }
        sr.parse_sra(&tok(&huge_sr), true);
        assert_eq!(sr.sorted_ratings.len(), 127);
        assert_eq!(sr.sorted_ratings[126], 126.25);

        // Short / odd / garbage / oversized `imsr`.
        sr.parse_imsr(&tok("imsr"));
        assert!(sr.debrief_ratings.is_empty());
        sr.parse_imsr(&tok("imsr 20.0"));
        assert!(sr.debrief_ratings.is_empty());
        sr.parse_imsr(&tok("imsr 20.5 +0.35 nan 1e999 11.0"));
        assert_eq!(sr.debrief_ratings.len(), 2);
        assert_eq!(sr.debrief_rating(0), Some((20.5, 0.35)));
        assert_eq!(sr.debrief_rating(1), Some((0.0, 0.0)));

        let mut huge_imsr = String::from("imsr");
        for i in 0..160 {
            huge_imsr.push_str(&format!(" {i}.0 0.25"));
        }
        sr.parse_imsr(&tok(&huge_imsr));
        assert_eq!(sr.debrief_ratings.len(), 127);
        assert_eq!(sr.debrief_rating(126), Some((126.0, 0.25)));
        assert_eq!(sr.debrief_rating(127), None);
    }

    #[test]
    fn imsr_is_ignored_when_skill_rating_disabled() {
        let mut sr = SkillRatingState::default();
        sr.parse_imsr(&tok("imsr 22.5 0.40 18.0 -0.15"));
        assert!(sr.debrief_ratings.is_empty());
    }

    #[test]
    fn map_bias_percent_matches_etlegacy_sign_convention() {
        assert!((map_bias_percent(0.54, Team::Axis) - 4.0).abs() < 1e-4);
        assert!((map_bias_percent(0.54, Team::Allies) + 4.0).abs() < 1e-4);
        assert!((map_bias_percent(0.50, Team::Axis)).abs() < 1e-6);
        assert_eq!(map_bias_percent(0.54, Team::Spectator), 0.0);
        assert_eq!(map_bias_percent(f32::NAN, Team::Axis), 0.0);
        assert_eq!(map_bias_percent(f32::INFINITY, Team::Allies), 0.0);
    }
}
