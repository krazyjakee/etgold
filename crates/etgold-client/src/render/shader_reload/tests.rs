#[cfg(feature = "dev-hot-reload")]
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use bevy::asset::uuid_handle;
use bevy::shader::Source;

use super::*;

struct TestTempDir {
    path: PathBuf,
}

impl TestTempDir {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "etgold-shader-reload-{label}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temp shader dir");
        Self { path }
    }

    fn write(&self, file_name: &str, contents: &str) {
        std::fs::write(self.path.join(file_name), contents).expect("write temp shader");
    }

    fn remove(&self, file_name: &str) {
        let _ = std::fs::remove_file(self.path.join(file_name));
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

const TEST_HANDLE_A: Handle<Shader> = uuid_handle!("e7601d00-93a1-4b22-8f64-000000009901");
const TEST_HANDLE_B: Handle<Shader> = uuid_handle!("e7601d00-93a1-4b22-8f64-000000009902");

const ENHANCED_V1: &str = "struct Q3EnhancedUniform {\n    v1: f32,\n}\n\n\
                           struct Q3FogVolume {\n    a: f32,\n}\n\n\
                           struct Q3StageExt {\n    a: f32,\n}\n\n\
                           struct Q3StageLayer {\n    a: f32,\n}\n\n\
                           struct Q3EnhancedBindings {\n    a: f32,\n}\n";
const FOLIAGE_V1: &str = "//#Q3_MATERIAL_STRUCTS\nfn sway_v1() {}\n";

fn minimal_q3_enhanced(tag: &str) -> String {
    format!(
        "struct Q3EnhancedUniform {{\n    {tag}: f32,\n}}\n\n\
         struct Q3FogVolume {{\n    a: f32,\n}}\n\n\
         struct Q3StageExt {{\n    a: f32,\n}}\n\n\
         struct Q3StageLayer {{\n    a: f32,\n}}\n\n\
         struct Q3EnhancedBindings {{\n    a: f32,\n}}\n"
    )
}

fn minimal_foliage_body(tag: &str) -> String {
    format!("//#Q3_MATERIAL_STRUCTS\nfn sway_{tag}() {{}}\n")
}

#[test]
fn all_disk_wgsl_files_are_listed_in_all_client_shader_files() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/shaders");
    let mut disk_files: Vec<String> = std::fs::read_dir(&dir)
        .expect("read assets/shaders directory")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("wgsl") {
                return None;
            }
            Some(path.file_name()?.to_string_lossy().into_owned())
        })
        .collect();
    disk_files.sort();

    let mut expected: Vec<String> = ALL_CLIENT_SHADER_FILES
        .iter()
        .map(|&name| name.to_string())
        .collect();
    expected.sort();

    assert_eq!(disk_files, expected);
    assert_eq!(disk_files.len(), ALL_CLIENT_SHADER_FILES.len());
}

#[test]
fn all_client_shaders_register_cleanly_with_embedded_sources() {
    let mut app = App::new();
    app.init_resource::<Assets<Shader>>();

    crate::render::register_core_render_shaders(&mut app);
    crate::render::sky::register_sky_ocean_shader(&mut app);
    crate::render::vehicles::register_boat_wake_shader(&mut app);
    crate::render::characters::register_mdm_skinned_shader(&mut app);
    crate::render::egw_world::terrain_material::register_egw_terrain_shader(&mut app);
    crate::render::egw_world::impostor::register_egw_impostor_shader(&mut app);
    crate::render::egw_world::grass::register_egw_grass_shader(&mut app);
    crate::render::sun_effects::register_sun_effects_shader(&mut app);
    crate::render::night::register_night_lighting_shader(&mut app);
    crate::render::visual_lab::crt::register_crt_monitor_shader(&mut app);
    crate::render::visual_lab::underwater::register_underwater_ripple_shader(&mut app);
    crate::render::visual_lab::contact_shadows::register_contact_shadows_shader(&mut app);
    crate::render::visual_lab::thermal_shimmer::register_thermal_shimmer_shader(&mut app);
    crate::vfx::soft_particles::register_soft_particle_depth_shader(&mut app);
    crate::vfx::sorted_smoke::register_sorted_smoke_shader(&mut app);
    crate::ui::overlays::register_scope_reticle_shader(&mut app);
    crate::ui::menu_backdrop::register_et_clouds_shader(&mut app);
    crate::ui::crosshair::register_crosshair_shader(&mut app);

    let shaders = app.world().resource::<Assets<Shader>>();
    let wesl_handles = [
        &crate::render::material::Q3_ENHANCED_SHADER_HANDLE,
        &crate::render::material::Q3_PREPASS_SHADER_HANDLE,
        &crate::render::visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE,
        &crate::render::sky::Q3_SKY_SHADER_HANDLE,
        &crate::render::sky::SKY_OCEAN_SHADER_HANDLE,
        &crate::render::light_beams::LIGHT_BEAM_SHADER_HANDLE,
        &crate::render::splash::WATER_SPLASH_SHADER_HANDLE,
        &crate::render::vehicles::BOAT_WAKE_SHADER_HANDLE,
        &crate::render::characters::MDM_SKINNED_SHADER_HANDLE,
        &crate::render::egw_world::terrain_material::EGW_TERRAIN_SHADER_HANDLE,
        &crate::render::egw_world::impostor::EGW_IMPOSTOR_SHADER_HANDLE,
        &crate::render::sun_effects::SUN_EFFECTS_SHADER_HANDLE,
        &crate::render::night::NIGHT_LIGHTING_SHADER_HANDLE,
        &crate::render::visual_lab::crt::CRT_MONITOR_SHADER_HANDLE,
        &crate::render::visual_lab::underwater::UNDERWATER_RIPPLE_SHADER_HANDLE,
        &crate::render::visual_lab::contact_shadows::CONTACT_SHADOWS_SHADER_HANDLE,
        &crate::render::visual_lab::thermal_shimmer::THERMAL_SHIMMER_SHADER_HANDLE,
        &crate::vfx::soft_particles::SOFT_PARTICLE_DEPTH_SHADER_HANDLE,
        &crate::vfx::sorted_smoke::SORTED_SMOKE_SHADER_HANDLE,
    ];
    for handle in wesl_handles {
        let shader = shaders.get(handle).expect("WESL shader registered");
        assert!(matches!(shader.source, Source::Wesl(_)));
        assert!(!shader.source.as_str().trim().is_empty());
    }

    let wgsl_handles = [
        &crate::ui::overlays::SCOPE_RETICLE_SHADER_HANDLE,
        &crate::ui::menu_backdrop::ET_CLOUDS_SHADER_HANDLE,
        &crate::ui::crosshair::CROSSHAIR_SHADER_HANDLE,
    ];
    for handle in wgsl_handles {
        let shader = shaders.get(handle).expect("WGSL shader registered");
        assert!(matches!(shader.source, Source::Wgsl(_)));
        assert!(!shader.source.as_str().trim().is_empty());
    }

    // The body shader must receive the shared functions even without dev hot reload.
    let body = shaders
        .get(&crate::render::characters::MDM_SKINNED_SHADER_HANDLE)
        .expect("composed character shader");
    let source = body.source.as_str();
    assert!(!source.contains("//#CHARACTER_SHADING"));
    for function in [
        "q3_character_ndl",
        "q3_aerial_perspective",
        "q3_global_fog_alpha",
    ] {
        assert!(source.contains(&format!("fn {function}(")));
    }

    // Verify q3_foliage_sway.wgsl and q3_prepass.wgsl have spliced Q3Enhanced material structs
    // and no raw marker.
    for handle in [
        &crate::render::visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE,
        &crate::render::material::Q3_PREPASS_SHADER_HANDLE,
    ] {
        let shader = shaders.get(handle).expect("composed shader registered");
        assert!(
            shader
                .source
                .as_str()
                .contains("struct Q3EnhancedUniform {")
        );
        assert!(!shader.source.as_str().contains("//#Q3_MATERIAL_STRUCTS"));
    }

    #[cfg(feature = "dev-hot-reload")]
    {
        let registry = app.world().resource::<ShaderReloadRegistry>();
        let watched = registry.watched_file_names();
        let expected: HashSet<&'static str> = ALL_CLIENT_SHADER_FILES.into_iter().collect();
        assert_eq!(watched, expected);
    }

    #[cfg(not(feature = "dev-hot-reload"))]
    {
        assert!(!app.world().contains_resource::<ShaderReloadRegistry>());
    }
}

#[test]
fn hot_reload_detects_edits_and_ignores_unchanged_files() {
    let dir = TestTempDir::new("direct");
    let initial = "fn frag_v1() -> vec4<f32> { return vec4<f32>(1.0); }";
    dir.write("q3_sky.wgsl", initial);

    let mut shaders = Assets::<Shader>::default();
    let _ = shaders.insert(
        &TEST_HANDLE_A,
        build_shader(
            ShaderKind::Wesl,
            initial,
            "embedded://etgold_client/q3_sky.wesl",
        ),
    );

    let mut registry = ShaderReloadRegistry::default();
    registry.register_direct(
        TEST_HANDLE_A,
        "q3_sky.wgsl",
        "embedded://etgold_client/q3_sky.wesl",
        ShaderKind::Wesl,
        initial,
    );
    let feedback = ShaderReloadFeedback::default();

    // Identical content on disk does not trigger a reload.
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
    assert!(!feedback.is_pending(TEST_HANDLE_A.id()));

    // Editing the file updates Assets<Shader> under the exact same stable UUID handle.
    let edited = "fn frag_v2() -> vec4<f32> { return vec4<f32>(0.5); }";
    dir.write("q3_sky.wgsl", edited);
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    assert!(feedback.is_pending(TEST_HANDLE_A.id()));
    assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), edited);

    // Polling again without further edits is a no-op.
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
}

#[test]
fn hot_reload_ignores_empty_whitespace_and_missing_files_without_panicking() {
    let dir = TestTempDir::new("guards");
    let initial = "fn ok() -> f32 { return 1.0; }";

    let mut shaders = Assets::<Shader>::default();
    let _ = shaders.insert(
        &TEST_HANDLE_A,
        build_shader(
            ShaderKind::Wgsl,
            initial,
            "embedded://etgold_client/crosshair.wgsl",
        ),
    );

    let mut registry = ShaderReloadRegistry::default();
    registry.register_direct(
        TEST_HANDLE_A,
        "crosshair.wgsl",
        "embedded://etgold_client/crosshair.wgsl",
        ShaderKind::Wgsl,
        initial,
    );
    let feedback = ShaderReloadFeedback::default();

    // Missing file on disk keeps embedded shader.
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
    assert_eq!(
        shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
        initial
    );

    // Empty file (mid-save truncation) is ignored and keeps previous shader.
    dir.write("crosshair.wgsl", "");
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
    assert_eq!(
        shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
        initial
    );

    // Whitespace-only file is also ignored.
    dir.write("crosshair.wgsl", "   \n\t  \n");
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
    assert_eq!(
        shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
        initial
    );

    // Deleting and recreating with valid source reloads cleanly.
    dir.remove("crosshair.wgsl");
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);

    let recovered = "fn ok_v2() -> f32 { return 2.0; }";
    dir.write("crosshair.wgsl", recovered);
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    assert_eq!(
        shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(),
        recovered
    );
}

#[test]
fn hot_reload_recomposes_foliage_sway_when_either_file_changes() {
    let dir = TestTempDir::new("foliage");
    dir.write("q3_enhanced.wgsl", ENHANCED_V1);
    dir.write("q3_foliage_sway.wgsl", FOLIAGE_V1);

    let mut shaders = Assets::<Shader>::default();
    let initial_sway =
        crate::render::visual_lab::foliage_sway_shader_source_with_body(FOLIAGE_V1, ENHANCED_V1)
            .expect("compose initial sway");
    let _ = shaders.insert(
        &TEST_HANDLE_A,
        build_shader(
            ShaderKind::Wesl,
            ENHANCED_V1,
            "embedded://etgold_client/q3_enhanced.wesl",
        ),
    );
    let _ = shaders.insert(
        &TEST_HANDLE_B,
        build_shader(
            ShaderKind::Wesl,
            initial_sway,
            "embedded://etgold_client/q3_foliage_sway.wesl",
        ),
    );

    let mut registry = ShaderReloadRegistry::default();
    registry.register_direct(
        TEST_HANDLE_A,
        "q3_enhanced.wgsl",
        "embedded://etgold_client/q3_enhanced.wesl",
        ShaderKind::Wesl,
        ENHANCED_V1,
    );
    registry.register_composed(
        TEST_HANDLE_B,
        ComposedShaderSpec {
            primary_file_name: "q3_foliage_sway.wgsl",
            dependency_file_name: "q3_enhanced.wgsl",
            embedded_path: "embedded://etgold_client/q3_foliage_sway.wesl",
            kind: ShaderKind::Wesl,
            embedded_primary: FOLIAGE_V1,
            embedded_dependency: ENHANCED_V1,
            compose: crate::render::visual_lab::foliage_sway_shader_source_with_body,
        },
    );
    let watched = registry.watched_file_names();
    assert!(watched.contains("q3_enhanced.wgsl"));
    assert!(watched.contains("q3_foliage_sway.wgsl"));
    let feedback = ShaderReloadFeedback::default();

    // Editing q3_foliage_sway.wgsl updates only foliage sway with spliced structs intact.
    dir.write("q3_foliage_sway.wgsl", &minimal_foliage_body("v2"));
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    let sway_src = shaders.get(&TEST_HANDLE_B).unwrap().source.as_str();
    assert!(sway_src.contains("fn sway_v2()"));
    assert!(sway_src.contains("v1: f32"));

    // Editing q3_enhanced.wgsl updates BOTH q3_enhanced and re-composes q3_foliage_sway.
    dir.write("q3_enhanced.wgsl", &minimal_q3_enhanced("v2"));
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 2);
    let sway_src = shaders.get(&TEST_HANDLE_B).unwrap().source.as_str();
    assert!(sway_src.contains("fn sway_v2()"));
    assert!(sway_src.contains("v2: f32"));
    assert!(!sway_src.contains("//#Q3_MATERIAL_STRUCTS"));

    // Removing the required structs keeps the previous valid foliage sway shader intact.
    let sway_before_break = sway_src.to_string();
    dir.write("q3_enhanced.wgsl", "fn broken_without_structs() {}");
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    assert_eq!(
        shaders.get(&TEST_HANDLE_B).unwrap().source.as_str(),
        sway_before_break
    );
}

#[test]
fn hot_reload_rolls_back_on_compile_error_and_advances_on_success() {
    let dir = TestTempDir::new("rollback");
    let v0 = "fn v0() {}";
    dir.write("q3_sky.wgsl", v0);

    let mut shaders = Assets::<Shader>::default();
    let _ = shaders.insert(
        &TEST_HANDLE_A,
        build_shader(ShaderKind::Wesl, v0, "embedded://etgold_client/q3_sky.wesl"),
    );

    let mut registry = ShaderReloadRegistry::default();
    registry.register_direct(
        TEST_HANDLE_A,
        "q3_sky.wgsl",
        "embedded://etgold_client/q3_sky.wesl",
        ShaderKind::Wesl,
        v0,
    );
    let feedback = ShaderReloadFeedback::default();

    // Edit #1 succeeds and advances last_good_source to v1.
    let v1 = "fn v1() {}";
    dir.write("q3_sky.wgsl", v1);
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    feedback.record_succeeded(TEST_HANDLE_A.id());
    assert_eq!(registry.apply_feedback(&mut shaders, &feedback), 0);
    assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v1);

    // Edit #2 fails compilation -> rollback restores v1 (not v0).
    let broken = "fn broken( { !!!";
    dir.write("q3_sky.wgsl", broken);
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), broken);
    feedback.record_failed(TEST_HANDLE_A.id());
    assert_eq!(registry.apply_feedback(&mut shaders, &feedback), 1);
    assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v1);

    // Polling the same broken file again does not re-trigger a failure loop.
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 0);
    assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v1);

    // Saving a valid fix reloads immediately.
    let v2 = "fn v2() {}";
    dir.write("q3_sky.wgsl", v2);
    assert_eq!(registry.poll_dir(dir.path(), &mut shaders, &feedback), 1);
    assert_eq!(shaders.get(&TEST_HANDLE_A).unwrap().source.as_str(), v2);
}

#[test]
fn resolve_shader_dir_prefers_override_and_falls_back_to_manifest_dir() {
    let dir = TestTempDir::new("resolve");
    assert_eq!(
        resolve_shader_dir_from(Some(dir.path()), Path::new("/nonexistent")),
        Some(dir.path().to_path_buf())
    );
    assert_eq!(
        resolve_shader_dir_from(Some(&dir.path().join("missing")), Path::new("/nonexistent")),
        None
    );

    let resolved = resolve_shader_dir().expect("workspace assets/shaders exists");
    assert!(resolved.join("q3_sky.wgsl").is_file());
}
