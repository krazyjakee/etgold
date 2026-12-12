---
name: etgold-prop-pipeline
description: >-
  End-to-end Blender + Python pipeline for authoring Wolfenstein: Enemy Territory
  (ETGold) static map props with authentic 2003 W:ET look and feel. Use when the
  user asks to model, texture, upgrade or repair a map prop, building, stairwell,
  interior dressing or foliage LOD. Covers reference image generation,
  procedural Blender Python modeling, stock/HD texture reuse or original texture
  generation, convex col_* collision hulls, LOD1 generation, and GLB validation.
---

# ETGold Prop Creation Pipeline (Blender + Python)

Create map-owned static `.glb` props that match the authentic look, feel, scale,
and silhouette language of original **Wolfenstein: Enemy Territory** (2003),
reusing original W:ET textures (and the optional ETGold HD texture pack when
enabled) wherever possible and generating 100% original textures only when
needed.

## Hard Rules (Read First)

1. **Map ownership** — follow the existing exporter and placement code.
   - Iron Valley uses `maps/ironvalley/props/<stem>/`. Register new models with
     the [showcase loader](./references/iron-valley-props.md).
   - Pack maps need the actual GLBs under `src/models/...` matching the VFS
     paths in the map. Dublon groups source under `props/<category>/<stem>/`
     and uses shared builders. Read the manifest header and the group's builder
     before editing. A military or interior prop may export to `models/dublonisland/props/`.
   - Check that GLBs are materialized through Git LFS (`c46b971c`). A file
     beginning with `version https://git-lfs.github.com/spec/v1` is a pointer.
     Preserve the existing LFS attributes and review both LOD outputs.
2. **Never commit copyrighted game assets:**
   - Never copy or commit `*.pk3`, `*.tga`/`*.jpg`/`*.png` extracted from
     `pak0.pk3` or `z_etgold_hd_v1.pk3`, or embed copyrighted W:ET / HD-pack
     pixels inside a committed `.glb`.
   - Reuse original textures strictly by **VFS path reference** (normalized
     extensionless path such as `textures/props/box_m01` set as the glTF
     material name + `extras.etgold_vfs_texture`). Temporary preview extracts go
     only in `/tmp/etgold-prop-cache/` and are stripped before GLB export.
   - Embed only original textures from the prop or shared map texture library.
     Record their provenance and material names in `prop.toml`.
3. **Coordinate space & scale:**
   - Author in **id Tech 3 Z-up** inside Blender (`+Z` up, `32` units = `1 m`,
     origin `(0, 0, 0)` on the ground at the footprint centre).
   - Export with Blender's glTF `export_yup=True` (`+Y` up in GLB), which
     `etgold-models::gltf_to_id_tech` inverts losslessly back to id Tech 3 Z-up.
   - Standard props face `+X` forward; Iron Valley enterable buildings face
     `-Y` front door with roof ridge along `X` (see
     [Iron Valley Props Reference](./references/iron-valley-props.md)).
4. **Collision, LOD & Wind Sway:**
   - Solid props must include convex `col_*` (or `col_<surface>_*`) mesh nodes
     in LOD0 (max 64 unique vertices / 40 faces per piece; concave parts split
     into multiple convex pieces). Exceeding either cap risks a bounding box
     closing an opening. Split door frames, windows and stairwells explicitly.
     Include solid roof hulls where the interior needs shelter from sky lighting
     and weather (`31e84c66`).
   - Solid `col_*` hulls stop bullets, impact marks and the server's anti-wallhack
     line of sight, so they must hug **visible** geometry. For see-through parts
     (railings, ladders, lattices, braces, legs, wheels) put the coarse movement
     volume in a movement-only `col_clip_*` hull (`add_col_box(..., clip=True)`,
     `CONTENTS_PLAYERCLIP`) and add thin solid boxes on the visible members.
     `validate_prop.py` fails solid hulls that are more than 35% air.
   - `_lod1.glb` must contain **zero** `col_*` nodes and **zero** wind-sway
     vertex weights.
   - **Never author glTF keyframe `animations` or `skins` on static props.**
     Trees, bushes, and draped canopies/banners animate via ETGold's GPU vertex
     shader (`q3_foliage_sway.wgsl`), opted into per prop with `wind_sway = true`
     in `prop.toml` and per-vertex weights baked into `COLOR_0` on LOD0 only.
5. **Isolated paths** — never read or write the default `fs_homepath`.
   For authorized local runs use a fresh temporary `fs_homepath` and set
   `ETGOLD_HOMEPATH` to it for helper scripts. Read base assets and explicitly
   supplied HD archives read-only. Use `--hd off` for stock or replace it with
   `--hd on --hd-pack <path>` for an isolated HD archive. Leave local validation and playtests
   pending unless explicitly requested, per [AGENTS.md](../../../AGENTS.md).
6. **Mandatory Reference-First & Visual QA Gate (NEVER SKIP):**
   - For new models generate and inspect the dedicated `reference.png` turnaround
     before modeling. For a repair keep the established reference, footprint,
     mount, openings and material names unless the change calls for revising them.
   - **Never batch-approve props without inspecting every `preview.png`.** Open both
     `reference.png` and `preview.png` with an image viewer for EVERY prop and verify
     silhouette, proportion, texel sharpness, palette harmony, and zero artifacts.
7. **Geometry & Material Quality Guards (Zero Flicker, Zero Inside-Out Meshes, Zero Leaf Lines):**
   - **No inverted normals:** Always call `bmesh.ops.recalc_face_normals(bm, faces=bm.faces)`
     on every closed or tubular mesh (especially procedural tree trunks/branches).
     `blender_prop_lib.py` forces `use_backface_culling = True` on opaque materials during
     preview renders, and `validate_prop.py` rejects negative-volume or inward-facing shells.
   - **No coplanar Z-fighting:** Never place window frames, sills, lintels, trims, or decals
     on the exact same plane as wall/floor faces. Offset all proud trim `>= 1.5 u` outside
     the wall face (or cut clean non-overlapping jambs). The export helper's
     0.3 u separation only handles some same-facing, cross-material overlaps
     (`e2b04d9c`). It runs after the preview and skips collision. Inspect actual
     joins in both LODs, including same-material faces and adjacent map brushes.
   - **No alpha-card edge lines:** Alpha-masked foliage/leaf cards MUST use
     `tex.extension = "EXTEND"` (`CLAMP_TO_EDGE` in glTF) AND keep a `>= 2 px` transparent
     border on all non-stem edges so mipmapping/UV edge sampling never draws lines out of leaves.
   - **Enterable buildings** — set `[prop].enterable = true`. Use the
     [building and interior checks](./references/buildings-and-interiors.md)
     for floors, foundations, stairs, ladders and furnishings before export.
   - **Consistent biome palette for foliage/nature:** All trees, bushes, ferns, and ground
     plants on a map MUST share one documented biome color palette (consistent hue/value/
     saturation range for greens and bark; reserve higher saturation strictly for small
     flower/accent details). Never author foliage textures using crude uniform procedural
     dots/blobs. Use recognizable botanical forms and inspect cutouts against both
     light and dark backgrounds at full and reduced sizes.

## Standalone prop layout

```text
maps/<map_name>/props/<prop_name>/
├── prop.toml               # Manifest: map, dimensions, materials (vfs vs original), collision/LOD flags
├── reference.png           # Multi-view turnaround (local, gitignored)
├── build.py                # Deterministic Blender Python script (geometry, UVs, col_*, LOD1, preview, GLB)
├── textures/               # OPTIONAL: 100% original generated textures only (albedo, _n, _orm)
├── preview.png             # 3/4, −Y, +X, rear/collision (local, gitignored)
├── preview_lod1.png        # Matching views when LOD1 is included (local, gitignored)
├── <prop_name>.glb         # Exported LOD0 GLB (no copyrighted images embedded)
└── <prop_name>_lod1.glb    # Exported LOD1 GLB (recommended for buildings, trees, rocks, large props)
```

Start from [starter_prop.toml](./examples/starter_prop.toml) and
[starter_build.py](./examples/starter_build.py).

## Pipeline Steps

### Step 1: Plan Dimensions, Archetype, and Texture Strategy

1. Identify the owning map, prop stem (`snake_case`), mount and runtime model paths.
   Read its palette and look at a neighboring asset for scale, contrast and wear.
   Establish the closest viewing distance, frequency of reuse and defining outline.
   Prioritize faces players see on approach, including backs and undersides on open routes.
2. Read the relevant references as needed:
   - [W:ET Aesthetic & Scale Guide](./references/wet-aesthetic-and-scale.md) —
     player/vehicle/doorway dimensions, texel density, silhouette & poly budgets.
   - [Iron Valley Props Reference](./references/iron-valley-props.md) — exact
     footprints, orientations and registration for Iron Valley.
   - [Texture & Material Rules](./references/texture-and-material-rules.md) —
     VFS referencing, HD pack resolution, PBR maps, and copyright guards.
3. Search stock W:ET textures (and check HD pack availability) **before**
   deciding to generate any custom texture:
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py list --query wood --hd off
   python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py sheet \
     --query wood --hd off --out /tmp/etgold-prop-cache/wood_sheet.png
   ```
   Inspect `/tmp/etgold-prop-cache/wood_sheet.png` directly in an image viewer to pick
   the most authentic stock material paths.
4. Decide per material slot:
   - **Reuse stock/HD texture (preferred):** Record the normalized extensionless
     VFS path (e.g. `textures/castle_wood/cwood_c10`) in `prop.toml`. At runtime
     ETGold resolves this through the VFS, automatically using `z_etgold_hd_v1.pk3`
     when the HD pack is enabled and falling back cleanly to `pak0.pk3` (or the
     material's `baseColorFactor` when `pak0.pk3` is absent).
   - **Generate original texture (only when no stock texture fits):** Plan a
     power-of-two (`256`, `512`, or `1024`) original albedo + optional `_n` /
     `_orm` under `maps/<map_name>/props/<prop_name>/textures/`.

### Step 2 — Reference turnaround

For a new asset, use the available image generator to create a neutral 3/4, front
and side turnaround. Save `reference.png` beside the source. Include dimensions,
front axis, materials, support points and the map's setting. Historical photos
can inform the brief. Include the local biome and palette in the optional prompt helper.

```bash
python3 .agents/skills/etgold-prop-pipeline/scripts/gen_reference.py \
  --map <map_name> --prop <prop_name> --prompt-only \
  --desc "<setting, materials, details>" --size "<L>x<W>x<H>u" \
  --notes "<front axis, number and positions of major parts, wear, palette>"
```

Inspect `reference.png` with an image viewer and verify the silhouette, WWII era
authenticity, and proportions before writing geometry. Resolve inconsistent details
against the map and dimensions. Correct a misleading sheet before using it as a target.

### Step 3: Extract Preview Textures & Generate Original Textures (If Needed)

1. For every **stock VFS texture** you selected, extract read-only preview copies
   into `/tmp/etgold-prop-cache/<prop_name>/` from the chosen archive:
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py extract \
     textures/town_wood/wood_c01 textures/metals_sd/detail_b \
     --hd off \
     --out-dir /tmp/etgold-prop-cache/<prop_name> \
     --manifest /tmp/etgold-prop-cache/<prop_name>/textures.json
   ```
   `textures.json` provides each texture's local preview path, source (`hd` or
   `stock`), dimensions, `has_alpha`, and average sRGB color for the GLB fallback
   `baseColorFactor`.
2. For any **original texture** (only when stock textures do not cover it):
   - Generate a 100% original albedo image (via Python/Pillow procedural synthesis,
     Blender bake, or `image-generator` / `agy` / `codex`) and save it to
     `maps/<map_name>/props/<prop_name>/textures/<slot>_albedo.png`.
   - Prefer baked or authored relief and roughness. For surfaces where brightness
     tracks height, the following produces **draft** normal and ORM maps. Inspect
     them using [material checks](./references/texture-and-material-rules.md).
     Write to a scratch directory first because the helper also rewrites albedo.
     ```bash
     python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py generate-pbr \
       maps/<map_name>/props/<prop_name>/textures/<slot>_albedo.png \
       --out-dir /tmp/etgold-prop-cache/<prop_name>/draft \
       --size 512 --roughness 0.85 --metallic 0.0 --normal-strength 1.4
     ```

### Step 4: Model, UV, Collide, and Texture in Blender (`build.py`)

Write `maps/<map_name>/props/<prop_name>/build.py` importing
[blender_prop_lib.py](./scripts/blender_prop_lib.py):

1. Call `prop_lib.reset_scene()`.
2. Build clean, readable W:ET-style geometry matching `reference.png` in id Tech 3
   Z-up coordinates (`origin = (0, 0, 0)` on the ground):
   - Follow the [construction guide](./references/wet-aesthetic-and-scale.md#build-for-the-viewing-distance).
     Resolve silhouette and negative space before adding joints, trim or texture detail.
     Use [blender_mesh_kit.Acc](./scripts/blender_mesh_kit.py) to group repeated
     parts by material while keeping collision and separately moving parts distinct.
   - Use the [triangle budgets](./references/wet-aesthetic-and-scale.md#4-polycount--lod-budgets)
     for the prop class. Favor the lower end for densely repeated assets.
3. Unwrap UVs at consistent W:ET texel density (`apply_box_uv(..., units_per_tile=128.0)`
   for architectural surfaces, `64.0` for small props, or custom face UVs for trim).
4. Add convex collision nodes with `add_col_box(...)` / `add_col_hull(...)` using
   the proper surface keyword (`col_wood_*`, `col_metal_*`, `col_roof_*`,
   `col_ladder_*`, etc.). Keep doorways `>= 80 x 112` units and stairs `<= 16`
   unit risers. Solid hulls must hug what players see; use `clip=True`
   (`col_clip_*`, movement only) for the volume around railings, ladders, braces
   and other see-through parts (ladder pieces keep the `ladder` keyword).
5. **Optional wind sway (trees, bushes, draped netting/banners only):**
   - Set `wind_sway = true` in `prop.toml` only for props that should move in
     weather wind (leave omitted/`false` for buildings, rocks, crates, railcars).
   - In `build.py` on **LOD0 movable meshes only** (never trunks, poles,
     collision meshes, or LOD1), bake per-vertex weights into `ETGOLD_SWAY`
     (exported automatically as glTF `COLOR_0`, where `R` = sway weight `0..1`,
     `G` = optional flutter phase `0..1`, `B = 0`, `A = 1`):
     - Trees / bushes: `prop_lib.apply_foliage_sway_weights(canopy_obj, z_min=..., z_max=..., radius_min=..., radius_max=...)`
     - Draped netting / tarps / banners: `prop_lib.apply_canopy_sway_weights(net_obj, anchor_points=[...])`
     - Custom curves: `prop_lib.apply_sway_weights(obj, weight_fn, phase_fn=...)`
   - Rigid mechanical motion (e.g. a rotating radar head) is separate from wind
     sway: place the rotating assembly under a distinct named glTF child node
     (never glTF keyframe animations) so the client can drive its `Transform`.
6. Assign materials:
   - Stock/HD textures: `make_vfs_material(vfs_path, fallback_srgb=..., preview_image_path=...)`
     (loads `/tmp` preview texture for Blender rendering, automatically strips it
     before GLB export).
   - Original textures: `make_original_material(name, albedo_path, normal_path=..., orm_path=...)`
     (embeds original PBR textures inside the `.glb`).
7. Render the 2×2 verification sheet (`preview.png`) **while preview textures are
   attached**, then call `export_glb(lod0_path, include_collision=True)` (which
   strips preview-only stock images before writing the committed `.glb`).
8. Where LOD1 is needed, rebuild the simplified version with preview materials,
   render `preview_lod1.png` with `show_collision_panel=False`, then export
   `<prop_name>_lod1.glb` (`include_collision=False`, ~20–40% of LOD0 triangles,
   zero `col_*` nodes and zero sway weights).
   Preserve the pivot, base contact, visible openings and canopy tiers. Compare
   both LODs against the same backdrop. If only distant trees turn pale, compare
   mesh and impostor shading before retinting textures (`1e02432f`). Keep trunks
   single-sided and reserve double-sided shading for thin cards (`21a813ad`).

For the standalone starter, export with Blender headless. Existing kits may have their own entry point.
```bash
blender --background --python maps/<map_name>/props/<prop_name>/build.py -- \
  --preview-manifest /tmp/etgold-prop-cache/<prop_name>/textures.json
```

### Step 5: Validate and Visually Inspect

1. **Only when local validation is explicitly requested**, use the GLB validator
   on a directory containing both the manifest and exported models. For Dublon's
   split layout the map provides `maps/dublonisland/props/validate_kit.py --verbose`
   which stages the kit in `/var/tmp/dublon_validate` and replaces per-prop staging
   directories. Check that scratch location before use. For a standalone prop
   use the following command.
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/validate_prop.py \
     maps/<map_name>/props/<prop_name>
   ```
   Read the report, including warnings and skipped checks. Target zero errors
   and zero geometry/material warnings. Confirm both expected LODs are present
   even if the validator reports success with only LOD0.
   - Zero copyrighted textures embedded in `.glb`
   - All `GlbLimits::runtime_prop()` caps satisfied
   - Valid convex `col_*` hulls in LOD0 and zero `col_*` in LOD1
   - **Zero inverted normals / inside-out closed or tubular shells**
   - **Zero coplanar Z-fighting warnings** (windowsills, door frames, trims)
   - **Zero alpha-card edge-bleed warnings** (`CLAMP_TO_EDGE` + clean transparent margins)
   - Compare Z-up bounds with the mount and intended dimensions. The enterable
     check only warns on shallow minimum Z. Inspect the actual floor and skirt
     hulls, entry heights and terrain fit separately.
2. Open **BOTH** `reference.png` and `preview.png` in an image viewer for EVERY prop and compare
   silhouette, proportions, biome color-palette harmony, UV alignment, material contrast,
   backface-culled solidity (no see-through trunks!), and collision hulls.
   For LOD pairs, compare the `-Y` and `+X` elevations in both preview sheets.
   Check framing and ground contact before comparing outlines. Reduce both to
   the expected on-screen size and look for a changing footprint, filled gaps,
   disappearing bands or a jump in brightness. At full size look for stretched
   grain, missing backs and detached hardware. A fallback-color preview can
   establish shape only. Fix the source, regenerate the affected views and inspect
   again before propagating a defect across a kit.
3. Share the reference and preview for review. Identify the exported paths,
   where the map uses them and which validation or in-engine checks remain pending.
