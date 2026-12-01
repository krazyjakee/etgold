//! `skyParms` farbox image naming and the renderer's 3×2 sky atlas layout (ET:Legacy
//! `tr_sky.c`). The per-fragment sky math itself lives in the client's `q3_sky.wgsl`.

/// Farbox / nearbox image suffixes in ET:Legacy `ParseSkyParms` order.
pub const SKYBOX_SUFFIXES: [&str; 6] = ["rt", "bk", "lf", "ft", "up", "dn"];

/// Returns the six farbox image base paths (`<base>_rt` ... `<base>_dn`, without extension) in
/// [`SKYBOX_SUFFIXES`] order.
#[must_use]
pub fn skybox_face_paths(base: &str) -> [String; 6] {
    let base = base.trim().trim_end_matches('/');
    SKYBOX_SUFFIXES.map(|suffix| format!("{base}_{suffix}"))
}

/// Position of farbox image `image_index` inside a 3×2 atlas (`(column, row)`).
#[must_use]
pub const fn skybox_atlas_cell(image_index: usize) -> (u32, u32) {
    ((image_index % 3) as u32, (image_index / 3 % 2) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skybox_face_paths_use_et_suffix_order() {
        let paths = skybox_face_paths("textures/skies_sd/wurzburg_env/sky");
        assert_eq!(paths[0], "textures/skies_sd/wurzburg_env/sky_rt");
        assert_eq!(paths[1], "textures/skies_sd/wurzburg_env/sky_bk");
        assert_eq!(paths[4], "textures/skies_sd/wurzburg_env/sky_up");
        assert_eq!(paths[5], "textures/skies_sd/wurzburg_env/sky_dn");
    }

    #[test]
    fn skybox_atlas_places_faces_in_3x2_grid() {
        assert_eq!(skybox_atlas_cell(0), (0, 0));
        assert_eq!(skybox_atlas_cell(4), (1, 1));
        assert_eq!(skybox_atlas_cell(5), (2, 1));
    }
}
