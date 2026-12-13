use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use etgold_net::auth::json_string as json_escape;
use glam::Vec3;

use super::types::{MAX_SCENE_FOV_DEG, MIN_SCENE_FOV_DEG, ScenePlan, SceneTime, SceneTimeMode};

fn clean_f32_2dp(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let rounded = (v * 100.0).round() / 100.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn fmt_toml_f32(v: f32) -> String {
    let clean = clean_f32_2dp(v);
    let mut s = format!("{clean:.2}");
    while s.ends_with('0') && !s.ends_with(".0") {
        s.pop();
    }
    s
}

/// Converts a Bevy vertical perspective FOV (radians) back into ET's horizontal 4:3 FOV
/// (degrees, matching `cg_fov` and [`crate::hor_plus_fov`]).
#[must_use]
pub fn vertical_fov_rad_to_et_fov_deg(fov_y_rad: f32) -> f32 {
    if !(fov_y_rad > 0.0 && fov_y_rad < std::f32::consts::PI) {
        return 90.0;
    }
    let half_x = ((fov_y_rad * 0.5).tan() / 0.75).atan();
    (2.0 * half_x.to_degrees()).clamp(MIN_SCENE_FOV_DEG, MAX_SCENE_FOV_DEG)
}

/// Formats a ready-to-paste `[[shot]]` TOML block for `scene_shot [name]` in ET Z-up space.
///
/// The emitted block round-trips directly through [`ScenePlan::parse_str`] when combined with a
/// `map = "..."` line.
#[must_use]
pub fn format_scene_shot_toml(name: &str, pos: Vec3, look: Vec3, fov: Option<f32>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "[[shot]]");
    let _ = writeln!(out, "name = {}", json_escape(name));
    let _ = writeln!(
        out,
        "pos = [{}, {}, {}]",
        fmt_toml_f32(pos.x),
        fmt_toml_f32(pos.y),
        fmt_toml_f32(pos.z)
    );
    let _ = writeln!(
        out,
        "look = [{}, {}, {}]",
        fmt_toml_f32(look.x),
        fmt_toml_f32(look.y),
        fmt_toml_f32(look.z)
    );
    if let Some(fov_deg) = fov.filter(|f| f.is_finite()) {
        let clamped = fov_deg.clamp(MIN_SCENE_FOV_DEG, MAX_SCENE_FOV_DEG);
        let _ = writeln!(out, "fov = {}", fmt_toml_f32(clamped));
    }
    out
}

impl ScenePlan {
    /// Formats `<out>/manifest.tsv` ready to pass directly to
    /// `cargo run -p etgold-client-lib --example ab_diff -- diff <out>/manifest.tsv --out <dir>`.
    ///
    /// - Shots with 2 variants emit one `label\tpath_a\tpath_b` row (in sorted variant order,
    ///   e.g. `off` vs `on`).
    /// - Shots with 3+ variants pair the first variant against each subsequent variant as
    ///   `<shot>__<v0>_vs_<vi>\t<path_v0>\t<path_vi>`.
    /// - Shots with 0 or 1 variant are emitted as `#` comment lines so `ab_diff diff` skips
    ///   them cleanly without failing manifest validation.
    #[must_use]
    pub fn format_ab_diff_manifest_tsv(&self, out_dir: &Path) -> String {
        let mut out = String::from("# label\tpath_a\tpath_b\n");
        for shot in &self.shots {
            let variants: Vec<&str> = shot.variants.keys().map(String::as_str).collect();
            match variants.as_slice() {
                [] => {
                    let path = out_dir.join(format!("{}.png", shot.name));
                    let _ = writeln!(
                        out,
                        "# single-variant shot (not paired for ab_diff): {}\t{}",
                        shot.name,
                        path.display()
                    );
                }
                [only] => {
                    let path = out_dir.join(format!("{}_{}.png", shot.name, only));
                    let _ = writeln!(
                        out,
                        "# single-variant shot (not paired for ab_diff): {}_{}\t{}",
                        shot.name,
                        only,
                        path.display()
                    );
                }
                [a, b] => {
                    let path_a = out_dir.join(format!("{}_{}.png", shot.name, a));
                    let path_b = out_dir.join(format!("{}_{}.png", shot.name, b));
                    let _ = writeln!(
                        out,
                        "{}\t{}\t{}",
                        shot.name,
                        path_a.display(),
                        path_b.display()
                    );
                }
                [base, rest @ ..] => {
                    let path_a = out_dir.join(format!("{}_{}.png", shot.name, base));
                    for other in rest {
                        let path_b = out_dir.join(format!("{}_{}.png", shot.name, other));
                        let _ = writeln!(
                            out,
                            "{}__{}_vs_{}\t{}\t{}",
                            shot.name,
                            base,
                            other,
                            path_a.display(),
                            path_b.display()
                        );
                    }
                }
            }
        }
        out
    }
}

/// One captured image record written into `<out>/manifest.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneManifestEntry {
    /// Shot name.
    pub shot: String,
    /// Variant name, if any.
    pub variant: Option<String>,
    /// Loaded BSP map name.
    pub map: String,
    /// Output PNG path.
    pub file: String,
    /// Camera eye position in ET Z-up coordinates.
    pub pos: [f32; 3],
    /// Camera look-at target in ET Z-up coordinates, if set.
    pub look: Option<[f32; 3]>,
    /// Camera ET `[pitch, yaw, roll]` angles in degrees, if set.
    pub angles: Option<[f32; 3]>,
    /// Horizontal 4:3 FOV in degrees, if set.
    pub fov: Option<f32>,
    /// Effective scene + shot + variant cvar overrides active during capture.
    pub effective_cvars: BTreeMap<String, String>,
    /// Rendered settle frames before capture.
    pub frames: u32,
    /// Elapsed settle/capture time in seconds.
    pub capture_secs: f64,
    /// Per-render warnings (pipeline timeout, forced map reload, etc.).
    pub warnings: Vec<String>,
}

/// Top-level batch render manifest written to `<out>/manifest.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneManifest {
    /// Source `.toml` scene file path, if known.
    pub scene_file: Option<String>,
    /// Output directory containing the PNGs and manifests.
    pub out_dir: String,
    /// Active initial visual preset (`"etgold"` or `"classic"`).
    pub preset: String,
    /// Rendered framebuffer width in pixels.
    pub width: u32,
    /// Rendered framebuffer height in pixels.
    pub height: u32,
    /// Number of map loads performed during the batch.
    pub map_loads: u32,
    /// Effective deterministic presentation clock & seed configuration.
    pub time: SceneTime,
    /// Captured image entries in render order.
    pub entries: Vec<SceneManifestEntry>,
    /// Batch-level warnings.
    pub warnings: Vec<String>,
}

fn json_f32(v: f32) -> String {
    if v.is_finite() {
        let clean = if v == 0.0 { 0.0 } else { v };
        format!("{clean:.4}")
    } else {
        "null".to_owned()
    }
}

fn json_f64(v: f64) -> String {
    if v.is_finite() {
        let clean = if v == 0.0 { 0.0 } else { v };
        format!("{clean:.6}")
    } else {
        "null".to_owned()
    }
}

fn json_vec3(v: [f32; 3]) -> String {
    format!(
        "[{}, {}, {}]",
        json_f32(v[0]),
        json_f32(v[1]),
        json_f32(v[2])
    )
}

impl SceneManifest {
    /// Serializes this manifest as formatted, valid JSON without requiring `serde_json`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\n");
        match &self.scene_file {
            Some(path) => {
                let _ = writeln!(s, "  \"scene_file\": {},", json_escape(path));
            }
            None => s.push_str("  \"scene_file\": null,\n"),
        }
        let _ = writeln!(s, "  \"out_dir\": {},", json_escape(&self.out_dir));
        let _ = writeln!(s, "  \"preset\": {},", json_escape(&self.preset));
        let _ = writeln!(s, "  \"width\": {},", self.width);
        let _ = writeln!(s, "  \"height\": {},", self.height);
        let _ = writeln!(s, "  \"map_loads\": {},", self.map_loads);
        s.push_str("  \"time\": {\n");
        let _ = writeln!(s, "    \"mode\": {},", json_escape(self.time.mode_str()));
        match self.time.mode {
            SceneTimeMode::Live => {
                s.push_str("    \"frozen_ms\": null,\n");
                s.push_str("    \"fixed_step_ms\": null,\n");
                s.push_str("    \"start_ms\": null,\n");
            }
            SceneTimeMode::Frozen { ms } => {
                let _ = writeln!(s, "    \"frozen_ms\": {ms},");
                s.push_str("    \"fixed_step_ms\": null,\n");
                s.push_str("    \"start_ms\": null,\n");
            }
            SceneTimeMode::FixedStep { start_ms, step_ms } => {
                s.push_str("    \"frozen_ms\": null,\n");
                let _ = writeln!(s, "    \"fixed_step_ms\": {step_ms},");
                let _ = writeln!(s, "    \"start_ms\": {start_ms},");
            }
        }
        match self.time.seed {
            Some(seed) => {
                let _ = writeln!(s, "    \"seed\": {seed}");
            }
            None => s.push_str("    \"seed\": null\n"),
        }
        s.push_str("  },\n");

        if self.warnings.is_empty() {
            s.push_str("  \"warnings\": [],\n");
        } else {
            s.push_str("  \"warnings\": [\n");
            for (idx, w) in self.warnings.iter().enumerate() {
                let comma = if idx + 1 < self.warnings.len() {
                    ","
                } else {
                    ""
                };
                let _ = writeln!(s, "    {}{comma}", json_escape(w));
            }
            s.push_str("  ],\n");
        }

        if self.entries.is_empty() {
            s.push_str("  \"entries\": []\n");
        } else {
            s.push_str("  \"entries\": [\n");
            for (idx, entry) in self.entries.iter().enumerate() {
                let entry_comma = if idx + 1 < self.entries.len() {
                    ","
                } else {
                    ""
                };
                s.push_str("    {\n");
                let _ = writeln!(s, "      \"shot\": {},", json_escape(&entry.shot));
                match &entry.variant {
                    Some(v) => {
                        let _ = writeln!(s, "      \"variant\": {},", json_escape(v));
                    }
                    None => s.push_str("      \"variant\": null,\n"),
                }
                let _ = writeln!(s, "      \"map\": {},", json_escape(&entry.map));
                let _ = writeln!(s, "      \"file\": {},", json_escape(&entry.file));
                let _ = writeln!(s, "      \"pos\": {},", json_vec3(entry.pos));
                match entry.look {
                    Some(look) => {
                        let _ = writeln!(s, "      \"look\": {},", json_vec3(look));
                    }
                    None => s.push_str("      \"look\": null,\n"),
                }
                match entry.angles {
                    Some(angles) => {
                        let _ = writeln!(s, "      \"angles\": {},", json_vec3(angles));
                    }
                    None => s.push_str("      \"angles\": null,\n"),
                }
                match entry.fov {
                    Some(fov) => {
                        let _ = writeln!(s, "      \"fov\": {},", json_f32(fov));
                    }
                    None => s.push_str("      \"fov\": null,\n"),
                }
                if entry.effective_cvars.is_empty() {
                    s.push_str("      \"effective_cvars\": {},\n");
                } else {
                    s.push_str("      \"effective_cvars\": {\n");
                    let len = entry.effective_cvars.len();
                    for (ci, (k, v)) in entry.effective_cvars.iter().enumerate() {
                        let comma = if ci + 1 < len { "," } else { "" };
                        let _ =
                            writeln!(s, "        {}: {}{comma}", json_escape(k), json_escape(v));
                    }
                    s.push_str("      },\n");
                }
                let _ = writeln!(s, "      \"frames\": {},", entry.frames);
                let _ = writeln!(
                    s,
                    "      \"capture_secs\": {},",
                    json_f64(entry.capture_secs)
                );
                if entry.warnings.is_empty() {
                    s.push_str("      \"warnings\": []\n");
                } else {
                    s.push_str("      \"warnings\": [\n");
                    for (wi, w) in entry.warnings.iter().enumerate() {
                        let comma = if wi + 1 < entry.warnings.len() {
                            ","
                        } else {
                            ""
                        };
                        let _ = writeln!(s, "        {}{comma}", json_escape(w));
                    }
                    s.push_str("      ]\n");
                }
                let _ = writeln!(s, "    }}{entry_comma}");
            }
            s.push_str("  ]\n");
        }
        s.push_str("}\n");
        s
    }
}
