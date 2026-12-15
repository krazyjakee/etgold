# Native scenarios in ETGold World packs

**Decision · 2026-12-15**

Map authors own the settings for supported gameplay and presentation through an optional
[scenario file](modding/scenarios.md). The modkit embeds that definition in the world.
A pack rename preserves the mission, bot goals, effects, radio and HUD. The dedicated
server owns eligibility, progress, movement, victory and deadlines. It sends a public
snapshot so a late joiner can recover without replaying past events.

## Implementation

| Responsibility | Owner |
| --- | --- |
| Parse TOML, validate budgets, bind IDs and evaluate the authored route | [etgold-bsp](../crates/etgold-bsp/src/scenario.rs) |
| Compile brush zones and package the definition and referenced sounds | [etgold-modkit](../crates/etgold-modkit/src/world_pack/assemble.rs) |
| Run independent holds, escort and optional relay, submit coupled moves to existing physics | [Native host](../crates/etgold-server/src/vehicles/host/world_ents/scenario.rs) |
| Encode and decode bounded records in Native slot 922 | [etgold-net](../crates/etgold-net/src/scenario.rs) |
| Apply the record once and check definition digest and indices before consumption | [etgold-cgame](../crates/etgold-cgame/src/state/configstrings.rs) |
| Project tasks, place effects, select and queue team calls | [guidance](../crates/etgold-client/src/ui/command_map/guidance.rs), [scene](../crates/etgold-client/src/bridge/scenario.rs), [radio](../crates/etgold-client/src/audio/hq/mod.rs) |

The schema deliberately limits the available operations. It accepts no executable scripts.
Adding an operation means updating the shared schema, host and relevant presentation
code once. A map can combine ordinary objectives, holds and an escort, with one system
deciding victory. The server continues to step ordinary doors when holds are the only
scenario activity. The spawn selection path falls back to the ordinary group policy
when no scenario group applies.

Keep the old Native record and [frozen compatibility data](../crates/etgold-bsp/src/scenario/legacy/) for previously distributed
version 1 worlds. This keeps later edits to the live maps out of the legacy runtime. New version 2 worlds always supply their own definition. The public
digest detects a different definition, while the existing pure-pack checks handle content
integrity. Classic BSP and Protocol 84 netfields are unchanged.

The original HQ recordings remain available in the shared sound bank. Packs can
override clips through the VFS. Iron Valley's procedural geometry generator remains
a modkit authoring tool. Its scenario is loaded from the pack directory with a bundled
default. Neither the generator nor the recording bank is required to author a new map.

## Acceptance checks

* Rename a pack and change a zone, marker unit and label. Check both teams in a live
  game, on late join, after restart, and during demo playback.
* Compare the original route against the packed route on straights, bends and run-out.
  Check a blocked train, reverse limit, door movement, spawn availability and delivery.
* Check ordinary objectives alongside a hold and a hold-only map without doors.
  Confirm that a contest pauses progress and events fire once.
* Check that an absent or mismatched record hides scenario guidance and a subsequent
  ordinary map has no inherited weather, markers, radio queue or spawn policy.

## What the audit found

This source review followed the Native map load, frame, player, bot, replication and
presentation paths through commit `3cf6c3e7`, including the HQ audio changes.
These findings describe the original revision. The implementation above supersedes
the proposed changes in this historical review. Live match behavior remains unverified.

| Priority | Evidence | Consequence |
| --- | --- | --- |
| High | Server [`norddal_init`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents/norddal.rs#L551) looks up four named doors and compares each origin exactly to a calculated pivot. Client [`scene_string` and `sync_scene`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-client/src/bridge/norddal.rs) check the map name separately. | Rename the pack and keep the entities, and the server can still run the mission while the client hides its guidance. Move one pivot and the server silently skips the mission while the client can still render local effects. |
| High | Server [`Scenario`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents/norddal.rs) combines area tests, captures, use, delivery, timers, spawns, motion, audio, weather, victory and cameras. Client [`Mission`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-client/src/ui/command_map/icons/norddal.rs) repeats five boxes, durations, team rules, prompts and locations. | Changing a zone or duration can make the hand hint, capture bar and server disagree. [`guidance::targets`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-client/src/ui/command_map/guidance.rs#L145) returns early for this mission, so unrelated ordinary objectives can disappear. |
| High | [`railway.py`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/maps/norddal/scripts/railway.py) generates pivots and ordered spawn groups. [`track.py`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/maps/norddal/scripts/track.py) and [`track.rs`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents/norddal/track.rs) implement the same route. Server [bot routes](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents/norddal/bots/buildings.rs) hard-code doorways and aisles. | Moving geometry requires manual edits across languages. Reordering seats or spawn anchors can change their meaning. The [map README](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/maps/norddal/README.md#L175) explicitly asks authors to maintain this duplication. |
| High | Server [`world_ents_frame`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents.rs#L481) hands the door pass to the mission. It gathers players only if certain physical entities exist. [`game_host.rs`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/game_host.rs) and [`round.rs`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/round.rs#L754) also branch on the mission. | Simply replacing the mission type would leave a hold-only map with no actors and risk skipping or double-stepping ordinary doors. Ending, restart and bot behavior need explicit interfaces too. |
| High | The [server](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents/norddal.rs#L844) writes a positional `norddal … hud …` string to slot 922. [Cgame](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-cgame/src/state/configstrings.rs#L173) stores the string. The client parses the raw gamestate in `sync_scene`, the cgame copy in `displayed_storm` and the HUD separately in `Mission::read`. | There is no shared schema. The server now appends `checkpoint=…` after `relay`, so the [two assertions ending in `relay`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/world_ents/tests.rs#L1615) cannot match that output. The compiled-pack test is ignored by default. |
| Medium | Client [net receive](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-client/src/bridge/net_loop/receive.rs#L610) resolves `norddal_car2`. `ui/command_map/icons.rs` and `ui/capture_markers.rs` use `tracks_train` and a single middle coach. `render/fog.rs`, `render/sky.rs`, `bridge.rs` and `audio/runtime.rs` know the storm, ending or sound filename. | A second moving target or weather sequence needs changes outside the scenario module. Audio even calls the command map for briefing selection. |
| Medium | The [HQ director](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-client/src/audio/hq/mod.rs) selects Dublon Island, Iron Valley and Norddal by name. `sites.rs`, `island.rs` and `valley.rs` know objective IDs, stage order and region names. The clip bank uses `include_bytes!`. | A community pack cannot add equivalent radio coverage through its own files. Keep the generic mixer, priorities, cooldowns and fallback. Move clip selection, stage bindings and map recordings into packs. |

**A concrete leak into other maps.** In the Native host, `setspawnpt` caches a choice.
On the team-change path, [`handle_team_command`](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-server/src/vehicles/host/infantry.rs#L455)
removes it when `norddal_spawn(new_team, Some(choice)) != Some(choice)`. With no scenario,
`norddal_spawn` always returns `None`. This discards even a valid pre-join selection on
that path. Use the same eligible groups for publishing, validation and spawning. Distinguish
“no scenario policy” from “choice denied”. Cover this independently of the migration.

**Scope boundary.** Iron Valley's [built-in generator](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-modkit/src/world/compiler.rs#L990)
also has exceptions in packaging, loose builds and nav baking. Moving the generator behind
a normal pack is separate tooling work. Map-owned generators, documentation, credits and
test fixtures can legitimately name maps. Classic [script preview](https://github.com/krazyjakee/etgold/blob/3cf6c3e7/crates/etgold-client/src/render/map_script.rs)
evaluates initial poses offline. It cannot decide a live Native round.

