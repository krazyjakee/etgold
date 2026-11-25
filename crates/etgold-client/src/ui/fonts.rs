//! UI fonts (Issue #44): a bundled SIL-OFL Unicode font for `bevy_ui` and egui, plus runtime
//! use of the stock W:ET `fonts/*.dat` glyph atlases from the user's VFS for HUD readouts.
//!
//! W:ET's own fonts (Arial Black / Courier Bold atlases) are proprietary and only cover
//! Latin-1, so they are never bundled: when the user's `pak0.pk3` provides them the HUD
//! numerics are drawn with them (authentic look), and everything else — or everything, when
//! no game data is mounted — uses the bundled Noto Sans Bold / Noto Sans Mono Bold faces
//! (`assets/fonts/`, SIL Open Font License 1.1, see `assets/fonts/OFL.txt`).

use bevy::prelude::*;
use bevy_egui::egui;
use etgold_cvar::{EtColor, parse_color_spans};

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

/// Builds egui [`egui::FontDefinitions`] with the bundled faces first; egui's own default fonts
/// stay as fallbacks for symbols (`★ ✓ ✖`) and emoji.
#[must_use]
pub fn et_egui_font_definitions() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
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
    proportional.retain(|name| name != EGUI_SANS && name != EGUI_MONO);
    // Mono second: it carries the shapes / arrows (`■ ● ▲ ▼ ←`) Noto Sans lacks.
    proportional.insert(0, EGUI_MONO.to_owned());
    proportional.insert(0, EGUI_SANS.to_owned());

    let monospace = fonts.families.entry(egui::FontFamily::Monospace).or_default();
    monospace.retain(|name| name != EGUI_SANS && name != EGUI_MONO);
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

/// Parses a little-endian Q3 `fontInfo_t` dump (`R_RegisterFont` `.dat` file).
#[must_use]
pub fn parse_et_font_dat(bytes: &[u8]) -> Option<EtFontInfo> {
    if bytes.len() < ET_FONT_DAT_LEN {
        return None;
    }
    let glyphs = (0..ET_FONT_GLYPHS)
        .map(|i| {
            let o = i * ET_GLYPH_RECORD_LEN;
            EtGlyph {
                height: read_i32(bytes, o),
                top: read_i32(bytes, o + 4),
                bottom: read_i32(bytes, o + 8),
                x_skip: read_i32(bytes, o + 16),
                image_width: read_i32(bytes, o + 20),
                image_height: read_i32(bytes, o + 24),
                uv: [
                    read_f32(bytes, o + 28),
                    read_f32(bytes, o + 32),
                    read_f32(bytes, o + 36),
                    read_f32(bytes, o + 40),
                ],
                page: read_cstr(&bytes[o + 48..o + ET_GLYPH_RECORD_LEN]),
            }
        })
        .collect();
    let tail = ET_FONT_GLYPHS * ET_GLYPH_RECORD_LEN;
    let glyph_scale = read_f32(bytes, tail);
    let glyph_scale = if glyph_scale.is_finite() && glyph_scale > 0.0 {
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
    /// Unique atlas pages referenced by the glyphs, in first-use order.
    #[must_use]
    pub fn pages(&self) -> Vec<String> {
        let mut pages: Vec<String> = Vec::new();
        for glyph in &self.glyphs {
            if !glyph.page.is_empty() && !pages.iter().any(|p| p.eq_ignore_ascii_case(&glyph.page))
            {
                pages.push(glyph.page.clone());
            }
        }
        pages
    }

    /// Tallest glyph ascent (`top`) of the printable ASCII range, used as the line ascent.
    #[must_use]
    pub fn ascent(&self) -> i32 {
        self.glyphs[33..127].iter().map(|g| g.top).max().unwrap_or(0)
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

/// Lays out `text` like Q3 `Text_Paint` / ET `CG_Text_Paint_Ext`: `useScale = textscale *
/// glyphScale`, each glyph drawn at `baseline - top * useScale` and advanced by
/// `xSkip * useScale`. Quake colour codes become per-glyph colours; non-Latin-1 characters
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
            let code = u32::from(ch);
            let code = if code < 256 { code as usize } else { usize::from(b'?') };
            let Some(glyph) = font.glyphs.get(code) else {
                continue;
            };
            if glyph.image_width > 0
                && glyph.image_height > 0
                && let Some(page) = pages.iter().position(|p| p.eq_ignore_ascii_case(&glyph.page))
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

/// W:ET glyph fonts found in the mounted VFS (`None` = use the bundled TTF).
#[derive(Resource, Debug, Default)]
pub struct EtVfsFonts {
    /// `fonts/ariblk_27.dat` HUD font.
    pub hud: Option<LoadedEtFont>,
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!((a.top, a.image_width, a.image_height, a.x_skip), (20, 24, 20, 22));
        assert_eq!(a.uv, [0.25, 0.0, 0.5, 0.0]);
        assert_eq!(font.pages(), vec!["fonts/test_0_27.tga", "fonts/test_1_27.tga"]);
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
