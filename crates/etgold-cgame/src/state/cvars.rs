//! `CG_UpdateCvars`: view, weapon-switching and prediction cvars.

use super::CGameRuntime;
use crate::engine_api::ClientEngineApi;

impl CGameRuntime {
    /// `CG_UpdateCvars`: read the view, weapon-switching and prediction cvars through `get` and
    /// return the new `cg_uinfo` value when it changed (`CG_setClientFlags`); the host must
    /// store it in the `cg_uinfo` userinfo cvar so the server sees it.
    pub fn update_cvars(&mut self, get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let f = |name: &str| get(name).and_then(|v| v.trim().parse::<f32>().ok());
        self.update_cvars_f32(&f)
    }

    /// Generation-gated, zero-allocation [`Self::update_cvars`] for hosts that can borrow cvar
    /// values: skips all lookups when `generation` matches the last applied generation.
    pub fn update_cvars_if_changed<'a>(
        &mut self,
        generation: u64,
        get: impl Fn(&str) -> Option<&'a str>,
    ) -> Option<String> {
        if self.last_cvar_generation == Some(generation) {
            return None;
        }
        let f = |name: &str| get(name).and_then(|v| v.trim().parse::<f32>().ok());
        let uinfo = self.update_cvars_f32(&f);
        self.last_cvar_generation = Some(generation);
        uinfo
    }

    /// Record the host's cvar generation (for example after writing `cg_uinfo` back to the
    /// registry so the write itself does not trigger an extra refresh on the next frame).
    pub const fn set_cvar_generation(&mut self, generation: u64) {
        self.last_cvar_generation = Some(generation);
    }

    fn update_cvars_f32(&mut self, f: &dyn Fn(&str) -> Option<f32>) -> Option<String> {
        let i = |name: &str| f(name).map(|v| v as i32);
        let b = |name: &str, cur: bool| i(name).map_or(cur, |v| v != 0);
        self.update_prediction_cvars(&i);

        let vs = &mut self.view.settings;
        vs.fov = f("cg_fov").unwrap_or(vs.fov);
        vs.bobbing = f("cg_bobbing").unwrap_or(vs.bobbing);
        vs.third_person = i("cg_thirdPerson").unwrap_or(vs.third_person);
        vs.third_person_range = f("cg_thirdPersonRange").unwrap_or(vs.third_person_range);
        vs.third_person_angle = f("cg_thirdPersonAngle").unwrap_or(vs.third_person_angle);
        vs.zoom_default_sniper = f("cg_zoomDefaultSniper").unwrap_or(vs.zoom_default_sniper);
        vs.zoom_step_sniper = f("cg_zoomStepSniper").unwrap_or(vs.zoom_step_sniper);
        vs.scoped_sensitivity_scaler =
            f("cg_scopedSensitivityScaler").unwrap_or(vs.scoped_sensitivity_scaler);
        vs.developer = b("developer", vs.developer);
        vs.weapzoom_fov = f("cg_weapzoomFov").unwrap_or(vs.weapzoom_fov);
        vs.weapzoom_in_time_ms = i("cg_weapzoomInTimeMs").unwrap_or(vs.weapzoom_in_time_ms);
        vs.weapzoom_out_time_ms = i("cg_weapzoomOutTimeMs").unwrap_or(vs.weapzoom_out_time_ms);
        vs.weapzoom_sensitivity_scale =
            f("cg_weapzoomSensitivityScale").unwrap_or(vs.weapzoom_sensitivity_scale);
        vs.weapzoom_sensitivity_override =
            f("cg_weapzoomSensitivityOverride").unwrap_or(vs.weapzoom_sensitivity_override);
        let locs = &mut self.state.map_locations;
        locs.mode = i("cg_locations").unwrap_or(locs.mode);

        let c = &mut self.weapon_selection.config;
        c.cycle_all_weaps = b("cg_cycleAllWeaps", c.cycle_all_weaps);
        c.weap_bank_collisions = b("cg_weapBankCollisions", c.weap_bank_collisions);
        c.weapalt_reloads = b("cg_weapaltReloads", c.weapalt_reloads);
        c.weapalt_switches = b("cg_weapaltSwitches", c.weapalt_switches);
        c.weapalt_mg_auto_prone = b("cg_weapaltMgAutoProne", c.weapalt_mg_auto_prone);
        c.no_ammo_auto_switch = b("cg_noAmmoAutoSwitch", c.no_ammo_auto_switch);
        c.weapon_cycle_delay_ms = i("cg_weaponCycleDelay").unwrap_or(c.weapon_cycle_delay_ms);
        c.weap_switch_no_ammo_sounds = b("cg_weapSwitchNoAmmoSounds", c.weap_switch_no_ammo_sounds);
        c.use_weaps_for_zoom = i("cg_useWeapsForZoom").unwrap_or(c.use_weaps_for_zoom);
        c.auto_reload = b("cg_autoReload", c.auto_reload);
        c.auto_action = i("cg_autoAction").unwrap_or(c.auto_action);
        c.autoactivate = b("cg_autoactivate", c.autoactivate);
        c.predict_items = b("cg_predictItems", c.predict_items);
        c.activate_lean = b("cg_activateLean", c.activate_lean);
        if let Some(v) = i("cg_autoswitch") {
            self.auto_switch = v.clamp(0, 4);
        }
        self.prediction.pmove_config.auto_reload = c.auto_reload;
        // `cg_pmove.activateLean = cg_activateLean.integer ? qtrue : qfalse`.
        self.prediction.pmove_config.activate_lean = c.activate_lean;

        let timenudge = i("cl_timenudge").unwrap_or(0);
        let maxpackets = i("cl_maxpackets").unwrap_or(125);
        let key = (c.client_flags(), timenudge, maxpackets);
        if self.last_uinfo == Some(key) {
            return None;
        }
        self.last_uinfo = Some(key);
        Some(c.cg_uinfo(timenudge, maxpackets))
    }

    /// Prediction cvars (`vmCvar_t`s re-read every `CG_UpdateCvars`): `pmove_fixed`,
    /// `pmove_msec` (clamped `8..=33`), `cg_errordecay` (clamped `0..=500`),
    /// `cg_optimizePrediction`, `cg_nopredict` and `cg_showmiss`. Unset cvars keep the
    /// current value.
    fn update_prediction_cvars(&mut self, i: &dyn Fn(&str) -> Option<i32>) {
        let p = &mut self.prediction;
        if let Some(v) = i("pmove_fixed") {
            p.pmove_config.pmove_fixed = v != 0;
        }
        if let Some(v) = i("b_fixedphysics")
            && self.state.game_profile == etgold_physics::GameProfile::Etpro
            && self.state.mod_flags.b_fixedphysics.is_none()
        {
            p.pmove_config.fixed_physics = v != 0;
        }
        if let Some(v) = i("pmove_msec") {
            p.pmove_config.pmove_msec = v.clamp(8, 33);
        }
        if let Some(v) = i("cg_errordecay") {
            p.error_decay_ms = v.clamp(0, 500);
        }
        if let Some(v) = i("cg_optimizePrediction") {
            p.config.optimize_prediction = v != 0;
        }
        if let Some(v) = i("cg_nopredict") {
            p.config.no_predict = v != 0;
        }
        if let Some(v) = i("cg_showmiss") {
            p.config.show_miss = v;
        }
    }

    /// [`Self::update_cvars`] through a [`ClientEngineApi`], writing `cg_uinfo` back with
    /// [`ClientEngineApi::set_cvar`] when it changed. Skips all cvar lookups in O(1) when
    /// [`ClientEngineApi::cvar_generation`] matches the last applied generation.
    pub fn sync_cvars(&mut self, engine: &mut dyn ClientEngineApi) {
        let generation = engine.cvar_generation();
        if generation.is_some() && self.last_cvar_generation == generation {
            return;
        }
        let uinfo = {
            let engine_ref: &dyn ClientEngineApi = &*engine;
            let f = |name: &str| {
                engine_ref
                    .get_cvar_cow(name)
                    .and_then(|v| v.trim().parse::<f32>().ok())
            };
            self.update_cvars_f32(&f)
        };
        if let Some(uinfo) = uinfo {
            engine.set_cvar("cg_uinfo", &uinfo);
        }
        self.last_cvar_generation = engine.cvar_generation();
    }
}
