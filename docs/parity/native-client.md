# Native (.egw) server ↔ stock ET: player-facing parity audit

**Date:** 2026-12-04 · **Issue:** #186 · **Baseline:** stock ET 2.60b / ET:Legacy cgame and UI · **Subject:** what a player sees, hears and can do on a native `.egw` server (Rust host, `crates/etgold-server/src/vehicles/**`, `objectives.rs`, `server/territory_bridge/**`) when connected with `etgold-client`.

This complements the server-side audit [`native-host.md`](native-host.md) (#170). Row IDs such as `E#72` refer to that file's sections, and are not repeated here. The audit was done by reading code only (HEAD `0c3cdfd` plus the working tree).

Native-host batches 1 and 2 (`7fb199e`, `eb6d857`) landed after `native-host.md` was written. They fixed several E rows that are now **stale in that file**: `EV_BULLET`, `EV_PLAYER_HIT`, `EV_PAIN`, `EV_GIB_PLAYER`, `EV_MEDIC_CALL`, `STAT_MAX_HEALTH` (`support.rs:53-180`), `EF_TELEPORT_BIT` (`player.rs:542`), broadcast obituaries (`damage.rs:470-501`), reinforcement waves (`host/reinforce.rs`), player anims (`host/anim.rs`) and Legacy chat (`host/chat.rs`). The coordinator should refresh `native-host.md` rows E#1-4, E#13, E#22, E#43-45, E#67 and E#75-76.

## Legend

- **Status:** Match / Partial / Missing. **In progress (#N)** means another worker owns the row and it was not audited deeply.
- **Gap:** **S** = server data is not supplied by the native host, **C** = the client UI does not display data that is present, **S+C** = both. The client is a stock-protocol client, so most gaps are **S**: `etgold-client` already ports the stock cgame/UI paths and falls back to `CS_PLAYERS` or local state where it can.
- **Size:** S (under 50 lines), M (a few hundred lines in 1-2 files), L (new subsystem).

### What the native host answers today

The native client-command set is small. `vehicles/host/infantry.rs:281-352` handles `callvote`/`vote` (via `vote.rs`), `seat`, `class`/`setclass`, `team`, `tapout`/`forcetapout`/`limbo`, `kill`, the chat family (`host/chat.rs:114-126`: `say*`, `vsay*`) and `resupply`. The territory bridge adds `setspawnpt`, `rally`, `construct_spawn`, `sabotage`, `fireteam`, `imready` (`server/net_loop/client_commands.rs:310-335`). **Nothing else is answered**: not `score`, `follow*`, `sgstats`/`stshots`/`weaponstats`, `where`, `ignore`, `ref`, `specinvite` or `mapvote`. Any client UI that sends these gets silence.

## 1. HUD

| # | Feature | Stock source | Native: server data | Client display | Status | Gap | Evidence / notes |
|---|---|---|---|---|---|---|---|
| H1 | Chat area (global, team, fireteam, location) | `chat` / `tchat` | Legacy `chat "name^7: msg" clientNum` and `tchat ... x y z` (`host/chat.rs`, E#75) | `ui/hud/chat.rs`, `ui/chat.rs:87` (`format_chat_line`) | In progress (#185) | - | Server side already wired; #185 covers the remaining client work. |
| H2 | Chat history (scrollback, history key) | `cg_chatHistory` / `+chathistory`-style key | n/a (client-only) | Only a 32-line input-recall buffer (`ui/chat.rs:172`, `push_history`); no scrollback view | In progress (#185) | C | Not re-audited. |
| H3 | Voice-chat text and `vsay` sprite | `vchat`/`vtchat`/`vbchat` | Legacy layout (`host/chat.rs`, E#76) | `audio/voice.rs`, `ui/quickmessage*` | Match | - | |
| H4 | Objective / construction / dynamite / mines popups (`EV_POPUPMESSAGE`, PM_*) | `G_PopupMessage` | **Not sent.** Objectives emit `cpm` / `cp` / `print` / `bp` text only (`vehicles/objective_hooks.rs:275-289`); no `EV_POPUPMESSAGE`, no team icon variants | `ui/popups.rs`, `ui/popups/feed.rs` render `cpm` lines and `EV_POPUPMESSAGE` (`etgold-cgame/src/events/popup.rs`) | Partial | S | Plain text works; the stock icon + team-colour popups never appear. Dynamite plant/defuse and mine-spotted popups have no source at all (E#51). |
| H5 | Obituaries / kill feed | `EV_OBITUARY` | Broadcast temp entity (`damage.rs:470-501`) | `ui/popups/feed.rs` obituary text + icon | Match | - | Fixes E#45. |
| H6 | Centre-print | `cp` | `cp` for objectives, votes, fireteam, resupply, revive prompts (`infantry.rs:333-349`) | `ui/hud_timers.rs` / centre-print path | Match | - | Revive "You have been revived by X" cp is still missing (E#47). |
| H7 | Crosshair names (players) and teammate health | `identifyClient`, `identifyClientHealth` | Not set; `usercmd.identClient` is parsed (`game_abi/ffi_types.rs:373`) but never consumed | `bridge/viewmodels/crosshair.rs:113-135`; name draw in `ui/crosshair.rs` (`cg_drawCrosshairNames`) | In progress (#173/#175) | S | Client falls back to max health without `identifyClient` or `tinfo` (E#32, E#73). |
| H8 | Crosshair names/health for vehicles | n/a in stock (ETGold) | `vehicle_state.rs` hull health | `ui/vehicle_hud.rs` | In progress (#173/#175) | S+C | |
| H9 | Cursor hints | `serverCursorHint` | ACTIVATE, BUILD, CONSTRUCTIBLE, DYNAMITE, DISARM, MG42 (`host/interaction.rs:385-427`, `splash.rs`); no HINT_REVIVE, HINT_PLYR_FRIEND/NEUTRAL, HINT_CHAIR, HINT_BREAKABLE, HINT_HEALTH/AMMO (E#33) | `ui/overlays/cursor_hint.rs` draws the server hint and adds local ladder/knife/water hints | Partial | S | Medics get no revive hint. Cabinet and pack hints depend on #174. |
| H10 | Charge bar | `STAT_*` + `classWeaponTime`, `CS_CHARGETIMES` | `host.rs:42-62`, `game_host.rs:86` (E#65) | `ui/hud_extras/charge.rs` | Match | - | No skill modifiers (needs XP, row H17). |
| H11 | Compass: teammates, fireteam, objectives, spawn flags, landmines | `entnfo`, `tinfo`, entities | Teammates only inside PVS (entities); no `tinfo`/`ME_PLAYER` for the rest of the team; landmine map markers missing (E#74); territory flags come from the territory wire | `ui/compass.rs` + `ui/compass/hud_nodes.rs`; fireteam members from `CS_FIRETEAMS` | Partial | S | Local player, fireteam and territory objectives work; far teammates, revive icons and enemy mines do not. |
| H12 | Command map (`+mapexpand`, automap) with teammates, objectives, mines | same | Same as H11; radar contacts via `entnfo` (`objective_hooks.rs:674-726`) | `ui/command_map.rs`, `ui/command_map/icons.rs:241` (exact positions from entities, else `tinfo`) | Partial | S | Territory overlay is rendered (`TerritoryMapOverlayRef`). Missing `ME_PLAYER` for out-of-PVS teammates, `ME_PLAYER_REVIVE`, `ME_LANDMINE`, `ME_CONSTRUCT`, `ME_COMMANDMAP_MARKER`. |
| H13 | Reinforcement timer | serverinfo `g_*limbotime`, `CS_REINFSEEDS` | Published by `host/reinforce.rs` | `ui/hud_timers.rs`, `ui/spectator.rs:64` | Match | - | Fixes E#67. |
| H14 | Fireteam overlay and member health | `CS_FIRETEAMS`, `tinfo` | `CS_FIRETEAMS` match (E#71); no `tinfo`, so no per-member health/weapon/location | `ui/fireteam/overlay.rs`, `ui/fireteam/hud_nodes.rs` | Partial | S | Names and roster work; health bars are empty. |
| H15 | Health, ammo, stamina, weapon-heat HUD | `ps` stats | `STAT_HEALTH`, `STAT_MAX_HEALTH` now written (`support.rs:53-180`) | `ui/hud_head.rs`, `bridge/viewmodels/ammo.rs` | Match | - | Landmine ammo count shows 0 without `ET_GAMEMANAGER` (E#61). |
| H16 | Team landmine count (`ET_GAMEMANAGER`) | `ET_GAMEMANAGER` | Missing (E#61) | `bridge/viewmodels/ammo.rs:186-193` | Missing | S | |
| H17 | XP / rank / skill HUD (`CG_DrawXP`, skill bars, rank icons, XP popups) | `STAT_XP`, `PERS_SCORE`, `CS_PLAYERS r/m/s` | None (`NATIVE_SKILLS = [0; ..]`, E#25); owner decided to port (workstream 16) | `ui/hud_extras/skills.rs`, `ui/popups/feed.rs` XP stacking | Missing | S | The client UI exists and is dormant. |
| H18 | "Press X" / spawn / revive prompts | local `ps` flags, `cp` | `+activate`, "Press ... to deploy" use local state | `ui/input_hints.rs`, `ui/hud/spawn.rs`, `ui/spectator.rs:428-449` | Match | - | The native-only vehicle "enter" prompt exists too (`cursor_hint.rs:153-243`). |
| H19 | Damage direction, hit crosshair flash | `damage*`, `EV_PLAYER_HIT` | Both supplied now (`damage.rs`, `host/weapons.rs`) | `ui/damage.rs` | Match | - | |
| H20 | Territory / objective status strip | `CS_WOLFINFO`, `CS_TERRITORY_*` | `server/territory_bridge.rs`, `territory/wire.rs` | `ui/territory_hud.rs` | Match | - | ETGold-native element, richer than stock. |
| H21 | Objective carry / `PW_REDFLAG` icon, disguise icon | `ps.powerups` | Missing (E#31) | `ui/hud_head.rs` | Missing | S | No carriable objectives or disguise natively. |

## 2. Menus

| # | Feature | Native: server data | Client UI | Status | Gap | Evidence / notes |
|---|---|---|---|---|---|---|
| M1 | Limbo: team, class, weapon, spawn point, on join and on death | `team`, `class` (with weapons) and `setspawnpt` are handled; players start as spectators with the menu open (`host.rs:115`) | `ui/limbo.rs`, `ui/limbo/*`, `ui/join_flow.rs` | In progress (#177) | - | Spawn selection is supported via `setspawnpt` on territory maps. |
| M2 | Scoreboard with ranks, XP, ping, class | `score` is unanswered, so no `sc0`/`sc1` (E#72); `snapshots.rs:171` supplies only `PERS_SCORE`, which is always 0 | `ui/scoreboard/model.rs:54-85` sends `score`, falls back to `CS_PLAYERS` rows (`model.rs:270-279`) | Partial | S | Names and teams show; score, XP, rank, kills, deaths, ping and class columns are empty or stale. Depends on H17 for ranks. |
| M3 | Vote UI (callvote menus, vote HUD, F1/F2) | `CS_VOTE_*` (E#70) and `vote.rs` | `ui/vote_menu.rs`, vote HUD | Match | - | The `cg_ui_voteFlags` source (`vote_allow_*` bits) was not found in the native host or `etgold-cgame`; per-type greying is unverified and likely shows everything as allowed. Check on playtest. |
| M4 | Fireteam menu (create, invite, apply, kick, promote) | `fireteam` subcommands in `territory_bridge/fireteam.rs:29-250` | `ui/fireteam/menus.rs`, `ui/fireteam/commands.rs` | Match | - | |
| M5 | Quick-chat menu (`vsay`, `mp_QuickMessage`) | `vsay*` handled | `ui/quickmessage.rs`, `quickmessage/wheel.rs` | Match | - | |
| M6 | Stats screens: `+stats`, `statsdump` | `sgstats`, `weaponstats` unhandled; no `ws`/`gstats` (E#78) | `ui/stats.rs:548-583` requests every 2 s and shows an empty window | Missing | S | The client UI and parsers exist (`stats.rs:621-633`). |
| M7 | Topshots (`+topshots`) | `stshots` unhandled; no `wbstats` | `ui/stats.rs:563-570`, overlay at `stats.rs:752-790` (shows an empty list) | Missing | S | Needs server-side per-weapon hit/shot/kill counters. |
| M8 | `+objectives` window | n/a (local) | `ui/stats.rs:570` | Partial | S | Lists objectives from `CS_OID_*`/`CS_MULTI_*`, which native does not publish (E#68); the territory strip is the real source. |
| M9 | Intermission and debriefing | `CS_INTERMISSION*` and `imready` (territory only, `territory_bridge.rs:60-139`) | `ui/debriefing/*` | Partial | S | Non-territory `.egw` maps have no end-of-round (D#10). Stats pages are empty (M6). |
| M10 | Map vote after the match | No `immaplist`, `immapvote` or `imvotetally` (grep of `etgold-server/src` finds none) | `ui/debriefing/map_vote.rs` | Missing | S | `vote.rs` handles `callvote map`; the post-match vote page never gets data. |
| M11 | Class / weapon preview, loadout stats | n/a | `ui/limbo_preview.rs`, `limbo/panels.rs` | Match | - | |
| M12 | Server MOTD, `ref`, `ignore`, `specinvite` | None of `ref`, `ignore`, `specinvite` is handled (`ui/chat.rs` implements ignore locally) | `bridge/cgame_cmds.rs:79` forwards them | Missing | S | Low priority; `ref` is the admin tool. |

## 3. Audio

| # | Feature | Native: server data | Client | Status | Gap | Evidence / notes |
|---|---|---|---|---|---|---|
| A1 | Voice chats (`vsay`) | `vchat` family (E#76) | `audio/voice.rs`, positional voice | Match | - | |
| A2 | Objective announcer lines (build, plant, capture voice-overs) | `EV_GLOBAL_TEAM_SOUND` not sent (E#51) | `events/table.rs`, `audio/announcer.rs` (warmup, fight, reinforcement warning only) | Partial | S | Territory HQ voice lines exist (`etgold-cgame/src/territory/announcer.rs`, stock `vo_axis`/`vo_allies`). Per-objective lines ("Axis team has destroyed ...") never play. |
| A3 | Hitsounds | `EV_PLAYER_HIT` (`host/weapons.rs`, `splash.rs:280`) | `events/effects` plays head/body/team hit | Match | - | Fixes E#44. |
| A4 | Weapon fire / reload / switch SFX | pmove events (`infantry.rs:626-636`, E#12) | `events.rs` | Match | - | |
| A5 | Impact, blood, ricochet SFX | `EV_BULLET` (`hitbox.rs:19`), `EV_MISSILE_HIT/MISS` | `events/effects` | Match | - | Fixes E#43. Explosion shake (`EV_SHAKE`), dust, debris are still missing (E#50): Missing, S, size S. |
| A6 | Pain, death, gib, medic-call SFX | `EV_PAIN`, `EV_GIB_PLAYER`, `EV_MEDIC_CALL` (`damage.rs:43-48`) | `events` | Match | - | |
| A7 | Vehicle engine, turret and MG SFX | `vehicle_state.rs` flags | `audio/vehicle_engine.rs`, `ui/vehicle_hud.rs` | Match | - | ETGold-native. |
| A8 | Distant combat and far engines | Broadcast far noise cues (`vehicles/far_noise.rs`, `etgold_net::far_noise`): gunfire bursts, explosions, cannon, running engines; native profiles only | `audio/distant/`: delayed, lowpassed stock `*_far.wav` one-shots and far engine loops | Match | - | #171. Fills in past the stock echo / far-explosion distances and for LOS-culled sources; cues are snapped to a 256u grid. |
| A9 | Ambient speakers (`target_speaker`, `ET_SPEAKER`) | Not supported: no `ET_SPEAKER` in `etgold-server/src`; `etgold-modkit/src/init_world.rs` writes the entity but the host ignores it (E#62, `native-host.md` tier 1) | `audio/speakers.rs` handles BSP and `ET_SPEAKER` entities | Missing | S | Native maps are silent apart from music. |
| A10 | Cabinet / pack pickup sounds | `EV_ITEM_PICKUP` (E#48) | `events/effects/items.rs` | In progress (#174) | - | |
| A11 | Footsteps, land, fall | pmove events plus fall damage (`world_effects.rs`) | `events` | Match | - | Fall damage landed in batch 2. |

## 4. Input and commands

Default binds come from `input/binds.rs` (stock W:ET layout plus the Modern/Classic overrides at `binds.rs:505-519`). The question for each is whether the command does something on native.

| # | Bind / command | Client handler | Native effect | Status | Gap | Notes |
|---|---|---|---|---|---|---|
| I1 | Chat keys (`messagemode*`) | `ui/mod.rs:612-626` | Chat works (H1) | Match | - | |
| I2 | Chat-history key | none found | none | In progress (#185) | C | |
| I3 | `+stats` (default ALT) | `ui/stats.rs:548` | Sends `sgstats`; no reply, empty window | Missing | S | M6. |
| I4 | `+topshots` (RIGHTCTRL / CTRL) | `ui/stats.rs:563` | Sends `stshots`; no reply | Missing | S | M7. |
| I5 | `+mapexpand` (M, G) | `ui/command_map.rs:456` | Works; content limited (H12) | Partial | S | |
| I6 | `+objectives` (O) | `ui/stats.rs:570` | See M8 | Partial | S | |
| I7 | `mvactivate` (N / M) | `render/multiview/commands.rs:107` | Sends the multiview command; no native handler | Missing | S | Shoutcaster / multiview is stock-only; consider hiding or no-op on native (size S). |
| I8 | `+vstr` | `cmd/cvars.rs:29`, `ui/settings/import.rs:165` | Client-side cvar-script command; independent of the server | Match | - | |
| I9 | `+activate` (use, build, revive, vehicles) | usercmd button | Handled (`infantry.rs:312-340`) | Match | - | No medic revive hint (H9). |
| I10 | `mp_fireteammsg` (Z), `mp_fireteamwindow` | `ui/fireteam/commands.rs:148-245` | Fireteam works (M4) | Match | - | |
| I11 | `follownext` / `followprev` (attack / alt-fire while spectating) | `bridge/cgame_cmds.rs:79-80` | Unhandled (E#79) | Missing | S | See section 5. |
| I12 | `weaponstats`, `where`, `ref*`, `specinvite`, `ignore` | forwarded | Unhandled | Missing | S | Low priority. |
| I13 | `+reload`, `+prone`, `+sprint`, `+leanleft/right`, weapon select, `+speak` | `input/*` | pmove-driven or local | Match | - | Lean bits on the wire are fixed by batch 1 (`E#4`, verify on playtest). |

## 5. Spectating and limbo

| # | Feature | Native: server data | Client | Status | Gap | Evidence / notes |
|---|---|---|---|---|---|---|
| S1 | Free spectator | `PmType::Spectator` pmove (`infantry.rs:358-390`) | `ui/spectator.rs` | Match | - | |
| S2 | Follow-cam when dead (limbo / wounded) | No `PMF_FOLLOW`, no follow target, so a dead player sees the static body (E#36, E#79) | `ui/spectator.rs:182-242` draws "Viewing X" and key help | Missing | S | Part of #177 for the limbo timing; the follow-cam itself is not covered there. |
| S3 | Cycle between players (`follownext` / `followprev` / `follow <n>`) | Unhandled (section 4, I11) | `spectator.rs:192-193` prompts for the keys | Missing | S | The prompt promises a feature that does nothing. |
| S4 | Spectator nameplates / `cg_drawSpectatorNames` | Entities in PVS | `ui/spectator.rs:314` | Match | - | |
| S5 | Follow-cam HUD of the followed player (health, ammo, reinforcement) | Needs the target's `ps` (`PMF_FOLLOW` copy) | `ui/spectator.rs:64-67` | Missing | S | Falls out of S2. |
| S6 | Limbo reinforcement countdown and deploy | `host/reinforce.rs` | `ui/spectator.rs:228-240` | Match | - | |
| S7 | Spectator invites / locking (`specinvite`, `speclock`) | Unhandled | `bridge/cgame_cmds.rs` | Missing | S | Low priority. |

## Summary

| Area | Rows | Match | Partial | Missing | In progress |
|---|---|---|---|---|---|
| 1 HUD | 21 | 10 | 5 | 3 | 3 |
| 2 Menus | 12 | 4 | 3 | 4 | 1 |
| 3 Audio | 11 | 8 | 1 | 1 | 1 (+1 Partial) |
| 4 Input | 13 | 6 | 2 | 4 | 1 |
| 5 Spectating | 7 | 3 | 0 | 4 | 0 |

(Counts are approximate; rows that span two statuses are counted in the first.)

**Pattern:** the client is largely complete. Almost every remaining gap is a command or data feed the native host never sends (`score`, `follow*`, stats, `tinfo`, `identifyClient`, `EV_POPUPMESSAGE`, `EV_GLOBAL_*_SOUND`, `ET_SPEAKER`). This confirms the server-side audit: fix the feeds and the existing UI lights up.

## Proposed batches

1. **Follow-cam and spectator cycling** (S2, S3, S5, S7, I11): handle `follow`, `follownext`, `followprev`; add `PMF_FOLLOW` with a follow target and copy the target's `ps` for dead and spectating clients (wounded view-lock too, E#35). Size M. Coordinate with #177 (limbo on join and death).
2. **Scoreboard and team-info feeds** (M2, H14, H11/H12 teammates, H7 data side): answer `score` with `sc0`/`sc1`, send a periodic `tinfo`, set `identifyClient` / `identifyClientHealth` from `usercmd.identClient`, add `ME_PLAYER`/`ME_PLAYER_REVIVE` to `entnfo`. Size M. Overlaps #173/#175 for the crosshair part; take only the shared data feeds.
3. **XP, rank and skill progression on the wire** (H17, H10 modifiers, M2 columns, H21): `STAT_XP`, `PERS_SCORE`, `CS_PLAYERS r/m/s`, XP popups on kills, revives, builds and objectives. Size L. This is workstream 16 of `native-host.md`.
4. **Objective feedback: popups and announcer lines** (H4, A2, H6 revive cp, E#47): emit `EV_POPUPMESSAGE` (PM_DYNAMITE, PM_CONSTRUCTION, PM_MINES, PM_OBJECTIVE, PM_DESTRUCTION) and `EV_GLOBAL_TEAM_SOUND` voice lines from the objective hooks, plus the revive centre-print. Size M.
5. **Stats, topshots and weapon accuracy** (M6, M7, M8, I3, I4, I12): per-client weapon hit/shot/kill/headshot counters, then `sgstats`/`ws`, `stshots`/`wbstats`, `weaponstats` and `gstats`; fill `CS_OID_*` for the `+objectives` list. Size M-L.
6. **Intermission, map vote and round end** (M9, M10): `immaplist`/`immapvote`/`imvotetally` and a timelimit/end for non-territory `.egw` maps (D#10). Size M.
7. **World HUD polish: hints, mines, ambient** (H9 HINT_REVIVE/HINT_PLYR_*, H16 `ET_GAMEMANAGER` mine counts, H12 `ME_LANDMINE`, A9 `target_speaker`/`ET_SPEAKER`, A5 `EV_SHAKE`/dust/debris): each is a small local fix. Size M in total.
8. **Native-only UI hygiene** (I7, M12, M3 vote flags): hide or no-op multiview and `ref`/`specinvite` entries on native, publish `vote_allow_*` flags so the vote menu greys correctly, refresh the stale E rows in `native-host.md`. Size S.

Already owned elsewhere: #185 (chat, vsay, chat history), #173/#175 (crosshair names, vehicle health), #177 (limbo on join and death), #174 (cabinets), #171 (distant audio).
