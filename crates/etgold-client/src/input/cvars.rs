//! Input / frame-pacing cvars and commands (`CL_InitInput`, `IN_Init`, `Com_Init` subsets).

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};

use crate::cmd::{CmdContext, CommandRegistry};
use crate::ui::CvarStore;

/// `CVAR_ARCHIVE_ND`: archived only when changed from the default.
const ARCHIVE_ND: CvarFlags = CvarFlags::ARCHIVE.union(CvarFlags::NODEFAULT);

/// `(name, default, flags)` for every cvar owned by the input module.
const INPUT_CVARS: &[(&str, &str, CvarFlags)] = &[
    // Mouse (`cl_cvars.c`, `sdl_input.c`).
    ("m_filter", "0", ARCHIVE_ND),
    ("m_side", "0.25", ARCHIVE_ND),
    ("m_forward", "0.25", ARCHIVE_ND),
    ("cl_freelook", "1", ARCHIVE_ND),
    ("in_mouse", "1", CvarFlags::ARCHIVE),
    // Debug-only cvar (never archived, matching ioq3 / W:ET): archiving it would
    // permanently break mouse capture after a single `+set in_nograb 1` debug run.
    ("in_nograb", "0", CvarFlags::empty()),
    // Keyboard.
    ("cl_yawspeed", "140", ARCHIVE_ND),
    ("cl_pitchspeed", "140", ARCHIVE_ND),
    ("cl_anglespeedkey", "1.5", CvarFlags::empty()),
    ("cl_run", "1", ARCHIVE_ND),
    ("cl_doubletapdelay", "0", ARCHIVE_ND),
    ("in_physicalKeys", "0", CvarFlags::ARCHIVE),
    // Joystick / gamepad. ETGold enables gamepads and analog sticks by default.
    ("in_joystick", "1", ARCHIVE_ND),
    ("in_joystickNo", "-1", CvarFlags::ARCHIVE),
    ("in_joystickThreshold", "0.25", ARCHIVE_ND),
    ("in_joyLeftDeadzone", "0.15", ARCHIVE_ND),
    ("in_joyRightDeadzone", "0.15", ARCHIVE_ND),
    ("in_joyTriggerThreshold", "0.15", ARCHIVE_ND),
    ("in_joyResponseCurve", "1.8", ARCHIVE_ND),
    ("in_joyTurnAccel", "1.5", ARCHIVE_ND),
    ("in_joyZoomScale", "0.6", ARCHIVE_ND),
    ("in_joyRumble", "1", ARCHIVE_ND),
    ("in_joyRumbleStrength", "0.75", ARCHIVE_ND),
    ("in_joyGlyphStyle", "0", ARCHIVE_ND),
    ("in_joyPreset", "0", ARCHIVE_ND),
    ("in_joystickUseAnalog", "1", CvarFlags::ARCHIVE),
    ("in_availableJoysticks", "", CvarFlags::ROM),
    ("j_pitch", "0.022", ARCHIVE_ND),
    ("j_yaw", "-0.022", ARCHIVE_ND),
    ("j_forward", "-0.25", ARCHIVE_ND),
    ("j_side", "0.25", ARCHIVE_ND),
    ("j_up", "0", ARCHIVE_ND),
    ("j_pitch_axis", "3", ARCHIVE_ND),
    ("j_yaw_axis", "2", ARCHIVE_ND),
    ("j_forward_axis", "1", ARCHIVE_ND),
    ("j_side_axis", "0", ARCHIVE_ND),
    ("j_up_axis", "4", ARCHIVE_ND),
    // Frame pacing (`common.c`, `sdl_glimp.c`).
    // `com_maxfps` paces physics / `usercmd` ticks (server-compliant via `sv_cvar`);
    // `r_maxfps` caps rendering (-2 = auto, -1 = match monitor, 0 = unlimited, positive = FPS).
    ("com_maxfps", "125", CvarFlags::ARCHIVE),
    ("r_maxfps", "-2", CvarFlags::ARCHIVE),
    ("com_maxfpsUnfocused", "-1", CvarFlags::ARCHIVE),
    ("com_maxfpsMinimized", "-1", CvarFlags::ARCHIVE),
    ("com_speeds", "0", CvarFlags::empty()),
    ("r_swapInterval", "0", ARCHIVE_ND),
];

/// Registers [`INPUT_CVARS`], keeping values already set by configs or the command line.
pub fn register_input_cvars(cvars: &mut CvarRegistry) {
    for (name, default, flags) in INPUT_CVARS {
        if let Err(err) = cvars.register(name, default, *flags) {
            tracing::warn!(cvar = name, %err, "failed to register input cvar");
        }
    }
}

fn cmd_dispatch_input(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Engine / cgame view commands registered by the input module: `centerview`
/// (`CL_CenterView_f`, levelled by the bridge from `ps.delta_angles`) and ET:Legacy's weapon
/// zoom (`CG_WeapzoomDown_f` / `CG_WeapzoomUp_f` / `CG_ToggleWeapzoom_f`, routed to the cgame).
const VIEW_COMMANDS: &[(&str, &str)] = &[
    ("centerview", "Levels the view pitch."),
    (
        "+weapzoom",
        "Zooms the weapon view (cg_weapzoomFov) while held.",
    ),
    ("-weapzoom", "Releases the weapon zoom."),
    ("toggleweapzoom", "Toggles the weapon zoom."),
];

/// Registers `in_restart` and `joystickInfo` (handled by [`super::cursor`]) and
/// [`VIEW_COMMANDS`].
fn register_input_commands(registry: &mut CommandRegistry) {
    for (name, help) in VIEW_COMMANDS {
        if !registry.contains(name) {
            registry.add(name, help, cmd_dispatch_input);
        }
    }
    if !registry.contains("in_restart") {
        registry.add(
            "in_restart",
            "Restarts mouse / keyboard / joystick input.",
            cmd_dispatch_input,
        );
    }
    if !registry.contains("joystickInfo") {
        registry.add("joystickInfo", "Prints joystick info.", cmd_dispatch_input);
    }
}

/// `Startup`: registers input cvars and commands.
pub fn register_input_cvars_system(
    cvars: Option<ResMut<CvarStore>>,
    registry: Option<ResMut<CommandRegistry>>,
) {
    if let Some(mut cvars) = cvars {
        register_input_cvars(&mut cvars.0);
    }
    if let Some(mut registry) = registry {
        register_input_commands(&mut registry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::InputSettings;

    #[test]
    fn auto_render_cap_is_the_default_but_never_replaces_a_saved_choice() {
        let mut fresh = CvarRegistry::new();
        register_input_cvars(&mut fresh);
        assert_eq!(
            fresh.get_i32("r_maxfps"),
            Some(crate::input::pacing::AUTO_FPS)
        );
        assert_eq!(fresh.get_i32("com_maxfps"), Some(125));

        for cap in [-1, 0, 144] {
            let mut saved = CvarRegistry::new();
            saved.set_i32("r_maxfps", cap).unwrap();
            register_input_cvars(&mut saved);
            assert_eq!(saved.get_i32("r_maxfps"), Some(cap));
        }
    }

    #[test]
    fn registered_defaults_sync_to_settings() {
        let mut cvars = CvarRegistry::new();
        cvars.set("com_maxfps", "333").unwrap();
        register_input_cvars(&mut cvars);
        // Config values set before registration survive.
        assert_eq!(cvars.get_i32("com_maxfps"), Some(333));
        assert_eq!(cvars.get_f32("j_yaw"), Some(-0.022));

        cvars.set("m_filter", "1").unwrap();
        cvars.set("cl_doubletapdelay", "250").unwrap();
        cvars.set("j_side_axis", "2").unwrap();
        let mut settings = InputSettings::default();
        settings.sync_from_cvars(&cvars);
        assert!(settings.m_filter);
        assert_eq!(settings.cl_doubletapdelay, 250);
        assert_eq!(settings.joy.side_axis, 2);
        assert!((settings.cl_yawspeed - 140.0).abs() < f32::EPSILON);
    }

    #[test]
    fn input_commands_are_registered() {
        let mut registry = CommandRegistry::with_builtins();
        register_input_commands(&mut registry);
        assert!(registry.contains("in_restart"));
        assert!(registry.contains("joysticKinfo"));
        assert!(registry.contains("+strafe"));
        assert!(registry.contains("-mlook"));
        assert!(registry.contains("+lookdown"));
        for name in ["centerview", "+weapzoom", "-weapzoom", "toggleweapzoom"] {
            assert!(registry.contains(name), "{name}");
        }
    }
}
