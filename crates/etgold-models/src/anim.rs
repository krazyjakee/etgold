//! Parsers for Wolfenstein: Enemy Territory animation tables (`character.cfg`, `animation.cfg`,
//! `.aninc`, `.anim` animation groups, and `.char` character definitions).

use etgold_vfs::Vfs;
use glam::Vec3;

use crate::error::ModelError;

const MAX_INCLUDE_DEPTH: usize = 8;

/// Single animation clip definition parsed from `character.cfg`, `animation.cfg`, or `.aninc`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationDef {
    /// Animation identifier (e.g. `"death_machinegun_1"`, `"LEGS_RUN"`).
    pub name: String,
    /// Index of the first frame in the target skeleton/model.
    pub first_frame: u32,
    /// Number of frames in the clip.
    pub num_frames: u32,
    /// Number of trailing frames that loop (`0` = play once and clamp to last frame).
    pub looping_frames: u32,
    /// Playback frame rate in frames per second.
    pub fps: f32,
    /// Optional W:ET movement speed hint (`0.0` if omitted).
    pub move_speed: f32,
    /// Optional W:ET transition/blend frame count (`0` if omitted).
    pub transition_frames: u32,
    /// Optional W:ET reversed playback flag (`false` if omitted).
    pub reversed: bool,
    /// Optional W:ET `BG_PlayAnim` priority (`0` if omitted).
    pub priority: i32,
    /// `true` when the looping column was `-1` (`CG_CalcLoopFrames`: loop every frame).
    pub loops_all_frames: bool,
}

impl AnimationDef {
    /// Total duration of one non-looping playthrough in seconds.
    #[must_use]
    pub fn duration_secs(&self) -> f32 {
        if self.fps <= 0.0 || self.num_frames == 0 {
            return 0.0;
        }
        self.num_frames as f32 / self.fps
    }

    /// Sample `(old_frame, frame, backlerp)` at `elapsed_secs` into this animation clip.
    ///
    /// Follows id Tech 3 `backlerp` convention (`0.0` = 100% `frame`, `1.0` = 100% `old_frame`).
    #[must_use]
    pub fn sample_frame(&self, elapsed_secs: f32) -> (usize, usize, f32) {
        if self.num_frames <= 1 || self.fps <= 0.0 {
            let f = self.first_frame as usize;
            return (f, f, 0.0);
        }

        let elapsed = elapsed_secs.max(0.0);
        let raw_pos = elapsed * self.fps;
        let max_offset = self.num_frames - 1;

        let (old_rel, new_rel, frac) = if self.looping_frames > 0 {
            let loop_len = self.looping_frames.min(self.num_frames);
            let loop_start = self.num_frames - loop_len;
            let step = raw_pos.floor() as u32;
            let frac = raw_pos - raw_pos.floor();

            let cur = if step < self.num_frames {
                step
            } else {
                loop_start + ((step - loop_start) % loop_len)
            };
            let next_step = step + 1;
            let next = if next_step < self.num_frames {
                next_step
            } else {
                loop_start + ((next_step - loop_start) % loop_len)
            };
            (cur, next, frac)
        } else {
            let clamped = raw_pos.min(max_offset as f32);
            let cur = clamped.floor() as u32;
            let next = (cur + 1).min(max_offset);
            let frac = clamped - clamped.floor();
            (cur, next, frac)
        };

        let map_frame = |rel: u32| -> usize {
            if self.reversed {
                (self.first_frame + max_offset - rel) as usize
            } else {
                (self.first_frame + rel) as usize
            }
        };

        (map_frame(old_rel), map_frame(new_rel), 1.0 - frac)
    }
}

/// Parsed animation configuration table (`character.cfg`, `animation.cfg`, or `.aninc`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnimationTable {
    /// Animation clip definitions in file order.
    pub animations: Vec<AnimationDef>,
    /// Optional Q3A `sex` header directive (`"m"`, `"f"`, `"n"`).
    pub sex: Option<String>,
    /// Optional Q3A `footsteps` header directive.
    pub footsteps: Option<String>,
    /// Optional Q3A `headoffset` vector.
    pub head_offset: Option<Vec3>,
    /// Optional Q3A `fixedtorso` flag.
    pub fixed_torso: bool,
    /// Optional Q3A `fixedlegs` flag.
    pub fixed_legs: bool,
}

impl AnimationTable {
    /// Parse animation definitions from `character.cfg`, `animation.cfg`, or `.aninc` text.
    ///
    /// Supports both:
    /// - W:ET named rows: `<name> <first_frame> <num_frames> <looping_frames> <fps> [move_speed] [transition] [reversed]`
    /// - Classic Q3A numeric rows: `<first_frame> <num_frames> <looping_frames> <fps> // <NAME>`
    pub fn parse(text: &str) -> Result<Self, ModelError> {
        let mut table = Self::default();
        parse_animation_lines(text, &mut table, None, 0)?;
        Ok(table)
    }

    /// Load and parse an animation config from the virtual filesystem, resolving `#include` files.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        let text = String::from_utf8_lossy(&bytes);
        let mut table = Self::default();
        parse_animation_lines(&text, &mut table, Some(vfs), 0)?;
        Ok(table)
    }

    /// Look up an animation definition by name (case-insensitive).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&AnimationDef> {
        self.animations
            .iter()
            .find(|anim| anim.name.eq_ignore_ascii_case(name))
    }

    /// Number of animation entries in the table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.animations.len()
    }

    /// Returns `true` if the table has no animation entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.animations.is_empty()
    }
}

/// Single `animfile "<path.mdx>" { ... }` section inside a W:ET `.anim` animation group.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimGroupFile {
    /// VFS path to the `.mdx` skeleton file.
    pub mdx_path: String,
    /// Animations defined for this `.mdx` file.
    pub animations: Vec<AnimationDef>,
}

/// Parsed W:ET `animgroup` file (e.g. `animations/human_base.anim`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnimGroup {
    /// Ordered list of `.mdx` files and their animation definitions.
    pub files: Vec<AnimGroupFile>,
}

impl AnimGroup {
    /// Parse a W:ET `.anim` `animgroup` file, optionally resolving `#include` directives via `vfs`.
    pub fn parse(text: &str, vfs: Option<&Vfs>) -> Result<Self, ModelError> {
        let mut files = Vec::new();
        let mut current_mdx: Option<String> = None;
        let mut current_table = AnimationTable::default();
        let mut in_animfile_block = false;
        let mut in_block_comment = false;

        for (line_idx, raw_line) in text.lines().enumerate() {
            let line_no = line_idx + 1;
            let (code, comment) = split_code_and_comment(raw_line, &mut in_block_comment);
            let trimmed = code.trim();
            if trimmed.is_empty() {
                continue;
            }

            if let Some(rest) = trimmed.strip_prefix("animfile")
                && rest.starts_with(char::is_whitespace)
            {
                let mdx_path = strip_quotes(rest.trim_end_matches('{').trim()).to_owned();
                if mdx_path.is_empty() {
                    return Err(ModelError::ParseText {
                        format: "animgroup",
                        line: line_no,
                        message: "expected quoted .mdx path after 'animfile'".to_owned(),
                    });
                }
                current_mdx = Some(mdx_path);
                current_table = AnimationTable::default();
                if trimmed.contains('{') {
                    in_animfile_block = true;
                }
                continue;
            }

            if trimmed == "animgroup" {
                continue;
            }

            if trimmed == "{" {
                if current_mdx.is_some() {
                    in_animfile_block = true;
                }
                continue;
            }

            if trimmed == "}" {
                if in_animfile_block {
                    if let Some(mdx_path) = current_mdx.take() {
                        files.push(AnimGroupFile {
                            mdx_path,
                            animations: std::mem::take(&mut current_table.animations),
                        });
                    }
                    in_animfile_block = false;
                }
                continue;
            }

            if in_animfile_block {
                let reconstructed = if comment.is_empty() {
                    trimmed.to_owned()
                } else {
                    format!("{trimmed} //{comment}")
                };
                parse_animation_lines(&reconstructed, &mut current_table, vfs, 0)?;
            }
        }

        Ok(Self { files })
    }

    /// Load and parse a W:ET `.anim` `animgroup` file from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        let text = String::from_utf8_lossy(&bytes);
        Self::parse(&text, Some(vfs))
    }

    /// Look up an animation across all `.mdx` files in this group, returning `(mdx_path, &AnimationDef)`.
    #[must_use]
    pub fn find_animation(&self, name: &str) -> Option<(&str, &AnimationDef)> {
        for file in &self.files {
            if let Some(anim) = file
                .animations
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name))
            {
                return Some((file.mdx_path.as_str(), anim));
            }
        }
        None
    }
}

/// Parsed W:ET `.char` character definition (e.g. `characters/temperate/allied/soldier.char`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CharacterDef {
    /// Skin name or path.
    pub skin: Option<String>,
    /// Primary `.mdm` body mesh VFS path.
    pub mesh: Option<String>,
    /// `.anim` animation group VFS path.
    pub animation_group: Option<String>,
    /// `.script` animation state script VFS path.
    pub animation_script: Option<String>,
    /// Undressed corpse `.mdm` model VFS path.
    pub undressed_corpse_model: Option<String>,
    /// Undressed corpse skin name.
    pub undressed_corpse_skin: Option<String>,
    /// HUD head `.md3` model VFS path.
    pub hud_head: Option<String>,
    /// HUD head animations VFS path.
    pub hud_head_anims: Option<String>,
    /// HUD head `.skin` VFS path.
    pub hud_head_skin: Option<String>,
}

impl CharacterDef {
    /// Parse a W:ET `.char` file.
    pub fn parse(text: &str) -> Result<Self, ModelError> {
        let mut def = Self::default();
        let mut in_block_comment = false;

        for raw_line in text.lines() {
            let (code, _) = split_code_and_comment(raw_line, &mut in_block_comment);
            let trimmed = code.trim();
            if trimmed.is_empty() || trimmed == "{" || trimmed == "}" || trimmed == "characterDef" {
                continue;
            }

            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let Some(key) = parts.next() else {
                continue;
            };
            let Some(raw_val) = parts.next() else {
                continue;
            };
            let value = strip_quotes(raw_val.trim()).to_owned();

            match key.to_ascii_lowercase().as_str() {
                "skin" => def.skin = Some(value),
                "mesh" => def.mesh = Some(value),
                "animationgroup" => def.animation_group = Some(value),
                "animationscript" => def.animation_script = Some(value),
                "undressedcorpsemodel" => def.undressed_corpse_model = Some(value),
                "undressedcorpseskin" => def.undressed_corpse_skin = Some(value),
                "hudhead" => def.hud_head = Some(value),
                "hudheadanims" => def.hud_head_anims = Some(value),
                "hudheadskin" => def.hud_head_skin = Some(value),
                _ => {}
            }
        }

        Ok(def)
    }

    /// Load and parse a W:ET `.char` file from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        let text = String::from_utf8_lossy(&bytes);
        Self::parse(&text)
    }
}

fn parse_animation_lines(
    text: &str,
    table: &mut AnimationTable,
    vfs: Option<&Vfs>,
    depth: usize,
) -> Result<(), ModelError> {
    let mut in_block_comment = false;

    for (line_idx, raw_line) in text.lines().enumerate() {
        let line_no = line_idx + 1;
        let (code, comment) = split_code_and_comment(raw_line, &mut in_block_comment);
        let trimmed = code.trim();
        if trimmed.is_empty() || trimmed == "{" || trimmed == "}" {
            continue;
        }

        // Handle `#include "path/to/file.aninc"`
        if let Some(rest) = trimmed.strip_prefix("#include") {
            if let Some(vfs) = vfs {
                if depth >= MAX_INCLUDE_DEPTH {
                    return Err(ModelError::ParseText {
                        format: "animation.cfg",
                        line: line_no,
                        message: "maximum #include nesting depth exceeded".to_owned(),
                    });
                }
                let include_path = strip_quotes(rest.trim());
                if !include_path.is_empty() {
                    let bytes = vfs.read_bytes(include_path)?;
                    let included = String::from_utf8_lossy(&bytes);
                    parse_animation_lines(&included, table, Some(vfs), depth + 1)?;
                }
            }
            continue;
        }

        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }

        // Q3A / W:ET metadata header directives
        match tokens[0].to_ascii_lowercase().as_str() {
            "sex" => {
                if let Some(&val) = tokens.get(1) {
                    table.sex = Some(strip_quotes(val).to_owned());
                }
                continue;
            }
            "footsteps" => {
                if let Some(&val) = tokens.get(1) {
                    table.footsteps = Some(strip_quotes(val).to_owned());
                }
                continue;
            }
            "headoffset" => {
                if tokens.len() >= 4
                    && let (Ok(x), Ok(y), Ok(z)) = (
                        tokens[1].parse::<f32>(),
                        tokens[2].parse::<f32>(),
                        tokens[3].parse::<f32>(),
                    )
                {
                    table.head_offset = Some(Vec3::new(x, y, z));
                }
                continue;
            }
            "fixedtorso" => {
                table.fixed_torso = true;
                continue;
            }
            "fixedlegs" => {
                table.fixed_legs = true;
                continue;
            }
            "startoffset" | "defines" | "animations" | "events" => {
                continue;
            }
            _ => {}
        }

        // Classic numeric-first row: `<first_frame> <num_frames> <looping_frames> <fps> [// NAME]`
        if let Ok(first_frame) = tokens[0].parse::<u32>() {
            if tokens.len() < 4 {
                return Err(ModelError::ParseText {
                    format: "animation.cfg",
                    line: line_no,
                    message: format!("expected 4 numeric fields, got {}", tokens.len()),
                });
            }
            let num_frames = parse_u32(tokens[1], "num_frames", line_no)?;
            let (looping_frames, loops_all_frames) = parse_looping(tokens[2], num_frames, line_no)?;
            let fps = parse_f32(tokens[3], "fps", line_no)?;
            let name = comment
                .split_whitespace()
                .next()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("anim_{}", table.animations.len()));

            table.animations.push(AnimationDef {
                name,
                first_frame,
                num_frames,
                looping_frames,
                fps,
                move_speed: 0.0,
                transition_frames: 0,
                reversed: false,
                priority: 0,
                loops_all_frames,
            });
            continue;
        }

        // W:ET named row: `<name> <first_frame> <num_frames> <looping_frames> <fps> [move_speed] [transition] [reversed]`
        if tokens.len() >= 5 {
            let name = strip_quotes(tokens[0]).to_owned();
            let first_frame = parse_u32(tokens[1], "first_frame", line_no)?;
            let num_frames = parse_u32(tokens[2], "num_frames", line_no)?;
            let (looping_frames, loops_all_frames) = parse_looping(tokens[3], num_frames, line_no)?;
            let fps = parse_f32(tokens[4], "fps", line_no)?;
            let move_speed = if let Some(&tok) = tokens.get(5) {
                parse_f32(tok, "move_speed", line_no)?
            } else {
                0.0
            };
            let transition_frames = if let Some(&tok) = tokens.get(6) {
                parse_u32(tok, "transition_frames", line_no)?
            } else {
                0
            };
            let reversed = if let Some(&tok) = tokens.get(7) {
                parse_u32(tok, "reversed", line_no)? != 0
            } else {
                false
            };
            let priority = if let Some(&tok) = tokens.get(8) {
                tok.parse::<i32>().map_err(|err| ModelError::ParseText {
                    format: "animation.cfg",
                    line: line_no,
                    message: format!("invalid priority '{tok}': {err}"),
                })?
            } else {
                0
            };

            table.animations.push(AnimationDef {
                name,
                first_frame,
                num_frames,
                looping_frames,
                fps,
                move_speed,
                transition_frames,
                reversed,
                priority,
                loops_all_frames,
            });
            continue;
        }

        return Err(ModelError::ParseText {
            format: "animation.cfg",
            line: line_no,
            message: format!("unrecognized animation line: '{trimmed}'"),
        });
    }

    Ok(())
}

fn parse_u32(tok: &str, field: &'static str, line: usize) -> Result<u32, ModelError> {
    tok.parse::<u32>().map_err(|err| ModelError::ParseText {
        format: "animation.cfg",
        line,
        message: format!("invalid {field} '{tok}': {err}"),
    })
}

/// Parse the looping column; ET:Legacy uses `-1` to mean "loop every frame" (`CG_CalcLoopFrames`).
fn parse_looping(tok: &str, num_frames: u32, line: usize) -> Result<(u32, bool), ModelError> {
    if tok.trim() == "-1" {
        return Ok((num_frames, true));
    }
    Ok((parse_u32(tok, "looping_frames", line)?, false))
}

fn parse_f32(tok: &str, field: &'static str, line: usize) -> Result<f32, ModelError> {
    tok.parse::<f32>().map_err(|err| ModelError::ParseText {
        format: "animation.cfg",
        line,
        message: format!("invalid {field} '{tok}': {err}"),
    })
}

/// Strip `/* ... */` block comments and split trailing `// ...` line comments.
fn split_code_and_comment(line: &str, in_block_comment: &mut bool) -> (String, String) {
    let bytes = line.as_bytes();
    let mut code = String::with_capacity(line.len());
    let mut comment = String::new();
    let mut in_quotes = false;
    let mut i = 0;

    while i < bytes.len() {
        if *in_block_comment {
            if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }

        if bytes[i] == b'"' {
            in_quotes = !in_quotes;
            code.push('"');
            i += 1;
            continue;
        }

        if !in_quotes && bytes[i] == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                comment.push_str(line[i + 2..].trim());
                break;
            }
            if bytes[i + 1] == b'*' {
                *in_block_comment = true;
                i += 2;
                continue;
            }
        }

        // Preserve full UTF-8 character safely
        let ch = line[i..].chars().next().unwrap_or('\0');
        code.push(ch);
        i += ch.len_utf8();
    }

    (code, comment)
}

fn strip_quotes(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(s)
        .trim()
}
