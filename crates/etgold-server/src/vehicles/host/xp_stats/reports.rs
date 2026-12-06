//! Debriefing and live stats command formatters (`impt`, `impkd`, `imwa`, `imws`, `gstats`, `ws`,
//! `wbstats`, `CS_AXIS_MAPS_XP`, `CS_ALLIED_MAPS_XP`, `CS_ENDGAME_STATS`).

use std::fmt::Write as _;

use etgold_physics::bg_classes::SK_NUM_SKILLS;

use super::model::{
    SK_BATTLE_SENSE, SK_EXPLOSIVES_AND_CONSTRUCTION, SK_FIRST_AID, SK_HEAVY_WEAPONS,
    SK_LIGHT_WEAPONS, SK_MILITARY_INTELLIGENCE, SK_SIGNALS, WS_MAX, WeaponStatCounter,
};
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;
use crate::vehicles::host::NativeVehicleGameHost;
use crate::vehicles::player::NativePlayer;

/// Safe command payload length below the 1022-byte `SV_SendServerCommand` limit.
const MAX_STATS_CMD_LEN: usize = 980;

impl NativeVehicleGameHost {
    /// Client command handler for debriefing and live stats commands:
    /// `impt`, `impkd`, `imwa`, `imws`, `sgstats`, `weaponstats`, `stshots`.
    pub(in crate::vehicles::host) fn handle_stats_command(
        &mut self,
        client_num: i32,
        cmd: &str,
        engine: &mut dyn GameEngineBridge,
    ) -> bool {
        if cmd.eq_ignore_ascii_case("impt") {
            let reply = self.build_impt_command();
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("impkd") {
            for line in self.build_impkd_commands() {
                engine.send_server_command(client_num, &line);
            }
            return true;
        }
        if cmd.eq_ignore_ascii_case("imwa") {
            let reply = self.build_imwa_command();
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("imws") {
            let target = if engine.argc() >= 2 {
                engine.argv(1).trim().parse::<i32>().unwrap_or(client_num)
            } else {
                client_num
            };
            let reply = self.build_imws_command(target);
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("sgstats") {
            let target = if engine.argc() >= 2 {
                engine.argv(1).trim().parse::<i32>().unwrap_or(client_num)
            } else {
                client_num
            };
            let reply = self.build_create_stats_command("gstats", target);
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("weaponstats") {
            let reply = self.build_create_stats_command("ws", client_num);
            engine.send_server_command(client_num, &reply);
            return true;
        }
        if cmd.eq_ignore_ascii_case("stshots") {
            let reply = self.build_wbstats_command();
            engine.send_server_command(client_num, &reply);
            return true;
        }
        false
    }

    fn max_active_slot(&self) -> usize {
        self.players
            .keys()
            .copied()
            .filter(|&c| c >= 0)
            .max()
            .map_or(0, |m| (m as usize).saturating_add(1))
    }

    /// `impt (<time_axis_ms> <time_allies_ms> <time_played_ms>)*` capped to stay under the
    /// reliable command byte budget.
    fn build_impt_command(&self) -> String {
        let slots = self.max_active_slot().max(1);
        let mut out = String::from("impt");
        for cid in 0..slots {
            let (ax, al, pl) = self.players.get(&(cid as i32)).map_or((0, 0, 0), |p| {
                (
                    p.stats.time_axis_ms,
                    p.stats.time_allies_ms,
                    p.stats.time_played_ms,
                )
            });
            let piece = format!(" {ax} {al} {pl}");
            if out.len() + piece.len() > MAX_STATS_CMD_LEN {
                break;
            }
            out.push_str(&piece);
        }
        out
    }

    /// `impkd0` (`0..32`), optional `impkd2`/`impkd3` (`64..128` for large Native servers), and
    /// `impkd1` (`32..64`, sent last so the client marks `got_kd = true` after all chunks arrive).
    fn build_impkd_commands(&self) -> Vec<String> {
        let build_chunk = |prefix: &str, start: usize, len: usize| -> String {
            let mut out = String::from(prefix);
            for cid in start..start + len {
                let (k, a, d, g, sk, tk, tg) =
                    self.players
                        .get(&(cid as i32))
                        .map_or((0, 0, 0, 0, 0, 0, 0), |p| {
                            let s = &p.stats;
                            (
                                s.kills,
                                s.assists,
                                s.deaths,
                                s.gibs,
                                s.self_kills,
                                s.team_kills,
                                s.team_gibs,
                            )
                        });
                let _ = write!(out, " {k} {a} {d} {g} {sk} {tk} {tg}");
            }
            out
        };
        let mut cmds = Vec::with_capacity(4);
        cmds.push(build_chunk("impkd0", 0, 32));
        let max_slot = self.max_active_slot();
        if max_slot > 64 {
            cmds.push(build_chunk("impkd2", 64, 32));
        }
        if max_slot > 96 {
            cmds.push(build_chunk("impkd3", 96, 32));
        }
        cmds.push(build_chunk("impkd1", 32, 32));
        cmds
    }

    /// `imwa (<acc:.1> <hs_pct:.1>)*` capped to stay under the reliable command byte budget.
    fn build_imwa_command(&self) -> String {
        let slots = self.max_active_slot().max(1);
        let mut out = String::from("imwa");
        for cid in 0..slots {
            let (acc, hs) = self
                .players
                .get(&(cid as i32))
                .map_or((0.0, 0.0), |p| p.stats.accuracy_and_headshot_pct());
            let piece = format!(" {acc:.1} {hs:.1}");
            if out.len() + piece.len() > MAX_STATS_CMD_LEN {
                break;
            }
            out.push_str(&piece);
        }
        out
    }

    /// `imws <head> <arms> <body> <legs> (<shots> <hits> <kills>)*28`.
    fn build_imws_command(&self, target: i32) -> String {
        let mut out = String::from("imws");
        let Some(p) = self.players.get(&target) else {
            out.push_str(" 0 0 0 0");
            for _ in 0..WS_MAX {
                out.push_str(" 0 0 0");
            }
            return out;
        };
        let r = p.stats.hit_regions;
        let _ = write!(out, " {} {} {} {}", r[0], r[1], r[2], r[3]);
        for w in &p.stats.weapons {
            let _ = write!(out, " {} {} {}", w.shots, w.hits, w.kills);
        }
        out
    }

    /// ET:Legacy `G_createStats` layout (`gstats` / `ws`), matching client `PlayerStats::parse_for`.
    fn build_create_stats_command(&self, prefix: &str, target: i32) -> String {
        let Some(p) = self.players.get(&target) else {
            return format!("{prefix} {target} 1 0 0");
        };
        let s = &p.stats;
        let mut weap_mask = 0u32;
        for (i, w) in s.weapons.iter().enumerate() {
            if w.has_activity() {
                weap_mask |= 1u32 << i;
            }
        }
        let mut out = format!("{prefix} {target} 1 {}", weap_mask as i32);
        for (i, w) in s.weapons.iter().enumerate() {
            if weap_mask & (1u32 << i) != 0 {
                let _ = write!(
                    out,
                    " {} {} {} {} {}",
                    w.hits, w.shots, w.kills, w.deaths, w.headshots
                );
            }
        }
        if weap_mask != 0 {
            let match_dur = self
                .last_frame_time
                .saturating_sub(self.xp_stats.match_start_ms)
                .max(1);
            let playtime_pct =
                (s.time_played_ms as f32 * 100.0 / match_dur as f32).clamp(0.0, 100.0);
            let _ = write!(
                out,
                " {} {} {} {} {} {} {} {} {} {:.1}",
                s.damage_given,
                s.damage_received,
                s.team_damage_given,
                s.team_damage_received,
                s.gibs,
                s.assists,
                s.self_kills,
                s.team_kills,
                s.team_gibs,
                playtime_pct
            );
        }
        let mut skill_mask = 0u32;
        for (i, &xp) in s.skill_xp.iter().enumerate() {
            if xp >= 1.0 {
                skill_mask |= 1u32 << i;
            }
        }
        let _ = write!(out, " {}", skill_mask as i32);
        for (i, &xp) in s.skill_xp.iter().enumerate() {
            if skill_mask & (1u32 << i) != 0 {
                let _ = write!(out, " {}", xp.floor() as i32);
            }
        }
        out
    }

    /// `wbstats (<weapon+1> <client> <hits> <shots> <kills> <deaths> <headshots>)* 0`
    /// (`+topshots` best player per active weapon).
    fn build_wbstats_command(&self) -> String {
        let mut out = String::from("wbstats");
        for w in 0..WS_MAX {
            let mut best: Option<(i32, WeaponStatCounter, f32)> = None;
            for (&cid, p) in &self.players {
                if p.spectator {
                    continue;
                }
                let st = p.stats.weapons[w];
                if st.shots <= 0 && st.kills <= 0 {
                    continue;
                }
                let acc = if st.shots > 0 {
                    st.hits as f32 / st.shots as f32
                } else {
                    0.0
                };
                let better = match best {
                    None => true,
                    Some((_, bw, bacc)) => {
                        acc > bacc + 1e-4
                            || ((acc - bacc).abs() <= 1e-4 && st.hits > bw.hits)
                            || (st.hits == bw.hits && st.kills > bw.kills)
                    }
                };
                if better {
                    best = Some((cid, st, acc));
                }
            }
            if let Some((cid, st, _)) = best {
                let piece = format!(
                    " {} {} {} {} {} {} {}",
                    w + 1,
                    cid,
                    st.hits,
                    st.shots,
                    st.kills,
                    st.deaths,
                    st.headshots
                );
                if out.len() + piece.len() + 2 > MAX_STATS_CMD_LEN {
                    break;
                }
                out.push_str(&piece);
            }
        }
        out.push_str(" 0");
        out
    }

    /// Per-skill team XP strings for `CS_AXIS_MAPS_XP` / `CS_ALLIED_MAPS_XP`.
    pub(super) fn build_team_maps_xp_strings(&self) -> (String, String) {
        let mut axis = [0i32; SK_NUM_SKILLS];
        let mut allies = [0i32; SK_NUM_SKILLS];
        for p in self.players.values() {
            if p.spectator {
                continue;
            }
            let dst = match p.team {
                EntityTeam::Axis => &mut axis,
                EntityTeam::Allies => &mut allies,
                EntityTeam::Neutral => continue,
            };
            for (slot, &xp) in dst.iter_mut().zip(&p.stats.skill_xp) {
                *slot = slot.saturating_add(xp.max(0.0).floor() as i32);
            }
        }
        let fmt = |vals: &[i32; SK_NUM_SKILLS]| {
            format!(
                "{} {} {} {} {} {} {}",
                vals[0], vals[1], vals[2], vals[3], vals[4], vals[5], vals[6]
            )
        };
        (fmt(&axis), fmt(&allies))
    }

    /// 21 classic W:ET end-of-round awards (`CS_ENDGAME_STATS`, `<client> <value> <team>` triples).
    pub(super) fn build_endgame_awards_configstring(&self) -> String {
        let active: Vec<(i32, &NativePlayer)> = self
            .players
            .iter()
            .filter(|(_, p)| !p.spectator && p.team != EntityTeam::Neutral)
            .map(|(&cid, p)| (cid, p))
            .collect();

        let best_by = |score: &dyn Fn(&NativePlayer) -> f32| -> (i32, f32, i32) {
            let mut best: Option<(i32, f32, i32)> = None;
            for &(cid, p) in &active {
                let v = score(p);
                if v <= 0.0 || !v.is_finite() {
                    continue;
                }
                let better = match best {
                    None => true,
                    Some((bcid, bv, _)) => v > bv || (v == bv && cid < bcid),
                };
                if better {
                    best = Some((cid, v, i32::from(p.team.wire_id())));
                }
            }
            best.unwrap_or((-1, 0.0, 0))
        };

        let highest_rank = best_by(&|p| p.stats.rank as f32);
        let highest_xp = best_by(&|p| p.stats.total_xp() as f32);
        let most_decorated = best_by(&|p| {
            p.stats
                .medals
                .iter()
                .map(|&m| i32::from(m != 0))
                .sum::<i32>() as f32
        });
        let highest_fragger = best_by(&|p| p.stats.kills as f32);
        let most_assists = best_by(&|p| p.stats.assists as f32);
        let best_skill = |sk: usize| best_by(&|p| p.stats.skill_xp[sk].floor());
        let highest_acc = best_by(&|p| p.stats.accuracy_and_headshot_pct().0);
        let highest_hs = best_by(&|p| p.stats.accuracy_and_headshot_pct().1);
        let best_survivor = best_by(&|p| {
            if p.stats.kills > 0 {
                p.stats.kills as f32 / p.stats.deaths.max(1) as f32
            } else {
                0.0
            }
        });
        let most_damage = best_by(&|p| p.stats.damage_given as f32);
        let most_gibs = best_by(&|p| p.stats.gibs as f32);
        let most_selfkills = best_by(&|p| p.stats.self_kills as f32);
        let most_deaths = best_by(&|p| p.stats.deaths as f32);
        let most_tks = best_by(&|p| p.stats.team_kills as f32);
        // Welcome Newbie! Award: lowest positive/zero XP among active players (only if someone has XP).
        let newbie = if active.iter().any(|(_, p)| p.stats.total_xp() > 0) {
            active
                .iter()
                .min_by(|(ca, pa), (cb, pb)| {
                    pa.stats
                        .total_xp()
                        .cmp(&pb.stats.total_xp())
                        .then(ca.cmp(cb))
                })
                .map_or((-1, 0.0, 0), |&(cid, p)| {
                    (cid, p.stats.total_xp() as f32, i32::from(p.team.wire_id()))
                })
        } else {
            (-1, 0.0, 0)
        };

        let awards = [
            highest_rank,
            highest_xp,
            most_decorated,
            highest_fragger,
            most_assists,
            best_skill(SK_BATTLE_SENSE),
            best_skill(SK_EXPLOSIVES_AND_CONSTRUCTION),
            best_skill(SK_FIRST_AID),
            best_skill(SK_SIGNALS),
            best_skill(SK_LIGHT_WEAPONS),
            best_skill(SK_HEAVY_WEAPONS),
            best_skill(SK_MILITARY_INTELLIGENCE),
            highest_acc,
            highest_hs,
            best_survivor,
            most_damage,
            most_gibs,
            most_selfkills,
            most_deaths,
            most_tks,
            newbie,
        ];

        let mut out = String::new();
        for (idx, (cid, val, team)) in awards.into_iter().enumerate() {
            if idx > 0 {
                out.push(' ');
            }
            if val.fract() == 0.0 {
                let _ = write!(out, "{cid} {} {team}", val as i64);
            } else {
                let _ = write!(out, "{cid} {val:.2} {team}");
            }
        }
        out
    }
}
