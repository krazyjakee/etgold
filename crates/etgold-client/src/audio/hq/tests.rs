use super::*;
use etgold_cgame::objectives::OidInfo;

fn listener(team: Team) -> Listener {
    Listener {
        team,
        origin: Some(Vec3::ZERO),
        spawn: false,
        first: false,
        client: 7,
    }
}

fn radio(side: Team) -> Radio {
    Radio {
        side: Some(side),
        ..Default::default()
    }
}

fn keys(radio: &Radio) -> Vec<&'static str> {
    radio.pending.iter().map(|c| c.clip.key).collect()
}

#[test]
fn every_script_entry_has_a_sorted_clip_and_a_virtual_path() {
    let script = include_str!("../../../assets/sounds/hq/lines.tsv");
    assert_eq!(BANK.len(), script.lines().count());
    assert!(BANK.windows(2).all(|pair| pair[0].key < pair[1].key));
    for (clip, line) in BANK.iter().zip(script.lines()) {
        assert_eq!(line.split_once('\t').unwrap().0, clip.key);
        assert!(clip.duration > 0);
        assert_eq!(bytes(clip.path), Some(clip.data));
    }
    assert!(bytes("sound/etgold/hq/../a_s_five.ogg").is_none());
}

#[test]
fn reports_wait_for_speech_but_warning_and_result_take_priority() {
    let mut r = radio(Team::Axis);
    r.say("order", "d_landing", Priority::Order);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective("sound/etgold/hq/x_d_landing.ogg"))
    );
    r.say("clock", "s_two", Priority::Report);
    assert_eq!(r.play(), None);
    r.say("danger", "d_roro_warn", Priority::Urgent);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective("sound/etgold/hq/x_d_roro_warn.ogg"))
    );
    r.say("result", "d_axis_win", Priority::Result);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective("sound/etgold/hq/x_d_axis_win.ogg"))
    );
    assert!(r.pending.is_empty());
}

#[test]
fn second_cipher_book_can_be_delivered_first_without_a_false_pickup() {
    let mut st = CGameState::default();
    for (idx, id) in ["cipher_book_1", "cipher_book_2"].into_iter().enumerate() {
        let oid = OidInfo::parse(&format!("\\eg_id\\{id}\\eg_hud\\pickup")).unwrap();
        st.objective_cs.oid_info.insert(idx as u8, oid);
    }
    let mut state = island::Island::default();
    let mut r = radio(Team::Allies);
    let p = listener(Team::Allies);
    for (idx, id) in [
        "oil_tank_inferno",
        "seawall_breach",
        "aa_battery_sabotage",
        "roro_hq_collapse",
        "causeway_gatehouse",
    ]
    .into_iter()
    .enumerate()
    {
        let oid = OidInfo::parse(&format!("\\eg_id\\{id}\\s\\4")).unwrap();
        st.objective_cs.oid_info.insert(2 + idx as u8, oid);
    }
    state.step(&st, &p, &mut r);
    assert!(r.pending.is_empty());
    st.objective_cs.oid_info.insert(
        1,
        OidInfo::parse(r"\eg_id\cipher_book_2\eg_hud\inactive").unwrap(),
    );
    state.step(&st, &p, &mut r);
    assert_eq!(keys(&r), ["a_d_book2_taken"]);
    st.objective_cs
        .oid_info
        .insert(1, OidInfo::parse(r"\eg_id\cipher_book_2\s\4").unwrap());
    state.step(&st, &p, &mut r);
    assert_eq!(keys(&r), ["a_d_first"]);
}

#[test]
fn station_capture_does_not_replay_on_join_and_avalanche_takes_priority() {
    let mut st = CGameState::default();
    st.match_info.map_name = "norddal".into();
    let slot = 922 - i32::from(etgold_cgame::objectives::CS_STRINGS);
    let mut n = norddal::Norddal::default();
    let mut r = radio(Team::Allies);
    let p = listener(Team::Allies);
    st.cs_strings.insert(
        slot,
        "norddal 0 0 0 0 hud 15 0 9000 7000 waiting 0 0 relay".into(),
    );
    n.step(&st, &p, &mut r);
    assert!(r.pending.is_empty());
    st.cs_strings.insert(
        slot,
        "norddal 0 0 5000 0 hud 15 90 9000 7000 carried 0 0 relay courier=7 signal=90000".into(),
    );
    n.step(&st, &p, &mut r);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective("sound/etgold/hq/a_n_slide.ogg"))
    );
}
