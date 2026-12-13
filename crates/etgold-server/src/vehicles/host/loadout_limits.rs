//! Per-team loadout reservations for 128-slot ETGold Worlds.

use std::fmt::Write;

use etgold_physics::bg_classes::{
    PC_SOLDIER, WP_BAZOOKA, WP_CARBINE, WP_FLAMETHROWER, WP_KAR98, WP_MOBILE_BROWNING,
    WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2, WP_PANZERFAUST,
};
use etgold_physics::owns_weapon;

use super::NativeVehicleGameHost;
use crate::config::NATIVE_MAX_CLIENTS;
use crate::game_abi::GameEngineBridge;
use crate::interest::EntityTeam;

const CS_TEAMRESTRICTIONS: u16 = 43;

#[derive(Debug, Clone, Copy)]
pub(super) struct Limit {
    pub label: &'static str,
    pub max: i32,
    pub is_class: bool,
}

#[derive(Debug)]
pub(super) struct LoadoutLimits {
    classes: [Limit; 5],
    weapons: [Limit; 5],
}

// CS_TEAMRESTRICTIONS w0..w4. Both factions' versions share a slot, including pickups.
const PRIMARIES: [&[i32]; 5] = [
    &[WP_MORTAR, WP_MORTAR2],
    &[WP_FLAMETHROWER],
    &[WP_MOBILE_MG42, WP_MOBILE_BROWNING],
    &[WP_PANZERFAUST, WP_BAZOOKA],
    &[WP_KAR98, WP_CARBINE],
];

/// Limbo needs the carried primary even when the player switches to a sidearm or tool.
pub(in crate::vehicles) fn restricted_primary(weapons: [i32; 2]) -> Option<i32> {
    PRIMARIES
        .into_iter()
        .flatten()
        .copied()
        .find(|&w| owns_weapon(weapons, w))
}

impl LoadoutLimits {
    pub(super) fn init(engine: &mut dyn GameEngineBridge) -> Option<Self> {
        if engine.egw_max_clients() != Some(NATIVE_MAX_CLIENTS) {
            engine.set_configstring(CS_TEAMRESTRICTIONS, "");
            return None;
        }
        // Read overrides without registering these defaults globally across map rotations.
        let cap = |name: &str, default| {
            engine
                .cvar_string(name)
                .trim()
                .parse::<i32>()
                .ok()
                .filter(|&n| (-1..=NATIVE_MAX_CLIENTS as i32).contains(&n))
                .unwrap_or(default)
        };
        // c0..c4 follow PC_* order. Soldier with the default SMG must always be available.
        let classes = [
            ("Soldier", -1),
            ("Medic", cap("team_maxMedics", 16)),
            ("Engineer", cap("team_maxEngineers", 16)),
            ("Field Ops", cap("team_maxFieldops", 6)),
            ("Covert Ops", cap("team_maxCovertops", 8)),
        ]
        .map(|(label, max)| Limit {
            label,
            max,
            is_class: true,
        });
        let weapons = [
            ("Mortar", cap("team_maxMortars", 3)),
            ("Flamethrower", cap("team_maxFlamers", 3)),
            ("Mobile MG", cap("team_maxMg42s", 8)),
            ("Rocket launcher", cap("team_maxPanzers", 4)),
            ("Rifle grenade", cap("team_maxRiflegrenades", 8)),
        ]
        .map(|(label, max)| Limit {
            label,
            max,
            is_class: false,
        });
        let mut info = String::new();
        for (key, limits) in [('c', classes), ('w', weapons)] {
            for (i, limit) in limits.iter().enumerate() {
                let _ = write!(info, r"\{key}{i}\{}", limit.max);
            }
        }
        engine.set_configstring(CS_TEAMRESTRICTIONS, &info);
        Some(Self { classes, weapons })
    }
}

impl NativeVehicleGameHost {
    /// Count each other teammate once per choice, including queued respawns. A pending
    /// switch cannot free a class or weapon the player can still use this life.
    pub(super) fn loadout_refusal(
        &self,
        client: i32,
        team: EntityTeam,
        class: i32,
        primary: i32,
    ) -> Option<Limit> {
        let limits = self.loadout_limits.as_ref()?;
        if class != PC_SOLDIER
            && let Some(&limit) = limits.classes.get(class as usize)
            && let Ok(max) = usize::try_from(limit.max)
        {
            let used = self
                .players
                .iter()
                .filter(|&(&cid, p)| {
                    cid != client
                        && !p.spectator
                        && p.team == team
                        && (p.player_class == class || p.latched_class == class)
                })
                .count();
            if used >= max {
                return Some(limit);
            }
        }
        self.weapon_refusal(client, team, primary)
    }

    pub(super) fn weapon_refusal(
        &self,
        client: i32,
        team: EntityTeam,
        primary: i32,
    ) -> Option<Limit> {
        let limits = self.loadout_limits.as_ref()?;
        let index = PRIMARIES
            .iter()
            .position(|group| group.contains(&primary))?;
        let limit = limits.weapons[index];
        let max = usize::try_from(limit.max).ok()?;
        let used = self
            .players
            .iter()
            .filter(|&(&cid, p)| {
                cid != client
                    && !p.spectator
                    && p.team == team
                    && PRIMARIES[index]
                        .iter()
                        .any(|&w| p.primary_weapon == w || owns_weapon(p.pm_ps.weapons, w))
            })
            .count();
        (used >= max).then_some(limit)
    }
}
