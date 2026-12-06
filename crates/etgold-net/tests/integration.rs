//! Consolidated offline integration test harness for `etgold-net`.
//!
//! `protocol_integration.rs` and `live_download.rs` remain separate targets so
//! `scripts/validate.sh --live` can invoke them independently.

mod integration {
    mod demo_playback;
    mod server_browser;
    mod server_commands;
    mod wire_vectors;
}
