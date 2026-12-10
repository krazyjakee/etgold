//! Consolidated offline integration test harness for `etgold-cgame`.
//!
//! `live_etlded.rs` remains a separate target so `scripts/validate.sh --live` can invoke it
//! independently.

mod integration {
    mod differential_physics;
    mod dm84_audit;
    mod mod_reference_tables;
    mod reference_tables;
    mod remaining_server_commands;
    mod server_commands;
    mod spectator_follow;
    mod weapon_scripts;
    mod weapon_selection;
    mod weapon_table;
}
