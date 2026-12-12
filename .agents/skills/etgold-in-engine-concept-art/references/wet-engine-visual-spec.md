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

The temperate examples below suit Iron Valley. For Dublon Island use its
[palette](../../../../maps/dublonisland/PALETTE.md), coral sand, basalt, layered
tropical vegetation and lagoon continuing to the skybox horizon. Match each
map's actual shorelines, architecture, tree silhouettes and surface materials.

- **Diffuse-Driven Matte Palette:** Slightly gritty, desaturated wartime European colors — weathered grey limestone, chalky cream stucco with dark brown timber framing, matte terracotta clay and grey slate roof tiles, weathered dark planks, oxidized dark steel, dusty burlap sandbags. Avoid glossy modern PBR highlights or hyper-saturated colors.
- **Texel density** should suggest repeating `256×256`–`512×512` architectural tiles. Keep masonry courses level, roof tiles aligned to the pitch and timber grain running along each beam. Break conspicuous repeats at corners, plinths and changes of use.
- **Terrain** should show the shape of a ridge or valley before its surface detail. Blend local layers along slope, drainage and traffic. Show a cut bank and shoulder on a hillside road, silt where a stream slows, or a damp margin at the waterline. Keep the travelled core legible.
- **Water:** Classic simple tiled rippling river water shader (flat plane with subtle scrolling ripple texture and modest sky reflection — never photorealistic ray-traced water).

## 4. Foliage
- **Trees:** Faceted low-poly tapered bark trunks fitted with visibly intersecting flat alpha-cutout tiered pine bough cards or broadleaf foliage planes (classic W:ET `radar` / `fueldump` trees), never individual hyper-detailed leaves or lush photorealistic canopies.
- **Understory and grass** should form patches between groups of trees. Vary crown outline, lean and age within groups. In a tropical grove use broken palm fans and understory pockets. On dry slopes let bare ground dominate.

## 5. Lighting, Directional Shadows & Atmosphere
- **Directional sunlight** follows the compiled map. Iron Valley (`7ebb31a8`)
  uses `[0, 0.643, -0.766]`. The sun is due south at 50° elevation and
  shadows point north across the east–west valley. Looking east places the
  sun on the right. Looking west puts it on the left.
- **Ambient fill** follows the authored ambient color. Keep shadowed interiors
  readable without glowing walls, white foliage or glossy ground.
- **Atmosphere** follows the sky shader, weather and any authored fog. Preserve
  distant color and silhouette contrast. Keep horizon haze off nearby ground
  and water. Avoid cinematic volumetric rays.

## 6. Hard Negative Checklist (Must Never Appear)
- No HUD, health/ammo counters, minimap, compass, chat, or killfeed.
- No first-person gun, weapon barrel, player hands, or center crosshair.
- No UI labels, map pins, capture-point floating icons, or watermarks.
- No photorealistic UE5/CryEngine foliage, puddles, or volumetric cinema lighting.
- No concept-art brushstrokes, inked outlines, or parchment borders.
