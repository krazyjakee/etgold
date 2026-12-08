//! `COM_ParseExt`-style script tokenizer and `.sounds` sound scripts (ET:Legacy
//! `cgame/cg_sound.c` `CG_SoundParseSounds`, `CG_SoundLoadSoundFiles`).

use std::collections::HashMap;

use bevy::prelude::*;
use etgold_vfs::Vfs;

use crate::audio::channels::SoundChannel;

/// A script token with the 1-based line it started on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptToken {
    /// Token text (quotes removed).
    pub text: String,
    /// Source line.
    pub line: usize,
}

/// Splits id Tech 3 script text into tokens: whitespace separated, `"quoted strings"`,
/// `//` and `/* */` comments skipped, and `{` / `}` always standalone.
#[must_use]
pub fn tokenize_script(text: &str) -> Vec<ScriptToken> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line = 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
        } else if c == '"' {
            let start_line = line;
            let mut s = String::new();
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\n' {
                    line += 1;
                }
                s.push(chars[i]);
                i += 1;
            }
            i += 1;
            tokens.push(ScriptToken {
                text: s,
                line: start_line,
            });
        } else if c == '{' || c == '}' {
            tokens.push(ScriptToken {
                text: c.to_string(),
                line,
            });
            i += 1;
        } else {
            let mut s = String::new();
            while i < chars.len()
                && !chars[i].is_whitespace()
                && chars[i] != '"'
                && chars[i] != '{'
                && chars[i] != '}'
                && !(chars[i] == '/' && matches!(chars.get(i + 1), Some('/' | '*')))
            {
                s.push(chars[i]);
                i += 1;
            }
            tokens.push(ScriptToken { text: s, line });
        }
    }
    tokens
}

/// One `.sounds` script entry (`soundScript_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct SoundScript {
    /// Script name as written.
    pub name: String,
    /// Channel keyword (`CHAN_AUTO` by default).
    pub channel: SoundChannel,
    /// `false` when the script is `global` (no attenuation).
    pub attenuate: bool,
    /// `streaming` flag.
    pub streaming: bool,
    /// `looping` flag.
    pub looping: bool,
    /// Random variants (`sound <file>` lines).
    pub sounds: Vec<String>,
}

/// Parses a `.sounds` file. Malformed scripts are skipped with a warning instead of aborting
/// like `CG_Error`.
#[must_use]
pub fn parse_sound_scripts(text: &str) -> Vec<SoundScript> {
    let tokens = tokenize_script(text);
    let mut scripts = Vec::new();
    let mut iter = tokens.into_iter().peekable();
    while let Some(name) = iter.next() {
        if name.text == "{" || name.text == "}" {
            tracing::warn!(line = name.line, "sound script: unexpected brace");
            continue;
        }
        if iter.peek().is_none_or(|t| t.text != "{") {
            tracing::warn!(script = %name.text, "sound script: expected '{{'");
            continue;
        }
        iter.next();
        let mut script = SoundScript {
            name: name.text,
            channel: SoundChannel::Auto,
            attenuate: true,
            streaming: false,
            looping: false,
            sounds: Vec::new(),
        };
        let mut closed = false;
        while let Some(tok) = iter.next() {
            let word = tok.text.to_ascii_lowercase();
            if word == "}" {
                closed = true;
                break;
            }
            if let Some(channel) = SoundChannel::from_script_keyword(&word) {
                script.channel = channel;
                continue;
            }
            match word.as_str() {
                "global" => script.attenuate = false,
                "streaming" => script.streaming = true,
                "looping" => script.looping = true,
                "sound" => {
                    if let Some(file) = iter.next() {
                        script.sounds.push(file.text);
                    }
                }
                _ => {} // `channel` and unknown keywords are ignored like the original
            }
        }
        if closed && !script.sounds.is_empty() {
            scripts.push(script);
        }
    }
    scripts
}

/// Whether `path` names a sound file rather than a script (has a file extension).
#[must_use]
pub fn has_sound_extension(path: &str) -> bool {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    file.contains('.')
}

/// Loaded sound scripts keyed by lowercase name.
#[derive(Resource, Debug, Default, Clone)]
pub struct SoundScripts {
    scripts: HashMap<String, SoundScript>,
}

impl SoundScripts {
    /// Adds scripts (later files override earlier names).
    pub fn extend(&mut self, scripts: impl IntoIterator<Item = SoundScript>) {
        for script in scripts {
            self.scripts
                .insert(script.name.to_ascii_lowercase(), script);
        }
    }

    /// Looks up a script by name (case-insensitive).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&SoundScript> {
        if let Some(script) = self.scripts.get(name) {
            return Some(script);
        }
        let trimmed = name.trim();
        if trimmed.len() != name.len()
            && let Some(script) = self.scripts.get(trimmed)
        {
            return Some(script);
        }
        if !trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
            return None;
        }
        self.scripts.get(&trimmed.to_ascii_lowercase())
    }

    /// Number of scripts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.scripts.len()
    }

    /// Whether no scripts are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scripts.is_empty()
    }

    /// Resolves a configstring / event sound name: names without an extension that match a
    /// script pick one of its variants (`CG_SoundPickOldestRandomSound`).
    #[must_use]
    pub fn resolve(&self, name: &str, random: u32) -> Option<(&SoundScript, &str)> {
        if has_sound_extension(name) {
            return None;
        }
        let script = self.get(name)?;
        let pick = random as usize % script.sounds.len();
        Some((script, script.sounds[pick].as_str()))
    }

    /// Loads `sound/scripts/filelist.txt` entries plus `<map>.sounds` (`CG_SoundLoadSoundFiles`).
    pub fn load_for_map(&mut self, vfs: &Vfs, map: &str) {
        const MAX_SOUND_SCRIPT_BYTES: usize = 2 * 1024 * 1024;
        const MAX_SOUND_SCRIPT_FILES: usize = 128;

        self.scripts.clear();
        let mut files: Vec<String> = vfs
            .read_string("sound/scripts/filelist.txt")
            .ok()
            .filter(|t| t.len() <= MAX_SOUND_SCRIPT_BYTES)
            .map(|t| tokenize_script(&t).into_iter().map(|t| t.text).collect())
            .unwrap_or_default();
        if !map.is_empty() {
            files.push(format!("{map}.sounds"));
        }
        let mut seen = std::collections::HashSet::new();
        for file in files {
            if seen.len() >= MAX_SOUND_SCRIPT_FILES {
                break;
            }
            if !seen.insert(file.to_ascii_lowercase()) {
                continue;
            }
            let path = format!("sound/scripts/{file}");
            match vfs.read_string(&path) {
                Ok(text) if text.len() <= MAX_SOUND_SCRIPT_BYTES => {
                    self.extend(parse_sound_scripts(&text));
                }
                Ok(_) => tracing::warn!(%path, "skipping oversized sound script"),
                Err(_) => tracing::debug!(%path, "script sound file not found"),
            }
        }
        tracing::info!(map, scripts = self.len(), "sound scripts loaded");
    }
}

/// Tiny xorshift generator for variant selection (`rand()` / `crandom()`).
#[derive(Resource, Debug, Clone)]
pub struct AudioRng(pub u64);

impl Default for AudioRng {
    fn default() -> Self {
        Self(0x9E37_79B9_7F4A_7C15)
    }
}

impl AudioRng {
    /// Next pseudo-random `u32`.
    pub fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }

    /// `crandom()`: uniform in `-1.0..=1.0`.
    pub fn crandom(&mut self) -> f32 {
        (self.next_u32() as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
// news reel
news_oasis
{
	sound sound/vo/oasis/news_oasis.wav
	voice
	streaming
}

/* commander */
axis_hq_compost_construct
{
	sound sound/vo/general/axis/hq_cpcon_a.wav
	sound "sound/vo/general/axis/hq_cpcon_b.wav"
	channel announcer global looping
}
broken { voice }
"#;

    #[test]
    fn parses_sounds_scripts() {
        let scripts = parse_sound_scripts(SAMPLE);
        assert_eq!(scripts.len(), 2, "empty script is dropped");
        let news = &scripts[0];
        assert_eq!(news.name, "news_oasis");
        assert_eq!(news.channel, SoundChannel::Voice);
        assert!(news.streaming && news.attenuate && !news.looping);
        let hq = &scripts[1];
        assert_eq!(hq.sounds.len(), 2);
        assert_eq!(hq.channel, SoundChannel::Announcer);
        assert!(!hq.attenuate && hq.looping);

        let mut table = SoundScripts::default();
        table.extend(scripts);
        // Configstring sound without an extension resolves through the script.
        let (script, file) = table.resolve("AXIS_HQ_COMPOST_CONSTRUCT", 3).unwrap();
        assert_eq!(script.name, "axis_hq_compost_construct");
        assert_eq!(file, "sound/vo/general/axis/hq_cpcon_b.wav");
        assert!(table.resolve("sound/weapons/mp40.wav", 0).is_none());
        assert!(table.resolve("unknown_script", 0).is_none());
    }

    #[test]
    fn tokenizer_tracks_lines_and_quotes() {
        let toks = tokenize_script("a \"b c\"{\n// x\n d/*\n*/e}");
        let texts: Vec<_> = toks.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["a", "b c", "{", "d", "e", "}"]);
        assert_eq!(toks[3].line, 3);
        assert_eq!(toks[4].line, 4);
        assert!(has_sound_extension("sound/a.wav"));
        assert!(!has_sound_extension("sound.dir/news_oasis"));
    }
}
