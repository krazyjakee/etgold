use glam::Vec3;

use super::*;
use crate::classes::Team;

#[test]
fn decodes_server_wire_configstrings_overlay_and_smooth_capture_bar() {
    let mut hud = TerritoryHudState::new();
    hud.set_local_team(Team::Axis);
    assert!(!hud.is_active());

    // Exact wire payloads matching `etgold-server/src/territory.rs::encode_configstrings`.
    let meta = "v=1;m=0;rc=3;lc=2;at=0;lt=0;as=20;ls=10;af=-1;w=0;wh=1:40";
    let region_flags_hq_axis = REGION_FLAG_HQ_AXIS;
    let region_flags_mid = REGION_FLAG_CONTESTED
        | REGION_FLAG_FORWARD_SPAWN
        | REGION_FLAG_ATTACKABLE_AXIS
        | REGION_FLAG_ATTACKABLE_ALLIES;
    let region_flags_hq_allies = REGION_FLAG_HQ_ALLIES;
    let regions_payload = format!(
        "0,axis_hq,Axis Base,1,1,100,{region_flags_hq_axis},-3000,0,64,1000,1000,1,0,1|\
         1,bridge,River Bridge,0,1,40,{region_flags_mid},0,0,64,1000,1000,0,0,1|\
         2,allies_hq,Allies Base,2,2,100,{region_flags_hq_allies},3000,0,64,1000,1000,0,1,1"
    );
    let links_payload = "0-1,1-2";
    // Capture point A at (0, 0, 64), radius 256, 40% at t=10_000 ms, +15.0%/sec (rate10=150).
    let caps_payload = "1,0,A,0,1,40,150,10000,0,0,64,256";

    assert!(hud.apply_configstring(CS_TERRITORY_META, meta, 10_000));
    assert!(hud.apply_configstring(CS_TERRITORY_REGIONS_BASE, &regions_payload, 10_000));
    assert!(hud.apply_configstring(CS_TERRITORY_LINKS_BASE, links_payload, 10_000));
    assert!(hud.apply_configstring(CS_TERRITORY_CAPPOINTS_BASE, caps_payload, 10_000));
    assert!(!hud.apply_configstring(0, "unrelated_serverinfo", 10_000));

    assert!(hud.is_active());
    assert_eq!(hud.declared_region_count(), 3);
    assert_eq!(hud.declared_link_count(), 2);
    let overlay = hud.map_overlay();
    assert_eq!(overlay.mode, TerritoryPreset::Territory);
    assert_eq!(overlay.axis_score, 20);
    assert_eq!(overlay.allies_score, 10);
    assert_eq!(overlay.hold_team, Some(Team::Axis));
    assert_eq!(overlay.hold_progress_pct, 40);
    assert_eq!(overlay.regions.len(), 3);
    assert_eq!(overlay.regions[0].is_hq_team, Some(Team::Axis));
    assert!(overlay.regions[1].contested);
    assert!(overlay.regions[1].has_forward_spawn);
    assert_eq!(overlay.regions[2].is_hq_team, Some(Team::Allies));
    assert_eq!(
        overlay.links,
        vec![
            TerritoryLinkView { from: 0, to: 1 },
            TerritoryLinkView { from: 1, to: 2 },
        ]
    );

    // Local player standing inside Bridge point A at t = 12_000 ms (+2.0s * 15%/s = 70%).
    let bar = hud
        .active_capture_zone(Vec3::new(64.0, 0.0, 64.0), 12_000)
        .expect("player inside point A sees capture bar");
    assert_eq!(bar.region_name, "River Bridge");
    assert_eq!(bar.point_name, "A");
    assert_eq!(bar.capturing_team, Team::Axis);
    assert_eq!(bar.progress_pct, 70);
    assert!((bar.progress - 0.70).abs() < 1e-4);
    assert!(bar.contested);

    // Player outside capture radius sees no active bar.
    assert!(
        hud.active_capture_zone(Vec3::new(2000.0, 0.0, 64.0), 12_000)
            .is_none()
    );
}

#[test]
fn emits_capture_loss_cutoff_reconnect_and_victory_announcements() {
    let mut hud = TerritoryHudState::new();
    hud.set_local_team(Team::Axis);

    hud.apply_configstring(
        CS_TERRITORY_META,
        "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
        1000,
    );
    // Baseline: Axis owns Bridge, supplied.
    hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,bridge,River Bridge,1,1,100,0,0,0,64,512,512,1,0,1",
        1000,
    );
    assert!(hud.drain_announcements().is_empty());

    // Cut off from HQ (flag bit 4).
    hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,bridge,River Bridge,1,1,100,4,0,0,64,512,512,1,0,1",
        2000,
    );
    let cut_anns = hud.drain_announcements();
    assert_eq!(cut_anns.len(), 1);
    assert_eq!(
        cut_anns[0].kind,
        TerritoryAnnouncementKind::RegionCutOff {
            region_name: "River Bridge".to_owned(),
            team: Team::Axis,
        }
    );

    // Reconnected to HQ (flag 0).
    hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,bridge,River Bridge,1,1,100,0,0,0,64,512,512,1,0,1",
        3000,
    );
    let reconn_anns = hud.drain_announcements();
    assert_eq!(reconn_anns.len(), 1);
    assert_eq!(
        reconn_anns[0].kind,
        TerritoryAnnouncementKind::RegionReconnected {
            region_name: "River Bridge".to_owned(),
            team: Team::Axis,
        }
    );

    // Lost to Allies -> RegionLost for local Axis player!
    hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,bridge,River Bridge,2,2,100,0,0,0,64,512,512,0,1,1",
        4000,
    );
    let loss_anns = hud.drain_announcements();
    assert_eq!(loss_anns.len(), 1);
    assert_eq!(
        loss_anns[0].kind,
        TerritoryAnnouncementKind::RegionLost {
            region_name: "River Bridge".to_owned(),
            to_team: Team::Allies,
        }
    );

    // Recaptured by Axis -> RegionCaptured!
    hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,bridge,River Bridge,1,1,100,0,0,0,64,512,512,1,0,1",
        5000,
    );
    let cap_anns = hud.drain_announcements();
    assert_eq!(cap_anns.len(), 1);
    assert_eq!(
        cap_anns[0].kind,
        TerritoryAnnouncementKind::RegionCaptured {
            region_name: "River Bridge".to_owned(),
            by_team: Team::Axis,
        }
    );

    // Match won by Axis via meta update.
    hud.apply_configstring(
        CS_TERRITORY_META,
        "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=50;ls=10;af=-1;w=1;wh=0:0",
        6000,
    );
    let win_anns = hud.drain_announcements();
    assert_eq!(win_anns.len(), 1);
    assert_eq!(
        win_anns[0].kind,
        TerritoryAnnouncementKind::MatchWon { winner: Team::Axis }
    );
}

#[test]
fn malformed_untrusted_configstrings_never_panic_or_corrupt_state() {
    let mut hud = TerritoryHudState::new();
    assert!(hud.apply_configstring(CS_TERRITORY_META, "v=999;m=99;rc=999999", 0));
    assert!(!hud.is_active());

    let malformed_regions = concat!(
        "not_a_number|",
        "9999,bad,Name,1,1,200,0,0,0,0,0,0,0,0,0|",
        "0,,EmptyId,1,1,50,0,0,0,0,0,0,0,0,0"
    );
    assert!(hud.apply_configstring(CS_TERRITORY_REGIONS_BASE, malformed_regions, 0));
    assert!(hud.regions().is_empty());

    assert!(hud.apply_configstring(CS_TERRITORY_LINKS_BASE, "bad,1-1,999-2,abc-def", 0));
    assert!(hud.links().is_empty());

    assert!(hud.apply_configstring(
        CS_TERRITORY_CAPPOINTS_BASE,
        "bad|0,0,A,1,1,50,0,0,0,0,0,0",
        0
    ));
    assert!(hud.capture_points().is_empty());
}

#[test]
fn map_overlay_ref_borrows_state_without_cloning() {
    let mut hud = TerritoryHudState::new();
    assert!(hud.apply_configstring(
        CS_TERRITORY_META,
        "v=1;m=1;rc=2;lc=1;at=120;lt=95;as=30;ls=25;af=1;w=0;wh=2:60",
        5000,
    ));
    assert!(hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,hq_a,Axis HQ,1,1,100,1,-1000,0,0,500,500,1,0,1|\
         1,mid,Bridge,2,1,50,8,0,0,0,500,500,0,1,1",
        5000,
    ));
    assert!(hud.apply_configstring(CS_TERRITORY_LINKS_BASE, "0-1", 5000));
    assert!(hud.apply_configstring(
        CS_TERRITORY_CAPPOINTS_BASE,
        "1,0,A,2,1,50,100,5000,0,0,0,256",
        5000,
    ));

    let borrowed = hud.map_overlay_ref();
    assert_eq!(borrowed.regions.as_ptr(), hud.regions().as_ptr());
    assert_eq!(borrowed.links.as_ptr(), hud.links().as_ptr());
    assert_eq!(
        borrowed.capture_points.as_ptr(),
        hud.capture_points().as_ptr()
    );
    assert_eq!(borrowed.mode, TerritoryPreset::Frontline);
    assert_eq!(borrowed.active_front_index, Some(1));
    assert_eq!(borrowed.axis_tickets, 120);
    assert_eq!(borrowed.allies_tickets, 95);
    assert_eq!(borrowed.axis_score, 30);
    assert_eq!(borrowed.allies_score, 25);
    assert_eq!(borrowed.hold_team, Some(Team::Allies));
    assert_eq!(borrowed.hold_progress_pct, 60);

    let owned = hud.map_overlay();
    assert_eq!(borrowed, owned.as_overlay_ref());
    assert_eq!(borrowed, TerritoryMapOverlayRef::from(&owned));
    assert_eq!(borrowed, TerritoryMapOverlayRef::from(&hud));
}

#[test]
fn decodes_optional_rally_status_and_finds_region_containing_xy() {
    let mut hud = TerritoryHudState::new();
    let meta = "v=1;m=0;rc=1;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0;rl=9/12:84:0:0";
    assert!(hud.apply_configstring(CS_TERRITORY_META, meta, 1000));
    assert_eq!(
        hud.rally_status(),
        Some(FireteamRallyStatus {
            active: true,
            remaining_spawns: 9,
            max_spawns: 12,
            time_left_secs: 84,
            cooldown_secs: 0,
            enemy_blocked: false,
        })
    );
    assert!(hud.apply_configstring(
        CS_TERRITORY_REGIONS_BASE,
        "0,millford,Millford,1,1,100,0,500,-200,64,400,300,1,0,1",
        1000,
    ));
    let found = hud
        .region_containing_xy(Vec3::new(650.0, -100.0, 200.0))
        .expect("point inside XY bounds");
    assert_eq!(found.index, 0);
    assert!(
        hud.region_containing_xy(Vec3::new(2000.0, 0.0, 0.0))
            .is_none()
    );
}

#[test]
fn decodes_optional_inactive_ext_flag_and_defaults_to_active() {
    let mut hud = TerritoryHudState::new();
    hud.apply_configstring(
        CS_TERRITORY_META,
        "v=1;m=0;rc=3;lc=0;at=0;lt=0;as=0;ls=0;af=-1;w=0;wh=0:0",
        1000,
    );
    // Legacy 15-field record, explicit active (0), and inactive (1) with stray flag bits set.
    let mixed = REGION_FLAG_ATTACKABLE_AXIS | REGION_FLAG_FORWARD_SPAWN | REGION_FLAG_CUT_OFF;
    let payload = format!(
        "0,old,Old Server,0,0,0,{mixed},0,0,0,512,512,0,0,1|\
         1,live,Live Region,0,0,0,{mixed},0,0,0,512,512,0,0,1,0|\
         2,radar,Radar Hill,0,0,0,{mixed},0,0,0,512,512,0,0,1,{REGION_EXT_FLAG_INACTIVE}"
    );
    assert!(hud.apply_configstring(CS_TERRITORY_REGIONS_BASE, &payload, 1000));
    let regions = hud.regions();
    assert_eq!(regions.len(), 3);
    assert!(!regions[0].inactive && regions[0].attackable_by_axis);
    assert!(!regions[1].inactive && regions[1].has_forward_spawn);
    assert!(regions[2].inactive);
    assert!(!regions[2].attackable_by_axis && !regions[2].has_forward_spawn);
    assert!(!regions[2].cut_off);
}
