//! Cvar reload classification and per-shot baseline snapshot/restore for batch scene captures.

use std::collections::{BTreeMap, BTreeSet};

use etgold_cvar::{CvarFlags, CvarRegistry};

use crate::render::image_quality::LATCHED_RENDER_CVARS;
use crate::render::visual_lab::GRADUATED_VISUAL_LAB_CVARS;
use crate::ui::video::VIDEO_CVAR_NAMES;

/// Visual Lab / preset cvars that are baked at map load time and require a map reload when
/// toggled between shots or variants on the same map.
const MAP_RELOAD_CVARS: &[&str] = &[
    "r_expMultiScaleNormals",
    "r_expPatchSubdivisions",
    "r_expPbrSidecars",
    "r_expWaterTessellation",
    "r_expDeluxemaps",
    "r_expPom",
    "r_visualPreset",
];

/// Latched renderer cvars handled cleanly by `VidRestartEvent` (`apply_latched_render_cvars` +
/// active map reload).
const RENDER_RELOAD_CVARS: &[&str] = &["r_textureAnisotropy"];

/// Display / window cvars that cannot safely be changed mid-session in a batch render.
const UNSUPPORTED_VIDEO_CVARS: &[&str] = &[
    "r_mode",
    "r_customwidth",
    "r_customheight",
    "r_fullscreen",
    "r_noborder",
    "r_displayRefresh",
];

/// Granular graphics cvars overwritten by `write_preset_graphics_cvars` when `r_visualPreset`
/// changes, snapshotted alongside `r_visualPreset` to guarantee zero bleed-through.
const PRESET_CONTROLLED_CVARS: &[&str] = &[
    "r_shadowQuality",
    "r_ssao",
    "r_bloomIntensity",
    "r_antialiasing",
    "r_waterQuality",
    "r_particleQuality",
    "r_textureStreaming",
    "r_textureVramBudgetMb",
];

/// How changing a cvar between two shots/variants must be handled by the batch runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::capture) enum CvarReloadPolicy {
    /// Applies live with no map reload required.
    Live,
    /// Requires reloading the active map so load-time meshes/lightmaps/textures rebuild.
    MapReload,
    /// Requires `VidRestartEvent` latched-render refresh + active map reload.
    VidRestartRenderReload,
    /// Cannot change mid-session (ROM, INIT, display mode, filesystem, network, audio device,
    /// or other non-renderer `CvarFlags::LATCH` cvars).
    Unsupported(&'static str),
}

/// Classifies what reload action (if any) changing `name` mid-session requires.
#[must_use]
pub(in crate::capture) fn classify_cvar_change(reg: &CvarRegistry, name: &str) -> CvarReloadPolicy {
    if name.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("fs_")) {
        return CvarReloadPolicy::Unsupported("filesystem cvars cannot change mid-session");
    }
    if name
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("net_"))
    {
        return CvarReloadPolicy::Unsupported("network cvars cannot change mid-session");
    }
    if name.eq_ignore_ascii_case("s_device") {
        return CvarReloadPolicy::Unsupported("audio device cvar cannot change mid-session");
    }
    if UNSUPPORTED_VIDEO_CVARS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(name))
    {
        return CvarReloadPolicy::Unsupported(
            "latched display/window cvars cannot change mid-session; set top-level width/height",
        );
    }
    if LATCHED_RENDER_CVARS
        .iter()
        .chain(RENDER_RELOAD_CVARS.iter())
        .any(|v| v.eq_ignore_ascii_case(name))
    {
        return CvarReloadPolicy::VidRestartRenderReload;
    }
    if MAP_RELOAD_CVARS
        .iter()
        .any(|v| v.eq_ignore_ascii_case(name))
    {
        return CvarReloadPolicy::MapReload;
    }
    if let Some(cvar) = reg.get(name) {
        let flags = cvar.flags();
        if flags.contains(CvarFlags::ROM) {
            return CvarReloadPolicy::Unsupported("read-only (ROM) cvar cannot be changed");
        }
        if flags.contains(CvarFlags::INIT) {
            return CvarReloadPolicy::Unsupported("startup-only (INIT) cvar cannot be changed");
        }
        if flags.contains(CvarFlags::LATCH) {
            if VIDEO_CVAR_NAMES
                .iter()
                .any(|v| v.eq_ignore_ascii_case(name))
            {
                return CvarReloadPolicy::Unsupported(
                    "latched display cvar requires vid_restart and cannot change mid-session",
                );
            }
            return CvarReloadPolicy::Unsupported(
                "latched cvar requires a subsystem restart and cannot change mid-session",
            );
        }
    }
    CvarReloadPolicy::Live
}

/// Summary of applying one render item's cvar overrides (plus restoring prior item overrides).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct CvarApplyOutcome {
    pub(super) any_changed: bool,
    pub(super) needs_map_reload: bool,
    pub(super) needs_vid_restart: bool,
    pub(super) preset_changed: bool,
}

/// Records pre-shot cvar values before any per-shot/per-variant override mutates them so every
/// transition restores unmodified cvars cleanly with zero bleed-through.
#[derive(Debug, Default)]
pub(super) struct SceneCvarBaseline {
    /// Original active value before any per-shot override (`None` = cvar did not exist before).
    originals: BTreeMap<String, Option<String>>,
    /// Lowercase cvar keys currently overridden by the active render item.
    active_keys: BTreeSet<String>,
}

impl SceneCvarBaseline {
    fn snapshot_if_unseen(&mut self, reg: &CvarRegistry, name: &str) {
        let key = name.to_ascii_lowercase();
        self.originals
            .entry(key)
            .or_insert_with(|| reg.get_str(name).map(str::to_owned));
    }

    fn snapshot_preset_dependents(
        &mut self,
        reg: &CvarRegistry,
        extra_keys: &mut BTreeSet<String>,
    ) {
        for &name in PRESET_CONTROLLED_CVARS {
            self.snapshot_if_unseen(reg, name);
            extra_keys.insert(name.to_ascii_lowercase());
        }
        for &(name, _, _) in GRADUATED_VISUAL_LAB_CVARS {
            self.snapshot_if_unseen(reg, name);
            extra_keys.insert(name.to_ascii_lowercase());
        }
    }

    /// Restores cvars touched by previous shots that are not in `desired`, then applies `desired`
    /// overrides. Validates all changes before mutating `reg` so unsupported latched/ROM/INIT
    /// cvars fail cleanly without partially mutating state.
    pub(super) fn apply_item_overrides(
        &mut self,
        reg: &mut CvarRegistry,
        desired: &BTreeMap<String, String>,
    ) -> Result<CvarApplyOutcome, String> {
        let mut desired_lower: BTreeMap<String, (&str, &str)> = BTreeMap::new();
        for (name, val) in desired {
            desired_lower.insert(name.to_ascii_lowercase(), (name.as_str(), val.as_str()));
        }

        let mut outcome = CvarApplyOutcome::default();

        // Phase 1: Validate every planned restore and override before mutating the registry.
        for key in &self.active_keys {
            if desired_lower.contains_key(key) {
                continue;
            }
            let orig = self.originals.get(key).and_then(Option::as_deref);
            let current = reg.get_str(key);
            if current != orig {
                match classify_cvar_change(reg, key) {
                    CvarReloadPolicy::Live => {}
                    CvarReloadPolicy::MapReload => outcome.needs_map_reload = true,
                    CvarReloadPolicy::VidRestartRenderReload => outcome.needs_vid_restart = true,
                    CvarReloadPolicy::Unsupported(reason) => {
                        return Err(format!("cannot restore cvar '{key}': {reason}"));
                    }
                }
                if key == "r_visualpreset" {
                    outcome.preset_changed = true;
                }
            }
        }

        for (key, &(orig_name, val)) in &desired_lower {
            let current = reg.get_str(orig_name);
            if current != Some(val) {
                match classify_cvar_change(reg, orig_name) {
                    CvarReloadPolicy::Live => {}
                    CvarReloadPolicy::MapReload => outcome.needs_map_reload = true,
                    CvarReloadPolicy::VidRestartRenderReload => outcome.needs_vid_restart = true,
                    CvarReloadPolicy::Unsupported(reason) => {
                        return Err(format!("cannot override cvar '{orig_name}': {reason}"));
                    }
                }
                if key == "r_visualpreset" {
                    outcome.preset_changed = true;
                }
            }
        }

        // Phase 2: Snapshot originals for new overrides (plus preset-driven cvars if needed).
        let mut next_active: BTreeSet<String> = desired_lower.keys().cloned().collect();
        if desired_lower.contains_key("r_visualpreset") {
            self.snapshot_preset_dependents(reg, &mut next_active);
        }
        for &(orig_name, _) in desired_lower.values() {
            self.snapshot_if_unseen(reg, orig_name);
        }

        // Phase 3: Restore cvars from previous shots that are no longer overridden.
        let keys_to_restore: Vec<String> = self
            .active_keys
            .iter()
            .filter(|k| !desired_lower.contains_key(*k))
            .cloned()
            .collect();
        for key in keys_to_restore {
            let orig = self.originals.get(&key).cloned().flatten();
            let current = reg.get_str(&key);
            match orig {
                Some(ref val) => {
                    if current != Some(val.as_str()) {
                        reg.force_set(&key, val)
                            .map_err(|e| format!("failed to restore cvar '{key}': {e}"))?;
                        outcome.any_changed = true;
                    }
                }
                None => {
                    if reg.remove(&key).is_some() {
                        outcome.any_changed = true;
                    }
                }
            }
        }

        // Phase 4: Apply desired overrides for the current render item.
        for &(orig_name, val) in desired_lower.values() {
            if reg.get_str(orig_name) != Some(val) {
                reg.force_set(orig_name, val)
                    .map_err(|e| format!("failed to set cvar '{orig_name}': {e}"))?;
                outcome.any_changed = true;
            }
        }

        self.active_keys = next_active;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cvar_baseline_restores_between_shots_without_bleed_through() {
        let mut reg = CvarRegistry::new();
        reg.register("r_expDirLightgrid", "1", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("r_expSoftParticles", "0", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("r_gamma", "1.3", CvarFlags::ARCHIVE).unwrap();

        let mut baseline = SceneCvarBaseline::default();

        // Shot 1, variant "off": override r_expDirLightgrid=0 and custom user cvar.
        let mut s1_off = BTreeMap::new();
        s1_off.insert("r_expDirLightgrid".to_owned(), "0".to_owned());
        s1_off.insert("r_expSoftParticles".to_owned(), "0".to_owned());
        s1_off.insert("custom_temp_flag".to_owned(), "42".to_owned());
        let out = baseline.apply_item_overrides(&mut reg, &s1_off).unwrap();
        assert!(out.any_changed);
        assert!(!out.needs_map_reload);
        assert!(!out.needs_vid_restart);
        assert_eq!(reg.get_str("r_expDirLightgrid"), Some("0"));
        assert_eq!(reg.get_str("custom_temp_flag"), Some("42"));

        // Shot 1, variant "on": flips r_expSoftParticles=1, drops custom_temp_flag.
        let mut s1_on = BTreeMap::new();
        s1_on.insert("r_expDirLightgrid".to_owned(), "0".to_owned());
        s1_on.insert("r_expSoftParticles".to_owned(), "1".to_owned());
        let out = baseline.apply_item_overrides(&mut reg, &s1_on).unwrap();
        assert!(out.any_changed);
        assert_eq!(reg.get_str("r_expDirLightgrid"), Some("0"));
        assert_eq!(reg.get_str("r_expSoftParticles"), Some("1"));
        assert_eq!(reg.get_str("custom_temp_flag"), None);

        // Shot 2 (no overrides): everything restores cleanly to pre-shot baseline.
        let empty = BTreeMap::new();
        let out = baseline.apply_item_overrides(&mut reg, &empty).unwrap();
        assert!(out.any_changed);
        assert_eq!(reg.get_str("r_expDirLightgrid"), Some("1"));
        assert_eq!(reg.get_str("r_expSoftParticles"), Some("0"));
        assert_eq!(reg.get_str("r_gamma"), Some("1.3"));
    }

    #[test]
    fn classifies_latched_and_reload_cvars_cleanly() {
        let mut reg = CvarRegistry::new();
        reg.register("r_mode", "-1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        reg.register("r_picmip", "0", CvarFlags::ARCHIVE | CvarFlags::LATCH)
            .unwrap();
        reg.register("r_expWaterTessellation", "0", CvarFlags::ARCHIVE)
            .unwrap();
        reg.register("com_pid", "123", CvarFlags::ROM).unwrap();
        reg.register("custom_latched", "0", CvarFlags::LATCH)
            .unwrap();

        assert!(matches!(
            classify_cvar_change(&reg, "r_mode"),
            CvarReloadPolicy::Unsupported(_)
        ));
        assert!(matches!(
            classify_cvar_change(&reg, "com_pid"),
            CvarReloadPolicy::Unsupported(_)
        ));
        assert!(matches!(
            classify_cvar_change(&reg, "custom_latched"),
            CvarReloadPolicy::Unsupported(_)
        ));
        assert_eq!(
            classify_cvar_change(&reg, "r_picmip"),
            CvarReloadPolicy::VidRestartRenderReload
        );
        assert_eq!(
            classify_cvar_change(&reg, "r_expWaterTessellation"),
            CvarReloadPolicy::MapReload
        );

        // Applying an unsupported latched video cvar fails fast without mutating the registry.
        let mut baseline = SceneCvarBaseline::default();
        let mut bad = BTreeMap::new();
        bad.insert("r_mode".to_owned(), "4".to_owned());
        let err = baseline.apply_item_overrides(&mut reg, &bad).unwrap_err();
        assert!(err.contains("r_mode"));
        assert_eq!(reg.get_str("r_mode"), Some("-1"));

        // Applying a latched render cvar flags needs_vid_restart, and restoring it does too.
        let mut picmip = BTreeMap::new();
        picmip.insert("r_picmip".to_owned(), "2".to_owned());
        let out = baseline.apply_item_overrides(&mut reg, &picmip).unwrap();
        assert!(out.needs_vid_restart);
        assert_eq!(reg.get_str("r_picmip"), Some("2"));

        let out_restore = baseline
            .apply_item_overrides(&mut reg, &BTreeMap::new())
            .unwrap();
        assert!(out_restore.needs_vid_restart);
        assert_eq!(reg.get_str("r_picmip"), Some("0"));
    }
}
