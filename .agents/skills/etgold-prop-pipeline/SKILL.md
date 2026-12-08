---
name: etgold-prop-pipeline
description: >-
  End-to-end Blender + Python pipeline for authoring Wolfenstein: Enemy Territory
  (ETGold) static map props with authentic 2003 W:ET look and feel. Use when the
  user asks to create, model, texture, or upgrade a map prop (e.g. for Iron Valley
  under maps/ironvalley/props/) via reference image generation (agy or codex CLI),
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

1. **Map ownership:** Every prop belongs to a map and lives in
   `maps/<map_name>/props/<prop_name>/`. For this repository's showcase world,
   default to **`maps/ironvalley/props/<prop_name>/`** unless the user names
   another map.
2. **Never commit copyrighted game assets:**
   - Never copy or commit `*.pk3`, `*.tga`/`*.jpg`/`*.png` extracted from
     `pak0.pk3` or `z_etgold_hd_v1.pk3`, or embed copyrighted W:ET / HD-pack
     pixels inside a committed `.glb`.
   - Reuse original textures strictly by **VFS path reference** (normalized
     extensionless path such as `textures/props/box_m01` set as the glTF
     material name + `extras.etgold_vfs_texture`). Temporary preview extracts go
     only in `/tmp/etgold-prop-cache/` and are stripped before GLB export.
   - Only 100% original textures created for the prop may live in
     `maps/<map_name>/props/<prop_name>/textures/` and be embedded in `.glb`.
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
     into multiple convex pieces).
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
5. **Isolated paths:** Never write to `~/.etgold`. Read `pak0.pk3` and
   `z_etgold_hd_v1.pk3` strictly read-only.
6. **Mandatory Reference-First & Visual QA Gate (NEVER SKIP):**
   - **Never skip `reference.png`.** Even when historical photos exist, generate a
     dedicated prop turnaround `reference.png` (Step 2) BEFORE writing `build.py`.
   - **Never batch-approve props without inspecting every `preview.png`.** Open both
     `reference.png` and `preview.png` via `read_file` for EVERY prop and verify
     silhouette, proportion, texel sharpness, palette harmony, and zero artifacts.
7. **Geometry & Material Quality Guards (Zero Flicker, Zero Inside-Out Meshes, Zero Leaf Lines):**
   - **No inverted normals:** Always call `bmesh.ops.recalc_face_normals(bm, faces=bm.faces)`
     on every closed or tubular mesh (especially procedural tree trunks/branches).
     `blender_prop_lib.py` forces `use_backface_culling = True` on opaque materials during
     preview renders, and `validate_prop.py` rejects negative-volume or inward-facing shells.
   - **No coplanar Z-fighting:** Never place window frames, sills, lintels, trims, or decals
     on the exact same plane as wall/floor faces. Offset all proud trim `>= 1.5 u` outside
     the wall face (or cut clean non-overlapping jambs).
   - **No alpha-card edge lines:** Alpha-masked foliage/leaf cards MUST use
     `tex.extension = "EXTEND"` (`CLAMP_TO_EDGE` in glTF) AND keep a `>= 2 px` transparent
     border on all non-stem edges so mipmapping/UV edge sampling never draws lines out of leaves.
   - **Enterable buildings (`enterable = true` in `prop.toml`):** Always author an explicit
     solid ground-floor slab raised `+12..+24 u` above `z = 0` (with entry steps/ramps) AND a
     solid foundation skirt extending down to `z = -24..-32 u` so buildings never float on mild
     terrain slopes and terrain never pokes through the interior floor!
   - **Consistent biome palette for foliage/nature:** All trees, bushes, ferns, and ground
     plants on a map MUST share one documented biome color palette (consistent hue/value/
     saturation range for greens and bark; reserve higher saturation strictly for small
     flower/accent details). Never author foliage textures using crude uniform procedural
     dots/blobs — use `image-generator` or painterly high-detail botanical textures and inspect
     tiled previews before embedding.

## Prop Directory Layout

```text
maps/<map_name>/props/<prop_name>/
├── prop.toml               # Manifest: map, dimensions, materials (vfs vs original), collision/LOD flags
├── reference.png           # Multi-view concept/turnaround sheet (from agy or codex CLI; local, gitignored)
├── build.py                # Deterministic Blender Python script (geometry, UVs, col_*, LOD1, preview, GLB)
├── textures/               # OPTIONAL: 100% original generated textures only (albedo, _n, _orm)
├── preview.png             # 2x2 Blender headless verification render (3/4, front, side, collision/top; local, gitignored)
├── <prop_name>.glb         # Exported LOD0 GLB (no copyrighted images embedded)
└── <prop_name>_lod1.glb    # Exported LOD1 GLB (recommended for buildings, trees, rocks, large props)
```

Start from [starter_prop.toml](./examples/starter_prop.toml) and
[starter_build.py](./examples/starter_build.py).

## Pipeline Steps

### Step 1: Plan Dimensions, Archetype, and Texture Strategy

1. Confirm target map (default: `ironvalley`) and prop name (`snake_case`).
2. Read the relevant references as needed:
   - [W:ET Aesthetic & Scale Guide](./references/wet-aesthetic-and-scale.md) —
     player/vehicle/doorway dimensions, texel density, silhouette & poly budgets.
   - [Iron Valley Props Reference](./references/iron-valley-props.md) — exact
     footprints, orientations, and existing 19 prop archetypes for Iron Valley.
   - [Texture & Material Rules](./references/texture-and-material-rules.md) —
     VFS referencing, HD pack resolution, PBR maps, and copyright guards.
3. Search stock W:ET textures (and check HD pack availability) **before**
   deciding to generate any custom texture:
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py list --query wood --hd auto
   python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py sheet \
     --query wood --hd auto --out /tmp/etgold-prop-cache/wood_sheet.png
   ```
   Inspect `/tmp/etgold-prop-cache/wood_sheet.png` directly (`read_file`) to pick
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

### Step 2: Generate Reference Image (`agy` or `codex` CLI) — MANDATORY GATE

**Do NOT skip this step.** Generate a clean orthographic + 3/4 turnaround reference image saved to
`maps/<map_name>/props/<prop_name>/reference.png` **before** writing any Blender geometry. Historical
photos are great context for your prompt, NOT a substitute for a clean multi-view prop turnaround.

- **Option A — Inside an active Antigravity session (preferred when available):**
  Build the exact prompt using `--prompt-only`, then invoke the `image-generator`
  subagent with that prompt and save the output to `reference.png`:
  ```bash
  python3 .agents/skills/etgold-prop-pipeline/scripts/gen_reference.py \
    --map ironvalley --prop <prop_name> \
    --desc "<WWII W:ET prop description, materials, details>" \
    --size "<L>x<W>x<H>u" --prompt-only
  ```
- **Option B — External CLI (`agy` or `codex`):**
  ```bash
  python3 .agents/skills/etgold-prop-pipeline/scripts/gen_reference.py \
    --backend agy \
    --map ironvalley --prop <prop_name> \
    --desc "<WWII W:ET prop description, materials, details>" \
    --size "<L>x<W>x<H>u" \
    --out maps/ironvalley/props/<prop_name>/reference.png
  ```
  Swap `--backend codex` to run via `codex exec` instead (or `--backend auto` to
  pick whichever CLI is available).

Inspect `reference.png` with `read_file` and verify the silhouette, WWII era
authenticity, and proportions before writing geometry.

### Step 3: Extract Preview Textures & Generate Original Textures (If Needed)

1. For every **stock VFS texture** you selected, extract read-only preview copies
   into `/tmp/etgold-prop-cache/<prop_name>/` (automatically prefers the HD pack
   when enabled, falling back to `pak0.pk3`):
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py extract \
     textures/props/box_m01 textures/metals_sd/detail_b \
     --hd auto \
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
   - Convert to power-of-two and generate matching OpenGL `_n.png` and packed
     `_orm.png` (`R=AO, G=Roughness, B=Metallic`):
     ```bash
     python3 .agents/skills/etgold-prop-pipeline/scripts/et_textures.py generate-pbr \
       maps/<map_name>/props/<prop_name>/textures/<slot>_albedo.png \
       --out-dir maps/<map_name>/props/<prop_name>/textures \
       --size 512 --roughness 0.85 --metallic 0.0 --normal-strength 1.4
     ```

### Step 4: Model, UV, Collide, and Texture in Blender (`build.py`)

Write `maps/<map_name>/props/<prop_name>/build.py` importing
[blender_prop_lib.py](./scripts/blender_prop_lib.py):

1. Call `prop_lib.reset_scene()`.
2. Build clean, readable W:ET-style geometry matching `reference.png` in id Tech 3
   Z-up coordinates (`origin = (0, 0, 0)` on the ground):
   - Use crisp chamfers/bevels, recessed trim, structural framing, planks, rivets,
     and architectural plinths — avoid noisy high-poly subdivision blobs.
   - Keep polycounts authentic and performant (typically 150–1,500 tris for small/
     medium props; 1,500–8,000 tris for enterable buildings).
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
   - Original textures: `make_original_material(name, albedo_path, normal_path, orm_path, ...)`
     (embeds original PBR textures inside the `.glb`).
7. Render the 2×2 verification sheet (`preview.png`) **while preview textures are
   attached**, then call `export_glb(lod0_path, include_collision=True)` (which
   strips preview-only stock images before writing the committed `.glb`).
8. Build and export `<prop_name>_lod1.glb` (`include_collision=False`, simplified
   silhouette, ~20–40% of LOD0 triangles, zero `col_*` nodes, zero sway weights).

Run Blender headless:
```bash
blender --background --python maps/<map_name>/props/<prop_name>/build.py -- \
  --preview-manifest /tmp/etgold-prop-cache/<prop_name>/textures.json
```

### Step 5: Validate and Visually Inspect

1. Run the GLB & copyright validator:
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/validate_prop.py \
     maps/<map_name>/props/<prop_name>
   ```
   Confirm exit code `0` and **zero warnings** on:
   - Zero copyrighted textures embedded in `.glb`
   - All `GlbLimits::runtime_prop()` caps satisfied
   - Valid convex `col_*` hulls in LOD0 and zero `col_*` in LOD1
   - **Zero inverted normals / inside-out closed or tubular shells**
   - **Zero coplanar Z-fighting warnings** (windowsills, door frames, trims)
   - **Zero alpha-card edge-bleed warnings** (`CLAMP_TO_EDGE` + clean transparent margins)
   - Grounded bounds (`min_z` near `0`, or `<= -24u` foundation skirt + raised floor slab on
     `enterable = true` buildings) and expected dimensions in id Tech 3 Z-up
2. Open **BOTH** `reference.png` and `preview.png` (`read_file`) for EVERY prop and compare
   silhouette, proportions, biome color-palette harmony, UV alignment, material contrast,
   backface-culled solidity (no see-through trunks!), and collision hulls.
   Iterate on `build.py` until the Blender preview matches the reference and W:ET
   aesthetic cleanly.
3. Share both `reference.png` and `preview.png` inline in chat using Markdown
   image syntax with `file://` absolute paths so the user can review immediately.
