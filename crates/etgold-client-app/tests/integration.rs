//! Consolidated integration test harness for `etgold-client`.
//!
//! Grouping integration test modules into a single test binary links `etgold-client` + Bevy once
//! instead of three times (cutting incremental test-build peak RAM by ~2.8 GiB).

mod integration {
    mod headless_app;
    mod visual_lab_custom_maps;
    mod wiring_gate;
}
