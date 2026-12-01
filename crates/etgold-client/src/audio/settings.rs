//! Audio cvars and console commands: `s_volume` / `s_musicvolume` aliases of the bus cvars,
//! `s_muteWhenUnfocused` / `s_muteWhenMinimized`, output device selection (`s_device`,
//! `s_listdevices`), the output stream restart (`snd_restart`), voice / announcer cvars, and
//! `music` / `stopmusic` / `VoiceChat` / `VoiceTeamChat` / `VoiceFireTeamChat` /
//! `wm_sayPlayerClass` / `wm_ftsayPlayerClass`.

use bevy::prelude::*;
use bevy::window::{PrimaryWindow, WindowOccluded};
use bevy_seedling::platform::cpal::{CpalConfig, default_host_enumerator};
use bevy_seedling::prelude::AudioStreamConfig;
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};

use crate::audio::buses::{AudioBusVolumes, AudioMixGains};
use crate::audio::voice::{VoiceCvars, voice_command_to_server};
use crate::cmd::{CmdContext, CommandRegistry, LocalCommandEvent};
use crate::ui::CvarStore;

/// Bus cvars synced into [`AudioBusVolumes`] (`s_musicvolume` is the same cvar as
/// `s_musicVolume`: cvar names are case-insensitive).
const BUS_CVARS: [&str; 5] = [
    "s_masterVolume",
    "s_sfxVolume",
    "s_musicVolume",
    "s_voiceVolume",
    "s_uiVolume",
];

/// Registers audio cvars (`Cvar_Get`; existing values from configs are kept).
pub fn register_audio_cvars(reg: &mut CvarRegistry) {
    let a = CvarFlags::ARCHIVE;
    let _ = reg.register_f32("s_volume", 0.8, a);
    // Same cvar as `s_musicVolume`: keep `CvarStore`'s bus default (0.45).
    let _ = reg.register_f32("s_musicvolume", 0.45, a);
    // Environmental reverb send scale (`0` = off, `1` = default, up to `2`).
    let _ = reg.register_f32(crate::audio::reverb::REVERB_CVAR, 1.0, a);
    let _ = reg.register_bool("s_muteWhenUnfocused", false, a);
    let _ = reg.register_bool("s_muteWhenMinimized", true, a);
    // `CVAR_LATCH`: a new device applies on `snd_restart` (`apply_restart_latches`).
    let _ = reg.register("s_device", "", a | CvarFlags::LATCH);
    let _ = reg.register_bool("cg_announcer", true, a);
    let _ = reg.register_i32("cg_reinforceWarningTime", 0, a);
    let _ = reg.register_bool("cg_reinforceWarningAudio", false, a);
    let _ = reg.register_bool("cg_voiceChats", true, a);
    let _ = reg.register_bool("cg_voiceText", true, a);
    // W:ET 2.60b names (inverted): kept in sync by `sync_voice_alias_cvars`.
    let _ = reg.register_bool(VOICE_ALIASES[0].1, false, a);
    let _ = reg.register_bool(VOICE_ALIASES[1].1, false, a);
    let _ = reg.register_bool("cg_teamVoiceChatsOnly", false, a);
    let _ = reg.register_i32("cg_voiceSpriteTime", 6000, a);
    let _ = reg.register_bool("cg_voiceChatsPositional", true, a);
    let _ = reg.register_bool("cg_quickMessageAlt", false, a);
}

/// ET:Legacy voice cvars and their inverted W:ET 2.60b counterparts (`cg_noVoiceChats`,
/// `cg_noVoiceText`).
pub const VOICE_ALIASES: [(&str, &str); 2] = [
    ("cg_voiceChats", "cg_noVoiceChats"),
    ("cg_voiceText", "cg_noVoiceText"),
];

/// Keeps a boolean cvar and its inverted alias consistent; whichever changed since `last`
/// (modification counts) wins, and on the first pass a non-default alias (an imported 2.60b
/// config) wins. Returns the new modification counts.
fn sync_inverse_pair(
    reg: &mut CvarRegistry,
    positive: &str,
    negated: &str,
    last: Option<(u64, u64)>,
) -> Option<(u64, u64)> {
    let mc = |reg: &CvarRegistry, n: &str| reg.get(n).map(|c| c.modification_count());
    let (Some(pos_mc), Some(neg_mc)) = (mc(reg, positive), mc(reg, negated)) else {
        return last;
    };
    let (Some(pos), Some(neg)) = (reg.get_bool(positive), reg.get_bool(negated)) else {
        return last;
    };
    if pos == neg {
        // Inconsistent: `cg_voiceChats 1` + `cg_noVoiceChats 1` (or both 0).
        let use_negated = match last {
            None => reg
                .get(negated)
                .is_some_and(|c| c.value() != c.reset_value()),
            Some((lp, ln)) => ln != neg_mc && lp == pos_mc,
        };
        if use_negated {
            let _ = reg.set(positive, if neg { "0" } else { "1" });
        } else {
            let _ = reg.set(negated, if pos { "0" } else { "1" });
        }
    }
    Some((mc(reg, positive)?, mc(reg, negated)?))
}

/// Mirrors `cg_noVoiceChats` / `cg_noVoiceText` (W:ET 2.60b) onto `cg_voiceChats` /
/// `cg_voiceText` and back, so imported 2.60b configs mute voice audio / text.
pub fn sync_voice_alias_cvars(
    mut cvars: ResMut<CvarStore>,
    mut last: Local<[Option<(u64, u64)>; 2]>,
) {
    if !cvars.is_changed() && last.iter().all(Option::is_some) {
        return;
    }
    let reg = &mut cvars.bypass_change_detection().0;
    let mut changed = false;
    for (i, (positive, negated)) in VOICE_ALIASES.iter().enumerate() {
        let before = (reg.get_bool(positive), reg.get_bool(negated));
        last[i] = sync_inverse_pair(reg, positive, negated, last[i]);
        changed |= before != (reg.get_bool(positive), reg.get_bool(negated));
    }
    if changed {
        cvars.set_changed();
    }
}

/// Voice cvars from the registry.
#[must_use]
pub fn voice_cvars(reg: &CvarRegistry) -> VoiceCvars {
    let d = VoiceCvars::default();
    VoiceCvars {
        voice_chats: reg.get_bool("cg_voiceChats").unwrap_or(d.voice_chats),
        voice_text: reg.get_bool("cg_voiceText").unwrap_or(d.voice_text),
        team_only: reg.get_bool("cg_teamVoiceChatsOnly").unwrap_or(d.team_only),
        sprite_time_ms: reg
            .get_i32("cg_voiceSpriteTime")
            .unwrap_or(d.sprite_time_ms),
        positional: reg
            .get_bool("cg_voiceChatsPositional")
            .unwrap_or(d.positional),
    }
}

/// Command handler that hands the command to the audio systems as a `LocalCommandEvent`.
fn cmd_dispatch(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// `VoiceChat` / `VoiceTeamChat <id>` -> `vsay` / `vsay_team` to the server.
fn cmd_voice_chat(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let Some(text) = voice_command_to_server(args) else {
        ctx.print(format!("usage: {} <voice chat id>", args.argv(0)));
        return;
    };
    if ctx.connected {
        ctx.forwarded.push(text);
    } else {
        ctx.print("Not connected to a server.");
    }
}

/// `VoiceFireTeamChat <id>` (`CG_BuddyVoiceChat_f`): dispatched to the fireteam UI, which
/// owns the `selectbuddy` selection the `vsay_buddy -1 <count> <clientnums...> <id>` needs.
fn cmd_voice_fireteam_chat(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print(format!("usage: {} <voice chat id>", args.argv(0)));
    } else if ctx.connected {
        ctx.dispatched.push(args.clone());
    } else {
        ctx.print("Not connected to a server.");
    }
}

/// `s_listdevices`: prints output devices for `s_device`.
fn cmd_list_devices(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let devices = default_host_enumerator().output_devices();
    if devices.is_empty() {
        ctx.print("No audio output devices found.");
    }
    for d in devices {
        let mark = if d.is_default { "*" } else { " " };
        ctx.print(format!(
            "{mark} {} ({})",
            d.name.as_deref().unwrap_or("<unnamed>"),
            d.id
        ));
    }
    ctx.print("Set s_device to a name or id above (empty = system default).");
}

/// Startup: registers audio cvars and commands.
pub fn register_audio_cvars_and_commands(
    cvars: Option<ResMut<CvarStore>>,
    registry: Option<ResMut<CommandRegistry>>,
) {
    if let Some(mut cvars) = cvars {
        register_audio_cvars(&mut cvars.0);
    }
    let Some(mut reg) = registry else { return };
    reg.add(
        "music",
        "Plays background music: music <intro> [loop]",
        cmd_dispatch,
    );
    reg.add("stopmusic", "Stops the background music.", cmd_dispatch);
    reg.add(
        "s_listdevices",
        "Lists audio output devices.",
        cmd_list_devices,
    );
    // Client-side (`CL_Snd_Restart_f`): never forwarded to the server.
    reg.add(
        "snd_restart",
        "Restarts the audio output stream.",
        cmd_dispatch,
    );
    reg.add(
        "VoiceChat",
        "Sends a global voice chat: VoiceChat <id>",
        cmd_voice_chat,
    );
    reg.add(
        "VoiceTeamChat",
        "Sends a team voice chat: VoiceTeamChat <id>",
        cmd_voice_chat,
    );
    reg.add(
        "VoiceFireTeamChat",
        "Sends a fireteam voice chat: VoiceFireTeamChat <id>",
        cmd_voice_fireteam_chat,
    );
    reg.add(
        "wm_sayPlayerClass",
        "Announces your class to your team.",
        cmd_dispatch,
    );
    reg.add(
        "wm_ftsayPlayerClass",
        "Announces your class to your fireteam.",
        cmd_dispatch,
    );
}

/// Keeps `s_volume` and `s_masterVolume` in sync and mirrors the bus cvars into
/// [`AudioBusVolumes`] (so `seta s_volume 0.3` from an imported config sets the master bus).
pub fn sync_volume_cvars(
    mut cvars: ResMut<CvarStore>,
    mut volumes: ResMut<AudioBusVolumes>,
    mut last: Local<Option<(u64, u64)>>,
) {
    if !cvars.is_changed() && last.is_some() {
        return;
    }
    let mc = |reg: &CvarRegistry, n: &str| reg.get(n).map_or(0, |c| c.modification_count());
    let reg = &cvars.0;
    let (vol_mc, master_mc) = (mc(reg, "s_volume"), mc(reg, "s_masterVolume"));
    let s_volume = reg.get("s_volume");
    let volume = s_volume.map(|c| c.as_f32());
    let master = reg.get_f32("s_masterVolume");
    let use_volume = match *last {
        None => s_volume.is_some_and(|c| c.value() != c.reset_value()),
        Some((lv, _)) => vol_mc != lv,
    };
    let use_master = !use_volume && last.is_none_or(|(_, lm)| master_mc != lm);
    if let (Some(v), Some(m)) = (volume, master)
        && (v - m).abs() > 1e-4
    {
        if use_volume {
            let _ = cvars.0.set_f32("s_masterVolume", v);
        } else if use_master {
            let _ = cvars.0.set_f32("s_volume", m);
        }
    }
    let reg = &cvars.0;
    *last = Some((mc(reg, "s_volume"), mc(reg, "s_masterVolume")));

    let mut next = *volumes;
    for (i, name) in BUS_CVARS.iter().enumerate() {
        let Some(v) = reg.get_f32(name) else { continue };
        let v = v.clamp(0.0, 1.0);
        match i {
            0 => next.master = v,
            1 => next.effects = v,
            2 => next.music = v,
            3 => next.voice = v,
            _ => next.ui = v,
        }
    }
    if next != *volumes {
        *volumes = next;
    }
}

/// Whether output should be muted (`S_Update` with `com_unfocused` / `com_minimized`).
#[must_use]
pub fn should_mute(
    focused: bool,
    minimized: bool,
    mute_unfocused: bool,
    mute_minimized: bool,
) -> bool {
    (mute_unfocused && !focused) || (mute_minimized && minimized)
}

/// Mutes the main bus while unfocused / minimized according to the cvars.
pub fn update_focus_mute(
    windows: Query<&Window, With<PrimaryWindow>>,
    mut occluded: MessageReader<WindowOccluded>,
    mut minimized: Local<bool>,
    cvars: Res<CvarStore>,
    mut gains: ResMut<AudioMixGains>,
) {
    for ev in occluded.read() {
        *minimized = ev.occluded;
    }
    let focused = windows.iter().next().is_none_or(|w| w.focused);
    let reg = &cvars.0;
    let muted = should_mute(
        focused,
        *minimized,
        reg.get_bool("s_muteWhenUnfocused").unwrap_or(false),
        reg.get_bool("s_muteWhenMinimized").unwrap_or(true),
    );
    if gains.muted != muted {
        gains.muted = muted;
    }
}

/// Applies `s_device` to the cpal output stream (restarts the stream on change) and restarts
/// it on `snd_restart`.
pub fn apply_output_device(
    cvars: Res<CvarStore>,
    mut config: Option<ResMut<AudioStreamConfig<CpalConfig>>>,
    mut last: Local<Option<String>>,
    mut local_cmds: MessageReader<LocalCommandEvent>,
) {
    let mut restart = false;
    for ev in local_cmds.read() {
        restart |= ev.name() == "snd_restart";
    }
    if restart && let Some(config) = config.as_mut() {
        tracing::info!("snd_restart: restarting the audio output stream");
        // A changed stream config makes bevy_seedling rebuild the output stream.
        config.set_changed();
    }
    if last.is_some() && !cvars.is_changed() {
        return;
    }
    let wanted = cvars.0.get_str("s_device").unwrap_or("").trim().to_owned();
    if last.as_deref() == Some(wanted.as_str()) {
        return;
    }
    let first = last.is_none();
    *last = Some(wanted.clone());
    let Some(mut config) = config else { return };
    if wanted.is_empty() {
        if !first && config.0.output.device_id.is_some() {
            config.0.output.device_id = None;
        }
        return;
    }
    let devices = default_host_enumerator().output_devices();
    let found = devices.into_iter().find(|d| {
        d.id.to_string().eq_ignore_ascii_case(&wanted)
            || d.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(&wanted))
    });
    match found {
        Some(d) => {
            tracing::info!(device = %d.id, "audio output device selected");
            config.0.output.device_id = Some(d.id);
        }
        None => tracing::warn!(device = %wanted, "s_device: output device not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snd_restart_runs_locally_instead_of_reaching_the_server() {
        use crate::cmd::{CommandBuffer, execute_string};
        use crate::input::{KButtons, KeyBindTable};
        use crate::ui::ConsoleState;

        let mut app = App::new();
        app.insert_resource(CommandRegistry::with_builtins())
            .add_systems(Update, register_audio_cvars_and_commands);
        app.update();

        let mut buffer = CommandBuffer::new();
        let mut cvars = CvarRegistry::new();
        let mut binds = KeyBindTable::empty();
        let mut buttons = KButtons::default();
        let mut console = ConsoleState::default();
        let mut ctx = CmdContext {
            buffer: &mut buffer,
            registry: app.world().resource::<CommandRegistry>(),
            cvars: &mut cvars,
            binds: &mut binds,
            buttons: &mut buttons,
            console: &mut console,
            vfs: None,
            connected: true,
            dispatched: Vec::new(),
            forwarded: Vec::new(),
        };
        execute_string(&mut ctx, "snd_restart");
        assert!(ctx.forwarded.is_empty(), "forwarded: {:?}", ctx.forwarded);
        assert_eq!(ctx.dispatched.len(), 1);
        assert_eq!(ctx.dispatched[0].argv(0), "snd_restart");
    }

    #[test]
    fn legacy_no_voice_cvars_alias_cg_voice_chats_and_text() {
        let mut app = App::new();
        app.insert_resource(CvarStore::default())
            .add_systems(Update, sync_voice_alias_cvars);
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            // An imported W:ET 2.60b etconfig.cfg (`seta` before the cvars are registered).
            let _ = cvars
                .0
                .set_with_flags("cg_noVoiceChats", "1", CvarFlags::ARCHIVE);
            let _ = cvars
                .0
                .set_with_flags("cg_noVoiceText", "1", CvarFlags::ARCHIVE);
            register_audio_cvars(&mut cvars.0);
        }
        app.update();
        let cv = voice_cvars(&app.world().resource::<CvarStore>().0);
        assert!(!cv.voice_chats && !cv.voice_text);

        // Re-enabling with the ET:Legacy cvar clears the 2.60b one.
        let _ = app
            .world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("cg_voiceChats", "1");
        app.update();
        let reg = &app.world().resource::<CvarStore>().0;
        assert_eq!(reg.get_bool("cg_noVoiceChats"), Some(false));
        assert!(voice_cvars(reg).voice_chats);
        assert!(!voice_cvars(reg).voice_text);

        // `cg_noVoiceText 0` (2.60b) turns the text back on.
        let _ = app
            .world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("cg_noVoiceText", "0");
        app.update();
        assert!(voice_cvars(&app.world().resource::<CvarStore>().0).voice_text);
    }

    #[test]
    fn s_device_is_latched_until_snd_restart() {
        let mut reg = CvarRegistry::new();
        register_audio_cvars(&mut reg);
        let _ = reg.set("s_device", "USB Headset");
        assert_eq!(reg.get_str("s_device"), Some(""));
        let _ = crate::cmd::exec::apply_restart_latches(&mut reg, "snd_restart");
        assert_eq!(reg.get_str("s_device"), Some("USB Headset"));
    }

    #[test]
    fn mute_rules() {
        assert!(should_mute(false, false, true, true));
        assert!(!should_mute(false, false, false, true));
        assert!(should_mute(true, true, false, true));
        assert!(!should_mute(true, false, true, true));
    }

    #[test]
    fn imported_s_volume_sets_master_bus() {
        let mut app = App::new();
        app.insert_resource(CvarStore::default())
            .init_resource::<AudioBusVolumes>()
            .add_systems(Update, sync_volume_cvars);
        {
            let mut cvars = app.world_mut().resource_mut::<CvarStore>();
            register_audio_cvars(&mut cvars.0);
            // `seta s_volume 0.3` from an imported etconfig.cfg.
            let _ = cvars
                .0
                .set_with_flags("s_volume", "0.3", CvarFlags::ARCHIVE);
            let _ = cvars.0.set("s_musicvolume", "0.4");
        }
        app.update();
        let vols = *app.world().resource::<AudioBusVolumes>();
        assert!((vols.master - 0.3).abs() < 1e-6);
        assert!((vols.music - 0.4).abs() < 1e-6);
        let reg = &app.world().resource::<CvarStore>().0;
        assert!((reg.get_f32("s_masterVolume").unwrap() - 0.3).abs() < 1e-6);

        // Changing the new-style cvar updates the alias too.
        let _ = app
            .world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("s_masterVolume", "0.6");
        app.update();
        let reg = &app.world().resource::<CvarStore>().0;
        assert!((reg.get_f32("s_volume").unwrap() - 0.6).abs() < 1e-6);
        assert!((app.world().resource::<AudioBusVolumes>().master - 0.6).abs() < 1e-6);
    }
}
