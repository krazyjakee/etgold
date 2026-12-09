# Security Policy

## Supported Versions

Security fixes are released on the latest minor release line:

| Version | Supported |
| :--- | :---: |
| `0.2.x` (latest) | :white_check_mark: |
| `< 0.2.0` | :x: |

## Reporting a Vulnerability

If you discover a security issue in ETGold—such as a memory-safety bug, path traversal in PK3/VFS extraction or HTTP autodownload, network packet crash/DoS in `etgold-net`, or release-signing integrity issue—please report it responsibly:

1. **Do not** disclose exploitable details publicly before a fix is available.
2. Submit a [private GitHub Security Advisory](https://github.com/krazyjakee/etgold/security/advisories/new) directly on this repository.
3. Include a minimal reproduction (packet capture, crafted file, or steps), affected ETGold version, and platform.

## Security Measures Built Into ETGold

- **Memory-safe Rust core** for all untrusted parsers (BSP, MD3/MDC/MDS/MDM/MDX, Q3 shaders, Protocol 84 packets, PK3 ZIP archives), backed by `cargo-fuzz` targets under `fuzz/` (compiled on every CI run, with committed seed-corpus replay for `fuzz_net_packets`).
- **Strict VFS path containment** rejecting `..`, absolute paths, and symlink escapes during downloads and asset loading.
- **Community content is data, never code:** native `qagame` libraries are only extracted from the official `etmain/mp_bin.pk3` / `legacy/legacy_v*.pk3` archives; game modules cannot write executables, `.pk3`s or append to `.cfg` files; client and server `exec` only run loose configs and stock paks, never `.cfg` files shipped inside community or downloaded `.pk3`s.
- **Hostile archive and map guards:** ZIP64 entry-count bombs are rejected before parsing, BSP node trees must be acyclic pre-order trees of bounded depth, and BSP index ranges may not overlap enough to multiply loader allocations.
- **Server text stays out of the console:** systeminfo and `sv_cvar` never rewrite player-created cvars (`vstr` aliases); `cl_aviPipeFormat` is restricted to an ffmpeg encoder-option allowlist; `com_updatefeed` is launch-only and custom repositories also need `ETGOLD_ALLOW_CUSTOM_UPDATE_FEED=1`; `fs_homepath`/`fs_basepath` cannot be changed by configs; game modules and map scripts cannot change rcon/private passwords, `sv_pure` or download settings.
- **Cryptographic SHA-256 verification** on all in-app official PK3 asset downloads before atomic installation.
- **Fail-closed release signing:** Tagged macOS builds are Developer ID signed, hardened-runtime, and Apple notarized/stapled; Windows binaries and installers are Authenticode SHA-256 signed and RFC-3161 timestamped; all release artifacts are covered by `SHA256SUMS.txt` and detached OpenPGP `checksums.asc`.
