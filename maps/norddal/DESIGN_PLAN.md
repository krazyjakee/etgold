# Norddal

**Concept for an ETGold Native map · Ofoten Line, northern Norway · April 1940**

The last train is sitting under steam. A telegraph starts ticking in a hut
across the ice. Between them, a single steel trestle rises out of the ravine.
The Axis need to get the whole train across. The Allies need to bring the
bridge down first.

![Steel crossing at night](trestle.png)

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
the train moving. Without an escort the train coasts to a stop.
The last coach reaching the tunnel wins, even during an Allied countdown.

**Allies · Take the train back.** Once all Axis escorts leave, an Allied
rider in any coach can reverse the train after it brakes. One rider gives
the full reverse speed of 45 u/s. Stepping off the last occupied coach or
letting an Axis escort return ends the reverse. Each rail checkpoint
sets a permanent limit for that round. The locomotive can back up to the
station, then the mountain siding, then the east bridgehead. The compass
names the current destination while the train backs up.

**Allies · Two routes to the bridge.** Any Allied player can use the northern
telegraph to send orders. Another can connect the lower office receiver
before the sender even reaches the hut. Both actions take one press. The
sender can race the signal to the office with a paper copy. Teammates can
recover the dispatch for 20 seconds before it returns to the hut. The signal
continues even if the courier disconnects.

With orders received and the office connected, the bell sounds and the
windows light up. Axis can cut the link at the office before the orders
arrive or cancel the countdown there. The orders survive either way.
Reconnecting after delivery starts a fresh countdown. Allies win if it expires.

Neither team has to wait for the other to advance. If everyone rides the
train, the dispatch goes through. If everyone waits at the bridge office,
the train can cross overhead. The escort zone never reaches the office below.

## Places worth leaving the train for

| Place | Reason to go | What the other team can do |
|---|---|---|
| North lookout | Axis can trigger one avalanche after capturing the station. It buries the direct road between the telegraph hut and water tower. | Allies keep the raised snow shed, river approach and east stairs. The new drift gives both teams a ramp onto the shed roof. |
| South camp | Allies can light the bonfire to signal reinforcements. The tents remain a selectable spawn when the squad moves on. | Axis can suspend reinforcements until Allies retake camp. The fire stays lit, exposing movement across the clearing. Log stacks shield two exits behind the tents. |
| Natural ice tunnel | Leave the petroleum-lit tents through a dark cut in the trees. Follow the blue ice to the rear of the east watch hut. | The watch hut overlooks the upper bend. The river path splits off before the bend and reaches the west quarry steps. |
| West fort and snow road | Descend behind the fort to reach the telegraph hut, or return via the quieter riverbank below the track. | Axis can reach the north road from the water tower. Separate the fort, lookout and watch hut with granite shoulders so no position sees both objectives. |
| Inspection walk | Enter from either landing and pass under the train. Its wheels briefly mask footsteps on the grating. | Two offset office doors and a short outside bypass keep one doorway from deciding the round. |

The slide gives a rumble and a visible crest of powder before the road changes.
Move players clear of the changed surface. Once the slide settles, start
**exactly 300 seconds of blizzard** on the server clock. Give late arrivals
the remaining duration. Keep the buried road and new ramp after the air clears.
The slide cannot repeat. Neither side objective is required for victory.

During the storm, players should lose sight of the far end of the bridge while
still seeing the next crossing point. Keep the headlamp, tent lanterns and
bonfire useful. Give the train a distinct rhythm, the icy passage a hollow
echo and the north hut an audible telegraph key. Keep indoor air clear.

## The train as a playable space

A black locomotive and tender pull three bottle-green coaches with closed,
snow-covered roofs. The first and last coaches have a supported MG position
by a side window. Keep the middle coach for movement and recovery, with a
through aisle, connected vestibules, timber cabins and broad windows.
Warm windows make riders visible against the dark.

Let either team board from the platform, water tower or bridge-side walkway.
Use generous thresholds and continuous railings along the ravine. Riders
should be able to walk between cars, look out and step off without a forced
camera change. Moving interiors, passenger prediction and mounted positions
on a moving parent need an early prototype before detailed modelling.

## First balance pass

Try 12v12 first. These figures are starting points for a human playtest.

* Axis start at the woodshed. Station capture takes 15 uncontested player-seconds,
  with up to three players contributing at a time.
  Move their forward spawn to the baggage yard, then the mountain siding
  and finally the east bridgehead. Keep the woodshed available.
* Allies start at the barracks. Give a first wave the option to deploy at the
  station cellar to contest the opening. Close that option on station capture.
  Sending orders opens west fort. Either active telegraph lets Axis deploy
  at the east bridgehead without advancing the train checkpoint.
* At 90 u/s, 32,638 u of rail travel takes about 363 seconds. With capture,
  the Axis need about 378 seconds plus the opening run and boarding.
  Allow 90 seconds for automatic transmission. Time the courier route against
  that window. Compare travel from both forward spawns with the 35-second
  defence and 20-second reinforcement waves.
* Compare team-swapped rounds at 6v6, 12v12 and 24v24. Record who reaches
  the station and hut first, train stoppages, camp ownership, office entries
  from each end and outcomes with and without the storm. Watch for one-sided
  reinforcement times, especially from the camp. Try a longer camp spawn wave
  before moving the tunnel. Choose the round limit and draw rules after timing
  the first rounds. A five-minute storm can outlast the remaining round.

## Two ending cutscenes

Use an eight-second sequence for each result. Open on a detail players know,
then cut to the same south ridge view so the outcome reads immediately.

| Time | Axis victory | Allied victory |
|---|---|---|
| 0–2 s | The red tail lamp enters the tunnel. The wheels ring on steel, then go quiet on snow. | The station bell stops. Cut from the trembling lamp in the bridge office to a gap opening in the deck. |
| 2–6 s | From the south ridge, the intact trestle stands out against the snow. | From the same ridge, the centre span falls. A plume of white ice climbs through the dark lattice. |
| 6–8 s | Hold on two empty rails. A whistle echoes back from the tunnel. | Hold on the broken skyline. A last metallic echo fades into wind. |

Keep the actual state of the storm and camp lighting in both endings. For an
Allied win, preserve where the train stopped. Prepare a separate on-span shot
if the train has already entered the crossing.

## Implementation

The [native pack and scenario](README.md) implement the train race, telegraph
delivery, two optional objectives and victory sequences. See the
[route sketch](ROUTES.svg), [dimensions](COORDINATES.md) and
[winter palette](PALETTE.md).

The timings above remain starting values for team-swapped human playtests.
