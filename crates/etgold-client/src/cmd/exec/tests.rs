use super::*;
use crate::input::{bind_press_commands, bind_release_commands};

struct Harness {
    buffer: CommandBuffer,
    registry: CommandRegistry,
    cvars: CvarRegistry,
    binds: KeyBindTable,
    buttons: KButtons,
    console: ConsoleState,
    connected: bool,
}

impl Harness {
    fn new() -> Self {
        let mut cv = CvarRegistry::new();
        cv.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
        cv.register("fs_homepath", "", CvarFlags::ARCHIVE).unwrap();
        cv.register("fs_game", "etmain", CvarFlags::INIT).unwrap();
        let mut console = ConsoleState::default();
        console.scrollback.clear();
        Self {
            buffer: CommandBuffer::new(),
            registry: CommandRegistry::with_builtins(),
            cvars: cv,
            binds: KeyBindTable::empty(),
            buttons: KButtons::default(),
            console,
            connected: false,
        }
    }

    /// Runs one frame, returning `(dispatched, forwarded)`.
    fn frame(&mut self) -> (Vec<CmdArgs>, Vec<String>) {
        let mut ctx = CmdContext {
            buffer: &mut self.buffer,
            registry: &self.registry,
            cvars: &mut self.cvars,
            binds: &mut self.binds,
            buttons: &mut self.buttons,
            console: &mut self.console,
            vfs: None,
            connected: self.connected,
            dispatched: Vec::new(),
            forwarded: Vec::new(),
        };
        execute_frame(&mut ctx);
        (ctx.dispatched, ctx.forwarded)
    }

    fn run(&mut self, text: &str) -> (Vec<CmdArgs>, Vec<String>) {
        self.buffer.add_line(text);
        self.frame()
    }

    fn queue_all(&mut self, lines: Vec<String>) {
        for line in lines {
            self.buffer.add_line(&line);
        }
    }

    fn printed(&self) -> Vec<String> {
        self.console.scrollback.iter().cloned().collect()
    }
}

#[test]
fn bound_cvar_and_echo_run_when_key_pressed() {
    let mut h = Harness::new();
    h.run("bind x \"cg_fov 100; echo hi\"");
    let binding = h.binds.get_by_name("x").unwrap().to_owned();
    assert_eq!(binding, "cg_fov 100; echo hi");

    h.queue_all(bind_press_commands(&binding, "X"));
    h.frame();
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(100));
    assert_eq!(h.printed(), vec!["hi"]);

    // Releasing a down-only bind queues nothing.
    assert!(bind_release_commands(&binding, "X").is_empty());
}

#[test]
fn multi_token_bind_keeps_quoted_semicolon_in_one_command() {
    let mut h = Harness::new();
    h.run("bind k echo \"hello; world\"");
    let binding = h.binds.get_by_name("k").unwrap().to_owned();
    assert_eq!(binding, "echo \"hello; world\"");
    h.queue_all(bind_press_commands(&binding, "K"));
    h.frame();
    assert_eq!(h.printed(), vec!["hello; world"]);
}

#[test]
fn commented_plus_bind_keeps_its_key_on_release() {
    let mut h = Harness::new();
    h.run("bind w \"+forward // walk\"");
    let binding = h.binds.get_by_name("w").unwrap().to_owned();
    h.queue_all(bind_press_commands(&binding, "W"));
    h.queue_all(bind_press_commands("+forward", "UPARROW"));
    h.frame();
    // Releasing W must only release W's hold, not clear UPARROW's as well.
    h.queue_all(bind_release_commands(&binding, "W"));
    h.frame();
    assert!(
        h.buttons.is_active("+forward"),
        "UPARROW still holds +forward"
    );
    h.queue_all(bind_release_commands("+forward", "UPARROW"));
    h.frame();
    assert!(!h.buttons.is_active("+forward"));
}

#[test]
fn wait_delays_rest_of_buffer_by_n_frames() {
    let mut h = Harness::new();
    h.run("echo a; wait 5; echo b");
    assert_eq!(h.printed(), vec!["a"]);
    for frame in 2..=5 {
        h.frame();
        assert_eq!(h.printed(), vec!["a"], "frame {frame} must still wait");
    }
    h.frame();
    assert_eq!(h.printed(), vec!["a", "b"]);

    // Bare `wait` defers to the next frame.
    h.run("echo c; wait; echo d");
    assert_eq!(h.printed().last().map(String::as_str), Some("c"));
    h.frame();
    assert_eq!(h.printed().last().map(String::as_str), Some("d"));
}

#[test]
fn two_keys_on_one_button_and_compound_release() {
    let mut h = Harness::new();
    h.queue_all(bind_press_commands("+movedown", "C"));
    h.queue_all(bind_press_commands("+movedown", "CTRL"));
    h.frame();
    h.queue_all(bind_release_commands("+movedown", "C"));
    h.frame();
    assert!(h.buttons.is_active("+movedown"), "CTRL keeps crouch held");
    h.queue_all(bind_release_commands("+movedown", "CTRL"));
    h.frame();
    assert!(!h.buttons.is_active("+movedown"));

    h.queue_all(bind_press_commands("+forward;+sprint", "W"));
    h.frame();
    assert!(h.buttons.is_active("+forward"));
    assert!(h.buttons.is_active("+sprint"));
    h.queue_all(bind_release_commands("+forward;+sprint", "W"));
    h.frame();
    assert!(!h.buttons.is_active("+forward"));
    assert!(!h.buttons.is_active("+sprint"));
    assert!(h.printed().is_empty(), "button commands print nothing");
}

#[test]
fn resolution_order_command_then_cvar_then_server() {
    let mut h = Harness::new();
    // A cvar named like a command never shadows the command.
    h.cvars.set("echo", "shadowed").unwrap();
    h.run("echo hello");
    assert_eq!(h.printed(), vec!["hello"]);
    assert_eq!(h.cvars.get_str("echo"), Some("shadowed"));

    // Cvar set and print.
    h.run("cg_fov 110");
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(110));
    h.run("cg_fov");
    assert!(h.printed().last().unwrap().contains("\"cg_fov\" is:\"110"));

    // vstr inserts ahead of the rest of the line.
    h.run("set a \"echo from_a\"; vstr a; echo after");
    assert_eq!(h.printed()[h.printed().len() - 2..], ["from_a", "after"]);

    // Unknown commands are not sent while disconnected.
    let (_, fwd) = h.run("team s");
    assert!(fwd.is_empty());
    assert_eq!(h.printed().last().unwrap(), "Unknown command \"team\"");
    h.run("cmd say hi");
    assert_eq!(h.printed().last().unwrap(), "Not connected to a server.");

    // Connected: unknown commands and `cmd` become reliable server commands,
    // `-cmd` is ignored, `+cmd` is never sent, local commands are dispatched.
    h.connected = true;
    let script = "team s; -foo; +foo; cmd say \"hi there\"; vote yes; toggleconsole";
    let (local, fwd) = h.run(script);
    assert_eq!(fwd, vec!["team s", "say hi there", "vote yes"]);
    let local: Vec<&str> = local.iter().map(|a| a.argv(0)).collect();
    assert_eq!(local, vec!["vote", "toggleconsole"]);
    assert_eq!(h.printed().last().unwrap(), "Unknown command \"+foo\"");
}

#[test]
fn exec_reads_homepath_cfg_in_file_order() {
    let name = format!("etgold-cmd-exec-{}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(dir.join("etmain")).unwrap();
    std::fs::write(
        dir.join("etmain/autoexec.cfg"),
        "seta cg_fov 100\nreset cg_fov\nbind k \"+attack\"\nunbind k\n\
         bind j \"echo jump\"\nseta cg_fov 120\necho loaded\n",
    )
    .unwrap();

    let mut h = Harness::new();
    h.cvars.set("fs_homepath", dir.to_str().unwrap()).unwrap();
    h.run("exec autoexec; echo after");
    // Lines applied strictly in file order (the `seta` after `reset` wins), and the
    // script runs before commands that were queued after `exec`.
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(120));
    assert_eq!(h.binds.get_by_name("k"), None);
    assert_eq!(h.binds.get_by_name("j"), Some("echo jump"));
    assert_eq!(h.printed(), vec!["execing autoexec.cfg", "loaded", "after"]);

    h.run("execq autoexec.cfg");
    assert_eq!(h.printed().last().unwrap(), "loaded");
    h.run("exec missing");
    assert_eq!(h.printed().last().unwrap(), "couldn't exec missing.cfg");
    h.run("exec ../escape");
    assert_eq!(h.printed().last().unwrap(), "couldn't exec ../escape.cfg");

    let ctx = super::super::CompletionContext {
        cvars: &h.cvars,
        vfs: None,
        commands: &h.registry,
    };
    assert_eq!(
        complete_cfg_name(&ctx, 1, "auto"),
        vec!["autoexec.cfg".to_owned()]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn registry_lookup_completion_and_duplicates() {
    let mut reg = CommandRegistry::with_builtins();
    assert!(reg.contains("EXEC"));
    assert!(!reg.add("exec", "dup", cmd_echo));
    assert_eq!(reg.complete_prefix("unb"), vec!["unbind", "unbindall"]);
    let mut cv = CvarRegistry::new();
    cv.register_i32("cg_fov", 90, CvarFlags::ARCHIVE).unwrap();
    let ctx = super::super::CompletionContext {
        cvars: &cv,
        vfs: None,
        commands: &reg,
    };
    assert_eq!(
        reg.complete_argument(&ctx, "seta", 1, "cg_f"),
        vec!["cg_fov".to_owned()]
    );
    assert!(reg.complete_argument(&ctx, "seta", 2, "cg_f").is_empty());
    assert!(reg.complete_argument(&ctx, "echo", 1, "x").is_empty());
    assert_eq!(default_extension("a/b", ".cfg"), "a/b.cfg");
    assert_eq!(default_extension("a.b/c.txt", ".cfg"), "a.b/c.txt");
}

fn temp_home(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("etgold-cmd-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn toggle_cycles_value_lists_and_booleans() {
    let mut h = Harness::new();
    h.run("toggle cg_fov 90 100 110");
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(100));
    h.run("toggle cg_fov 90 100 110");
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(110));
    h.run("toggle cg_fov 90 100 110");
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(90));
    // No match falls back to the first value.
    h.run("cg_fov 95; toggle cg_fov 90 100 110");
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(90));

    h.run("toggle r_x");
    assert_eq!(h.cvars.get_str("r_x"), Some("1"));
    h.run("toggle r_x");
    assert_eq!(h.cvars.get_str("r_x"), Some("0"));
    h.run("toggle r_x 1");
    assert_eq!(h.printed().last().unwrap(), "toggle: nothing to toggle to");
}

#[test]
fn cycle_wraps_both_directions() {
    let mut h = Harness::new();
    h.run("set c 1");
    let mut seen = Vec::new();
    for _ in 0..4 {
        h.run("cycle c 1 3");
        seen.push(h.cvars.get_i32("c").unwrap());
    }
    assert_eq!(seen, vec![2, 3, 1, 2]);
    h.run("set c 0");
    h.run("cycle c 4 0 2");
    assert_eq!(
        h.cvars.get_i32("c"),
        Some(3),
        "Cvar_Cycle_f wrap arithmetic"
    );
    h.run("cycle c 4 0 2");
    assert_eq!(h.cvars.get_i32("c"), Some(1));
}

#[test]
fn plus_vstr_runs_press_and_release_cvars() {
    let mut h = Harness::new();
    h.run("set a \"echo pressed\"; set b \"echo released\"; bind k \"+vstr a b\"");
    let binding = h.binds.get_by_name("k").unwrap().to_owned();
    h.queue_all(bind_press_commands(&binding, "K"));
    h.frame();
    assert_eq!(h.printed(), vec!["pressed"]);
    h.queue_all(bind_release_commands(&binding, "K"));
    h.frame();
    assert_eq!(h.printed(), vec!["pressed", "released"]);
}

#[test]
fn writeconfig_round_trips_through_exec() {
    let dir = temp_home("writeconfig");
    let mut h = Harness::new();
    h.cvars.set("fs_homepath", dir.to_str().unwrap()).unwrap();
    h.run("seta cg_fov 120; seta my_cfg_var \"a b\"; bind k \"say hi; echo x\"");
    h.run("bind MOUSE1 +attack; writeconfig foo");
    assert_eq!(h.printed().last().unwrap(), "Writing foo.cfg.");
    let written = std::fs::read_to_string(dir.join("etmain/foo.cfg")).unwrap();
    assert!(written.starts_with(crate::cmd::CONFIG_HEADER));
    assert!(written.contains("unbindall\n"));

    let mut fresh = Harness::new();
    fresh
        .cvars
        .set("fs_homepath", dir.to_str().unwrap())
        .unwrap();
    fresh.binds.bind_name("j", "+jump");
    fresh.run("exec foo.cfg");
    assert_eq!(fresh.cvars.get_i32("cg_fov"), Some(120));
    assert_eq!(fresh.cvars.get_str("my_cfg_var"), Some("a b"));
    assert_eq!(fresh.binds.get_by_name("MOUSE1"), Some("+attack"));
    assert_eq!(fresh.binds.get_by_name("k"), Some("say hi; echo x"));
    assert_eq!(
        fresh.binds.get_by_name("j"),
        None,
        "unbindall clears stale binds"
    );
    assert_eq!(fresh.binds, h.binds);

    // `-nd` omits cvars at their default; reserved and non-.cfg names are refused.
    h.run("cg_fov 90; writeconfig -nd nd.cfg");
    let nd = std::fs::read_to_string(dir.join("etmain/nd.cfg")).unwrap();
    assert!(!nd.contains("cg_fov"));
    assert!(
        !nd.contains("my_cfg_var"),
        "user cvars default to their first value"
    );
    assert!(nd.contains("seta fs_homepath"));
    h.run("writeconfig default");
    assert!(h.printed().last().unwrap().contains("is reserved"));
    h.run("writeconfig x.txt");
    assert!(h.printed().last().unwrap().contains("Only the '.cfg'"));
    h.run("writeconfig ../escape");
    assert!(h.printed().last().unwrap().starts_with("^1Couldn't write"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn condump_writes_plain_text() {
    let dir = temp_home("condump");
    let mut h = Harness::new();
    h.cvars.set("fs_homepath", dir.to_str().unwrap()).unwrap();
    h.run("echo ^1red ^7and ^3yellow");
    h.run("condump test.txt");
    let text = std::fs::read_to_string(dir.join("etmain/test.txt")).unwrap();
    assert_eq!(text, "red and yellow\nDumped console text to test.txt.\n");
    assert!(!text.contains('^'));
    h.run("condump test.log");
    assert!(h.printed().last().unwrap().contains("Only the '.txt'"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cvar_utilities_list_unset_trim_restart_and_unsafe() {
    let mut h = Harness::new();
    for i in 0..60 {
        h.cvars.set(&format!("zz_{i:02}"), "1").unwrap();
    }
    h.run("cvarlist zz_*");
    let printed = h.printed();
    assert_eq!(printed.last().unwrap(), "63 total cvars, 60 selected cvars");
    assert!(
        printed[0].starts_with("          ? "),
        "flag columns: {}",
        printed[0]
    );

    h.run("unset cg_fov");
    assert!(h.printed().last().unwrap().contains("is not user created"));
    h.run("unset zz_00");
    assert!(!h.cvars.contains("zz_00"));
    h.run("cvar_trim");
    assert!(h.cvars.contains("zz_01"), "cvar_trim needs -f");
    h.run("cvar_trim -fs");
    assert!(!h.cvars.contains("zz_01"));

    h.cvars.set("fs_homepath", "/tmp/keep").unwrap();
    h.run("set tmp 1; cg_fov 110; cvar_restart");
    assert!(!h.cvars.contains("tmp"));
    assert_eq!(h.cvars.get_i32("cg_fov"), Some(90));
    assert_eq!(h.cvars.get_str("fs_homepath"), Some("/tmp/keep"));

    h.run("seta r_mode \"4\" unsafe; print r_mode");
    assert_eq!(h.cvars.get_str("r_mode"), Some("4"));
    assert!(h.printed().last().unwrap().contains("\"r_mode\" is:\"4"));
}

#[test]
fn setl_latches_and_restart_commands_apply_their_latched_cvars() {
    let mut h = Harness::new();
    h.cvars
        .register("r_picmip", "1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
        .unwrap();
    h.cvars
        .register("net_enabled", "1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
        .unwrap();
    // Stand-in for the renderer's `vid_restart` handler.
    h.registry.add_local("vid_restart", "");

    h.run("r_picmip 2");
    assert_eq!(h.cvars.get_i32("r_picmip"), Some(1));
    assert_eq!(
        h.printed().last().map(String::as_str),
        Some("r_picmip will be changed upon restarting. New value: '2'")
    );
    h.run("r_picmip");
    assert!(h.printed().last().unwrap().contains("latched:\"2"));

    // `setl` creates a cvar immediately, then later edits latch.
    h.run("setl my_latched first; setl my_latched second");
    assert_eq!(h.cvars.get_str("my_latched"), Some("first"));
    let cvar = h.cvars.get("my_latched").unwrap();
    assert!(cvar.flags().contains(CvarFlags::LATCH));
    assert_eq!(cvar.latched_value(), Some("second"));

    h.run("net_enabled 3");
    assert_eq!(h.cvars.get_i32("net_enabled"), Some(1));

    // `vid_restart` applies renderer / script latches, not the network ones.
    let (dispatched, _) = h.run("vid_restart");
    assert_eq!(dispatched[0].argv(0), "vid_restart");
    assert_eq!(h.cvars.get_i32("r_picmip"), Some(2));
    assert_eq!(h.cvars.get_str("my_latched"), Some("second"));
    assert_eq!(h.cvars.get_i32("net_enabled"), Some(1));

    // `net_restart` applies `net_enabled`.
    let (dispatched, forwarded) = h.run("net_restart");
    assert_eq!(dispatched[0].argv(0), "net_restart");
    assert!(forwarded.is_empty());
    assert_eq!(h.cvars.get_i32("net_enabled"), Some(3));
    assert!(
        h.cvars
            .get("net_enabled")
            .unwrap()
            .latched_value()
            .is_none()
    );
}

#[test]
fn devmap_unlocks_cheat_cvars_and_map_relocks_them() {
    let mut h = Harness::new();
    for name in ["r_wireframe", "r_showtris", "cg_nopredict"] {
        h.cvars.register(name, "0", CvarFlags::CHEAT).unwrap();
    }
    h.run("r_wireframe 1");
    assert_eq!(h.cvars.get_i32("r_wireframe"), Some(0));
    assert!(h.printed().last().unwrap().contains("cheat-protected"));

    let (dispatched, _) = h.run("devmap oasis");
    assert_eq!(dispatched[0].argv(0), "devmap");
    assert!(h.cvars.cheats_enabled());
    assert_eq!(h.cvars.get_str("sv_cheats"), Some("1"));
    h.run("r_wireframe 1; r_showtris 1; cg_nopredict 1");
    for name in ["r_wireframe", "r_showtris", "cg_nopredict"] {
        assert_eq!(h.cvars.get_i32(name), Some(1), "{name} writable in devmap");
    }
    // `sv_cheats` mirrors the state and is read-only.
    h.run("sv_cheats 0");
    assert_eq!(h.cvars.get_str("sv_cheats"), Some("1"));

    let (dispatched, _) = h.run("map oasis");
    assert_eq!(dispatched[0].argv(0), "map");
    assert!(!h.cvars.cheats_enabled());
    assert_eq!(h.cvars.get_str("sv_cheats"), Some("0"));
    for name in ["r_wireframe", "r_showtris", "cg_nopredict"] {
        assert_eq!(h.cvars.get_i32(name), Some(0), "{name} reset by /map");
    }
    h.run("r_showtris 1");
    assert_eq!(h.cvars.get_i32("r_showtris"), Some(0));

    // `map` without a name changes nothing.
    h.run("devmap oasis");
    h.run("map");
    assert!(h.cvars.cheats_enabled());
}
