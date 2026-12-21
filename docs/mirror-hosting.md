# Hosting an ETGold `.pk3` Mirror

Many Wolfenstein: Enemy Territory servers have no HTTP download service (`sv_wwwDownload` /
`sv_wwwBaseURL`), and their UDP downloads are capped at 10–30 KB/s. ETGold can fetch missing
custom `.pk3` files from **community mirrors** instead: plain static HTTP(S) directories that
anyone can host with nginx, Caddy, or object storage.

This guide covers the mirror format, building a mirror with `etgold-mirror-pack`, serving it,
and testing it from the client.

## 1. How the client uses mirrors

When a server references a pak the client does not have, ETGold tries, in this order:

0. **QUIC from an `etgold-ded` server** (`cl_quicDownload`, default `1`), whenever the server
   advertises it (`etgold_quicdl` in its system info). Any failure moves on to the steps below.
1. **The server's own HTTP FastDL** (`sv_wwwDownload`), whenever the server offers it.
2. **Mirrors from `cl_mirrorURLs`**, only if the server has no HTTP service (it answers with UDP
   block 0, which the client stops with `stopdl`) or its HTTP download failed (connection
   error, timeout, 4xx/5xx, checksum mismatch). For official ET:Legacy release paks
   (`legacy/legacy_v*.pk3`), the official ET:Legacy pak fallback runs before community mirrors.
3. **The server's UDP download**, if no mirror lists the pak or every mirror transfer failed.

Client cvars:

| Cvar | Default | Meaning |
| :--- | :--- | :--- |
| `cl_quicDownload` | `1` | `0` stops fetching paks from `etgold-ded` servers over QUIC |
| `cl_mirrorFallback` | `1` | `0` turns mirror fallback off |
| `cl_mirrorURLs` | `https://mirror.etgold.app/pk3` | Space- or comma-separated mirror base URLs, tried in order. An empty value turns mirrors off |

A mirrored file is installed only if **both** checks pass: its SHA-256 matches the mirror
index, and its `Com_BlockChecksum` matches the value the game server lists in
`sv_referencedPaks`. Compressed mirror objects (section 2) are unpacked first, and both checks
run on the unpacked `.pk3`. A malicious or broken mirror can only waste bandwidth. It cannot get a pak
loaded that the server did not ask for. Files are saved exactly as with server downloads
(`<fs_homepath>/<mod>/dlcache/<name>.pk3`, or `<fs_homepath>/<mod>/dlcache/<name>.<checksum>.pk3`
when a different file with that name already exists), so `sv_pure 1` servers work unchanged.

Mirror URLs must be `http://` or `https://` without user names, queries or fragments. Like
server FastDL, mirrors on loopback, private, or link-local addresses are only reachable while
you play on a server on such a network, and redirects are checked again at every hop. No
`Referer` is sent to mirrors.

## 2. Mirror layout and index format

A mirror is one flat directory:

```text
<base_url>/
├── index.tsv.gz              # preferred by clients
├── index.tsv                 # same content, uncompressed
├── <sha256_hex64>.pk3        # immutable, content-addressed archives
├── <sha256_hex64>.pk3.gz     # ... or a compressed copy of one (see "Compressed objects")
└── ...
```

`index.tsv` is UTF-8 text. Its first line is the header, followed by one tab-separated record
per pak:

```text
# etgold-mirror-index v1
<pak_checksum_hex8>	<sha256_hex64>	<size_bytes>	<canonical_name>
<pak_checksum_hex8>	<sha256_hex64>	<size_bytes>	<canonical_name>	<encoding>	<transfer_size>
```

| Column | Example | Notes |
| :--- | :--- | :--- |
| `pak_checksum_hex8` | `9f3a01c2` | Unkeyed id Tech 3 `Com_BlockChecksum` of the archive as 8 lowercase hex digits (the `sv_referencedPaks` value as an unsigned 32-bit number) |
| `sha256_hex64` | `e3b0…b855` | SHA-256 of the whole (unpacked) `.pk3`. It is also the object name `<sha256>.pk3`, plus a suffix for compressed objects |
| `size_bytes` | `18342011` | Exact size of the unpacked `.pk3` |
| `canonical_name` | `etmain/goldrush_te.pk3` | `<mod>/<file>.pk3` as servers reference it. Only `A–Z a–z 0–9 _ - .` are allowed |
| `encoding` (optional) | `gzip` | How the object is stored: `identity` (the default when the column is missing), `gzip`, `zstd`, `xz` or `zip` |
| `transfer_size` (optional) | `9120334` | Size of the stored (compressed) object in bytes |

Rules:

- Records are sorted by checksum (as an unsigned number), then by name, then by SHA-256, so a
  rebuild with the same inputs produces exactly the same bytes.
- Lines starting with `#` after the header are comments. Clients skip malformed records.
  Columns after the sixth are reserved for later index versions and ignored. Records written
  for plain objects have exactly four columns, so an index without compressed objects is
  byte-identical to the original v1 format.
- Clients accept an index of at most 16 MiB after decompression.
- **Collisions:** servers publish only a 32-bit checksum, so two different files can share one.
  The index keeps every colliding file, each with its own object. Clients choose between them
  by name: (1) entries with the same checksum and the same name, in SHA-256 order; (2) if every
  entry with that checksum is the same file, that file (the pak was renamed); (3) otherwise the
  lookup misses, and the client uses the server's UDP download.
- One file stored under several names (for example `etmain/x.pk3` and `legacy/x.pk3`) is a
  single object with one index record per name.

### Compressed objects

Many community `.pk3` files use stored (uncompressed) entries, so a compressed copy can cut
mirror bandwidth considerably. A mirror may store an object compressed instead of as plain
`<sha256>.pk3`:

| `encoding` | Object name | Content |
| :--- | :--- | :--- |
| `identity` | `<sha256>.pk3` | The `.pk3` itself |
| `gzip` | `<sha256>.pk3.gz` | gzip-compressed `.pk3` |
| `zstd` | `<sha256>.pk3.zst` | Zstandard-compressed `.pk3` (window up to 32 MiB) |
| `zip` | `<sha256>.pk3.zip` | A ZIP holding exactly one `.pk3` (plus optional readme or screenshot files) |
| `xz` | `<sha256>.pk3.xz` | Reserved. This client cannot decode xz and skips such objects |

The SHA-256 in the object name, `size_bytes`, and the pak checksum always describe the
**unpacked** `.pk3`. How the client handles a compressed object:

- It sends `Accept-Encoding: identity` for compressed objects and `Accept-Encoding: gzip, zstd`
  for plain ones. HTTP `Content-Encoding: gzip` or `zstd` is decoded exactly once. Any other
  coding (for example `br`) fails the transfer.
- It checks magic bytes (`1f 8b` gzip, `28 b5 2f fd` zstd, `fd 37 7a 58 5a 00` xz, `PK` ZIP)
  instead of trusting the index. A compressed body under a plain name is still unpacked, and a
  body the web server already decoded is used as-is.
- A ZIP is unwrapped only when its central directory holds exactly one `*.pk3` file and no game
  content (`maps/`, `scripts/`, `.bsp`, ...). A ZIP that is itself a pak is used unchanged.
  Wrappers with more than one `.pk3`, more than 64 entries, nested archives, path traversal,
  symlinks or encrypted entries are rejected.
- Decoding is streamed and bounded. The unpacked data may not exceed `size_bytes` (plus 16 MiB
  for a ZIP wrapper) or 512 MiB, and the compression ratio may not exceed 100:1 after the first
  MiB. Nested compression (for example gzip inside gzip) is rejected.
- Any failure (unsupported encoding, bomb, size or ratio violation, unsafe wrapper, SHA-256 or
  checksum mismatch) deletes the temporary file and moves on to the next mirror, then to the
  server's UDP download.

Clients from before compressed objects (#221 builds) read the same index but only request
`<sha256>.pk3`. If you still serve such clients, pack with `--compress none`.

### Legal rules

Never host the stock W:ET archives `pak0.pk3`, `pak1.pk3`, `pak2.pk3` or `mp_bin.pk3`. The
packer always excludes them, and clients never request them from mirrors. Only mirror custom
content you are allowed to redistribute. Use a deny-list (below) to keep private or
license-restricted paks off your mirror.

## 3. Building the mirror with `etgold-mirror-pack`

Build the tool from the workspace:

```bash
cargo build --release -p etgold-mirror-pack
# binary: target/release/etgold-mirror-pack
```

Pack one or more input trees. Inputs can be `<mod>/<name>.pk3` trees (for example a server's
`fs_homepath`) or flat folders of `.pk3` files:

```bash
etgold-mirror-pack --output /srv/etgold-mirror \
    /srv/etserver/.etlegacy \
    /srv/maps-archive
```

| Option | Meaning |
| :--- | :--- |
| `-o, --output <DIR>` | Output directory (created if missing) |
| `--mode copy\|hardlink\|symlink` | How objects are placed. Use `copy` (the default) if unsure. `hardlink` saves space when the input and output are on the same filesystem. `symlink` requires sync tools that follow links (`rsync -L`, `rclone --copy-links`) |
| `--exclude <FILE>` | Deny-list. Each line holds one `<mod>/<name>.pk3`, `<name>.pk3`, or SHA-256, and `#` starts a comment. Can be repeated |
| `--flat-mod <MOD>` | Mod folder recorded for `.pk3` files lying directly inside an input directory (default `etmain`) |
| `--compress none\|gzip\|zstd\|auto` | How new objects are stored (default `auto`). `auto` compresses with gzip and zstd and keeps the smaller result only if it saves at least 5% over the plain `.pk3`. Otherwise the object stays plain. `xz` is not available |
| `--import-wrapped` | Also accept `.zip`, `.gz` and `.zst` inputs (including `.pk3.gz` and similar) that hold a single `.pk3`. The inner pak is unwrapped with the client's limits and indexed. For a ZIP, the inner file name becomes the pak name |
| `--prune` | Delete objects that are no longer in the index, including stale plain or compressed copies of paks whose encoding changed |

What the packer does:

- Scans every input recursively. A pak's mod folder is the name of its parent directory.
  Hidden files and folders, symlinked directories, and the output directory itself are skipped.
- Skips stock paks, deny-listed paks, names that clients cannot download, files larger than the
  client limit (512 MiB), and archives that are not well-formed ZIP files. Every entry is fully
  decompressed and checked against its CRC and declared size.
- Computes the SHA-256, the size, and the `Com_BlockChecksum` using the same `etgold-vfs` code
  the client uses.
- Writes each new object to `<sha256>.pk3` (or `.pk3.gz` / `.pk3.zst`) with an atomic rename,
  and records its encoding and transfer size in the index. Objects that already exist are
  reused, so repeated runs are cheap. `auto` keeps the encoding an object already has in the
  index, so a pak is never compressed again. To re-evaluate a mirror that was packed with
  `--compress none`, run once with `--compress gzip` or `--compress zstd`. Compressed output
  is deterministic (fixed gzip header, one zstd frame), and `--mode hardlink|symlink` only
  applies to plain objects.
- Writes `index.tsv` and `index.tsv.gz` only when their content changes, which keeps
  `rsync` and `rclone sync` diffs small.
- Prints a warning for every 32-bit checksum collision and keeps all the colliding files.

Example deny-list:

```text
# private league configs
etmain/league_private.pk3
legacy/server_only.pk3
# a specific bad upload
5f2b9c0e4f1d6a7b8c9d0e1f2a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d
```

### Incremental updates (cron / systemd timer)

Packing is incremental, so it is safe to run often:

```bash
# /etc/cron.d/etgold-mirror: repack hourly
17 * * * * etmirror /usr/local/bin/etgold-mirror-pack --prune --exclude /etc/etgold-mirror.deny -o /srv/etgold-mirror /srv/etserver/.etlegacy
```

Or with systemd:

```ini
# /etc/systemd/system/etgold-mirror-pack.service
[Unit]
Description=Repack ETGold pk3 mirror

[Service]
Type=oneshot
User=etmirror
ExecStart=/usr/local/bin/etgold-mirror-pack --prune --exclude /etc/etgold-mirror.deny -o /srv/etgold-mirror /srv/etserver/.etlegacy

# /etc/systemd/system/etgold-mirror-pack.timer
[Unit]
Description=Hourly ETGold mirror repack

[Timer]
OnCalendar=hourly
Persistent=true

[Install]
WantedBy=timers.target
```

```bash
systemctl enable --now etgold-mirror-pack.timer
```

### Mirroring an upstream mirror

To re-host an existing mirror instead of packing your own:

```bash
# From an rsync-capable upstream
rsync -av --delete rsync://upstream.example.net/etgold-mirror/ /srv/etgold-mirror/

# From an HTTP/S3 upstream, using rclone's HTTP backend
rclone sync --http-url https://upstream.example.net/pk3 :http: /srv/etgold-mirror
```

Copy the `<sha256>.pk3` objects **before** the index files, or run the sync twice, so clients
never see an index that lists missing objects. `rsync` and `rclone` transfer new files first
when you sync objects and then the index:

```bash
rclone copy --exclude 'index.tsv*' --http-url https://upstream.example.net/pk3 :http: /srv/etgold-mirror
rclone copy --include 'index.tsv*' --http-url https://upstream.example.net/pk3 :http: /srv/etgold-mirror
```

## 4. Serving the mirror

Recommended HTTP behavior:

- `*.pk3`, `*.pk3.gz`, `*.pk3.zst`, `*.pk3.zip`: `Content-Type: application/octet-stream`,
  `Cache-Control: public, max-age=31536000, immutable` (objects never change), and **no**
  `Content-Encoding`. Do not compress them on the fly, and do not let the server announce
  `.gz` files as `Content-Encoding: gzip` (Apache `AddEncoding`, nginx `gzip_static`, Caddy
  `precompressed`). The client copes with a single gzip or zstd content coding, but it wastes
  CPU and breaks `Content-Length` checks.
- `index.tsv.gz`: `Content-Type: application/gzip` **without** `Content-Encoding: gzip` (the
  client unpacks it itself), with an `ETag` and a short TTL (`Cache-Control: public, max-age=300`).
- `index.tsv`: `text/tab-separated-values`, `ETag`, short TTL.
- HTTPS is strongly recommended.

### Caddy

```caddyfile
mirror.example.net {
    root * /srv/etgold-mirror
    file_server

    @pk3 path *.pk3 *.pk3.gz *.pk3.zst *.pk3.zip
    header @pk3 {
        Content-Type application/octet-stream
        Cache-Control "public, max-age=31536000, immutable"
    }

    @index path /index.tsv /index.tsv.gz
    header @index Cache-Control "public, max-age=300"
    header /index.tsv.gz Content-Type application/gzip
    header /index.tsv Content-Type "text/tab-separated-values; charset=utf-8"
}
```

Caddy issues TLS certificates automatically and sends `ETag` / `Last-Modified` for static files.
Do not enable `encode` or `file_server precompressed` for this site.

### nginx

```nginx
limit_conn_zone $binary_remote_addr zone=etmirror_conn:10m;
limit_req_zone  $binary_remote_addr zone=etmirror_req:10m rate=20r/s;

server {
    listen 443 ssl http2;
    server_name mirror.example.net;
    ssl_certificate     /etc/letsencrypt/live/mirror.example.net/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/mirror.example.net/privkey.pem;

    root /srv/etgold-mirror;
    autoindex off;
    sendfile on;
    tcp_nopush on;
    etag on;
    gzip off;            # never re-compress .pk3, .pk3.gz or .tsv.gz
    gzip_static off;     # never serve .gz files as Content-Encoding: gzip

    limit_conn etmirror_conn 8;
    limit_req  zone=etmirror_req burst=40 nodelay;

    location ~ "^/[0-9a-f]{64}\.pk3(\.gz|\.zst|\.zip)?$" {
        types { } default_type application/octet-stream;
        add_header Cache-Control "public, max-age=31536000, immutable";
    }

    location = /index.tsv.gz {
        types { } default_type application/gzip;
        add_header Cache-Control "public, max-age=300";
    }

    location = /index.tsv {
        types { } default_type "text/tab-separated-values; charset=utf-8";
        add_header Cache-Control "public, max-age=300";
    }

    location / {
        return 404;
    }
}

server {
    listen 80;
    server_name mirror.example.net;
    return 301 https://$host$request_uri;
}
```

### Object storage and CDN (Cloudflare R2, Backblaze B2, S3)

Pack locally, then sync the output to a public bucket. Upload the objects first and the index
last. Never set `Content-Encoding` metadata on the objects, including `.pk3.gz`:

```bash
# one-time: rclone config  (create a remote named "r2", "b2" or "s3")
rclone copy  /srv/etgold-mirror r2:etgold-mirror --exclude 'index.tsv*' \
    --header-upload "Cache-Control: public, max-age=31536000, immutable" \
    --header-upload "Content-Type: application/octet-stream"
rclone copy  /srv/etgold-mirror r2:etgold-mirror --include 'index.tsv.gz' \
    --header-upload "Cache-Control: public, max-age=300" \
    --header-upload "Content-Type: application/gzip"
rclone copy  /srv/etgold-mirror r2:etgold-mirror --include 'index.tsv' \
    --header-upload "Cache-Control: public, max-age=300" \
    --header-upload "Content-Type: text/tab-separated-values"
# optional cleanup of pruned objects
rclone sync  /srv/etgold-mirror r2:etgold-mirror
```

Use `rclone copy --copy-links` if you packed with `--mode symlink`.

- **Cloudflare R2:** make the bucket public through a custom domain (Settings → Public access) and
  add a cache rule that caches `*.pk3` for a long time and `index.tsv*` for about 5 minutes.
- **Backblaze B2:** create a *public* bucket. B2 sends `ETag`-like `x-bz-*` headers. Put
  Cloudflare in front of it (the Bandwidth Alliance makes egress free) to get standard `ETag`
  and caching.
- **AWS S3:** turn off "Block all public access" for the bucket and add a read-only policy:

  ```json
  {
    "Version": "2012-10-17",
    "Statement": [{
      "Effect": "Allow",
      "Principal": "*",
      "Action": "s3:GetObject",
      "Resource": "arn:aws:s3:::etgold-mirror/*"
    }]
  }
  ```

  Serve it through CloudFront for HTTPS and caching. S3 returns `403` for missing keys when
  listing is not allowed. Clients treat `403`, `404` and `410` on `index.tsv.gz` the same way and
  try `index.tsv` next.

## 5. Verification and client testing

Check the headers:

```bash
curl -I https://mirror.example.net/index.tsv.gz
# expect: 200, Content-Type: application/gzip, ETag: "...", no Content-Encoding

ETAG=$(curl -sI https://mirror.example.net/index.tsv.gz | awk -F': ' 'tolower($1)=="etag"{print $2}' | tr -d '\r')
curl -I -H "If-None-Match: $ETAG" https://mirror.example.net/index.tsv.gz
# expect: 304 Not Modified

curl -s https://mirror.example.net/index.tsv.gz | gunzip | head -3
# expect the "# etgold-mirror-index v1" header and records

SHA=$(curl -s https://mirror.example.net/index.tsv | sed -n 2p | cut -f2)
curl -s https://mirror.example.net/$SHA.pk3 | sha256sum
# expect the same SHA-256

# compressed objects: the SHA-256 is that of the unpacked .pk3
curl -sI https://mirror.example.net/$SHA.pk3.gz      # expect no Content-Encoding header
curl -s https://mirror.example.net/$SHA.pk3.gz | gunzip | sha256sum
curl -s https://mirror.example.net/$SHA.pk3.zst | zstd -dc | sha256sum
```

ETGold caches each mirror's index (and its `ETag`) under `<fs_homepath>/etgold-cache/mirrors/`.
Each connection that needs downloads sends one conditional request per mirror, and a pak
missing from every index goes straight to the server's UDP download without a single `404`.

Test from the client:

1. Delete one custom pak that your mirror hosts from both `<fs_homepath>/<mod>/dlcache/` and
   `<fs_homepath>/<mod>/` (if present in either).
2. In the ETGold console run:

   ```text
   set cl_mirrorURLs "https://mirror.example.net"
   set cl_mirrorFallback 1
   ```

3. Connect to a server without HTTP downloads that uses this map. The download dialog shows
   the **MIRROR** transport with progress and ETA, and the client log (`RUST_LOG=info`) contains
   `server sends UDP; trying mirror` and `mirror download complete`.
4. If you see `mirror download failed; using server UDP`, check the warning just before it for a
   size, SHA-256, or checksum mismatch, an `unsupported encoding`, or a `rejected compressed
   mirror object` (ratio, size or wrapper limits), and repack the mirror.

To turn mirrors off, run `set cl_mirrorFallback 0` or `set cl_mirrorURLs ""`.

## 6. Publishing the optional HD texture pack

The installer uses a separate HTTPS URL and pins both the exact byte count and SHA-256.
Keep `packs/z_etgold_hd_v1.pk3` at 344,220,801 bytes for v0.2.3 and v0.3.0. Replacing
that object broke downloads for v0.2.0 through v0.2.2, which expect 540,418,257 bytes.
Players seeing 515.4 MiB in the wizard can skip the pack, update ETGold, then install it
from Options → System → Graphics.

For each new pack, upload the raw PK3 to
`https://mirror.etgold.app/packs/<lowercase-sha256>/z_etgold_hd_v1.pk3` and retain all
previous objects. Verify the public download's byte count and SHA-256 before tagging.
Set `HOSTED_PACK_BYTES` and `HOSTED_PACK_SHA256` in
`crates/etgold-client/src/ui/hd_textures/state.rs` to the new values. Leave
`LEGACY_PACK_SHA256` unchanged. The client derives the URL from the digest and keeps
the same local filename.
