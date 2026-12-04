# Wolfenstein: Enemy Territory (2003, id Tech 3) Engine Visual Specification

Use this specification so generated concepts read unmistakably as raw in-engine **Wolfenstein: Enemy Territory** spectator screenshots (comparable to stock Splash Damage maps `radar`, `goldrush`, `fueldump`, `railgun`, `oasis`, and `battery` running at crisp modern widescreen resolution).

## 1. Engine Rendering Pipeline Look
- **API / Era:** 2003 OpenGL 1.4 / id Tech 3 (`q3map2` lightmaps + vertex lighting + dynamic sun shadows).
- **Optical Sharpness:** Completely crisp from foreground to background — **zero** depth-of-field, **zero** bokeh, **zero** chromatic aberration, **zero** film grain, **zero** lens flare, **zero** bloom/HDR glare, and **zero** painterly brushstrokes.
- **Anti-aliasing & Filtering:** Clean hard polygon edges with classic mipmapped trilinear diffuse textures.

## 2. Geometry & Polycount Signature
- **BSP Brush Architecture:** Crisp 90° edges on stone curbs, bridge parapets, bunker corners, loading platforms, and masonry buttresses; thick enterable doorways (`80 × 112` units); deep recessed rectangular window bays; pitched gables with chunky exposed timber rafters.
- **Props & Cover:** Visibly faceted low-poly geometry on stacked sandbag walls, wooden supply crates, metal Czech hedgehogs, wooden watchtowers, fuel drums, railway cars, and lattice radar dishes.
- **Vehicles & Characters:** Blocky 2003-era low-poly WW2 battle tanks (similar to the Churchill/Jaguar in `goldrush` and `fueldump`), canvas-topped military trucks, and simple low-poly soldier silhouettes when populating large battlefields.

## 3. Textures, Terrain & Water
- **Diffuse-Driven Matte Palette:** Slightly gritty, desaturated wartime European colors — weathered grey limestone, chalky cream stucco with dark brown timber framing, matte terracotta clay and grey slate roof tiles, weathered dark planks, oxidized dark steel, dusty burlap sandbags. Avoid glossy modern PBR highlights or hyper-saturated colors.
- **Texel Density:** Repeating `256×256`–`512×512` architectural tile feel (slight visible tiling across long walls and roof slopes is authentic).
- **Terrain:** Heightfield hills with smooth vertex-blended transitions between cobblestone/gravel roads, packed brown dirt, matte olive-green grass, and angular grey rock outcrops on steep slopes.
- **Water:** Classic simple tiled rippling river water shader (flat plane with subtle scrolling ripple texture and modest sky reflection — never photorealistic ray-traced water).

## 4. Foliage
- **Trees:** Faceted low-poly tapered bark trunks fitted with visibly intersecting flat alpha-cutout tiered pine bough cards or broadleaf foliage planes (classic W:ET `radar` / `fueldump` trees), never individual hyper-detailed leaves or lush photorealistic canopies.
- **Bushes & Grass:** Sparse low-poly crossed alpha-card shrubs and patchy ground-texture grass — avoid dense next-gen 3D grass carpets.

## 5. Lighting, Directional Shadows & Atmosphere
- **Directional Sunlight:** Match the map's `EgwSunLight` (for Iron Valley: warm late-afternoon ivory-gold sun from the upper-right / east-northeast casting clean, well-defined directional shadows toward the lower-left / west-southwest).
- **Ambient Fill:** Flat-ish cool slate-blue/grey lightmap ambient fill in shaded walls, doorways, and hillside hollows.
- **Atmosphere & Fog:** Classic id Tech 3 linear distance fog (`fogvars`) steadily desaturating distant pine ridges and faceted perimeter mountains into muted pale slate-blue/grey against a painted 2003 cloud skybox. Keep haze restrained and engine-authentic (no cinematic volumetric god-rays).

## 6. Hard Negative Checklist (Must Never Appear)
- No HUD, health/ammo counters, minimap, compass, chat, or killfeed.
- No first-person gun, weapon barrel, player hands, or center crosshair.
- No UI labels, map pins, capture-point floating icons, or watermarks.
- No photorealistic UE5/CryEngine foliage, puddles, or volumetric cinema lighting.
- No concept-art brushstrokes, inked outlines, or parchment borders.
