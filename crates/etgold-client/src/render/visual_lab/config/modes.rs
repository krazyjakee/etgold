//! `r_exp*` cvar-backed mode enums: AA override, shadow filter, tonemapper and mood preset.

use bevy::prelude::*;

/// Experimental anti-aliasing override mode (`r_expAaMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabAaMode {
    /// Defer to standard `r_antialiasing`.
    #[default]
    Inherit,
    /// Subpixel Morphological Anti-Aliasing (crisp edges, zero texture blur).
    Smaa,
    /// Temporal Anti-Aliasing (smooths fine normal/foliage shimmer; requires `Msaa::Off`).
    Taa,
}

impl VisualLabAaMode {
    /// Parses `r_expAaMode` (`"inherit"`/`"off"`/`"0"`, `"smaa"`/`"1"`, `"taa"`/`"2"`).
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "smaa" | "1" => Self::Smaa,
            "taa" | "2" => Self::Taa,
            _ => Self::Inherit,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Smaa => "smaa",
            Self::Taa => "taa",
        }
    }

    /// Human-readable label for Options UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit (Standard AA)",
            Self::Smaa => "SMAA (Crisp)",
            Self::Taa => "TAA (Temporal)",
        }
    }
}

/// Experimental shadow filtering method override (`r_expShadowFilter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabShadowFilter {
    /// Keep Bevy's default shadow filtering (`Hardware2x2` / preset default).
    #[default]
    Inherit,
    /// Hardware 2x2 PCF (crisp, fastest).
    Hardware2x2,
    /// Smooth Gaussian 13-tap filter (Castano13).
    Gaussian,
    /// Jittered Temporal filter (Jimenez14; pairs best with TAA).
    Temporal,
}

impl VisualLabShadowFilter {
    /// Parses `r_expShadowFilter` (`"inherit"`/`"0"`, `"hardware2x2"`/`"1"`, `"gaussian"`/`"2"`, `"temporal"`/`"3"`).
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "hardware2x2" | "hardware" | "1" => Self::Hardware2x2,
            "gaussian" | "castano13" | "2" => Self::Gaussian,
            "temporal" | "jimenez14" | "3" => Self::Temporal,
            _ => Self::Inherit,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Hardware2x2 => "hardware2x2",
            Self::Gaussian => "gaussian",
            Self::Temporal => "temporal",
        }
    }

    /// Human-readable label for Options UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit (Default)",
            Self::Hardware2x2 => "Hardware 2x2 (Crisp)",
            Self::Gaussian => "Gaussian (Smooth)",
            Self::Temporal => "Temporal (Jittered / TAA)",
        }
    }

    /// All selectable modes in UI order.
    pub const ALL: [Self; 4] = [
        Self::Inherit,
        Self::Hardware2x2,
        Self::Gaussian,
        Self::Temporal,
    ];
}

/// Experimental tonemapping operator override (`r_expTonemap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabTonemap {
    /// Inherit the active preset's tonemapper (`TonyMcMapface` in ET Gold).
    #[default]
    Inherit,
    /// TonyMcMapface (neutral, smooth highlight rolloff).
    TonyMcMapface,
    /// AgX (filmic look with natural snow/highlight desaturation and rich shadows).
    AgX,
    /// ACES Fitted (high-contrast cinema S-curve).
    AcesFitted,
    /// Blender Filmic (high dynamic range filmic curve).
    BlenderFilmic,
}

impl VisualLabTonemap {
    /// Parses `r_expTonemap`.
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "tonymcmapface" | "tony" | "1" => Self::TonyMcMapface,
            "agx" | "2" => Self::AgX,
            "aces" | "acesfitted" | "aces_fitted" | "3" => Self::AcesFitted,
            "blender" | "blenderfilmic" | "blender_filmic" | "filmic" | "4" => Self::BlenderFilmic,
            _ => Self::Inherit,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::TonyMcMapface => "tonymcmapface",
            Self::AgX => "agx",
            Self::AcesFitted => "aces",
            Self::BlenderFilmic => "blender",
        }
    }
}

/// Experimental atmospheric timecycle / mood grading preset (`r_expMoodPreset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabMoodPreset {
    /// Default: untouched map atmosphere & grading.
    #[default]
    Map,
    /// Warm late-afternoon sunlight, amber horizon & soft golden highlights.
    GoldenHour,
    /// Cool overcast daylight with softer contrast and desaturated slate haze.
    Overcast,
    /// Cool silver-blue moonlit atmosphere (keeps silhouettes readable).
    Moonlit,
    /// Desaturated high-character archival war-film colour grade.
    WarFilm,
}

impl VisualLabMoodPreset {
    /// Parses `r_expMoodPreset`.
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "golden_hour" | "golden" | "1" => Self::GoldenHour,
            "overcast" | "2" => Self::Overcast,
            "moonlit" | "night" | "3" => Self::Moonlit,
            "war_film" | "warfilm" | "film" | "4" => Self::WarFilm,
            _ => Self::Map,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Map => "map",
            Self::GoldenHour => "golden_hour",
            Self::Overcast => "overcast",
            Self::Moonlit => "moonlit",
            Self::WarFilm => "war_film",
        }
    }

    /// Human-readable label for Options UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Map => "Map Default",
            Self::GoldenHour => "Golden Hour",
            Self::Overcast => "Overcast",
            Self::Moonlit => "Moonlit",
            Self::WarFilm => "War Film",
        }
    }

    /// All selectable presets in UI order.
    pub const ALL: [Self; 5] = [
        Self::Map,
        Self::GoldenHour,
        Self::Overcast,
        Self::Moonlit,
        Self::WarFilm,
    ];
}
