//! Cvar utility commands from ET:Legacy `src/qcommon/cvar.c` and `cgame/cg_consolecmds.c`:
//! `toggle`, `cycle`, `+vstr`/`-vstr`, `unset`, `cvar_restart`, `cvar_trim`, `print`, `cvarlist`.

use etgold_cvar::{CmdArgs, Cvar, CvarError, CvarFlags, c_atoi_i64};

use super::complete::complete_cvar_name;
use super::exec::{CmdContext, print_cvar};
use super::registry::CommandRegistry;

/// Cvars kept across `cvar_restart`: they locate the install and the homepath, which ET
/// protects with `CVAR_INIT` but ETGold archives so the setup wizard is not shown again.
const RESTART_KEEP: &[&str] = &["fs_basepath", "fs_homepath"];

/// Registers the cvar utility commands.
pub fn register(reg: &mut CommandRegistry) {
    reg.add_with_completion(
        "toggle",
        "Toggles a cvar or steps through values: toggle <cvar> [value1 value2 ...]",
        cmd_toggle,
        Some(complete_cvar_name),
    );
    reg.add_with_completion(
        "cycle",
        "Cycles an integer cvar: cycle <cvar> <start> <end> [step]",
        cmd_cycle,
        Some(complete_cvar_name),
    );
    reg.add(
        "+vstr",
        "Runs one vstr on key press and another on release: +vstr <press> <release>",
        cmd_vstr_button,
    );
    reg.add("-vstr", "Release half of +vstr.", cmd_vstr_button);
    reg.add_with_completion(
        "unset",
        "Removes a user-created cvar: unset <cvar>",
        cmd_unset,
        Some(complete_cvar_name),
    );
    reg.add(
        "cvar_restart",
        "Resets all cvars to defaults and removes user-created cvars.",
        cmd_cvar_restart,
    );
    reg.add(
        "cvar_trim",
        "Removes all user-created cvars: cvar_trim -f [-s]",
        cmd_cvar_trim,
    );
    reg.add_with_completion(
        "print",
        "Prints a cvar's value: print <cvar>",
        cmd_print,
        Some(complete_cvar_name),
    );
    reg.add(
        "cvarlist",
        "Lists cvars with flags: cvarlist [-raw] [filter*]",
        cmd_cvarlist,
    );
}

/// `Com_Filter`-style case-insensitive match supporting `*` and `?`. A pattern without
/// wildcards matches as a prefix, so `cvarlist cg_` lists every `cg_` cvar.
#[must_use]
pub fn com_filter(pattern: &str, name: &str) -> bool {
    let pattern = pattern.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    if !pattern.contains(['*', '?']) {
        return name.starts_with(&pattern);
    }
    glob_match(pattern.as_bytes(), name.as_bytes())
}

fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

fn set_or_report(ctx: &mut CmdContext<'_>, name: &str, value: &str) {
    if let Err(err) = ctx.cvars.set(name, value) {
        ctx.print(format!("^1{err}"));
    }
}

/// `Cvar_Toggle_f`.
fn cmd_toggle(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let c = args.argc();
    if c < 2 {
        ctx.print("usage: toggle <variable> [value1, value2, ...]");
        return;
    }
    let name = args.argv(1);
    let value = match c {
        2 => {
            let current = ctx.cvars.get_f32(name).unwrap_or(0.0);
            String::from(if current == 0.0 { "1" } else { "0" })
        }
        3 => {
            ctx.print("toggle: nothing to toggle to");
            return;
        }
        _ => {
            let current = ctx.cvars.get_str(name).unwrap_or("");
            // The last value never needs a match: no match also wraps to the first value.
            (2..c - 1)
                .find(|&i| args.argv(i) == current)
                .map_or(args.argv(2), |i| args.argv(i + 1))
                .to_owned()
        }
    };
    set_or_report(ctx, name, &value);
}

/// `Cvar_Cycle_f`.
fn cmd_cycle(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if !(4..=5).contains(&args.argc()) {
        ctx.print("usage: cycle <variable> <start> <end> [step]");
        return;
    }
    let name = args.argv(1);
    let old = ctx.cvars.get_f32(name).unwrap_or(0.0) as i64;
    let start = c_atoi_i64(args.argv(2));
    let end = c_atoi_i64(args.argv(3));
    let mut step = if args.argc() == 5 {
        c_atoi_i64(args.argv(4)).abs()
    } else {
        1
    };
    if (end - start).abs() < step {
        step = 1;
    }
    let value = if end < start {
        let v = old - step;
        if v < end {
            start - (step - (old - end + 1))
        } else {
            v
        }
    } else {
        let v = old + step;
        if v > end {
            start + (step - (end - old + 1))
        } else {
            v
        }
    };
    set_or_report(ctx, name, &value.to_string());
}

/// `CG_vstrDown_f` / `CG_vstrUp_f`: `+vstr <press> <release>` bound to a key runs
/// `vstr <press>` on key down and `vstr <release>` on key up.
fn cmd_vstr_button(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() < 3 {
        ctx.print("Usage: +vstr [down_vstr] [up_vstr]");
        return;
    }
    let release = args.argv(0).starts_with('-');
    let name = args.argv(if release { 2 } else { 1 }).to_owned();
    ctx.buffer.add_line(&format!("vstr {name}"));
}

/// `Cvar_Unset_f`.
fn cmd_unset(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print(format!("Usage: {} <varname>", args.argv(0)));
        return;
    }
    match ctx.cvars.unset(args.argv(1)) {
        Ok(_) | Err(CvarError::NotFound(_)) => {}
        Err(_) => ctx.print(format!(
            "Error: {}: Variable {} is not user created.",
            args.argv(0),
            args.argv(1)
        )),
    }
}

/// `Cvar_Restart_f`.
fn cmd_cvar_restart(ctx: &mut CmdContext<'_>, _args: &CmdArgs) {
    let keep: Vec<(&str, String)> = RESTART_KEEP
        .iter()
        .filter_map(|&n| ctx.cvars.get_str(n).map(|v| (n, v.to_owned())))
        .collect();
    ctx.cvars.restart();
    for (name, value) in keep {
        let _ = ctx.cvars.force_set(name, &value);
    }
    ctx.print("Cvars have been reset.");
}

/// `Cvar_Trim_f`. ETGold never runs a listen server, so `-f` is always required.
fn cmd_cvar_trim(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let mut forced = false;
    let mut verbose = true;
    for arg in &args.tokens()[1..] {
        if let Some(opts) = arg.strip_prefix('-') {
            forced |= opts.contains('f');
            verbose &= !opts.contains('s');
        }
    }
    if !forced {
        ctx.print("^3 You're not running a listen server, so not all subsystems are loaded.");
        ctx.print("^3 This means you'd remove cvars that are probably best kept around.");
        ctx.print(format!(
            "^3 If you don't care, you can force the call by running '\\{} -f'.",
            args.argv(0)
        ));
        return;
    }
    for name in ctx.cvars.trim_user_created() {
        if verbose {
            ctx.print(format!("unset cvar^3 {name}"));
        }
    }
}

/// `Cvar_Print_f`.
fn cmd_print(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    if args.argc() != 2 {
        ctx.print("usage: print <variable>");
        return;
    }
    print_cvar(ctx, args.argv(1));
}

/// `Cvar_List_f` flag columns: `S s U R I A L C P T ? N`.
#[must_use]
pub fn flag_columns(flags: CvarFlags) -> String {
    [
        (CvarFlags::SERVERINFO, 'S'),
        (CvarFlags::SYSTEMINFO, 's'),
        (CvarFlags::USERINFO, 'U'),
        (CvarFlags::ROM, 'R'),
        (CvarFlags::INIT, 'I'),
        (CvarFlags::ARCHIVE, 'A'),
        (CvarFlags::LATCH, 'L'),
        (CvarFlags::CHEAT, 'C'),
        (CvarFlags::PROTECTED, 'P'),
        (CvarFlags::TEMP, 'T'),
        (CvarFlags::USER_CREATED, '?'),
        (CvarFlags::NODEFAULT, 'N'),
    ]
    .iter()
    .map(|&(flag, c)| if flags.contains(flag) { c } else { ' ' })
    .collect()
}

fn cvarlist_line(cvar: &Cvar, raw: bool) -> String {
    let cols = flag_columns(cvar.flags());
    if raw {
        // Escape color codes so they show literally.
        let value = cvar.value().replace('^', "^^");
        return format!("{cols} {:<35} \"{value}\"", cvar.name());
    }
    let changed = if cvar.value() == cvar.reset_value() {
        "-"
    } else {
        "^3!^7"
    };
    format!(
        "{cols} {:<35} \"{}^7\" {changed} \"{}^7\"",
        cvar.name(),
        cvar.value(),
        cvar.reset_value()
    )
}

/// `Cvar_List_f`: every matching cvar (no cap) with flag columns and changed-from-default mark.
fn cmd_cvarlist(ctx: &mut CmdContext<'_>, args: &CmdArgs) {
    let mut raw = false;
    let mut pattern = (args.argc() > 1).then(|| args.argv(1).to_owned());
    if pattern
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("-raw"))
    {
        raw = true;
        pattern = (args.argc() > 2).then(|| args.argv(2).to_owned());
    }
    let mut total = 0usize;
    let mut lines = Vec::new();
    for cvar in ctx.cvars.iter() {
        total += 1;
        if pattern
            .as_deref()
            .is_some_and(|p| !com_filter(p, cvar.name()))
        {
            continue;
        }
        lines.push(cvarlist_line(cvar, raw));
    }
    let selected = lines.len();
    for line in lines {
        ctx.print(line);
    }
    ctx.print("");
    ctx.print(format!("{total} total cvars, {selected} selected cvars"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_supports_wildcards_and_prefixes() {
        assert!(com_filter("cg_*", "cg_fov"));
        assert!(com_filter("CG_", "cg_fov"));
        assert!(com_filter("*fov", "cg_FOV"));
        assert!(com_filter("c?_f*v", "cg_fov"));
        assert!(!com_filter("r_*", "cg_fov"));
        assert!(!com_filter("*fo", "cg_fov"));
    }

    #[test]
    fn flag_columns_match_cvar_list() {
        let cols = flag_columns(CvarFlags::ARCHIVE_ND | CvarFlags::USERINFO);
        assert_eq!(cols, "  U  A     N");
        assert_eq!(flag_columns(CvarFlags::empty()).len(), 12);
    }
}
