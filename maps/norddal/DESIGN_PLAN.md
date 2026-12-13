# Norddal

**Concept for an ETGold Native map · Ofoten Line, northern Norway · April 1940**

The last train is sitting under steam. A telegraph starts ticking in a hut
across the ice. Between them, a single steel trestle rises out of the ravine.
The Axis need to get the whole train across. The Allies need to bring the
bridge down first.

![Steel crossing at night](concept_art/01_norddal_crossing.png)

## The history behind the night

Norwegian forces damaged the 180 m [Norddalsbrua](https://www.museumnord.no/en/stories/the-norddalsbrua-2/)
on 14 April 1940. German troops attacked at [Bjørnfjell station](https://www.museumnord.no/historier/stasjonene-pa-ofotbanen/)
on 16 April. The map imagines the station fight happening first, with the bridge
still intact. A [wartime Norwegian railway account](https://banenor.brage.unit.no/banenor-xmlui/bitstream/handle/11250/154770/163599_ocr_red.pdf#page=67)
mentions steam shunters on the line later in 1940. Borrow that detail for a
fictional relief train on a night when electric service is down.

Keep the steel silhouette, the tunnel, the water tower and the sense of a
remote northern railway. The dense taiga, deep night, ice cave, storm and
geography are invented for play. The station and trestle borrow their
right-to-left composition from the [Native banner](https://github.com/krazyjakee/etgold/blob/main/website/assets/native.webp).

## Two objectives from the opening whistle

![Route sketch with north at the top](ROUTES.svg)

**Axis · East to west.** Capture the ticket hall, then escort the train from
the platform past the water tower and over the ravine. One player riding in
a coach or alongside on the rail deck moves the train at full speed. More
escorts add no speed. An Allied boarder contests the coach they're in. At
least one uncontested occupied Axis coach or a free escort on the deck keeps
the train moving. No escort means it coasts to a stop and keeps its progress.
The last coach clearing the west end wins, even during an Allied countdown.

**Allies · North to centre.** Secure the telegraph hut to receive the bridge
order. Time accumulates while an Allied player holds the hut uncontested.
Once received, any teammate can carry the dispatch to the bridge office on
the inspection walk. A dropped dispatch returns to the hut after 20 seconds.
Delivery permanently unlocks the final demolition objective. Starting its
countdown sounds the station bell and lights the office windows. Axis can
cancel the countdown at the office. Allies can restart it without fetching
the dispatch again. Completing the countdown wins.

Neither team has to wait for the other to advance. If everyone rides the
train, the dispatch goes through. If everyone waits at the bridge office,
the train can cross overhead. The escort zone never reaches the office below.

## Places worth leaving the train for

| Place | Reason to go | What the other team can do |
|---|---|---|
| [North lookout](concept_art/05_avalanche.png) | Axis can trigger one avalanche after capturing the station. It buries the direct road between the telegraph hut and water tower. | Allies keep the raised snow shed, river approach and east stairs. The new drift gives both teams a ramp onto the shed roof. |
| [South camp](concept_art/04_bonfire_blizzard.png) | Allies can light the enormous bonfire to signal reinforcements. The tents become a selectable Allied spawn while they hold camp. | Axis can contest the flag to suspend reinforcements. The fire stays lit, exposing movement across the clearing. Log stacks shield two exits behind the tents. |
| [Natural ice tunnel](concept_art/03_ice_tunnel.png) | Leave the petroleum-lit tents through a dark cut in the trees. Follow the blue ice to the rear of the east watch hut. | The watch hut overlooks the upper bend. The river path splits off before the bend and reaches the west quarry steps. |
| West fort and snow road | Descend behind the fort to reach the telegraph hut, or return via the quieter riverbank below the track. | Axis can reach the north road from the water tower. Separate the fort, lookout and watch hut with granite shoulders so no position sees both objectives. |
| Inspection walk | Enter from either landing and pass under the train. Its wheels briefly mask footsteps on the grating. | Two offset office doors and a short outside bypass keep one doorway from deciding the round. |

The slide gives a rumble and a visible crest of powder before the road changes.
Move players clear of the changed surface. Once the slide settles, start
**exactly 600 seconds of blizzard** on the server clock. Give late arrivals
the remaining duration. Keep the buried road and new ramp after the air clears.
The slide cannot repeat. Neither side objective is required for victory.

During the storm, players should lose sight of the far end of the bridge while
still seeing the next crossing point. Keep the headlamp, tent lanterns and
bonfire useful. Give the train a distinct rhythm, the icy passage a hollow
echo and the north hut an audible telegraph key. Keep indoor air clear.

## The train as a playable space

![Boarding at the station](concept_art/02_station_boarding.png)

A black locomotive and tender pull three bottle-green coaches. Give the first
and last coach one occupied MG turret position each in the roof cupolas. Keep
the middle coach for movement and recovery, with a through aisle, connected
vestibules, timber cabins, broad windows and alternating solid partitions.
The warm windows make riders visible against the dark. Leave the inspection
walk and lower ice approaches outside the view from both cupolas.

Let either team board from the platform, water tower or bridge-side walkway.
Use generous thresholds and continuous railings along the ravine. Riders
should be able to walk between cars, look out and step off without a forced
camera change. Moving interiors, passenger prediction and mounted positions
on a moving parent need an early prototype before detailed modelling.

## First balance pass

Try 12v12 first. These figures are starting points for a human playtest.

* Axis start at the woodshed. Allow 15 uncontested seconds for station capture.
  Move their forward spawn to the baggage yard, then to the sheltered water
  tower siding when the locomotive reaches the bridge. Keep the woodshed available.
* Allies start at the barracks. Give a first wave the option to deploy at the
  station cellar to contest the opening. Close that option on station capture.
  The barracks have independent routes toward the river and west fort.
* At 90 u/s, 12,224 u of rail travel takes about 136 seconds. With capture,
  the Axis need about 151 seconds plus the opening run and boarding.
  Start the Allied order at 90 seconds of hut control, allow roughly 30–40
  seconds for delivery and use a 35-second countdown. Measure actual travel
  from both spawns before adjusting either time.
* Compare team-swapped rounds at 6v6, 12v12 and 24v24. Record who reaches
  the station and hut first, train stoppages, camp ownership, office entries
  from each end and outcomes with and without the storm. Watch for one-sided
  reinforcement times, especially from the camp. Try a longer camp spawn wave
  before moving the tunnel. Choose the round limit and draw rules after timing
  the first rounds. A 600-second storm can outlast the remaining round.

## Two ending cutscenes

Use an eight-second sequence for each result. Open on a detail players know,
then cut to the same south ridge view so the outcome reads immediately.

| Time | Axis victory | Allied victory |
|---|---|---|
| 0–2 s | A red tail lamp clears the west railing. The wheels ring on steel, then go quiet on snow. | The station bell stops. Cut from the trembling lamp in the bridge office to a gap opening in the deck. |
| 2–6 s | From the south ridge, the last row of warm windows slips into the tunnel. Steam hangs over the intact bridge. | From the same ridge, the centre span falls. A plume of white ice climbs through the dark lattice. |
| 6–8 s | Hold on two empty rails. A whistle echoes back from the tunnel. | Hold on the broken skyline. A last metallic echo fades into wind. |

![Allied victory with the train still at the platform](concept_art/06_allied_ending.png)

Keep the actual state of the storm and camp lighting in both endings. For an
Allied win, preserve where the train stopped. Prepare a separate on-span shot
if the train has already entered the crossing. The illustration shows the
early-win version. The opening illustration establishes the Axis camera angle
during the crossing.

## Implementation

The [native pack and scenario](README.md) implement the train race, telegraph
delivery, two optional objectives and victory sequences. See the
[route sketch](ROUTES.svg), [dimensions](COORDINATES.md) and
[winter palette](PALETTE.md). The six locally ignored concept frames are
art references. The illustrations show the intended mood and framing.

The timings above remain starting values for team-swapped human playtests.
