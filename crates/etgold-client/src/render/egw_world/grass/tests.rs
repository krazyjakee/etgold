use super::mesh::{fbm_2d, normalize_splat, splat_edge_signal};
use super::*;

#[test]
fn grass_enable_respects_software_tier_and_env() {
    assert!(grass_enabled(Some(HardwareTier::High), None));
    assert!(grass_enabled(Some(HardwareTier::Low), None));
    assert!(!grass_enabled(Some(HardwareTier::Software), None));
    assert!(!grass_enabled(Some(HardwareTier::High), Some("0")));
    assert!(!grass_enabled(None, Some("off")));
}

#[test]
fn splat_normalizes_like_the_terrain_shader() {
    // Channels past the tile's material count are ignored, the rest sum to one.
    assert_eq!(
        normalize_splat([0.5, 0.5, 1.0, 1.0], 2),
        [0.5, 0.5, 0.0, 0.0]
    );
    // An empty splat shows the first terrain layer, exactly as the terrain renders it.
    assert_eq!(normalize_splat([0.0; 4], 4), [1.0, 0.0, 0.0, 0.0]);
}

#[test]
fn splat_edge_signal_peaks_at_material_transitions() {
    // Layer grows on channel B only (wherever that material sits in the splat).
    let weights = [0.0, 0.0, 1.0, 0.0];
    assert_eq!(splat_edge_signal([0.0, 0.0, 1.0, 0.0], weights), 0.0);
    assert_eq!(splat_edge_signal([1.0, 0.0, 0.0, 0.0], weights), 0.0);
    assert!((splat_edge_signal([0.5, 0.0, 0.5, 0.0], weights) - 1.0).abs() < 1e-6);
}

#[test]
fn fbm_noise_is_deterministic_and_bounded() {
    let a = fbm_2d(1.25, -3.5, 42);
    let b = fbm_2d(1.25, -3.5, 42);
    assert_eq!(a, b);
    assert!((-1.05..=1.05).contains(&a));
}
