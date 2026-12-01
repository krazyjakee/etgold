# `.etgfx` presentation scripts

`.etgfx` is an **etgold-only** script format. A pk3 uses it to add presentation that stock
Wolfenstein: Enemy Territory can't express:

- **effects**: data-driven particle bursts;
- **bindings**: attach effects to game events (pickups, explosions, gibs, ...) and hide stock
  effects while they fire;
- **atmosphere**: add or override a map's weather.

The syntax follows `.shader` scripts: `COM_ParseExt` tokens, `//` and `/* */` comments,
`"quoted strings"`, and `name { ... }` blocks.

## ET:Legacy and stock clients

ET:Legacy and ET 2.60b ignore files they don't know, so a server pk3 can ship `.etgfx` next to
ordinary content with no effect on them:

| Content | etgold | ET:Legacy / 2.60b |
|---|---|---|
| Tier 1: MD3/skin/shader/sound overrides in the pk3 | yes | yes |
| Tier 2: `scripts/*.etgfx` | yes | file ignored |

Build the pack so it looks right with tier 1 alone. `.etgfx` only adds to it. Don't put
anything gameplay-relevant in it.

Reading a `.etgfx` file never marks its pk3 as *referenced* for the pure checksum (`cp`) list,
the same as `.shader` files. etgold therefore reports the same referenced paks as a stock
client.

## Where files are loaded from

- Path: `scripts/<anything>.etgfx` (directly in `scripts/`, not in subdirectories).
- Files are enumerated through the VFS in **search order**. A pk3 that ships a file with the
  same path replaces the lower-priority copy wholesale, as with `.shader` files.
- **`sv_pure 1`**: only pk3s on the server's pure list contribute. Loose files, unlisted local
  pk3s and quarantined `dlcache` paks are ignored, so the server owns the content.
- **`sv_pure 0`**: local pk3s and loose `etmain/scripts/*.etgfx` files contribute too (ET's usual
  trust model). Per-map pak scoping and `dlcache` quarantine still apply.
- The etgold client rebuilds the set whenever the pak set changes (connect, map change, finished
  download).
- The player can turn all `.etgfx` bindings and atmosphere overrides off with `cg_modEffects 0`
  (#32).

## Merge rules

Higher priority means a later pk3 in the search order. Inside one file, a later block has
higher priority than an earlier one for effects and bindings.

- **Effects**: one per name (case-insensitive, `\` and `/` are equivalent). The highest-priority
  definition wins.
- **Bindings**: one per `(event, filter)` pair. The highest-priority binding replaces lower ones
  wholesale, including their `spawn` and `suppress` lists. Bindings with different filters, and
  the unfiltered binding, accumulate: they all fire when they match.
- **Atmosphere**: blocks are tried in priority order. Higher-priority files come first, and
  inside a file the blocks are tried top to bottom. The first block that *applies* wins (see
  `unlessMapHas`), so put specific map lists before a `maps *` fallback.
- A `spawn` of an effect that no loaded file defines is dropped with a warning.

## Errors and forward compatibility

All content is treated as untrusted. Mistakes never stop a load:

- Unknown top-level blocks, unknown keywords, unknown values (for example `blend holographic`,
  `suppress confetti`) and nested `{ }` blocks are **skipped with one warning**. A pack written
  for a newer etgold therefore still loads on an older one, with fewer features.
- A known keyword with unusable arguments (missing, non-numeric, name too long) **drops the
  whole block** with a warning. Other blocks are unaffected.
- A block missing its closing `}` is dropped.
- Out-of-range numbers are **clamped** to the ranges below. Extra arguments are ignored with a
  warning.
- Each distinct problem is logged once per load (`tracing` target `etgfx`).

### Limits

| Limit | Value |
|---|---|
| File size | 256 KiB (larger files are skipped) |
| Total source per load | 2 MiB, at most 64 files (highest priority kept) |
| Effects | 256 |
| Bindings per event | 32 |
| Atmosphere blocks | 64 |
| `spawn` targets per binding | 8 |
| `color` keys per effect | 16 |
| `maps` globs per atmosphere | 32 |
| Particles per burst (`count`) | 1024 before quality scaling |
| Names (effect, sprite, filter, map glob) | 63 characters |
| Atmosphere string | 1023 characters |
| Arguments per statement | 16 |

## Syntax

```
// comment
/* comment */
<block-keyword> <header args...>
{
    <keyword> <args...>          // one statement per line,
    <keyword> <args...>; <kw> .. // or separated by ';'
}
```

Keywords are case-insensitive. The opening `{` may be on the header line or on the next line.
Numbers are plain decimals (`-300`, `0.5`, `1e3`). Values like `1.5x`, `nan` and `inf` are errors.

---

## `effect <name> { ... }`

Defines a particle burst. `<name>` is up to 63 characters and is usually namespaced
(`xmas/present_burst`). Every keyword is optional, so an empty block is a valid white puff.

| Keyword | Arguments | Default | Range / notes |
|---|---|---|---|
| `count` | `<min> [max]` | `16 16` | 1–1024 particles per burst, rounded. Scaled by the player's particle quality. |
| `lifetime` | `<min> [max]` | `1 1` | 0.01–30 seconds, random per particle |
| `sprite` | `<shader>` | none (soft dot) | Shader or texture name, resolved like any shader. If it's missing, the built-in sprite is used. |
| `size` | `<size>` / `<start> <end>` / `<start> <mid> <end>` | `2 2 2` | 0–1024 units at birth, half life and death. With two values, mid is their average. |
| `color` | `<t> <r> <g> <b> [a]` | white, alpha 1 → 0 | Gradient key at normalized age `t`. Every value is clamped to 0–1, alpha defaults to 1. Repeat for more keys (max 16). Keys are sorted by `t`. |
| `velocity` | `sphere <min> [max]` | `sphere 50 100` | Random direction, speed in units/s (0–8192) |
| | `cone <angle> <min> [max]` | | Within `<angle>` degrees (0–180) of the event direction, such as the surface normal or hit direction. `+Z` (up) when the event has none. `cone 90` is a hemisphere. |
| | `direction <x> <y> <z> <min> [max]` | | Fixed world direction (id Tech 3 axes, `+Z` up), normalized. A zero vector becomes `+Z`. |
| `gravity` | `<z>` | `0` | −8192–8192 units/s² on the world Z axis. Negative values fall, ET's world gravity is 800. |
| `drag` | `<d>` | `0` | 0–100, linear velocity damping per second |
| `radius` | `<r>` | `0` | 0–1024 units. Particles start inside a sphere of this radius around the origin. |
| `blend` | `add` \| `alpha` \| `premultiplied` \| `multiply` | `alpha` | Aliases: `additive`, `blend`, `premultiply`, `filter` |
| `orient` | `billboard` \| `velocity` | `billboard` | `velocity` stretches and aligns sprites along their motion (sparks, tinsel) |

For `<min> [max]` pairs a single value means a fixed value. The pair is reordered if `min > max`.

## `on <event> [filter] { ... }`

Binds effects to a cgame presentation event. The effect spawns at the event origin and uses the
event direction.

| Event | Fires on | Filter |
|---|---|---|
| `item_pickup` | `EV_ITEM_PICKUP`, `EV_ITEM_PICKUP_QUIET`, `EV_GLOBAL_ITEM_PICKUP` | `health`, `ammo`, `weapon`, or an item classname (`item_health_large`) |
| `explosion` | missile / explosion events | weapon name (`grenade`, `dynamite`, `airstrike`, ...) |
| `gib` | `EV_GIB_PLAYER` | none |
| `blood` | blood impacts | none |
| `death` | obituary / death events | none |
| `spawn` | player (re)spawn | none |

The filter is a single case-insensitive word. Without a filter the binding fires for every
occurrence of the event. With one, it fires only when the event matches the filter. An
`on item_pickup` and an `on item_pickup health` binding both fire on a health pickup.

| Keyword | Arguments | Notes |
|---|---|---|
| `spawn` | `<effect> [effect...]` | Effects to spawn (max 8 per binding, duplicates ignored). Can be repeated. |
| `suppress` | `<stock> [stock...]` | Hide the stock effect **only while this binding fires**. Player cvars such as `cg_showblood` are not changed. |

Stock effects for `suppress`:

| Name | Hides |
|---|---|
| `blood` | blood puffs and blood splatter decals |
| `gibs` | the gib burst |
| `explosion` | explosion fireballs and mortar blasts |
| `smoke` | smoke plumes |
| `sparks` | impact sparks |
| `splash` | water splashes |

## `atmosphere { ... }`

Adds or overrides map weather. ET:Legacy reads weather only from the BSP worldspawn `atmosphere`
key, so this block is etgold-only and stock clients see the map's own weather.

| Keyword | Arguments | Default | Notes |
|---|---|---|---|
| `maps` | `<glob> [glob...]` | `*` | Map names (without `maps/` and `.bsp`). Case-insensitive, `*` matches any run of characters and `?` matches one. Can be repeated (max 32 globs). |
| `unlessMapHas` | none | off | Apply only when the map has no `atmosphere` of its own. Without it, the block replaces the map's weather. |
| `effect` | `"<ET atmosphere string>"` | required | Standard ET worldspawn syntax, parsed by the same code: `T=SNOW` / `T=RAIN`, `B=`, `C=`, `G=`, `BV=`, `GV=`, `W=`, `D=`. Quote it, because it contains spaces. |

A block without `effect` is dropped. A block that is skipped because of `unlessMapHas` doesn't
count as a match, so the next applicable block (if any) is used. The override respects
`cg_atmosphericEffects` and `cg_modEffects`.

---

## Full example

```
// scripts/xmas.etgfx (ships in the server's xmas pk3)

effect xmas/present_burst
{
    count 60 120                 // min max, scaled by particle quality
    lifetime 0.6 1.4
    sprite gfx/xmas/confetti     // shader name, resolved like any shader
    size 1.5 3.0 0               // start mid end
    color 0.0  1 0.1 0.1 1       // gradient key: t r g b a (repeatable)
    color 1.0  1 1   1   0
    velocity sphere 80 200
    gravity -300
    drag 1.5
    blend add
}

effect xmas/tinsel
{
    count 20 40
    lifetime 0.8 1.6
    sprite gfx/xmas/tinsel
    size 2 1
    color 0 1 0.85 0.2 1
    color 1 1 1 1 0
    velocity cone 60 120 260     // around the gib direction
    gravity -500
    orient velocity
    blend add
}

on item_pickup health
{
    spawn xmas/present_burst
}

on gib
{
    spawn xmas/tinsel
    suppress blood
}

// Snow on every map that has no weather of its own.
atmosphere
{
    maps *
    unlessMapHas
    effect "T=SNOW,B=5 10,C=0.5,G=0.3 2,BV=50 50,GV=20 30,W=1 2,D=2000"
}
```

## How etgold runs it

The client side lives in `crates/etgold-client/src/vfx/modfx.rs` (and the weather code for
`atmosphere`).

- **Reloading.** The set is rebuilt whenever the mounted VFS changes: connecting, changing map, or
  finishing a download. Effects are compiled once per reload.
- **Opt-out.** `cg_modEffects 0` turns off effects, bindings, suppression and atmosphere
  overrides; `1` (default) turns them back on immediately.
- **Event origin.** Effects spawn at the stock event's origin: the picking player's origin for
  pickups, the blast centre for explosions, the hit point for blood, and the centre of the gib
  chunks for gibs. `dir` is the surface normal where the event has one, otherwise up.
- **Event size.** Bigger events spawn more particles and spread them further: the particle count,
  speed and spawn radius are multiplied by a per-event `power` (1 for a hand grenade, up to 3 for
  the largest blasts; scaled by the hit size for blood and gibs).
- **Filters available today.** `item_pickup` gets `health` or `ammo`; `explosion` gets
  `grenade`, `landmine`, `panzerfaust`, `satchel`, `dynamite`, `artillery` or `airstrike`.
  `death` and `spawn` are accepted by the parser but no client event fires them yet.
- **`suppress`.** When a binding fires, its `suppress` list hides those stock effects within
  192 units of the event for 0.25 seconds. That covers the event's own stock effect
  (`on blood { suppress blood }` hides the puff) and effects it causes nearby
  (`on gib { suppress blood }` hides the gib's blood, `on explosion { suppress smoke }` the
  blast smoke). `smoke`, `sparks` and `splash` have no event of their own, so they can only be
  hidden this way.
- **Budget.** At most 64 `.etgfx` emitters are alive at once; the oldest is removed first.
  Particle counts follow the player's particle-quality setting.

## For engine developers

The parser, IR and loader are in `crates/etgold-cgame/src/etgfx/` and contain no Bevy code:

- `etgfx::EtgfxSet::load_from_vfs(&vfs)` builds the merged set (`from_sources` for an explicit
  list of `(path, text)` in search order, lowest priority first).
- `set.effect(name)`, `set.matching_bindings(event, &filters)`, `set.suppresses(...)`,
  `set.atmosphere_for_map(map, map_has_atmosphere)`.
- `EtgfxEvent::from_vfx_kind` and `StockEffect::covers_vfx` / `covers_decal` map the IR to the
  existing cgame `VfxKind` / `DecalKind` outputs.
- The fuzz target is `fuzz/fuzz_targets/fuzz_etgfx.rs`.
