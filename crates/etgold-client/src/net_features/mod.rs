//! Engine-side network features layered on the live [`etgold_net::NetClient`]:
//!
//! - [`sysinfo`]: `CS_SYSTEMINFO` cvar application and cheat lock, `pmove_*` into prediction,
//!   VFS remount on `fs_game` / pure changes, `CS_SVCVAR` (`sv_cvar`) enforcement with restore on
//!   disconnect, and the generated `cg_uinfo` / `etVersion` userinfo (#59).
//! - [`demo_record`]: `record` / `stoprecord` / `autoRecord`, `cl_autorecord`,
//!   `cg_autoAction & 1` and the [`DemoRecordingState`] HUD indicator (#98).
//! - [`auth`]: ET:Legacy central authentication (`auth login|logout`, `cl-token.dat`,
//!   `//auth-srv`) (#108).
//!
//! Console commands are registered into the [`CommandRegistry`] at startup and arrive as
//! [`LocalCommandEvent`]s.

pub mod auth;
pub mod demo_record;
pub mod sysinfo;

use bevy::prelude::*;
use etgold_cvar::{CmdArgs, CvarFlags};

use crate::bridge::ClientGameSession;
use crate::bridge::cgame_cmds::register_cgame_commands_system;
use crate::cmd::{CmdContext, CmdSystems, CommandRegistry, LocalCommandEvent};
use crate::ui::{ConsoleState, CvarStore};

use auth::AuthClientState;
use demo_record::AutoRecordLatch;
pub use demo_record::DemoRecordingState;
pub use sysinfo::SystemInfoState;

/// Commands owned by this module (`Cmd_AddCommand` in `cl_main.c`, `auth.c`, `cg_consolecmds.c`).
pub const NET_FEATURE_COMMANDS: &[(&str, &str)] = &[
    ("record", "Records a demo: record [demoname]"),
    ("stoprecord", "Stops recording a demo."),
    (
        "autoRecord",
        "Records a demo named after the date, time and map.",
    ),
    (
        "auth",
        "Authentication handler: auth login [<user> <password>] | auth logout",
    ),
    ("userinfo", "Prints the userinfo sent to the server."),
];

/// Bevy plugin for systeminfo / `sv_cvar`, demo recording and central auth.
pub struct EtNetFeaturesPlugin;

impl Plugin for EtNetFeaturesPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<DemoRecordingState>()
            .init_resource::<AutoRecordLatch>()
            .init_resource::<SystemInfoState>()
            .init_resource::<AuthClientState>()
            .add_systems(
                Startup,
                register_net_features_system.after(register_cgame_commands_system),
            )
            .add_systems(
                Update,
                (
                    net_feature_command_system.after(CmdSystems::Execute),
                    sysinfo::systeminfo_system,
                    demo_record::demo_record_system,
                    auth::auth_system,
                )
                    .chain(),
            );
    }
}

fn dispatch_local(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    ctx.dispatched.push(args.clone());
}

/// Registers the commands (replacing the cgame's forward-to-server `stoprecord` /
/// `autorecord` entries: engine commands win in `Cmd_ExecuteString`) and the cvars.
fn register_net_features_system(
    registry: Option<ResMut<CommandRegistry>>,
    mut cvars: ResMut<CvarStore>,
) {
    if let Some(mut registry) = registry {
        for (name, desc) in NET_FEATURE_COMMANDS {
            registry.remove(name);
            registry.add(name, desc, dispatch_local);
        }
    }
    let reg = &mut cvars.0;
    // `cl_demo.c` / `cl_cvars.c`.
    let _ = reg.register("cl_autorecord", "0", CvarFlags::TEMP | CvarFlags::PROTECTED);
    let _ = reg.register("cl_demorecording", "0", CvarFlags::ROM);
    let _ = reg.register("cl_demofilename", "", CvarFlags::ROM);
    let _ = reg.register("cl_demooffset", "0", CvarFlags::ROM);
    // `cg_cvars.c`.
    // ET:Legacy default (4: end-of-match stats dump), matching the cgame cvar table.
    // `PROTECTED` so servers cannot force automatic disk writes (demos/screenshots/stats) via
    // `CS_SVCVAR`.
    let _ = reg.register(
        "cg_autoAction",
        "4",
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    let _ = reg.register(
        "cg_autoFolders",
        "0",
        CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
    );
    // `auth.c`.
    let _ = reg.register(
        "auth_server",
        etgold_net::AUTH_DEFAULT_SERVER,
        CvarFlags::INIT | CvarFlags::PROTECTED | CvarFlags::NOTABCOMPLETE,
    );
    // `etVersion` / `cg_uinfo` userinfo.
    etgold_net::sync_userinfo_cvars(reg);
}

/// Runs `record`, `stoprecord`, `autoRecord`, `auth` and `userinfo`.
fn net_feature_command_system(
    mut local: MessageReader<LocalCommandEvent>,
    mut session: ResMut<ClientGameSession>,
    cvars: Res<CvarStore>,
    mut console: ResMut<ConsoleState>,
    mut auth_state: ResMut<AuthClientState>,
) {
    for ev in local.read() {
        let args = &ev.0;
        let lines = match ev.name().as_str() {
            "record" => demo_record::record_command(&mut session, &cvars.0, args),
            "stoprecord" => vec![demo_record::stop_recording(&mut session)],
            "autorecord" => {
                let name = demo_record::auto_name(&session, &cvars.0);
                demo_record::start_recording(&mut session, &cvars.0, Some(name))
            }
            "auth" => auth::auth_command(&mut auth_state, &mut session, &cvars.0, args),
            "userinfo" => cvars
                .0
                .userinfo_string()
                .iter()
                .map(|(k, v)| format!("{k:<20}{v}"))
                .collect(),
            _ => Vec::new(),
        };
        for line in lines {
            console.push_line(line);
        }
    }
}
