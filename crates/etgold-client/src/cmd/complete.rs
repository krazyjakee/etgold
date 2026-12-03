//! Console Tab completion: `Field_CompleteCommand` from ET:Legacy `src/qcommon/common.c` with the
//! per-command argument completers (`Cmd_CompleteCfgName`, `SV_CompleteMapName`,
//! `Key_CompleteBind`, `Cvar_CompleteCvarName`, `CL_CompleteDemoName`, `Cmd_CompleteTxtName`).
//!
//! [`complete_line`] splits off the last command of a compound line (`a; b`), then completes
//! either the command / cvar name or the current argument through the command's
//! [`super::CompletionHook`].

use std::collections::BTreeSet;

use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_vfs::Vfs;

use super::exec::home_game_dir;
use super::registry::CommandRegistry;
use crate::input::InputKey;

/// What a completion hook may look at.
#[derive(Clone, Copy)]
pub struct CompletionContext<'a> {
    /// Console variables.
    pub cvars: &'a CvarRegistry,
    /// Mounted VFS (maps, pk3 configs, demos), if any.
    pub vfs: Option<&'a Vfs>,
    /// Registered commands (for completers that take a command line, like `bind`).
    pub commands: &'a CommandRegistry,
}

/// Result of completing a console line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LineCompletion {
    /// Text kept before the token being completed (earlier commands, the command, separators).
    pub head: String,
    /// The partially typed token.
    pub partial: String,
    /// Candidates, sorted case-insensitively without duplicates.
    pub matches: Vec<String>,
    /// `<cvar> <Tab>`: the cvar's value / default line instead of candidates.
    pub info: Option<String>,
}

/// Completes the last token of `line` (`Field_CompleteCommand`). A leading `/` or `\` is dropped.
#[must_use]
pub fn complete_line(line: &str, ctx: &CompletionContext<'_>) -> LineCompletion {
    let raw = line.trim_start();
    let line = raw.strip_prefix(['/', '\\']).unwrap_or(raw);

    // Compound command: only the text after the last unquoted `;` is completed.
    let split = last_separator(line).map_or(0, |i| i + 1);
    let rest = &line[split..];
    let seg = rest.trim_start();
    let mut head = line[..split + (rest.len() - seg.len())].to_owned();

    if !seg.contains(char::is_whitespace) {
        return LineCompletion {
            head,
            partial: seg.to_owned(),
            matches: sorted(command_and_cvar_names(ctx, seg)),
            info: None,
        };
    }

    let args = CmdArgs::tokenize(seg);
    let trailing = seg.ends_with(char::is_whitespace);
    let partial = if trailing {
        ""
    } else {
        args.tokens().last().map_or("", String::as_str)
    };
    if !seg.ends_with(partial) {
        // Unbalanced quote or trailing comment: nothing sensible to complete.
        return LineCompletion {
            head: line.to_owned(),
            ..LineCompletion::default()
        };
    }
    head.push_str(&seg[..seg.len() - partial.len()]);
    let index = if trailing {
        args.argc()
    } else {
        args.argc().saturating_sub(1)
    };
    let command = args.argv(0);

    // `<cvar> <Tab>` prints the value and default.
    if index == 1
        && trailing
        && !ctx.commands.contains(command)
        && let Some(cvar) = ctx.cvars.get(command)
    {
        let sensitive = cvar.name().eq_ignore_ascii_case("rconpassword")
            || cvar.name().eq_ignore_ascii_case("password");
        let display_value = if sensitive && !cvar.value().is_empty() {
            "<redacted>"
        } else {
            cvar.value()
        };
        let info = format!(
            "^7\"{}\" is:\"{}^7\" ^9default:\"{}^9\"",
            cvar.name(),
            display_value,
            cvar.reset_value()
        );
        return LineCompletion {
            head,
            info: Some(info),
            ..LineCompletion::default()
        };
    }

    let matches = ctx.commands.complete_argument(ctx, command, index, partial);
    LineCompletion {
        head,
        partial: partial.to_owned(),
        matches: sorted(matches),
        info: None,
    }
}

/// Byte offset of the last `;` outside double quotes.
fn last_separator(line: &str) -> Option<usize> {
    let mut quoted = false;
    let mut last = None;
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => last = Some(i),
            _ => {}
        }
    }
    last
}

fn sorted(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out: Vec<String> = items
        .into_iter()
        .filter(|m| seen.insert(m.to_ascii_lowercase()))
        .collect();
    out.sort_by_cached_key(|m| natural_key(m));
    out
}

/// Sort key putting `MOUSE2` before `MOUSE10`: name without trailing digits, then their value.
fn natural_key(name: &str) -> (String, u64, String) {
    let lower = name.to_ascii_lowercase();
    let stem = lower.trim_end_matches(|c: char| c.is_ascii_digit());
    let number = lower[stem.len()..].parse().unwrap_or(0);
    (stem.to_owned(), number, lower)
}

fn starts_with_ci(name: &str, prefix: &str) -> bool {
    name.len() >= prefix.len()
        && name.is_char_boundary(prefix.len())
        && name[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Command names and tab-completable cvar names starting with `prefix`.
fn command_and_cvar_names(ctx: &CompletionContext<'_>, prefix: &str) -> Vec<String> {
    let mut out: Vec<String> = ctx
        .commands
        .complete_prefix(prefix)
        .into_iter()
        .map(str::to_owned)
        .collect();
    out.extend(cvar_names(ctx.cvars, prefix));
    out
}

/// Cvar names starting with `prefix`, without `CVAR_NOTABCOMPLETE` ones.
fn cvar_names(cvars: &CvarRegistry, prefix: &str) -> Vec<String> {
    cvars
        .complete_prefix(prefix)
        .into_iter()
        .filter(|n| {
            cvars
                .get(n)
                .is_none_or(|c| !c.flags().contains(CvarFlags::NOTABCOMPLETE))
        })
        .map(str::to_owned)
        .collect()
}

/// `Cvar_CompleteCvarName`: the first argument is a cvar name.
#[must_use]
pub fn complete_cvar_name(ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg == 1 {
        cvar_names(ctx.cvars, partial)
    } else {
        Vec::new()
    }
}

/// Bindable key names starting with `prefix` (`Key_KeynameCompletion`).
fn key_names(prefix: &str) -> Vec<String> {
    InputKey::all_names()
        .filter(|k| starts_with_ci(k, prefix))
        .map(str::to_owned)
        .collect()
}

/// `unbind <key>`.
#[must_use]
pub fn complete_key_name(_ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg == 1 {
        key_names(partial)
    } else {
        Vec::new()
    }
}

/// `Key_CompleteBind`: `bind <key> <command>`.
#[must_use]
pub fn complete_bind(ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    match arg {
        1 => key_names(partial),
        2 => command_and_cvar_names(ctx, partial.trim_start_matches('"')),
        _ => Vec::new(),
    }
}

/// File names (`dir`-relative, `ext` lowercase without dot) from `fs_homepath/<fs_game>/<dir>`
/// and the VFS, optionally without the extension (`FS_FilenameCompletion`).
fn file_names(
    ctx: &CompletionContext<'_>,
    dir: &str,
    ext: &str,
    strip_ext: bool,
    prefix: &str,
) -> Vec<String> {
    let suffix = format!(".{ext}");
    let mut names = Vec::new();
    if let Some(home) = home_game_dir(ctx.cvars)
        && let Ok(entries) = std::fs::read_dir(home.join(dir))
    {
        names.extend(
            entries
                .filter_map(Result::ok)
                .filter(|e| e.path().is_file())
                .filter_map(|e| e.file_name().into_string().ok()),
        );
    }
    let map_lookup = dir == "maps" && ext.eq_ignore_ascii_case("bsp");
    if let Some(vfs) = ctx.vfs {
        let files = if map_lookup {
            vfs.list_discoverable_maps()
        } else {
            vfs.list_files(dir, Some(ext))
        };
        if let Ok(files) = files {
            names.extend(
                files
                    .iter()
                    .map(|p| p.rsplit('/').next().unwrap_or(p).to_owned()),
            );
        }
    }
    names
        .into_iter()
        .filter_map(|n| {
            let lower = n.to_ascii_lowercase();
            let matched_suffix = if lower.ends_with(&suffix) {
                Some(suffix.as_str())
            } else if map_lookup && lower.ends_with(".egw") {
                Some(".egw")
            } else {
                None
            }?;
            Some(if strip_ext {
                n[..n.len() - matched_suffix.len()].to_owned()
            } else {
                n
            })
        })
        .filter(|n| starts_with_ci(n, prefix))
        .collect()
}

/// `Cmd_CompleteCfgName`: `exec <file.cfg>`.
#[must_use]
pub fn complete_cfg_name(ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg == 1 {
        file_names(ctx, "", "cfg", false, partial)
    } else {
        Vec::new()
    }
}

/// `Cmd_CompleteTxtName`: `condump <file.txt>`.
#[must_use]
pub fn complete_txt_name(ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg == 1 {
        file_names(ctx, "", "txt", false, partial)
    } else {
        Vec::new()
    }
}

/// `SV_CompleteMapName`: `map <name>` from `maps/*.bsp`.
#[must_use]
pub fn complete_map_name(ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg == 1 {
        file_names(ctx, "maps", "bsp", true, partial)
    } else {
        Vec::new()
    }
}

/// `CL_CompleteDemoName`: `demo <name>` from `demos/*.dm_84`.
#[must_use]
pub fn complete_demo_name(ctx: &CompletionContext<'_>, arg: usize, partial: &str) -> Vec<String> {
    if arg == 1 {
        file_names(ctx, "demos", "dm_84", false, partial)
    } else {
        Vec::new()
    }
}

/// `profile_*` commands: names of existing profiles.
#[must_use]
pub fn complete_profile_name(
    ctx: &CompletionContext<'_>,
    arg: usize,
    partial: &str,
) -> Vec<String> {
    if arg != 1 {
        return Vec::new();
    }
    home_game_dir(ctx.cvars)
        .map(|dir| crate::profile::list_profiles(&dir))
        .unwrap_or_default()
        .into_iter()
        .filter(|n| starts_with_ci(n, partial))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_vfs::VfsConfig;

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let name = format!("etgold-complete-{label}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn exec_map_bind_and_cvar_completion() {
        let root = temp_dir("all");
        let base = root.join("base");
        let home = root.join("home");
        std::fs::create_dir_all(base.join("etmain/maps")).unwrap();
        std::fs::create_dir_all(home.join("etmain")).unwrap();
        std::fs::write(base.join("etmain/maps/oasis.bsp"), b"x").unwrap();
        std::fs::write(base.join("etmain/maps/goldrush.bsp"), b"x").unwrap();
        std::fs::write(home.join("etmain/autoexec.cfg"), "echo hi\n").unwrap();
        std::fs::write(home.join("etmain/notes.txt"), "x").unwrap();
        let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();

        let mut cvars = CvarRegistry::new();
        cvars
            .register("fs_homepath", home.to_str().unwrap(), CvarFlags::empty())
            .unwrap();
        cvars
            .register("fs_game", "etmain", CvarFlags::INIT)
            .unwrap();
        cvars
            .register_i32("cg_fov", 90, CvarFlags::ARCHIVE)
            .unwrap();
        cvars
            .register("cl_hidden", "1", CvarFlags::NOTABCOMPLETE)
            .unwrap();
        let commands = CommandRegistry::with_builtins();
        let ctx = CompletionContext {
            cvars: &cvars,
            vfs: Some(&vfs),
            commands: &commands,
        };

        let c = complete_line("exec au", &ctx);
        assert_eq!(c.head, "exec ");
        assert_eq!(c.matches, vec!["autoexec.cfg"]);
        assert_eq!(complete_line("condump n", &ctx).matches, vec!["notes.txt"]);
        let c = complete_line("/map oa", &ctx);
        assert_eq!(c.head, "map ");
        assert_eq!(c.matches, vec!["oasis"]);
        assert_eq!(
            complete_line("devmap ", &ctx).matches,
            vec!["goldrush", "oasis"]
        );

        let c = complete_line("echo x; bind MOU", &ctx);
        assert_eq!(c.head, "echo x; bind ");
        assert_eq!(
            c.matches[..5],
            ["MOUSE1", "MOUSE2", "MOUSE3", "MOUSE4", "MOUSE5"]
        );
        assert!(c.matches.iter().all(|k| k.starts_with("MOUSE")));
        assert_eq!(
            complete_line("bind k +atta", &ctx).matches,
            vec!["+attack", "+attack2"]
        );
        assert!(complete_line("bind k +attack x", &ctx).matches.is_empty());
        assert_eq!(
            complete_line("unbind mwheelu", &ctx).matches,
            vec!["MWHEELUP"]
        );

        // Command / cvar names; NOTABCOMPLETE cvars are hidden.
        assert_eq!(complete_line("cg_f", &ctx).matches, vec!["cg_fov"]);
        assert!(complete_line("cl_hid", &ctx).matches.is_empty());
        // Cvar arguments only complete the first argument.
        assert_eq!(complete_line("toggle cg_", &ctx).matches, vec!["cg_fov"]);
        assert!(complete_line("toggle cg_fov cg_", &ctx).matches.is_empty());
        // `<cvar> <Tab>` shows value and default.
        let c = complete_line("cg_fov ", &ctx);
        assert!(c.matches.is_empty());
        assert_eq!(
            c.info.as_deref(),
            Some("^7\"cg_fov\" is:\"90^7\" ^9default:\"90^9\"")
        );
        // Quoted `;` is not a separator; unbalanced quotes complete nothing.
        assert!(complete_line("echo \"a; cg_f", &ctx).matches.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
