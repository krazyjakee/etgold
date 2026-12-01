#![no_main]

use etgold_cgame::etgfx::{
    map_glob_match, parse_etgfx, EtgfxDiagnostics, EtgfxEvent, EtgfxSet, StockEffect,
    MAX_ATMOSPHERES, MAX_BINDINGS_PER_EVENT, MAX_COLOR_KEYS, MAX_EFFECTS, MAX_PARTICLES_PER_EFFECT,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);

    // 1. Single-file parse: never panics and respects every cap.
    let mut diag = EtgfxDiagnostics::new();
    let file = parse_etgfx("scripts/fuzz.etgfx", &text, &mut diag);
    assert!(file.effects.len() <= MAX_EFFECTS);
    assert!(file.atmospheres.len() <= MAX_ATMOSPHERES);
    for fx in &file.effects {
        assert!(!fx.gradient.is_empty() && fx.gradient.len() <= MAX_COLOR_KEYS);
        assert!(fx.count.min >= 1 && fx.count.min <= fx.count.max);
        assert!(fx.count.max <= MAX_PARTICLES_PER_EFFECT);
        assert!(fx.lifetime.min <= fx.lifetime.max && fx.lifetime.min.is_finite());
        assert!(fx.gravity.is_finite() && fx.drag.is_finite() && fx.spawn_radius.is_finite());
    }

    // 2. Merge: split the input into prioritized "pk3" sources so override paths get exercised.
    let mid = text.len() / 2;
    let split = (0..=mid)
        .rev()
        .find(|&i| text.is_char_boundary(i))
        .unwrap_or(0);
    let (low, high) = text.split_at(split);
    let set = EtgfxSet::from_sources([
        ("scripts/a.etgfx", low),
        ("scripts/b.etgfx", high),
        ("scripts/c.etgfx", text.as_ref()),
    ]);
    assert!(set.effects().len() <= MAX_EFFECTS);
    for event in EtgfxEvent::ALL {
        assert!(set.bindings(event).len() <= MAX_BINDINGS_PER_EVENT);
        for binding in set.matching_bindings(event, &["health", "grenade"]) {
            for name in &binding.spawns {
                assert!(set.effect(name).is_some(), "merged spawns always resolve");
            }
        }
        let _ = set.suppresses(event, &["ammo"], StockEffect::Blood);
    }

    // 3. Atmosphere lookup and the glob matcher on fuzzed map names / patterns.
    let probe: String = low.chars().take(64).collect();
    let pattern: String = high.chars().take(64).collect();
    let _ = set.atmosphere_for_map(&probe, false);
    let _ = set.atmosphere_for_map("fueldump", true);
    let _ = map_glob_match(&pattern, &probe);
});
