//! Engine-level server command handling (issue #53): `bcs0`/`bcs1`/`bcs2` reassembly,
//! `map_restart`, `//` comment commands and cycled-out reliable command detection.

use etgold_net::{
    BIG_INFO_STRING, ERR_BCS_OVERFLOW, ERR_CS_RANGE, ERR_RELIABLE_CYCLED_OUT,
    MAX_RELIABLE_COMMANDS, ServerCommandAction, ServerCommandFilter,
};

#[test]
fn bcs_sequence_yields_exactly_one_configstring_update() {
    let mut f = ServerCommandFilter::new();
    let actions = [
        f.process(1, r#"bcs0 0 "\sv_hostname\My Big""#),
        f.process(2, r#"bcs1 0 " Server\mapname""#),
        f.process(3, r#"bcs1 0 "\oasis\g_gametype""#),
        f.process(4, r#"bcs2 0 "\4""#),
    ];
    let updates: Vec<_> = actions
        .iter()
        .filter(|a| matches!(a, ServerCommandAction::Configstring { .. }))
        .collect();
    assert_eq!(updates.len(), 1, "{actions:?}");
    assert_eq!(
        actions[3],
        ServerCommandAction::Configstring {
            index: 0,
            value: r"\sv_hostname\My Big Server\mapname\oasis\g_gametype\4".to_owned(),
            command: r#"cs 0 "\sv_hostname\My Big Server\mapname\oasis\g_gametype\4""#.to_owned(),
        }
    );
    assert!(
        actions[..3]
            .iter()
            .all(|a| *a == ServerCommandAction::Ignore)
    );
}

#[test]
fn bcs_exceeding_big_info_string_drops() {
    let mut f = ServerCommandFilter::new();
    let chunk = "x".repeat(1000);
    assert_eq!(
        f.process(1, &format!("bcs0 0 \"{chunk}\"")),
        ServerCommandAction::Ignore
    );
    let mut last = ServerCommandAction::Ignore;
    for seq in (2..).take(BIG_INFO_STRING / chunk.len() + 1) {
        last = f.process(seq, &format!("bcs1 0 \"{chunk}\""));
        if last != ServerCommandAction::Ignore {
            break;
        }
    }
    assert_eq!(last, ServerCommandAction::Drop(ERR_BCS_OVERFLOW.to_owned()));
}

#[test]
fn cs_uses_tokenized_value_and_validates_index() {
    let mut f = ServerCommandFilter::new();
    assert_eq!(
        f.execute(r#"cs 5 "a b c""#),
        ServerCommandAction::Configstring {
            index: 5,
            value: "a b c".to_owned(),
            command: r#"cs 5 "a b c""#.to_owned(),
        }
    );
    assert_eq!(
        f.execute("cs 1024 x"),
        ServerCommandAction::Drop(ERR_CS_RANGE.to_owned())
    );
}

#[test]
fn map_restart_disconnect_comments_and_forwarding() {
    let mut f = ServerCommandFilter::new();
    assert_eq!(
        f.execute("map_restart 0"),
        ServerCommandAction::MapRestart {
            command: "map_restart 0".to_owned()
        }
    );
    assert_eq!(
        f.execute(r#"disconnect "Kicked by admin""#),
        ServerCommandAction::Disconnect(Some("Kicked by admin".to_owned()))
    );
    assert_eq!(
        f.execute("disconnect"),
        ServerCommandAction::Disconnect(None)
    );
    assert_eq!(f.execute("//auth-srv 1 2 3"), ServerCommandAction::Ignore);
    assert_eq!(f.execute("popup \"hello\""), ServerCommandAction::Ignore);
    let chat = r#"chat "^7foo: hi" 3"#;
    let action = f.execute(chat);
    assert_eq!(action.cgame_command(), Some(chat));
}

#[test]
fn cycled_out_reliable_command_is_detected() {
    let max = MAX_RELIABLE_COMMANDS as i32;
    let mut f = ServerCommandFilter::new();
    f.reset(10);
    // Already executed: ignored.
    assert_eq!(f.process(10, "print \"x\""), ServerCommandAction::Ignore);
    // Exactly at the edge of the ring is still retrievable.
    assert!(matches!(
        f.process(10 + max, "print \"x\""),
        ServerCommandAction::Forward { .. }
    ));
    // One past the ring: command `last + 1` was overwritten.
    let last = f.last_executed();
    assert_eq!(
        f.process(last + max + 1, "print \"y\""),
        ServerCommandAction::Drop(ERR_RELIABLE_CYCLED_OUT.to_owned())
    );
}
