use super::probe::decoded_f32_bytes;
use super::*;
use crate::audio::stream::test_pcm_wav;
use etgold_vfs::VfsConfig;

fn temp_cache_vfs(label: &str) -> (PathBuf, Vfs) {
    let dir =
        std::env::temp_dir().join(format!("etgold-audio-cache-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let base = dir.join("base");
    let home = dir.join("home");
    std::fs::create_dir_all(base.join("etmain/sound/weapons/mp40")).unwrap();
    std::fs::create_dir_all(base.join("etmain/sound/vo")).unwrap();
    std::fs::create_dir_all(home.join("etmain")).unwrap();
    std::fs::write(
        base.join("etmain/sound/weapons/mp40/mp40_fire.wav"),
        test_pcm_wav(1, 22_050, &[0i16; 2205]),
    )
    .unwrap();
    std::fs::write(
        base.join("etmain/sound/vo/news.wav"),
        test_pcm_wav(1, 22_050, &[0i16; 4410]),
    )
    .unwrap();
    let vfs = Vfs::mount(VfsConfig::new(&base, &home, "etmain")).unwrap();
    (dir, vfs)
}

#[test]
fn sound_cache_normalizes_paths_and_deduplicates_missing_entries() {
    assert_eq!(
        normalize_sound_path("/Sound\\Weapons\\MP40\\MP40_Fire.WAV "),
        "sound/weapons/mp40/mp40_fire.wav"
    );

    let mut cache = SoundCache::new();
    assert!(
        cache
            .load_or_get("sound/missing/clip.wav", None, None, None, None, None)
            .is_none()
    );
    assert!(cache.is_missing("SOUND\\MISSING\\CLIP.WAV"));
    assert_eq!(cache.missing_count(), 1);

    // Subsequent lookups with different casing/slashes remain deduplicated.
    assert!(
        cache
            .load_or_get("/SOUND/missing/clip.wav", None, None, None, None, None)
            .is_none()
    );
    assert_eq!(cache.missing_count(), 1);
}

#[test]
fn pcm_wav_loads_directly_into_audio_sample_assets_without_embedded_registry() {
    let (dir, vfs) = temp_cache_vfs("direct-pcm");
    let mut assets = Assets::<AudioSample>::default();
    let embedded = EmbeddedAssetRegistry::default();
    let mut cache = SoundCache::new();
    let rate = NonZeroU32::new(48_000).unwrap();

    let h1 = cache
        .load_or_get(
            "sound/weapons/mp40/mp40_fire.wav",
            Some(&vfs),
            Some(&mut assets),
            Some(rate),
            Some(&embedded),
            None,
        )
        .expect("PCM WAV should load directly into Assets<AudioSample>");
    let h2 = cache
        .load_or_get(
            "SOUND\\WEAPONS\\MP40\\MP40_FIRE.WAV",
            Some(&vfs),
            Some(&mut assets),
            Some(rate),
            Some(&embedded),
            None,
        )
        .expect("second lookup should hit cache");
    assert_eq!(h1.id(), h2.id());
    assert!(h1.is_strong());
    assert_eq!(assets.len(), 1);
    assert!(assets.get(h1.id()).is_some());
    assert_eq!(cache.loaded_count(), 1);
    assert_eq!(cache.pending_embedded_count(), 0);
    assert!(
        embedded
            .remove_asset(std::path::Path::new(
                "etgold_vfs/g0/sound/weapons/mp40/mp40_fire.wav"
            ))
            .is_none(),
        "PCM WAV must not insert raw bytes into EmbeddedAssetRegistry"
    );
    assert!(
        cache
            .duration_ms("sound/weapons/mp40/mp40_fire.wav")
            .is_some_and(|d| (d - 100.0).abs() < 1.0)
    );

    cache.clear_with_embedded(Some(&embedded));
    assert_eq!(cache.loaded_count(), 0);
    assert_eq!(cache.pending_embedded_count(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn streamed_wav_cache_reuses_handles_by_normalized_path_and_rate() {
    let (dir, vfs) = temp_cache_vfs("streamed-cache");
    let mut assets = Assets::<AudioSample>::default();
    let mut cache = SoundCache::new();
    let rate_48k = NonZeroU32::new(48_000).unwrap();
    let rate_44k = NonZeroU32::new(44_100).unwrap();

    let (h1, d1) = cache
        .load_streamed_with_duration(
            "sound/vo/news.wav",
            Some(&vfs),
            Some(&mut assets),
            Some(rate_48k),
        )
        .expect("first streamed load should succeed");
    let (h2, d2) = cache
        .load_streamed_with_duration(
            "SOUND\\VO\\NEWS",
            Some(&vfs),
            Some(&mut assets),
            Some(rate_48k),
        )
        .expect("cached streamed load should succeed");
    assert_eq!(h1.id(), h2.id());
    assert_eq!(d1, d2);
    assert!(d1.is_some_and(|d| (d - 200.0).abs() < 1.0));
    assert_eq!(assets.len(), 1);
    assert_eq!(cache.streamed_count(), 1);

    // Different output sample rate gets its own resampled entry.
    let (h3, _) = cache
        .load_streamed_with_duration(
            "sound/vo/news.wav",
            Some(&vfs),
            Some(&mut assets),
            Some(rate_44k),
        )
        .expect("different rate should create separate StreamedWav");
    assert_ne!(h1.id(), h3.id());
    assert_eq!(assets.len(), 2);
    assert_eq!(cache.streamed_count(), 2);

    cache.clear();
    assert_eq!(cache.streamed_count(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn menu_sound_paths_are_classified_separately_from_gameplay_audio() {
    assert!(is_menu_sound_path("sound/menu/filter.wav"));
    assert!(is_menu_sound_path("\\SOUND\\Menu\\Select.WAV"));
    assert!(is_menu_sound_path("sound/menu/cancel.wav"));
    assert!(is_menu_sound_path("sound/music/menu_server.wav"));
    assert!(is_menu_sound_path("sound/music/menu_server"));
    assert!(!is_menu_sound_path("sound/music/axis_win.wav"));
    assert!(!is_menu_sound_path("sound/misc/talk.wav"));
    assert!(!is_menu_sound_path("sound/weapons/mp40/mp40_fire.wav"));
}

#[test]
fn header_only_wav_duration_probe_never_reads_pcm_payload() {
    let pcm_samples = vec![0i16; 22_050]; // 1000 ms @ 22050 Hz mono 16-bit (44,100 bytes)
    let data_len = (pcm_samples.len() * 2) as u32;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + 16 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    // Insert an extra metadata chunk before `fmt ` to exercise chunk skipping.
    wav.extend_from_slice(b"JUNK");
    wav.extend_from_slice(&8u32.to_le_bytes());
    wav.extend_from_slice(&[0u8; 8]);
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&22_050u32.to_le_bytes());
    wav.extend_from_slice(&(22_050u32 * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    let header_end = wav.len();
    for s in pcm_samples {
        wav.extend_from_slice(&s.to_le_bytes());
    }

    // Prefix-slice parser reports full 1000 ms duration from only the header bytes.
    let prefix_dur = parse_wav_header_duration_ms(&wav[..header_end])
        .expect("header-only prefix slice should parse duration");
    assert!((prefix_dur - 1000.0).abs() < 0.5);

    // Stream reader stops right at the `data` chunk header without touching PCM bytes.
    let mut cursor = std::io::Cursor::new(&wav);
    let reader_dur =
        probe_wav_duration_ms_from_reader(&mut cursor).expect("reader probe should parse duration");
    assert!((reader_dur - 1000.0).abs() < 0.5);
    assert_eq!(cursor.position() as usize, header_end);
    assert!(cursor.position() < 128);
}

#[test]
fn background_sound_precache_populates_cache_and_durations_without_main_thread_vfs_reads() {
    let (dir, _) = temp_cache_vfs("precache-bg");
    let base = dir.join("base");
    std::fs::create_dir_all(base.join("etmain/sound/scripts")).unwrap();
    std::fs::create_dir_all(base.join("etmain/sound/maps")).unwrap();
    std::fs::write(
        base.join("etmain/sound/scripts/oasis.sounds"),
        "hq_news {\n  streaming\n  sound sound/vo/news.wav\n}\n",
    )
    .unwrap();
    let sps = concat!(
        "speakerScript {\n",
        "  speakerDef {\n",
        "    noise \"sound/weapons/mp40/mp40_fire.wav\"\n",
        "  }\n",
        "}\n",
    );
    std::fs::write(base.join("etmain/sound/maps/oasis.sps"), sps).unwrap();
    let vfs = Arc::new(Vfs::mount(VfsConfig::new(&base, dir.join("home"), "etmain")).unwrap());

    let paths = collect_map_precache_sound_paths(
        &vfs,
        "maps/oasis.bsp",
        &["hq_news".to_owned(), "sound/missing/absent.wav".to_owned()],
        None,
    );
    assert_eq!(
        paths,
        vec![
            "sound/hitsounds/hit.wav".to_owned(),
            "sound/hitsounds/hithead.wav".to_owned(),
            "sound/hitsounds/hitteam.wav".to_owned(),
            "sound/missing/absent.wav".to_owned(),
            "sound/vo/news.wav".to_owned(),
            "sound/weapons/mp40/mp40_fire.wav".to_owned(),
        ]
    );

    let prefetched = prefetch_sounds_from_vfs(&vfs, &paths);
    assert_eq!(prefetched.entries.len(), 5);
    assert_eq!(prefetched.missing, vec!["sound/missing/absent.wav"]);

    // Install before SampleRate is ready: durations + shared Arc<[u8]> are immediately warm.
    let mut cache = SoundCache::new();
    let installed = cache.install_prefetched_for_vfs(&vfs, prefetched, None, None, None, None);
    assert_eq!(installed, 5);
    assert_eq!(cache.cached_wav_bytes_count(), 5);
    assert!(cache.has_cached_wav_bytes("sound/hitsounds/hithead"));
    assert!(cache.has_cached_wav_bytes("sound/vo/news"));
    assert!(cache.is_missing("sound/missing/absent.wav"));
    assert!(
        cache
            .duration_ms("sound/vo/news")
            .is_some_and(|d| (d - 200.0).abs() < 1.0)
    );
    assert!(
        cache
            .duration_ms("sound/weapons/mp40/mp40_fire.wav")
            .is_some_and(|d| (d - 100.0).abs() < 1.0)
    );

    // First play AND streaming play succeed with `vfs = None` (zero main-thread VFS reads).
    let mut assets = Assets::<AudioSample>::default();
    let rate = NonZeroU32::new(48_000).unwrap();
    let h_fire = cache
        .load_or_get(
            "sound/weapons/mp40/mp40_fire.wav",
            None,
            Some(&mut assets),
            Some(rate),
            None,
            None,
        )
        .expect("precached PCM WAV must hit cache without VFS");
    assert!(assets.get(h_fire.id()).is_some());

    let (h_stream, dur_stream) = cache
        .load_streamed_with_duration("sound/vo/news", None, Some(&mut assets), Some(rate))
        .expect("precached streaming WAV must hit cache without VFS");
    assert!(assets.get(h_stream.id()).is_some());
    assert!(dur_stream.is_some_and(|d| (d - 200.0).abs() < 1.0));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn probe_or_load_duration_ms_caches_wav_bytes_for_subsequent_playback() {
    let (dir, vfs) = temp_cache_vfs("probe-caches-bytes");
    let mut assets = Assets::<AudioSample>::default();
    let mut cache = SoundCache::new();
    let rate = NonZeroU32::new(48_000).unwrap();

    let dur = cache
        .probe_or_load_duration_ms("sound/vo/news", Some(&vfs), None, None)
        .expect("duration probe should succeed");
    assert!((dur - 200.0).abs() < 1.0);
    assert!(cache.has_cached_wav_bytes("sound/vo/news.wav"));

    // Subsequent playback hits cached Arc<[u8]> with `vfs = None` (no second VFS read).
    let handle = cache
        .load_or_get(
            "sound/vo/news.wav",
            None,
            Some(&mut assets),
            Some(rate),
            None,
            None,
        )
        .expect("playback after duration probe must not re-read VFS");
    assert!(assets.get(handle.id()).is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sound_cache_retains_loaded_audio_across_rescoped_vfs_and_clears_on_layer_change() {
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    let (dir, _) = temp_cache_vfs("rescope-retain");
    let base = dir.join("base");
    let etmain = base.join("etmain");
    let wav_bytes = std::fs::read(etmain.join("sound/vo/news.wav")).unwrap();

    let write_pk3 = |name: &str, entries: &[(&str, &[u8])]| {
        let file = std::fs::File::create(etmain.join(name)).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for &(entry, bytes) in entries {
            writer.start_file(entry, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    };
    write_pk3(
        "pak0.pk3",
        &[
            ("maps/oasis.bsp", b"oasis"),
            ("maps/goldrush.bsp", b"goldrush"),
            ("sound/vo/news.wav", &wav_bytes),
        ],
    );
    write_pk3("custom_map.pk3", &[("maps/custom.bsp", b"custom")]);

    let vfs_base = Vfs::mount(VfsConfig::new(&base, dir.join("home"), "etmain")).unwrap();
    let mut oasis = vfs_base.rescoped();
    oasis.set_local_map_scope(Some("oasis"));
    let vfs_oasis = Arc::new(oasis);

    let mut goldrush = vfs_base.rescoped();
    goldrush.set_local_map_scope(Some("goldrush"));
    let vfs_goldrush = Arc::new(goldrush);

    let mut custom = vfs_base.rescoped();
    custom.set_local_map_scope(Some("custom"));
    let vfs_custom = Arc::new(custom);

    let mut cache = SoundCache::new();
    let mut assets = Assets::<AudioSample>::default();
    let rate = NonZeroU32::new(48_000).unwrap();

    cache.on_vfs_changed(&vfs_oasis, None);
    let h1 = cache
        .load_or_get(
            "sound/vo/news.wav",
            Some(&vfs_oasis),
            Some(&mut assets),
            Some(rate),
            None,
            None,
        )
        .expect("initial load");
    let _ = cache.load_or_get(
        "sound/absent.wav",
        Some(&vfs_oasis),
        Some(&mut assets),
        Some(rate),
        None,
        None,
    );
    assert_eq!(cache.loaded_count(), 1);
    assert_eq!(cache.missing_count(), 1);

    // Rescoped VFS with identical active layers retains loaded sound + WAV bytes while
    // clearing missing tombstones.
    cache.on_vfs_changed(&vfs_goldrush, None);
    assert_eq!(cache.loaded_count(), 1);
    assert_eq!(cache.cached_wav_bytes_count(), 1);
    assert_eq!(cache.missing_count(), 0);
    let h2 = cache
        .load_or_get(
            "sound/vo/news.wav",
            None,
            Some(&mut assets),
            Some(rate),
            None,
            None,
        )
        .expect("cached sound survives rescoped VFS without re-reading");
    assert_eq!(h1, h2);

    // Changing active layers (custom_map.pk3 activated) clears all cached sounds.
    cache.on_vfs_changed(&vfs_custom, None);
    assert_eq!(cache.loaded_count(), 0);
    assert_eq!(cache.cached_wav_bytes_count(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bundled_truck_horn_is_a_pcm_wav_used_only_when_no_pack_provides_it() {
    let bytes = bundled_sound_bytes("sound/etgold/vehicles/truck_horn.wav").expect("bundled");
    let info = parse_wav_header(bytes).expect("valid PCM wav");
    assert!(info.duration_ms() > 100.0);
    assert!(bundled_sound_bytes("sound/weapons/mp40/mp40_fire.wav").is_none());

    let (dir, vfs) = temp_cache_vfs("bundled-horn");
    assert_eq!(
        read_sound_bytes(&vfs, "sound/etgold/vehicles/truck_horn.wav").unwrap(),
        bytes
    );
    assert!(read_sound_bytes(&vfs, "sound/etgold/vehicles/missing.wav").is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn compressed_sound_decode_budget_scales_with_resampling_and_rejects_garbage() {
    // 1 s of 24 kHz stereo resampled to 48 kHz = 48 000 frames × 2 ch × 4 B.
    assert_eq!(decoded_f32_bytes(24_000, 2, Some(24_000), 48_000), 384_000);
    assert_eq!(decoded_f32_bytes(10, 1, None, 48_000), 40);
    assert_eq!(decoded_f32_bytes(u64::MAX, 8, Some(1), 48_000), u64::MAX);

    assert!(check_encoded_sound_decode_budget("sound/x.ogg", b"not audio", None).is_err());
    let wav = test_pcm_wav(1, 22_050, &[0; 2_205]);
    assert_eq!(
        check_encoded_sound_decode_budget("sound/x.wav", &wav, NonZeroU32::new(48_000)),
        Ok(())
    );
}

#[test]
fn inactive_legacy_pack_can_only_supply_the_expected_hit_sample() {
    use sha2::{Digest, Sha256};
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let (dir, vfs) = temp_cache_vfs("installed-hit");
    let legacy = dir.join("base/legacy");
    std::fs::create_dir_all(&legacy).unwrap();
    let file = std::fs::File::create(legacy.join("legacy_v1.pk3")).unwrap();
    let mut archive = zip::ZipWriter::new(file);
    let entry = LEGACY_HITS[0].0;
    let bytes = test_pcm_wav(1, 22_050, &[3; 100]);
    archive
        .start_file(entry, SimpleFileOptions::default())
        .unwrap();
    archive.write_all(&bytes).unwrap();
    archive.finish().unwrap();

    let digest = etgold_vfs::hex_lower(&Sha256::digest(&bytes));
    assert_eq!(read_installed_cue(&vfs, entry, &digest), Some(bytes));
    assert!(installed_hit_sound(&vfs, entry).is_none());
    assert_eq!(
        read_sound_bytes(&vfs, entry).unwrap(),
        bundled_sound_bytes(entry).unwrap()
    );
    assert!(vfs.read_bytes(entry).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn base_only_clients_have_distinct_pcm_hit_cues() {
    let (dir, vfs) = temp_cache_vfs("hit-cues");
    let cues = ["hit", "hithead", "hitteam"].map(|name| {
        let bytes = read_sound_bytes(&vfs, &format!("sound/hitsounds/{name}.wav")).unwrap();
        assert!(parse_wav_header(&bytes).unwrap().duration_ms() > 50.0);
        bytes
    });
    assert_ne!(cues[0], cues[1]);
    assert_ne!(cues[0], cues[2]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn installed_cue_lookup_is_cached_in_sound_cache_and_cleared_on_reset() {
    let (dir, vfs) = temp_cache_vfs("installed-cue-cache");
    let mut cache = SoundCache::new();
    let mut assets = Assets::<AudioSample>::default();
    let rate = NonZeroU32::new(48_000).unwrap();

    assert_eq!(cache.installed_cues_cached_count(), 0);
    let handle = cache.load_or_get(
        LEGACY_HITS[0].0,
        Some(&vfs),
        Some(&mut assets),
        Some(rate),
        None,
        None,
    );
    assert!(handle.is_some());
    assert_eq!(cache.installed_cues_cached_count(), 1);

    // Repeating for a second hit cue caches that cue too, while non-hit sounds don't touch it.
    let _ = cache.load_or_get(
        "sound/weapons/mp40/mp40_fire.wav",
        Some(&vfs),
        Some(&mut assets),
        Some(rate),
        None,
        None,
    );
    assert_eq!(cache.installed_cues_cached_count(), 1);

    cache.clear();
    assert_eq!(cache.installed_cues_cached_count(), 0);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn collect_weapon_script_sound_paths_extracts_and_deduplicates_weap_sounds() {
    use etgold_cgame::WeaponId;
    use etgold_cgame::weapons::{WeaponAssetOverride, WeaponAssetTable};

    let mut table = WeaponAssetTable::new();
    assert!(collect_weapon_script_sound_paths(&table).is_empty());

    table.set_override(
        WeaponId::Mp40,
        WeaponAssetOverride {
            fire_sounds: vec![
                "Sound\\Weapons\\MP40\\mp40_fire.wav".to_owned(),
                "sound/weapons/mp40/mp40_fire.wav".to_owned(),
            ],
            flash_echo_sounds: vec!["sound/weapons/mp40/mp40_far.wav".to_owned()],
            reload_sound: Some("sound/weapons/mp40/mp40_reload.wav".to_owned()),
            switch_sound: Some("sound/weapons/misc/switch.wav".to_owned()),
            ..Default::default()
        },
    );

    assert_eq!(
        collect_weapon_script_sound_paths(&table),
        vec![
            "sound/weapons/misc/switch.wav".to_owned(),
            "sound/weapons/mp40/mp40_far.wav".to_owned(),
            "sound/weapons/mp40/mp40_fire.wav".to_owned(),
            "sound/weapons/mp40/mp40_reload.wav".to_owned(),
        ]
    );
}
