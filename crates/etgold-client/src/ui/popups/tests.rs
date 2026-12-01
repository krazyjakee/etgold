use super::*;
use crate::ui::state::Team;

fn ob(m: MeansOfDeath, attacker: Option<(i32, &str, Team)>) -> ObituaryInfo {
    ObituaryInfo {
        means_of_death: m,
        victim_client: 2,
        victim: "Vic".to_owned(),
        victim_team: Team::Allies,
        attacker: attacker.map(|(c, n, t)| (c, n.to_owned(), t)),
        headshot: false,
        local_client: 1,
        local_team: Team::Axis,
    }
}

#[test]
fn obituary_sentences_follow_mod_table() {
    let kill = obituary_line(&ob(MeansOfDeath::Mp40, Some((1, "Att", Team::Axis))), 0).unwrap();
    assert_eq!(kill.text, "Vic^7 was killed by ");
    assert_eq!(kill.text2, "Att^7's MP 40");
    assert_eq!(kill.icon.as_deref(), Some("gfx/hud/pm_death"));

    let tk = obituary_line(
        &ob(MeansOfDeath::Thompson, Some((3, "Mate", Team::Allies))),
        0,
    )
    .unwrap();
    assert_eq!(tk.text, "Vic^7^1 was killed by^7 ");
    assert_eq!(tk.text2, "Mate^7^1's Thompson");

    let fall = obituary_line(&ob(MeansOfDeath::Falling, None), 0).unwrap();
    assert_eq!(fall.text, "^3Vic^7 ^3rediscovered gravity.");
    let suicide = obituary_line(
        &ob(MeansOfDeath::Panzerfaust, Some((2, "Vic", Team::Allies))),
        0,
    )
    .unwrap();
    assert_eq!(suicide.text, "^3Vic^7 ^3vaporized himself.");
    assert!(obituary_line(&ob(MeansOfDeath::SwitchTeam, None), 0).is_none());
    let mut head = ob(MeansOfDeath::Luger, Some((1, "Att", Team::Axis)));
    head.headshot = true;
    assert_eq!(
        obituary_line(&head, 0).unwrap().icon.as_deref(),
        Some("gfx/hud/pm_death_crack")
    );
}

#[test]
fn weapon_icon_style_shows_killer_icon_victim() {
    let o = ob(MeansOfDeath::K43Scope, Some((1, "Att", Team::Axis)));
    let line = obituary_line(&o, POPUP_WEAPON_ICON).unwrap();
    assert_eq!(line.text, "Att^7");
    assert_eq!(
        line.weapon_icon.as_deref(),
        Some("icons/iconw_mauser_1_select")
    );
    assert_eq!(line.text2, "Vic^7");
    assert!(line.icon.is_none());
    let swapped = obituary_line(&o, POPUP_WEAPON_ICON | POPUP_SWAP_VICTIM_KILLER).unwrap();
    assert_eq!(
        (swapped.text.as_str(), swapped.text2.as_str()),
        ("Vic^7", "Att^7")
    );
    assert_eq!(
        obituary_icon(MeansOfDeath::Mp40),
        "icons/iconw_mp40_1_select"
    );
    assert_eq!(obituary_icon(MeansOfDeath::Lava), "gfx/hud/pm_lava");
    assert_eq!(obituary_icon(MeansOfDeath::Telefrag), "gfx/hud/pm_death");
}

#[test]
fn filters_drop_deaths_but_keep_cpm() {
    let o = ob(MeansOfDeath::Mp40, Some((1, "Att", Team::Axis)));
    assert!(obituary_filtered(&o, POPUP_FILTER_DEATH));
    assert!(!kind_filtered(PopupKind::Message, POPUP_FILTER_DEATH));
    assert!(kind_filtered(PopupKind::Message, POPUP_FILTER_ECHO));
    assert!(kind_filtered(PopupKind::Connect, POPUP_FILTER_CONNECT));
    // Attacker is the local player (axis = own team).
    assert!(obituary_filtered(&o, POPUP_FILTER_SELF));
    assert!(!obituary_filtered(&o, POPUP_FILTER_ENEMY));
    assert!(!obituary_filtered(&o, POPUP_FILTER_OWN_TEAM));
    let enemy = ob(MeansOfDeath::Mp40, Some((5, "Foe", Team::Allies)));
    assert!(obituary_filtered(&enemy, POPUP_FILTER_ENEMY));
    let suicide = ob(MeansOfDeath::Dynamite, Some((2, "Vic", Team::Allies)));
    assert!(obituary_filtered(&suicide, POPUP_FILTER_SUICIDE));
    assert!(!obituary_filtered(
        &ob(MeansOfDeath::Falling, None),
        POPUP_FILTER_ENEMY
    ));
}

#[test]
fn popup_stack_stays_then_fades_then_expires() {
    let t = FeedTiming {
        feed_ms: 0.0,
        stay_ms: 2000.0,
        fade_ms: 2500.0,
    };
    assert_eq!(t.alpha(0.0, 1000.0), Some(1.0));
    assert!((t.alpha(0.0, 3250.0).unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(t.alpha(0.0, 4600.0), None);

    let mut feed = Feed::default();
    feed.push("a", 0.0, &t);
    feed.push("b", 0.0, &t);
    // One item appears per update (`cg.pmTime > t`).
    assert_eq!(feed.shown().count(), 1);
    feed.update(10.0, &t);
    assert_eq!(feed.shown().count(), 2);
    feed.update(4505.0, &t);
    assert_eq!(feed.shown().count(), 1);
    feed.update(9000.0, &t);
    assert_eq!(feed.shown().count(), 0);

    let spaced = FeedTiming {
        feed_ms: 200.0,
        ..t
    };
    let mut feed = Feed::default();
    feed.push(1, 0.0, &spaced);
    feed.push(2, 50.0, &spaced);
    assert_eq!(feed.waiting_len(), 1);
    feed.update(201.0, &spaced);
    assert_eq!(feed.waiting_len(), 0);
}

#[test]
fn xp_gains_merge_by_reason() {
    let t = FeedTiming {
        feed_ms: 200.0,
        stay_ms: 1000.0,
        fade_ms: 250.0,
    };
    let gain = |p: f32, r: &str| XpGainRequest {
        skill: 0,
        points: p,
        reason: r.to_owned(),
    };
    let mut feed = Feed::default();
    add_xp_gain(&mut feed, &gain(3.0, "kill"), 0, 0.0, &t);
    add_xp_gain(&mut feed, &gain(3.0, "kill"), 0, 100.0, &t);
    let items: Vec<_> = feed.shown().collect();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].item.text(), "+6 XP kill (x2)");
    add_xp_gain(&mut feed, &gain(1.5, "revive"), 0, 150.0, &t);
    assert_eq!(feed.waiting_len(), 1);

    // No add-up keeps equal amounts, no-stack always queues, no-reason drops the text.
    let mut feed = Feed::default();
    add_xp_gain(
        &mut feed,
        &gain(3.0, "kill"),
        POPUP_XPGAIN_NO_XP_ADD_UP,
        0.0,
        &t,
    );
    add_xp_gain(
        &mut feed,
        &gain(3.0, "kill"),
        POPUP_XPGAIN_NO_XP_ADD_UP,
        1.0,
        &t,
    );
    assert_eq!(feed.shown().next().unwrap().item.text(), "+3 XP kill (x2)");
    let mut feed = Feed::default();
    add_xp_gain(
        &mut feed,
        &gain(-1.0, "tk"),
        POPUP_XPGAIN_NO_STACK | POPUP_XPGAIN_NO_REASON,
        0.0,
        &t,
    );
    add_xp_gain(
        &mut feed,
        &gain(-1.0, "tk"),
        POPUP_XPGAIN_NO_STACK | POPUP_XPGAIN_NO_REASON,
        1.0,
        &t,
    );
    assert_eq!(feed.shown().next().unwrap().item.text(), "-1 XP");
    assert_eq!(feed.waiting_len(), 1);
    // Constructing always stacks without a multiplier.
    let mut feed = Feed::default();
    add_xp_gain(
        &mut feed,
        &gain(0.5, "constructing"),
        POPUP_XPGAIN_NO_STACK,
        0.0,
        &t,
    );
    add_xp_gain(
        &mut feed,
        &gain(0.5, "constructing"),
        POPUP_XPGAIN_NO_STACK,
        1.0,
        &t,
    );
    assert_eq!(
        feed.shown().next().unwrap().item.text(),
        "+1 XP constructing"
    );
}

#[test]
fn big_popups_show_one_at_a_time_with_sound() {
    let req = |kind| BigPopupRequest {
        kind,
        text: "Promoted".to_owned(),
        icon: String::new(),
    };
    let mut lane = BigLane::default();
    assert_eq!(
        lane.push(req(BigPopupKind::Rank), 0.0),
        Some(BigPopupKind::Rank)
    );
    assert_eq!(lane.push(req(BigPopupKind::Skill), 10.0), None);
    assert_eq!(lane.update(2000.0), None);
    assert_eq!(lane.update(2600.0), Some(BigPopupKind::Skill));
    assert_eq!(lane.update(2600.0 + 7001.0), None);
    assert!(lane.current().is_none());
}
