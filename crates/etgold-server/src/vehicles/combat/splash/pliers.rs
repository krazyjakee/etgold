//! Engineer pliers arm/defuse/disarm logic and ordnance cursor hints.

use etgold_physics::bg_classes::{PC_COVERTOPS, WP_LANDMINE};
use etgold_physics::{CollisionWorld, MASK_SOLID, angle_vectors, weapon_entry};
use glam::Vec3;

use super::ordnance::LANDMINE_SPOT_INTERVAL_MS;
use crate::interest::EntityTeam;
use crate::vehicles::host::xp_stats::SK_EXPLOSIVES_AND_CONSTRUCTION;
use crate::vehicles::objective_feedback::{DYNAMITE_DEFUSED, DYNAMITE_PLANTED};
use crate::vehicles::ordnance::OrdnanceKind;
use crate::vehicles::player::{PC_ENGINEER, WP_PLIERS};
use crate::vehicles::{
    NativeVehicleGameHost, ray_aabb_distance, sync_pmove_weapon_state, weapon_slot,
};

/// `CH_BREAKABLE_DIST`: `Weapon_Engineer` only works on a charge whose trace hit point lies
/// within this distance of the eye.
const CH_BREAKABLE_DIST: f32 = 64.0;
/// `HINT_DISARM` (`hintType_t` = 39): engineer pliers on a charge, with arm/defuse progress.
const HINT_DISARM: i32 = 39;
/// `HINT_LANDMINE` (`hintType_t` = 44): covert ops binocular spotting progress.
const HINT_LANDMINE: i32 = 44;
/// g_weapon.c weapFireTable resting bounding box of dynamite and satchels (the box the
/// `trap_EngineerTrace` eye trace hits), relative to the charge origin.
const DYNAMITE_TRACE_MINS: Vec3 = Vec3::new(-12.0, -12.0, 0.0);
const DYNAMITE_TRACE_MAXS: Vec3 = Vec3::new(12.0, 12.0, 20.0);
/// g_weapon.c weapFireTable resting bounding box of a landmine.
const LANDMINE_TRACE_MINS: Vec3 = Vec3::new(-16.0, -16.0, 0.0);
const LANDMINE_TRACE_MAXS: Vec3 = Vec3::new(16.0, 16.0, 16.0);
/// g_weapon.c `SATCHEL_DISARM_RATE` / `SATCHEL_TASK_COMPLETED` (`G_DisarmSatchel`).
const SATCHEL_DISARM_PROGRESS_PER_HIT: i32 = 3;
const SATCHEL_DISARM_COMPLETED: i32 = 250;
/// g_weapon.c:Weapon_Engineer `DYNAMITE_ARM_RATE` / `DYNAMITE_ARMED_COMPLETED`.
const ARM_PROGRESS_PER_HIT: i32 = 7;
/// g_weapon.c:Weapon_Engineer `LANDMINE_ARM_RATE` (about 1.05 s of pliers to arm).
const LANDMINE_ARM_PROGRESS_PER_HIT: i32 = 12;
/// `DYNAMITE_DISARM_RATE` / `LANDMINE_DISARM_RATE`.
const DEFUSE_PROGRESS_PER_HIT: i32 = 3;
const DYNAMITE_DEFUSE_COMPLETED: i32 = 248;
/// `LANDMINE_TASK_COMPLETED` (landmine arm and defuse).
const LANDMINE_DEFUSE_COMPLETED: i32 = 250;
const DYNAMITE_FUSE_MS: i32 = 30_000;

impl NativeVehicleGameHost {
    /// `Weapon_Engineer` / `trap_EngineerTrace`: the dynamite, landmine or satchel whose resting
    /// box the eye trace of `engineer`'s pliers enters first within `CH_BREAKABLE_DIST`, with the
    /// engineer's team. Solid world, brushes and vehicles between the eye and the charge block
    /// it; players and bodies never do (`G_TempTraceIgnorePlayersAndBodies`).
    fn pliers_charge_target(
        &self,
        engineer: i32,
        world: &dyn CollisionWorld,
    ) -> Option<(usize, EntityTeam)> {
        let (eye, forward, team) = self
            .players
            .get(&engineer)
            .filter(|p| !p.spectator && p.health > 0 && p.seat.is_none())
            .map(|p| {
                let (forward, _, _) = angle_vectors(p.pm_ps.view_angles);
                (
                    p.pm_ps.origin + Vec3::new(0.0, 0.0, p.pm_ps.view_height as f32),
                    forward.normalize_or_zero(),
                    p.team,
                )
            })?;
        if forward == Vec3::ZERO || !eye.is_finite() {
            return None;
        }
        let (idx, dist) = self
            .ordnance
            .live
            .iter()
            .enumerate()
            .filter(|(_, o)| {
                // Weapon_Engineer: a triggered landmine can still be defused while someone
                // stands on it ("don't move, engineer!").
                (o.spec.kind == OrdnanceKind::Landmine
                    || o.spec.kind == OrdnanceKind::Satchel
                    || (o.spec.kind == OrdnanceKind::Dynamite && !o.triggered))
                    && !o.path.is_moving()
            })
            .filter_map(|(idx, o)| {
                let (mins, maxs) = if o.spec.kind == OrdnanceKind::Landmine {
                    (LANDMINE_TRACE_MINS, LANDMINE_TRACE_MAXS)
                } else {
                    (DYNAMITE_TRACE_MINS, DYNAMITE_TRACE_MAXS)
                };
                ray_aabb_distance(
                    eye,
                    forward,
                    o.origin + mins,
                    o.origin + maxs,
                    CH_BREAKABLE_DIST,
                )
                .map(|dist| (idx, dist))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))?;
        // Line of sight: stop just short of the box face so a charge lying on the floor or
        // against a wall is not blocked by the surface it rests on.
        let hit = eye + forward * (dist - 1.0).max(0.0);
        let tr = world.trace_world_and_entities(
            eye,
            hit,
            Vec3::ZERO,
            Vec3::ZERO,
            engineer,
            MASK_SOLID,
            false,
        );
        (!tr.start_solid && tr.fraction >= 1.0).then_some((idx, team))
    }

    /// `G_CheckForCursorHints` (`ET_MISSILE`): `HINT_DISARM` with the arm / defuse progress
    /// (`traceEnt->health`) so the client draws the progress bar for an engineer with pliers.
    pub(in crate::vehicles) fn ordnance_cursor_hint(
        &mut self,
        client_num: i32,
        world: &dyn CollisionWorld,
    ) {
        // g_main.c:G_CheckForCursorHints: a covert ops spotting a landmine sees `HINT_LANDMINE`
        // with the spotting progress for 500 ms after each spotting pass.
        let now = self.last_frame_time;
        let spotting = self
            .ordnance
            .mine_spot_hints
            .get(&client_num)
            .copied()
            .filter(|&(at_ms, _)| now.saturating_sub(at_ms) < LANDMINE_SPOT_INTERVAL_MS);
        if let Some((_, progress)) = spotting
            && let Some(p) = self.players.get_mut(&client_num)
            && p.player_class == PC_COVERTOPS
        {
            p.wire_ps.server_cursor_hint = HINT_LANDMINE;
            p.wire_ps.server_cursor_hint_val = progress;
            return;
        }
        let holds_pliers = self.players.get(&client_num).is_some_and(|p| {
            p.player_class == PC_ENGINEER && p.wire_ps.weapon == WP_PLIERS && p.seat.is_none()
        });
        if !holds_pliers {
            return;
        }
        let Some((idx, team)) = self.pliers_charge_target(client_num, world) else {
            return;
        };
        let o = &self.ordnance.live[idx];
        // Any engineer may defuse an armed charge or disarm a satchel; only the owning team
        // arms one.
        let actionable = o.armed || o.spec.kind == OrdnanceKind::Satchel || o.team == team;
        if !actionable {
            return;
        }
        let val = o.progress.clamp(0, 255);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.wire_ps.server_cursor_hint = HINT_DISARM;
            p.wire_ps.server_cursor_hint_val = val;
        }
    }

    /// `Weapon_Engineer` on a charge, once per pliers fire event: `G_ArmDynamite` /
    /// `G_ArmLandmine` for the owning team only, `G_DisarmDynamite` / `G_DisarmLandmine` for any
    /// engineer (own team included) once the 1 s post-arm grace has passed, and
    /// `G_DisarmSatchel` for any engineer.
    pub(in crate::vehicles) fn pliers_charge_work(
        &mut self,
        engineer: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let target = self.pliers_charge_target(engineer, world);
        let Some((idx, team)) = target else {
            return;
        };
        if self.ordnance.live[idx].spec.kind == OrdnanceKind::Satchel {
            self.pliers_disarm_satchel(engineer, idx, level_time);
            return;
        }
        // Map objectives: no dynamite at friendly objectives; announce planted / defused
        // with the `PM_DYNAMITE` popup (`G_DynamitePlantedAnnoucement` / `G_DisarmDynamite`), or
        // a centre-print for objectives without a `CS_OID_TRIGGERS` slot.
        let (charge_pos, charge_kind, charge_armed, charge_team) = {
            let o = &self.ordnance.live[idx];
            (o.origin, o.spec.kind, o.armed, o.team)
        };
        let mut objective_note: Option<String> = None;
        let mut objective_popup: Option<(i32, i32)> = None;
        if charge_kind == OrdnanceKind::Dynamite {
            if !charge_armed && charge_team == team {
                match self.objectives_arm_check(team, charge_pos) {
                    Err(msg) => {
                        self.ordnance.notify(engineer, msg);
                        return;
                    }
                    Ok(Some(name)) => {
                        objective_popup = self
                            .dynamite_objective_oid(team, charge_pos, true)
                            .map(|oid| (DYNAMITE_PLANTED, oid));
                        if objective_popup.is_none() {
                            objective_note = Some(format!(
                                "cp \"{} dynamite planted at the {name}!\"",
                                crate::objectives::team_label(team)
                            ));
                        }
                    }
                    Ok(None) => {}
                }
            } else if charge_armed && charge_team != team {
                objective_popup = self
                    .dynamite_objective_oid(team, charge_pos, false)
                    .map(|oid| (DYNAMITE_DEFUSED, oid));
                if objective_popup.is_none() {
                    objective_note = self
                        .objective_name_near(charge_pos)
                        .map(|name| format!("cp \"Dynamite defused at the {name}!\""));
                }
            }
        }
        let o = &mut self.ordnance.live[idx];
        let name = if o.spec.kind == OrdnanceKind::Dynamite {
            "Dynamite"
        } else {
            "Landmine"
        };
        if !o.armed {
            if o.team != team {
                return;
            }
            o.progress += if o.spec.kind == OrdnanceKind::Dynamite {
                ARM_PROGRESS_PER_HIT
            } else {
                LANDMINE_ARM_PROGRESS_PER_HIT
            };
            if o.progress < 250 {
                return;
            }
            o.armed = true;
            o.armed_at_ms = level_time;
            // Prevents the arming engineer from immediately starting a defuse.
            o.progress = 5;
            if o.spec.kind == OrdnanceKind::Dynamite {
                o.fuse_at_ms = Some(level_time.saturating_add(DYNAMITE_FUSE_MS));
                o.expire_at_ms = level_time.saturating_add(DYNAMITE_FUSE_MS + 1_000);
            } else {
                o.expire_at_ms = level_time.saturating_add(600_000);
            }
            self.ordnance
                .notify(engineer, format!("cp \"{name} armed!\""));
            if let Some((action, oid)) = objective_popup {
                self.dynamite_popup(action, oid, team, level_time);
            } else if let Some(note) = objective_note.take() {
                self.ordnance.notify(-1, note);
            }
            if name == "Dynamite" {
                let msg = "cpm \"Dynamite planted: 30 seconds to detonation!\"".to_owned();
                let mates: Vec<i32> = self
                    .players
                    .iter()
                    .filter(|(_, p)| !p.spectator && p.team == team)
                    .map(|(&c, _)| c)
                    .collect();
                for mate in mates {
                    self.ordnance.notify(mate, msg.clone());
                }
                self.add_skill_points(
                    engineer,
                    SK_EXPLOSIVES_AND_CONSTRUCTION,
                    3.0,
                    "planting dynamite",
                );
            } else {
                self.add_skill_points(
                    engineer,
                    SK_EXPLOSIVES_AND_CONSTRUCTION,
                    1.0,
                    "arming a landmine",
                );
            }
        } else if level_time >= o.armed_at_ms.saturating_add(1_000) {
            // No team check: a team may lift its own mines or defuse its own dynamite.
            o.progress += DEFUSE_PROGRESS_PER_HIT;
            let done = if o.spec.kind == OrdnanceKind::Dynamite {
                DYNAMITE_DEFUSE_COMPLETED
            } else {
                LANDMINE_DEFUSE_COMPLETED
            };
            if o.progress < done {
                return;
            }
            let removed = self.ordnance.live.remove(idx);
            self.ordnance.pool.free(removed.entity_num, level_time);
            if removed.spec.kind == OrdnanceKind::Landmine {
                self.refund_landmine(engineer);
            }
            self.ordnance
                .notify(engineer, format!("cp \"{name} defused!\""));
            if removed.team != team {
                let (xp, reason) = if removed.spec.kind == OrdnanceKind::Dynamite {
                    (5.0, "defusing dynamite")
                } else {
                    (3.0, "disarming a landmine")
                };
                self.add_skill_points(engineer, SK_EXPLOSIVES_AND_CONSTRUCTION, xp, reason);
            }
            if let Some((action, oid)) = objective_popup {
                self.dynamite_popup(action, oid, team, level_time);
            } else if let Some(note) = objective_note.take() {
                self.ordnance.notify(-1, note);
            }
        }
    }

    /// `G_DisarmSatchel`: +3 per pliers hit from any engineer; at 250 the satchel is removed and
    /// `G_FreeSatchel` gives its owner the satchel back in place of the detonator.
    fn pliers_disarm_satchel(&mut self, engineer: i32, idx: usize, level_time: i32) {
        let Some(o) = self.ordnance.live.get_mut(idx) else {
            return;
        };
        o.progress += SATCHEL_DISARM_PROGRESS_PER_HIT;
        if o.progress < SATCHEL_DISARM_COMPLETED {
            return;
        }
        let removed = self.ordnance.live.remove(idx);
        self.ordnance.pool.free(removed.entity_num, level_time);
        self.reset_satchel_detonator(removed.owner);
        self.ordnance
            .notify(engineer, "cp \"Satchel charge disarmed\"".to_owned());
        if self
            .players
            .get(&engineer)
            .is_some_and(|p| p.team != removed.team)
        {
            self.add_skill_points(
                engineer,
                SK_EXPLOSIVES_AND_CONSTRUCTION,
                3.0,
                "disarming a satchel",
            );
        }
    }

    /// `G_DisarmLandmine` -> `Add_Ammo(ent, WP_LANDMINE, 1, qfalse)`: one landmine back into
    /// `ps.ammo`, capped at `BG_MaxAmmoForWeapon` less the clip (landmines use no clip).
    fn refund_landmine(&mut self, engineer: i32) {
        let Some(p) = self.players.get_mut(&engineer) else {
            return;
        };
        let wd = weapon_entry(WP_LANDMINE);
        let ammo = weapon_slot(wd.ammo_index);
        let clip = weapon_slot(wd.clip_index);
        let mut max_ammo = wd.max_ammo;
        if !wd.use_clip {
            max_ammo -= p.pm_ps.ammoclip[clip];
        }
        p.pm_ps.ammo[ammo] = p.pm_ps.ammo[ammo].saturating_add(1).min(max_ammo).max(0);
        sync_pmove_weapon_state(&p.pm_ps, &mut p.wire_ps, p.health);
    }
}
