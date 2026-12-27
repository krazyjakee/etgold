# Native scenarios for large maps

Use a scenario when a map needs timed holds, a moving escort, conditional spawn
groups or team radio. For ordinary capture flags, construction, deliveries or
territory alone, follow the [world authoring guide](world-authoring.md).

## Add a scenario

1. Copy [hold.toml](examples/hold.toml) into your pack next to `pack.toml`.
2. Add `scenario = "hold.toml"` to the existing `[world]` table in `pack.toml`.
3. Move the two boxes onto accessible ground in your map. Coordinates are absolute
   id Tech 3 units, with Z up. `half` is the distance from the centre to each face.
4. Build and distribute the world as usual. The modkit embeds the source and any
   compiled zones in the `.egw`. The server, players and demo viewer need that pack.

The example lets Allies take a courtyard, then a tower. Fifteen seconds of progress
are needed for the courtyard. Three players can take it in five seconds. An enemy
inside pauses capture. Progress persists when everyone leaves. A player must be
alive, on foot and inside the box. The second hold unlocks after the first and ends
the round on completion. To keep an existing territory or objective win condition,
remove `win = true`. An escort owns victory too.

### Draw the boxes in TrenchBroom

Create a single box brush, make it an `egw_scenario_zone` and set `zone_id` to
`courtyard`. Remove the corresponding `[zones.courtyard]` table from the TOML.
The pack compiler uses the brush's axis-aligned bounds and omits the brush from
collision and rendering. Use letters, digits, underscores and hyphens for brush IDs.
A zone must be defined only once. Multiple holds can refer to the same zone.

### Connect to the rest of the map

Each `[[hold]]` has a unique `id`, a `zone`, a `team` (`axis` or `allies`), a
`duration_ms`, a `max_contributors` and a `hud_label`. Optional `requires` names
one earlier hold. For a side task set `secondary = true` to reduce marker priority
and keep bots on primary goals. A completion can activate a named target through
the same target chain as a trigger. For example, add
`on_complete_target = "gate_motor"` inside the courtyard hold and give the
corresponding door or relay that targetname.

For an optional team announcement, put a WAV in `src/sound/outpost/` and append

```toml
[[cue]]
on = "square.completed"
team = "allies"
sound = "sound/outpost/courtyard.wav"
```

A completion fires once per round. Late joiners receive current progress and tasks.

## Add a moving escort

This standalone scenario needs one inline `func_door` named `wagon` with a pivot
at `450 0 0`. Build the brush around that pivot, using an origin brush where needed.
The leading point starts at `400 0 0`. At yaw zero it travels toward negative X.
The unit centre trails by 50 units. Give players clear space to walk beside it.

```toml
version = 1

[escort]
team = "allies"
start = [400.0, 0.0, 0.0]
path = [[800.0, 0.0], [100.0, 90.0]]
speed = 50.0
reverse_speed = 25.0
brake = 100.0

[[escort.units]]
target = "wagon"
pivot = 50.0
half_length = 50.0
```

Each path entry gives arc length and signed yaw change in degrees. Zero gives a
straight. Turns have constant radius. The path is horizontal. Each unit follows the
same path at its own offset. A blocked unit stops the group. Reaching the end wins
for the escort team. A unit with a `door` offset also accepts riders. Opponents who
control a rideable unit can reverse to the last unlocked checkpoint. An uncontested
friendly escort takes priority.

[Norddal](../../maps/norddal/scenario.toml) shows all the optional settings. Put
scalar settings in `[escort]` before its nested tables.

| Setting | Meaning |
| --- | --- |
| `yaw`, `marker`, `checkpoints` | Initial yaw, zero-based unit for the moving icon and ascending distances along the path. Start is checkpoint 0. |
| `bounds` | Inner and outer escort half-widths, maximum side height, maximum rider height and deck offset relative to a pivot. Defaults to `[72.0, 208.0, 80.0, 236.0, 16.0]`. |
| `capture_ms`, `contributors` | Require an initial uncontested hold in `[escort.zones.capture]`. The default is immediate departure when escorted. |
| `sender` and `receiver` zones | Enable a parallel relay for the other team. Set positive `transmission_ms`, `return_ms`, `countdown_ms`. A courier may beat automatic transmission. `relay_wins_tie` defaults to false. |
| `relay_end_distance` | Optional distance along the path where the relay closes permanently, cancelling any countdown. Defenders then win at the time limit if the escort has not finished. |
| `outpost` and `hazard` zones | Optional controlled reinforcement point and one-shot environmental change. Use `warning_ms`, `storm_ms`, `fog` and `snow` for weather. |
| `[escort.points]`, `[escort.targets]` | Positions for effects, prompts and bot destinations, and entity targetnames for changes and sounds. Escort zones use the same centre and half-size fields as hold zones. |
| `[escort.labels]` | Task text, `back0`, `back1`, … for reverse destinations, and optional `brief_*` WAV paths for briefings. |
| `[[escort.approaches]]` | An outside-to-inside list of waypoints, a selection radius and a goal of `capture`, `sender`, `receiver` or `exit`. |
| `[[escort.spawns]]` | Bind by unique description among the first 16 `team_WOLF_objective` anchors. Match the team and keep the normal numbered spawn groups. |
| `[[escort.shots]]`, `film_ms` | Camera positions, angles and end times by winning team during the round ending. |
| `lamps`, `axles`, `[[escort.lights]]`, `[[escort.speakers]]` | Optional unit lamps, locomotive running gear, named static lights and moving or linked speaker loops. |

A spawn's `when` controls availability. Spaces mean AND, `|` means OR, and
`!` negates a condition. Use `always`, `captured`, `checkpoint1` through the last
checkpoint, `outpost`, `sent`, `relay`, `relay_closed` or `countdown`. The highest nonnegative
`priority` wins automatic selection. `auto_when` further restricts that choice.
For example, `when = "checkpoint2|relay"` with `auto_when = "checkpoint2|countdown"`
allows manual deployment as soon as the relay is active. Optional `bot` values
`defend` and `intercept` assign specialised groups.

## Configure team radio

[Dublon Island](../../maps/dublonisland/scenario.toml) names objective IDs, stages,
items and associated clips. [Iron Valley](../../maps/ironvalley/scenario.toml) maps
territory IDs, capture points and opening calls. Norddal enables `radio.escort` and
aliases numbered checkpoints to its existing recordings. Optional `[radio.banks]`
entries map an event family to a recording prefix. For example, `escort = "n"`
makes `escort_depart` use `x_n_depart` or `a_n_depart`. A specific `[radio.aliases]`
entry takes priority. Highlight bindings use the original event key, so changing
the audio keeps the marker on the same subject. Keep gameplay prerequisites
on the actual entities. Radio stages describe what to report to players.

For custom audio, include files in `src/sound/`. An entry in `[radio.clips]` supplies
the VFS path and duration in milliseconds. Prefix the clip key with `x_` for Axis or
`a_` for Allies. Here a completed native objective with ID `pump` queues a report.

```toml
[radio.clips]
x_pump_down = ["sound/outpost/pump_axis.ogg", 2300]
a_pump_down = ["sound/outpost/pump_allies.ogg", 2800]

[[radio.events]]
on = "pump"
key = "pump_down"
topic = "pump"
delay = 500
```

A later report on the same topic replaces a queued one. `urgent`, `near`, `point`
and `requires` can restrict or prioritise reports. Calls may also use the shared
[recording bank](../../crates/etgold-client/assets/sounds/hq/lines.tsv).

## Limits and compatibility

The [schema](../../crates/etgold-bsp/src/scenario.rs) accepts source version 1,
up to 128 KiB including compiled zones, 64 hold zones, 12 holds, 64 completion
cues, one escort with 16 units, 64 path segments and 16 checkpoints. Hold times
range from 1 to 3,600,000 ms and contribution caps from 1 to 128. Radio supports
16 stages, 128 reports and 1,024 custom clips. Unknown keys are errors on typed
tables. Arbitrary scripts cannot run from this file.

A world with a scenario uses manifest version 2 and requires updated software.
Worlds without one keep version 1. Original version 1 releases of the three mapped
worlds use compatibility definitions. A custom definition always takes precedence.
Check both teams, bots, blocked motion, late joins, map restart and demo playback
when playtesting. See the [architecture decision](../adr-native-map-scenarios.md)
for the original audit and acceptance cases.
