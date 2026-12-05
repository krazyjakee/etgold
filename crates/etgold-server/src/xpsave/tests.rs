use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use etgold_physics::bg_classes::SK_NUM_SKILLS;

use super::{
    DEFAULT_XPSAVE_EXPIRY_SECS, MAX_SKILL_XP, XpSavePersistWorker, XpSaveStore, normalize_xp_guid,
    sanitize_skill_xp, total_skill_xp,
};

fn unique_test_dir(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "etgold_xpsave_test_{tag}_{}_{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    dir
}

#[test]
fn normalize_xp_guid_filters_placeholders_and_uppercases() {
    assert_eq!(
        normalize_xp_guid(Some("  abcdef0123456789  ")),
        Some("ABCDEF0123456789".to_owned())
    );
    assert_eq!(normalize_xp_guid(None), None);
    assert_eq!(normalize_xp_guid(Some("")), None);
    assert_eq!(normalize_xp_guid(Some("abc")), None);
    assert_eq!(normalize_xp_guid(Some("unknown")), None);
    assert_eq!(normalize_xp_guid(Some("UNKNOWN")), None);
    assert_eq!(normalize_xp_guid(Some("NO_GUID")), None);
    assert_eq!(normalize_xp_guid(Some("none")), None);
    assert_eq!(normalize_xp_guid(Some("null")), None);
    assert_eq!(
        normalize_xp_guid(Some("00000000000000000000000000000000")),
        None
    );
    assert_eq!(normalize_xp_guid(Some("BAD\\GUID")), None);
    assert_eq!(normalize_xp_guid(Some("BAD GUID")), None);
}

#[test]
fn xp_expires_after_24_hours_disconnected_but_not_before() {
    let mut store = XpSaveStore::default();
    assert_eq!(store.expiry_secs(), DEFAULT_XPSAVE_EXPIRY_SECS);
    assert_eq!(DEFAULT_XPSAVE_EXPIRY_SECS, 86_400);

    let guid = "PLAYER_GUID_0001";
    let xp = [25.0, 60.0, 0.0, 0.0, 100.0, 0.0, 15.0];
    let t0 = 1_700_000_000u64;

    assert!(!store.on_connect(guid, t0));
    assert!(store.is_connected(guid));
    assert!(store.on_disconnect(guid, "MedicOne", Some(xp), t0));
    assert!(!store.is_connected(guid));

    // At 23h59m59s disconnected, XP is still valid.
    let just_before = t0 + DEFAULT_XPSAVE_EXPIRY_SECS - 1;
    assert_eq!(store.remaining_secs(guid, just_before), Some(1));
    assert_eq!(
        store.get_valid(guid, just_before).map(|r| r.skill_xp),
        Some(xp)
    );
    assert_eq!(store.purge_expired(just_before), 0);
    assert_eq!(store.len(), 1);

    // At exactly 24h disconnected, XP is expired.
    let at_expiry = t0 + DEFAULT_XPSAVE_EXPIRY_SECS;
    assert_eq!(store.remaining_secs(guid, at_expiry), Some(0));
    assert!(store.get_valid(guid, at_expiry).is_none());
    assert_eq!(store.purge_expired(at_expiry), 1);
    assert!(store.is_empty());
}

#[test]
fn connected_player_xp_never_expires_past_24_hours() {
    let mut store = XpSaveStore::default();
    let guid = "ONLINE_MARATHON_GUID";
    let xp = [50.0, 50.0, 50.0, 0.0, 0.0, 0.0, 0.0];
    let t0 = 1_700_000_000u64;

    store.on_connect(guid, t0);
    assert!(store.checkpoint_connected(guid, "Marathon", xp, t0, 0));

    // 48 hours later, player is STILL connected -> must NOT expire.
    let t_plus_48h = t0 + 2 * DEFAULT_XPSAVE_EXPIRY_SECS;
    assert_eq!(store.purge_expired(t_plus_48h), 0);
    assert_eq!(store.remaining_secs(guid, t_plus_48h), None);
    assert_eq!(
        store.get_valid(guid, t_plus_48h).map(|r| r.skill_xp),
        Some(xp)
    );

    // Once they disconnect at hour 48, their 24h timer starts from hour 48.
    assert!(store.on_disconnect(guid, "Marathon", Some(xp), t_plus_48h));
    assert!(store.get_valid(guid, t_plus_48h + 86_399).is_some());
    assert!(store.get_valid(guid, t_plus_48h + 86_400).is_none());
}

#[test]
fn on_connect_purges_expired_record_and_protects_valid_record() {
    let mut store = XpSaveStore::default();
    let t0 = 1_700_000_000u64;
    let xp = [30.0, 0.0, 0.0, 0.0, 40.0, 0.0, 0.0];

    store.upsert("EXPIRED_GUID", "OldPlayer", xp, t0);
    store.upsert("VALID_GUID", "ReturningPlayer", xp, t0);

    // Expired player reconnects after 24h -> purged on connect.
    assert!(store.on_connect("EXPIRED_GUID", t0 + 86_400));
    assert!(store.get("EXPIRED_GUID").is_none());

    // Valid player reconnects at 23h59m50s -> protected even if map download crosses 24h.
    assert!(!store.on_connect("VALID_GUID", t0 + 86_390));
    assert_eq!(
        store
            .get_valid("VALID_GUID", t0 + 86_410)
            .map(|r| r.skill_xp),
        Some(xp)
    );
}

#[test]
fn disconnecting_before_entering_game_preserves_saved_xp_and_timestamp() {
    let mut store = XpSaveStore::default();
    let t0 = 1_700_000_000u64;
    let xp = [0.0, 90.0, 0.0, 0.0, 50.0, 0.0, 0.0];

    store.upsert("DL_CANCEL_GUID", "Engi", xp, t0);
    // Reconnect 10h later, cancel download before `client_begin` (`skill_xp = None`).
    assert!(!store.on_connect("DL_CANCEL_GUID", t0 + 36_000));
    assert!(!store.on_disconnect("DL_CANCEL_GUID", "Engi", None, t0 + 36_010));

    let rec = store.get("DL_CANCEL_GUID").expect("saved XP preserved");
    assert_eq!(rec.skill_xp, xp);
    assert_eq!(rec.disconnected_at_epoch_secs, t0);
    assert!(!store.is_connected("DL_CANCEL_GUID"));
}

#[test]
fn sanitize_and_zero_xp_handling() {
    let dirty = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -12.0,
        42.5,
        MAX_SKILL_XP * 10.0,
        0.0,
    ];
    let clean = sanitize_skill_xp(dirty);
    assert_eq!(clean, [0.0, 0.0, 0.0, 0.0, 42.5, MAX_SKILL_XP, 0.0]);
    assert_eq!(total_skill_xp(&clean), 42 + MAX_SKILL_XP as i32);

    let mut store = XpSaveStore::default();
    // Brand-new zero-XP disconnect creates no entry.
    assert!(!store.on_disconnect("ZERO_GUID", "Newbie", Some([0.0; SK_NUM_SKILLS]), 100));
    assert!(store.is_empty());

    // Previously non-zero player dropping to zero removes their entry.
    store.upsert(
        "ZERO_GUID",
        "Newbie",
        [10.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        100,
    );
    assert_eq!(store.len(), 1);
    assert!(store.on_disconnect("ZERO_GUID", "Newbie", Some([0.0; SK_NUM_SKILLS]), 200));
    assert!(store.is_empty());
}

#[test]
fn lru_eviction_prefers_oldest_disconnected_record() {
    let mut store = XpSaveStore::with_capacity(DEFAULT_XPSAVE_EXPIRY_SECS, 2);
    let xp = [10.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];

    store.on_connect("ONLINE_OLDEST", 100);
    store.checkpoint_connected("ONLINE_OLDEST", "Online", xp, 100, 0);
    store.upsert("OFFLINE_OLDER", "Offline1", xp, 200);
    // Inserting a 3rd record must evict OFFLINE_OLDER instead of ONLINE_OLDEST.
    store.upsert("OFFLINE_NEWER", "Offline2", xp, 300);

    assert_eq!(store.len(), 2);
    assert!(store.get("ONLINE_OLDEST").is_some());
    assert!(store.get("OFFLINE_OLDER").is_none());
    assert!(store.get("OFFLINE_NEWER").is_some());
}

#[test]
fn atomic_disk_persistence_roundtrip_and_corruption_fallback() {
    let dir = unique_test_dir("roundtrip");
    let path = XpSaveStore::default_store_path(&dir);

    let t0 = 1_700_000_000u64;
    let xp_a = [20.0, 50.0, 90.0, 140.0, 15.5, 0.0, 10.0];
    let xp_b = [0.0, 0.0, 0.0, 0.0, 200.0, 0.0, 0.0];

    let mut store = XpSaveStore::default();
    store.upsert("GUID_AAAA", "Alpha", xp_a, t0);
    store.upsert("GUID_BBBB", "Bravo", xp_b, t0 - 90_000);
    store.save_to_path(&path).expect("save store");
    assert!(path.is_file());

    // Loading with `now = t0 + 100` keeps GUID_AAAA and prunes expired GUID_BBBB.
    let loaded = XpSaveStore::load_or_default(&path, DEFAULT_XPSAVE_EXPIRY_SECS, 1024, t0 + 100);
    assert_eq!(loaded.len(), 1);
    let rec_a = loaded.get("GUID_AAAA").expect("GUID_AAAA preserved");
    assert_eq!(rec_a.last_name, "Alpha");
    assert_eq!(rec_a.skill_xp, xp_a);
    assert_eq!(rec_a.disconnected_at_epoch_secs, t0);
    assert!(loaded.get("GUID_BBBB").is_none());

    // Background persist worker coalesces writes and produces valid files.
    let worker = XpSavePersistWorker::spawn();
    worker.enqueue(path.clone(), &loaded);
    worker.flush();
    assert!(worker.writes_completed() >= 1);
    let reloaded = XpSaveStore::load_from_path(&path, DEFAULT_XPSAVE_EXPIRY_SECS, 1024)
        .expect("reload after worker");
    assert_eq!(reloaded.len(), 1);
    assert_eq!(reloaded.get("GUID_AAAA").unwrap().skill_xp, xp_a);

    // Corrupting the file falls back cleanly to an empty store without panicking.
    let mut bytes = fs::read(&path).unwrap();
    bytes[0] ^= 0xFF;
    fs::write(&path, bytes).unwrap();
    let recovered = XpSaveStore::load_or_default(&path, DEFAULT_XPSAVE_EXPIRY_SECS, 1024, t0 + 100);
    assert!(recovered.is_empty());

    let _ = fs::remove_dir_all(&dir);
}
