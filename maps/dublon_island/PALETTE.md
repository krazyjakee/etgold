# Dublon Island — Shared South Pacific Biome Color Palette

All terrain PBR textures, GPU ground grass tints, foliage `.glb` textures, skybox, ocean water, and architecture on `dublon_island` MUST adhere to this shared palette so the entire island reads as one cohesive 2003 W:ET Pacific world.

## 1. Sky & Ocean Horizon (Lovely Blue Tropical Day)
| Element | Target Hex | Linear / sRGB Notes |
| --- | --- | --- |
| Sky Zenith | `#1E6FD9` | Rich clear cobalt tropical zenith |
| Sky Mid-Dome | `#4FA3E8` | Bright late-morning cerulean blue |
| Sky Horizon Band | `#A8D8F5` | Warm-cool pale azure horizon (matches `[world.skybox_3d.fog] color = [0.64, 0.84, 0.96]`) |
| Trade-Wind Clouds | `#F5F8FC` / `#C7DDF0` | Crisp sunlit cumulus tops, cool sky-blue undersides |
| Shallow Coral Lagoon | `#2BA6A8` | Translucent turquoise over white coral sand (`Z = -96..0`) |
| Deep Truk Lagoon & Horizon Sea | `#0E4D7A` → `#1E6A9E` | Deep cobalt-teal open sea matching both `[[world.water]]` and `[world.skybox_3d]` ocean ring |

## 2. Terrain Materials (No Polka-Dot Pebbles — Painterly/Photographic Seamless `1024²`)
| Channel | Material | Target Base Hex | Visual Style |
| --- | --- | --- | --- |
| `R` (0) | `terrain/coral_sand` | `#D4C6A8` → `#BFB08F` | Warm sun-bleached crushed coral sand with subtle wind ripples & fine shell grit (no dark speckled dots) |
| `G` (1) | `terrain/tropical_jungle` | `#3A4E26` → `#2B3D1C` | Rich damp dark olive-moss jungle floor, fallen fronds, earthy soil patches |
| `B` (2) | `terrain/volcanic_basalt` | `#3F3D39` → `#2C2B29` | Weathered charcoal-brown columnar volcanic basalt rock with subtle damp moss creases |
| `A` (3) | `terrain/laterite_mud` | `#7A5638` → `#5E422B` | **Muted damp volcanic earth / compacted clay roadbed** with subtle tire/foot rut variation and fine dirt grain (NO bright neon orange, NO uniform round pebbles!) |

## 3. Cohesive Tropical Plant Life Palette (Trees, Palms, Ferns, Bushes & GPU Grass)
All foliage species MUST stay within this unified olive-emerald value & hue band (Hue `78°–122°`, Saturation `30%–52%`, Value `24%–52%`):

| Role | Target Hex Range | Notes |
| --- | --- | --- |
| Deep Shaded Foliage Base | `#1F3316` – `#2B421D` | Banyan/breadfruit inner crown, fern stems, mangrove shade |
| Primary Mid-Canopy Green | `#385723` – `#496B2B` | Shared main green across coconut fronds, breadfruit, banyan, bamboo, banana, sword ferns |
| Sunlit Frond / Tip Highlights | `#5C7D34` – `#6E8F3E` | Warm sunlit leaf tips (never neon/acid green!) |
| Dry / Sun-Bleached Dead Fronds | `#87774B` – `#9E8D5C` | Occasional hanging dead palm fronds & coastal beach sedge tips |
| Tree & Palm Bark | `#5B4E3F` – `#756857` | Weathered fibrous grey-brown tropical bark (consistent across palms, breadfruit, banyan, mangroves) |
| **Flower Accent Exception ONLY** | `#D93B3B` / `#E8A838` | Small hibiscus blossoms ONLY — keep `< 5%` of bush surface area! |

## 4. Architecture & Fortifications
- **Weathered Board-Formed Concrete:** `#7C7D76` – `#94958C` with damp tropical moss/algae staining (`#445435`) near ground & tunnel mouths.
- **Pre-War Nanyo-cho Stucco / Timber:** Warm weathered cream stucco (`#CFC7B4`), dark creosote/teak structural timber (`#4A3B2C`), rusted dark corrugated steel roofs (`#4D4A46` with `#6E442F` rust streaks).
