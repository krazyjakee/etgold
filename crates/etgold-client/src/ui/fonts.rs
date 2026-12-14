//! UI fonts: a bundled SIL-OFL Unicode font for `bevy_ui` and egui, plus runtime
//! use of the stock W:ET `fonts/*.dat` glyph atlases from the user's VFS for HUD readouts.
//!
//! W:ET's own fonts (Arial Black / Courier Bold atlases) are proprietary and only cover
//! Latin-1, so they are never bundled: when the user's `pak0.pk3` provides them the HUD
//! numerics are drawn with them (authentic look), and everything else — or everything, when
//! no game data is mounted — uses the bundled Noto Sans Bold / Noto Sans Mono Bold faces
//! (`assets/fonts/`, SIL Open Font License 1.1, see `assets/fonts/OFL.txt`).
//!
//! ET:Legacy custom TrueType fonts: `cg_customFont1` replaces the HUD font (all
//! `bevy_ui` HUD text, taking precedence over the stock glyph atlas) and `cg_customFont2`
//! the menu / console font (egui). Values are VFS paths (`fonts/myfont.ttf`, extension
//! optional) or files under `fs_homepath/<fs_game>` / absolute paths.

use bevy::prelude::*;
use bevy::text::FontSource;
use bevy_egui::{EguiContexts, EguiPrimaryContextPass, egui};
use etgold_cvar::{CvarFlags, EtColor, parse_color_spans};

use crate::render::MapVfsResource;
use crate::ui::hud::HudFontPx;
use crate::ui::state::CvarStore;

/// Bundled proportional UI/HUD face (Noto Sans Bold, SIL OFL 1.1).
pub const BUNDLED_SANS_BOLD: &[u8] = include_bytes!("../../assets/fonts/NotoSans-Bold.ttf");
/// Bundled monospace console face (Noto Sans Mono Bold, SIL OFL 1.1).
pub const BUNDLED_MONO_BOLD: &[u8] = include_bytes!("../../assets/fonts/NotoSansMono-Bold.ttf");

/// egui font-data key of the bundled proportional face.
pub const EGUI_SANS: &str = "etgold-noto-sans-bold";
/// egui font-data key of the bundled monospace face.
pub const EGUI_MONO: &str = "etgold-noto-sans-mono-bold";

/// Stock W:ET HUD glyph font (`limboFont1`, Arial Black 27pt atlas).
pub const ET_HUD_FONT_DAT: &str = "fonts/ariblk_27.dat";
/// Stock W:ET small HUD glyph font (`limboFont1_lo`, Arial Black 16pt atlas).
pub const ET_HUD_SMALL_FONT_DAT: &str = "fonts/ariblk_16.dat";
/// Stock W:ET menu / title glyph font (`limboFont2`, Courier Bold 30pt atlas).
pub const ET_MENU_FONT_DAT: &str = "fonts/courbd_30.dat";
/// Stock W:ET compact menu glyph font (Courier Bold 21pt atlas).
pub const ET_MENU_SMALL_FONT_DAT: &str = "fonts/courbd_21.dat";

/// Builds egui [`egui::FontDefinitions`] with the bundled faces first; egui's own default fonts
/// stay as fallbacks for symbols (`★ ✓ ✖`) and emoji.
#[must_use]
pub fn et_egui_font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    // Drop unused built-in text fonts so Frame-1 egui font parsing & glyph atlas upload only
    // processes our bundled Noto Sans/Mono faces (plus emoji/symbol fallbacks).
    fonts.font_data.remove("Ubuntu-Light");
    fonts.font_data.remove("Hack");
    fonts.font_data.insert(
        EGUI_SANS.to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(BUNDLED_SANS_BOLD)),
    );
    fonts.font_data.insert(
        EGUI_MONO.to_owned(),
        std::sync::Arc::new(egui::FontData::from_static(BUNDLED_MONO_BOLD)),
    );

    let proportional = fonts
        .families
        .entry(egui::FontFamily::Proportional)
        .or_default();
    proportional.retain(|name| {
        name != EGUI_SANS && name != EGUI_MONO && name != "Ubuntu-Light" && name != "Hack"
    });
    // Mono second: it carries the shapes / arrows (`■ ● ▲ ▼ ←`) Noto Sans lacks.
    proportional.insert(0, EGUI_MONO.to_owned());
    proportional.insert(0, EGUI_SANS.to_owned());

    let monospace = fonts
        .families
        .entry(egui::FontFamily::Monospace)
        .or_default();
    monospace.retain(|name| {
        name != EGUI_SANS && name != EGUI_MONO && name != "Ubuntu-Light" && name != "Hack"
    });
    monospace.insert(0, EGUI_SANS.to_owned());
    monospace.insert(0, EGUI_MONO.to_owned());
    fonts
}

/// Installs the bundled W:ET-styled fonts into an egui context.
pub fn install_egui_fonts(ctx: &egui::Context) {
    ctx.set_fonts(et_egui_font_definitions());
}

/// Replaces Bevy's default font asset (ASCII-only `FiraMono` subset) with the bundled Noto Sans
/// Bold so every `TextFont::default()` in the HUD renders `° • — › ·` and European names.
///
/// Must run before the first `PostUpdate` (font collection registration), i.e. in `Startup`.
pub fn install_bevy_default_font_system(fonts: Option<ResMut<Assets<Font>>>) {
    let Some(mut fonts) = fonts else {
        return;
    };
    if let Err(err) = fonts.insert(
        AssetId::<Font>::default(),
        Font::from_bytes(BUNDLED_SANS_BOLD.to_vec()),
    ) {
        warn!("UI: failed to install bundled default font: {err:?}");
    }
}

/// Number of glyph records in a Q3 `fontInfo_t`.
pub const ET_FONT_GLYPHS: usize = 256;
/// Size of one serialized `glyphInfo_t` (7 ints, 4 floats, handle, `char[32]`).
pub const ET_GLYPH_RECORD_LEN: usize = 80;
/// Size of a serialized `fontInfo_t` (`.dat` file): glyphs + `glyphScale` + `char name[64]`.
pub const ET_FONT_DAT_LEN: usize = ET_FONT_GLYPHS * ET_GLYPH_RECORD_LEN + 4 + 64;

/// One glyph of a Q3 / W:ET font atlas (`glyphInfo_t`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EtGlyph {
    /// Glyph height in atlas pixels.
    pub height: i32,
    /// Distance from the baseline to the glyph top.
    pub top: i32,
    /// Distance from the baseline to the glyph bottom.
    pub bottom: i32,
    /// Horizontal advance (unscaled).
    pub x_skip: i32,
    /// Quad width in atlas pixels.
    pub image_width: i32,
    /// Quad height in atlas pixels.
    pub image_height: i32,
    /// Normalized atlas UV rectangle `[s, t, s2, t2]`.
    pub uv: [f32; 4],
    /// Atlas page image (e.g. `fonts/ariblk_0_27.tga`).
    pub page: String,
}

/// Parsed Q3 / W:ET `fonts/<name>_<size>.dat` glyph table (`fontInfo_t`).
#[derive(Debug, Clone, PartialEq)]
pub struct EtFontInfo {
    /// 256 Latin-1 glyphs.
    pub glyphs: Vec<EtGlyph>,
    /// `48 / pointSize` (scale applied on top of `textscale`).
    pub glyph_scale: f32,
    /// Font name (e.g. `ariblk`).
    pub name: String,
}

fn read_i32(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_f32(bytes: &[u8], at: usize) -> f32 {
    f32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_cstr(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).replace('\\', "/")
}

/// Maximum unique bitmap atlas pages accepted from a single Q3 `.dat` font file.
const MAX_ET_FONT_PAGES: usize = 8;

/// Maximum scalable custom font file size accepted by `cg_customFont1/2` (16 MiB).
const MAX_CUSTOM_FONT_BYTES: u64 = 16 * 1024 * 1024;

/// Parses a little-endian Q3 `fontInfo_t` dump (`R_RegisterFont` `.dat` file).
#[must_use]
pub fn parse_et_font_dat(bytes: &[u8]) -> Option<EtFontInfo> {
    if bytes.len() < ET_FONT_DAT_LEN {
        return None;
    }
    let clamp_metric = |v: i32| v.clamp(-4096, 4096);
    let clamp_uv = |v: f32| {
        if v.is_finite() {
            v.clamp(-4.0, 4.0)
        } else {
            0.0
        }
    };
    let glyphs = (0..ET_FONT_GLYPHS)
        .map(|i| {
            let o = i * ET_GLYPH_RECORD_LEN;
            EtGlyph {
                height: clamp_metric(read_i32(bytes, o)),
                top: clamp_metric(read_i32(bytes, o + 4)),
                bottom: clamp_metric(read_i32(bytes, o + 8)),
                x_skip: clamp_metric(read_i32(bytes, o + 16)),
                image_width: read_i32(bytes, o + 20).clamp(0, 4096),
                image_height: read_i32(bytes, o + 24).clamp(0, 4096),
                uv: [
                    clamp_uv(read_f32(bytes, o + 28)),
                    clamp_uv(read_f32(bytes, o + 32)),
                    clamp_uv(read_f32(bytes, o + 36)),
                    clamp_uv(read_f32(bytes, o + 40)),
                ],
                page: read_cstr(&bytes[o + 48..o + ET_GLYPH_RECORD_LEN]),
            }
        })
        .collect();
    let tail = ET_FONT_GLYPHS * ET_GLYPH_RECORD_LEN;
    let glyph_scale = read_f32(bytes, tail);
    let glyph_scale = if glyph_scale.is_finite() && glyph_scale > 0.0 && glyph_scale <= 64.0 {
        glyph_scale
    } else {
        1.0
    };
    Some(EtFontInfo {
        glyphs,
        glyph_scale,
        name: read_cstr(&bytes[tail + 4..tail + 68]),
    })
}

impl EtFontInfo {
    /// Unique atlas pages referenced by the glyphs, in first-use order (capped at
    /// [`MAX_ET_FONT_PAGES`] to prevent `.dat` font atlas OOM bombs).
    #[must_use]
    pub fn pages(&self) -> Vec<String> {
        let mut pages: Vec<String> = Vec::new();
        for glyph in &self.glyphs {
            if !glyph.page.is_empty() && !pages.iter().any(|p| p.eq_ignore_ascii_case(&glyph.page))
            {
                if pages.len() >= MAX_ET_FONT_PAGES {
                    break;
                }
                pages.push(glyph.page.clone());
            }
        }
        pages
    }

    /// Tallest glyph ascent (`top`) of the printable ASCII range, used as the line ascent.
    #[must_use]
    pub fn ascent(&self) -> i32 {
        self.glyphs[33..127]
            .iter()
            .map(|g| g.top)
            .max()
            .unwrap_or(0)
    }
}

/// One positioned glyph quad (virtual units, relative to the text box top-left).
#[derive(Debug, Clone, PartialEq)]
pub struct EtGlyphQuad {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
    /// Index into [`EtFontInfo::pages`].
    pub page: usize,
    /// Normalized atlas UV rectangle `[s, t, s2, t2]`.
    pub uv: [f32; 4],
    /// Quake `^x` span colour.
    pub color: EtColor,
}

/// Laid-out bitmap text line.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EtTextLayout {
    /// Glyph quads.
    pub quads: Vec<EtGlyphQuad>,
    /// Total advance width (virtual units).
    pub width: f32,
    /// Line height (scaled ascent, virtual units).
    pub height: f32,
}

fn et_glyph_index(font: &EtFontInfo, ch: char) -> usize {
    let code = u32::from(ch);
    if code < 256 {
        return code as usize;
    }
    // Map Windows-1252 characters decoded from 0x80..=0x9F back to their stock atlas slot,
    // falling back to a matching ASCII glyph when the atlas omits that slot.
    let (cp1252, ascii_fallback): (usize, u8) = match ch {
        '\u{20AC}' => (0x80, b'E'),
        '\u{201A}' => (0x82, b','),
        '\u{0192}' => (0x83, b'f'),
        '\u{201E}' => (0x84, b'"'),
        '\u{2026}' => (0x85, b'.'),
        '\u{2020}' => (0x86, b'+'),
        '\u{2021}' => (0x87, b'+'),
        '\u{02C6}' => (0x88, b'^'),
        '\u{2030}' => (0x89, b'%'),
        '\u{0160}' => (0x8A, b'S'),
        '\u{2039}' => (0x8B, b'<'),
        '\u{0152}' => (0x8C, b'O'),
        '\u{017D}' => (0x8E, b'Z'),
        '\u{2018}' => (0x91, b'\''),
        '\u{2019}' => (0x92, b'\''),
        '\u{201C}' => (0x93, b'"'),
        '\u{201D}' => (0x94, b'"'),
        '\u{2022}' => (0x95, b'*'),
        '\u{2013}' => (0x96, b'-'),
        '\u{2014}' => (0x97, b'-'),
        '\u{02DC}' => (0x98, b'~'),
        '\u{2122}' => (0x99, b'T'),
        '\u{0161}' => (0x9A, b's'),
        '\u{203A}' => (0x9B, b'>'),
        '\u{0153}' => (0x9C, b'o'),
        '\u{017E}' => (0x9E, b'z'),
        '\u{0178}' => (0x9F, b'Y'),
        _ => return usize::from(b'?'),
    };
    if font
        .glyphs
        .get(cp1252)
        .is_some_and(|g| g.image_width > 0 && g.image_height > 0)
    {
        cp1252
    } else {
        usize::from(ascii_fallback)
    }
}

/// Lays out `text` like Q3 `Text_Paint` / ET `CG_Text_Paint_Ext`: `useScale = textscale *
/// glyphScale`, each glyph drawn at `baseline - top * useScale` and advanced by
/// `xSkip * useScale`. Quake colour codes become per-glyph colours; non-Windows-1252 characters
/// fall back to `?`.
#[must_use]
pub fn layout_et_text(font: &EtFontInfo, text: &str, textscale: f32) -> EtTextLayout {
    let use_scale = textscale * font.glyph_scale;
    let baseline = font.ascent() as f32 * use_scale;
    let pages = font.pages();
    let mut layout = EtTextLayout {
        height: baseline,
        ..default()
    };
    let mut x = 0.0_f32;
    for span in parse_color_spans(text) {
        for ch in span.text.chars() {
            let code = et_glyph_index(font, ch);
            let Some(glyph) = font.glyphs.get(code) else {
                continue;
            };
            if glyph.image_width > 0
                && glyph.image_height > 0
                && let Some(page) = pages
                    .iter()
                    .position(|p| p.eq_ignore_ascii_case(&glyph.page))
            {
                layout.quads.push(EtGlyphQuad {
                    x,
                    y: baseline - glyph.top as f32 * use_scale,
                    w: glyph.image_width as f32 * use_scale,
                    h: glyph.image_height as f32 * use_scale,
                    page,
                    uv: glyph.uv,
                    color: span.color,
                });
            }
            x += glyph.x_skip as f32 * use_scale;
        }
    }
    layout.width = x;
    layout
}

/// A stock glyph font loaded from the VFS with its uploaded atlas pages.
#[derive(Debug, Clone)]
pub struct LoadedEtFont {
    /// Parsed glyph table.
    pub info: EtFontInfo,
    /// Atlas page images aligned with [`EtFontInfo::pages`] (`handle`, pixel size).
    pub pages: Vec<(Handle<Image>, UVec2)>,
}

/// egui font-data key of the `cg_customFont2` face.
pub const EGUI_CUSTOM: &str = "etgold-custom-font2";

/// `true` for TrueType / OpenType / collection data (`R_LoadScalableFont` accepts these).
#[must_use]
pub fn is_scalable_font(bytes: &[u8]) -> bool {
    bytes.get(..4).is_some_and(|magic| {
        [b"\x00\x01\x00\x00", b"OTTO", b"true", b"ttcf"]
            .iter()
            .any(|m| magic == m.as_slice())
    })
}

/// Check face 0 with both skrifa and the older parser used by epaint. They can disagree
/// on font collections with extended directories. Reject incompatible custom fonts here
/// so callers fall back to the bundled font before epaint can panic during installation.
#[must_use]
pub fn is_valid_scalable_font(bytes: &[u8]) -> bool {
    is_scalable_font(bytes)
        && skrifa::FontRef::from_index(bytes, 0).is_ok()
        && epaint_read_fonts::FontRef::from_index(bytes, 0).is_ok()
}

/// VFS lookups tried for a `cg_customFont*` value (`fonts/` prefix and `.ttf` / `.otf`
/// extensions added when missing).
#[must_use]
pub fn custom_font_candidates(value: &str) -> Vec<String> {
    let v = value.trim().replace('\\', "/");
    if v.is_empty() {
        return Vec::new();
    }
    let lower = v.to_ascii_lowercase();
    let has_ext = [".ttf", ".otf", ".ttc"].iter().any(|e| lower.ends_with(e));
    let mut bases = vec![v.clone()];
    if !lower.starts_with("fonts/") {
        bases.push(format!("fonts/{v}"));
    }
    let mut out = Vec::new();
    for base in bases {
        if has_ext {
            out.push(base);
        } else {
            out.push(format!("{base}.ttf"));
            out.push(format!("{base}.otf"));
            out.push(base);
        }
    }
    out
}

/// Loaded `cg_customFont1` / `cg_customFont2` faces.
#[derive(Resource, Debug, Default)]
pub struct CustomFonts {
    /// `cg_customFont1`: HUD font.
    pub hud: Option<Handle<Font>>,
    /// `cg_customFont2` bytes for egui (menus / console).
    pub ui: Option<std::sync::Arc<Vec<u8>>>,
    /// Bumped whenever [`Self::ui`] changes.
    pub ui_generation: u32,
}

/// W:ET glyph fonts found in the mounted VFS (`None` = use the bundled TTF).
#[derive(Resource, Debug, Default)]
pub struct EtVfsFonts {
    /// `fonts/ariblk_27.dat` HUD font (`limboFont1`, bold numerics / display).
    pub hud: Option<LoadedEtFont>,
    /// `fonts/ariblk_16.dat` small HUD font (`limboFont1_lo`, crisp small readouts).
    pub hud_small: Option<LoadedEtFont>,
    /// `fonts/courbd_30.dat` menu / header font (`limboFont2`).
    pub menu: Option<LoadedEtFont>,
    /// `fonts/courbd_21.dat` compact menu / briefing font.
    pub menu_small: Option<LoadedEtFont>,
}

impl EtVfsFonts {
    /// Picks the crispest loaded stock HUD bitmap atlas for `virtual_px` (using `ariblk_16`
    /// for compact readouts `<= 14px` to avoid over-downscaling `ariblk_27`).
    #[must_use]
    pub fn best_hud_for_px(&self, virtual_px: f32) -> Option<&LoadedEtFont> {
        if virtual_px <= 14.0 {
            self.hud_small.as_ref().or(self.hud.as_ref())
        } else {
            self.hud.as_ref().or(self.hud_small.as_ref())
        }
    }
}

fn read_bounded_font_file(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_CUSTOM_FONT_BYTES {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let cap = usize::try_from(meta.len().min(64 * 1024)).unwrap_or(0);
    let mut buf = Vec::with_capacity(cap);
    file.take(MAX_CUSTOM_FONT_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if (buf.len() as u64) > MAX_CUSTOM_FONT_BYTES {
        return None;
    }
    Some(buf)
}

fn read_custom_font(
    value: &str,
    vfs: Option<&MapVfsResource>,
    cvars: &etgold_cvar::CvarRegistry,
    base_only: bool,
) -> Option<Vec<u8>> {
    let candidates = custom_font_candidates(value);
    let from_vfs = vfs.and_then(|v| {
        candidates.iter().find_map(|c| {
            let bytes = if base_only {
                v.vfs.read_base_bytes(c).ok()?
            } else {
                v.vfs.read_bytes(c).ok()?
            };
            ((bytes.len() as u64) <= MAX_CUSTOM_FONT_BYTES).then_some(bytes)
        })
    });
    let from_fs = || {
        let home = if base_only {
            crate::cmd::home_base_dir(cvars)
        } else {
            crate::cmd::home_game_dir(cvars)
        }?;
        candidates.iter().find_map(|c| {
            // The player may name a font file anywhere by absolute path (the cvar is `PROTECTED`,
            // so servers cannot force it); relative names stay inside `fs_homepath/<game>/`
            // without `..` traversal. Either way only bounded regular files are read (no FIFOs
            // or devices).
            let p = std::path::Path::new(c);
            if p.is_absolute() {
                return read_bounded_font_file(p);
            }
            etgold_vfs::normalize_vfs_path(c).ok()?;
            let rel = c.replace('\\', "/");
            read_bounded_font_file(&home.join(rel))
        })
    };
    let font = from_vfs.or_else(from_fs)?;
    if is_valid_scalable_font(&font) {
        Some(font)
    } else {
        warn!("UI: custom font \"{value}\" failed to parse; using the default font");
        None
    }
}

/// (Re)loads `cg_customFont1/2` when the cvars or the mounted VFS change.
fn load_custom_fonts_system(
    cvars: Res<CvarStore>,
    vfs: Option<Res<MapVfsResource>>,
    fonts: Option<ResMut<Assets<Font>>>,
    mut custom: ResMut<CustomFonts>,
    mut last: Local<Option<(String, String, Option<usize>)>>,
) {
    let Some(mut fonts) = fonts else {
        return;
    };
    let vfs_ptr = vfs
        .as_ref()
        .map(|v| std::sync::Arc::as_ptr(&v.vfs) as usize);
    if let Some((_, _, last_vfs)) = last.as_ref()
        && !cvars.is_changed()
        && *last_vfs == vfs_ptr
    {
        return;
    }
    let key = (
        cvars
            .0
            .get_str("cg_customFont1")
            .unwrap_or("")
            .trim()
            .to_owned(),
        cvars
            .0
            .get_str("cg_customFont2")
            .unwrap_or("")
            .trim()
            .to_owned(),
        vfs_ptr,
    );
    if last.as_ref() == Some(&key) {
        return;
    }
    let previous = last.replace(key.clone());
    let vfs = vfs.as_deref();
    if previous
        .as_ref()
        .is_none_or(|p| p.0 != key.0 || p.2 != key.2)
    {
        let hud = (!key.0.is_empty())
            .then(|| read_custom_font(&key.0, vfs, &cvars.0, false))
            .flatten()
            .map(|bytes| fonts.add(Font::from_bytes(bytes)));
        if !key.0.is_empty() && hud.is_none() {
            warn!(
                "UI: cg_customFont1 \"{}\" is not a readable TrueType font",
                key.0
            );
        }
        custom.hud = hud;
    }
    if previous
        .as_ref()
        .is_none_or(|p| p.1 != key.1 || p.2 != key.2)
    {
        let ui = (!key.1.is_empty())
            .then(|| read_custom_font(&key.1, vfs, &cvars.0, true))
            .flatten()
            .map(std::sync::Arc::new);
        if !key.1.is_empty() && ui.is_none() {
            warn!(
                "UI: cg_customFont2 \"{}\" is not a readable TrueType font",
                key.1
            );
        }
        if ui.is_some() || custom.ui.is_some() {
            custom.ui = ui;
            custom.ui_generation = custom.ui_generation.wrapping_add(1);
        }
    }
}

/// Applies the `cg_customFont1` face to every HUD text (new ones as they spawn).
fn apply_custom_hud_font_system(
    custom: Res<CustomFonts>,
    mut texts: Query<(Ref<HudFontPx>, &mut TextFont)>,
) {
    let source = custom
        .hud
        .clone()
        .map_or_else(FontSource::default, FontSource::Handle);
    let all = custom.is_changed();
    for (px, mut font) in &mut texts {
        if (all || px.is_added()) && font.font != source {
            font.font = source.clone();
        }
    }
}

/// Installs / removes the `cg_customFont2` face in egui (after the startup font install).
fn apply_custom_egui_font_system(
    mut contexts: EguiContexts,
    custom: Res<CustomFonts>,
    mut applied: Local<Option<u32>>,
    mut frames: Local<u32>,
) {
    *frames = frames.saturating_add(1);
    if *frames < 3 || *applied == Some(custom.ui_generation) {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let mut defs = et_egui_font_definitions();
    if let Some(bytes) = &custom.ui {
        defs.font_data.insert(
            EGUI_CUSTOM.to_owned(),
            std::sync::Arc::new(egui::FontData::from_owned(bytes.as_ref().clone())),
        );
        if let Some(family) = defs.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, EGUI_CUSTOM.to_owned());
        }
    }
    if custom.ui.is_some() || applied.is_some() {
        ctx.set_fonts(defs);
    }
    *applied = Some(custom.ui_generation);
}

/// `cg_customFont1` / `cg_customFont2` TrueType fonts.
pub struct CustomFontPlugin;

impl Plugin for CustomFontPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut cvars) = app.world_mut().get_resource_mut::<CvarStore>() {
            let _ = cvars.0.register(
                "cg_customFont1",
                "",
                CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
            );
            let _ = cvars.0.register(
                "cg_customFont2",
                "",
                CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
            );
        }
        app.init_resource::<CustomFonts>()
            .add_systems(
                Update,
                (load_custom_fonts_system, apply_custom_hud_font_system)
                    .chain()
                    .before(crate::ui::hud::layout_hud_system),
            )
            .add_systems(EguiPrimaryContextPass, apply_custom_egui_font_system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_font_lookup_and_magic() {
        assert_eq!(
            custom_font_candidates("Roboto"),
            vec![
                "Roboto.ttf",
                "Roboto.otf",
                "Roboto",
                "fonts/Roboto.ttf",
                "fonts/Roboto.otf",
                "fonts/Roboto"
            ]
        );
        assert_eq!(custom_font_candidates("fonts/a.TTF"), vec!["fonts/a.TTF"]);
        assert!(custom_font_candidates("  ").is_empty());
        assert!(is_scalable_font(BUNDLED_SANS_BOLD));
        assert!(is_scalable_font(b"OTTO...."));
        assert!(!is_scalable_font(b"\x89PNG"));
        assert!(is_valid_scalable_font(BUNDLED_SANS_BOLD));
        // Correct magic but truncated / garbage tables must be rejected, not handed to epaint.
        assert!(!is_valid_scalable_font(b"\x00\x01\x00\x00garbage"));
        assert!(!is_valid_scalable_font(b"OTTO...."));
    }

    #[test]
    fn reject_collection_without_a_legacy_face() {
        // TTC 1.1 with an empty legacy list and one extended entry pointing to byte 20.
        let mut bytes = b"ttcf\x00\x01\x00\x01".to_vec();
        bytes.extend_from_slice(&0_u32.to_be_bytes());
        bytes.extend_from_slice(&1_u32.to_be_bytes());
        bytes.extend_from_slice(&20_u32.to_be_bytes());
        bytes.extend_from_slice(b"OTTO");
        bytes.extend_from_slice(&[0; 8]);

        assert!(skrifa::FontRef::from_index(&bytes, 0).is_ok());
        assert!(!is_valid_scalable_font(&bytes));
    }

    fn synthetic_font() -> Vec<u8> {
        let mut bytes = vec![0_u8; ET_FONT_DAT_LEN];
        let mut put_glyph = |code: usize, top: i32, w: i32, h: i32, skip: i32, page: &str| {
            let o = code * ET_GLYPH_RECORD_LEN;
            bytes[o..o + 4].copy_from_slice(&h.to_le_bytes());
            bytes[o + 4..o + 8].copy_from_slice(&top.to_le_bytes());
            bytes[o + 16..o + 20].copy_from_slice(&skip.to_le_bytes());
            bytes[o + 20..o + 24].copy_from_slice(&w.to_le_bytes());
            bytes[o + 24..o + 28].copy_from_slice(&h.to_le_bytes());
            bytes[o + 28..o + 32].copy_from_slice(&0.25_f32.to_le_bytes());
            bytes[o + 36..o + 40].copy_from_slice(&0.5_f32.to_le_bytes());
            bytes[o + 48..o + 48 + page.len()].copy_from_slice(page.as_bytes());
        };
        put_glyph(usize::from(b'A'), 20, 24, 20, 22, "fonts/test_0_27.tga");
        put_glyph(usize::from(b'1'), 18, 12, 18, 14, "fonts/test_1_27.tga");
        put_glyph(usize::from(b' '), 1, 0, 0, 10, "fonts/test_0_27.tga");
        put_glyph(usize::from(b'?'), 19, 14, 19, 16, "fonts/test_0_27.tga");
        let tail = ET_FONT_GLYPHS * ET_GLYPH_RECORD_LEN;
        bytes[tail..tail + 4].copy_from_slice(&(48.0_f32 / 27.0).to_le_bytes());
        bytes[tail + 4..tail + 8].copy_from_slice(b"test");
        bytes
    }

    #[test]
    fn parses_fontinfo_dat_layout() {
        let font = parse_et_font_dat(&synthetic_font()).expect("valid dat");
        assert_eq!(font.glyphs.len(), 256);
        assert_eq!(font.name, "test");
        assert!((font.glyph_scale - 48.0 / 27.0).abs() < 1e-6);
        let a = &font.glyphs[usize::from(b'A')];
        assert_eq!(
            (a.top, a.image_width, a.image_height, a.x_skip),
            (20, 24, 20, 22)
        );
        assert_eq!(a.uv, [0.25, 0.0, 0.5, 0.0]);
        assert_eq!(
            font.pages(),
            vec!["fonts/test_0_27.tga", "fonts/test_1_27.tga"]
        );
        assert_eq!(font.ascent(), 20);
        assert!(parse_et_font_dat(&[0_u8; 100]).is_none());
    }

    #[test]
    fn layout_follows_text_paint_metrics() {
        let font = parse_et_font_dat(&synthetic_font()).unwrap();
        let s = 0.25 * 48.0 / 27.0;
        let layout = layout_et_text(&font, "^1A 1", 0.25);
        // Space advances but emits no quad.
        assert_eq!(layout.quads.len(), 2);
        assert!((layout.width - (22.0 + 10.0 + 14.0) * s).abs() < 1e-4);
        assert!((layout.height - 20.0 * s).abs() < 1e-4);
        let a = &layout.quads[0];
        assert_eq!(a.color, EtColor::RED);
        assert!((a.y - 0.0).abs() < 1e-4);
        assert!((a.w - 24.0 * s).abs() < 1e-4);
        let one = &layout.quads[1];
        assert_eq!(one.page, 1);
        assert!((one.x - 32.0 * s).abs() < 1e-4);
        assert!((one.y - 2.0 * s).abs() < 1e-4);
    }

    #[test]
    fn non_latin1_falls_back_to_question_mark() {
        let font = parse_et_font_dat(&synthetic_font()).unwrap();
        let layout = layout_et_text(&font, "Ж", 0.25);
        assert_eq!(layout.quads.len(), 1);
        assert!((layout.quads[0].w - 14.0 * 0.25 * 48.0 / 27.0).abs() < 1e-4);
    }

    #[test]
    fn egui_definitions_prefer_bundled_faces() {
        let defs = et_egui_font_definitions();
        assert_eq!(defs.families[&egui::FontFamily::Proportional][0], EGUI_SANS);
        assert_eq!(defs.families[&egui::FontFamily::Monospace][0], EGUI_MONO);
        // egui's built-in fonts remain as symbol / emoji fallbacks.
        assert!(defs.families[&egui::FontFamily::Proportional].len() > 2);
        assert!(defs.font_data.contains_key(EGUI_SANS));
    }

    #[test]
    fn bundled_fonts_are_truetype() {
        for data in [BUNDLED_SANS_BOLD, BUNDLED_MONO_BOLD] {
            assert!(data.len() > 100_000);
            assert_eq!(&data[..4], &[0x00, 0x01, 0x00, 0x00]);
        }
    }
}
