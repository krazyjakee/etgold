//! Graphics cvar mirrors (`r_shadowQuality`, `r_ssao`, `r_bloomIntensity`, `r_antialiasing`,
//! `r_waterQuality`, `r_scale`) and the preset debug hotkey.

use bevy::prelude::*;
use bevy::window::PrimaryWindow;

use super::{RenderAntiAliasing, RenderSettings, write_preset_graphics_cvars};
use crate::render::egw_world::sanitize_lod_distance_scale;
use crate::ui::video::scale_factor_override_for;
use crate::ui::{CvarStore, UiOverlays};

/// Live-sync system mirroring the 5 granular renderer cvars (`r_shadowQuality`, `r_ssao`,
/// `r_bloomIntensity`, `r_antialiasing`, `r_waterQuality`) into [`RenderSettings::overrides`]
/// whenever an individual cvar changes, without being clobbered by `r_visualPreset`, plus the
/// preset-independent tuning cvars `r_shadowDistance` ([`RenderSettings::shadow_distance`]) and
/// `r_lodDistanceScale` ([`RenderSettings::lod_distance_scale`]).
pub fn sync_graphics_cvars_system(
    cvars: Option<Res<CvarStore>>,
    mut settings: ResMut<RenderSettings>,
    mut last_counts: Local<Option<[u64; 7]>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if last_counts.is_some() && !cvars.is_changed() {
        return;
    }

    const NAMES: [&str; 7] = [
        "r_shadowQuality",
        "r_ssao",
        "r_bloomIntensity",
        "r_antialiasing",
        "r_waterQuality",
        "r_shadowDistance",
        "r_lodDistanceScale",
    ];
    let reg = &cvars.0;
    let counts = NAMES.map(|n| reg.get(n).map_or(0, |c| c.modification_count()));
    let prev = *last_counts;
    *last_counts = Some(counts);

    let should_read = |idx: usize| -> bool {
        match prev {
            None => reg
                .get(NAMES[idx])
                .is_some_and(|c| c.modification_count() > 0 || c.value() != c.reset_value()),
            Some(old) => old[idx] != counts[idx],
        }
    };

    let mut next = settings.overrides;
    if should_read(0)
        && let Some(v) = reg.get_i32("r_shadowQuality")
    {
        next.shadow_quality = Some(v.clamp(0, 3) as u8);
    }
    if should_read(1)
        && let Some(v) = reg.get_bool("r_ssao")
    {
        next.ssao = Some(v);
    }
    if should_read(2)
        && let Some(v) = reg.get_f32("r_bloomIntensity").filter(|v| v.is_finite())
    {
        next.bloom_intensity = Some(v.clamp(0.0, 1.0));
    }
    if should_read(3)
        && let Some(aa) = reg
            .get_str("r_antialiasing")
            .and_then(RenderAntiAliasing::parse_cvar)
    {
        next.anti_aliasing = Some(aa);
    }
    if should_read(4)
        && let Some(v) = reg.get_i32("r_waterQuality")
    {
        next.water_quality = Some(v.clamp(0, 2) as u8);
    }

    if next != settings.overrides {
        // A preset switch writes its own graphics cvars (`write_preset_graphics_cvars`), so the
        // frame after `set_preset` mirrors them here as overrides that resolve to the very
        // same profile. Store those silently: flagging `RenderSettings` again would rerun
        // every preset consumer (cameras, lights, material sweeps) a second time.
        let before = settings.profile();
        settings.bypass_change_detection().overrides = next;
        if settings.profile() != before {
            settings.set_changed();
        }
    }

    if should_read(5) {
        // `0` / malformed = automatic (per shadow quality and world size).
        let distance = reg
            .get_f32("r_shadowDistance")
            .filter(|v| v.is_finite())
            .map_or(0.0, |v| v.max(0.0));
        if settings.shadow_distance != distance {
            settings.shadow_distance = distance;
        }
    }
    if should_read(6) {
        let scale = reg
            .get_f32("r_lodDistanceScale")
            .map_or(1.0, sanitize_lod_distance_scale);
        if settings.lod_distance_scale != scale {
            settings.lod_distance_scale = scale;
        }
    }
}

/// Live-sync system mirroring `r_scale` into [`RenderSettings::render_scale`] and the primary
/// window's scale-factor override so `r_scale` changes take effect at runtime.
pub fn sync_render_scale_system(
    cvars: Option<Res<CvarStore>>,
    mut settings: ResMut<RenderSettings>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut last_mc: Local<Option<u64>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if last_mc.is_some() && !cvars.is_changed() {
        return;
    }
    let Some(cvar) = cvars.0.get("r_scale") else {
        return;
    };
    let mc = cvar.modification_count();
    let should_apply = match *last_mc {
        None => mc > 0 || cvar.value() != cvar.reset_value(),
        Some(prev) => prev != mc,
    };
    *last_mc = Some(mc);
    if !should_apply {
        return;
    }
    let scale = cvar.as_f32();
    let clamped = if scale.is_finite() {
        scale.clamp(0.2, 4.0)
    } else {
        1.0
    };
    if (settings.render_scale - clamped).abs() > 1e-4 {
        settings.render_scale = clamped;
    }
    if let Ok(mut window) = windows.single_mut() {
        let base = window.resolution.base_scale_factor();
        window
            .resolution
            .set_scale_factor_override(scale_factor_override_for(base, clamped));
    }
}

/// Debug shortcut cycling the active [`VisualPreset`] on `Ctrl+Shift+F9` outside text/menu
/// capture. `F1`, `F2`, and `F3` are reserved for W:ET binds (`vote yes`, `vote no`, `ready`)
/// and never alter the visual preset; use `r_visualPreset` or the Settings UI instead.
pub fn preset_hotkey_system(
    keys: Res<ButtonInput<KeyCode>>,
    overlays: Option<Res<UiOverlays>>,
    mut settings: ResMut<RenderSettings>,
    mut cvars: Option<ResMut<CvarStore>>,
) {
    if overlays.is_some_and(|o| o.captures_cursor_or_keys()) {
        return;
    }
    let ctrl = keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight);
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    if ctrl && shift && keys.just_pressed(KeyCode::F9) {
        let next = settings.preset.next();
        settings.set_preset(next);
        if let Some(cvars) = cvars.as_deref_mut() {
            let _ = cvars.0.set("r_visualPreset", next.cvar_value());
            write_preset_graphics_cvars(&mut cvars.0, next);
        }
    }
}
