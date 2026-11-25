//! Parser for Wolfenstein: Enemy Territory `.skin` surface-to-shader override files.

use std::collections::HashMap;

use etgold_vfs::Vfs;

use crate::error::ModelError;

/// Single `surface_name,shader_path` override entry from a `.skin` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkinEntry {
    /// Target mesh surface name (as written in the `.skin` file).
    pub surface: String,
    /// Replacement shader/texture path.
    pub shader: String,
}

/// Parsed `.skin` file mapping model surface names to replacement shader paths.
///
/// Lookups are case-insensitive (matching W:ET `Q_stricmp`). Comments (`//`), blank lines,
/// and `tag_*` attachment lines are automatically ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkinMapping {
    entries: Vec<SkinEntry>,
    by_surface_lower: HashMap<String, String>,
}

impl SkinMapping {
    /// Parse `.skin` text content.
    ///
    /// Accepts both unquoted (`cmarker_flag,models/mapobjects/cmarker/cflag_allied.tga`) and
    /// quoted (`head, "models/players/hud/allied_cvops"`) W:ET `.skin` entries.
    pub fn parse(text: &str) -> Result<Self, ModelError> {
        let mut entries = Vec::new();
        let mut by_surface_lower = HashMap::new();

        for raw_line in text.lines() {
            let line = strip_line_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }

            let Some((raw_surface, raw_shader)) = line.split_once(',') else {
                continue;
            };

            let surface = strip_quotes(raw_surface.trim());
            let shader = strip_quotes(raw_shader.trim());

            if surface.is_empty() || shader.is_empty() {
                continue;
            }

            // Ignore tag attachment markers (e.g. `tag_head,`, `tag_torso,`).
            if surface
                .as_bytes()
                .get(..4)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"tag_"))
            {
                continue;
            }

            let key = surface.to_ascii_lowercase();
            by_surface_lower.insert(key, shader.to_owned());
            entries.push(SkinEntry {
                surface: surface.to_owned(),
                shader: shader.to_owned(),
            });
        }

        Ok(Self {
            entries,
            by_surface_lower,
        })
    }

    /// Load and parse a `.skin` file from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        let text = String::from_utf8_lossy(&bytes);
        Self::parse(&text)
    }

    /// Look up the replacement shader path for `surface_name` (case-insensitive).
    #[must_use]
    pub fn get(&self, surface_name: &str) -> Option<&str> {
        self.by_surface_lower
            .get(&surface_name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// All parsed surface override entries in file order.
    #[must_use]
    pub fn entries(&self) -> &[SkinEntry] {
        &self.entries
    }

    /// Number of surface mappings loaded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no surface mappings were loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn strip_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(s)
        .trim()
}
