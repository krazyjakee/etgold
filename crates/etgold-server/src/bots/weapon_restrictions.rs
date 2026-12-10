//! Server weapon restrictions (`team_maxPanzers`, `team_maxMortars`, `team_maxFlamers`,
//! `team_maxMg42s`, `team_maxRiflegrenades`, `team_maxLandmines`), Omni-Bot `[HeavyWeapons]`
//! caps, and per-team / per-class weapon toggles for bot loadouts on respawn.
//!
//! Pure Rust (Bevy-free).

use std::collections::BTreeSet;

use etgold_cvar::CvarRegistry;
use etgold_physics::bg_classes::{
    WP_AKIMBO_COLT, WP_AKIMBO_LUGER, WP_AKIMBO_SILENCEDCOLT, WP_AKIMBO_SILENCEDLUGER, WP_BAZOOKA,
    WP_CARBINE, WP_COLT, WP_FG42, WP_FLAMETHROWER, WP_GARAND, WP_GPG40, WP_K43, WP_KAR98,
    WP_LANDMINE, WP_LUGER, WP_M7, WP_MOBILE_BROWNING, WP_MOBILE_MG42, WP_MORTAR, WP_MORTAR2,
    WP_MP34, WP_MP40, WP_PANZERFAUST, WP_SILENCED_COLT, WP_SILENCER, WP_STEN, WP_THOMPSON,
};

use super::classes::{ActiveHeavyCounts, BotLoadoutSelection, TeamWeaponLimits};
use super::lifecycle::BotClass;
use super::mod_compat::{ModBotCompat, ModCvarKey};
use super::omnibot_compat::OmniBotHeavyWeaponsConfig;
use super::path::BotTeam;

/// Default W:ET `team_maxLandmines` limit when unset.
pub const DEFAULT_TEAM_MAX_LANDMINES: usize = 10;

/// Parsed server weapon cap value (`-1` = unlimited, `0` = disabled, `N` = fixed, `"N%"` = percent
/// of team size).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WeaponLimitValue {
    /// `-1`: no explicit server cap (falls back to balanced team-size defaults).
    #[default]
    Unlimited,
    /// Fixed per-team count (`0` disables the weapon entirely).
    Fixed(usize),
    /// Percentage of active team size (`"10%"` -> `floor(team_size * pct / 100).max(1)` for
    /// `pct > 0` and `team_size > 0`, or `0` when `pct == 0`).
    Percent(u8),
}

impl WeaponLimitValue {
    /// Parse a W:ET cvar string (`"-1"`, `"0"`, `"2"`, `"15%"`). Unrecognized values degrade to
    /// [`Self::Unlimited`].
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let trimmed = raw.trim();
        if let Some(pct_str) = trimmed.strip_suffix('%') {
            if let Ok(pct) = pct_str.trim().parse::<i32>() {
                if pct < 0 {
                    return Self::Unlimited;
                }
                return Self::Percent(pct.min(100) as u8);
            }
            return Self::Unlimited;
        }
        match trimmed.parse::<i32>() {
            Ok(n) if n < 0 => Self::Unlimited,
            Ok(n) => Self::Fixed(n as usize),
            Err(_) => Self::Unlimited,
        }
    }

    /// Construct from a signed Omni-Bot INI integer (`< 0` -> `Unlimited`, `>= 0` -> `Fixed`).
    #[inline]
    #[must_use]
    pub const fn from_i32(raw: i32) -> Self {
        if raw < 0 {
            Self::Unlimited
        } else {
            Self::Fixed(raw as usize)
        }
    }

    /// Resolve this limit against `team_size`, returning `None` when [`Self::Unlimited`].
    #[must_use]
    pub const fn resolve(self, team_size: usize) -> Option<usize> {
        match self {
            Self::Unlimited => None,
            Self::Fixed(n) => Some(n),
            Self::Percent(0) => Some(0),
            Self::Percent(pct) => {
                if team_size == 0 {
                    Some(0)
                } else {
                    let count = (team_size * (pct as usize)) / 100;
                    Some(if count == 0 { 1 } else { count })
                }
            }
        }
    }
}

/// Active specialized weapon counts on one team, including Engineer rifle grenades and landmines.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestrictedHeavyCounts {
    pub panzer_bazooka: usize,
    pub mobile_mg: usize,
    pub mortar: usize,
    pub flamethrower: usize,
    pub scoped_sniper: usize,
    pub rifle_grenades: usize,
    pub active_landmines: usize,
}

impl From<ActiveHeavyCounts> for RestrictedHeavyCounts {
    fn from(base: ActiveHeavyCounts) -> Self {
        Self {
            panzer_bazooka: base.panzer_bazooka,
            mobile_mg: base.mobile_mg,
            mortar: base.mortar,
            flamethrower: base.flamethrower,
            scoped_sniper: base.scoped_sniper,
            rifle_grenades: 0,
            active_landmines: 0,
        }
    }
}

/// Concrete per-team weapon caps resolved for a given `team_size` and `total_players`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveWeaponLimits {
    pub max_panzer_bazooka: usize,
    pub max_mobile_mg: usize,
    pub max_mortar: usize,
    pub max_flamethrower: usize,
    pub max_riflegrenades: usize,
    pub max_scoped_sniper: usize,
    pub max_landmines: usize,
}

/// Scope key for per-team / per-class / global weapon disable toggles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct WeaponToggleKey {
    team: Option<BotTeam>,
    class: Option<BotClass>,
    weapon_id: u8,
}

/// Server-wide & Omni-Bot weapon restriction policy governing `team_maxPanzers`,
/// `team_maxMortars`, `team_maxFlamers`, `team_maxMg42s`, `team_maxRiflegrenades`,
/// `team_maxLandmines`, `[HeavyWeapons]` gates, and per-team / per-class weapon toggles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeaponRestrictions {
    pub max_panzers: WeaponLimitValue,
    pub max_mortars: WeaponLimitValue,
    pub max_flamers: WeaponLimitValue,
    pub max_mg42s: WeaponLimitValue,
    pub max_riflegrenades: WeaponLimitValue,
    pub max_snipers: WeaponLimitValue,
    pub max_landmines: WeaponLimitValue,
    /// Minimum total active players required before bots select Soldier heavy weapons.
    pub min_players_for_heavy: usize,
    /// Optional overall heavy-weapon percentage cap (`g_heavyWeaponRestriction` /
    /// `[HeavyWeapons]`).
    pub heavy_weapon_percent: Option<u8>,
    disabled_toggles: BTreeSet<WeaponToggleKey>,
}

impl Default for WeaponRestrictions {
    fn default() -> Self {
        Self {
            max_panzers: WeaponLimitValue::Unlimited,
            max_mortars: WeaponLimitValue::Unlimited,
            max_flamers: WeaponLimitValue::Unlimited,
            max_mg42s: WeaponLimitValue::Unlimited,
            max_riflegrenades: WeaponLimitValue::Unlimited,
            max_snipers: WeaponLimitValue::Unlimited,
            max_landmines: WeaponLimitValue::Fixed(DEFAULT_TEAM_MAX_LANDMINES),
            min_players_for_heavy: 0,
            heavy_weapon_percent: None,
            disabled_toggles: BTreeSet::new(),
        }
    }
}

impl WeaponRestrictions {
    /// Create a fresh [`WeaponRestrictions`] with stock W:ET defaults.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Synchronize `team_maxPanzers`, `team_maxMortars`, `team_maxFlamers`, `team_maxMg42s`,
    /// `team_maxRiflegrenades`, `team_maxLandmines`, and `g_heavyWeaponRestriction` from `cvars`,
    /// honoring mod-specific cvar aliases via `mod_compat`.
    pub fn sync_from_cvars(&mut self, cvars: &CvarRegistry, mod_compat: ModBotCompat) {
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::MaxPanzers) {
            self.max_panzers = WeaponLimitValue::parse(raw);
        }
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::MaxMortars) {
            self.max_mortars = WeaponLimitValue::parse(raw);
        }
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::MaxFlamers) {
            self.max_flamers = WeaponLimitValue::parse(raw);
        }
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::MaxMg42s) {
            self.max_mg42s = WeaponLimitValue::parse(raw);
        }
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::MaxRiflegrenades) {
            self.max_riflegrenades = WeaponLimitValue::parse(raw);
        }
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::MaxLandmines) {
            self.max_landmines = WeaponLimitValue::parse(raw);
        }
        if let Some(raw) = mod_compat.get_cvar_str(cvars, ModCvarKey::HeavyWeaponRestriction)
            && let Ok(pct) = raw.trim().trim_end_matches('%').parse::<i32>()
        {
            self.heavy_weapon_percent = if pct < 0 {
                None
            } else {
                Some(pct.min(100) as u8)
            };
        }
    }

    /// Apply parsed `[HeavyWeapons]` settings from `omni-bot.cfg`.
    pub fn apply_omnibot_heavy_weapons(&mut self, hw: &OmniBotHeavyWeaponsConfig) {
        if let Some(min_p) = hw.min_players_for_heavy {
            self.min_players_for_heavy = min_p.max(0) as usize;
        }
        if let Some(v) = hw.max_panzers {
            self.max_panzers = WeaponLimitValue::from_i32(v);
        }
        if let Some(v) = hw.max_mortars {
            self.max_mortars = WeaponLimitValue::from_i32(v);
        }
        if let Some(v) = hw.max_flamers {
            self.max_flamers = WeaponLimitValue::from_i32(v);
        }
        if let Some(v) = hw.max_mg42s {
            self.max_mg42s = WeaponLimitValue::from_i32(v);
        }
        if let Some(v) = hw.max_riflegrenades {
            self.max_riflegrenades = WeaponLimitValue::from_i32(v);
        }
        if let Some(v) = hw.max_snipers {
            self.max_snipers = WeaponLimitValue::from_i32(v);
        }
        if let Some(v) = hw.max_landmines {
            self.max_landmines = WeaponLimitValue::from_i32(v);
        }
        if let Some(pct) = hw.heavy_weapon_percent {
            self.heavy_weapon_percent = if pct < 0 {
                None
            } else {
                Some(pct.min(100) as u8)
            };
        }
    }

    /// Disable `weapon_id` for bots matching `(team, class)` (`None` acts as wildcard).
    pub fn disable_weapon(
        &mut self,
        team: Option<BotTeam>,
        class: Option<BotClass>,
        weapon_id: u8,
    ) {
        self.disabled_toggles.insert(WeaponToggleKey {
            team,
            class,
            weapon_id,
        });
    }

    /// Re-enable a previously disabled `(team, class, weapon_id)` toggle.
    pub fn enable_weapon(&mut self, team: Option<BotTeam>, class: Option<BotClass>, weapon_id: u8) {
        self.disabled_toggles.remove(&WeaponToggleKey {
            team,
            class,
            weapon_id,
        });
    }

    /// Clear all per-team / per-class weapon toggles.
    pub fn clear_toggles(&mut self) {
        self.disabled_toggles.clear();
    }

    /// Returns `true` if `weapon_id` is allowed for `(team, class)` under all toggle scopes.
    #[must_use]
    pub fn is_weapon_allowed(&self, team: BotTeam, class: BotClass, weapon_id: u8) -> bool {
        let probes = [
            WeaponToggleKey {
                team: None,
                class: None,
                weapon_id,
            },
            WeaponToggleKey {
                team: Some(team),
                class: None,
                weapon_id,
            },
            WeaponToggleKey {
                team: None,
                class: Some(class),
                weapon_id,
            },
            WeaponToggleKey {
                team: Some(team),
                class: Some(class),
                weapon_id,
            },
        ];
        !probes.iter().any(|k| self.disabled_toggles.contains(k))
    }

    /// Resolve effective per-team weapon caps for `team_size` and `total_players`.
    #[must_use]
    pub fn effective_limits(
        &self,
        team_size: usize,
        total_players: usize,
    ) -> EffectiveWeaponLimits {
        let defaults = TeamWeaponLimits::for_team_size(team_size);
        let heavy_unlocked = total_players >= self.min_players_for_heavy;

        let heavy_pct_cap = self.heavy_weapon_percent.map(|pct| {
            if pct == 0 || team_size == 0 {
                0
            } else {
                ((team_size * (pct as usize)) / 100).max(1)
            }
        });

        let resolve_heavy = |limit: WeaponLimitValue, fallback: usize| -> usize {
            if !heavy_unlocked {
                return 0;
            }
            let base = limit.resolve(team_size).unwrap_or(fallback);
            match heavy_pct_cap {
                Some(pct_cap) => base.min(pct_cap),
                None => base,
            }
        };

        let max_riflegrenades = self
            .max_riflegrenades
            .resolve(team_size)
            .unwrap_or_else(|| team_size.max(1));
        let max_scoped_sniper = self
            .max_snipers
            .resolve(team_size)
            .unwrap_or(defaults.max_scoped_sniper);
        let max_landmines = self
            .max_landmines
            .resolve(team_size)
            .unwrap_or(DEFAULT_TEAM_MAX_LANDMINES);

        EffectiveWeaponLimits {
            max_panzer_bazooka: resolve_heavy(self.max_panzers, defaults.max_panzer_bazooka),
            max_mobile_mg: resolve_heavy(self.max_mg42s, defaults.max_mobile_mg),
            max_mortar: resolve_heavy(self.max_mortars, defaults.max_mortar),
            max_flamethrower: resolve_heavy(self.max_flamers, defaults.max_flamethrower),
            max_riflegrenades,
            max_scoped_sniper,
            max_landmines,
        }
    }

    /// Returns `true` if an Engineer on `team` may plant another landmine without exceeding
    /// `team_maxLandmines` or landmine toggles.
    #[must_use]
    pub fn can_place_landmine(
        &self,
        team: BotTeam,
        active_team_mines: usize,
        team_size: usize,
    ) -> bool {
        if !self.is_weapon_allowed(team, BotClass::Engineer, WP_LANDMINE as u8) {
            return false;
        }
        let cap = self
            .max_landmines
            .resolve(team_size)
            .unwrap_or(DEFAULT_TEAM_MAX_LANDMINES);
        active_team_mines < cap
    }

    /// Select a legal primary and secondary loadout for a spawning bot on `(team, class)`,
    /// strictly enforcing `team_max*` cvars, `[HeavyWeapons]` caps, per-team/per-class toggles,
    /// optional profile `preferred_weapon`, and `mod_compat` weapon-ID translation.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn select_restricted_loadout(
        &self,
        team: BotTeam,
        class: BotClass,
        heavy_counts: &RestrictedHeavyCounts,
        team_size: usize,
        total_players: usize,
        light_weapons_lv4: bool,
        heavy_weapons_lv4: bool,
        preferred_weapon: Option<u8>,
        prefer_anti_vehicle: bool,
        prefer_indoor_cqb: bool,
        mod_compat: ModBotCompat,
    ) -> BotLoadoutSelection {
        let is_axis = team == BotTeam::Axis;
        let limits = self.effective_limits(team_size, total_players);
        let smg = if is_axis { WP_MP40 } else { WP_THOMPSON } as u8;
        let pistol = match (is_axis, class == BotClass::CovertOps, light_weapons_lv4) {
            (true, true, true) => WP_AKIMBO_SILENCEDLUGER as u8,
            (false, true, true) => WP_AKIMBO_SILENCEDCOLT as u8,
            (true, true, false) => WP_SILENCER as u8,
            (false, true, false) => WP_SILENCED_COLT as u8,
            (true, false, true) => WP_AKIMBO_LUGER as u8,
            (false, false, true) => WP_AKIMBO_COLT as u8,
            (true, false, false) => WP_LUGER as u8,
            (false, false, false) => WP_COLT as u8,
        };

        let can_panzer = heavy_counts.panzer_bazooka < limits.max_panzer_bazooka
            && self.is_weapon_allowed(
                team,
                BotClass::Soldier,
                if is_axis { WP_PANZERFAUST } else { WP_BAZOOKA } as u8,
            )
            && self.is_weapon_allowed(team, BotClass::Soldier, WP_PANZERFAUST as u8);
        let can_flamer = heavy_counts.flamethrower < limits.max_flamethrower
            && self.is_weapon_allowed(team, BotClass::Soldier, WP_FLAMETHROWER as u8);
        let can_mg = heavy_counts.mobile_mg < limits.max_mobile_mg
            && self.is_weapon_allowed(
                team,
                BotClass::Soldier,
                if is_axis {
                    WP_MOBILE_MG42
                } else {
                    WP_MOBILE_BROWNING
                } as u8,
            )
            && self.is_weapon_allowed(team, BotClass::Soldier, WP_MOBILE_MG42 as u8);
        let can_mortar = heavy_counts.mortar < limits.max_mortar
            && self.is_weapon_allowed(
                team,
                BotClass::Soldier,
                if is_axis { WP_MORTAR2 } else { WP_MORTAR } as u8,
            )
            && self.is_weapon_allowed(team, BotClass::Soldier, WP_MORTAR as u8);
        let eng_rifle = if is_axis { WP_KAR98 } else { WP_CARBINE } as u8;
        let eng_rg = if is_axis { WP_GPG40 } else { WP_M7 } as u8;
        let can_riflenade = heavy_counts.rifle_grenades < limits.max_riflegrenades
            && self.is_weapon_allowed(team, BotClass::Engineer, eng_rifle)
            && self.is_weapon_allowed(team, BotClass::Engineer, eng_rg);
        let cov_sniper = if is_axis { WP_K43 } else { WP_GARAND } as u8;
        let can_sniper = heavy_counts.scoped_sniper < limits.max_scoped_sniper
            && self.is_weapon_allowed(team, BotClass::CovertOps, cov_sniper);

        // Try honoring a profile's preferred weapon first if valid, allowed, and under cap.
        let mut chosen_primary: Option<u8> = None;
        if let Some(pref) = preferred_weapon {
            let pid = pref as i32;
            let pref_ok = match class {
                BotClass::Soldier => match pid {
                    WP_PANZERFAUST | WP_BAZOOKA => can_panzer,
                    WP_FLAMETHROWER => can_flamer,
                    WP_MOBILE_MG42 | WP_MOBILE_BROWNING => can_mg,
                    WP_MORTAR | WP_MORTAR2 => can_mortar,
                    WP_MP40 | WP_THOMPSON => self.is_weapon_allowed(team, class, smg),
                    _ => false,
                },
                BotClass::Engineer => match pid {
                    WP_KAR98 | WP_CARBINE | WP_GPG40 | WP_M7 => can_riflenade,
                    WP_MP40 | WP_THOMPSON => self.is_weapon_allowed(team, class, smg),
                    _ => false,
                },
                BotClass::CovertOps => match pid {
                    WP_K43 | WP_GARAND => can_sniper,
                    WP_STEN | WP_MP34 | WP_FG42 => self.is_weapon_allowed(team, class, pref),
                    _ => false,
                },
                BotClass::Medic | BotClass::FieldOps => {
                    matches!(pid, WP_MP40 | WP_THOMPSON) && self.is_weapon_allowed(team, class, smg)
                }
            };
            if pref_ok {
                chosen_primary = Some(match (class, pid) {
                    (BotClass::Engineer, WP_GPG40 | WP_M7) => eng_rifle,
                    (BotClass::Soldier, WP_PANZERFAUST | WP_BAZOOKA) => {
                        (if is_axis { WP_PANZERFAUST } else { WP_BAZOOKA }) as u8
                    }
                    (BotClass::Soldier, WP_MOBILE_MG42 | WP_MOBILE_BROWNING) => {
                        (if is_axis {
                            WP_MOBILE_MG42
                        } else {
                            WP_MOBILE_BROWNING
                        }) as u8
                    }
                    (BotClass::Soldier, WP_MORTAR | WP_MORTAR2) => {
                        (if is_axis { WP_MORTAR2 } else { WP_MORTAR }) as u8
                    }
                    (BotClass::CovertOps, WP_K43 | WP_GARAND) => cov_sniper,
                    (BotClass::CovertOps, WP_STEN | WP_MP34) => {
                        (if is_axis { WP_MP34 } else { WP_STEN }) as u8
                    }
                    (_, WP_MP40 | WP_THOMPSON) => smg,
                    _ => pref,
                });
            }
        }

        let primary_canonical = chosen_primary.unwrap_or_else(|| match class {
            BotClass::Medic | BotClass::FieldOps => smg,
            BotClass::Engineer => {
                if !prefer_indoor_cqb && can_riflenade {
                    eng_rifle
                } else {
                    smg
                }
            }
            BotClass::CovertOps => {
                let cov_smg = (if is_axis { WP_MP34 } else { WP_STEN }) as u8;
                if can_sniper && !prefer_indoor_cqb {
                    cov_sniper
                } else if self.is_weapon_allowed(team, BotClass::CovertOps, cov_smg) {
                    cov_smg
                } else if self.is_weapon_allowed(team, BotClass::CovertOps, WP_FG42 as u8) {
                    WP_FG42 as u8
                } else {
                    WP_STEN as u8
                }
            }
            BotClass::Soldier => {
                if prefer_anti_vehicle && can_panzer {
                    (if is_axis { WP_PANZERFAUST } else { WP_BAZOOKA }) as u8
                } else if prefer_indoor_cqb && can_flamer {
                    WP_FLAMETHROWER as u8
                } else if can_mg {
                    (if is_axis {
                        WP_MOBILE_MG42
                    } else {
                        WP_MOBILE_BROWNING
                    }) as u8
                } else if can_mortar {
                    (if is_axis { WP_MORTAR2 } else { WP_MORTAR }) as u8
                } else if can_panzer {
                    (if is_axis { WP_PANZERFAUST } else { WP_BAZOOKA }) as u8
                } else {
                    smg
                }
            }
        });

        let secondary_canonical = if class == BotClass::Soldier && heavy_weapons_lv4 {
            smg
        } else {
            pistol
        };

        BotLoadoutSelection {
            primary_weapon: mod_compat.adapt_loadout_weapon(primary_canonical, team),
            secondary_weapon: mod_compat.adapt_loadout_weapon(secondary_canonical, team),
        }
    }
}

#[cfg(test)]
mod tests {
    use etgold_cvar::CvarFlags;

    use super::*;
    use crate::bots::mod_compat::EtModKind;

    #[test]
    fn enforces_all_team_max_cvars_and_percentage_syntax_on_respawn_loadout() {
        let mut cvars = CvarRegistry::new();
        let _ = cvars.register("team_maxPanzers", "1", CvarFlags::empty());
        let _ = cvars.register("team_maxMortars", "0", CvarFlags::empty());
        let _ = cvars.register("team_maxFlamers", "0", CvarFlags::empty());
        let _ = cvars.register("team_maxMg42s", "10%", CvarFlags::empty());
        let _ = cvars.register("team_maxRiflegrenades", "0", CvarFlags::empty());
        let _ = cvars.register("team_maxLandmines", "4", CvarFlags::empty());

        let compat = ModBotCompat::new(EtModKind::Legacy);
        let mut restr = WeaponRestrictions::new();
        restr.sync_from_cvars(&cvars, compat);

        let lim = restr.effective_limits(10, 20);
        assert_eq!(lim.max_panzer_bazooka, 1);
        assert_eq!(lim.max_mortar, 0);
        assert_eq!(lim.max_flamethrower, 0);
        assert_eq!(lim.max_mobile_mg, 1); // 10% of 10 = 1
        assert_eq!(lim.max_riflegrenades, 0);
        assert_eq!(lim.max_landmines, 4);

        // Engineer must fall back to SMG when `team_maxRiflegrenades = 0`.
        let eng = restr.select_restricted_loadout(
            BotTeam::Axis,
            BotClass::Engineer,
            &RestrictedHeavyCounts::default(),
            10,
            20,
            false,
            false,
            Some(WP_KAR98 as u8),
            false,
            false,
            compat,
        );
        assert_eq!(eng.primary_weapon, WP_MP40 as u8);

        // Once 1 Panzer and 1 MG are already active on the team, Soldier falls back to SMG.
        let active = RestrictedHeavyCounts {
            panzer_bazooka: 1,
            mobile_mg: 1,
            ..Default::default()
        };
        let sold = restr.select_restricted_loadout(
            BotTeam::Allies,
            BotClass::Soldier,
            &active,
            10,
            20,
            false,
            false,
            Some(WP_BAZOOKA as u8),
            true,
            false,
            compat,
        );
        assert_eq!(sold.primary_weapon, WP_THOMPSON as u8);

        // Landmine cap `team_maxLandmines = 4`.
        assert!(restr.can_place_landmine(BotTeam::Axis, 3, 10));
        assert!(!restr.can_place_landmine(BotTeam::Axis, 4, 10));
    }

    #[test]
    fn honors_omnibot_heavy_weapons_min_players_and_per_team_class_toggles() {
        let mut restr = WeaponRestrictions::new();
        restr.apply_omnibot_heavy_weapons(&OmniBotHeavyWeaponsConfig {
            min_players_for_heavy: Some(8),
            max_panzers: Some(2),
            max_mortars: Some(1),
            max_flamers: Some(1),
            max_mg42s: Some(2),
            max_riflegrenades: Some(1),
            max_snipers: Some(1),
            max_landmines: Some(6),
            heavy_weapon_percent: Some(25),
        });

        let legacy = ModBotCompat::new(EtModKind::Legacy);
        // Below `MinPlayersForHeavy = 8`: Soldier heavy weapons are locked out -> SMG.
        let low_pop = restr.select_restricted_loadout(
            BotTeam::Axis,
            BotClass::Soldier,
            &RestrictedHeavyCounts::default(),
            3,
            6,
            false,
            false,
            Some(WP_PANZERFAUST as u8),
            true,
            false,
            legacy,
        );
        assert_eq!(low_pop.primary_weapon, WP_MP40 as u8);

        // At 10 total players with Panzerfaust disabled for Axis only: Axis gets MG42, Allies
        // still gets Bazooka.
        restr.disable_weapon(
            Some(BotTeam::Axis),
            Some(BotClass::Soldier),
            WP_PANZERFAUST as u8,
        );
        let axis_sold = restr.select_restricted_loadout(
            BotTeam::Axis,
            BotClass::Soldier,
            &RestrictedHeavyCounts::default(),
            5,
            10,
            false,
            false,
            Some(WP_PANZERFAUST as u8),
            true,
            false,
            legacy,
        );
        assert_eq!(axis_sold.primary_weapon, WP_MOBILE_MG42 as u8);

        let allies_sold = restr.select_restricted_loadout(
            BotTeam::Allies,
            BotClass::Soldier,
            &RestrictedHeavyCounts::default(),
            5,
            10,
            false,
            false,
            Some(WP_BAZOOKA as u8),
            true,
            false,
            legacy,
        );
        assert_eq!(allies_sold.primary_weapon, WP_BAZOOKA as u8);

        // On ETPro, Allies Bazooka is adapted safely to stock `WP_PANZERFAUST`.
        let etpro = ModBotCompat::new(EtModKind::EtPro);
        let etpro_allies = restr.select_restricted_loadout(
            BotTeam::Allies,
            BotClass::Soldier,
            &RestrictedHeavyCounts::default(),
            5,
            10,
            false,
            false,
            Some(WP_BAZOOKA as u8),
            true,
            false,
            etpro,
        );
        assert_eq!(etpro_allies.primary_weapon, WP_PANZERFAUST as u8);
    }
}
