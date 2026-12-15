# ETGold map announcer lines

[Dublon Island](#dublon-island) · [Iron Valley](#iron-valley) · [Norddal](#norddal) · [Shared calls](#shared-calls)

## Casting and radio sound

Use the same two English-speaking announcers on **all three maps**, including shared
alerts, alternate reads, time warnings and endings. Cast by the listener’s team.
Record a line heard by both teams once in each voice, even when the words match.

| Listener | ElevenLabs voice | Delivery |
| --- | --- | --- |
| Allies | Jerry B. – Gruff and Gritty Commander | American English, direct and commanding |
| Axis | Erich Steiner – Dominant & Strict | English with a strong German accent, precise and authoritative |

Use Eleven v3 with Natural stability as the starting point. Keep a clean master of
each line. For both teams, match the **recorded radio effects** in Steiner’s HQ
warning (`steiner-warning-recorded.wav`). Open with a switch click and CB static.
Close with a short squelch and a softer click. Leave the first and last syllables
clear. Keep pauses within a single call free of extra bursts.

The reference mix uses these excerpts from the Sonniss bundles in `/mnt/assets/SFX`.
Start times refer to the source recordings. The Cobra excerpt starts just after the beep.

| Effect | Source | Start | Duration | Reference level (RMS) |
| --- | --- | ---: | ---: | ---: |
| Opening click | 3maze · `vintage_radio_button_006.wav` | 48 ms | 92 ms | −31 dBFS |
| Opening static | Soundopolis · `CB Radio_Freq 08_Static_Fienup_001.wav` | 2,240 ms | 132 ms | −22.5 dBFS |
| Closing squelch | Sergey Eybog · `Walkie Talkie,Cobra MicroTalk,Radio Communication,End,Noise Squelch,Beep,Series.wav` | 1,643 ms | 162 ms | −22 dBFS |
| Closing click | 3maze · `vintage_radio_button_006.wav` | 43 ms | 79 ms | −33 dBFS |

The [radio renderer](../tools/render_hq.py) varies the transitions across calls.
It chooses from three switches, five opening bursts and five closing bursts using
the clip ID. The noise comes from CB channels 06 and 08, Cobra MicroTalk and
Kenwood TK-3107 recordings. Start the static 23 ms after the opening click.
Time the closing click to the end of the chosen squelch. These variations fit
within the original lead-in and release, so the voice timing stays the same.

Read each line as a short radio call from the listener’s own HQ. Give orders firmly,
report gains with relief, and cut straight to the danger in a warning. Stress the place
name. Read only the spoken lines. Cue labels, listener notes and filenames stay off
mic. A dash means silence.

For Axis pickups, record one to three calls at a time. Repeat the strong German
accent direction with each English line and leave a long pause between calls.
Compare the last call in each group with the selected HQ warning before mixing.
Longer sessions tended to drift toward a British accent.

The tables give the English script for the first production pass. Pick the
order that applies on spawn or when the task changes. Skip completed tasks. Give an
immediate warning priority over routine traffic, and let a round result replace any
pending orders. Use local calls only near the action.

## Dublon Island

The Allies attack. Axis win by holding out. Use the [map’s objective and event definitions](../maps/dublonisland/scripts/build_greybox_map.py)
for stage changes. Targets within a stage can fall in any order.

### Landing and first three objectives

| Cue | Allies | Axis |
| --- | --- | --- |
| Opening orders | Take out the oil manifold, the harbor gate and the Nenengua battery! | Hold the oil manifold, the harbor gate and the Nenengua battery! |
| Fuel farm approach | Find the yellow X on the pump house. That’s the oil manifold! | Guard the pump house at the fuel farm! |
| Harbor approach | Break through the harbor gate. Open the bay for our boats! | Hold the harbor gate. Keep their boats out of the bay! |
| Hill approach | Take out the battery on Nenengua Hill! | Defend the battery on Nenengua Hill! |
| Oil manifold destroyed, local warning | Clear the pumps! | Clear the pumps! |
| Fuel fire starts | Oil manifold destroyed! The fuel farm’s ablaze! | We’ve lost the manifold! The fuel farm’s on fire! |
| Harbor gate destroyed | Gate’s down! The harbor chains are sinking! | They’ve breached the harbor gate! The chains are sinking! |
| Boom submerged | Bay entrance clear! Bring the boats through! | The bay’s open! Watch for boats from the east! |
| Battery destroyed | The Nenengua battery is out! | We’ve lost the Nenengua battery! |
| Landslide, local | Rockslide! The upper road’s blocked! | Rockslide! The upper road’s blocked! |
| Only manifold left | One target left here. Destroy the oil manifold! | Hold the oil manifold! It’s all that’s stopping them! |
| Only gate left | Just the harbor gate left. Break it open! | Hold the harbor gate at all costs! |
| Only battery left | Finish the landing! Take out the Nenengua battery! | The Nenengua battery is our last line here. Hold it! |

### Gatehouse and Roro

Both the gatehouse and Roro HQ must fall. The tunnel sluice is optional.
The crossings can be built from the start.

| Cue | Allies | Axis |
| --- | --- | --- |
| All three landing objectives down | Beachhead secure! Destroy the gatehouse and Roro HQ! | Fall back! Defend the gatehouse and Roro HQ! |
| New Allied deployment | Reinforcements can deploy at the oil depot! | The Allies can reinforce from the oil depot! |
| Gatehouse approach | Breach the stone gatehouse beyond the causeway! | Hold the stone gatehouse at the end of the causeway! |
| Roro approach | Get underground at Roro. Bring down the HQ pillars! | Defend the pillars inside Roro HQ! |
| Gatehouse down, Roro standing | Gatehouse breached! Bring down Roro HQ! | The gatehouse has fallen! Hold Roro HQ! |
| Gatehouse down last | The gatehouse is open! | They’ve broken through the gatehouse! |
| Roro pillars down, five-second warning | Get out of Roro HQ! The roof’s coming down! | Evacuate Roro HQ! The roof’s coming down! |
| Cave-in, gatehouse standing | Roro HQ is buried! Breach the gatehouse! | Roro HQ has collapsed! Hold the gatehouse! |
| Cave-in, gatehouse already down | Roro HQ has collapsed! | We’ve lost Roro HQ! |
| Sluice available, local | Break the tunnel sluice to flood the generator hall! | Guard the tunnel sluice! Keep the generator hall dry! |
| Sluice breaks, four-second warning | Get to the ramps! The generator hall’s flooding! | Get to the ramps! The generator hall’s flooding! |
| Water settles, local | Generator hall flooded. Use the upper galleries! | Generator hall flooded. Use the upper galleries! |

### Bay crossings and command posts

An engineer can start a crossing on either bank. Use the same open call after a rebuild.
Only the team doing the work hears the start call. The three posts have no linked
spawn in this map.

| Cue | Allies | Axis |
| --- | --- | --- |
| Crossing prompt, local | Engineers, build from the yellow chevrons on either bank! | — |
| Causeway work starts | Cover our engineers on the Kuchua causeway! | — |
| Causeway open | Kuchua causeway open! Vehicles can cross! | The Allies have repaired the causeway! Watch for vehicles! |
| Causeway lost | The causeway’s down! Engineers to Kuchua! | We’ve cut the Kuchua causeway! |
| West span started | Cover the bridge crew in the western mangroves! | — |
| West span open | West footbridge ready! Cross through the mangroves! | They’ve built the west footbridge! Watch the mangroves! |
| West span lost | West footbridge down! Engineers to the mangroves! | We’ve cut the west footbridge! |
| East span started | Cover the bridge crew on the eastern reef! | — |
| East span open | East footbridge ready! Cross over the reef! | They’ve built the east footbridge! Watch the reef! |
| East span lost | East footbridge down! Engineers to the reef! | We’ve cut the east footbridge! |
| Oil depot post available at landing | Engineers, set up a command post at the oil depot! | — |
| Oil depot post built | Our oil depot command post is ready! | The Allies have a command post at the oil depot! |
| Oil depot post destroyed | We’ve lost the oil depot command post! | Allied command post destroyed at the oil depot! |
| Roro post available after landing | Engineers, build a command post in Roro Village! | — |
| Roro post built | Roro Village command post ready! | The Allies have a command post in Roro Village! |
| Roro post destroyed | We’ve lost the Roro command post! | Allied command post destroyed at Roro! |
| Kuchua post available in final stage | — | Engineers, build the Kuchua North command post! |
| Kuchua post built | The Axis have a command post at Kuchua North! | Kuchua North command post ready! |
| Kuchua post destroyed | Axis command post destroyed at Kuchua North! | We’ve lost the Kuchua North command post! |

### Forward flags

Use the permanent call instead of a capture call when a stage change awards the flag.
The hospital flag stays in play until the end.

| Cue | Allies | Axis |
| --- | --- | --- |
| Town flag available | Take the flag in Dublon Town Square for a forward spawn! | Defend the flag in Dublon Town Square! |
| Allies take town | Town Square is ours! Deploy in town! | We’ve lost Town Square! Take back the flag! |
| Axis retake town | They’ve taken back Town Square! | Town Square is ours again! |
| Town locks after landing | Town Square is ours for good! | Town Square is lost. Pull back to Comms Ridge! |
| Ridge flag available | Take the courtyard flag on Comms Ridge! | Hold the courtyard flag on Comms Ridge! |
| Allies take ridge | Comms Ridge secured! Deploy on the ridge! | They’ve taken Comms Ridge! Get that flag back! |
| Axis retake ridge | We’ve lost the Comms Ridge spawn! | We’ve retaken Comms Ridge! |
| Ridge locks after gatehouse and Roro | Comms Ridge is ours for good! | Comms Ridge is lost. Fall back to Fleet HQ! |
| Hospital flag available | Take the flag in the hospital courtyard! | Hold the flag in the hospital courtyard! |
| Allies take hospital yard | Hospital courtyard secured! Deploy by the hospital! | The Allies have the hospital flag! Retake the courtyard! |
| Axis retake hospital yard | We’ve lost the hospital courtyard! | The hospital courtyard is ours again! |

### Fourth Fleet headquarters and Signal Pier

Victory requires the hilltop bunker, the rail depot and **both** cipher books at
Signal Pier. Use the book number on pickup, drop, recovery and return. Delivery calls
count books at the pier, regardless of which arrived first.

| Cue | Allies | Axis |
| --- | --- | --- |
| Gatehouse and Roro down | Destroy the hilltop bunker and rail depot. Get both cipher books to Signal Pier! | Hold the hilltop bunker and rail depot. Keep both cipher books out of Allied hands! |
| New Allied deployment | Deploy at the north bridgehead or Roro Village! | Allied reinforcements are coming from the bridgehead and Roro! |
| Bunker approach | Bring down the command bunker on the hill! | Defend the hilltop command bunker! |
| Bunker destroyed, local warning | Clear the radio mast! It’s falling! | Clear the radio mast! It’s falling! |
| Mast down | Bunker destroyed! The fallen mast leads to the HQ balcony! | Bunker lost! Guard the balcony above the fallen mast! |
| Rail approach | Take out the rail depot beside the naval hospital! | Hold the rail depot beside the naval hospital! |
| Depot destroyed, local warning | Clear the tracks! | Clear the tracks! |
| Rail explosions finish | Depot destroyed! The northeast pillbox is open at the back! | Depot lost! They’ve breached the rear of the northeast pillbox! |
| Book search | Find the cipher books on the chart table upstairs at Fleet HQ! | Guard the chart table on the second floor of Fleet HQ! |
| Book one taken | We’ve got cipher book one! Make for Signal Pier! | They’ve taken cipher book one! Cut them off at Signal Pier! |
| Book two taken | We’ve got cipher book two! Head for Signal Pier! | They’ve taken cipher book two! Stop them at Signal Pier! |
| Carrier reminder | Take your cipher book to Signal Pier on the bay! | — |
| Book one dropped | Book one down! Pick it up! | Book one dropped! Recover it for Fleet HQ! |
| Book two dropped | Book two down! Pick it up! | Book two dropped! Recover it for Fleet HQ! |
| Book one picked up again | Book one recovered! Cover the run to the pier! | The Allies have book one again! |
| Book two picked up again | Book two recovered! Cover the run to the pier! | The Allies have book two again! |
| Book one returned by Axis or timeout | Book one is back at Fleet HQ! | Book one is safe at Fleet HQ! |
| Book two returned by Axis or timeout | Book two is back at Fleet HQ! | Book two is safe at Fleet HQ! |
| First delivery | One book delivered! Get the other to Signal Pier! | One book has reached the pier! Stop the second delivery! |
| Second delivery | Both cipher books secured at Signal Pier! | Both cipher books have reached the pier! |
| Only bunker left | One last target! Destroy the hilltop bunker! | The hilltop bunker is all we have left. Hold it! |
| Only depot left | Finish the job! Destroy the rail depot! | The rail depot must hold! |
| Only extraction left, neither delivered | Get both cipher books to Signal Pier! | Keep the Allies off Signal Pier! |
| Only one delivery left | One more book to Signal Pier and we win! | Stop that last book from reaching Signal Pier! |
| Allied victory | Both books secured, bunker and depot destroyed. Dublon is ours! | The Allies have taken Dublon. Withdraw! |
| Axis victory at time limit | Time’s up. We couldn’t take Dublon. | We’ve held Dublon! The landing has failed! |

## Iron Valley

For Axis HQ, match Erich Steiner’s selected first take of the HQ warning and Millford victory.
Give the warning a sharp, commanding delivery. Let relief come through on “Millford
is ours!” while keeping the officer’s composure.

Both sides can take the same [sectors and capture points](../crates/etgold-modkit/src/showcase/spawns.rs).
Record the shared wording in both HQ voices. Choose lines by the team’s position in the
fight. Use the named sector order only when that team can capture it.

### Opening orders and advance

| Cue | Allies | Axis |
| --- | --- | --- |
| Territory opening | Take Hollow Farm and Eastvale! Keep a route back to headquarters! | Take Westbrook and Kesselfeld! Keep a route back to headquarters! |
| Default victory briefing | Hold six sectors for a minute, or capture Axis headquarters! | Hold six sectors for a minute, or capture Allied headquarters! |
| Millford open from home side | Take the customs yard on Millford’s east bank! | Take the mill yard on Millford’s west bank! |
| Northern route open | Push north from Hollow Farm to Radar Hill! | Push north from Westbrook to Radar Hill! |
| Southern route open | Move south from Eastvale to the rail depot! | Move south from Kesselfeld to the rail depot! |
| Enemy HQ open | Axis headquarters is within reach. Capture it! | Allied headquarters is within reach. Capture it! |

### Control points and sectors

The team that takes a neutral sector hears the gain call. The other side hears the
enemy capture call even if it never owned the ground. A point can go neutral while
the sector still belongs to its previous owner.

| Sector | Capture order | Friendly capture | Enemy capture |
| --- | --- | --- | --- |
| Westbrook | Take the churchyard in Westbrook! | Westbrook Village is ours! | The enemy holds Westbrook! |
| Kesselfeld | Get into the courtyard at Kesselfeld Farm! | Kesselfeld Farm secured! | They’ve taken Kesselfeld Farm! |
| Radar Hill | Take the summit of Radar Hill! | We hold Radar Hill! | The enemy holds Radar Hill! |
| Rail Depot | Seize the yard at the rail depot! | Rail depot secured! | They’ve taken the rail depot! |
| Hollow Farm | Take the yard between the barns at Hollow Farm! | Hollow Farm is ours! | The enemy holds Hollow Farm! |
| Eastvale | Take the market square in Eastvale! | Eastvale Village secured! | They’ve taken Eastvale! |
| Millford Crossing | Secure both banks at Millford! | Both banks secured! Millford is ours! | They hold both banks! Millford is theirs! |

At Millford, play the sector result when the second bank changes ownership.
Use a bank call alone when the crossing stays with its current owner.

| Cue | Friendly HQ |
| --- | --- |
| West bank A taken, east still needed | West bank ours! Take the customs yard on the east bank! |
| East bank B taken, west still needed | East bank ours! Take the mill yard on the west bank! |
| Enemy takes A alone | They’ve taken the west bank! Get to the customs yard! |
| Enemy takes B alone | They’ve taken the east bank! Get to the mill yard! |
| A contested | Fighting at the mill yard! Reinforce the west bank! |
| B contested | Fighting at the customs yard! Reinforce the east bank! |

### Repeat captures and losses

Give the first capture the full call above. On later changes, rotate the short calls
below with the original. Track the last read separately for each team, location and
event. Avoid repeating it until the other eligible reads have played. Reset each round.
Keep the first win upbeat, a retake determined and a loss clipped.

Use a retake line only if **we held this objective, the enemy took it, and we won
it back**. A point briefly turning neutral does not count as losing the sector.
When the same team restores its point, use a short gain. When the enemy wins ground
we never owned, use the enemy capture line above. Drop queued calls if the situation
has already changed.

| Location | Short gain | Retake A | Retake B |
| --- | --- | --- | --- |
| Westbrook | Westbrook secured! | We’ve retaken Westbrook! | Westbrook’s ours again. Hold the churchyard! |
| Kesselfeld | We hold Kesselfeld Farm! | Kesselfeld’s back in our hands! | We’ve retaken Kesselfeld. Hold the farm! |
| Radar Hill | Radar Hill is ours! | We’ve taken back Radar Hill! | Back on Radar Hill! Hold the summit! |
| Rail Depot | We hold the rail depot! | Rail depot recaptured! | The rail depot’s ours again! |
| Hollow Farm | Hollow Farm secured! | We’ve retaken Hollow Farm! | Hollow Farm’s back in our hands! |
| Eastvale | We hold Eastvale! | Eastvale’s ours again! | We’ve retaken Eastvale. Hold the square! |
| Millford Crossing | We hold both banks at Millford! | Millford Crossing retaken! | We’re back on both banks at Millford! |
| Millford A only | Millford west bank secured! | We’ve retaken Millford’s west bank! | West bank’s ours again! Hold the mill yard! |
| Millford B only | Millford east bank secured! | We’ve retaken Millford’s east bank! | East bank’s ours again! Hold the customs yard! |

| Location | Loss A | Loss B |
| --- | --- | --- |
| Westbrook | We’ve lost Westbrook! | Westbrook has fallen! |
| Kesselfeld | Kesselfeld Farm lost! | They’ve driven us out of Kesselfeld! |
| Radar Hill | We’ve lost Radar Hill! | They’ve pushed us off Radar Hill! |
| Rail Depot | We’ve lost the rail depot! | Rail depot overrun! |
| Hollow Farm | Hollow Farm has fallen! | They’ve taken Hollow Farm from us! |
| Eastvale | We’ve lost Eastvale! | Eastvale’s in enemy hands! |
| Millford Crossing | We’ve lost Millford Crossing! | Both banks lost at Millford! |
| Millford A only | We’ve lost Millford’s west bank! | Enemy on the west bank! They hold the mill yard! |
| Millford B only | We’ve lost Millford’s east bank! | Enemy on the east bank! They hold the customs yard! |

Stay silent when a point or bank becomes neutral. Cancel any queued call about
its previous owner. Announce the next capture or restoration as usual.

### Fighting and supply

Use the supply columns only in Territory or Frontline, for the team that owns the
sector. If several sectors lose supply together, use the single warning below.

| Sector | Contested | Cut off | Reconnected |
| --- | --- | --- | --- |
| Westbrook | Reinforcements to Westbrook churchyard! | Westbrook is cut off! | Supplies are through to Westbrook! |
| Kesselfeld | Fighting in the Kesselfeld courtyard! | Kesselfeld Farm is cut off! | Kesselfeld Farm is back in supply! |
| Radar Hill | Reinforce the summit of Radar Hill! | Radar Hill is cut off! | Supplies are through to Radar Hill! |
| Rail Depot | Fighting in the rail yard! | The rail depot is cut off! | The rail depot is back in supply! |
| Hollow Farm | Reinforcements to Hollow Farm! | Hollow Farm is cut off! | Supplies are through to Hollow Farm! |
| Eastvale | Fighting in Eastvale market square! | Eastvale is cut off! | Eastvale is back in supply! |
| Millford | Reinforcements to Millford Crossing! | Millford is cut off! | Supplies are through to Millford! |

| Cue | Friendly HQ |
| --- | --- |
| Several sectors cut off | Our line to HQ is broken! Reconnect the isolated sectors! |
| Attempt to deploy in isolated sector | Sector cut off! No reinforcements or supplies until we reconnect! |
| Advance blocked by missing link | Take a neighboring sector with a supply line to HQ first! |
| Even numbers, capture stalled | We need more men on the point! |
| Engineer forward spawn built | Forward spawn ready! Check your command map! |
| Engineer forward spawn lost | Our forward spawn is gone! Choose another position! |
| Rally set, fireteam only | Rally point set! Regroup here! |
| Rally blocked, fireteam only | Enemy near the rally point! Spawn elsewhere! |
| Rally clear, fireteam only | Rally point clear! You can deploy here again! |
| Rally removed, fireteam only | Rally point gone! We need a new one! |

### Command posts

Build in a friendly sector. Either Millford post can enable the sector spawn.
Call a spawn change only when it actually occurs, allowing for supply and the
[other post](../crates/etgold-server/src/objectives.rs).

| Site | Engineer order | Post built | Post destroyed |
| --- | --- | --- | --- |
| Westbrook | Build the command post in Westbrook! | Westbrook command post ready! | Westbrook command post destroyed! |
| Kesselfeld | Set up the command post at Kesselfeld Farm! | Kesselfeld command post ready! | Kesselfeld command post destroyed! |
| Hollow Farm | Build the command post at Hollow Farm! | Hollow Farm command post ready! | Hollow Farm command post destroyed! |
| Eastvale | Set up the command post in Eastvale! | Eastvale command post ready! | Eastvale command post destroyed! |
| Millford A | Build the west bank command post at Millford! | Millford’s west bank command post is ready! | West bank command post destroyed at Millford! |
| Millford B | Build the east bank command post at Millford! | Millford’s east bank command post is ready! | East bank command post destroyed at Millford! |

| Cue | Friendly HQ |
| --- | --- |
| Sector spawn opens, local | Command post ready! Reinforcements can deploy here! |
| Last post lost, local | Sector spawn closed! Engineers, rebuild the command post! |
| Post abandoned on sector loss | We’ve pulled out of the command post! |
| Other Millford post still active | We can still deploy at Millford! |

### Radar, depot and crossings

The sector owner repairs the [dish and pumps](../crates/etgold-modkit/src/showcase/objectives/layout.rs)
and [Millford Bridge](../crates/etgold-modkit/src/showcase/river/objective_span.rs).
Use local calls at each optional assault footbridge. The permanent crossings stay available.

| Cue | Sector owner | Opposing team |
| --- | --- | --- |
| Dish standing | Protect the dish on Radar Hill! | Knock out the dish on Radar Hill! |
| Dish destroyed | Radar’s out! Engineers to the summit! | Enemy radar is out! |
| Dish repaired | Radar restored! Check the command map! | Their radar is back in service! |
| Pumps standing | Guard the fuel pumps at the rail depot! | Take out the fuel pumps at the rail depot! |
| Pumps destroyed | Pumps down! No fresh vehicles at the depot! | We’ve cut off their vehicle supply at the depot! |
| Pumps repaired | Fuel pumps working! The depot can issue vehicles again! | They’ve repaired the depot pumps! Expect more vehicles! |
| Millford Bridge standing | Keep Millford Bridge open! | Cut the highway bridge at Millford! |
| Millford Bridge destroyed | Millford Bridge is down! Engineers, repair the span! | Millford Bridge is down! Watch the other crossings! |
| Millford Bridge repaired | Millford Bridge open! Bring the vehicles across! | They’ve reopened Millford Bridge! |
| Footbridge needed, local | Engineers, build a footbridge here! | — |
| Footbridge built, local | Footbridge ready! Cross on foot! | They’ve built a footbridge here! |
| Footbridge destroyed, local | Footbridge down! Find another way across! | We’ve cut their footbridge! |
| Footbridge abandoned, local | We’ve lost the crossing with the sector! | Engineers, build our own crossing here! |

### Victory pressure and endings

The [default rules](../crates/etgold-server/src/territory/types.rs) require six of seven
non-HQ sectors for sixty seconds. Use the unnumbered calls if that threshold changes.
Conquest has tickets and protected headquarters. Frontline restricts the advance to
the active chain. Announce a win only on the [server result](../crates/etgold-server/src/territory/engine.rs).

| Cue | Friendly HQ |
| --- | --- |
| Frontline opening | Take the next sector on the front line. Keep it linked to HQ! |
| Front advances | We’ve pushed the line forward! Move to the next sector! |
| Front retreats | The line’s fallen back! Regroup at the next point! |
| Conquest opening | Hold more sectors than the enemy to drain their tickets! |
| Friendly ticket drain begins | We’re losing tickets! Take back ground! |
| Enemy ticket drain begins | They’re losing tickets! Keep those sectors! |
| Sector counts level | We’re level on sectors! Take the lead! |
| Friendly tickets low | We’re running out of tickets! Make every life count! |
| Enemy tickets low | The enemy’s nearly out of tickets! Hold on! |
| HQ threatened, capture enabled | Our headquarters is under attack! Get back there now! |
| HQ safe again | Headquarters secure! |
| Friendly dominance starts, default | Hold at least six sectors for one minute! |
| Friendly dominance starts, variable | We hold enough ground! Keep it until the countdown ends! |
| Enemy dominance starts | They hold enough ground to win! Take a sector back! |
| Friendly hold at thirty seconds | Thirty seconds to victory! Hold the line! |
| Enemy hold at thirty seconds | Thirty seconds to stop them! Retake a sector! |
| Friendly hold broken | We’ve lost our lead! The victory clock has stopped! |
| Enemy hold broken | We’ve stopped their countdown! Keep pushing! |
| Enemy HQ taken | Enemy headquarters captured! Iron Valley is ours! |
| Friendly HQ taken | They’ve taken our headquarters! The valley is lost. |
| Hold won | We held the line! Iron Valley is ours! |
| Hold lost | They held their ground. We’ve lost the valley. |
| Enemy tickets exhausted | They’re out of reinforcements! The valley is ours! |
| Friendly tickets exhausted | No reinforcements left. We’ve lost Iron Valley. |
| Time win | Time’s up! We’ve won Iron Valley! |
| Time loss | Time’s up. The enemy holds the valley. |
| Draw | Time’s up. Neither side has won the valley. |

## Norddal

The train and bridge objectives run at the same time. The [server scenario](../crates/etgold-server/src/vehicles/host/world_ents/scenario.rs)
awards a simultaneous finish to the train. Use only the winning ending.

### Original briefing scripts

The fourteen [original briefing scripts](../maps/norddal/scripts/briefings.py)
keep their wording. Jerry B. voices the Allied lines and Erich Steiner the Axis lines.
Both officers have their own avalanche warning. The filenames below identify
the corresponding cues in the original map pack.
The [client briefing selector](../crates/etgold-client/src/ui/command_map/icons/norddal.rs)
chooses a call on spawn or task change. In the tables below, use a more specific event
call in place of a simultaneous briefing. Keep the avalanche warning first.

| Recording | Listener and cue | Recorded line |
| --- | --- | --- |
| `hq_hall` | Axis, station needed | Take the ticket hall. Get more men inside to capture it faster. |
| `hq_escort` | Axis, station taken | Board the train. Escort it to the Narvik tunnel. |
| `hq_hut` | Allies, neither task done | Split up! Use the northern telegraph and connect the receiver below the bridge. |
| `hq_transmit` | Allies, receiver connected first | Receiver connected. Use the telegraph in the northern hut. |
| `hq_carry` | Allied courier | Signal sent! Beat the wire. Run the orders to the lower bridge office. |
| `hq_cover` | Allied teammates, receiver needed | Signal sent! Connect the receiver below the bridge. |
| `hq_linked` | Allies, connected and waiting on orders | The signal is on its way. Defend the lower office or run the dispatch. |
| `hq_recover` | Allies, copy dropped and receiver off | Orders down! Recover them or connect the lower office. |
| `hq_orders` | Allies, copy returned and receiver off | Dispatch back at the hut. Connect the lower office receiver. |
| `hq_start` | Allies, orders delivered and receiver off | Orders received! Use the lower office receiver to start the countdown. |
| `hq_cut` | Axis, receiver connected before delivery | The Allies have linked the office! Disconnect the receiver below the bridge. |
| `hq_guard` | Allies, countdown running | Countdown started. Hold the bridge office! |
| `hq_cancel` | Axis, countdown running | Save the bridge! Cancel the countdown in the lower office. |
| `hq_slide` | Both, five-second warning | Avalanche! Clear the north road! |

### Station and train

| Cue | Allies | Axis |
| --- | --- | --- |
| Opening mission briefing | Bring down the bridge before the train reaches Narvik! | Get the train to Narvik before the Allies bring down the bridge! |
| Station defense, local | Get into the ticket hall to stop the capture! | Get three men into the ticket hall! |
| Hall contested | Stay in the hall! They can’t take it while we’re here! | Capture stalled! Clear the ticket hall! |
| Hall clear, capture resumes | They’re taking the station! Get inside! | Hall clear! Stay inside until it’s ours! |
| Station captured | Station lost! We can’t deploy in the cellar anymore! | Station secured! Deploy in the baggage yard and board the train! |
| First departure | The train’s left the station! Stop it before the Narvik tunnel! | We’re rolling! Stay with the train all the way to Narvik! |
| Escort reminder, local | Keep their escorts off the train and away from the tracks! | Ride a coach or walk alongside the train! |
| Contested coach, local | This coach is contested! Check the other coaches! | This coach is contested! Escort from beside the train! |
| Escort lost, coasting | The train’s slowing! Get aboard! | We’re losing speed! Get an escort alongside! |
| Stopped and free to reverse | Train stopped! Board a coach to send it back! | Train stopped! Get aboard before they reverse it! |
| Escort resumes | They’ve got the train moving again! | Train moving again! Keep pace! |
| Mountain siding reached | They’ve reached the mountain siding! | Mountain siding secured! Deploy at the siding! |
| East bridgehead reached | The engine’s at the east bridgehead! Stop that train! | East bridgehead reached! Escort the train across! |
| Last coach approaching finish | Last coach near the tunnel! Stop it now! | Almost there! Get the last coach into the tunnel! |

### Reversing the train

The Allies need a rider aboard and all Axis escorts gone. Announce reverse movement
after braking. A checkpoint remains unlocked even when the train backs up to it.

| Cue | Allies | Axis |
| --- | --- | --- |
| Allied rider aboard, Axis still present | Clear every Axis escort before we can reverse! | Keep an escort alongside! Don’t let them turn us back! |
| Backing toward station | We’re backing up to the station! Stay aboard! | They’re sending us back to the station! Get alongside! |
| Backing toward siding | We’re backing up to the mountain siding! Stay aboard! | They’re pushing us back to the siding! Escort the train! |
| Backing toward bridgehead | We’re backing up to the east bridgehead! Stay aboard! | They’re sending us back to the bridgehead! Get alongside! |
| Last Allied rider leaves before checkpoint | We’ve stopped reversing! Get back aboard! | They’ve stopped reversing! Get an escort alongside! |
| Axis escort breaks reverse | They’ve stopped us! Clear their escorts! | We’ve stopped them backing up! Stay with the train! |
| Reverse limit at station | Back at the station! Keep them off the train! | We’re back at the station. Get the train moving! |
| Reverse limit at siding | Back at the siding! Hold the train here! | We’re back at the siding. Resume the escort! |
| Reverse limit at bridgehead | Back at the bridgehead! Hold the train here! | We’re back at the bridgehead. Get us across! |

### Telegraph and bridge office

The hut and receiver work in either order. The signal arrives after ninety seconds
even if the paper copy is lost. The courier can deliver sooner by entering the office.
Once the orders have arrived and the receiver is connected, the thirty-five-second
countdown starts. Cutting the connection resets the clock. The orders stay delivered.

| Cue | Allies | Axis |
| --- | --- | --- |
| Hut approach, orders unsent | Use the telegraph to send the bridge orders! | Keep the Allies away from the telegraph! |
| Finding the office, local | Take the south stairs at either end. The office is below the tracks! | South stairs, either end! Get to the office beneath the tracks! |
| Office approach, receiver off | Use the receiver on the desk! | Keep the Allies off that receiver! |
| Telegraph used | Orders sent! The wire takes ninety seconds. A courier can beat it! | The Allies have sent the orders! Guard the bridge office! |
| Allied spawn changes | Reinforcements can deploy at the west fort! | — |
| Early Axis spawn available | — | Deploy at the east bridgehead to defend the office! |
| Courier departs, teammates | Cover the courier to the lower bridge office! | Intercept the courier before the orders reach the office! |
| Copy dropped, receiver on | Dispatch dropped! Recover it or guard the receiver! | They’ve dropped the dispatch! The signal’s still coming! |
| Copy recovered | Dispatch recovered! Run it to the bridge office! | Their courier’s moving again! Guard the office! |
| Copy returns after twenty seconds | Paper copy back at the hut! The signal’s still on its way! | The dispatch is back at the hut. Watch the receiver! |
| Copy collected again, courier only | You’ve got the dispatch! Run it to the lower office! | — |
| Receiver cut before orders sent | Receiver cut! Reconnect below the bridge and send the orders! | Receiver disconnected! Keep them away from the desk! |
| Receiver cut with signal in transit | Receiver cut! Reconnect it. The signal’s still coming! | Receiver disconnected! Keep them out of the office! |
| Courier delivers, receiver off | Courier’s through! Connect the receiver below the bridge! | The courier’s through! Keep the receiver disconnected! |
| Wire delivers, receiver off | Signal received! Connect the receiver in the lower office! | Orders received! Keep them off the receiver! |
| Courier delivers, receiver on | Courier’s through! Hold the office for thirty-five seconds! | The courier’s through! Cancel the countdown in the office! |
| Wire delivers, receiver on | Signal received! Hold the office for thirty-five seconds! | The signal’s through! Cancel the countdown below the bridge! |
| Receiver connected after delivery | Countdown started! Defend the office for thirty-five seconds! | Countdown started! Disconnect the receiver now! |
| Countdown at ten seconds | Ten seconds! Hold the office! | Ten seconds! Cut the receiver now! |
| Countdown canceled | Countdown stopped! Reconnect the receiver. We still have the orders! | Countdown stopped! Keep them off the receiver! |
| Countdown restarted | Clock restarted! Hold the office for another thirty-five seconds! | They’ve restarted the countdown! Get back to the receiver! |

### South camp, lookout and endings

| Cue | Allies | Axis |
| --- | --- | --- |
| South camp reached, unlit | Secure the camp and light the bonfire for a forward spawn! | Keep them from lighting the bonfire at south camp! |
| Camp contested, unlit | Clear the camp before you light the fire! | Stay in camp! They can’t light the fire yet! |
| Bonfire lit | Bonfire lit! Deploy at south camp! | Bonfire sighted! The Allies can deploy at south camp! |
| Lit camp blocked | South camp spawn blocked! Clear the tents! | We’ve cut off their south camp spawn! |
| Allies regain lit camp | South camp secure! We can deploy there again! | They’ve reopened the south camp spawn! |
| Lookout before station capture, local | — | Take the ticket hall before using the lookout! |
| Lookout available, local | — | Use the lookout to bring snow down on the north road! |
| Road buried after warning | North road buried! Take the covered path or the river! | The avalanche has closed the north road! |
| Shed approach, local | The snowdrift leads up onto the shed! | Watch the shed roof! The drift leads right up to it! |
| Blizzard starts | Blizzard moving in! Keep the bridge in sight! | Blizzard moving in! Stay close to the train! |
| Blizzard clears | Storm’s over. The north road’s still buried! | Skies are clearing. The drift’s still there! |
| Train wins | The last coach is through. We’ve lost the railway. | Last coach through the tunnel! The train’s clear! |
| Bridge countdown wins | Bridge down! The train won’t reach Narvik! | The bridge is down. We’ve lost the train. |

## Shared calls

### Objective alerts for Dublon Island and Iron Valley

Record these location reports in both voices. Use the named call once for the
[objective alert](../crates/etgold-server/src/vehicles/objective_feedback.rs).
Skip the generic alert if the location is known. A destroyed objective gets its
map event line above.

| Dublon Island | Planted | Defused |
| --- | --- | --- |
| Oil manifold | Dynamite at the oil manifold! | Dynamite defused at the oil manifold! |
| Harbor gate | Dynamite at the harbor gate! | Dynamite defused at the harbor gate! |
| Nenengua | Dynamite at the Nenengua battery! | Dynamite defused at the Nenengua battery! |
| Kuchua | Dynamite on the Kuchua causeway! | Dynamite defused on the Kuchua causeway! |
| West span | Dynamite on the west footbridge! | Dynamite defused on the west footbridge! |
| East span | Dynamite on the east footbridge! | Dynamite defused on the east footbridge! |
| Sluice | Dynamite at the tunnel sluice! | Dynamite defused at the tunnel sluice! |
| Gatehouse | Dynamite at the stone gatehouse! | Dynamite defused at the stone gatehouse! |
| Roro | Dynamite inside Roro HQ! | Dynamite defused inside Roro HQ! |
| Bunker | Dynamite at the hilltop bunker! | Dynamite defused at the hilltop bunker! |
| Depot | Dynamite at the rail depot! | Dynamite defused at the rail depot! |
| Oil depot post | Dynamite at the oil depot command post! | Dynamite defused at the oil depot command post! |
| Roro post | Dynamite at the Roro command post! | Dynamite defused at the Roro command post! |
| Kuchua post | Dynamite at the Kuchua North command post! | Dynamite defused at the Kuchua North command post! |

| Iron Valley | Planted | Defused |
| --- | --- | --- |
| Radar Hill | Dynamite at the radar dish! | Dynamite defused at the radar dish! |
| Rail Depot | Dynamite at the depot fuel pumps! | Dynamite defused at the depot fuel pumps! |
| Highway | Dynamite on Millford Bridge! | Dynamite defused on Millford Bridge! |
| Assault crossing, local | Dynamite on this footbridge! | Dynamite defused on this footbridge! |
| Westbrook | Dynamite at the Westbrook command post! | Dynamite defused at the Westbrook command post! |
| Kesselfeld | Dynamite at the Kesselfeld command post! | Dynamite defused at the Kesselfeld command post! |
| Hollow Farm | Dynamite at the Hollow Farm command post! | Dynamite defused at the Hollow Farm command post! |
| Eastvale | Dynamite at the Eastvale command post! | Dynamite defused at the Eastvale command post! |
| Millford A | Dynamite at the west bank command post! | Dynamite defused at the west bank command post! |
| Millford B | Dynamite at the east bank command post! | Dynamite defused at the east bank command post! |

| Local cue | Friendly HQ |
| --- | --- |
| Friendly plant, site unknown | Our dynamite is in place! |
| Enemy plant, site unknown | Enemy dynamite at the objective! |
| Friendly defuse, site unknown | We’ve defused the dynamite! |
| Enemy defuse, site unknown | They’ve defused our dynamite! |
| Command post work starts | Command post under construction! Cover the engineers! |
| Bridge work starts without a named call | Bridge crew at work! Cover the crossing! |
| Repairs start | Repairs underway! Cover the engineers! |
| Incomplete construction resets | Construction lost! Engineers, start again! |
| Incomplete repairs reset | Repairs interrupted! We’ll have to start again! |

### Match clock for all three maps

Use one match warning at each threshold. Keep these separate from Iron Valley’s
victory hold and Norddal’s bridge countdown. Use the time-limit result only if the
server declares it and there is no more specific map ending.

| Cue | Both HQ voices |
| --- | --- |
| Five minutes | Five minutes left in the battle! |
| Two minutes | Two minutes remaining! |
| Thirty seconds | Thirty seconds left in the round! |
| Time-limit win | Time’s up! The day is ours! |
| Time-limit loss | Time’s up. We’ve lost the battle. |
| Time-limit draw | Time’s up. It’s a draw. |

## Audio assets and playback

The [clip list](../crates/etgold-client/assets/sounds/hq/lines.tsv) pairs every
clip ID with its intended text. The first letter selects the listener's voice
(`a` for Allies, `x` for Axis). The second selects Dublon Island (`d`), Iron Valley
(`i`), Norddal (`n`) or a shared call (`s`). For example, `x_i_millford_retake2`
is the Axis officer's second retake line for the whole crossing.

The client embeds the individual Git LFS Ogg Vorbis clips and their duration
index. The normal audio cache checks the VFS first, so an override can supply
`sound/etgold/hq/<id>.ogg`. The [announcer](../crates/etgold-client/src/audio/hq/mod.rs)
uses the voice bus and respects `cg_announcer`. No online speech service runs
during play. The server sends native objective IDs and construction progress
in the existing OID strings. Escort and outpost status travel in the shared
Native scenario record. Map makers can bind stages, sectors, spawn highlights
and custom audio in [the scenario file](modding/scenarios.md#configure-team-radio).
The built-in recordings remain available to older worlds and demos.
Install the matching client and server for the full set of events.

### Reviewing a pass

Compare the clean recording and game mix for each flagged ID. Listen for a cut
first or last syllable, a misplaced pause, changes of accent, and how clearly the
location comes through. Compare each team's warning, capture and loss in sequence.
In a match, check that a neutral point restored by its owner gets a short report
and a true retake gets a different read. Listen for one result on Millford's
second bank and one ending when the round finishes.

### Mixing approved masters

Keep the clean PCM16 mono WAV files at 22,050 Hz, named by clip ID. To make a
new mix from a complete set of approved masters, install NumPy, SciPy and FFmpeg
with libvorbis and use [the radio renderer](../tools/render_hq.py).

```sh
python3 tools/render_hq.py /path/to/masters --sfx /mnt/assets/SFX
```

This rewrites the Ogg files and `index.in` together. The renderer uses only
local audio. It never requests new speech.
