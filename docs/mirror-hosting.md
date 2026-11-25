# Hosting an ETGold `.pk3` Mirror

Many Wolfenstein: Enemy Territory servers have no HTTP download service (`sv_wwwDownload` /
`sv_wwwBaseURL`), and their UDP downloads are capped at 10–30 KB/s. ETGold can fetch missing
custom `.pk3` files from **community mirrors** instead: plain static HTTP(S) directories that
anyone can host with nginx, Caddy, or object storage.

This guide covers the mirror format, building a mirror with `etgold-mirror-pack`, serving it,
and testing it from the client.

## 1. How the client uses mirrors

When a server references a pak the client does not have, ETGold tries, in this order:

1. **The server's own HTTP FastDL** (`sv_wwwDownload`), whenever the server offers it.
2. **Mirrors from `cl_mirrorURLs`**, only if the server has no HTTP service (it answers with UDP
   block 0, which the client stops with `stopdl`) or its HTTP download failed (connection
   error, timeout, 4xx/5xx, checksum mismatch).
3. **The server's UDP download**, if no mirror lists the pak or every mirror transfer failed.

Client cvars:

| Cvar | Default | Meaning |
| :--- | :--- | :--- |
| `cl_mirrorFallback` | `1` | `0` turns mirror fallback off |
| `cl_mirrorURLs` | ETGold community mirror | Space- or comma-separated mirror base URLs, tried in order. An empty value turns mirrors off |

A mirrored file is installed only if **both** checks pass: its SHA-256 matches the mirror
index, and its `Com_BlockChecksum` matches the value the game server lists in
`sv_referencedPaks`. A malicious or broken mirror can only waste bandwidth. It cannot get a pak
loaded that the server did not ask for. Files are saved exactly as with server downloads
(`<fs_homepath>/<mod>/<name>.pk3`, or `<name>.<checksum>.pk3` when a different file with that
name already exists), so `sv_pure 1` servers work unchanged.

Mirror URLs must be `http://` or `https://` without user names, queries or fragments. Like
server FastDL, mirrors on loopback, private, or link-local addresses are only reachable while
you play on a server on such a network, and redirects are checked again at every hop. No
`Referer` is sent to mirrors.

## 2. Mirror layout and index format

A mirror is one flat directory:

```text
<base_url>/
├── index.tsv.gz          # preferred by clients
├── index.tsv             # same content, uncompressed
├── <sha256_hex64>.pk3    # immutable, content-addressed archives
└── ...
```

`index.tsv` is UTF-8 text. Its first line is the header, followed by one tab-separated record
per pak:

```text
# etgold-mirror-index v1
<pak_checksum_hex8>	<sha256_hex64>	<size_bytes>	<canonical_name>
```

| Column | Example | Notes |
| :--- | :--- | :--- |
| `pak_checksum_hex8` | `9f3a01c2` | Unkeyed id Tech 3 `Com_BlockChecksum` of the archive as 8 lowercase hex digits (the `sv_referencedPaks` value as an unsigned 32-bit number) |
| `sha256_hex64` | `e3b0…b855` | SHA-256 of the whole file. It is also the object name `<sha256>.pk3` |
| `size_bytes` | `18342011` | Exact file size |
| `canonical_name` | `etmain/goldrush_te.pk3` | `<mod>/<file>.pk3` as servers reference it. Only `A–Z a–z 0–9 _ - .` are allowed |

Rules:

- Records are sorted by checksum (as an unsigned number), then by name, then by SHA-256, so a
  rebuild with the same inputs produces exactly the same bytes.
- Lines starting with `#` after the header are comments. Clients skip malformed records and
  ignore any columns after the fourth, which are reserved for later index versions.
- Clients accept an index of at most 16 MiB after decompression.
- **Collisions:** servers publish only a 32-bit checksum, so two different files can share one.
  The index keeps every colliding file, each with its own object. Clients choose between them
  by name: (1) entries with the same checksum and the same name, in SHA-256 order; (2) if every
  entry with that checksum is the same file, that file (the pak was renamed); (3) otherwise the
  lookup misses, and the client uses the server's UDP download.
- One file stored under several names (for example `etmain/x.pk3` and `legacy/x.pk3`) is a
  single object with one index record per name.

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
| `--prune` | Delete `<sha256>.pk3` objects that are no longer in the index |

What the packer does:

- Scans every input recursively. A pak's mod folder is the name of its parent directory.
  Hidden files and folders, symlinked directories, and the output directory itself are skipped.
- Skips stock paks, deny-listed paks, names that clients cannot download, files larger than the
  client limit (512 MiB), and archives that are not well-formed ZIP files. Every entry is fully
  decompressed and checked against its CRC and declared size.
- Computes the SHA-256, the size, and the `Com_BlockChecksum` using the same `etgold-vfs` code
  the client uses.
- Writes each new object to `<sha256>.pk3` with an atomic rename. Objects that already exist are
  reused, so repeated runs are cheap.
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

- `*.pk3`: `Content-Type: application/octet-stream`, `Cache-Control: public, max-age=31536000, immutable`
  (objects never change). Never compress them on the fly. They are ZIP archives, and the
  client checks the exact bytes.
- `index.tsv.gz`: `Content-Type: application/gzip` **without** `Content-Encoding: gzip` (the
  client unpacks it itself), with an `ETag` and a short TTL (`Cache-Control: public, max-age=300`).
- `index.tsv`: `text/tab-separated-values`, `ETag`, short TTL.
- HTTPS is strongly recommended.

### Caddy

```caddyfile
mirror.example.net {
    root * /srv/etgold-mirror
    file_server

    @pk3 path *.pk3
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
Do not enable `encode` for this site.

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
    gzip off;            # never re-compress .pk3 or .tsv.gz

    limit_conn etmirror_conn 8;
    limit_req  zone=etmirror_req burst=40 nodelay;

    location ~ "^/[0-9a-f]{64}\.pk3$" {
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
last:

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
```

ETGold caches each mirror's index (and its `ETag`) under `<fs_homepath>/etgold-cache/mirrors/`.
Each connection that needs downloads sends one conditional request per mirror, and a pak
missing from every index goes straight to the server's UDP download without a single `404`.

Test from the client:

1. Delete one custom pak from `<fs_homepath>/<mod>/` that your mirror hosts.
2. In the ETGold console run:

   ```text
   set cl_mirrorURLs "https://mirror.example.net"
   set cl_mirrorFallback 1
   ```

3. Connect to a server without HTTP downloads that uses this map. The download dialog shows
   the **MIRROR** transport with progress and ETA, and the client log (`RUST_LOG=info`) contains
   `server sends UDP; trying community mirror` and `mirror download complete`.
4. If you see `mirror download failed; using server UDP`, check the warning just before it for a
   size, SHA-256, or checksum mismatch, and repack the mirror.

To turn mirrors off, run `set cl_mirrorFallback 0` or `set cl_mirrorURLs ""`.
