# ETGold Dedicated Server Operations Guide (`etgold-ded`)

`etgold-ded` is ETGold's pure-Rust, Bevy-free dedicated server binary (`crates/etgold-server`). It serves as a drop-in replacement for `etlded` on Classic Protocol 84 servers while automatically unlocking ETGold Native large-scale battles (up to 128 players, `.egw` worlds, drivable multi-crew vehicles, line-of-sight anti-ESP interest management, and territory modes).

---

## 1. Installing and Launching `etgold-ded`

### 1.1 Drop-In Replacement for `etlded`

Point `etgold-ded` at your existing `fs_basepath` (containing `etmain/` and any mod directories such as `legacy/`) and writable `fs_homepath`.

```bash
etgold-ded \
  --basepath /opt/et \
  --homepath /var/lib/etgold \
  --fs-game legacy \
  +set net_ip 0.0.0.0 \
  +set net_port 27960 \
  +set dedicated 2 \
  +exec server.cfg \
  +map oasis
```

If `--qagame` is omitted on Classic maps, `etgold-ded` automatically discovers `qagame.mp.*` inside `fs_homepath` and `fs_basepath`, or falls back to the built-in `BuiltinClassicGameHost` when no external game library is present. Native `.egw`, vehicle, or `> 64`-player maps automatically run on `NativeVehicleGameHost`.

### 1.1b Container Images (GHCR)

Tagged releases publish server container images to GitHub Container Registry (`dist/docker/`):

- **`ghcr.io/krazyjakee/etgold-server:latest`** (and `:<version>`, `:<major>.<minor>`, `linux/amd64`) — default ETGold dedicated server expanding pinned `etlegacy/server:v2.86.2` (`/legacy/server`, `/legacy/homepath`, UID/GID `1000:1000`), bundling `legacy/qagame.mp.x86_64.so`, `legacy_v2.86.2.pk3`, Omni-Bot 0.93, WolfAdmin 1.2.1, and `ironvalley.pk3` (at `/legacy/server/legacy/ironvalley.pk3`) while running `etgold-ded`.
- **`ghcr.io/krazyjakee/etgold-server:minimal`** (and `:<version>-minimal`, `linux/amd64` + `linux/arm64`) — bare Debian 13 `etgold-ded` image (`/etgold/server`, `/etgold/homepath`, UID/GID `1000:1000`) bundling `ironvalley.pk3` (at `/etgold/server/etmain/ironvalley.pk3`), intended for ARM64 hosts or Native-only `.egw` servers.

Both images bundle `ironvalley.pk3` and default `SV_MASTER1` to `master.etlegacy.com` and `SV_MASTER2` to `etmaster.idsoftware.com` (set `SV_MASTER1=""` / `SV_MASTER2=""` to disable), supporting `FS_GAME`, `SERVER_CONFIG`, `NET_PORT`, `FS_BASEPATH`, and `FS_HOMEPATH`.

> **Volume mount note:** Mounting a host directory directly onto `/etgold/server/etmain` in `:minimal` (or onto `/legacy/server/legacy` in `:latest`) shadows the image's bundled `ironvalley.pk3`. On `:minimal`, bind-mount `pak0.pk3`, `pak1.pk3`, and `pak2.pk3` individually into `/etgold/server/etmain/` (read-only) and place custom `.pk3` packs under `/etgold/homepath/etmain`—or copy `ironvalley.pk3` into your mounted `etmain/` directory. On `:latest`, mounting `/legacy/server/etmain` for stock `pak0..2.pk3` leaves `/legacy/server/legacy/ironvalley.pk3` intact.

### 1.2 CLI Options

| Flag | Description | Default |
| :--- | :--- | :--- |
| `-h`, `--help` | Print CLI usage and exit | — |
| `--port <PORT>` | UDP listen port (`net_port`) | `27960` |
| `--basepath <DIR>` | Base directory containing `etmain/` (`fs_basepath`) | Current working directory |
| `--homepath <DIR>` | Writable server data directory (`fs_homepath`) | Unix: `$XDG_DATA_HOME/etgold` or `~/.local/share/etgold`; Windows: `%APPDATA%\etgold` or `%USERPROFILE%\etgold`; fallback: `fs_basepath` |
| `--fs-game <MOD>` | Active mod directory (`fs_game`) | `etmain` |
| `--qagame <PATH>` | Explicit path to `qagame.mp.*` shared library for Classic maps | Auto-discovered, else built-in fallback |
| `--allow-empty-world` | Boot an empty collision world if `+map` fails to load from VFS (for smoke testing without map assets) | Off (fails fast) |
| `--native` | Deprecated and ignored; mode selection is automatic per map | — |

### 1.3 Startup Commands (`+cmd`)

Startup `+` commands execute in exact Quake command-buffer order before the tick loop begins:

- `+set <cvar> <value>` — seed initial cvar before `GAME_INIT`
- `+seta <cvar> <value>` — seed with `ARCHIVE` flag
- `+sets <cvar> <value>` — seed with `SERVERINFO` flag
- `+setu <cvar> <value>` — seed with `USERINFO` flag
- `+setl <cvar> <value>` — seed with `LATCH` flag
- `+exec <file.cfg>` — execute a configuration script from VFS/`fs_homepath`
- `+vstr <cvar>` — execute a `vstr` command chain
- `+map <name>` — load a map from VFS (if no `+map` is given, `etgold-ded` falls back to the first entry in `sv_mapRotation`)
- `+devmap <name>` — set `sv_cheats 1` and load a map from VFS

### 1.4 Core Network, Path, and Slot Cvars

| Cvar | Description | Default |
| :--- | :--- | :--- |
| `net_ip` | Bind IP (`127.0.0.1`, `::`, `localhost`, or `*` for `0.0.0.0`) | `0.0.0.0` |
| `net_port` | UDP listen port (CLI `--port`) | `27960` |
| `dedicated` | `1` = LAN only, `2` = internet server announcing to master servers | `2` |
| `sv_master1` .. `sv_master5` | Master server hostnames/addresses | Unset (configured via cfg/CLI) |
| `fs_basepath` | Read-only base installation path | Current working directory |
| `fs_homepath` | Writable state, logs, clips, and fingerprint DB path | Platform default above |
| `fs_game` | Active mod directory (`etmain`, `legacy`, etc.) | `etmain` |
| `fs_basegame` | Optional intermediate VFS layer between `fs_game` and `etmain` | Unset |
| `sv_hostname` | Server browser name | `"ETGold Dedicated Server"` |
| `rconPassword` | Remote console password (empty disables RCON) | `""` |
| `sv_maxclients` | Maximum player slots (`1..=128`) | `32` |
| `sv_maxClientsPerIp` | Concurrent connection cap per IP (`0` disables) | `8` |
| `sv_privateClients` | Reserved private slots | `0` |
| `sv_privatePassword` | Password for reserved private slots | `""` |
| `g_password` | Server join password (`""` = public) | `""` |
| `sv_maxRate` | Max downstream bytes/sec per client (`0` = unlimited) | `0` |
| `sv_quicDownload` | Serve ETGold clients' `.pk3` downloads over QUIC on the game port (`0`/`1`) | `1` |
| `sv_dlRate` | `.pk3` download bandwidth in KB/s, shared by all QUIC downloads and separately by all UDP downloads (`0` = unlimited) | `10240` |
| `sv_minPing` / `sv_maxPing` | Enforced/advertised client ping bounds in ms (`0` = disabled) | `0` |
| `sv_allowAnonymous` | Advertise anonymous connections allowed (`0`/`1`) | `0` |
| `sv_timeout` | Client inactivity timeout in seconds | `240` |
| `sv_zombietime` | Disconnected slot linger duration in seconds | `2` |

### 1.5 Graceful Shutdown (`SIGINT` / `SIGTERM`)

`etgold-ded` installs a `SIGINT` (`Ctrl+C`) and `SIGTERM` (`systemctl stop`) handler. On termination signal, the server cleanly exits the tick loop and runs `DedicatedServer::shutdown()`:

1. Drops every connected client with `"Server quit"`.
2. Persists the passive fingerprint store (`<fs_homepath>/etgold-fingerprints.dat`) and built-in XP save store (`<fs_homepath>/etgold-xpsave.dat`) atomically.
3. Shuts down the active `GameHost` and closes open VFS file handles.
4. Flushes the asynchronous `FS_APPEND_SYNC` log writer.
5. Sends `heartbeat flatline\n` to every configured master server (`sv_master1..5`).

Example `systemd` unit (`/etc/systemd/system/etgold-ded.service`):

```ini
[Unit]
Description=ETGold Dedicated Server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=etgold
Group=etgold
ExecStart=/usr/local/bin/etgold-ded \
  --basepath /opt/etgold \
  --homepath /var/lib/etgold \
  --fs-game legacy \
  +exec native_128.cfg \
  +map ironvalley
KillSignal=SIGTERM
TimeoutStopSec=15
Restart=on-failure
RestartSec=5
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
```

---

## 2. Classic vs Native Mode & Legacy Client Handling

### 2.1 Automatic Mode Detection

At every map load, `etgold-ded` inspects the map's `MapDescriptor` and selects **Classic** (`EtGoldServerMode::Classic`) or **Native** (`EtGoldServerMode::Native`) automatically—no `--native` flag is needed.

A map enters **Native** mode if **any** of the following hold:

1. The map uses the ETGold World (`.egw`) format (`maps/<name>.egw` exists in VFS) instead of IBSP v47 (`.bsp`).
2. `sv_maxclients > 64` (up to `128`).
3. Entity ceiling exceeds stock (`> 1024`, up to `8192`).
4. The map enables drivable vehicles (`vehicle_spawn` entities).
5. `g_gametype > 6` (stock gametypes `2..=6`, including `GT_WOLF_MAPVOTE = 6`, stay Classic on `.bsp` maps; `>= 7` enters Native territory modes).

Otherwise the server runs in **Classic** mode, remaining wire-compatible with ET 2.60b, ET:Legacy, and ETGold clients.

### 2.2 Mixed Map Rotation Warning

At startup, `etgold-ded` scans `sv_mapRotation` (space- or comma-separated) and auto-detects `.egw` maps in VFS. If a rotation mixes Classic and Native maps, the server logs a warning:

> Transitioning from a Classic map to a Native map disconnects all legacy ET 2.60b and ET:Legacy clients.

**Best practice:** Run separate server instances (on distinct UDP ports and `fs_homepath`/configs) for Classic 64-player rotations and Native 128-player rotations.

### 2.3 Legacy Client `[err_dialog]` & `sv_etgoldRequiredMessage`

Native servers still answer `getinfo` with `protocol 84` alongside `etgold_mode = native` (and optional `etgold_min`), so legacy server browsers display the server cleanly. When a legacy ET 2.60b or ET:Legacy client—or an older ETGold client missing `NATIVE_PROTOCOL`—attempts to connect to a Native server, `etgold-ded` rejects the handshake with an OOB `print\n[err_dialog]<message>\n` packet so the client displays a modal download prompt instead of silently timing out.

Default `sv_etgoldRequiredMessage` (156 ASCII characters):

```text
This server runs ETGold large-battle mode and needs the free ETGold client. Download it at https://etgold.app - ETGold also plays on every ET:Legacy server.
```

You can customize `sv_etgoldRequiredMessage`, subject to strict validation rules:
- Maximum **256** bytes/characters.
- **7-bit printable ASCII only** (no UTF-8 / high-ASCII characters such as em-dashes or accents).
- No control characters (`\0`, `\r`, `\n`, `< 0x20`, `0x7F`) and no double quotes (`"`).

Any override violating these rules logs a startup warning and safely falls back to the default message above.

---

## 3. Tuning a 128-Player Native Server

### 3.1 Fixed Simulation and Movement Rates

In Native mode, `etgold-ded` locks physics and snapshot cadence to keep 128-player CPU and bandwidth predictable:

- **`sv_fps 20` (forced):** Native mode always ticks at `20` Hz (`50 ms` frame step), ignoring lower or higher `sv_fps` settings.
- **`pmove_fixed 1` and `pmove_msec 8` (forced):** Both `bg_pmove` (infantry) and `bg_vmove` (vehicles) step at a deterministic `125` Hz (`8 ms`) regardless of client frame rate.
- **Command timing guards:** Server-side speedhack drift protection, ET-style stall antiwarp, per-client command rate limits, and clamped lag-compensation rewind protect movement and hit registration.

### 3.2 UDP Socket Buffers & Linux Kernel Sysctls

`etgold-ded` requests **4 MiB** `SO_RCVBUF` (`4194304` bytes) and **8 MiB** `SO_SNDBUF` (`8388608` bytes) with batched `recvmmsg`/`sendmmsg` (`64` datagrams per batch) to absorb 128-player connect storms and map-change `gamestate` fragments.

On Linux, the kernel silently clamps socket buffer sizes to `net.core.rmem_max` and `net.core.wmem_max` (often ~208 KiB by default). Raise these in `/etc/sysctl.d/99-etgold.conf`:

```ini
net.core.rmem_max = 8388608
net.core.wmem_max = 8388608
net.core.rmem_default = 4194304
```

Apply immediately with:

```bash
sudo sysctl --system
```

### 3.3 Spatial + Line-of-Sight Interest Management

To prevent 128-player snapshots from saturating UDP MTUs or leaking enemy positions to wallhack/ESP clients:

- **Parallel visibility worker pool:** Visibility traces run across a persistent worker pool (up to 8 threads) alongside simulation ticks.
- **Spatial grid + priority accumulator:** Uses `512`-unit spatial cells, sending nearby entities (`<= 1024` units) every tick (`20` Hz) and throttling distant entities (`>= 4096` units) down to `2–5` Hz within a `1200`-byte per-snapshot MTU target.
- **LOS occlusion filtering:** Enemy infantry and vehicles are omitted from snapshots unless conservative padded ray traces (`36`-unit padding + velocity peek lookahead) confirm line of sight against terrain, brushes, and occluder geometry.
- **Coarse out-of-sight audio:** Footsteps, gunfire, and vehicle sounds from occluded entities are quantized to a `128`-unit grid so players hear direction without gaining pinpoint aim through walls.

### 3.4 Map Downloads: QUIC for ETGold, HTTP and UDP for Everyone Else

When a client is missing a referenced `.pk3`, `etgold-ded` offers it in up to three ways:

1. **QUIC on the game port (ETGold clients, `sv_quicDownload 1`, default on).** The server advertises `etgold_quicdl` in `CS_SYSTEMINFO`, and ETGold clients fetch each pak over a QUIC connection to the same UDP port the game uses. No extra port, web server or configuration is needed. Transfers are congestion-controlled (they fill the link instead of waiting for per-block acknowledgements), encrypted with TLS 1.3 against a certificate the server generates at startup, resumed after a dropped connection, and verified against the server's pak checksums. Only players connected from the same IP with their connection challenge can download, and only paks the server references. Native servers only admit ETGold clients, so this covers every download there. If a QUIC transfer fails, the client falls back to the methods below.
2. **HTTP redirects (`sv_wwwDownload`, `sv_wwwBaseURL`)** for ET:Legacy and ET 2.60b clients on Classic servers.
3. **In-band UDP blocks** as the last resort.

```cfg
set sv_pure 1
set sv_allowDownload 1
set sv_quicDownload 1
set sv_dlRate 10240
// Optional, for ET:Legacy clients on Classic servers:
set sv_wwwDownload 1
set sv_wwwBaseURL "https://dl.example.com/etgold"
set sv_wwwDlDisconnected 1
set sv_wwwFallbackURL "https://example.com/maps"
```

For HTTP, mirror your `<fs_game>/*.pk3` files under `<sv_wwwBaseURL>/<fs_game>/` over HTTPS with proper range/content-length headers. Setting `sv_wwwDlDisconnected 1` frees client slots while players fetch large `.pk3` files over HTTP.

`sv_dlRate` (KB/s, default `10240`; ET:Legacy uses `100`) caps download bandwidth: once for all QUIC downloads together and once for all UDP block downloads together. Lower it on a small uplink so a map-change rush does not starve game traffic, or set `0` to remove the cap. Downloads do not use the client's `rate` / `sv_maxRate`.

UDP block downloads send 1 KiB blocks with up to 48 unacknowledged blocks per client (ET:Legacy's window). One client can reach about 1 MiB/s at low ping (48 KiB per server frame); higher pings get less, because acknowledgements are read once per frame.

### 3.5 Class and weapon limits on 128-slot worlds

An `.egw` world with `sv_maxclients 128` applies these limits as soon as the map loads.
Each team has its own pool of slots shared by humans and bots. Smaller servers and BSP maps
keep their existing rules.

| Class or primary weapon | Slots per team | Server setting |
| --- | ---: | --- |
| Field Ops | 6 | `team_maxFieldops` |
| Covert Ops | 8 | `team_maxCovertops` |
| Medic | 16 | `team_maxMedics` |
| Engineer | 16 | `team_maxEngineers` |
| Mortar or Granatwerfer | 3 | `team_maxMortars` |
| Flamethrower | 3 | `team_maxFlamers` |
| Panzerfaust or Bazooka | 4 | `team_maxPanzers` |
| Mobile MG42 or Mobile Browning | 8 | `team_maxMg42s` |
| Engineer rifle grenades | 8 | `team_maxRiflegrenades` |

Soldier with the standard SMG is always available. With the defaults, at least 18 players
on a full 64-player side will be Soldiers. The Field Ops limit reduces how many players
can call in fire support at once.

Set an integer before loading or restarting the map, for example `set team_maxFieldops 4`.
Use `0` to disable a choice or `-1` to remove its limit. Values outside `-1..128`
and non-integer values use the defaults above.

The join and limbo menus show how many other teammates have each choice. A player
reserves both their current and next-spawn choices, counting once when they match.
An enemy weapon picked up from the ground uses the same slot as its friendly equivalent.
Spectators hold no slots. If a teammate takes the last slot before a request arrives,
the server keeps the player's previous team and loadout.

---

## 4. Server-Side Anti-Cheat & Replay Review Workflow

ETGold's anti-cheat is **100% server-side** and **never requires an account/login**. Hard protocol/timing violations (malformed packets, impossible command timing) drop the client immediately; statistical suspicion signals **only flag players for human admin review** and never auto-ban.

### 4.1 Rolling Server Demo Buffer (`sv_demoRecord`, `sv_demoMaxMiB`)

| Cvar | Description | Default |
| :--- | :--- | :--- |
| `sv_demoRecord` | Enable rolling in-memory server demo ring (`1` = on, `0` = pause) | `1` |
| `sv_demoMaxMiB` | Hard memory budget in MiB (`1..=2048`) | `64` |

At `20` Hz, the rolling buffer retains up to `3600` frames (`3` minutes across all players, keyframes every `20` frames / `1` s) within the configured byte budget. Whenever a player crosses the suspicion threshold (`45.0` points, decaying at `0.25`/s during clean play), receives a `/report`, or reconnects matching a banned fingerprint, the server captures a `30`-second (`30_000 ms`) incident `EvidenceClip`.

Recorded suspicion signal categories:
- `SubhumanReaction` — firing/aiming `< 90 ms` after an enemy first enters LOS
- `AimSnapBeforeHit` — single-command angular jump `>= 45°` directly before a hit
- `StatisticalAnomaly` — hit/headshot ratio far above server and personal baselines (`>= 25` hits, `30 s` cooldown)
- `HiddenTargetTracking` — aiming at or firing toward an enemy never sent by LOS filtering (indirect explosive/mortar splash is excluded from reaction/snap/stat scoring)

### 4.2 Player `/report` and Suspicion-Scaled `/callvote kick`

- **`/report <slot|name> [reason]`** (player command, `10 s` per-player cooldown): captures a `30 s` evidence clip of the target and adds it to the admin review queue.
- **`/callvote kick <slot|name>`** (or `cv kick`): uses suspicion-scaled vote thresholds:
  - `<= 4` players: all active players (`max(1)`)
  - `5..=12` players: simple majority + 1 (minimum `3`)
  - `13..=48` players: `55%` of active players
  - `49..=128` players: `35%` of active players (clamped `20..=40` votes)
  - When the target's suspicion score is `>= 45.0`, required "yes" votes smoothly scale down by `10%..=25%` (minimum `2` votes). Disconnecting cancels an active kick vote targeting that slot so a rejoining player in the same slot cannot be kicked unfairly.

### 4.3 RCON / Console Admin Review Workflow

| Command | Usage | Purpose |
| :--- | :--- | :--- |
| `review` / `review_list` | `review` | List flagged players sorted by descending suspicion score (`slot`, `score`, `clips`, `reports`, `name`) |
| `review_clip` | `review_clip <clip_id> [save]` | Inspect clip metadata; `save` queues an async write to `<fs_homepath>/<fs_game>/evidence_clips/clip_<id>.egcl` |
| `spectate_flag` | `spectate_flag <admin_slot> [target_slot\|next\|off]` | Lock an admin's first-person spectator view onto a flagged player, the highest-scoring flagged target (`next`), or clear (`off`) |
| `review_clear` | `review_clear <slot>` | Clear a player's review flag after manual inspection |

Typical review loop:
1. Run `rcon review` to inspect flagged slots and attached clip IDs.
2. Run `rcon spectate_flag <your_slot> next` to watch the highest-scoring suspect in first person.
3. Run `rcon review_clip <clip_id> save` to archive the `30 s` `.egcl` evidence clip to disk.
4. Either `rcon fp_ban <slot> <days> <clip_id>` if confirmed, or `rcon review_clear <slot>` if clean.

### 4.4 PunkBuster Compatibility Gate (`sv_punkbuster`)

`etgold-ded` does **not** run PunkBuster and provides no PunkBuster anti-cheat scanning. Even Balance discontinued W:ET PunkBuster in 2011, and its binaries are never bundled. `sv_punkbuster` is a compatibility gate only:

- With `sv_punkbuster 1`, a connecting client must send `cl_punkbuster 1` and a valid `cl_guid` (not empty or `unknown`) in its userinfo, otherwise it is refused with a message. Any client can meet this by setting the cvar, so it is not a cheat protection.
- `PB_*` out-of-band packets are accepted (rate-limited) and logged, but not answered.
- A user-supplied `pb/pbsv` library under `fs_homepath/pb` or `fs_basepath/pb` is detected and reported, but not loaded.

| Command | Purpose |
| :--- | :--- |
| `pb_sv_enable` / `pb_sv_disable` | Turn the gate on or off (updates `sv_punkbuster`) |
| `pb_sv_guidrelax <0-7>` | `0` requires a valid `cl_guid`; any other value skips the GUID check |
| `pb_sv_status` / `pb_sv_ver` | Show gate state, detected `pbsv` library, and packet/report counters |

For real cheat protection rely on the server-side review workflow above.

---

## 5. Player Fingerprinting, Shared Bans, and Privacy Obligations

### 5.1 Passive Signals & False-Positive Protection

Instead of trusting easily regenerated `etkey` GUIDs, `etgold-ded` observes passive connection and input signals already present in server packets (zero client probing):

1. **Network (`max 0.18`):** IP address, `/24` (IPv4) or `/48` (IPv6) subnet prefix, optional ASN/VPN flag.
2. **Handshake (`max 0.15`):** JA3-style SHA-256 digest of userinfo key order, `etVersion`, `etgold` capability string, connect RTT bucket, and packet size bucket.
3. **Clock Skew (`max 0.35`, hard signal):** Crystal-oscillator drift rate in ppm estimated over `30–120 s` windows using `5 s` lower-hull jitter filtering (requires `>= 12` clean samples).
4. **Input Signature (`max 0.35`, hard signal):** Dominant 16-bit angle-delta divisor (`2..=256`, reflecting mouse DPI × sensitivity) and median command interval; automatically down-weights smoothed/accelerated mice.
5. **Weak Identity Hints (`max 0.12`):** `et_guid`, player names, optional auth account.

**False-positive guard:** Network + handshake + weak hints alone can **never** reach high confidence. `MatchConfidence::High` (`>= 0.65`) strictly requires at least one agreeing **hard signal** (clock skew or input signature).

| Cvar | Description | Default |
| :--- | :--- | :--- |
| `sv_fingerprintEnabled` | Enable passive fingerprint collection and matching (`1`/`0`) | `1` |
| `sv_fingerprintAutoKick` | Auto-kick `High` confidence ban matches (`0` = flag for admin review only, `1` = auto-kick) | `0` |

### 5.2 Persistence, Retention, and RCON Ban Commands

- **Storage path:** `<fs_homepath>/etgold-fingerprints.dat` (outside `fs_game` mod folders so VFS never mounts it), SHA-256 integrity-verified and saved atomically.
- **Capacity & retention:** Up to `16,384` records (unbanned records are LRU-evicted before banned records). Unbanned records expire after **90 days** (`DEFAULT_RETENTION_DAYS = 90`); banned records remain until `ban_expires_epoch_secs`.

| Command | Usage | Purpose |
| :--- | :--- | :--- |
| `fp_list` / `fp_bans` | `fp_list` | Show total stored fingerprints and active bans (`record_id`, subnet bucket, expiry, linked clip, names) |
| `fp_ban` | `fp_ban <slot_or_record_id> [days] [clip_id]` | Ban a live slot or stored record ID (default `30` days), persist to disk, and kick if online |
| `fp_unban` | `fp_unban <record_id>` | Remove ban from a record and persist |
| `fp_export` | `fp_export <record_id> <shared_secret> [reason]` | Export a keyed-hash `SharedBanEntry` for cross-server sharing |
| `fp_purge` | `fp_purge` | Immediately purge expired non-banned records and expired bans |

### 5.3 Keyed-Hash Shared Ban Export & Import

`fp_export` generates a `SharedBanEntry` containing **only RFC 2104 HMAC-SHA256 digests** keyed with your federation's `<shared_secret>`—raw IPs, GUIDs, and raw signal values never leave the server:
- `subnet_hash` (`/24` IPv4 or `/48` IPv6 bucket)
- `handshake_hash` (JA3 digest)
- `clock_skew_hashes` (dual-shifted overlapping 15 ppm buckets so boundary values still match)
- `input_step_hashes` (dual-shifted overlapping 2 ms interval buckets)
- Optional `evidence_clip_id`, `reason`, and `expires_epoch_secs`

Receiving servers validate imported `SharedBanEntry` records via `etgold_server::fingerprint::SharedBanEntry::match_candidate(candidate, shared_secret)` using the shared key, enforcing the same hard-signal requirement before reaching `MatchConfidence::High`. *(Note: RCON `fp_export` is built into `etgold-ded`; automated multi-server `fp_import` feed ingestion is configured at the `etgold-server` library/federation layer.)*

### 5.4 Operator Privacy Disclosure Obligations

`etgold-ded` automatically publishes `PRIVACY_DISCLOSURE_NOTICE` (`crates/etgold-server/src/fingerprint.rs`) in server `infoResponse` (`sv_privacyNotice`) and client connection notices:

> "This server records passive connection and input fingerprints (network prefix, handshake metadata, clock drift, and input step signature) for anti-cheat and ban enforcement. Records are retained for up to 90 days (or until ban expiry) and shared ban lists contain only keyed hashes, never raw data."

As a server operator, you remain the data controller for your server instance:
- **Do not strip or obscure** the `sv_privacyNotice` disclosure on public servers.
- **Establish your legal basis** (e.g., legitimate interest in fraud and abuse prevention under GDPR or equivalent local privacy frameworks) and publish a server rules/privacy contact if required in your jurisdiction.
- **Honor retention & removal requests:** keep the default 90-day retention (`fp_purge`) and use `fp_unban <record_id>` when overturning an appeal.

---

## 6. Built-In XP Save (`sv_xpSave`, `sv_xpSaveMaxAge`)

`etgold-ded` includes built-in server-side XP persistence for human players keyed by normalized `cl_guid` (bots and clients without a valid `etkey` GUID are excluded).

- **Storage path:** `<fs_homepath>/etgold-xpsave.dat` (outside `fs_game` mod folders so VFS never mounts it), SHA-256 integrity-verified and written atomically on a background worker thread.
- **Disconnect-only expiration:** While a player stays connected (including across `map_restart` and map changes), their XP never expires. Once all slots for that GUID disconnect, the expiration clock starts from the disconnect timestamp and expires after `sv_xpSaveMaxAge` seconds (default **86,400 seconds / 24 hours**).
- **Crash & restart resilience:** Connected players are periodically checkpointed every `60 s` and flushed synchronously during graceful `shutdown()`.

| Cvar | Description | Default |
| :--- | :--- | :--- |
| `sv_xpSave` | Enable built-in server-side XP save and restore (`1` = on, `0` = off) | `1` |
| `sv_xpSaveMaxAge` | Seconds a disconnected player's saved XP is retained before expiring (`86400` = 24 hours) | `86400` |

| Command | Usage | Purpose |
| :--- | :--- | :--- |
| `xpsave_list` / `xpsave_status` | `xpsave_list` | Show XP save configuration and all stored player records (GUID, total XP, per-skill XP, online/offline remaining time, last name) |
| `xpsave_purge` | `xpsave_purge` | Immediately purge all expired disconnected records |
| `xpsave_reset` | `xpsave_reset <all\|slot\|guid>` | Wipe saved XP (and active in-game XP for matching connected players) and persist |

---

## 6b. Built-in Bots & Omni-Bot

A client-hosted match runs ETGold's Native server and Rust bots, including on original BSP maps. A dedicated server with `bot_engine auto` delegates Classic bot control to the loaded game module and runs Rust bots on Native maps. Use `bot_engine native` to run the Rust bots with Classic game rules on a dedicated server.

| Cvar | Description | Default |
| :--- | :--- | :--- |
| `bot_engine` | Select `auto`, `native` or `omnibot`. Native servers always use the Rust runtime. | `auto` |
| `bot_enable` | Master toggle for built-in Native bots (`1` = on, `0` = off) | `1` |
| `bot_minplayers` | Target minimum total players (or fixed bot count when `bot_fill_mode fixed`); `0` disables automatic backfill | `0` |
| `bot_maxbots` | Hard upper cap on simultaneous built-in bots | `64` |
| `bot_difficulty` / `bot_skill` | Bot skill tier from `0` to `6` with `bot_skill` as an alias | `2` |
| `bot_fill_mode` | Backfill strategy: `minplayers` (maintain at least `bot_minplayers` total), `fixed` (keep `bot_minplayers` bots regardless of humans), or `off` (manual `addbot` only) | `minplayers` |
| `omnibot_enable` | Enable Omni-Bot (`qagame` on Classic maps; maps `omni-bot.cfg` settings onto Native bots on `.egw` maps) | `0` |
| `omnibot_path` | Path to the Omni-Bot directory (absolute, or relative to `fs_homepath` / `fs_basepath`) | `""` |

| Command | Usage | Purpose |
| :--- | :--- | :--- |
| `addbot` | `addbot [axis\|allies] [class] [name]` | Spawn a bot (auto-balances team and rotates class when omitted; classes: `soldier`, `medic`, `engineer`, `fieldops`, `covertops`) |
| `kickbots` | `kickbots [axis\|allies]` | Kick all built-in bots, or only bots on the specified team |
| `bot show_scripts` | `bot show_scripts` | Inspect file sources, goal and waypoint counts, script initialization, registered triggers and declarative stage |
| `bot show_goals` | `bot show_goals [pattern]` | Inspect objective names and availability |
| `bot show_routes` | `bot show_routes` | Inspect registered routes |
| `bot reload_scripts` | `bot reload_scripts` | Reload bot data and reset bot script progress on the active map |

### Trying Rust bots on a dedicated Classic server

Save the current bot configuration. On a private instance, set the backend before loading the map. For example, to host seven bots even when no humans are connected, use

```cfg
set bot_engine native
set bot_enable 1
set bot_fill_mode fixed
set bot_minplayers 7
set bot_maxbots 7
set bot_sleep_when_empty 0
map oasis
```

Keep the external installation intact for comparison. To restore Classic Omni-Bot, restore its original configuration including `omnibot_enable` and `omnibot_path`, set `bot_engine auto` and restart the server. Switching backends during a match can disconnect bots.

For Rust bot data, use matching map stems such as `glider.way`, `glider_goals.gm` and `glider.gm`. The loader checks `maps/`, `nav/`, `omni-bot/et/nav/` and the game directory. It can read a sibling `legacy/omni-bot/et/nav/` installation under the base or home root. Put operator overrides in `maps/<map>.bot.toml`. A `[[spot]]` can set `route_for = "the Main Entrance"` to offer its position as an intermediate route alongside the direct approach. Without an imported goal table or operator hints, stock maps use bundled opening and defense priorities. BSP discovery and navigation baking also work without companion files.

Check `bot show_scripts` after the first tick. A loaded GameMonkey script can change goals while the declarative stage stays at zero. On Glider, inspect `bot show_goals BUILD_*` before and after the Hopper Pump repair. The Allied glider crates should become available after the repair. Use a fresh round for gameplay comparisons. The interpreter supports a subset of GameMonkey, and the hosted game's objective adapter handles selected construction, destruction, checkpoint and delivery events. Scripted movers, map-specific victory rules and complete round parity still need verification.

### Finding bot stalls in hosted matches

The Dublon Island regression uses the built world pack in a local installation and a
temporary server home. It follows seven bots for the first two minutes of active play
at 20 Hz. The test fails if any bot never moves or spends five seconds in one place
while trying to travel. It counts a distant goal with a missing, partial or exhausted route even
when the bot stops issuing movement commands. The failure report includes the first
stall per slot, its time, job, position, goal and waypoint.

```sh
ETGOLD_PROBE_ROOT=/path/to/installation \
  cargo test --release -p etgold-server --lib hosted_dublon_bots_keep_moving_on_approach -- --ignored
```

Run the ignored `hosted_bot_activity` test with a local installation containing `etmain/`.
Each map gets a fresh loopback host, temporary home, real collision and AI ticks, and a
simulated clock. The test needs no client, graphics device or human player. For a quick
Battery run, use the following command from the workspace root.

```sh
ETGOLD_PROBE_ROOT=/path/to/installation ETGOLD_PROBE_MAPS=battery \
  cargo test --release -p etgold-server --lib hosted_bot_activity -- --ignored --nocapture
```

Omit `ETGOLD_PROBE_MAPS` for the six stock maps or supply a comma-separated list of map stems.
Use the same packages and bot data when comparing revisions. The default run measures 90
seconds of active play at 20 Hz with seven bots. Set `ETGOLD_PROBE_SECONDS` (1–3600),
`ETGOLD_PROBE_FPS` (20 or 40) and `ETGOLD_PROBE_BOTS` (2–256) to change the workload.
`ETGOLD_PROBE_TIMELIMIT` sets the server round timer in minutes (1–60). Omit it or set it
to zero to keep the server default. For a full Dublon Island round, point the probe root
at the directory containing the built `etmain/` and allow time for the result to register.

```sh
ETGOLD_PROBE_ROOT=/path/to/installation ETGOLD_PROBE_MAPS=dublonisland \
  ETGOLD_PROBE_BOTS=128 ETGOLD_PROBE_TIMELIMIT=35 ETGOLD_PROBE_SECONDS=2110 \
  cargo test --release -p etgold-server --lib hosted_bot_activity -- --ignored --nocapture
```

With the same `ETGOLD_PROBE_ROOT`, run `cargo test -p etgold-server --lib dublon -- --ignored`
to check the opening approach, all twelve swimming routes onto the causeway and spawn
clearance as objectives and flag ownership change.

- A `stationary` event marks one continuous stop. The default threshold is 4000 ms
  (`ETGOLD_PROBE_STALL_MS`). Moving 48 units horizontally or 72 vertically resets the timer.
  Death, limbo, riding and mounted play break the window.
- Compare `command_ms` with the threshold. Sustained input with nearby slots suggests
  crowding. Inspect `ground_normal`, `start_solid`, position and waypoint for terrain
  problems. Low input can mean a missing goal or an intentional wait. Coordinates are
  Z-up and `elapsed` is simulated milliseconds. These observations alone cannot prove a cause.
- `mission` records changes to the bot stage, flags, available objectives (position,
  building team, then Axis and Allies destruction eligibility) and carried items.
  The summary reports the outcome and simulated seconds per wall-clock second.

The test requires every bot to move. Set `ETGOLD_PROBE_MAX_STOPS` to enforce a per-map
limit including intentional stops. Add `ETGOLD_PROBE_WINNER=allies` or `axis` to require
an actual round result. For example, combine `ETGOLD_PROBE_MAPS=battery`,
`ETGOLD_PROBE_SECONDS=1200` and `ETGOLD_PROBE_WINNER=allies` to investigate whether the
attackers finish. An unfinished round fails that check. The hosted adapter supports
Battery's final objective, checkpoint and selected construction transitions. Other scripts
can still require unsupported actions, including moving escorts.

### Reproducing the map checks

Use a private directory for `TMPDIR` and set `ETGOLD_PROBE_ROOT` to an installation root containing `etmain/`. The ignored tests create temporary server homes. Run the opening check once with only map packages and once with matching Omni-Bot data available. It checks both teams for navigation and goal assignment over six simulated seconds. Set `ETGOLD_PROBE_MAPS` to a comma-separated list for other BSPs.

```sh
cargo test -p etgold-server --lib hosted_bsp_openings -- --ignored
cargo test -p etgold-server --lib hosted_glider -- --ignored
cargo test -p etgold-server --lib installed_map_compatibility -- --ignored
cargo test -p etgold-server --test integration bot_scale_bench
```

The Glider check requires the 3.0.2 package and matching data. It gives seven bots five simulated minutes to repair the pump and build the glider. Set `ETGOLD_PROBE_FPS=40` to repeat at 40 Hz. The compatibility check reads the six stock sets plus Glider, Supply, Adlernest, Frostbite and Braundorf Final under `legacy/omni-bot/et/nav/`. The scale checks exercise scheduler budgets. For a match comparison use the same map revision, game rules, team sizes, difficulty, tick rate and time limit on each backend. Record both teams' stage times, forward spawns, class counts, stuck recoveries and round outcomes. Repeat with human teammates and spectate a bot through a turn, a climb and an objective interaction.

---

## 7. Example 128-Player Native Configuration (`native_128.cfg`)

```cfg
set sv_hostname "ETGold Iron Valley 128p [EU]"
set dedicated 2
set sv_master1 "master.etlegacy.com"

// Native 128-player settings
set sv_maxclients 128
set sv_maxClientsPerIp 6
set sv_maxRate 45000
set g_gametype 7

// Pure & downloads (QUIC is on by default for ETGold clients; HTTP FastDL optional)
set sv_pure 1
set sv_allowDownload 1
set sv_quicDownload 1
set sv_dlRate 10240
set sv_wwwDownload 1
set sv_wwwBaseURL "https://dl.example.com/etgold"
set sv_wwwDlDisconnected 1

// Built-in XP save (24h disconnect expiry)
set sv_xpSave 1
set sv_xpSaveMaxAge 86400

// Anti-cheat & passive fingerprinting
set sv_demoRecord 1
set sv_demoMaxMiB 128
set sv_fingerprintEnabled 1
set sv_fingerprintAutoKick 0

// Legacy client redirect message (<= 256 ASCII chars)
set sv_etgoldRequiredMessage "This server runs ETGold 128p Iron Valley and needs the free ETGold client. Get it at https://etgold.app"

set sv_mapRotation "ironvalley"
```
