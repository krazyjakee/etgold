# Norddal | Layout

Use id Tech 3 coordinates throughout. East is +X, north is +Y, height is +Z and
32 units represent one metre. The main view looks north from the south ridge.
The train travels from right to left, toward Narvik. These are floor and route anchors. The spawn origins include player clearance.

## Ground and horizon

Reserve a 32,768 u square centred on the river. Use four 16,384 u square
heightfield tiles with 257 × 257 samples each, spacing 64 u. Start each tile
at X and Y of either −16,384 or 0. Share border samples. Use a Z range
of −512 to 4,608. Keep all play within X −8,192…12,800 and Y −6,144…7,168.
Turn players back naturally at the tunnel bends, forest ridges and ice falls.
The outer slopes and spruce forest form the skyline beneath the night sky. No ocean. The river is solid ice.

## Anchor points

| From west to east | X | Y | Z u | Connection |
|---|---:|---:|---:|---|
| Allied rear barracks | −6,144 | 1,024 | 1,664 | West fort or covered descent to river |
| West fort | −4,096 | 640 | 1,792 | Tunnel bend, north snow road and quarry stairs |
| West end of bridge | −2,880 | 0 | 1,792 | Last coach must clear here |
| River narrows | −512 | 4,608 | 64 | Snow road to telegraph hut |
| Bridge office | 0 | 0 | 1,408 | Midpoint of the inspection walk below the track |
| Frozen channel | 0 | 0 | 0 | Runs north–south, open under the middle bay |
| Telegraph hut | 1,792 | 4,608 | 512 | North bank, old snow road, stairs to snow shed |
| East end of bridge | 2,880 | 0 | 1,792 | Stairs to inspection walk and landing from ice route |
| Ice tunnel north mouth | 3,072 | −640 | 640 | Switchbacks to east landing, descent to river |
| Ice tunnel south mouth | 3,584 | −2,560 | 512 | Split toward tent camp or shaded river path |
| East watch hut | 4,096 | −768 | 1,664 | Overlooks one bend, access to bridge and ice trail |
| Tent camp | 4,352 | −4,096 | 576 | Wood stacks shelter the southern approach |
| Snow shed | 4,608 | 2,816 | 1,536 | High path around avalanche zone, stairs to hut |
| Avalanche lookout | 4,864 | 5,760 | 2,304 | High traverse above shed, reached from both ends |
| Water tower | 5,888 | 384 | 1,792 | Last boarding platform and north turnoff |
| Water tower siding | 6,464 | 320 | 1,792 | Sheltered Axis forward start |
| Station ticket hall | 8,192 | −448 | 1,792 | Platform, baggage passage and south cellar |
| Axis woodshed | 11,264 | −1,024 | 1,856 | Intake yard or forest trail to tents |

## Vertical routes

* Span 5,760 u (180 m) in five bays with four steel towers at X ±576 and
  ±1,728. Keep the rail level. The underdeck walk connects both landings with
  stairs at each end. Offset the trusses from the walk for headroom.
* Allow 2,304 u for the engine, tender and three short coaches together. Start
  the locomotive nose at X 7,040. At the finish the nose reaches X −5,184.
  Leave clear rail into the tunnel past that point. Use a continuous side path
  separated from the train's swept width and keep boarding pads off spawn exits.
* Do not let the cliff become a ladder-only return from the ice. Fold a ramp
  back along each bank, with shorter stair links and a landing behind cover.
  Run the ice tunnel **along** the east bank, never through the river. Reserve
  at least 160 u of roof cover, snap portal cutouts to grid and keep solid
  approaches open after the slide.
* Put the avalanche east of the telegraph hut. Only the bend between the hut
  and the water tower changes. The upstream ice, longer shed path, station,
  bridge, camp and both tunnel mouths stay outside the moving snow.
