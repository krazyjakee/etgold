# Third-Party Licenses & Notices

ETGold is licensed under the **GNU General Public License v3.0 or later** (`LICENSE`).
It bundles or incorporates the following third-party components and open-source libraries:

---

## Bundled Fonts

### Noto Sans & Noto Sans Mono
- **Copyright:** Google LLC
- **License:** SIL Open Font License 1.1 (`crates/etgold-client/assets/fonts/OFL.txt`, bundled as `OFL.txt` in release packages)
- **Files:** `NotoSans-Bold.ttf`, `NotoSansMono-Bold.ttf`

---

## Bundled VFX Flipbook Textures

### Unity Labs Paris — Free VFX Image Sequences & Flipbooks
- **Source:** https://unity.com/blog/engine-platform/free-vfx-image-sequences-flipbooks
- **License:** Creative Commons Zero 1.0 Universal (CC0 — Public Domain)
- **Files:** `crates/etgold-client/assets/vfx/smoke_cloud_flipbook_8x8.png` (`Cloud01`), `smoke_wispy_flipbook_8x8.png` (`WispySmoke01`), `explosion_flipbook_5x5.png` (`Explosion02HD`), `flame_flipbook_8x8.png` (`FireBall01`)

---

## Official Game Data Notice

Wolfenstein: Enemy Territory base game archives (`pak0.pk3`, `pak1.pk3`, `pak2.pk3`) are **not bundled** in ETGold installers or archives. On first run, players review and accept the official id Software Limited Use Software License Agreement (`EULA_Wolfenstein_Enemy_Territory.txt`) before ETGold downloads and verifies those free official archives directly from public mirrors.

Wolfenstein: Enemy Territory is a trademark of id Software LLC / ZeniMax Media Inc. ETGold is an independent community project and is not affiliated with or endorsed by id Software, Splash Damage, or Activision.

---

## Key Rust & Engine Dependencies

ETGold is built with open-source Rust crates (all permissively licensed under MIT, Apache-2.0, BSD, Zlib, ISC, CDLA-Permissive-2.0, or MPL-2.0 unless noted), including:

- **Bevy** (`bevy`, `bevy_winit`, `wgpu`, `naga`, `winit`) — MIT / Apache-2.0
- **egui / bevy_egui** — MIT / Apache-2.0
- **bevy_hanabi** — MIT / Apache-2.0
- **bevy_seedling** & **firewheel** (audio engine & Freeverb node) — MIT / Apache-2.0
- **quinn**, **tokio**, **rcgen** (QUIC `.pk3` downloads) — MIT / Apache-2.0
- **glam**, **bitflags**, **serde**, **toml**, **gltf**, **thiserror**, **tracing**, **tracing-subscriber**, **winnow**, **image**, **zip**, **flate2**, **ruzstd**, **ureq**, **rustls**, **webpki-roots**, **sha2**, **md4**, **crc32fast**, **socket2**, **libloading**, **ctrlc** — MIT / Apache-2.0 / Zlib / ISC / CDLA-Permissive-2.0 / MPL-2.0

See `Cargo.lock` for the complete exact dependency graph and versions.
