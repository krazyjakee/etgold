use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use glam::Vec3;

use super::*;
use crate::classes::{PlayerClass, Team};
use crate::hor_plus_fov;
use crate::scene_entities::{
    MAX_SCENE_DLIGHTS, MAX_SCENE_EFFECTS_PER_SEC, SceneAnimRef, SceneEntity, SceneWeather,
    SceneWeatherKind,
};

#[test]
fn parses_multi_shot_multi_variant_scene_and_groups_by_map() {
    let toml = r#"
map = "oasis"
preset = "etgold"
width = 1280
height = 720
out = "target/scenes/wall"
cvars = { cg_draw2D = 0, cg_drawGun = 0, s_volume = 0, r_gamma = 1.3, r_expIbl = true }

[settle]
frames = 20
delay_secs = 0.25

[[shot]]
name = "wall_sun"
pos = [1234, -560, 420]
look = [1300, -500, 400]
fov = 90
cvars = { r_expDirLightgrid = 1 }

  [shot.variants]
  off = { r_expSoftParticles = 0 }
  on = { r_expSoftParticles = 1 }

[[shot]]
name = "goldrush_bank"
map = "Goldrush"
pos = [100, 200, 300]
angles = [0, 90, 0]

[[shot]]
name = "oasis_courtyard"
pos = [500, 100, 220]
look = [600, 100, 200]
variants = { off = { r_expIbl = 0 }, on = { r_expIbl = 1 } }
"#;

    let plan = ScenePlan::parse_str(toml).expect("valid scene plan");
    assert_eq!(plan.default_map.as_deref(), Some("oasis"));
    assert_eq!(plan.preset, Some(ScenePreset::EtGold));
    assert_eq!(plan.width, Some(1280));
    assert_eq!(plan.height, Some(720));
    assert_eq!(plan.out, Some(PathBuf::from("target/scenes/wall")));
    assert_eq!(plan.settle.frames, 20);
    assert!((plan.settle.delay_secs - 0.25).abs() < 1e-9);
    assert_eq!(plan.cvars.get("cg_draw2D").map(String::as_str), Some("0"));
    assert_eq!(plan.cvars.get("r_gamma").map(String::as_str), Some("1.3"));
    assert_eq!(plan.cvars.get("r_expIbl").map(String::as_str), Some("1"));

    // First-seen map order: oasis first (grouping wall_sun + oasis_courtyard), then goldrush.
    assert_eq!(plan.map_order, vec!["oasis", "goldrush"]);
    assert_eq!(plan.render_queue.len(), 5);
    let filenames: Vec<&str> = plan
        .render_queue
        .iter()
        .map(|r| r.file_name.as_str())
        .collect();
    assert_eq!(
        filenames,
        vec![
            "wall_sun_off.png",
            "wall_sun_on.png",
            "oasis_courtyard_off.png",
            "oasis_courtyard_on.png",
            "goldrush_bank.png",
        ]
    );
    // Variant overrides shot and top-level in effective_cvars.
    let off_item = &plan.render_queue[0];
    assert_eq!(
        off_item
            .effective_cvars
            .get("r_expSoftParticles")
            .map(String::as_str),
        Some("0")
    );
    assert_eq!(
        off_item
            .effective_cvars
            .get("r_expDirLightgrid")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        off_item
            .effective_cvars
            .get("cg_draw2D")
            .map(String::as_str),
        Some("0")
    );
}

#[test]
fn angles_convert_to_et_z_up_look_target() {
    let pos = Vec3::new(100.0, 200.0, 300.0);
    // Yaw = 0 faces +X (East), pitch = 0 level.
    let east = angles_to_look_et(pos, Vec3::new(0.0, 0.0, 0.0));
    assert!((east - (pos + Vec3::new(SCENE_SHOT_LOOK_DISTANCE, 0.0, 0.0))).length() < 1e-4);

    // Yaw = 90 faces +Y (North).
    let north = angles_to_look_et(pos, Vec3::new(0.0, 90.0, 0.0));
    assert!((north - (pos + Vec3::new(0.0, SCENE_SHOT_LOOK_DISTANCE, 0.0))).length() < 1e-4);

    // Pitch = -90 looks straight up (+Z).
    let up = angles_to_look_et(pos, Vec3::new(-90.0, 0.0, 0.0));
    assert!((up - (pos + Vec3::new(0.0, 0.0, SCENE_SHOT_LOOK_DISTANCE))).length() < 1e-4);
}

#[test]
fn rejects_invalid_scene_inputs() {
    // Unknown key rejected by deny_unknown_fields.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
bogus_key = 123
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::TomlParse(_)));
    assert!(err.to_string().contains("bogus_key"));

    // Missing map (neither top-level nor per-shot).
    let err = ScenePlan::parse_str(
        r#"
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::MissingMap { .. }));

    // Non-finite vector (NaN).
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[shot]]
name = "a"
pos = [nan, 0.0, 0.0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidVector { .. }));

    // Conflicting look + angles.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[shot]]
name = "a"
pos = [0, 0, 0]
look = [100, 0, 0]
angles = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::ConflictingPose { .. }));

    // Path traversal in shot name and variant name.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[shot]]
name = "../escape"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidIdentifier { .. }));

    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[shot]]
name = "ok"
pos = [0, 0, 0]
[shot.variants]
"bad/name" = { r_gamma = 1.0 }
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidIdentifier { .. }));

    // Bad resolution.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
width = 16000
height = 720
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidResolution { .. }));

    // Forbidden fs_homepath in scene cvars.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
cvars = { fs_homepath = "/home/user/.etgold" }
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::ForbiddenCvar { .. }));

    // Absurd shot count (> MAX_SCENE_SHOTS).
    let mut huge = String::from("map = \"oasis\"\n");
    for i in 0..=MAX_SCENE_SHOTS {
        let _ = writeln!(huge, "[[shot]]\nname = \"s{i}\"\npos = [0, 0, 0]");
    }
    let err = ScenePlan::parse_str(&huge).unwrap_err();
    assert!(matches!(err, ScenePlanError::TooManyShots { .. }));

    // Duplicate output filename (shot "a_b" collides with shot "a" variant "b").
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[shot]]
name = "a_b"
pos = [0, 0, 0]
[[shot]]
name = "a"
pos = [10, 0, 0]
[shot.variants]
b = { r_gamma = 1.2 }
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::DuplicateOutputName { .. }));
}

#[test]
fn formats_ab_diff_manifest_tsv_and_json() {
    let toml = r#"
map = "oasis"
[[shot]]
name = "wall"
pos = [10, 20, 30]
look = [110, 20, 30]
[shot.variants]
off = { r_expIbl = 0 }
on = { r_expIbl = 1 }

[[shot]]
name = "triple"
pos = [10, 20, 30]
[shot.variants]
a = { r_gamma = 1.0 }
b = { r_gamma = 1.2 }
c = { r_gamma = 1.4 }

[[shot]]
name = "solo"
pos = [10, 20, 30]
"#;
    let plan = ScenePlan::parse_str(toml).expect("valid");
    let tsv = plan.format_ab_diff_manifest_tsv(Path::new("target/scenes/test"));
    let data_lines: Vec<&str> = tsv
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(data_lines.len(), 3);
    assert_eq!(
        data_lines[0],
        "wall\ttarget/scenes/test/wall_off.png\ttarget/scenes/test/wall_on.png"
    );
    assert_eq!(
        data_lines[1],
        "triple__a_vs_b\ttarget/scenes/test/triple_a.png\ttarget/scenes/test/triple_b.png"
    );
    assert_eq!(
        data_lines[2],
        "triple__a_vs_c\ttarget/scenes/test/triple_a.png\ttarget/scenes/test/triple_c.png"
    );
    assert!(tsv.contains("# single-variant shot"));

    let mut cvars = BTreeMap::new();
    cvars.insert("r_expIbl".to_owned(), "1".to_owned());
    let manifest = SceneManifest {
        scene_file: Some("scenes/wall.toml".to_owned()),
        out_dir: "target/scenes/test".to_owned(),
        preset: "etgold".to_owned(),
        width: 1280,
        height: 720,
        map_loads: 1,
        time: SceneTime {
            mode: SceneTimeMode::Frozen { ms: 12_000 },
            seed: Some(7),
        },
        entries: vec![SceneManifestEntry {
            shot: "wall".to_owned(),
            variant: Some("on".to_owned()),
            map: "oasis".to_owned(),
            file: "target/scenes/test/wall_on.png".to_owned(),
            pos: [10.0, 20.0, 30.0],
            look: Some([110.0, 20.0, 30.0]),
            angles: None,
            fov: Some(90.0),
            effective_cvars: cvars,
            frames: 16,
            capture_secs: 0.42,
            warnings: vec![],
        }],
        warnings: vec![],
    };
    let json = manifest.to_json();
    assert!(json.starts_with('{'));
    assert!(json.trim_end().ends_with('}'));
    assert!(json.contains("\"map_loads\": 1"));
    assert!(json.contains("\"mode\": \"frozen\""));
    assert!(json.contains("\"frozen_ms\": 12000"));
    assert!(json.contains("\"seed\": 7"));
    assert!(json.contains("\"shot\": \"wall\""));
    assert!(json.contains("\"variant\": \"on\""));
    assert!(json.contains("\"r_expIbl\": \"1\""));
}

#[test]
fn parses_time_block_frozen_fixed_step_and_seed_variants() {
    // Frozen timestamp + seed via `[time]` section.
    let frozen = ScenePlan::parse_str(
        r#"
map = "oasis"

[time]
frozen_ms = 12000
seed = 7

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .expect("valid frozen [time]");
    assert_eq!(
        frozen.time,
        SceneTime {
            mode: SceneTimeMode::Frozen { ms: 12_000 },
            seed: Some(7),
        }
    );
    assert!(frozen.time.is_deterministic());
    assert!(!frozen.time.is_live_unseeded());

    // Inline table syntax `time = { ... }` also parses cleanly.
    let inline = ScenePlan::parse_str(
        r#"
map = "oasis"
time = { frozen_ms = 0, seed = 42 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .expect("valid inline time");
    assert_eq!(
        inline.time,
        SceneTime {
            mode: SceneTimeMode::Frozen { ms: 0 },
            seed: Some(42),
        }
    );

    // Fixed-step mode with explicit start_ms and seed.
    let fixed = ScenePlan::parse_str(
        r#"
map = "oasis"

[time]
fixed_step_ms = 16
start_ms = 12000
seed = 99

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .expect("valid fixed_step [time]");
    assert_eq!(
        fixed.time,
        SceneTime {
            mode: SceneTimeMode::FixedStep {
                start_ms: 12_000,
                step_ms: 16,
            },
            seed: Some(99),
        }
    );

    // Fixed-step mode defaults start_ms to 0 when omitted.
    let fixed_default_start = ScenePlan::parse_str(
        r#"
map = "oasis"
time = { fixed_step_ms = 20 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .expect("valid fixed_step default start");
    assert_eq!(
        fixed_default_start.time,
        SceneTime {
            mode: SceneTimeMode::FixedStep {
                start_ms: 0,
                step_ms: 20,
            },
            seed: None,
        }
    );

    // Seed-only `[time]` keeps Live mode with deterministic VFX seed.
    let seed_only = ScenePlan::parse_str(
        r#"
map = "oasis"
time = { seed = 1337 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .expect("valid seed-only [time]");
    assert_eq!(
        seed_only.time,
        SceneTime {
            mode: SceneTimeMode::Live,
            seed: Some(1337),
        }
    );
    assert!(!seed_only.time.is_deterministic());
    assert!(!seed_only.time.is_live_unseeded());
}

#[test]
fn rejects_invalid_and_mutually_exclusive_time_configs() {
    // Mutually exclusive `frozen_ms` and `fixed_step_ms`.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
frozen_ms = 12000
fixed_step_ms = 16
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidTime(_)));

    // `start_ms` cannot combine with `frozen_ms`.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
frozen_ms = 12000
start_ms = 1000
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidTime(_)));

    // `start_ms` without `fixed_step_ms`.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
start_ms = 12000
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidTime(_)));

    // `fixed_step_ms = 0` rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
fixed_step_ms = 0
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidTime(_)));

    // `fixed_step_ms` above cap rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
fixed_step_ms = 1001
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidTime(_)));

    // `frozen_ms` above cap rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
frozen_ms = 90000000
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidTime(_)));

    // Unknown field inside `[time]` rejected by deny_unknown_fields.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[time]
frozen_ms = 1000
bogus = 5
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::TomlParse(_)));
}

#[test]
fn scene_shot_toml_round_trips_and_preserves_fov() {
    let pos = Vec3::new(1234.25, -560.5, 420.0);
    let look = pos + Vec3::new(0.8, 0.6, 0.0) * SCENE_SHOT_LOOK_DISTANCE;
    let fov_y_rad = hor_plus_fov(105.0, 1600.0, 900.0).1.to_radians();
    let recovered_fov = vertical_fov_rad_to_et_fov_deg(fov_y_rad);
    assert!((recovered_fov - 105.0).abs() < 1e-3);

    let block = format_scene_shot_toml("courtyard_1", pos, look, Some(recovered_fov));
    let full = format!("map = \"oasis\"\n\n{block}");
    let plan = ScenePlan::parse_str(&full).expect("scene_shot block must parse cleanly");
    assert_eq!(plan.shots.len(), 1);
    let shot = &plan.shots[0];
    assert_eq!(shot.name, "courtyard_1");
    assert!((shot.pos - pos).length() < 0.02);
    assert!((shot.look.expect("look") - look).length() < 0.02);
    assert!((shot.fov.expect("fov") - 105.0).abs() < 0.02);
}

#[test]
fn parses_synthetic_entities_and_weather_top_level_and_per_shot() {
    let toml = r#"
map = "oasis"

[weather]
kind = "rain"
intensity = 0.75

[[entity]]
kind = "player"
team = "axis"
class = "soldier"
weapon = "flamethrower"
pos = [1250, -520, 384]
angles = [0, 180, 0]
legs = "idle"
torso = "stand"
firing = true
rank = 4

[[entity]]
kind = "model"
model = "models/mapobjects/tanks_sd/jagdpanther.md3"
pos = [1320, -480, 384]
angles = [0, 90, 0]
scale = 1.25
skin = "models/mapobjects/tanks_sd/jagdpanther.skin"

[[entity]]
kind = "effect"
etgfx = "explosion_grenade"
pos = [1290, -540, 380]
at_ms = 250
dir = [0, 0, 2]
scale = 1.5

[[entity]]
kind = "dlight"
pos = [1290, -540, 410]
color = [1.5, 0.6, -0.1]
radius = 320
intensity = 2.0

[[shot]]
name = "courtyard"
pos = [1100, -520, 440]
look = [1280, -520, 400]

  [shot.weather]
  kind = "snow"

  [[shot.entity]]
  kind = "player"
  team = "allies"
  class = "medic"
  pos = [1200, -500, 384]
  legs = 12
"#;

    let plan = ScenePlan::parse_str(toml).expect("valid synthetic scene");
    assert_eq!(
        plan.weather,
        Some(SceneWeather {
            kind: SceneWeatherKind::Rain,
            intensity: 0.75,
        })
    );
    assert_eq!(plan.entities.len(), 4);

    match &plan.entities[0] {
        SceneEntity::Player(p) => {
            assert_eq!(p.team, Team::Axis);
            assert_eq!(p.class, PlayerClass::Soldier);
            assert_eq!(p.weapon, crate::weapons::WeaponId::Flamethrower);
            assert_eq!(p.pos, Vec3::new(1250.0, -520.0, 384.0));
            assert_eq!(p.angles, Vec3::new(0.0, 180.0, 0.0));
            assert_eq!(p.legs, Some(SceneAnimRef::Name("idle".to_owned())));
            assert_eq!(p.torso, Some(SceneAnimRef::Name("stand".to_owned())));
            assert!(p.firing);
            assert_eq!(p.rank, 4);
        }
        other => panic!("expected player, got {other:?}"),
    }
    match &plan.entities[1] {
        SceneEntity::Model(m) => {
            assert_eq!(m.model, "models/mapobjects/tanks_sd/jagdpanther.md3");
            assert!((m.scale - 1.25).abs() < 1e-6);
            assert_eq!(
                m.skin.as_deref(),
                Some("models/mapobjects/tanks_sd/jagdpanther.skin")
            );
        }
        other => panic!("expected model, got {other:?}"),
    }
    match &plan.entities[2] {
        SceneEntity::Effect(e) => {
            assert_eq!(e.etgfx, "explosion_grenade");
            assert_eq!(e.at_ms, 250);
            assert!((e.dir - Vec3::Z).length() < 1e-5);
            assert!((e.scale - 1.5).abs() < 1e-6);
        }
        other => panic!("expected effect, got {other:?}"),
    }
    match &plan.entities[3] {
        SceneEntity::Dlight(d) => {
            assert_eq!(d.color, [1.0, 0.6, 0.0]);
            assert!((d.radius - 320.0).abs() < 1e-6);
            assert!((d.intensity - 2.0).abs() < 1e-6);
        }
        other => panic!("expected dlight, got {other:?}"),
    }

    // Per-shot weather overrides top-level weather and appends per-shot entities.
    let item = &plan.render_queue[0];
    assert_eq!(
        item.weather,
        Some(SceneWeather {
            kind: SceneWeatherKind::Snow,
            intensity: 1.0,
        })
    );
    assert_eq!(item.entities.len(), 5);
    match &item.entities[4] {
        SceneEntity::Player(p) => {
            assert_eq!(p.team, Team::Allies);
            assert_eq!(p.class, PlayerClass::Medic);
            assert_eq!(p.weapon, crate::weapons::WeaponId::Thompson);
            assert_eq!(p.legs, Some(SceneAnimRef::Index(12)));
        }
        other => panic!("expected shot player, got {other:?}"),
    }
}

#[test]
fn rejects_invalid_synthetic_entities_weather_and_caps() {
    // Unknown field inside [[entity]] rejected by deny_unknown_fields.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[entity]]
kind = "dlight"
pos = [0, 0, 0]
color = [1, 1, 1]
radius = 128
bogus = true
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::TomlParse(_)));

    // Unknown weather kind rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[weather]
kind = "hail"
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidWeather { .. }));

    // Path traversal in model rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[entity]]
kind = "model"
model = "../secret.md3"
pos = [0, 0, 0]
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidEntity { .. }));

    // Non-finite dlight pos rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[entity]]
kind = "dlight"
pos = [nan, 0.0, 0.0]
color = [1, 1, 1]
radius = 200
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidEntity { .. }));

    // Zero dlight radius rejected.
    let err = ScenePlan::parse_str(
        r#"
map = "oasis"
[[entity]]
kind = "dlight"
pos = [0, 0, 0]
color = [1, 1, 1]
radius = 0
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidEntity { .. }));

    // Effect rate cap (> MAX_SCENE_EFFECTS_PER_SEC within 1000ms).
    let mut burst = String::from("map = \"oasis\"\n");
    for i in 0..=MAX_SCENE_EFFECTS_PER_SEC {
        let _ = writeln!(
            burst,
            "[[entity]]\nkind = \"effect\"\netgfx = \"sparks\"\npos = [0, 0, 0]\nat_ms = {}",
            i * 10
        );
    }
    burst.push_str("[[shot]]\nname = \"s1\"\npos = [0, 0, 0]\n");
    let err = ScenePlan::parse_str(&burst).unwrap_err();
    assert!(matches!(err, ScenePlanError::EffectRateExceeded { .. }));

    // Too many dlights (> MAX_SCENE_DLIGHTS).
    let mut too_many_lights = String::from("map = \"oasis\"\n");
    for _ in 0..=MAX_SCENE_DLIGHTS {
        too_many_lights.push_str(
            "[[entity]]\nkind = \"dlight\"\npos = [0, 0, 0]\ncolor = [1, 1, 1]\nradius = 128\n",
        );
    }
    too_many_lights.push_str("[[shot]]\nname = \"s1\"\npos = [0, 0, 0]\n");
    let err = ScenePlan::parse_str(&too_many_lights).unwrap_err();
    assert!(matches!(
        err,
        ScenePlanError::TooManyEntities { kind: "dlight", .. }
    ));
}

#[test]
fn parses_and_merges_event_states_and_brush_overrides() {
    let plan = ScenePlan::parse_str(
        r#"
map = "norddal"

[state]
storm = true
avalanche = "buried"
fire = true

  [[state.brush]]
  target = "nd_drift"
  visible = true

[[shot]]
name = "overview_clear"
pos = [0, -4800, 2500]
angles = [13, 90, 0]

  [shot.state]
  cutscene = "axis:3.5"
  fog = "off"
  storm = 0.0

  [[shot.state.brush]]
  target = "nd_drift"
  visible = false

  [[shot.state.brush]]
  target = "*4"
  offset = [0, 0, -128]
  angles = [0, 90, 0]
"#,
    )
    .expect("parse event state scene");

    assert_eq!(plan.state.storm, Some(1.0));
    assert_eq!(
        plan.state.avalanche,
        Some(super::SceneAvalancheState::Buried)
    );
    assert_eq!(plan.state.fire, Some(true));
    assert_eq!(plan.state.brushes.len(), 1);

    let item = &plan.render_queue[0];
    assert_eq!(
        item.state.train,
        Some(super::SceneTrainPosition::Runout { elapsed_secs: 3.5 })
    );
    assert_eq!(
        item.state.winner,
        Some(Some(super::SceneScenarioTeam::Axis))
    );
    assert_eq!(item.state.fog, Some(super::SceneFogState::Off));
    assert_eq!(item.state.storm, Some(0.0));
    assert_eq!(item.state.fire, Some(true));
    assert_eq!(item.state.brushes.len(), 2);
    assert_eq!(item.state.brushes[0].target, "nd_drift");
    assert_eq!(item.state.brushes[0].visible, Some(false));
    assert_eq!(item.state.brushes[1].target, "*4");
    assert_eq!(
        item.state.brushes[1].offset,
        Some(Vec3::new(0.0, 0.0, -128.0))
    );

    // Reject conflicting pos + offset on brush override.
    let err = ScenePlan::parse_str(
        r#"
map = "norddal"
[state]
  [[state.brush]]
  target = "nd_drift"
  pos = [0, 0, 0]
  offset = [1, 2, 3]
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
    )
    .unwrap_err();
    assert!(matches!(err, ScenePlanError::InvalidState { .. }));
}
