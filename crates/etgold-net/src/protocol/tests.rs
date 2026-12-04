use super::*;

#[test]
fn protocol_profile_limits_and_native_fields() {
    for classic in [ProtocolProfile::Et260b, ProtocolProfile::EtLegacy] {
        assert_eq!(classic.entity_num_bits(), GENTITYNUM_BITS);
        assert_eq!(classic.max_gentities(), MAX_GENTITIES);
        assert_eq!(classic.entitynum_none(), ENTITYNUM_NONE);
        assert_eq!(classic.max_clients(), CLASSIC_MAX_CLIENTS);
        assert!(!classic.is_native());
        assert_eq!(classic.entity_state_fields().len(), 71);
        assert_eq!(classic.entity_state_fields()[34].bits, 10);
        assert_eq!(classic.player_state_fields()[20].bits, 10);
    }

    let native = ProtocolProfile::EtGoldNative;
    assert_eq!(native.protocol_version(), PROTOCOL_VERSION);
    assert!(!native.strip_high_ascii());
    assert_eq!(native.entity_num_bits(), NATIVE_GENTITYNUM_BITS);
    assert_eq!(native.max_gentities(), NATIVE_MAX_GENTITIES);
    assert_eq!(native.entitynum_none(), NATIVE_ENTITYNUM_NONE);
    assert_eq!(native.max_clients(), NATIVE_MAX_CLIENTS);
    assert!(native.is_native());
    assert_eq!(native.entity_state_fields()[34].bits, 13);
    assert_eq!(native.entity_state_fields()[35].bits, 13);
    assert_eq!(native.entity_state_fields()[36].bits, 13);
    assert_eq!(native.player_state_fields()[20].bits, 13);
}

#[test]
fn client_bitset_roundtrip_64_and_128_and_hostile_length() {
    // 64-client classic bitset.
    let mut bs64 = ClientBitset::new(CLASSIC_MAX_CLIENTS);
    assert_eq!(bs64.byte_len(), 8);
    assert_eq!(bs64.capacity(), 64);
    assert!(bs64.is_empty());
    bs64.set(0);
    bs64.set(31);
    bs64.set(63);
    bs64.set(64); // out of range -> ignored
    bs64.set(999);
    assert_eq!(bs64.count_ones(), 3);
    assert!(bs64.contains(0) && bs64.contains(31) && bs64.contains(63));
    assert!(!bs64.contains(64));
    bs64.clear(31);
    assert!(!bs64.contains(31));
    assert_eq!(bs64.count_ones(), 2);

    let mut w = MsgWriter::new(64);
    bs64.write_to(&mut w).unwrap();
    let bytes = w.into_bytes();
    let decoded64 = ClientBitset::read_from(&mut MsgReader::new(&bytes)).unwrap();
    assert_eq!(decoded64, bs64);

    // 128-client native bitset.
    let mut bs128 = ClientBitset::for_profile(ProtocolProfile::EtGoldNative);
    assert_eq!(bs128.byte_len(), MAX_CLIENT_BITSET_BYTES);
    assert_eq!(bs128.capacity(), 128);
    for slot in [0usize, 1, 63, 64, 95, 127] {
        bs128.set(slot);
    }
    bs128.set(128); // out of range -> ignored
    assert_eq!(bs128.count_ones(), 6);
    assert!(bs128.contains(64) && bs128.contains(127) && !bs128.contains(128));

    let mut w128 = MsgWriter::new(64);
    bs128.write_to(&mut w128).unwrap();
    let bytes128 = w128.into_bytes();
    let decoded128 = ClientBitset::read_from(&mut MsgReader::new(&bytes128)).unwrap();
    assert_eq!(decoded128, bs128);

    // Hostile oversized length must be rejected before reading payload.
    for bad_len in [MAX_CLIENT_BITSET_BYTES as u8 + 1, 100, u8::MAX] {
        let mut w_bad = MsgWriter::new(32);
        w_bad.write_byte(bad_len).unwrap();
        let raw = w_bad.into_bytes();
        let err = ClientBitset::read_from(&mut MsgReader::new(&raw));
        assert!(matches!(err, Err(NetError::Protocol(_))), "len {bad_len}");
    }
}

#[test]
fn position_precision_tiers_and_quantization() {
    assert_eq!(select_position_precision(0.0), PositionPrecision::Full);
    assert_eq!(
        select_position_precision(POSITION_FULL_DISTANCE_SQ),
        PositionPrecision::Full
    );
    assert_eq!(
        select_position_precision(POSITION_FULL_DISTANCE_SQ + 1.0),
        PositionPrecision::Medium
    );
    assert_eq!(
        select_position_precision(POSITION_MEDIUM_DISTANCE_SQ),
        PositionPrecision::Medium
    );
    assert_eq!(
        select_position_precision(POSITION_MEDIUM_DISTANCE_SQ + 16.0),
        PositionPrecision::Coarse
    );
    assert_eq!(select_position_precision(f32::NAN), PositionPrecision::Full);
    assert_eq!(
        select_position_precision(f32::INFINITY),
        PositionPrecision::Coarse
    );

    let pos = Vec3::new(101.7, -25.2, 63.9);
    assert_eq!(quantize_position(pos, PositionPrecision::Full), pos);
    assert_eq!(
        quantize_position(pos, PositionPrecision::Medium),
        Vec3::new(100.0, -24.0, 64.0)
    );
    assert_eq!(
        quantize_position(pos, PositionPrecision::Coarse),
        Vec3::new(96.0, -32.0, 64.0)
    );

    // Non-finite components and `-0.0` are sanitized safely.
    let edge = Vec3::new(-0.1, f32::NAN, f32::INFINITY);
    let q = quantize_position(edge, PositionPrecision::Medium);
    assert_eq!(q, Vec3::ZERO);
    assert!(!q.x.is_sign_negative());
}

#[test]
fn player_configstring_index_maps_classic_and_extended_native_slots() {
    assert_eq!(player_configstring_index(0), Some(CS_PLAYERS));
    assert_eq!(player_configstring_index(63), Some(CS_PLAYERS + 63));
    assert_eq!(player_configstring_index(64), Some(CS_PLAYERS_EXT));
    assert_eq!(player_configstring_index(127), Some(CS_PLAYERS_EXT + 63));
    assert_eq!(player_configstring_index(128), None);
    assert_eq!(player_configstring_index(usize::MAX), None);

    // Slots 64..128 must stay strictly above `CS_MAX = 943` and below `MAX_CONFIGSTRINGS`.
    for slot in CLASSIC_MAX_CLIENTS..NATIVE_MAX_CLIENTS {
        let idx = player_configstring_index(slot).expect("valid native slot");
        assert!(idx >= 943 && usize::from(idx) < MAX_CONFIGSTRINGS);
    }
}
