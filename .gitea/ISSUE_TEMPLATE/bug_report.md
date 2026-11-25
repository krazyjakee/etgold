---
name: Bug Report
about: Report a bug, regression, or parity gap in ETGold
title: "[Bug] "
labels: ["type:bug"]
---

## Problem Description

Describe the observed behavior vs. expected W:ET / ET:Legacy behavior.

## Reproduction Steps (Isolated `fs_homepath`)

1. Launch with clean homepath (`+set fs_homepath /tmp/etgold-repro`).
2. ...

## Affected Player Journey

- [ ] Journey 1 — Cold First Launch
- [ ] Journey 2 — Offline Map Exploration
- [ ] Journey 3 — Server Discovery & Join
- [ ] Journey 4 — Full Match & 3-Map Campaign
- [ ] Journey 5 — Options, Profiles & Config Persistence
- [ ] Journey 6 — Demo Record/Playback & Visual Presets

## Mandatory Issue Sign-Off Checklist (Required Before Closing)

- [ ] **Runtime / Integration Test:** Covered by a full-plugin headless Bevy App test (`crates/etgold-client/tests/`) or domain/live integration test (`cargo test --workspace`).
- [ ] **Clean-Homepath Visual / Audio Verification:** Verified via automated UI/map screenshot suite, audio bus energy check, or documented manual run using an isolated temporary `fs_homepath` (never polluting `$HOME/.etgold`).
- [ ] **Wiring Gate:** `cargo test -p etgold-client --test wiring_gate` passes with zero 0-producer events/messages, zero 0-reader setting cvars, and valid command handlers.
- [ ] **Quality Gates:** `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass cleanly.
