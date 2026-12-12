---
name: etgold-in-engine-concept-art
description: >-
  Create HUD-free W:ET-style spectator concepts and visual targets for ETGold
  maps, landmarks, terrain, vegetation and prop placement. Use for aerial
  overviews, objective compositions and player-height environment studies.
---

# ETGold spectator concepts

Produce original, buildable scenes that look like crisp 2003 id Tech 3 spectator
views. Keep the era's angular geometry, matte materials and economical foliage.
Improve fidelity through accurate scale, recognizable construction, coherent light
and intentional placement. Label generated work as concept art in the handoff.
Only call an actual engine capture a screenshot.

## Establish the scene

1. Read the map brief and available sources under `maps/<map>/`. Check `README.md`,
   `PALETTE.md`, coordinates, `pack.toml`, the map generator and existing views or
   prop previews where present. For Iron Valley use `crates/etgold-modkit/src/showcase.rs`
   and its `showcase/` modules. For pack maps follow `trenchbroom_map` in
   `[world]` and resolve `[world.sun]` over the worldspawn defaults.
   Use the user's references and requested changes.
2. Identify the visible route, elevations, crossing count, facing of entrances,
   distinctive rooflines, vegetation and scale anchors. Record what must remain
   fixed and what the concept is proposing. When a map is new, infer the missing
   design choices from the brief and disclose important assumptions.
3. Fix the biome, base materials, weather, sky, water, sun and distance fog across
   the set. Follow the [visual specification](./references/wet-engine-visual-spec.md).
   For `EgwSunLight.direction`, light travels **along** the vector. On level ground
   the horizontal components point along the shadow. Reproject into each camera
   view when turning around. Separate skybox fog from playable-world haze
   and keep the miniature vista outside the navigable layout.

## Compose only the requested views

Use the [prompt templates](./references/prompt-templates.md). Pick the view that
answers the design question. For a set, establish the layout first and reuse the
approved view or existing map image as a spatial reference where available.

| View | Free spectator camera, nominal 90° FOV | What the image must communicate |
| --- | --- | --- |
| Bird's-eye | High, 35–55° down | Trace the road, ridge or watercourse between territories. Show correct junctions, bridge landings and compound footprints. |
| Landmark | Elevated three-quarter, 10–25° down | Fit the whole area. Separate the main silhouette from the backdrop, reveal its entrance and show how routes and cover connect. |
| Approach / detail | Near standing eye level, roughly level | Show how a person would enter, what supports each prop, and where road, bank, grass and structure meet. Include a familiar scale cue. |

Frame a clear subject, a quiet area around it and a recognizable distant anchor.
Choose enough detail for the viewing distance. Reserve the strongest local contrast
for the destination or material boundary under study. Keep the scene readable
without labels.

## Generate, inspect and deliver

- Use the available image generation tool for 16:9 concepts. For an existing
  composition, condition the edit on the supplied image and specify which camera,
  topology and silhouettes must stay fixed. Preserve original sources.
- Inspect **every** image using the available image viewer. At thumbnail size
  trace the route and identify the landmark. At full size inspect contacts,
  openings, supports, plant silhouettes, texture scale and repeated details.
  Compare adjacent views for mirrored terrain, extra crossings, changed props
  and inconsistent weather. Apply the [exclusions](./references/wet-engine-visual-spec.md)
  to every frame, especially the edges.
- Correct a failed shot with a targeted edit naming the defect and the features
  to preserve. Reinspect it before delivery. If a required view or constraint
  remains unresolved, identify it explicitly.
- Save accepted images in `maps/<map>/concept_art/` with numbered descriptive
  stems such as `01_birdseye_valley`, `02_landmark_mill`, `03_approach_mill`.
  Use the actual image format and avoid overwriting earlier work. Provide inline
  images and clickable file links with brief captions identifying the view and
  relevant design choice.
