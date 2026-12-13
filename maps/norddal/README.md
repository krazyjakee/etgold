# Norddal

A night crossing on the Ofoten Line for ETGold Native. The teams race from
the opening whistle. The [route sketch](ROUTES.svg) shows the station in
the east, the fort in the west and the telegraph hut across the northern ice.

## Playing a round

* **Axis** start at the woodshed. Hold the ticket hall uncontested for 15
  cumulative seconds. Board a coach or walk beside the train on the deck.
  An Allied rider contests only their own coach. One free escort gives full
  speed of 90 units per second. The train coasts to a stop without one.
  Get the last coach to the Narvik tunnel to win. The 1.02 km route takes
  about 6 minutes 3 seconds without stops.
* **Allies** start at the barracks. Hold the telegraph hut uncontested for
  90 cumulative seconds. Carry the dispatch to the office below the track.
  A teammate can recover dropped orders. They return to the hut after 20
  seconds. Use the office to start a 35-second countdown. Axis can use the
  office to cancel it. Delivery stays valid for the rest of the round.
* **Reverse the train as Allies** by boarding any coach once all Axis riders
  and trackside escorts are gone. Stay aboard. After braking, the train backs
  up automatically at 45 units per second. An Axis escort or the last Allied
  rider leaving ends the reverse. The locomotive stops at the last checkpoint
  it reached, either the station, mountain siding or east bridgehead. Axis
  keep their unlocked spawn.
* **Endings** run for eight seconds before the standard intermission.
  The train wins a simultaneous finish. The server's normal time limit
  applies if neither side finishes. The arena suggests 25 minutes with
  20-second waves.

A panel above the crosshair shows capture progress and contested zones even
with the compass hidden. It also shows when to use the lookout, bonfire and
bridge office, and warns both teams before the avalanche.

The compass tracks the current objective and shows how long you still need
to hold it. The train marker follows the middle coach and tells Allies when
to board and which checkpoint they're reversing toward.
Dropped orders and the bridge countdown take priority. Expand the command
map for the other landmarks.

Choose a spawn on the command map. Axis automatically move to the baggage
yard on capture, the mountain siding on the cliff ledge, and the east
bridgehead when the locomotive reaches the trestle.
The woodshed stays available. Allies can choose the station cellar until
capture. Hold the southern camp and press Use to light its bonfire. The
tents remain available while Allies hold the clearing.

After capture, Axis can use the lookout once. A five-second warning precedes
the avalanche. Snow covers the direct road and forms a ramp onto the shed.
The blizzard lasts five minutes on the server clock. The drift remains until
the next round. The covered path, river and east stairs stay open.

## Railway setting

The [Ofoten Line switched to electric traction in 1923](https://www.museumnord.no/historier/ofotbanen/).
The idle overhead line and steam relief train are part of the imagined
outage in this scenario. A [wartime railway account](https://banenor.brage.unit.no/banenor-xmlui/bitstream/handle/11250/154770/163599_ocr_red.pdf#page=67)
records steam working later in 1940. The engine draws on the
[NSB 19a and 28 family](https://www.loco-info.com/locomotive/11631?lng=en&t=Country),
including a leading axle, four coupled driving axles and separate tender.
Its dimensions and the low coach steps accommodate the existing player
collision and boarding routes. The April service and consist are fictional.

The timber buildings and bridge office have recessed, solid panes.
The cab, coach sides and twin rear windows are open. Each coach has
112 units of side door clearance and a flush threshold. The glass shader has no glow.
Light snow falls between storms. Lamps light the hall, outposts and enclosed
coaches. Each coach has a softer wheel loop beneath the floor. In the
telegraph hut, listen for “CQ NORDDAL BRU” in Morse from the desk by the
north wall.

The [ambient speaker script](src/sound/maps/norddal.sps) plays in Explore Map
and on live servers. A light wind blows throughout the valley. Wind rises over the trestle and through the trees around
the starting areas. Listen for the steel creaking below the deck, cracking
ice along the river and meltwater in the cave. The frozen river surface has
the same slick movement as Railway. The avalanche plays a low rumble everywhere.
The louder cracks and falling debris fade with distance from the slope.
Snow and fog ease in and out over the first and last twelve seconds of the storm.

With the announcer enabled, HQ calls out your team's current objective when
you spawn and when the task changes. The avalanche warning takes priority.

## Routes

The rail deck is at Z 1792, the inspection walk at 1408 and the river at 0.
Take the south stairs at either bridge landing. Each flight has 32 rises of
12 units. Both office doors are offset and the south side has a bypass.

From the fort follow the north road across the narrows to the telegraph hut,
or descend the quarry switchback to the ice. The trail from camp splits near
the ice passage. Follow the blue light between the crystal clusters and climb
through the high chamber. At the north arch, turn east for the switchback
to the watch hut or west for the river. The raised shed bypass
connects the telegraph trail with the water tower.

## Running and rebuilding

Use the ETGold client and dedicated server built from this tree. The pack
contains the world, original art and audio. The native server runs the
[scenario](../../crates/etgold-server/src/vehicles/host/world_ents/norddal.rs)
and the [client](../../crates/etgold-client/src/bridge/norddal.rs) renders
the weather, lights and effects. Explore Map starts on the platform and
shows the initial layout. Join a native server to play the objectives.

Run from the repository root to build the v2 pack. Use matching server,
client and map revisions. The new scenario needs all four train models.

```sh
cargo run -p etgold-modkit -- build maps/norddal --out dist/mods
```

For the compiled collision and round test, build loose into a temporary
game directory and set the path explicitly.

```sh
export ETGOLD_HOMEPATH="$(mktemp -d)"
export NORDDAL_ETMAIN="$ETGOLD_HOMEPATH/etmain"
cargo run -p etgold-modkit -- build maps/norddal --loose "$NORDDAL_ETMAIN"
cargo test -p etgold-server --lib norddal -- --include-ignored
```

The [manifest](pack.toml) references generated [TrenchBroom geometry](maps/norddal.map).
Edit the Python sources before regenerating. Python 3, NumPy, SciPy, Pillow
and Blender are needed only for asset generation. Regenerating the
recorded cues also needs FFmpeg and the Sonniss GDC 2017, 2018, 2019,
2020, 2023 and 2024 libraries under `/mnt/assets/SFX`. The generator keeps
the packaged recordings when those source files are unavailable. See
[`sounds.py`](scripts/sounds.py) for the recording names, edits and credits.
The eleven HQ calls use Piper's [Northern English male voice](https://huggingface.co/rhasspy/piper-voices/tree/main/en/en_GB/northern_english_male/medium)
trained on [OpenSLR 83](https://www.openslr.org/83/) ([CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)).
[The radio script](scripts/briefings.py) synthesizes original lines and adds
band limiting, saturation and squelch. To regenerate these clips, install
`piper-tts` and pass the path to the model with its matching JSON file alongside.

```sh
python3 -B maps/norddal/scripts/briefings.py /path/to/en_GB-northern_english_male-medium.onnx
```

The signs and fictional newspaper use
DejaVu Sans Bold and DejaVu Serif Bold.

```sh
python3 -B maps/norddal/scripts/terrain.py
python3 -B maps/norddal/scripts/materials.py
python3 -B maps/norddal/scripts/sounds.py
python3 -B maps/norddal/scripts/greybox.py
python3 -B maps/norddal/props/fixtures/textures.py
python3 -B maps/norddal/props/telegraph_set/textures.py
python3 -B maps/norddal/props/taiga/textures.py
blender --background --factory-startup --python maps/norddal/props/fixtures/build.py
blender --background --factory-startup --python maps/norddal/props/telegraph_set/build.py
blender --background --factory-startup --python maps/norddal/props/taiga/build.py
blender --background --factory-startup --python maps/norddal/props/winter_rack/build.py
```

The sixteen 257 × 257 heightfields share edge samples. Raster rows start at
minimum Y. The terrain generator also writes trail paint, vegetation masks
and splats. The [cave generator](scripts/glacier.py) shares the mouth positions
and snow crest profile with the terrain generator. It builds the arch, icicles
and crystal clusters as solid brushes.
The layout generator imports the train, scene changes and spawn
groups from `railway.py`. Shared round brush shapes and enamel signs live in
`workshop.py`. See `station.py` for platform, office and outpost furnishings.
See `interiors.py` for the bunks, drying racks, snow tools, stoves and lamps.
The rack's two levels of detail share the same footprint. Its open frame has
a movement clip and individual solid wooden supports. The client reads
light and chimney positions from the layout.
The taiga kit now exports both spruce models as well as pine, birch,
standing deadwood, juniper, willow and heather. Coach luggage sits
in the train's moving frame. Wheel centres, steam and other light coordinates
in the client follow these placements.
Keep [track.py](scripts/track.py) in sync with the
[server track](../../crates/etgold-server/src/vehicles/host/world_ents/norddal/track.rs).
See [dimensions](COORDINATES.md), [palette](PALETTE.md) and the
[design and playtest plan](DESIGN_PLAN.md).
