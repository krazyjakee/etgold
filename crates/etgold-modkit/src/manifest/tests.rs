use std::path::{Path, PathBuf};

use etgold_bsp::MAX_EGW_LODS_PER_INSTANCE;

use super::{
    DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS, Face, Manifest, TextureFormat, WorldBoundsMode,
};

#[test]
fn parses_skin_override_fields() {
    let text = r#"
[pack]
name = "p"
version = 1

[[model]]
src = "hat.glb"
out = "models/players/temperate/axis/helmet.md3"
shader_prefix = "models/p/hat"
surface_name = "helmet"
skin_shaders = ["models/players/temperate/axis/medic/helmet"]
"#;
    let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
    assert_eq!(m.model[0].surface_name.as_deref(), Some("helmet"));
    assert_eq!(m.model[0].skin_shaders.len(), 1);
    for bad in [
        "surface_name = \"Helmet\"",
        "surface_name = \"\"",
        "skin_shaders = [\"models/x.tga\"]",
        "skin_shaders = [\"../x\"]",
    ] {
        let text = format!(
            "[pack]\nname = \"p\"\nversion = 1\n[[model]]\nsrc = \"a.glb\"\n\
             out = \"x.md3\"\nshader_prefix = \"s\"\n{bad}\n"
        );
        assert!(
            Manifest::parse(&text, Path::new("pack.toml")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn parses_the_documented_example() {
    let text = r#"
[pack]
name = "zz_etgold_xmas"
version = 1

[[model]]
src = "src/models/present.glb"
out = "models/multiplayer/medpack/medpack.md3"
shader_prefix = "models/etgold_xmas/present"
fit_width = 26.0
face = "+Z"
offset = [0.0, 0.0, 1.5]
"#;
    let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
    assert_eq!(m.pack.name, "zz_etgold_xmas");
    assert_eq!(m.model.len(), 1);
    assert_eq!(m.model[0].face, Face::PosZ);
    assert_eq!(m.model[0].fit_width, Some(26.0));
    assert_eq!(m.model[0].texture_format, TextureFormat::Tga);
}

#[test]
fn rejects_bad_values() {
    let base = "[pack]\nname = \"p\"\nversion = 1\n[[model]]\nsrc = \"a.glb\"\n";
    for extra in [
        "out = \"../x.md3\"\nshader_prefix = \"s\"",
        "out = \"x.mdc\"\nshader_prefix = \"s\"",
        "out = \"x.md3\"\nshader_prefix = \"s.tga\"",
        "out = \"x.md3\"\nshader_prefix = \"s\"\nfit_width = -1.0",
        "out = \"x.md3\"\nshader_prefix = \"s\"\nface = \"+Y\"",
        "out = \"x.md3\"\nshader_prefix = \"s\"\nunknown = 1",
    ] {
        assert!(
            Manifest::parse(&format!("{base}{extra}\n"), Path::new("p")).is_err(),
            "{extra}"
        );
    }
    assert!(Manifest::parse("[pack]\nname = \"a b\"\nversion = 1\n", Path::new("p")).is_err());
}

#[test]
fn parses_valid_world_manifest() {
    let text = r#"
[pack]
name = "custom_valley"
version = 2

[world]
map = "custom_valley"
trenchbroom_map = "maps/custom_valley.map"
command_map = "levelshots/custom_valley_cc.tga"
command_map_mins = [-4096.0, -4096.0]
command_map_maxs = [4096.0, 4096.0]
include_vehicles = true
allow_stock_models = true
allow_stock_paths = ["textures/temperate_sd/"]

[world.sun]
direction = [-0.4, -0.3, -0.86]
color = [1.0, 0.95, 0.88]
intensity = 3.0
ambient = [0.25, 0.28, 0.32]

[world.collision_proxies]
"models/mapobjects/sandbags/sandbags.md3" = "collision/sandbags_col.glb"

[[world.tiles]]
origin_xy = [-4096.0, -4096.0]
tile_size = 4096.0
flat_height = 0.0
resolution = 5
splat_path = "maps/custom_valley/splat_0.tga"
material_layers = ["terrain/dirt", "terrain/grass"]

[[world.tiles]]
origin_xy = [0.0, -4096.0]
tile_size = 4096.0
height_file = "terrain/tile_1.ehf"

[[world.materials]]
name = "terrain/dirt"
fallback_path = "textures/temperate_sd/dirt3"

[[world.instances]]
model = "models/custom_valley/barn.glb"
origin = [512.0, 256.0, 0.0]
angles_deg = [0.0, 90.0, 0.0]
scale = 1.25
lod1_model = "models/custom_valley/barn_lod1.glb"
lod1_distance = 6144.0

[[world.territories]]
id = "axis_hq"
name = "Axis HQ"
mins = [-4096.0, -1024.0, -64.0]
maxs = [-2048.0, 1024.0, 512.0]
is_hq_team = "axis"

[[world.territories]]
id = "allies_hq"
name = "Allies HQ"
mins = [2048.0, -1024.0, -64.0]
maxs = [4096.0, 1024.0, 512.0]
is_hq_team = "allies"
"#;
    let m = Manifest::parse(text, Path::new("pack.toml")).expect("valid world manifest");
    let w = m.world.as_ref().expect("world table");
    assert_eq!(w.map, "custom_valley");
    assert_eq!(w.tiles.len(), 2);
    assert_eq!(w.materials.len(), 1);
    assert_eq!(w.instances.len(), 1);
    assert_eq!(w.territories.len(), 2);
    assert!(w.include_vehicles);
    assert!(w.allow_stock_models);
    assert_eq!(w.collision_proxies.len(), 1);
}

#[test]
fn rejects_invalid_world_manifest_paths_bounds_conflicts_and_limits() {
    let check_err = |body: &str, needle: &str| {
        let text = format!("[pack]\nname = \"w\"\nversion = 1\n{body}\n");
        let Err(err) = Manifest::parse(&text, Path::new("pack.toml")) else {
            panic!("expected error containing '{needle}' for:\n{body}");
        };
        assert!(
            err.to_string().contains(needle),
            "expected '{needle}' in '{err}'"
        );
    };

    check_err("[world]\nmap = \"../evil\"", "map");
    check_err("[world]\nmap = \"a/b\"", "map");
    check_err(
        "[world]\nmap = \"ok\"\ntrenchbroom_map = \"../outside.map\"",
        "relative path inside the pack",
    );
    check_err(
        "[world]\nmap = \"ok\"\ntrenchbroom_map = \"maps/ok.bsp\"",
        "must end in .map",
    );

    check_err(
        "[world]\nmap = \"ok\"\ncommand_map = \"levelshots/ok.tga\"",
        "command_map_mins",
    );
    check_err(
        "[world]\nmap = \"ok\"\ncommand_map_mins = [-10.0, -10.0]\n\
         command_map_maxs = [10.0, 10.0]",
        "without command_map",
    );
    check_err(
        "[world]\nmap = \"ok\"\ncommand_map = \"levelshots/ok.tga\"\n\
         command_map_mins = [-70000.0, -10.0]\ncommand_map_maxs = [10.0, 10.0]",
        "65536",
    );

    check_err(
        "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0",
        "exactly one of height_file, heightmap, flat_height, or samples",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\n\
         flat_height = 0.0\nheight_file = \"t.ehf\"",
        "exactly one of height_file, heightmap, flat_height, or samples",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\n\
         flat_height = 0.0\nresolution = 2000",
        "MAX_EGW_TILE_RESOLUTION",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\n\
         flat_height = 0.0\n[[world.tiles]]\norigin_xy = [512.0, 512.0]\ntile_size = 1024.0\n\
         flat_height = 0.0",
        "overlaps",
    );

    check_err(
        "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"/abs/prop.glb\"\n\
         origin = [0.0, 0.0, 0.0]",
        "relative path",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"models/p.glb\"\n\
         origin = [70000.0, 0.0, 0.0]",
        "65536",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"models/p.glb\"\n\
         origin = [0.0, 0.0, 0.0]\nlod1_model = \"models/p1.glb\"\n\
         [[world.instances.lod_models]]\nmax_distance = 1000.0\nmodel = \"models/p2.glb\"",
        "cannot set both lod1_model and lod_models",
    );
    let too_many_lods = (0..=MAX_EGW_LODS_PER_INSTANCE)
        .map(|i| {
            format!(
                "[[world.instances.lod_models]]\nmax_distance = {}.0\nmodel = \"m{i}.glb\"\n",
                (i + 1) * 500
            )
        })
        .collect::<String>();
    check_err(
        &format!(
            "[world]\nmap = \"ok\"\n[[world.instances]]\nmodel = \"m.glb\"\n\
             origin = [0.0, 0.0, 0.0]\n{too_many_lods}"
        ),
        "MAX_EGW_LODS_PER_INSTANCE",
    );

    check_err(
        "[world]\nmap = \"ok\"\nallow_missing_collision = [\"../prop.glb\"]",
        "allow_missing_collision",
    );
    check_err(
        "[world]\nmap = \"ok\"\nallow_missing_collision = [\"models/prop.md3\"]",
        "must end in .glb",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.collision_proxies]\n\
         \"models/a.md3\" = \"col/a.obj\"",
        "must end in .glb",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.collision_proxies]\n\
         \"models/a.md3\" = \"col/a.glb\"\n\"Models/A.md3\" = \"col/b.glb\"",
        "case-insensitive",
    );

    check_err(
        "[world]\nmap = \"ok\"\ncommand_map = \"auto\"\ncommand_map_mins = [-10.0, -10.0]",
        "command_map_mins and command_map_maxs",
    );
    check_err("[world]\nmap = \"ok\"\ntitle = \"   \"", "title");
    check_err(
        "[world]\nmap = \"ok\"\ngametypes = [\"wolfmp bad\"]",
        "gametypes",
    );
    check_err("[world]\nmap = \"ok\"\ntimelimit = 0", "timelimit");
    check_err(
        "[world]\nmap = \"ok\"\nlevelshot = \"../bad.tga\"",
        "relative path inside the pack",
    );
    check_err(
        "[world]\nmap = \"ok\"\nlevelshot = \"levelshots/ok.bmp\"",
        ".tga, .jpg, .jpeg, or .png",
    );
}

#[test]
fn parses_auto_command_map_and_arena_metadata_fields() {
    let text = r#"
[pack]
name = "alpine_pass"
version = 1

[world]
map = "alpine_pass"
title = "Alpine Pass"
description = "Fight across the ridge."
gametypes = ["wolfmp", "wolfsw"]
axis_respawntime = 20
allied_respawntime = 18
timelimit = 30
levelshot = "assets/alpine_pass.png"
command_map = "auto"

[world.sun]
intensity = 2.5
"#;
    let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
    let w = m.world.as_ref().expect("world");
    assert_eq!(w.title.as_deref(), Some("Alpine Pass"));
    assert_eq!(w.gametypes, vec!["wolfmp", "wolfsw"]);
    assert_eq!(w.timelimit, Some(30));
    assert_eq!(w.command_map.as_deref(), Some("auto"));
    assert_eq!(w.sun.intensity, Some(2.5));
    assert_eq!(w.sun.direction, None);
}

#[test]
fn parses_and_validates_heightmap_and_scatter_manifest_rules() {
    let text = r#"
[pack]
name = "forest_basin"
version = 1

[world]
map = "forest_basin"

[world.heightmap]
image = "terrain/height.png"
origin_xy = [-4096.0, -4096.0]
world_size = 8192.0
tiles_per_side = 2
min_z = -128.0
max_z = 512.0
tile_resolution = 65
splat_image = "terrain/splat.png"
material_layers = ["terrain/dirt", "terrain/grass"]

[[world.scatter]]
name = "pines"
seed = 42
density_mask = "terrain/forest_mask.png"
splat_channel = 1
exclusion_mask = "terrain/no_trees.png"
min_spacing = 160.0
density = 0.8
max_count = 500
min_slope_deg = 0.0
max_slope_deg = 28.0
min_z = 0.0
max_z = 400.0
scale_range = [0.8, 1.3]
z_offset = -8.0
clearance = 128.0

[[world.scatter.props]]
model = "models/foliage/pine_a.glb"
weight = 2.0
lod1_model = "models/foliage/pine_a_lod1.glb"
lod1_dist = 3072.0
gameplay_occluder = true

[[world.scatter.props]]
model = "models/foliage/pine_b.glb"
weight = 1.0
"#;
    let m = Manifest::parse(text, Path::new("pack.toml")).expect("parse");
    let w = m.world.as_ref().expect("world");
    let hm = w.heightmap.as_ref().expect("heightmap");
    assert_eq!(hm.tiles_per_side, 2);
    assert_eq!(hm.resolved_sizes(), (4096.0, 8192.0));
    assert_eq!(w.scatter.len(), 1);
    assert_eq!(w.scatter[0].props.len(), 2);
    assert_eq!(w.scatter[0].splat_channel, Some(1));
    assert_eq!(w.scatter[0].z_offset, -8.0);

    let check_err = |body: &str, needle: &str| {
        let full = format!("[pack]\nname = \"w\"\nversion = 1\n{body}\n");
        let Err(err) = Manifest::parse(&full, Path::new("pack.toml")) else {
            panic!("expected error containing '{needle}' for:\n{body}");
        };
        assert!(
            err.to_string().contains(needle),
            "expected '{needle}' in '{err}'"
        );
    };

    check_err(
        "[world]\nmap = \"ok\"\n[world.heightmap]\nimage = \"h.png\"\n\
         origin_xy = [0.0, 0.0]\nworld_size = 1024.0\nmin_z = 100.0\nmax_z = 100.0",
        "strictly less than max_z",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.heightmap]\nimage = \"h.r16\"\n\
         origin_xy = [0.0, 0.0]\nworld_size = 1024.0\nmin_z = 0.0\nmax_z = 256.0\n\
         [[world.tiles]]\norigin_xy = [0.0, 0.0]\ntile_size = 1024.0\nflat_height = 0.0",
        "cannot specify both [world.heightmap] and [[world.tiles]]",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.scatter]]\nsplat_channel = 4\n\
         [[world.scatter.props]]\nmodel = \"models/t.glb\"",
        "splat_channel",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.scatter]]\nprops = []",
        "at least one entry",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[[world.scatter]]\nmin_slope_deg = 40.0\n\
         max_slope_deg = 20.0\n[[world.scatter.props]]\nmodel = \"models/t.glb\"",
        "slope bounds",
    );
}

#[test]
fn world_bounds_parsing_and_validation() {
    let clip_text = r#"
[pack]
name = "bounds_pack"
version = 1

[world]
map = "open_valley"

[world.heightmap]
image = "terrain/h.png"
origin_xy = [-4096.0, -4096.0]
world_size = 8192.0
min_z = -128.0
max_z = 1024.0

[world.bounds]
mode = "clip_wall"
inset = 256.0
wall_height_min = -512.0
wall_height_max = 4096.0
"#;
    let parsed = Manifest::parse(clip_text, Path::new("pack.toml")).expect("parse clip_wall");
    let bounds = parsed
        .world
        .as_ref()
        .and_then(|w| w.bounds.as_ref())
        .expect("bounds");
    assert_eq!(bounds.mode, WorldBoundsMode::ClipWall);
    assert_eq!(bounds.inset, 256.0);
    assert_eq!(
        bounds.return_timeout_secs,
        DEFAULT_WORLD_BOUNDS_RETURN_TIMEOUT_SECS
    );
    assert_eq!(bounds.wall_height_min, Some(-512.0));
    assert_eq!(bounds.wall_height_max, Some(4096.0));

    let oob_text = r#"
[pack]
name = "bounds_oob"
version = 1

[world]
map = "open_valley"

[world.bounds]
mode = "out_of_bounds"
inset = 512.0
return_timeout_secs = 8.0
mins_xy = [-8192.0, -8192.0]
maxs_xy = [8192.0, 8192.0]
"#;
    let oob = Manifest::parse(oob_text, Path::new("pack.toml")).expect("parse out_of_bounds");
    let oob_b = oob
        .world
        .as_ref()
        .and_then(|w| w.bounds.as_ref())
        .expect("bounds");
    assert_eq!(oob_b.mode, WorldBoundsMode::OutOfBounds);
    assert_eq!(oob_b.return_timeout_secs, 8.0);

    let check_err = |body: &str, needle: &str| {
        let full = format!("[pack]\nname = \"b\"\nversion = 1\n{body}\n");
        let Err(err) = Manifest::parse(&full, Path::new("pack.toml")) else {
            panic!("expected error containing '{needle}' for:\n{body}");
        };
        assert!(
            err.to_string().contains(needle),
            "expected '{needle}' in '{err}'"
        );
    };

    check_err(
        "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"clip_wall\"\ninset = -16.0",
        "inset must be finite",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"clip_wall\"\n\
         mins_xy = [-512.0, -512.0]\nmaxs_xy = [512.0, 512.0]\ninset = 512.0",
        "collapses playable extent",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"both\"\n\
         mins_xy = [1024.0, -512.0]\nmaxs_xy = [-1024.0, 512.0]",
        "inverted 2D bounds",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.bounds]\nmins_xy = [-512.0, -512.0]",
        "must both be set",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.bounds]\nmode = \"out_of_bounds\"\n\
         return_timeout_secs = 0.0",
        "return_timeout_secs",
    );
    check_err(
        "[world]\nmap = \"ok\"\n[world.bounds]\nwall_height_min = 500.0\n\
         wall_height_max = 500.0",
        "strictly less than wall_height_max",
    );
}

#[test]
fn parses_and_validates_world_vehicles() {
    let ok = r#"
[pack]
name = "jeep_valley"
version = 1

[world]
map = "jeep_valley"

[[world.vehicles]]
definition = "vehicles/willys_jeep.vehicle.toml"

[[world.vehicles]]
file = "src/vehicles/halftrack.vehicle.toml"
"#;
    let m = Manifest::parse(ok, Path::new("pack.toml")).expect("parse world vehicles");
    let vehicles = &m.world.as_ref().expect("world").vehicles;
    assert_eq!(vehicles.len(), 2);
    assert_eq!(
        vehicles[0].definition,
        PathBuf::from("vehicles/willys_jeep.vehicle.toml")
    );
    assert_eq!(
        vehicles[1].definition,
        PathBuf::from("src/vehicles/halftrack.vehicle.toml")
    );

    for bad in [
        "definition = \"../escape.vehicle.toml\"",
        "definition = \"vehicles/jeep.toml\"",
        "definition = \"vehicles/.vehicle.toml\"",
    ] {
        let text = format!(
            "[pack]\nname = \"p\"\nversion = 1\n[world]\nmap = \"m\"\n\
             [[world.vehicles]]\n{bad}\n"
        );
        assert!(
            Manifest::parse(&text, Path::new("pack.toml")).is_err(),
            "should reject: {bad}"
        );
    }

    // Duplicate entries rejected.
    let dup = r#"
[pack]
name = "p"
version = 1
[world]
map = "m"
[[world.vehicles]]
definition = "vehicles/jeep.vehicle.toml"
[[world.vehicles]]
definition = "./vehicles/JEEP.vehicle.toml"
"#;
    assert!(Manifest::parse(dup, Path::new("pack.toml")).is_err());
}
