//! Gore / mark / effect cvars (`cg_gibs`, `cg_showblood`, `cg_bloodPuff`, `cg_bloodTime`,
//! `cg_markTime`, `cg_brassTime`, `cg_tracer*`) mapped to VFX enable flags and lifetimes
//! (ET:Legacy `cg_effects.c`, `cg_marks.c`, `cg_localents.c`, `cg_weapons.c`).

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use crate::ui::CvarStore;
use crate::vfx::decals::DecalKind;

/// `(name, ET:Legacy default, CVAR_CHEAT)` from `cg_cvars.c`; the rest are `CVAR_ARCHIVE`.
pub const GORE_CVARS: &[(&str, &str, bool)] = &[
    ("cg_gibs", "1", false),
    ("cg_showblood", "1", false),
    ("cg_bloodPuff", "1", false),
    ("cg_bloodTime", "120", false),
    ("cg_markTime", "20000", false),
    ("cg_brassTime", "2500", false),
    ("cg_tracers", "1", false),
    ("cg_tracerChance", "0.4", true),
    ("cg_tracerWidth", "0.8", true),
    ("cg_tracerLength", "160", true),
    ("cg_tracerSpeed", "4500", true),
];

/// `(name, competitive value)` written by the Competitive / Classic preset.
pub const COMPETITIVE_GORE: &[(&str, &str)] = &[
    ("cg_gibs", "0"),
    ("cg_bloodPuff", "0"),
    ("cg_bloodTime", "0"),
    ("cg_brassTime", "0"),
];

/// Registers [`GORE_CVARS`] (existing values, e.g. from an imported `etconfig.cfg`, are kept).
pub fn register_gore_cvars(reg: &mut CvarRegistry) {
    for &(name, default, cheat) in GORE_CVARS {
        let flags = if cheat {
            CvarFlags::CHEAT
        } else {
            CvarFlags::ARCHIVE
        };
        let _ = reg.register(name, default, flags);
    }
}

/// Applies the gore part of a graphics preset. Competitive switches cvars still at their
/// ET default to [`COMPETITIVE_GORE`]; the other presets restore cvars still at the
/// competitive value, so values the player tuned by hand are never overwritten.
pub fn apply_gore_preset(reg: &mut CvarRegistry, competitive: bool) {
    for &(name, comp) in COMPETITIVE_GORE {
        let Some(default) = GORE_CVARS
            .iter()
            .find(|(n, _, _)| *n == name)
            .map(|(_, d, _)| *d)
        else {
            continue;
        };
        let (from, to) = if competitive {
            (default, comp)
        } else {
            (comp, default)
        };
        if reg.get_str(name) == Some(from) {
            let _ = reg.set(name, to);
        }
    }
}

/// Snapshot of the gore / effect cvars used where effects are spawned.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct GoreSettings {
    /// `cg_gibs`.
    pub gibs: bool,
    /// `cg_showblood`.
    pub show_blood: bool,
    /// `cg_bloodPuff`.
    pub blood_puff: bool,
    /// `cg_bloodTime` (seconds).
    pub blood_time_secs: i32,
    /// `cg_markTime` (msec).
    pub mark_time_ms: i32,
    /// `cg_brassTime` (msec).
    pub brass_time_ms: i32,
    /// `cg_tracers` (`0` off).
    pub tracers: i32,
    /// `cg_tracerChance`.
    pub tracer_chance: f32,
    /// `cg_tracerWidth` (half width, units).
    pub tracer_width: f32,
    /// `cg_tracerLength` (units).
    pub tracer_length: f32,
    /// `cg_tracerSpeed` (units / second).
    pub tracer_speed: f32,
}

impl Default for GoreSettings {
    fn default() -> Self {
        Self {
            gibs: true,
            show_blood: true,
            blood_puff: true,
            blood_time_secs: 120,
            mark_time_ms: 20_000,
            brass_time_ms: 2500,
            tracers: 1,
            tracer_chance: 0.4,
            tracer_width: 0.8,
            tracer_length: 160.0,
            tracer_speed: 4500.0,
        }
    }
}

impl GoreSettings {
    /// Reads every cvar that exists (missing or unparsable ones keep their default).
    #[must_use]
    pub fn from_cvars(reg: &CvarRegistry) -> Self {
        let d = Self::default();
        let f = |name: &str, def: f32| {
            reg.get_str(name)
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(def)
        };
        let i = |name: &str, def: i32| f(name, def as f32) as i32;
        let b = |name: &str, def: bool| i(name, i32::from(def)) != 0;
        Self {
            gibs: b("cg_gibs", d.gibs),
            show_blood: b("cg_showblood", d.show_blood),
            blood_puff: b("cg_bloodPuff", d.blood_puff),
            blood_time_secs: i("cg_bloodTime", d.blood_time_secs),
            mark_time_ms: i("cg_markTime", d.mark_time_ms),
            brass_time_ms: i("cg_brassTime", d.brass_time_ms),
            tracers: i("cg_tracers", d.tracers),
            tracer_chance: f("cg_tracerChance", d.tracer_chance),
            tracer_width: f("cg_tracerWidth", d.tracer_width).max(0.0),
            tracer_length: f("cg_tracerLength", d.tracer_length).max(0.0),
            tracer_speed: f("cg_tracerSpeed", d.tracer_speed),
        }
    }

    /// `CG_GibPlayer`: `if (!cg_blood.integer || !cg_gibs.integer) return`.
    #[must_use]
    pub const fn gibs_enabled(&self) -> bool {
        self.show_blood && self.gibs
    }

    /// `CG_Bleed` / bullet blood puff: `cg_showblood` and `cg_bloodPuff`.
    #[must_use]
    pub const fn blood_puff_enabled(&self) -> bool {
        self.show_blood && self.blood_puff
    }

    /// Decal lifetime in seconds, or `None` when the decal must not be spawned
    /// (`CG_ImpactMark` returns for `cg_markTime 0`; blood marks also need `cg_showblood`
    /// and `cg_bloodTime`, which is in seconds).
    #[must_use]
    pub fn decal_lifetime_secs(&self, kind: DecalKind) -> Option<f32> {
        if self.mark_time_ms <= 0 {
            return None;
        }
        match kind {
            DecalKind::Blood => {
                (self.show_blood && self.blood_time_secs > 0).then_some(self.blood_time_secs as f32)
            }
            DecalKind::BulletHole
            | DecalKind::BulletHoleMetal
            | DecalKind::BulletHoleWood
            | DecalKind::BulletHoleGlass
            | DecalKind::ScorchMark
            | DecalKind::Footprint => Some(self.mark_time_ms as f32 / 1000.0),
        }
    }

    /// Brass lifetime in seconds (`le->endTime = startTime + cg_brassTime`), `None` for
    /// `cg_brassTime <= 0`.
    #[must_use]
    pub fn brass_lifetime_secs(&self) -> Option<f32> {
        (self.brass_time_ms > 0).then_some(self.brass_time_ms as f32 / 1000.0)
    }

    /// `CG_Bullet`: a tracer is drawn when `cg_tracers` is on and `random() < cg_tracerChance`.
    #[must_use]
    pub fn tracer_allowed(&self, roll: f32) -> bool {
        self.tracers != 0 && roll < self.tracer_chance
    }

    /// `CG_SpawnTracer`: `(streak length, flight time in seconds)` for a tracer covering
    /// `distance`, or `None` when it is shorter than two streak lengths or the speed is invalid.
    #[must_use]
    pub fn tracer_flight(&self, distance: f32) -> Option<(f32, f32)> {
        let length = self.tracer_length.max(1.0);
        if distance < 2.0 * length || self.tracer_speed <= 0.0 {
            return None;
        }
        Some((length, (distance - length) / self.tracer_speed))
    }
}

/// `Startup`: registers [`GORE_CVARS`] in the shared cvar store.
pub fn register_gore_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    if let Some(mut cvars) = cvars {
        register_gore_cvars(&mut cvars.0);
    }
}

/// `Update`: refreshes [`GoreSettings`] when cvars change (console, cfg / etconfig import).
pub fn sync_gore_settings_system(cvars: Option<Res<CvarStore>>, mut gore: ResMut<GoreSettings>) {
    let Some(cvars) = cvars else {
        return;
    };
    if !cvars.is_changed() {
        return;
    }
    let next = GoreSettings::from_cvars(&cvars.0);
    if *gore != next {
        *gore = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_defaults_match_et_legacy() {
        let mut reg = CvarRegistry::new();
        let _ = reg.set("cg_markTime", "5000");
        register_gore_cvars(&mut reg);
        let gore = GoreSettings::from_cvars(&reg);
        assert_eq!(
            gore,
            GoreSettings {
                mark_time_ms: 5000,
                ..GoreSettings::default()
            }
        );
        assert!(
            reg.get("cg_tracerSpeed")
                .unwrap()
                .flags()
                .contains(CvarFlags::CHEAT)
        );
        assert!(
            reg.get("cg_gibs")
                .unwrap()
                .flags()
                .contains(CvarFlags::ARCHIVE)
        );
    }

    #[test]
    fn cvars_map_to_effect_lifetimes() {
        let mut gore = GoreSettings {
            mark_time_ms: 5000,
            ..GoreSettings::default()
        };
        assert_eq!(gore.decal_lifetime_secs(DecalKind::BulletHole), Some(5.0));
        assert_eq!(gore.decal_lifetime_secs(DecalKind::Blood), Some(120.0));
        assert_eq!(gore.brass_lifetime_secs(), Some(2.5));
        assert_eq!(gore.tracer_flight(4500.0 + 160.0), Some((160.0, 1.0)));
        assert_eq!(gore.tracer_flight(300.0), None);

        gore.show_blood = false;
        assert_eq!(gore.decal_lifetime_secs(DecalKind::Blood), None);
        assert!(!gore.gibs_enabled());
        assert!(!gore.blood_puff_enabled());

        gore.mark_time_ms = 0;
        gore.brass_time_ms = 0;
        assert_eq!(gore.decal_lifetime_secs(DecalKind::ScorchMark), None);
        assert_eq!(gore.brass_lifetime_secs(), None);
    }

    #[test]
    fn competitive_preset_only_touches_untuned_cvars() {
        let mut reg = CvarRegistry::new();
        register_gore_cvars(&mut reg);
        let _ = reg.set("cg_brassTime", "1000");
        apply_gore_preset(&mut reg, true);
        assert_eq!(reg.get_str("cg_gibs"), Some("0"));
        assert_eq!(reg.get_str("cg_bloodTime"), Some("0"));
        assert_eq!(reg.get_str("cg_brassTime"), Some("1000"));
        apply_gore_preset(&mut reg, false);
        assert_eq!(reg.get_str("cg_gibs"), Some("1"));
        assert_eq!(reg.get_str("cg_bloodTime"), Some("120"));
        assert_eq!(reg.get_str("cg_brassTime"), Some("1000"));
    }
}
