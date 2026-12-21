use super::*;

#[test]
fn invalid_password_opens_the_password_prompt() {
    assert_eq!(
        classify_drop("Invalid password", "1.2.3.4:27960"),
        ConnectionDialog::Password {
            server: "1.2.3.4:27960".to_owned(),
            message: "Invalid password".to_owned(),
            input: String::new(),
        }
    );
}

#[test]
fn server_full_redirect_asks_for_confirmation() {
    assert_eq!(
        classify_drop("et://10.0.0.1:27961", "x"),
        ConnectionDialog::Redirect {
            target: "10.0.0.1:27961".to_owned()
        }
    );
}

#[test]
fn kick_ban_full_and_timeout_reasons_get_titles() {
    let title = |reason: &str| match classify_drop(reason, "x") {
        ConnectionDialog::Error { title, message } => {
            assert_eq!(message, reason.trim());
            title
        }
        other => panic!("unexpected {other:?}"),
    };
    assert_eq!(title("You have been kicked by the Admin\n"), "Kicked");
    assert_eq!(title("You are banned from this server."), "Banned");
    assert_eq!(title("Server is full."), "Server Full");
    assert_eq!(title("Server connection timed out."), "Connection Lost");
    assert_eq!(title("Lost connection to the server."), "Connection Lost");
    assert_eq!(
        title("NxAC: [UNKNOWN_CLIENT_BINARY]"),
        "Anti-Cheat Rejection"
    );
    assert_eq!(
        title(
            "Lost connection to the server.\n\n\
             Last anti-cheat notice: NxAC Server - Slot #0 Player (86BA051F) - [WALLHACK]"
        ),
        "Anti-Cheat Rejection"
    );
    assert_eq!(
        title(
            "Lost connection to the server.\n\n\
             Note: This server enforces ETPro b_anticheat, \
             which requires the mod's closed-source client binary and may refuse ETGold."
        ),
        "Connection Lost"
    );
    assert_eq!(title("Map restarted"), "Disconnected");
}

#[test]
fn connect_target_embeds_passwords_as_et_urls() {
    assert_eq!(connect_target("1.2.3.4:27960", None), "1.2.3.4:27960");
    assert_eq!(connect_target("1.2.3.4:27960", Some("  ")), "1.2.3.4:27960");
    assert_eq!(
        connect_target("1.2.3.4:27960", Some("secret")),
        "et://1.2.3.4:27960/secret"
    );
    assert_eq!(
        connect_target("et://[::1]:27960/old", Some("new")),
        "et://[::1]:27960/new"
    );
}

#[test]
fn stage_progress_advances_monotonically_to_one() {
    assert_eq!(stage_progress(None), 0.0);
    let mut prev = 0.0;
    for stage in ConnectStage::ALL {
        let p = stage_progress(Some(stage));
        assert!(p > prev && p <= 1.0);
        prev = p;
    }
    assert!((prev - 1.0).abs() < 1e-4);
}

fn sample(frames_rendered: u64, busy: bool, waiting_pipelines: u32) -> RevealSample {
    RevealSample {
        frames_rendered,
        busy,
        waiting_pipelines,
    }
}

#[test]
fn loading_backdrop_stays_opaque_on_first_finalizing_frame() {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 720.0));
    let state = ConnectionUiState {
        stage: Some(ConnectStage::WarmingPipelines),
        ..Default::default()
    };
    let draws_opaque_backdrop = |view: &LoadingView| {
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            render_connecting_screen(ui.ctx(), &state, None, view);
        });
        output.textures_delta.clear();
        output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Rect(rect)
                if rect.rect == screen && rect.fill == egui::Color32::BLACK)
        })
    };

    let connecting = LoadingView::connecting(&state, None);
    draws_opaque_backdrop(&connecting); // Initial egui sizing pass.
    assert!(draws_opaque_backdrop(&connecting));
    let mut curtain = MapRevealCurtain::default();
    curtain.begin(1.0, 10);
    assert!(draws_opaque_backdrop(&LoadingView::curtain(
        &state, &curtain
    )));
}

#[test]
fn reveal_curtain_holds_while_compiling_then_fades_into_the_world() {
    let mut curtain = MapRevealCurtain::default();
    assert!(!curtain.is_visible());
    curtain.begin(10.0, 100);
    assert!(curtain.is_visible() && curtain.opacity() == 1.0);

    // Newly activated cameras queue pipelines: stays opaque, progress tracks compilation.
    curtain.update(10.1, sample(101, true, 40));
    curtain.update(10.2, sample(102, true, 10));
    assert!(!curtain.is_fading() && curtain.opacity() == 1.0);
    let mid = curtain.progress();
    assert!(mid > 0.0 && mid < 0.85);

    // One idle frame between batches does not lift the curtain.
    curtain.update(10.25, sample(103, false, 0));
    curtain.update(10.3, sample(104, true, 5));
    assert!(!curtain.is_fading());
    assert!(curtain.progress() >= mid, "progress never moves backwards");

    // A sustained idle streak (frames and wall time) settles the world.
    let mut frame = 104;
    let mut now = 10.3;
    while !curtain.is_fading() {
        frame += 1;
        now += 0.03;
        curtain.update(now, sample(frame, false, 0));
        assert!(now < 11.5, "curtain never settled");
    }
    assert!(now - 10.3 >= REVEAL_SETTLE_SECS);
    assert!((curtain.progress() - 1.0).abs() < 1e-6);

    curtain.update(now + REVEAL_FADE_SECS * 0.5, sample(frame + 1, false, 0));
    assert!(curtain.opacity() > 0.0 && curtain.opacity() < 1.0);
    curtain.update(now + REVEAL_FADE_SECS + 0.01, sample(frame + 2, false, 0));
    assert!(!curtain.is_visible() && curtain.opacity() == 0.0);
}

#[test]
fn reveal_curtain_gives_up_after_the_hold_cap() {
    let mut curtain = MapRevealCurtain::default();
    curtain.begin(0.0, 1);
    curtain.update(1.0, sample(2, true, 3));
    assert!(!curtain.is_fading());
    curtain.update(REVEAL_MAX_HOLD_SECS + 0.01, sample(3, true, 3));
    assert!(curtain.is_fading());
}

#[test]
fn reveal_curtain_ignores_idle_time_without_rendered_frames() {
    let mut curtain = MapRevealCurtain::default();
    curtain.begin(0.0, 50);
    // Render world stalled (no new frames): idle wall time alone must not settle.
    curtain.update(2.0, sample(50, false, 0));
    curtain.update(4.0, sample(50, false, 0));
    assert!(!curtain.is_fading());
}

#[test]
fn pure_status_line_matches_ui_loadpanel() {
    assert_eq!(pure_status_text(Some(true)), Some("Pure Server"));
    assert_eq!(pure_status_text(Some(false)), Some("Unpure Server"));
    assert_eq!(pure_status_text(None), None);
    let state = ConnectionUiState::default();
    assert!(state.motd.is_empty() && state.pure.is_none());
}

#[test]
fn loading_tracks_completed_work_between_download_and_warmup() {
    use MapLoadStep::*;
    let mut state = ConnectionUiState {
        stage: Some(ConnectStage::Loading),
        ..Default::default()
    };
    let mut previous = stage_progress(Some(ConnectStage::Downloading));
    let end = stage_progress(Some(ConnectStage::WarmingPipelines));
    for step in [
        Reading,
        Terrain,
        Materials,
        Geometry,
        Textures,
        Scenery {
            done: 0,
            total: 222,
        },
        Scenery {
            done: 111,
            total: 222,
        },
        Scenery {
            done: 222,
            total: 222,
        },
        Upload {
            bytes: 32,
            total: 64,
        },
        Assembling,
    ] {
        let view = LoadingView::connecting(&state, Some(step));
        assert!(view.progress >= previous && view.progress < end);
        assert_eq!(view.map_step, Some(step));
        previous = view.progress;
    }
    assert!(map_step_progress(Upload { bytes: 0, total: 0 }).is_finite());
    state.stage = Some(ConnectStage::WarmingPipelines);
    let warmup = LoadingView::connecting(&state, Some(Assembling));
    assert_eq!(warmup.map_step, None);
    assert_eq!(warmup.progress, end);
}
