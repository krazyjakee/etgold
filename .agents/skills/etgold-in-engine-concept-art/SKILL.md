---
name: etgold-in-engine-concept-art
description: >-
  Generate authentic 2003 Wolfenstein: Enemy Territory (id Tech 3) in-engine
  spectator concept art for ETGold maps, covering both high-altitude bird's-eye
  spectator overviews and elevated spectator framing of notable landmark and
  objective areas with zero HUD or weapon viewmodels. Use when the user asks for
  in-engine W:ET-style map concept art, spectator-view target renders, or visual
  targets for map and landmark development.
---

# ETGold In-Engine Concept Art (W:ET Spectator View)

Generate target visual concepts that look like real **Wolfenstein: Enemy Territory (2003, id Tech 3 / Splash Damage)** in-engine spectator captures (`cg_draw2D 0`, `cg_drawGun 0`, free-fly spectator camera) rather than modern photorealistic renders or painterly illustrations.

## Hard Rules

1. **Pure spectator camera — zero UI or weapons:**
   - **NO** HUD panels, health/ammo bars, minimap, killfeed, compass, chat, or text labels.
   - **NO** first-person weapon viewmodel, player hands, gun barrel, or crosshair.
   - **NO** borders, letterbox bars, watermarks, or concept-art callouts.
2. **Authentic 2003 id Tech 3 engine fidelity (never modern UE5 or painterly art):**
   - Crisp angular BSP brush architecture (sharp 90° edges, recessed window bays, chamfered beams, faceted curves on sandbags, barrels, and arches).
   - Repeating matte diffuse textures (`256×256`–`512×512` feel), vertex-blended terrain splats, and crossed alpha-cutout foliage cards on low-poly tree trunks.
   - **Zero** cinematic depth-of-field, bokeh, film grain, lens flare, modern glossy PBR wetness, or painterly brushstrokes.
   - Read [W:ET Engine Visual Specification](./references/wet-engine-visual-spec.md) for full lighting, material, and foliage rules.
3. **Map-grounded accuracy:**
   - Before generating, inspect the target map's layout, territory coordinates, building roster, roads, bridges, and `EgwSunLight` settings (e.g. `maps/<map>/README.md` and `crates/etgold-modkit/src/showcase*.rs`).
   - Keep sun direction, directional shadow falloff, and linear distance fog consistent across every shot in a set.
4. **Canonical output & inline review:**
   - Save finished images under `maps/<map_name>/concept_art/` with numbered, descriptive filenames (`01_birdseye_*.jpg`, `05_landmark_*.jpg`, etc.).
   - Visually inspect every generated image via `read_file` before presenting. Reject and regenerate any image that drifts into painterly art, modern photorealism, or accidentally includes a HUD, crosshair, or weapon.
   - Embed all final images inline in chat using Markdown image syntax with `file://` absolute paths.

## Camera Archetypes

Choose the appropriate spectator camera mode (full templates in [Prompt Templates](./references/prompt-templates.md)):

### 1. Bird's-Eye Spectator View (Aerial Overview)
- **Purpose:** Depict the macro layout, sightlines, terrain ridges, river/road corridors, and territory relationships across the whole map or a multi-territory sector.
- **Camera:** High-altitude noclip spectator camera pitched downward (`35°–55°` pitch, wide `90°` Quake 3 FOV) showing clear spatial readability of roads, bridges, heightfield elevation, and compound footprints.

### 2. Notable Area / Landmark Spectator View (Objective Framing)
- **Purpose:** Frame an entire special area and its tactical objectives as an in-engine development target for level designers and prop artists.
- **Camera:** Elevated three-quarter free-fly spectator camera (`10°–25°` downward pitch, `90°` FOV) positioned on an approach rise or flanking ridge so the **entire** landmark compound, capture points, cover layout, and approach routes fit cleanly inside the frame.

## Workflow Steps

1. **Gather map ground truth:**
   - Read the map's documentation and world-compile source to extract exact territory positions, landmark architecture, vegetation mix, vehicle types, and `EgwSunLight` vector/color/ambient values.
   - Convert `EgwSunLight.direction` into a consistent camera-relative sun and shadow direction shared across the entire batch.
2. **Plan the shot list:**
   - Decide the exact set of **Bird's-Eye Spectator Views** and **Notable Area / Landmark Spectator Views**, ensuring every major objective/territory archetype is covered without duplicating angles.
   - Create the output directory `maps/<map_name>/concept_art/`.
3. **Compose prompts from templates:**
   - Follow [Prompt Templates](./references/prompt-templates.md) and enforce every item from [W:ET Engine Visual Specification](./references/wet-engine-visual-spec.md).
   - Explicitly specify `16:9` aspect ratio, authentic 2003 OpenGL / id Tech 3 rendering, exact sun/shadow angle, linear distance fog, and the strict **no HUD / no weapon / no crosshair / no text** constraint.
4. **Generate via `image-generator` subagents:**
   - Launch `image-generator` subagents in parallel batches (typically 4 at a time).
   - Note that `image-generator` writes outputs into the conversation artifact directory; copy verified files into `maps/<map_name>/concept_art/` with clean canonical filenames.
5. **Inspect and verify every image:**
   - Open every generated image with `read_file` and check:
     - Looks genuinely like a 2003 *Wolfenstein: Enemy Territory* in-engine spectator screenshot (not painterly, not UE5 photorealism).
     - Zero weapon viewmodel, zero player hands, zero HUD, zero crosshair, zero text/labels.
     - Matches the map's real structures, roads, bridges, and objective framing.
     - Consistent sun directional shadows and linear distance fog.
   - Regenerate any shot that fails a check before finalizing.
6. **Present inline:**
   - Embed all final images directly inline in the response using `![caption](file:///absolute/path/to/image.jpg)` alongside clickable file links.
