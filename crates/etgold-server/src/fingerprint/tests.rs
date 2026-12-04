use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use etgold_cvar::InfoString;

use super::signals::{find_angle_step_divisor, median_cmd_interval};
use super::*;

fn sample_userinfo(name: &str, guid: &str) -> InfoString {
    let mut info = InfoString::new();
    info.set("name", name).unwrap();
    info.set("rate", "25000").unwrap();
    info.set("cl_guid", guid).unwrap();
    info.set("etVersion", "ET Legacy v2.83.2 linux-x86_64")
        .unwrap();
    info.set("etgold", "0.1.5 1").unwrap();
    info
}

fn sample_fingerprint(
    ip_last_octet: u8,
    last_seen: u64,
    ban_exp: Option<u64>,
) -> PlayerFingerprint {
    PlayerFingerprint {
        network: NetworkSignal::new(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, ip_last_octet)),
            Some(64500),
            false,
        ),
        handshake: HandshakeSignal::from_connect(&sample_userinfo("Player", "GUID_1234"), 35, 210),
        clock_skew: Some(ClockSkewSignal {
            drift_ppm: 42.0,
            sample_count: 30,
            confidence: 0.95,
        }),
        input_signature: Some(InputSignatureSignal {
            angle_step_divisor: 18,
            divisor_confidence: 0.95,
            median_cmd_interval_ms: 8,
        }),
        identity: IdentityHints {
            et_guid: Some("GUID_1234".to_owned()),
            names: vec!["Player".to_owned()],
            auth_account: None,
        },
        last_seen_epoch_secs: last_seen,
        ban_expires_epoch_secs: ban_exp,
        evidence_clip_id: Some(7),
    }
}

#[test]
fn hmac_sha256_matches_rfc_4231_test_vectors() {
    assert_eq!(
        hmac_sha256_hex(&[0x0b; 20], b"Hi There"),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        hmac_sha256_hex(&[0xaa; 20], &[0xdd; 50]),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );
    assert_eq!(
        hmac_sha256_hex(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        ),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

#[test]
fn clock_skew_survives_client_time_sync_step_corrections() {
    let mut est = ClockSkewEstimator::default();
    let mut client_ms = 10_000_i64;
    let mut server_ms = 10_000_i64;
    est.record_sample(server_ms, client_ms);
    for i in 0..80 {
        server_ms += 2000;
        client_ms += 2002;
        if i == 40 {
            client_ms += 200;
        }
        est.record_sample(server_ms, client_ms);
    }
    let sig = est.estimate().expect("should produce stable skew estimate");
    assert!(
        (sig.drift_ppm - 1000.0).abs() <= 25.0,
        "clock skew drifted from true +1000 ppm: got {}",
        sig.drift_ppm
    );
    assert!(sig.confidence >= 0.8);
}

#[test]
fn wall_clock_packet_cadence_estimates_low_ppm_drift_under_udp_jitter() {
    let mut est = ClockSkewEstimator::default();
    let true_ppm = 35.0_f64;
    let rate_scale = 1.0 + true_ppm / 1_000_000.0;
    for k in 0..5000_u64 {
        let ideal_server_us = ((k as f64) * 20_000.0 / rate_scale).round() as i64;
        let jitter_us = ((k * 7919) % 8000) as i64;
        est.record_packet_arrival(ideal_server_us + jitter_us, 20_000);
    }
    let sig = est
        .estimate()
        .expect("90+ s wall-clock cadence should produce skew estimate");
    assert!(
        (sig.drift_ppm - 35.0).abs() <= 5.0,
        "wall-clock skew expected ~35 ppm, got {}",
        sig.drift_ppm
    );
    assert!(sig.confidence >= 0.8);
}

#[test]
fn input_signature_detects_raw_step_and_downweights_mouse_accel() {
    let mut raw_est = InputSignatureEstimator::default();
    let mut yaw = 0i32;
    for i in 0..64 {
        yaw += 12 * ((i % 5) + 1);
        raw_est.record_usercmd(i * 8, 0, yaw);
    }
    let raw_sig = raw_est.estimate().expect("raw input signature");
    assert_eq!(raw_sig.angle_step_divisor, 12);
    assert!(raw_sig.divisor_confidence >= 0.9);
    assert_eq!(raw_sig.median_cmd_interval_ms, 8);

    let mut smooth_est = InputSignatureEstimator::default();
    let mut syaw = 0i32;
    let primes = [7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47];
    for i in 0..64 {
        syaw += primes[i % primes.len()];
        smooth_est.record_usercmd((i as i32) * 8, 0, syaw);
    }
    let smooth_sig = smooth_est.estimate().expect("smoothed input signature");
    assert!(
        smooth_sig.divisor_confidence < 0.25,
        "smoothed input should have low divisor confidence, got {}",
        smooth_sig.divisor_confidence
    );
}

#[test]
fn banned_player_rejoining_with_new_ip_and_guid_is_matched_high_confidence() {
    let banned = PlayerFingerprint {
        network: NetworkSignal::new(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)),
            Some(64500),
            false,
        ),
        handshake: HandshakeSignal::from_connect(
            &sample_userinfo("Cheater", "OLD_GUID_1111"),
            35,
            210,
        ),
        clock_skew: Some(ClockSkewSignal {
            drift_ppm: 420.0,
            sample_count: 30,
            confidence: 0.95,
        }),
        input_signature: Some(InputSignatureSignal {
            angle_step_divisor: 18,
            divisor_confidence: 0.95,
            median_cmd_interval_ms: 8,
        }),
        identity: IdentityHints {
            et_guid: Some("OLD_GUID_1111".to_owned()),
            names: vec!["Cheater".to_owned()],
            auth_account: None,
        },
        last_seen_epoch_secs: 1_700_000_000,
        ban_expires_epoch_secs: Some(1_800_000_000),
        evidence_clip_id: Some(7),
    };

    let rejoined = PlayerFingerprint {
        network: NetworkSignal::new(
            IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)),
            Some(65001),
            true,
        ),
        handshake: HandshakeSignal::from_connect(
            &sample_userinfo("NewAlias", "FRESH_GUID_9999"),
            40,
            212,
        ),
        clock_skew: Some(ClockSkewSignal {
            drift_ppm: 424.0,
            sample_count: 28,
            confidence: 0.92,
        }),
        input_signature: Some(InputSignatureSignal {
            angle_step_divisor: 18,
            divisor_confidence: 0.92,
            median_cmd_interval_ms: 8,
        }),
        identity: IdentityHints {
            et_guid: Some("FRESH_GUID_9999".to_owned()),
            names: vec!["NewAlias".to_owned()],
            auth_account: None,
        },
        last_seen_epoch_secs: 1_700_005_000,
        ban_expires_epoch_secs: None,
        evidence_clip_id: None,
    };

    let matcher = FingerprintMatcher::default();
    let result = matcher.compare(&rejoined, &banned);
    assert!(result.hard_signal_agreed);
    assert_eq!(result.confidence, MatchConfidence::High);
    assert_eq!(result.action, FingerprintAction::FlagForReview);

    let sibling = PlayerFingerprint {
        network: banned.network.clone(),
        handshake: banned.handshake.clone(),
        clock_skew: Some(ClockSkewSignal {
            drift_ppm: -310.0,
            sample_count: 30,
            confidence: 0.95,
        }),
        input_signature: Some(InputSignatureSignal {
            angle_step_divisor: 7,
            divisor_confidence: 0.95,
            median_cmd_interval_ms: 16,
        }),
        identity: IdentityHints::default(),
        last_seen_epoch_secs: 1_700_005_000,
        ban_expires_epoch_secs: None,
        evidence_clip_id: None,
    };
    let sibling_res = matcher.compare(&sibling, &banned);
    assert!(!sibling_res.hard_signal_agreed);
    assert_ne!(sibling_res.confidence, MatchConfidence::High);
}

#[test]
fn shared_ban_dual_shifted_buckets_match_across_boundaries_and_hide_raw_data() {
    let mut banned = sample_fingerprint(10, 1_700_000_000, Some(1_800_000_000));
    banned.clock_skew = Some(ClockSkewSignal {
        drift_ppm: 7.4,
        sample_count: 25,
        confidence: 0.9,
    });
    banned.input_signature = Some(InputSignatureSignal {
        angle_step_divisor: 18,
        divisor_confidence: 0.9,
        median_cmd_interval_ms: 7,
    });
    banned.identity.et_guid = Some("SECRET_GUID".to_owned());

    let secret = b"community-banlist-key-v1";
    let export =
        SharedBanEntry::from_fingerprint(&banned, secret, "aimbot clip #42", 1_800_000_000);
    assert!(!export.subnet_hash.contains("203.0.113"));
    assert!(!export.handshake_hash.contains("SECRET_GUID"));

    let mut boundary_cand = sample_fingerprint(99, 1_700_001_000, None);
    boundary_cand.network =
        NetworkSignal::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 5)), None, true);
    boundary_cand.handshake.ja3_hash = "different_handshake".to_owned();
    boundary_cand.clock_skew = Some(ClockSkewSignal {
        drift_ppm: 7.6,
        sample_count: 25,
        confidence: 0.9,
    });
    boundary_cand.input_signature = Some(InputSignatureSignal {
        angle_step_divisor: 18,
        divisor_confidence: 0.9,
        median_cmd_interval_ms: 8,
    });

    assert_eq!(
        export.match_candidate(&boundary_cand, secret),
        MatchConfidence::High
    );
    assert_eq!(
        export.match_candidate(&banned, b"wrong-key"),
        MatchConfidence::None
    );

    let mut store = FingerprintStore::new(DEFAULT_RETENTION_DAYS);
    store.upsert("banned_1", banned.clone());
    let mut honest = banned;
    honest.ban_expires_epoch_secs = None;
    honest.last_seen_epoch_secs = 1_700_000_000;
    store.upsert("honest_old", honest);
    let purged = store.purge_expired(1_700_000_000 + DEFAULT_RETENTION_DAYS * SECS_PER_DAY + 1);
    assert_eq!(purged, 1);
    assert_eq!(store.len(), 1);
    assert_eq!(store.active_bans(1_750_000_000).len(), 1);
}

#[test]
fn fingerprint_store_enforces_lru_cap_preserving_active_bans() {
    let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 3);
    store.upsert(
        "ban_oldest",
        sample_fingerprint(1, 1_000, Some(9_999_999_999)),
    );
    store.upsert("unbanned_1", sample_fingerprint(2, 2_000, None));
    store.upsert("unbanned_2", sample_fingerprint(3, 3_000, None));
    assert_eq!(store.len(), 3);

    store.upsert("unbanned_3", sample_fingerprint(4, 4_000, None));
    assert_eq!(store.len(), 3);
    assert!(store.get("ban_oldest").is_some());
    assert!(store.get("unbanned_1").is_none());
    assert!(store.get("unbanned_2").is_some());
    assert!(store.get("unbanned_3").is_some());
}

#[test]
fn fingerprint_store_persists_atomically_and_handles_missing_or_corrupt_files() {
    let base = std::env::temp_dir().join(format!(
        "etgold_fp_test_{}_{}",
        std::process::id(),
        1_700_000_123_u64
    ));
    let _ = fs::remove_dir_all(&base);
    let path = FingerprintStore::default_store_path(&base);

    let empty = FingerprintStore::load_or_default(&path, DEFAULT_RETENTION_DAYS, 128);
    assert!(empty.is_empty());

    let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 128);
    let v4_fp = sample_fingerprint(10, 1_700_000_000, Some(1_800_000_000));
    let mut v6_fp = sample_fingerprint(11, 1_700_000_500, None);
    v6_fp.network = NetworkSignal::new(
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 3, 4, 5, 6)),
        None,
        true,
    );
    v6_fp.identity.auth_account = Some("acct_42".to_owned());
    store.upsert("rec_v4", v4_fp.clone());
    store.upsert("rec_v6", v6_fp.clone());

    store.save_to_path(&path).expect("save store");
    let loaded =
        FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 128).expect("reload store");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded.get("rec_v4"), Some(&v4_fp));
    assert_eq!(loaded.get("rec_v6"), Some(&v6_fp));

    let mut corrupt = fs::read(&path).unwrap();
    corrupt[10] ^= 0xFF;
    fs::write(&path, &corrupt).unwrap();
    assert!(FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 128).is_err());
    let recovered = FingerprintStore::load_or_default(&path, DEFAULT_RETENTION_DAYS, 128);
    assert!(recovered.is_empty());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn active_bans_index_stays_synced_across_upsert_ban_clear_purge_evict_and_reload() {
    let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 4);
    let now = 1_700_000_000_u64;
    let matcher = FingerprintMatcher::default();

    store.upsert("u1", sample_fingerprint(1, now, None));
    store.upsert("b1", sample_fingerprint(2, now, Some(now + 10_000)));
    assert_eq!(store.banned_index_len(), 1);
    assert_eq!(store.active_bans(now).len(), 1);

    assert!(store.set_ban("u1", Some(now + 20_000), Some(99)));
    assert_eq!(store.banned_index_len(), 2);
    assert_eq!(store.active_bans(now).len(), 2);
    assert!(store.clear_ban("u1"));
    assert_eq!(store.banned_index_len(), 1);
    assert_eq!(store.active_bans(now).len(), 1);

    store.upsert("b1", sample_fingerprint(2, now + 10, None));
    assert_eq!(store.banned_index_len(), 0);
    assert!(
        store
            .find_best_match(&sample_fingerprint(2, now + 20, None), &matcher, now)
            .is_none()
    );

    assert!(store.set_ban("b1", Some(now + 50), None));
    store.upsert("b2", sample_fingerprint(3, now + 10, Some(now + 50_000)));
    assert_eq!(store.banned_index_len(), 2);
    let purged = store.purge_expired(now + 100);
    assert_eq!(purged, 1);
    assert_eq!(store.banned_index_len(), 1);
    assert!(store.get("b1").is_none());
    let (matched_id, breakdown) = store
        .find_best_match(&sample_fingerprint(3, now + 120, None), &matcher, now + 100)
        .expect("active ban b2 should match");
    assert_eq!(matched_id, "b2");
    assert_eq!(breakdown.confidence, MatchConfidence::High);

    let base = std::env::temp_dir().join(format!(
        "etgold_fp_ban_idx_{}_{}",
        std::process::id(),
        1_700_000_456_u64
    ));
    let _ = fs::remove_dir_all(&base);
    let path = FingerprintStore::default_store_path(&base);
    store.save_to_path(&path).expect("save store");
    let reloaded =
        FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 4).expect("load store");
    assert_eq!(reloaded.banned_index_len(), 1);
    assert_eq!(reloaded.active_bans(now + 100).len(), 1);
    assert!(
        reloaded
            .find_best_match(&sample_fingerprint(3, now + 120, None), &matcher, now + 100)
            .is_some()
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn lru_eviction_heap_evicts_oldest_unbanned_then_banned_and_compacts_stale_entries() {
    let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 3);
    store.upsert("u_old", sample_fingerprint(1, 1_000, None));
    store.upsert("u_mid", sample_fingerprint(2, 1_000, None));
    store.upsert("ban_oldest", sample_fingerprint(3, 500, Some(9_999_999)));

    assert!(store.get_mut("u_old").is_some());

    store.upsert("u_new", sample_fingerprint(4, 2_000, None));
    assert_eq!(store.len(), 3);
    assert!(store.get("u_mid").is_none());
    assert!(store.get("u_old").is_some());
    assert!(store.get("ban_oldest").is_some());

    let mut all_banned = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 2);
    all_banned.upsert("b_old", sample_fingerprint(10, 1_000, Some(9_999_999)));
    all_banned.upsert("b_new", sample_fingerprint(11, 2_000, Some(9_999_999)));
    all_banned.upsert("b_newest", sample_fingerprint(12, 3_000, Some(9_999_999)));
    assert_eq!(all_banned.len(), 2);
    assert_eq!(all_banned.banned_index_len(), 2);
    assert!(all_banned.get("b_old").is_none());
    assert!(all_banned.get("b_new").is_some());
    assert!(all_banned.get("b_newest").is_some());

    for i in 0..200_u64 {
        store.upsert("u_old", sample_fingerprint(1, 2_000 + i, None));
    }
    assert!(store.lru_heap_len() <= store.len().max(16) * 4);
}

#[test]
fn input_signature_histogram_matches_reference_modulo_scan_across_small_and_large_deltas() {
    fn reference_divisor(deltas: &[u16]) -> (u16, f32) {
        let total = deltas.len() as f32;
        for candidate in (2u16..=256).rev() {
            let matching = deltas
                .iter()
                .filter(|&&d| d.is_multiple_of(candidate))
                .count() as f32;
            let fit = matching / total;
            if fit >= 0.85 {
                return (candidate, fit);
            }
        }
        (1, 0.0)
    }

    let small: Vec<u16> = (0..120).map(|i| 14 * ((i % 15) + 1) as u16).collect();
    assert_eq!(find_angle_step_divisor(&small), reference_divisor(&small));
    assert_eq!(find_angle_step_divisor(&small).0, 14);

    let mut large: Vec<u16> = (1..=100).map(|i| 15 * ((i * 5) % 520 + 1) as u16).collect();
    large.extend([300, 510, 4080, 7905]);
    assert_eq!(find_angle_step_divisor(&large), reference_divisor(&large));
    assert_eq!(find_angle_step_divisor(&large).0, 15);

    let mut with_outliers: Vec<u16> = (1..=90).map(|i| 256 * ((i % 30) + 1) as u16).collect();
    with_outliers.extend([13, 17, 19, 23, 29, 31, 37, 41, 43, 47]);
    assert_eq!(
        find_angle_step_divisor(&with_outliers),
        reference_divisor(&with_outliers)
    );
    assert_eq!(find_angle_step_divisor(&with_outliers).0, 256);

    let noisy: Vec<u16> = (0..128).map(|i| (i * 37 + 11) as u16 % 4000 + 1).collect();
    assert_eq!(find_angle_step_divisor(&noisy), reference_divisor(&noisy));
    assert_eq!(find_angle_step_divisor(&noisy).0, 1);

    assert_eq!(median_cmd_interval(&[]), 8);
    for case in [
        vec![8],
        vec![4, 12],
        vec![16, 4, 8],
        vec![12, 8, 8, 4],
        vec![250, 1, 16, 16, 8, 20, 4, 12, 8],
    ] {
        let mut sorted = case.clone();
        sorted.sort_unstable();
        assert_eq!(median_cmd_interval(&case), sorted[sorted.len() / 2]);
    }
}

#[test]
fn precomputed_candidate_hmac_and_batch_scan_match_single_entry_matching() {
    let secret = b"community-shared-ban-key";
    let now = 1_700_000_000_u64;
    let banned = sample_fingerprint(10, now, Some(now + 5_000));
    let mut possible_only = sample_fingerprint(10, now, Some(now + 5_000));
    possible_only.clock_skew = Some(ClockSkewSignal {
        drift_ppm: -500.0,
        sample_count: 30,
        confidence: 0.95,
    });
    possible_only.input_signature = Some(InputSignatureSignal {
        angle_step_divisor: 9,
        divisor_confidence: 0.95,
        median_cmd_interval_ms: 16,
    });
    let mut unrelated = sample_fingerprint(99, now, Some(now + 5_000));
    unrelated.network = NetworkSignal::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)), None, true);
    unrelated.handshake.ja3_hash = "completely_different".to_owned();
    unrelated.clock_skew = Some(ClockSkewSignal {
        drift_ppm: -800.0,
        sample_count: 30,
        confidence: 0.95,
    });
    unrelated.input_signature = Some(InputSignatureSignal {
        angle_step_divisor: 5,
        divisor_confidence: 0.95,
        median_cmd_interval_ms: 20,
    });

    let expired_high = SharedBanEntry::from_fingerprint(&banned, secret, "expired", now);
    let active_unrelated =
        SharedBanEntry::from_fingerprint(&unrelated, secret, "unrelated", now + 1000);
    let active_possible =
        SharedBanEntry::from_fingerprint(&possible_only, secret, "possible", now + 1000);
    let active_high = SharedBanEntry::from_fingerprint(&banned, secret, "high", now + 1000);

    let precomputed = PrecomputedCandidateHmac::new(&banned, secret);
    for entry in [
        &expired_high,
        &active_unrelated,
        &active_possible,
        &active_high,
    ] {
        assert_eq!(
            entry.match_precomputed(&precomputed),
            entry.match_candidate(&banned, secret)
        );
    }

    assert!(find_best_shared_ban_match(&[], &banned, secret, now).is_none());

    let list_possible = [
        expired_high.clone(),
        active_unrelated.clone(),
        active_possible.clone(),
    ];
    let (matched, conf) =
        find_best_shared_ban_match(&list_possible, &banned, secret, now).expect("possible match");
    assert_eq!(matched.reason, "possible");
    assert_eq!(conf, MatchConfidence::Possible);

    let list_high = [expired_high, active_unrelated, active_possible, active_high];
    let (matched, conf) =
        find_best_shared_ban_match(&list_high, &banned, secret, now).expect("high match");
    assert_eq!(matched.reason, "high");
    assert_eq!(conf, MatchConfidence::High);

    assert!(find_best_shared_ban_match(&list_high, &banned, b"wrong-key", now).is_none());
}

#[test]
fn persist_worker_writes_atomically_off_thread_coalesces_snapshots_and_flushes_on_drop() {
    let base = std::env::temp_dir().join(format!(
        "etgold_fp_worker_{}_{}",
        std::process::id(),
        1_700_000_789_u64
    ));
    let _ = fs::remove_dir_all(&base);
    let path = FingerprintStore::default_store_path(&base);

    let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 64);
    {
        let worker = FingerprintPersistWorker::spawn();
        for i in 1..=12_u8 {
            store.upsert(
                format!("rec_{i}"),
                sample_fingerprint(i, 1_700_000_000 + u64::from(i), None),
            );
            worker.enqueue(path.clone(), &store);
        }
        worker.flush();
        let writes = worker.completed_writes();
        assert!((1..=12).contains(&writes));

        let mid = FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 64)
            .expect("reload after flush");
        assert_eq!(mid.len(), 12);
        assert!(mid.get("rec_12").is_some());

        let final_fp = sample_fingerprint(99, 1_700_009_999, Some(1_800_000_000));
        store.upsert("rec_final", final_fp);
        worker.enqueue(path.clone(), &store);
    }

    let reloaded = FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 64)
        .expect("reload after worker drop");
    assert_eq!(reloaded.len(), 13);
    assert!(reloaded.get("rec_final").is_some());
    assert_eq!(reloaded.active_bans(1_750_000_000).len(), 1);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn staggered_eval_delay_spreads_client_slots_linearly() {
    assert_eq!(staggered_fingerprint_eval_delay(0), Duration::ZERO);
    assert_eq!(
        staggered_fingerprint_eval_delay(1),
        FINGERPRINT_EVAL_STAGGER_STEP
    );
    assert_eq!(
        staggered_fingerprint_eval_delay(63),
        Duration::from_millis(63 * 250)
    );
    assert_eq!(MAX_FINGERPRINT_EVALS_PER_TICK, 2);
}
