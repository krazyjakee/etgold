//! Reliable server command handling in the cgame: `Cmd_TokenizeString`-compatible
//! argument parsing, reassembled `bcs` configstrings and `map_restart`.

use std::sync::Arc;

use etgold_cgame::{CGameChatMessage, CGameModule, CGameRuntime, HudAlertChannel};
use etgold_net::{ServerCommandFilter, Snapshot, UserCmd};

#[test]
fn chat_tokenizes_text_and_client_number() {
    let mut rt = CGameRuntime::default();
    let out = rt
        .on_server_command(r#"chat "^7foo: hi" 3"#)
        .expect("chat handled");
    assert_eq!(
        out.chat,
        vec![CGameChatMessage {
            client_num: Some(3),
            text: "^7foo: hi".to_owned(),
            team_only: false,
            origin: None,
            location: None,
        }]
    );
    assert_eq!(out.alerts.len(), 1);
    assert_eq!(out.alerts[0].channel, HudAlertChannel::Chat);
    assert_eq!(out.alerts[0].message, "^7foo: hi");

    // Console chat without a client number, and team chat with location args.
    let out = rt
        .on_server_command("chat \"\x19console says\"")
        .expect("chat handled");
    assert_eq!(out.chat[0].client_num, None);
    assert_eq!(out.chat[0].text, "console says");

    let out = rt
        .on_server_command(r#"tchat "^5(bar): go" 7 0 0 0"#)
        .expect("tchat handled");
    assert_eq!(out.chat[0].client_num, Some(7));
    assert!(out.chat[0].team_only);
    assert_eq!(out.chat[0].text, "^5(bar): go");
}

#[test]
fn reassembled_bcs_configstring_reaches_cgame_once() {
    let mut filter = ServerCommandFilter::new();
    let mut rt = CGameRuntime::default();
    let mut forwarded = Vec::new();
    for (seq, cmd) in [
        r#"bcs0 0 "\mapname\oasis\sv_hostname""#,
        r#"bcs1 0 "\ETGold Big""#,
        r#"bcs2 0 " Server\timelimit\20""#,
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(c) = filter.process(seq as i32 + 1, cmd).cgame_command() {
            forwarded.push(c.to_owned());
        }
    }
    assert_eq!(forwarded.len(), 1);
    rt.on_server_command(&forwarded[0]).expect("cs handled");
    assert_eq!(rt.state.match_info.map_name, "oasis");
    assert_eq!(rt.state.match_info.hostname, "ETGold Big Server");
    assert_eq!(rt.state.match_info.time_limit_min, 20.0);
}

#[test]
fn map_restart_leaves_no_stale_prediction_commands() {
    let mut rt = CGameRuntime::default();
    for t in 1..=10 {
        rt.push_usercmd(UserCmd {
            server_time: t * 16,
            forward_move: 127,
            ..UserCmd::default()
        });
    }
    rt.on_snapshot(Arc::new(Snapshot {
        server_time: 160,
        message_num: 1,
        valid: true,
        ..Snapshot::default()
    }))
    .expect("snapshot accepted");
    assert_eq!(rt.prediction.current_cmd_number(), 10);

    let out = rt.on_server_command("map_restart 0").expect("map_restart");
    assert!(out.is_empty());
    assert_eq!(rt.prediction.current_cmd_number(), 0);
    assert_eq!(rt.prediction.last_replayed_count(), 0);
    assert!(rt.interpolator.snap().is_none());

    // New commands after the restart start a fresh sequence.
    assert_eq!(rt.push_usercmd(UserCmd::default()), 1);
}
