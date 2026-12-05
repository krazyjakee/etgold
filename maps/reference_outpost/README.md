# Reference Outpost (`maps/reference_outpost`)

A compact, 100% non-Rust community reference world pack built strictly through `pack.toml` +
TrenchBroom `.map` + heightmap/splat/PBR/prop/vehicle/audio assets with **zero Rust generator
code**. Copy this directory as a starting template for custom `.egw` maps.

## Engine Features Exercised

- **Multi-tile terrain & PBR materials:** 2×2 seamless 16-bit PNG heightfield grid
  (`[[world.tiles]]`), per-tile RGBA splat masks, albedo + normal + ORM textures
  (`[[world.materials]]` with `orm_fallback_path` and `surface_flags`), and per-tile
  `layer_surface_flags` overrides.
- **glTF 2.0 props, collision hulls, LOD1 & scatter:** `.glb` props with solid `col_*` and
  movement-only `col_clip_*` convex hulls, LOD1 variants (`lod1_model`), both
  `[[world.instances]]` and TrenchBroom `misc_gltf_prop`, plus masked `[[world.scatter]]`.
- **Procedural GPU grass:** `[[world.grass]]` layer driven by `grass_mask` and terrain
  material weights.
- **Environment & interiors:** `[[world.water]]` volume with underwater fog, `[world.bounds]`
  (`mode = "both"`), `[world.skybox_3d]` + `sky_camera` miniature vista, `func_portal_area`,
  and `func_interior_probe` + `light` baking into `maps/reference_outpost/probes.epv1`.
- **Territory & objective gameplay:** `territory_region`, `territory_link`,
  `territory_capture_point`, `min_players` flank scaling, `team_hq`, HQ/forward spawns,
  constructible `egw_objective` (`command_post`), and destructible `egw_objective`
  (`vehicle_depot`) with `solid_boxes` and state models.
- **Emplacements, supply, hazards & audio:** `misc_mg42`, `misc_cabinet_health`,
  `misc_cabinet_supply`, `target_speaker`, `trigger_hurt`, `target_location`, and
  `src/sound/maps/reference_outpost.sps` referencing self-contained PCM `.wav` assets.
- **Custom & role-based vehicles:** `vehicles/scout_buggy.vehicle.toml` + custom `.glb`
  models (`wheel_*` + `tag_seat_*`), `vehicle_role` spawning, and `team "owner"` /
  `region_id` / `objective_id` pad gating.
- **Inline brush entities & baked navmesh:** `func_door` + `trigger_multiple`,
  `func_explosive`, automatic `levelshots/reference_outpost_cc.tga` command map,
  `scripts/reference_outpost.arena`, and automatically baked `maps/reference_outpost.egwnav`.

## Validate & Build

```bash
# Validate manifest, assets, .map brushwork, .sps script, vehicles, and .egw budgets
cargo run -p etgold-modkit -- validate maps/reference_outpost

# Build a deterministic .pk3 (dist/mods/reference_outpost_v1.pk3)
cargo run -p etgold-modkit -- build maps/reference_outpost --out dist/mods

# Fast-iteration loose build directly into an isolated test fs_homepath
cargo run -p etgold-modkit -- build maps/reference_outpost --loose /tmp/etgold-dev/etmain
```

`scripts/build_mod_packs.sh` automatically discovers and builds `maps/reference_outpost/pack.toml`
alongside other community packs in CI.
