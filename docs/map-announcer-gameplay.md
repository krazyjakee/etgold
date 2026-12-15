# HQ calls and Native gameplay

This source review groups the [clip list](../crates/etgold-client/assets/sounds/hq/lines.tsv)
by the game state each call describes. Both teams and the alternate reads share the
same checks. The review used the [HQ selectors](../crates/etgold-client/src/audio/hq/)
and [recording script](map-announcer-lines.md). In-game visuals, traversal and playback
timing still need a live match.

## Dublon Island

The [map generator](../maps/dublonisland/scripts/build_greybox_map.py) wires objective
changes to the [server trigger graph](../crates/etgold-server/src/vehicles/host/world_ents/triggers.rs).
The times below start at objective destruction. A queued radio report can play later.

| Calls | Game state and live check |
| --- | --- |
| Clear the pumps, fuel farm ablaze | Fixed a missing visual. After 2.5 s the blast activates `ev1_oil_fire`. Flames fill the 800 × 800 ground area around the pumps and smoke rises above it. Check both sides of the boundary, join mid-fire with HQ muted, then restart and check that the fire is gone. |
| Gate down, bay open | The boom sinks across the east entrance at X 11200. At 5 s its top should be below the boat channel. Take a boat through after the call. |
| Battery out, upper road blocked | The delayed blast exposes solid rubble at the upper switchback after 0.8 s. Approach the bend from both directions. |
| Gatehouse breached, Roro buried | The gatehouse changes to its wreck. Roro activates the crush volume and rubble after 5 s. Destroy these objectives in both orders and check the next stage. |
| Sluice broken, generator hall flooded | The optional sluice waits 4 s, then water rises 64 units over about 3.56 s. Check both dry galleries and the flooded lower floor. |
| Bunker destroyed, mast leads to balcony | Fixed a mast that fell west of the building. After 3 s it rotates for 2 s. Walk south from the approach road along the fallen mast to the north balcony and enter the upstairs chart room. |
| Rail depot destroyed, pillbox open | Three half-second delays trigger the rail blasts and remove the rear wall. Check the northeast pillbox from the south. |
| Crossing crews, openings and losses | Inspect the staging markers on both banks. Build and lose each crossing. Check vehicle passage on the causeway and foot passage on both side spans. |
| Posts, flags and deployments | Posts have construction state. Flags control forward starts. Check the town and ridge locks, the hospital recapture and the oil depot, bridgehead and Roro starts against [spawn selection](../crates/etgold-server/src/vehicles/spawns.rs). |
| Books, deliveries and victory | Follow the [carryable states](../crates/etgold-server/src/objectives/carryable_ops.rs) through pickup, drop, recovery and return. Deliver book two first. The Allied win also needs the bunker and rail depot. |

## Iron Valley

| Calls | Game state and live check |
| --- | --- |
| Radar down and restored | Fixed the missing [dish sweep](../crates/etgold-server/src/vehicles/host/team_feeds.rs). Compare a player visible from the dish with one behind terrain in a linked sector. Destroy, repair and transfer ownership of the dish's sector. Independent spots still work. |
| Fuel pumps, crossings and posts | The [layout](../crates/etgold-modkit/src/showcase/objectives/layout.rs) gates fresh depot vehicles on the pumps. Existing vehicles stay. Check Millford's highway span, both assault bridges and the sector spawn with one or both posts standing. |
| Gains, losses, retakes, contested points and supply | Compare [territory state](../crates/etgold-server/src/territory/engine.rs) with the map. Neutralize one Millford bank, take both, sever a supply link and reconnect it. Check forward spawns and rally blocking separately. |
| Opening, advance, ticket drain and victory | Check Territory's default six-sector minute, a custom hold, Frontline's active chain and Conquest tickets. Compare the ending with the server winner. |

## Norddal and shared calls

The [server scenario](../crates/etgold-server/src/vehicles/host/world_ents/)
drives the [client scene](../crates/etgold-client/src/bridge/). Check the
ticket hall with one to three attackers and a defender. Ride and reverse the train
at each checkpoint. Test the 90 s wire and the faster courier, the 20 s dropped-copy
return and the 35 s countdown. Cutting the receiver should reset the countdown
while keeping delivered orders.

Light the camp, contest it and retake it. The bonfire persists while the spawn is
blocked. Check that the five-second avalanche warning leads to a solid drift that
survives the blizzard. Compare the train and bridge endings with the winning scene.

Across maps, compare named plant, defuse, construction, repair and decay calls
with [objective feedback](../crates/etgold-server/src/vehicles/objective_feedback.rs).
Check match warnings at five minutes, two minutes and thirty seconds independently
of the local objective timers. Confirm the server result supersedes pending orders.
