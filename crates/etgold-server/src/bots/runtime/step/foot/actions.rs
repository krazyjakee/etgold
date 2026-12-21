//! Foot-bot utility-weapon fallback, MG42 gunner job execution, combat/firing overrides, and
//! low-health / low-ammo voice macro cues.

use etgold_net::buttons;
use etgold_physics::bg_classes::{
    WP_BINOCULARS, WP_DYNAMITE, WP_MOBILE_BROWNING_SET, WP_MOBILE_MG42_SET, WP_MORTAR_SET,
    WP_MORTAR2_SET,
};
use etgold_physics::{EntityFlags, WeaponState};
use glam::Vec3;

use crate::bots::BotTickOutput;
use crate::bots::classes::ClassAction;
use crate::bots::classic_modes::EmplacementStepInput;
use crate::bots::combat::{
    CombatMovementSuppress, HEAT_FEATHER_HIGH, WeaponCategory, WeaponSelectContext,
    compute_combat_movement, select_best_weapon, weapon_combat_spec,
};
use crate::bots::lifecycle::BotClass;
use crate::bots::locomotion::{BotDifficulty, look_angles_to, weapon_can_fire_underwater};
use crate::bots::mg42::Mg42Control;
use crate::bots::path::BotTeam;
use crate::bots::perception::{BotPosture, PerceivedTarget};
use crate::bots::runtime::BotRuntime;
use crate::bots::runtime::observation::{BotPlayerObservation, BotStepAction, BotWorldContext};
use crate::bots::vehicles::{AntiArmorDecision, evaluate_infantry_vs_vehicle};

/// Posture, weapon, aim, and button overrides produced by class brain / hazard / vehicle logic
/// for one foot-bot tick.
#[derive(Debug, Default)]
pub(super) struct FootClassOverrides {
    pub(super) weapon: Option<u8>,
    pub(super) crouch: bool,
    pub(super) prone: bool,
    pub(super) attack: bool,
    pub(super) activate: bool,
    pub(super) aim_override: Option<Vec3>,
    pub(super) disable_rifle_nade: bool,
    pub(super) hold_fire_stealth: bool,
}

impl FootClassOverrides {
    /// Stationary close-range class work (constructing / repairing with pliers, arming or
    /// defusing dynamite, reviving): hold position so the bot does not walk into the target or
    /// trigger stuck-recovery jump/strafe and `/kill` during a long build.
    #[inline]
    pub(super) const fn is_stationary_work(&self) -> bool {
        self.attack && self.aim_override.is_some()
    }
}

/// When no class action is overriding the weapon and the bot is left holding a utility tool
/// (binoculars, ammo pack, medkit, pliers after finishing its job), switch back to a combat
/// weapon so it doesn't wander unarmed.
pub(super) fn resolve_default_weapon(
    obs: &BotPlayerObservation,
    class_weapon_override: Option<u8>,
) -> u8 {
    if let Some(wp) = class_weapon_override {
        wp
    } else if (obs.weaponstate == WeaponState::Dropping as i32
        || obs.weaponstate == WeaponState::DroppingToReload as i32)
        && obs.next_weapon > 0
        && weapon_combat_spec(obs.next_weapon.clamp(0, 255) as u8).category
            != WeaponCategory::Utility
    {
        obs.next_weapon.clamp(0, 255) as u8
    } else if weapon_combat_spec(obs.weapon).category == WeaponCategory::Utility {
        let mut inv_buf = [crate::bots::combat::OwnedWeaponAmmo {
            weapon_id: 0,
            clip: 0,
            reserve: 0,
        }; crate::bots::runtime::observation::MAX_TRACKED_COMBAT_WEAPONS];
        let inv_len = obs.fill_owned_weapons_ammo(&mut inv_buf);
        let idle_ctx = WeaponSelectContext {
            target_distance: 512.0,
            target_is_vehicle: false,
            target_is_shielded: false,
            water_level: obs.water_level,
            current_weapon: obs.weapon,
            in_mid_duel: false,
            disable_rifle_nade: true,
            is_deployed_heavy: obs.deployed_heavy,
        };
        select_best_weapon(&inv_buf[..inv_len], &idle_ctx).unwrap_or(obs.weapon)
    } else {
        obs.weapon
    }
}

impl BotRuntime {
    /// Handle both unmounted MG42 approach/mount and mounted MG42 emplacement firing/dismount.
    /// Returns `Some(BotStepAction)` when the MG42 job fully owns this tick's command output.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_step_mg42(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        agent_team: BotTeam,
        best_target: Option<&PerceivedTarget>,
        ctx: &BotWorldContext<'_>,
        tick_out: &mut BotTickOutput,
    ) -> Option<BotStepAction> {
        let mg42_mounted =
            EntityFlags::from_bits_truncate(obs.e_flags as u32).contains(EntityFlags::MG42_ACTIVE);

        // Native MG42 gunner job: straight final approach to the mount spot, then aim at the gun
        // and tap `+activate`.
        if !mg42_mounted
            && let Some(control) = self.mg42.step_unmounted(
                slot,
                obs,
                best_target,
                ctx.mg42_emplacements,
                ctx.level_time_ms,
            )
        {
            let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
            let cmd = &mut tick_out.cmd;
            cmd.buttons &= !(buttons::BUTTON_ATTACK | buttons::BUTTON_ACTIVATE);
            cmd.wbuttons &= !buttons::WBUTTON_PRONE;
            cmd.up_move = 0;
            cmd.right_move = 0;
            match control {
                Mg42Control::Approach { target } => {
                    let (_, yaw) = look_angles_to(eye, target);
                    cmd.set_view_angles(
                        -obs.delta_angles.x,
                        yaw - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    let dist =
                        Vec3::new(target.x - obs.origin.x, target.y - obs.origin.y, 0.0).length();
                    cmd.forward_move = if dist > 96.0 { 127 } else { 64 };
                }
                Mg42Control::Mount { aim, press } => {
                    let (pitch, yaw) = look_angles_to(eye, aim);
                    cmd.set_view_angles(
                        pitch - obs.delta_angles.x,
                        yaw - obs.delta_angles.y,
                        -obs.delta_angles.z,
                    );
                    cmd.forward_move = 0;
                    if press {
                        cmd.buttons |= buttons::BUTTON_ACTIVATE;
                    }
                }
            }
            return Some(BotStepAction {
                slot_idx: slot,
                cmd: tick_out.cmd,
                client_commands: std::mem::take(&mut tick_out.client_commands),
            });
        }

        if !mg42_mounted {
            return None;
        }

        // Mounted MG42 emplacement controller: real arc, damage state, and idle / overheat /
        // reassignment dismounts.
        self.mg42_enemies_scratch.clear();
        if let Some(b) = self.brains.get(&slot) {
            for t in b.perception.targets().values() {
                if t.currently_visible {
                    self.mg42_enemies_scratch
                        .push(t.last_known_pos + Vec3::new(0.0, 0.0, t.posture.torso_height()));
                }
            }
        }
        let native = self.mg42.step_mounted(
            slot,
            obs,
            agent_team,
            !self.mg42_enemies_scratch.is_empty(),
            ctx.mg42_emplacements,
            ctx.level_time_ms,
        );
        let emp_in = EmplacementStepInput {
            gunner_pos: obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height()),
            dt_ms: ctx.dt_ms,
            barrel_heat: obs.weapon_heat_frac,
            intact: native.intact,
            health_fraction: (obs.health as f32 / obs.max_health.max(1) as f32).clamp(0.0, 1.0),
            visible_enemies: &self.mg42_enemies_scratch,
            incoming_damage_dir: None,
        };
        let brain = self.brains.entry(slot).or_default();
        if let Some(arc) = native.arc {
            brain.emplacement.arc = arc;
        }
        let emp_out = brain.emplacement.step(&emp_in);
        tick_out.cmd.set_view_angles(
            emp_out.aim_angles_deg[0] - obs.delta_angles.x,
            emp_out.aim_angles_deg[1] - obs.delta_angles.y,
            -obs.delta_angles.z,
        );
        if emp_out.fire {
            tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
        }
        if emp_out.dismount {
            self.mg42.note_controller_dismount(slot);
            tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if native.press_dismount {
            tick_out.cmd.buttons &= !buttons::BUTTON_ATTACK;
            tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        Some(BotStepAction {
            slot_idx: slot,
            cmd: tick_out.cmd,
            client_commands: std::mem::take(&mut tick_out.client_commands),
        })
    }

    /// Apply class posture/aim overrides, enemy combat aiming/firing/strafing, and NeedMedic /
    /// NeedAmmo voice macros onto `tick_out`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply_foot_combat_and_voice(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        agent_team: BotTeam,
        agent_class: BotClass,
        difficulty: BotDifficulty,
        active_bot_count: usize,
        now_u64: u64,
        preserve_route: bool,
        class_action: &ClassAction,
        overrides: &FootClassOverrides,
        best_target: Option<PerceivedTarget>,
        ctx: &BotWorldContext<'_>,
        tick_out: &mut BotTickOutput,
    ) {
        if overrides.crouch {
            tick_out.cmd.up_move = -127;
        }
        // `WBUTTON_PRONE` is an edge-triggered toggle in W:ET `pmove`: only pulse it when
        // transitioning into prone so prone Mobile MG42 / sniper / engineer bots never bounce.
        if overrides.prone && obs.posture != BotPosture::Prone {
            tick_out.cmd.wbuttons |= buttons::WBUTTON_PRONE;
        }
        if matches!(class_action, ClassAction::UndeployAndStand) {
            tick_out.cmd.buttons &= !buttons::BUTTON_ATTACK;
            if obs.deployed_heavy {
                tick_out.cmd.wbuttons |= buttons::WBUTTON_ATTACK2;
            }
            if obs.posture == BotPosture::Prone {
                tick_out.cmd.wbuttons |= buttons::WBUTTON_PRONE;
            }
        }
        if overrides.activate {
            tick_out.cmd.buttons |= buttons::BUTTON_ACTIVATE;
        }
        if let Some(wp) = overrides.weapon {
            tick_out.cmd.weapon = wp;
        }

        // Deployed Mobile MG42 / Mortar setup: hold position and pulse alt-fire (`WBUTTON_ATTACK2`)
        // to mount the bipod/tube before firing.
        let wp_id = i32::from(tick_out.cmd.weapon);
        let wants_mg_deploy = matches!(wp_id, WP_MOBILE_MG42_SET | WP_MOBILE_BROWNING_SET);
        let wants_mortar_deploy = matches!(wp_id, WP_MORTAR_SET | WP_MORTAR2_SET);
        let awaiting_heavy_deploy = (wants_mg_deploy || wants_mortar_deploy) && !obs.deployed_heavy;
        if awaiting_heavy_deploy {
            tick_out.cmd.forward_move = 0;
            tick_out.cmd.right_move = 0;
            tick_out.cmd.buttons &= !(buttons::BUTTON_SPRINT | buttons::BUTTON_ATTACK);
            if wants_mortar_deploy || obs.posture == BotPosture::Prone {
                tick_out.cmd.wbuttons |= buttons::WBUTTON_ATTACK2;
            }
        }

        let steering_yaw = tick_out.cmd.angles[1];
        let mut combat_aim_active = false;
        let aimable_target = best_target.filter(|t| {
            // Always engage visible targets. For occluded/audio contacts, only briefly glance at
            // recent high-threat contacts (just ducked behind cover or direct IncomingDamage) so
            // distant gunfire behind walls never forces multi-second sideways moonwalking.
            t.currently_visible
                || (t.threat_score >= 1.0
                    && ctx.level_time_ms.saturating_sub(t.last_seen_ms) <= 900)
        });
        if let Some(aim_pos) = overrides.aim_override {
            let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
            let (pitch, yaw) = look_angles_to(eye, aim_pos);
            tick_out.cmd.set_view_angles(
                pitch - obs.delta_angles.x,
                yaw - obs.delta_angles.y,
                -obs.delta_angles.z,
            );
            crate::bots::runtime::motion::reorient_movement(&mut tick_out.cmd, steering_yaw);
            let spec = weapon_combat_spec(tick_out.cmd.weapon);
            if wp_id == WP_BINOCULARS {
                // W:ET binocular artillery requires `+zoom` held while pressing `+attack`.
                tick_out.cmd.wbuttons |= buttons::WBUTTON_ZOOM;
                tick_out.cmd.forward_move = 0;
                tick_out.cmd.right_move = 0;
                tick_out.cmd.buttons &= !buttons::BUTTON_SPRINT;
            } else if spec.is_scoped {
                // Hold stationary while scoped so `pmove` never forces an unscope.
                tick_out.cmd.forward_move = 0;
                tick_out.cmd.right_move = 0;
                tick_out.cmd.buttons &= !buttons::BUTTON_SPRINT;
            }
            let overheat_blocked = spec.overheats && obs.weapon_heat_frac >= HEAT_FEATHER_HIGH;
            let underwater_blocked =
                obs.water_level >= 3 && !weapon_can_fire_underwater(tick_out.cmd.weapon);
            if overrides.attack
                && !awaiting_heavy_deploy
                && !overheat_blocked
                && !underwater_blocked
            {
                tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
                tick_out.cmd.forward_move = 0;
                tick_out.cmd.right_move = 0;
                tick_out.cmd.buttons &= !buttons::BUTTON_SPRINT;
            }
        } else if !overrides.hold_fire_stealth
            && let Some(mut target) = aimable_target
        {
            let mut engage_target = true;
            let mut forced_anti_armor_weapon: Option<u8> = None;
            if target.is_vehicle
                && let Some(enemy_veh) = ctx
                    .vehicles
                    .iter()
                    .find(|v| v.entity_num == target.entity_id)
            {
                let mut ids_buf =
                    [0i32; crate::bots::runtime::observation::MAX_TRACKED_COMBAT_WEAPONS + 4];
                let ids_len =
                    obs.fill_usable_anti_armor_weapon_ids(ctx.level_time_ms, &mut ids_buf);
                match evaluate_infantry_vs_vehicle(
                    obs.origin,
                    agent_class,
                    &ids_buf[..ids_len],
                    enemy_veh,
                ) {
                    AntiArmorDecision::EngageHull { weapon, aim_point } => {
                        let wp = weapon as u8;
                        tick_out.cmd.weapon = wp;
                        if enemy_veh.is_armored_against_small_arms() {
                            forced_anti_armor_weapon = Some(wp);
                        }
                        target.last_known_pos = aim_point - Vec3::new(0.0, 0.0, 48.0);
                    }
                    AntiArmorDecision::TargetExposedOccupant { aim_point, .. } => {
                        target.is_vehicle = false;
                        target.last_known_pos = aim_point - Vec3::new(0.0, 0.0, 30.0);
                    }
                    AntiArmorDecision::AvoidArmoredHull => {
                        engage_target = false;
                    }
                }
            }

            if engage_target {
                // Keep the anti-armor explosive / grenade chosen for an armored hull instead of
                // letting `select_best_weapon` overwrite it back to an SMG/rifle.
                if forced_anti_armor_weapon.is_none() {
                    // Prevent scoped-rifle vs `pm_forced_weapon_switches` unscope loops while
                    // moving fast (`pmove` forces unscope when speed > 127 u/s and not walking).
                    let moving_fast = obs.velocity.length() > 110.0;
                    let mut inv_buf = [crate::bots::combat::OwnedWeaponAmmo {
                        weapon_id: 0,
                        clip: 0,
                        reserve: 0,
                    };
                        crate::bots::runtime::observation::MAX_TRACKED_COMBAT_WEAPONS];
                    let raw_len = obs.fill_owned_weapons_ammo(&mut inv_buf);
                    let inv_len = if moving_fast {
                        let mut write = 0usize;
                        for read in 0..raw_len {
                            let item = inv_buf[read];
                            if weapon_combat_spec(item.weapon_id).category
                                != WeaponCategory::ScopedRifle
                            {
                                inv_buf[write] = item;
                                write += 1;
                            }
                        }
                        write
                    } else {
                        raw_len
                    };
                    let inventory = &inv_buf[..inv_len];
                    let in_flight_weapon = if (obs.weaponstate == WeaponState::Dropping as i32
                        || obs.weaponstate == WeaponState::DroppingToReload as i32)
                        && obs.next_weapon > 0
                    {
                        obs.next_weapon.clamp(0, 255) as u8
                    } else {
                        tick_out.cmd.weapon
                    };
                    let wp_ctx = WeaponSelectContext {
                        target_distance: target.distance,
                        target_is_vehicle: target.is_vehicle,
                        target_is_shielded: target.is_shielded,
                        water_level: obs.water_level,
                        current_weapon: in_flight_weapon,
                        in_mid_duel: target.currently_visible && target.distance < 800.0,
                        disable_rifle_nade: overrides.disable_rifle_nade,
                        is_deployed_heavy: obs.deployed_heavy,
                    };
                    if let Some(best_wp) = select_best_weapon(inventory, &wp_ctx) {
                        tick_out.cmd.weapon = best_wp;
                    }
                }

                if ctx.friendly_fire {
                    self.tick_scratch.fill_friendly_positions(agent_team, slot);
                } else {
                    self.tick_scratch.friendly_positions.clear();
                }
                let eye = obs.origin + Vec3::new(0.0, 0.0, obs.posture.eye_height());
                let aim_out = {
                    let brain = self.brains.entry(slot).or_default();
                    brain.aim.update(
                        ctx.level_time_ms,
                        ctx.dt_ms,
                        eye,
                        obs.view_angles,
                        obs.delta_angles,
                        tick_out.cmd.weapon,
                        obs.weapon_heat_frac,
                        obs.water_level,
                        &target,
                        difficulty,
                        &self.tick_scratch.friendly_positions,
                        ctx.friendly_fire,
                    )
                };
                tick_out.cmd.angles = aim_out.quantized_cmd_angles;
                combat_aim_active = true;
                crate::bots::runtime::motion::reorient_movement(&mut tick_out.cmd, steering_yaw);
                tick_out.cmd.buttons |= aim_out.buttons;
                tick_out.cmd.wbuttons |= aim_out.wbuttons;

                let suppress = CombatMovementSuppress {
                    reviving: matches!(class_action, ClassAction::MoveAndUse { .. }),
                    zoomed: obs.zoomed,
                    deployed_heavy: obs.deployed_heavy,
                    on_ladder: obs.on_ladder,
                    swimming: obs.water_level >= 2,
                    prone: obs.posture == BotPosture::Prone,
                };
                let cm = compute_combat_movement(
                    ctx.level_time_ms,
                    obs.health,
                    obs.reloading,
                    obs.sprint_time_ms,
                    target.distance,
                    difficulty,
                    suppress,
                );
                if target.currently_visible && !preserve_route {
                    if cm.right_move != 0 {
                        tick_out.cmd.right_move = cm.right_move;
                    }
                    if cm.retreat_to_cover {
                        tick_out.cmd.forward_move = cm.forward_move;
                    }
                    if cm.up_move != 0 {
                        tick_out.cmd.up_move = cm.up_move;
                    }
                    if cm.sprint {
                        tick_out.cmd.buttons |= buttons::BUTTON_SPRINT;
                    }
                }
            }
        } else if overrides.attack {
            tick_out.cmd.buttons |= buttons::BUTTON_ATTACK;
        }

        if !combat_aim_active && let Some(brain) = self.brains.get_mut(&slot) {
            brain.aim.sync_angles(obs.view_angles);
        }

        // PM_CheckGrenade pauses the pending action on every held tick. Release only
        // after pmove has accepted the press, and keep it released through the delay.
        if i32::from(obs.weapon) == WP_DYNAMITE
            && obs.weaponstate == WeaponState::Firing as i32
            && obs.weapon_delay > 0
        {
            tick_out.cmd.buttons &= !buttons::BUTTON_ATTACK;
        }

        if obs.alive
            && let Some(macro_kind) = self.brains.get(&slot).and_then(|b| b.requests.next())
            && let Some(cmd) = self.try_emit_voice_macro(
                slot,
                agent_team,
                active_bot_count,
                macro_kind,
                ctx.level_time_ms,
                now_u64,
                false,
            )
        {
            tick_out.client_commands.push(cmd.to_owned());
            // A team cooldown may defer a request. Only latch a call that got through.
            self.brains
                .entry(slot)
                .or_default()
                .requests
                .sent(macro_kind);
        }
    }
}
