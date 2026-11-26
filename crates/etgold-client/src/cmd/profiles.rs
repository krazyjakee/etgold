//! Player profile console commands (#85): `profile_list`, `profile_create`, `profile_load`,
//! `profile_rename`, `profile_delete` and `profile_default`, mirroring the ET:Legacy profile
//! menus.
//!
//! `profile_load`, `profile_rename` and `profile_delete` touch the live session (active profile,
//! `profile.pid`, `cl_defaultProfile`), so after validating their arguments they are dispatched
//! to `ConfigState` (`crate::config`) exactly like the Profile Manager.

use etgold_cvar::CmdArgs;

use super::complete::complete_profile_name;
use super::exec::{CmdContext, home_game_dir};
use super::registry::CommandRegistry;
use crate::profile::{self, ProfileError};

/// Registers the profile commands.
pub fn register(reg: &mut CommandRegistry) {
    reg.add("profile_list", "Lists player profiles.", cmd_profile_list);
    reg.add(
        "profile_create",
        "Creates a player profile: profile_create <name>",
        cmd_profile_create,
    );
    reg.add_with_completion(
        "profile_load",
        "Switches to a player profile without restarting: profile_load <name>",
        cmd_profile_load,
        Some(complete_profile_name),
    );
    reg.add_with_completion(
        "profile_rename",
        "Renames a player profile: profile_rename <name> <newname>",
        cmd_profile_rename,
        Some(complete_profile_name),
    );
    reg.add_with_completion(
        "profile_delete",
        "Deletes a player profile: profile_delete <name>",
        cmd_profile_delete,
        Some(complete_profile_name),
    );
    reg.add_with_completion(
        "profile_default",
        "Sets the profile loaded at startup: profile_default <name>",
        cmd_profile_default,
        Some(complete_profile_name),
    );
}

fn game_dir(ctx: &mut CmdContext<'_>) -> Option<std::path::PathBuf> {
    let dir = home_game_dir(ctx.cvars);
    if dir.is_none() {
        ctx.print("^1fs_homepath is not set");
    }
    dir
}

fn report(ctx: &mut CmdContext<'_>, result: Result<String, ProfileError>) {
    match result {
        Ok(line) => ctx.print(line),
        Err(err) => ctx.print(format!("^1{err}")),
    }
}

fn cmd_profile_list(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let Some(dir) = game_dir(ctx) else {
        return;
    };
    let active = profile::active_profile(ctx.cvars);
    let default = profile::read_default_profile(&dir);
    let names = profile::list_profiles(&dir);
    for name in &names {
        let mut line = format!("  {name}");
        if active.as_deref() == Some(name.as_str()) {
            line.push_str(" ^3(active)");
        }
        if default.as_deref() == Some(name.as_str()) {
            line.push_str(" ^2(default)");
        }
        ctx.print(line);
    }
    ctx.print(format!("{} profiles", names.len()));
}

fn cmd_profile_create(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() < 2 {
        ctx.print("usage: profile_create <name>");
        return;
    }
    let Some(dir) = game_dir(ctx) else {
        return;
    };
    let result =
        profile::create_profile(&dir, &args.args()).map(|n| format!("Created profile \"{n}\"."));
    report(ctx, result);
}

/// Validates `<name>` (and that it exists), then hands the command to `ConfigState`.
fn dispatch_existing(ctx: &mut CmdContext<'_>, args: &CmdArgs, argc: usize, usage: &str) {
    if args.argc() != argc {
        ctx.print(usage);
        return;
    }
    let Some(dir) = game_dir(ctx) else {
        return;
    };
    if profile::find_profile(&dir, args.argv(1)).is_none() {
        report(ctx, Err(ProfileError::NotFound(args.argv(1).to_owned())));
        return;
    }
    ctx.dispatched.push(args.clone());
}

fn cmd_profile_load(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    dispatch_existing(ctx, args, 2, "usage: profile_load <name>");
}

fn cmd_profile_rename(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    dispatch_existing(ctx, args, 3, "usage: profile_rename <name> <newname>");
}

fn cmd_profile_delete(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    dispatch_existing(ctx, args, 2, "usage: profile_delete <name>");
}

fn cmd_profile_default(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print("usage: profile_default <name>");
        return;
    }
    let Some(dir) = game_dir(ctx) else {
        return;
    };
    let Some(name) = profile::find_profile(&dir, args.argv(1)) else {
        report(ctx, Err(ProfileError::NotFound(args.argv(1).to_owned())));
        return;
    };
    let result = profile::write_default_profile(&dir, &name)
        .map_err(ProfileError::from)
        .map(|()| {
            let _ = ctx.cvars.force_set("cl_defaultProfile", &name);
            format!("Profile \"{name}\" loads on the next start.")
        });
    report(ctx, result);
}
