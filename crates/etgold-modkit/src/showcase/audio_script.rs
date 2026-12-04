use std::fmt::Write as _;

use glam::{Vec2, Vec3};

use super::props::PropKind;
use super::scatter::Scattered;
use super::spawns::CAPTURE_SITES;
use super::terrain::{HQ_X, RIVER_WATER_Z, Terrain, river_x, site};

pub(super) const SPEAKER_SCRIPT_PATH: &str = "sound/maps/iron_valley.sps";

/// Generates `sound/maps/iron_valley.sps` (standard W:ET `speakerScript`) from the synthesized
/// terrain, river, landmarks, HQs, capture flags, and woodland groves using stock `pak0.pk3`
/// ambient audio paths only.
pub(super) fn build_speaker_script(t: &Terrain, scattered: &[Scattered]) -> String {
    let mut out = String::from("speakerScript\n{\n");

    let push_loop = |out: &mut String,
                     noise: &str,
                     origin: Vec3,
                     broadcast: &str,
                     volume: i32,
                     range: i32| {
        let _ = writeln!(
            out,
            "\tspeakerDef {{\n\t\tnoise \"{noise}\"\n\t\torigin {:.1} {:.1} {:.1}\n\t\tlooped \"on\"\n\t\tbroadcast \"{broadcast}\"\n\t\tvolume {volume}\n\t\trange {range}\n\t}}\n",
            origin.x, origin.y, origin.z
        );
    };

    let push_oneshot = |out: &mut String,
                        noise: &str,
                        origin: Vec3,
                        wait_ms: i32,
                        random_ms: i32,
                        volume: i32,
                        range: i32| {
        let _ = writeln!(
            out,
            "\tspeakerDef {{\n\t\tnoise \"{noise}\"\n\t\torigin {:.1} {:.1} {:.1}\n\t\tlooped \"no\"\n\t\tbroadcast \"nopvs\"\n\t\twait {wait_ms}\n\t\trandom {random_ms}\n\t\tvolume {volume}\n\t\trange {range}\n\t}}\n",
            origin.x, origin.y, origin.z
        );
    };

    // Valley-wide wind and distant battlefield ambience.
    let center_z = t.height.sample(0.0, 0.0) + 128.0;
    push_loop(
        &mut out,
        "sound/world/wind_forest.wav",
        Vec3::new(0.0, 0.0, center_z),
        "global",
        58,
        1250,
    );
    push_loop(
        &mut out,
        "sound/world/war.wav",
        Vec3::new(0.0, 0.0, center_z),
        "global",
        28,
        1250,
    );

    // River flow along the valley and under bridges.
    for idx in 0..16 {
        let y = -18_000.0 + idx as f32 * 2_400.0;
        let x = river_x(y);
        let clip = if idx % 2 == 0 {
            "sound/world/water_02.wav"
        } else {
            "sound/world/water_03.wav"
        };
        push_loop(
            &mut out,
            clip,
            Vec3::new(x, y, RIVER_WATER_Z + 18.0),
            "nopvs",
            160,
            2000,
        );
    }
    for bridge in &t.bridges {
        push_loop(
            &mut out,
            "sound/world/water_01.wav",
            Vec3::new(bridge.pier.x, bridge.pier.y, RIVER_WATER_Z + 24.0),
            "nopvs",
            175,
            1600,
        );
    }

    // Capture flagloops.
    for (_, site_id, _, _, _) in CAPTURE_SITES {
        let c = super::compounds::capture_point(t, site_id);
        let z = t.height.sample(c.x, c.y) + 120.0;
        push_loop(
            &mut out,
            "sound/world/flag.wav",
            c.extend(z),
            "nopvs",
            128,
            950,
        );
    }

    // Radar Hill summit wind, machinery hum, and radio static.
    let radar = site("radar_hill").center;
    let radar_z = t.height.sample(radar.x, radar.y);
    push_loop(
        &mut out,
        "sound/world/wind_mountain.wav",
        radar.extend(radar_z + 180.0),
        "nopvs",
        135,
        2800,
    );
    push_loop(
        &mut out,
        "sound/world/hum.wav",
        Vec3::new(radar.x + 220.0, radar.y - 160.0, radar_z + 80.0),
        "nopvs",
        145,
        1100,
    );
    push_loop(
        &mut out,
        "sound/world/transformer.wav",
        Vec3::new(radar.x - 200.0, radar.y + 180.0, radar_z + 72.0),
        "nopvs",
        135,
        950,
    );
    push_oneshot(
        &mut out,
        "sound/world/radio_static_01.wav",
        radar.extend(radar_z + 96.0),
        11_000,
        7_000,
        64,
        1250,
    );

    // Axis and Allies HQ radio chatter, garage hum, and radio static.
    for (sign, radio_clip, static_clip, wait_ms) in [
        (
            -1.0_f32,
            "sound/world/radio_axis.wav",
            "sound/world/radio_static_02.wav",
            14_000,
        ),
        (
            1.0_f32,
            "sound/world/radio_allies.wav",
            "sound/world/radio_static_01.wav",
            15_000,
        ),
    ] {
        let hx = sign * HQ_X;
        let hz = t.height.sample(hx, 0.0);
        push_loop(
            &mut out,
            radio_clip,
            Vec3::new(hx, 0.0, hz + 96.0),
            "nopvs",
            110,
            1200,
        );
        let garage_z = t.height.sample(hx, -900.0);
        push_loop(
            &mut out,
            "sound/world/hum.wav",
            Vec3::new(hx, -900.0, garage_z + 72.0),
            "nopvs",
            115,
            1200,
        );
        push_oneshot(
            &mut out,
            static_clip,
            Vec3::new(hx, 260.0, hz + 96.0),
            wait_ms,
            9_000,
            56,
            1250,
        );
    }

    // Rail Depot switchgear hum and Hill 214 wind.
    let depot = site("rail_depot").center;
    let depot_z = t.height.sample(depot.x, depot.y);
    push_loop(
        &mut out,
        "sound/world/transformer.wav",
        Vec3::new(depot.x + 260.0, depot.y, depot_z + 72.0),
        "nopvs",
        125,
        1300,
    );
    push_loop(
        &mut out,
        "sound/world/wind_mountain.wav",
        Vec3::new(depot.x - 400.0, depot.y - 600.0, depot_z + 180.0),
        "nopvs",
        95,
        2200,
    );

    // Villages and farmlands: crickets and countryside wildlife.
    let rural_sites = [
        ("westbrook", "sound/world/crickets_01.wav"),
        ("kesselfeld", "sound/world/crickets_02.wav"),
        ("millford_w", "sound/world/crickets_01.wav"),
        ("millford_e", "sound/world/crickets_02.wav"),
        ("hollow_farm", "sound/world/crickets_01.wav"),
        ("eastvale", "sound/world/crickets_02.wav"),
    ];
    for (site_id, cricket_clip) in rural_sites {
        let c = site(site_id).center + Vec2::new(380.0, -320.0);
        let z = t.height.sample(c.x, c.y) + 48.0;
        push_loop(&mut out, cricket_clip, c.extend(z), "nopvs", 96, 1900);
    }
    for (site_id, clip, offset, wait_ms, random_ms, vol) in [
        (
            "westbrook",
            "sound/world/pigeon.wav",
            Vec2::new(-180.0, 240.0),
            18_000,
            11_000,
            62,
        ),
        (
            "millford_w",
            "sound/world/pigeon.wav",
            Vec2::new(140.0, -210.0),
            21_000,
            12_000,
            58,
        ),
        (
            "eastvale",
            "sound/world/pigeon.wav",
            Vec2::new(200.0, 180.0),
            19_000,
            11_000,
            62,
        ),
        (
            "hollow_farm",
            "sound/world/rooster.wav",
            Vec2::new(-220.0, -160.0),
            26_000,
            14_000,
            64,
        ),
        (
            "kesselfeld",
            "sound/world/rooster.wav",
            Vec2::new(240.0, 140.0),
            28_000,
            15_000,
            60,
        ),
        (
            "westbrook",
            "sound/world/dog_01.wav",
            Vec2::new(-460.0, -340.0),
            24_000,
            14_000,
            54,
        ),
        (
            "eastvale",
            "sound/world/dog_02.wav",
            Vec2::new(460.0, -340.0),
            25_000,
            14_000,
            54,
        ),
    ] {
        let p = site(site_id).center + offset;
        let z = t.height.sample(p.x, p.y) + 64.0;
        push_oneshot(&mut out, clip, p.extend(z), wait_ms, random_ms, vol, 1250);
    }

    // Woodland groves: rustling canopy leaves at spaced forest clusters.
    let mut grove_anchors: Vec<Vec2> = Vec::new();
    const MIN_GROVE_SPACING_SQ: f32 = 5_200.0 * 5_200.0;
    for s in scattered {
        if !matches!(
            s.kind,
            PropKind::TreeTall
                | PropKind::TreeWide
                | PropKind::TreeRound
                | PropKind::TreeLarge
                | PropKind::TreeSlim
        ) {
            continue;
        }
        let p = Vec2::new(s.pos.x, s.pos.y);
        if grove_anchors
            .iter()
            .all(|g| g.distance_squared(p) >= MIN_GROVE_SPACING_SQ)
        {
            grove_anchors.push(p);
            push_loop(
                &mut out,
                "sound/world/leaves.wav",
                Vec3::new(p.x, p.y, s.pos.z + 180.0),
                "nopvs",
                120,
                1900,
            );
            if grove_anchors.len() >= 14 {
                break;
            }
        }
    }

    out.push_str("}\n");
    out
}
