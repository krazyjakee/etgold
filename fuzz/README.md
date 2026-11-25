# ETGold Fuzzing Harness (`cargo-fuzz`)

Standalone `libFuzzer` / `cargo-fuzz` hardening suite covering untrusted network packets,
virtual filesystem paths and `.pk3` archives, IBSP v47 maps, model/skeleton/animation parsers,
and `.shader` / `.cfg` / `InfoString` / color-code parsers.

## Prerequisites

`cargo-fuzz` requires a nightly Rust toolchain (for `-Zsanitizer=address` and libFuzzer
instrumentation):

```bash
rustup toolchain install nightly
cargo install cargo-fuzz
```

## Fuzz Targets

| Target | Crates Covered | Scope |
| --- | --- | --- |
| `fuzz_net_packets` | `etgold-net` | First byte selects the mode: OOB packets (`0xFFFFFFFF`, seeded with every connectionless command name), Netchan framing / fragmentation on both endpoints with reassembled payloads fed to `parse_server_message`, XOR scrambling, adaptive Huffman & `MsgReader` (both `strip_high_ascii` settings, `read_data`), `svc_gamestate` / `svc_snapshot` / `svc_download` streams wrapping the 32-entry `PACKET_BACKUP` ring, the stateful `NetClient` over loopback, `ServerCommandFilter`, `DemoReader` / `read_demo_messages`, `ServerBrowser::handle_packet`, text parsers (`UserAgent`, `ServerTarget`, `ServerPrint`, `apply_system_info`, `json_get_string`, `AuthState::server_command`, `parse_server_list`, `parse_motd_response`) and `usercmd_t` delta keys (with a re-encode roundtrip check) |
| `fuzz_vfs_paths_pk3` | `etgold-vfs` | `normalize_vfs_path`, `normalize_vfs_dir`, `sanitize_download_path` (strict path-traversal & absolute-path invariant assertions), `compute_pak_checksums_from_bytes`, malformed ZIP / `.pk3` archive handling |
| `fuzz_bsp_parser` | `etgold-bsp` | IBSP v47 `BspMap::parse`, `parse_entities` / `parse_vec3`, BSP/PVS/lightgrid queries, and Bezier `tessellate_face` patch tessellation |
| `fuzz_models_parser` | `etgold-models` | `.md3`, `.tag`, `.skin`, `.mdm`, `.mdx`, `.mds`, and animation `.cfg` / `.anim` / `.char` parsers |
| `fuzz_shader_cvar` | `etgold-shader`, `etgold-cvar` | `parse_shader_script` + `derive_pbr_hint`, `InfoString::parse` / `validate`, `parse_cfg` / `tokenize_commands`, `parse_color_spans` / `strip_colors` |

## Running Bounded Smoke Tests

From the repository root, run each target with a 10-second time budget:

```bash
cargo +nightly fuzz run fuzz_net_packets   -- -max_total_time=10
cargo +nightly fuzz run fuzz_vfs_paths_pk3 -- -max_total_time=10
cargo +nightly fuzz run fuzz_bsp_parser    -- -max_total_time=10
cargo +nightly fuzz run fuzz_models_parser -- -max_total_time=10
cargo +nightly fuzz run fuzz_shader_cvar   -- -max_total_time=10
```

## Longer Runs & Corpus Seeding

To run a target continuously across multiple workers with a bounded input length:

```bash
cargo +nightly fuzz run fuzz_net_packets -- -jobs=4 -workers=4 -max_len=32768 -max_total_time=300
```

`fuzz/corpus/fuzz_net_packets/` holds committed seeds for every mode (generated OOB commands, netchan
fragments and the bit-exact wire vectors of `crates/etgold-net/tests/wire_vectors.rs`; no retail data).
You can also seed corpora under `fuzz/corpus/<target>/` with sample `.bsp`, `.md3`, `.mdm`,
`.mdx`, `.mds`, `.tag`, `.skin`, `.shader`, `.cfg`, or `.pk3` files before running `cargo fuzz`.
Any discovered crash artifacts are written to `fuzz/artifacts/<target>/` and can be replayed with:

```bash
cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<crash-file>
```

## Compile-Only Check

To verify all five fuzz binaries compile without running them:

```bash
cargo +nightly fuzz build
```
