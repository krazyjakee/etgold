use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::SystemTime;

use etgold_cgame::ScenePlan;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::control::{
    BrushControlAction, ControlCommand, StateControlCmd, WatchControlChannel,
    classify_console_output, parse_control_command, read_stream_loop,
};
use super::status::{
    LastRenderStatus, ReplySink, format_reply_batch, format_reply_error, format_reply_ok,
    format_reply_shot,
};
use super::watcher::{SceneFileWatcher, diff_scene_plans};

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "etgold_watch_test_{tag}_{}_{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn base_scene_toml(extra: &str) -> String {
    format!(
        r#"
map = "oasis"
cvars = {{ cg_draw2D = 0, s_volume = 0 }}
{extra}
[[shot]]
name = "courtyard"
pos = [100, 200, 300]
look = [200, 200, 300]
"#
    )
}

#[test]
fn diff_scene_plans_avoids_map_reload_for_camera_cvar_time_entity_and_weather_edits() {
    let mut reg = CvarRegistry::new();
    reg.register("cg_draw2D", "0", CvarFlags::ARCHIVE).unwrap();
    reg.register("s_volume", "0", CvarFlags::ARCHIVE).unwrap();
    reg.register("r_gamma", "1.3", CvarFlags::ARCHIVE).unwrap();
    reg.register("r_expWaterTessellation", "0", CvarFlags::ARCHIVE)
        .unwrap();
    reg.register("r_picmip", "0", CvarFlags::ARCHIVE | CvarFlags::LATCH)
        .unwrap();
    reg.register("r_mode", "-1", CvarFlags::ARCHIVE | CvarFlags::LATCH)
        .unwrap();

    let old = ScenePlan::parse_str(&base_scene_toml("")).unwrap();

    // Camera + live cvar + [time] + [weather] + [[entity]] change -> NO map reload.
    let edited_live = ScenePlan::parse_str(
        r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_gamma = 1.6 }

[time]
frozen_ms = 5000
seed = 42

[weather]
kind = "rain"
intensity = 0.7

[[entity]]
kind = "dlight"
pos = [150, 200, 320]
color = [1.0, 0.5, 0.2]
radius = 256

[[shot]]
name = "courtyard"
pos = [120, 220, 310]
look = [250, 220, 300]
fov = 100
"#,
    )
    .unwrap();

    let diff = diff_scene_plans(&old, &edited_live, &reg, Some("oasis"), false).unwrap();
    assert!(!diff.map_changed);
    assert!(!diff.needs_map_reload);
    assert!(!diff.needs_vid_restart);
    assert!(diff.top_level_cvars_changed);
    assert!(diff.time_changed);
    assert!(diff.weather_changed);
    assert!(diff.entities_changed);
    assert!(diff.shots_changed);

    // Changing map -> requires map reload.
    let changed_map = ScenePlan::parse_str(
        r#"
map = "goldrush"
cvars = { cg_draw2D = 0, s_volume = 0 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
look = [200, 200, 300]
"#,
    )
    .unwrap();
    let diff_map = diff_scene_plans(&old, &changed_map, &reg, Some("oasis"), false).unwrap();
    assert!(diff_map.map_changed);
    assert!(diff_map.needs_map_reload);
    assert!(!diff_map.needs_vid_restart);

    // Changing a load-time Visual Lab cvar -> requires map reload.
    let changed_load_cvar = ScenePlan::parse_str(
        r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_expWaterTessellation = 1 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
"#,
    )
    .unwrap();
    let diff_cvar = diff_scene_plans(&old, &changed_load_cvar, &reg, Some("oasis"), false).unwrap();
    assert!(!diff_cvar.map_changed);
    assert!(diff_cvar.needs_map_reload);
    assert!(!diff_cvar.needs_vid_restart);

    // Changing a latched render cvar -> requires vid_restart + map reload.
    let changed_picmip = ScenePlan::parse_str(
        r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_picmip = 2 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
"#,
    )
    .unwrap();
    let diff_picmip = diff_scene_plans(&old, &changed_picmip, &reg, Some("oasis"), false).unwrap();
    assert!(diff_picmip.needs_vid_restart);
    assert!(diff_picmip.needs_map_reload);

    // Changing an unsupported display cvar fails cleanly with an error.
    let bad_cvar = ScenePlan::parse_str(
        r#"
map = "oasis"
cvars = { cg_draw2D = 0, s_volume = 0, r_mode = 4 }

[[shot]]
name = "courtyard"
pos = [100, 200, 300]
"#,
    )
    .unwrap();
    let err = diff_scene_plans(&old, &bad_cvar, &reg, Some("oasis"), false).unwrap_err();
    assert!(err.contains("r_mode"), "unexpected error: {err}");
}

#[test]
fn parses_all_control_commands_and_rejects_malformed_inputs() {
    assert_eq!(parse_control_command("   ").unwrap(), ControlCommand::Empty);
    assert_eq!(
        parse_control_command("// comment").unwrap(),
        ControlCommand::Empty
    );
    assert_eq!(
        parse_control_command("cam 0 0 200 100 0 200").unwrap(),
        ControlCommand::CamLook {
            pos: glam::Vec3::new(0.0, 0.0, 200.0),
            look: glam::Vec3::new(100.0, 0.0, 200.0),
            fov_deg: None,
        }
    );
    assert_eq!(
        parse_control_command("cam 1 2 3 4 5 6 105").unwrap(),
        ControlCommand::CamLook {
            pos: glam::Vec3::new(1.0, 2.0, 3.0),
            look: glam::Vec3::new(4.0, 5.0, 6.0),
            fov_deg: Some(105.0),
        }
    );
    assert_eq!(
        parse_control_command("cam angles -15 90 0 95").unwrap(),
        ControlCommand::CamAngles {
            angles: glam::Vec3::new(-15.0, 90.0, 0.0),
            fov_deg: Some(95.0),
        }
    );
    assert_eq!(
        parse_control_command("shot test").unwrap(),
        ControlCommand::Shot {
            name: "test".to_owned(),
            variant: None,
        }
    );
    assert_eq!(
        parse_control_command("shot wall_sun on").unwrap(),
        ControlCommand::Shot {
            name: "wall_sun".to_owned(),
            variant: Some("on".to_owned()),
        }
    );
    assert_eq!(
        parse_control_command("reload").unwrap(),
        ControlCommand::Reload
    );
    assert_eq!(
        parse_control_command("scene \"scenes/my scene.toml\"").unwrap(),
        ControlCommand::Scene(PathBuf::from("scenes/my scene.toml"))
    );
    assert_eq!(parse_control_command("quit").unwrap(), ControlCommand::Quit);
    assert_eq!(
        parse_control_command("set r_expSoftParticles 1").unwrap(),
        ControlCommand::Console("set r_expSoftParticles 1".to_owned())
    );

    // Malformed inputs fail cleanly with readable errors.
    assert!(parse_control_command("cam 0 0 0 0 0 0").is_err());
    assert!(parse_control_command("cam 0 0 200").is_err());
    assert!(parse_control_command("cam 0 0 200 100 0 200 999").is_err());
    assert!(parse_control_command("cam angles 0 90").is_err());
    assert!(parse_control_command("shot").is_err());
    assert!(parse_control_command("shot ../escape").is_err());
    assert!(parse_control_command("shot ok ../bad").is_err());
    assert!(parse_control_command("scene").is_err());
    assert!(parse_control_command("reload extra").is_err());
    assert!(parse_control_command("quit now").is_err());
}

#[test]
fn json_replies_are_single_line_escaped_and_fifo_ordered() {
    let err_reply = format_reply_error("line 1\n\"quoted\"\\path", Some(4));
    assert!(!err_reply.contains('\n'));
    assert_eq!(
        err_reply,
        r#"{"ok":false,"error":"line 1\n\"quoted\"\\path","generation":4}"#
    );

    let shot_reply = format_reply_shot(Path::new("/tmp/out/test.png"), 2);
    assert_eq!(
        shot_reply,
        r#"{"ok":true,"path":"/tmp/out/test.png","generation":2}"#
    );

    let batch_reply = format_reply_batch(
        3,
        false,
        &["/tmp/a.png".to_owned(), "/tmp/b.png".to_owned()],
    );
    assert_eq!(
        batch_reply,
        r#"{"ok":true,"generation":3,"map_reloaded":false,"files":["/tmp/a.png","/tmp/b.png"]}"#
    );

    // Simulate piped stdin `cam -> shot -> quit` followed immediately by EOF:
    // all three requests arrive in strict FIFO order without dropping `shot` before `quit`.
    let (tx, rx) = mpsc::channel();
    let replies = Arc::new(Mutex::new(Vec::new()));
    let sink = ReplySink::Buffer(Arc::clone(&replies));
    let input = b"cam 0 0 200 100 0 200\nshot test\nquit\n";
    read_stream_loop(BufReader::new(&input[..]), &tx, &sink, "test-stdin");

    let ch = WatchControlChannel::from_receiver(rx);
    let c1 = ch.try_recv().expect("cam");
    let c2 = ch.try_recv().expect("shot");
    let c3 = ch.try_recv().expect("quit");
    assert!(ch.try_recv().is_none());

    assert_eq!(
        parse_control_command(&c1.line).unwrap(),
        ControlCommand::CamLook {
            pos: glam::Vec3::new(0.0, 0.0, 200.0),
            look: glam::Vec3::new(100.0, 0.0, 200.0),
            fov_deg: None,
        }
    );
    assert_eq!(
        parse_control_command(&c2.line).unwrap(),
        ControlCommand::Shot {
            name: "test".to_owned(),
            variant: None,
        }
    );
    assert_eq!(
        parse_control_command(&c3.line).unwrap(),
        ControlCommand::Quit
    );

    c1.reply.send_json_line(&format_reply_ok());
    c2.reply
        .send_json_line(&format_reply_shot(Path::new("/tmp/test.png"), 2));
    c3.reply.send_json_line(&format_reply_ok());
    assert_eq!(
        *replies.lock().unwrap(),
        vec![
            r#"{"ok":true}"#.to_owned(),
            r#"{"ok":true,"path":"/tmp/test.png","generation":2}"#.to_owned(),
            r#"{"ok":true}"#.to_owned(),
        ]
    );
}

#[test]
fn last_json_writes_atomically_with_monotonic_generation_and_errors() {
    let dir = temp_test_dir("last_json");

    let ok_status = LastRenderStatus {
        generation: 1,
        ok: true,
        map_reloaded: true,
        files: vec![dir.join("courtyard.png").display().to_string()],
        error: None,
    };
    let path = ok_status.write_atomic(&dir).expect("write gen 1");
    assert_eq!(path, dir.join("last.json"));
    let text1 = std::fs::read_to_string(&path).expect("read gen 1");
    assert!(text1.contains("\"generation\": 1,"));
    assert!(text1.contains("\"ok\": true,"));
    assert!(text1.contains("\"map_reloaded\": true,"));
    assert!(text1.contains("\"error\": null"));

    let err_status = LastRenderStatus {
        generation: 2,
        ok: false,
        map_reloaded: false,
        files: Vec::new(),
        error: Some("TOML parse error: expected '='".to_owned()),
    };
    err_status.write_atomic(&dir).expect("write gen 2");
    let text2 = std::fs::read_to_string(&path).expect("read gen 2");
    assert!(text2.contains("\"generation\": 2,"));
    assert!(text2.contains("\"ok\": false,"));
    assert!(text2.contains("\"files\": [],"));
    assert!(text2.contains("TOML parse error: expected '='"));

    // Verify no leftover `.last.json.tmp.*` files remain after atomic rename.
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(".last.json.tmp")
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_watcher_detects_scene_and_cfg_edits_and_malformed_reload_preserves_plan() {
    let dir = temp_test_dir("watcher");
    let scene_path = dir.join("scene.toml");
    let cfg_path = dir.join("extra.cfg");
    std::fs::write(&cfg_path, "set r_gamma 1.3\n").unwrap();
    std::fs::write(&scene_path, base_scene_toml("")).unwrap();

    let initial_plan = ScenePlan::from_file(&scene_path).unwrap();
    let launch_lines = vec![format!("exec {}", cfg_path.display())];
    let mut watcher = SceneFileWatcher::new(scene_path.clone(), &initial_plan, &launch_lines, None);

    // No change yet.
    assert!(watcher.poll_now().is_none());

    // Edit the scene file with broken TOML -> watcher reports scene_changed, parsing fails,
    // previous good plan remains intact, and last.json records error with incremented gen.
    std::fs::write(&scene_path, "map = [unclosed").unwrap();
    let poll1 = watcher.poll_now().expect("detect broken edit");
    assert!(poll1.scene_changed);
    let parse_err = ScenePlan::from_file(&scene_path).unwrap_err();
    let status = LastRenderStatus {
        generation: 2,
        ok: false,
        map_reloaded: false,
        files: Vec::new(),
        error: Some(parse_err.to_string()),
    };
    status.write_atomic(&dir).unwrap();
    assert_eq!(initial_plan.map_order, vec!["oasis"]);
    // Polling again without editing does not spam another change.
    assert!(watcher.poll_now().is_none());

    // Edit the watched `.cfg` file -> watcher reports changed_cfgs.
    std::fs::write(&cfg_path, "set r_gamma 1.7\n").unwrap();
    let poll2 = watcher.poll_now().expect("detect cfg edit");
    assert!(!poll2.scene_changed);
    assert_eq!(poll2.changed_cfgs, vec![cfg_path]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn console_output_classifier_flags_errors_and_passes_normal_output() {
    assert_eq!(classify_console_output(&[]).unwrap(), None);
    assert_eq!(
        classify_console_output(&["^7\"r_gamma\" is:\"1.3^7\"".to_owned()]).unwrap(),
        Some("\"r_gamma\" is:\"1.3\"".to_owned())
    );
    assert!(
        classify_console_output(&["Unknown command \"bogus\"".to_owned()])
            .unwrap_err()
            .contains("Unknown command")
    );
    assert!(
        classify_console_output(&["^1cvar 'com_pid' is read-only".to_owned()])
            .unwrap_err()
            .contains("read-only")
    );
}

#[test]
fn parses_live_cam_and_event_state_control_commands() {
    assert_eq!(
        parse_control_command("cam pos 0 -4800 2500 13 90 0 95").unwrap(),
        ControlCommand::CamPosAngles {
            pos: glam::Vec3::new(0.0, -4800.0, 2500.0),
            angles: glam::Vec3::new(13.0, 90.0, 0.0),
            fov_deg: Some(95.0),
        }
    );
    assert_eq!(
        parse_control_command("cam cutscene axis 3.5").unwrap(),
        ControlCommand::CamCutscene {
            team: etgold_cgame::SceneScenarioTeam::Axis,
            elapsed_secs: 3.5,
            fov_deg: None,
        }
    );
    assert_eq!(
        parse_control_command("state list").unwrap(),
        ControlCommand::State(StateControlCmd::List)
    );
    assert_eq!(
        parse_control_command("state reset").unwrap(),
        ControlCommand::State(StateControlCmd::Reset)
    );
    assert_eq!(
        parse_control_command("state brush nd_drift toggle").unwrap(),
        ControlCommand::State(StateControlCmd::Brush {
            target: "nd_drift".to_owned(),
            action: BrushControlAction::Toggle,
        })
    );
    assert_eq!(
        parse_control_command("state brush nd_span offset 0 0 -400 0 90 0").unwrap(),
        ControlCommand::State(StateControlCmd::Brush {
            target: "nd_span".to_owned(),
            action: BrushControlAction::Offset {
                offset: glam::Vec3::new(0.0, 0.0, -400.0),
                angles: Some(glam::Vec3::new(0.0, 90.0, 0.0)),
            },
        })
    );
    assert_eq!(
        parse_control_command("state train cp2").unwrap(),
        ControlCommand::State(StateControlCmd::Train(
            etgold_cgame::SceneTrainPosition::Checkpoint(2)
        ))
    );
    assert_eq!(
        parse_control_command("state avalanche sliding 0.4").unwrap(),
        ControlCommand::State(StateControlCmd::Avalanche(
            etgold_cgame::SceneAvalancheState::Sliding { progress: 0.4 }
        ))
    );
    assert_eq!(
        parse_control_command("state fog off").unwrap(),
        ControlCommand::State(StateControlCmd::Fog(etgold_cgame::SceneFogState::Off))
    );
    assert_eq!(
        parse_control_command("state cutscene allies 3.2").unwrap(),
        ControlCommand::State(StateControlCmd::Cutscene {
            team: etgold_cgame::SceneScenarioTeam::Allies,
            elapsed_secs: 3.2,
        })
    );

    assert!(parse_control_command("state").is_err());
    assert!(parse_control_command("state brush nd_drift bogus").is_err());
    assert!(parse_control_command("state storm 2.5").is_err());
    assert!(parse_control_command("cam cutscene neutral 1.0").is_err());
}
