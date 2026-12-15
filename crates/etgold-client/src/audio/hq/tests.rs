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

impl Call {
    pub(super) fn clip_key(&self) -> &str {
        self.path
            .rsplit('/')
            .next()
            .unwrap()
            .trim_end_matches(".ogg")
    }
}

fn keys(radio: &Radio) -> Vec<&str> {
    radio.pending.iter().map(Call::clip_key).collect()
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
        Some(AnnouncerCue::Objective(
            "sound/etgold/hq/x_d_landing.ogg".into()
        ))
    );
    r.say("clock", "s_two", Priority::Report);
    assert_eq!(r.play(), None);
    r.say("danger", "d_roro_warn", Priority::Urgent);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective(
            "sound/etgold/hq/x_d_roro_warn.ogg".into()
        ))
    );
    r.say("result", "d_axis_win", Priority::Result);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective(
            "sound/etgold/hq/x_d_axis_win.ogg".into()
        ))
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
    st.scenario = Some(
        etgold_bsp::scenario::Definition::parse(include_str!(
            "../../../../../maps/dublonisland/scenario.toml"
        ))
        .unwrap()
        .into(),
    );
    let mut state = stages::Stages::default();
    let mut r = radio(Team::Allies);
    r.def = st.scenario.clone();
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
    crate::bridge::mission::fixture(&mut st);
    st.local_client_num = 7;
    let mut n = escort::Escort::default();
    let mut r = radio(Team::Allies);
    r.def = st.scenario.clone();
    let p = listener(Team::Allies);
    st.apply_configstring(922, "norddal 0 0 0 0 hud 15 0 9000 7000 waiting 0 0 relay");
    n.step(&st, &p, &mut r);
    assert!(r.pending.is_empty());
    st.apply_configstring(
        922,
        "norddal 0 0 5000 0 hud 15 90 9000 7000 carried 0 0 relay courier=7 signal=90000",
    );
    n.step(&st, &p, &mut r);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective(
            "sound/etgold/hq/a_n_slide.ogg".into()
        ))
    );
}

#[test]
fn custom_clip_keeps_the_moving_objective_as_its_subject() {
    let mut st = CGameState::new();
    crate::bridge::mission::fixture(&mut st);
    st.match_info.map_name = "town".into();
    let cfg = Arc::make_mut(st.scenario.as_mut().unwrap());
    cfg.legacy = false;
    cfg.radio
        .aliases
        .insert("escort_escort".into(), "wagon".into());
    cfg.radio
        .clips
        .insert("a_wagon".into(), ("sound/town/wagon.ogg".into(), 1250));
    let wire = etgold_net::scenario::Scene::encode(
        cfg.digest,
        &[],
        "0 0 0 0 hud 15 0 88 97 waiting 0 0 relay cp=0",
    )
    .unwrap();
    st.apply_configstring(922, &wire);
    let mut r = radio(Team::Allies);
    r.def = st.scenario.clone();
    r.say("task", "escort_escort", Priority::Order);
    assert_eq!(
        r.play(),
        Some(AnnouncerCue::Objective("sound/town/wagon.ogg".into()))
    );
    let mut anchors = Vec::new();
    r.on_air().unwrap().markers(&st, |m| anchors.push(m.anchor));
    assert_eq!(anchors, [Some(2)]);
}
