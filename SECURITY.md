# Security Policy

## Reporting a Vulnerability

If you discover a security issue in ETGold—such as a memory-safety bug, path traversal in PK3/VFS extraction or HTTP autodownload, network packet crash/DoS in `etgold-net`, or release-signing integrity issue—please report it responsibly:

1. **Do not** disclose exploitable details publicly before a fix is available.
2. Open a private security report or contact the project maintainer directly via the repository host.
3. Include a minimal reproduction (packet capture, crafted file, or steps), affected ETGold version, and platform.

## Security Measures Built Into ETGold

- **Memory-safe Rust core** for all untrusted parsers (BSP, MD3/MDC/MDS/MDM/MDX, Q3 shaders, Protocol 84 packets, PK3 ZIP archives), backed by `cargo-fuzz` targets under `fuzz/` (compiled on every CI run, with committed seed-corpus replay for `fuzz_net_packets`).
- **Strict VFS path containment** rejecting `..`, absolute paths, and symlink escapes during downloads and asset loading.
- **Cryptographic SHA-256 verification** on all in-app official PK3 asset downloads before atomic installation.
- **Fail-closed release signing:** Tagged macOS builds are Developer ID signed, hardened-runtime, and Apple notarized/stapled; Windows binaries and installers are Authenticode SHA-256 signed and RFC-3161 timestamped; all release artifacts are covered by `SHA256SUMS.txt` and detached OpenPGP `checksums.asc`.
