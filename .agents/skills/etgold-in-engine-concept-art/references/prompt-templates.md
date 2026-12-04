# In-Engine Spectator Concept Art Prompt Templates

Fill in the `[BRACKETED]` placeholders from the map's documentation and world-compile source, keeping lighting direction and visual style identical across every shot in a batch.

---

## Template A: Bird's-Eye Spectator View (Aerial Overview)

```text
Generate a 16:9 widescreen authentic 2003 PC video game in-engine spectator screenshot with filename stem `<FILE_STEM>`.

CRITICAL STYLE REQUIREMENT — REAL 2003 WOLFENSTEIN: ENEMY TERRITORY (id Tech 3) FREE-FLY SPECTATOR SCREENSHOT:
This must NOT look like modern AAA photorealism, NOT like Unreal Engine 5, and NOT like painterly concept art. It must look 100% like an actual raw in-engine free-fly spectator screenshot captured inside the 2003 PC game "Wolfenstein: Enemy Territory" (Splash Damage, id Tech 3 engine, matching stock maps like radar, goldrush, fueldump, and railgun) running the map "<MAP_NAME>".

Pure Spectator Mode (cg_draw2D 0, cg_drawGun 0):
- STRICTLY NO HUD, NO minimap, NO compass, NO text, NO numbers, NO floating icons, NO crosshair, NO first-person weapon viewmodel, NO player hands, NO borders, NO watermarks.

2003 id Tech 3 Rendering Characteristics:
- Raw crisp OpenGL 2003 game graphics: ZERO depth-of-field, ZERO bokeh, ZERO film grain, ZERO lens flare, ZERO modern PBR glossy wetness, ZERO painterly brushstrokes.
- Low-poly BSP brush buildings with crisp 90-degree edges, simple recessed rectangular windows, pitched tiled roofs, and visibly faceted concrete bridges, bunkers, watchtowers, and sandbags.
- Tiled matte 256x256–512x512 diffuse textures in a slightly desaturated 1944 European wartime palette; vertex-blended heightfield terrain (gravel/dirt roads, matte olive grass, grey rock slopes); classic simple tiled scrolling river water plane.
- Authentic 2003 W:ET foliage: low-poly trunks with visibly intersecting flat alpha-cutout pine and broadleaf foliage cards (like W:ET radar/fueldump trees).

Camera & Scene Layout (Bird's-Eye Spectator View):
- Elevated noclip spectator camera (`<PITCH_DESC>`, wide 90-degree Quake 3 FOV) overlooking <SECTOR_OR_MAP_DESCRIPTION>.
- <LANDMARK_AND_GEOGRAPHY_BULLETS>

Lighting & Atmosphere:
- Warm late-afternoon directional sunlight coming from the <SUN_DIRECTION> casting crisp, clean directional shadows toward the <SHADOW_DIRECTION> from ridges, buildings, bridges, vehicles, and alpha-card trees.
- Cool grey-slate baked lightmap ambient fill in shadows.
- Authentic 2003 id Tech 3 linear distance fog tinting the distant faceted pine-covered perimeter mountains into muted pale slate-blue beneath a classic painted 2003 European skybox.

Reply with the saved file path.
```

---

## Template B: Notable Area / Landmark Spectator View (Objective Framing)

```text
Generate a 16:9 widescreen authentic 2003 PC video game in-engine spectator screenshot with filename stem `<FILE_STEM>`.

CRITICAL STYLE REQUIREMENT — REAL 2003 WOLFENSTEIN: ENEMY TERRITORY (id Tech 3) FREE-FLY SPECTATOR SCREENSHOT:
This must NOT look like modern AAA photorealism, NOT like Unreal Engine 5, and NOT like painterly concept art. It must look 100% like an actual raw in-engine free-fly spectator screenshot captured inside the 2003 PC game "Wolfenstein: Enemy Territory" (Splash Damage, id Tech 3 engine, matching stock maps like radar, goldrush, fueldump, and railgun) running the map "<MAP_NAME>".

Pure Spectator Mode (cg_draw2D 0, cg_drawGun 0):
- STRICTLY NO HUD, NO minimap, NO compass, NO text, NO numbers, NO floating icons, NO crosshair, NO first-person weapon viewmodel, NO player hands, NO borders, NO watermarks.

2003 id Tech 3 Rendering Characteristics:
- Raw crisp OpenGL 2003 game graphics: ZERO depth-of-field, ZERO bokeh, ZERO film grain, ZERO lens flare, ZERO modern PBR glossy wetness, ZERO painterly brushstrokes.
- Crisp low-poly BSP brush architecture: sharp 90-degree edges on stone/concrete walls, thick enterable doorways, recessed dark window bays, chunky wooden rafters, faceted curves on sandbag stacks, crates, barrels, watchtowers, bunkers, and low-poly WW2 vehicles.
- Tiled matte 256x256–512x512 diffuse textures in W:ET's desaturated European wartime palette; vertex-blended dirt/cobble/grass/rock terrain; classic simple tiled river water plane (where water is visible); intersecting alpha-cutout pine and oak foliage cards.

Camera & Scene Framing (Notable Area Spectator View — Frame the Whole Special Area & Objectives):
- Elevated three-quarter free-fly spectator camera (`15°–25°` downward pitch, wide 90-degree Quake 3 FOV) positioned on <VANTAGE_POINT> so the ENTIRE <LANDMARK_NAME> compound, its capture objectives, cover positions, and approach roads are clearly framed inside the shot.
- <OBJECTIVE_AND_ARCHITECTURE_BULLETS>
- <BACKGROUND_VISTA_DESCRIPTION>

Lighting & Atmosphere:
- Warm late-afternoon directional sunlight coming from the <SUN_DIRECTION> casting crisp, hard-to-medium directional shadows across the ground, walls, cover, and vehicles toward the <SHADOW_DIRECTION>.
- Cool grey-slate baked lightmap ambient fill in shaded alcoves and interiors.
- Classic 2003 id Tech 3 linear distance fog washing distant low-poly wooded ridges and mountains into pale slate-blue against a painted 2003 skybox.

Reply with the saved file path.
```
