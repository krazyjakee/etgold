---
name: Feature / Parity Task
about: Propose or track a user-facing feature or ET:Legacy parity task
title: ""
labels: []
---

## Scope

Describe the player-facing capability, ET:Legacy reference behavior, and affected crates.

## Acceptance Criteria

- [ ] ...

## Affected Player Journey

- [ ] Journey 1 — Cold First Launch
- [ ] Journey 2 — Offline Map Exploration
- [ ] Journey 3 — Server Discovery & Join
- [ ] Journey 4 — Full Match & 3-Map Campaign
- [ ] Journey 5 — Options, Profiles & Config Persistence
- [ ] Journey 6 — Demo Record/Playback & Visual Presets

## Mandatory Issue Sign-Off Checklist (Required Before Closing)

No user-facing issue may be closed until all applicable items are verified:

- [ ] **Runtime / Integration Test:** Full-plugin headless Bevy App integration test or live `etlded`/domain integration test verifies end-to-end runtime behavior (not just isolated struct unit tests).
- [ ] **Clean-Homepath Visual / Audio Verification:** Verified with isolated temp `fs_homepath` via automated screenshot/visual assertion, audio output verification, or documented graphical playtest.
- [ ] **Wiring Gate:** Hardened `wiring_gate` passes (no 0-producer events/messages, no placebo/0-reader cvars, no missing command handlers or unregistered systems).
- [ ] **Quality Gates:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass cleanly.
