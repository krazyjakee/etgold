//! Wolfenstein: Enemy Territory / Quake color code parser (`^0`–`^9`, `^a`–`^z`, `^A`–`^Z`, `^^`).

use serde::{Deserialize, Serialize};

/// Canonical Wolfenstein: Enemy Territory RGB color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EtColor {
    /// Red channel (`0..=255`).
    pub r: u8,
    /// Green channel (`0..=255`).
    pub g: u8,
    /// Blue channel (`0..=255`).
    pub b: u8,
}

impl EtColor {
    /// `^0` — Black `(0, 0, 0)`.
    pub const BLACK: Self = Self::new(0, 0, 0);
    /// `^1` — Red `(255, 0, 0)`.
    pub const RED: Self = Self::new(255, 0, 0);
    /// `^2` — Green `(0, 255, 0)`.
    pub const GREEN: Self = Self::new(0, 255, 0);
    /// `^3` — Yellow `(255, 255, 0)`.
    pub const YELLOW: Self = Self::new(255, 255, 0);
    /// `^4` — Blue `(0, 0, 255)`.
    pub const BLUE: Self = Self::new(0, 0, 255);
    /// `^5` — Cyan `(0, 255, 255)`.
    pub const CYAN: Self = Self::new(0, 255, 255);
    /// `^6` — Magenta `(255, 0, 255)`.
    pub const MAGENTA: Self = Self::new(255, 0, 255);
    /// `^7` — White `(255, 255, 255)`.
    pub const WHITE: Self = Self::new(255, 255, 255);
    /// `^8` — Orange `(255, 128, 0)`.
    pub const ORANGE: Self = Self::new(255, 128, 0);
    /// `^9` — Medium Grey `(128, 128, 128)`.
    pub const GREY: Self = Self::new(128, 128, 128);

    /// Constructs a new RGB color.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Looks up a color by its 5-bit W:ET palette index (`0..32`, masked with `& 31`).
    #[must_use]
    pub const fn from_index(index: u8) -> Self {
        ET_COLOR_TABLE[(index & 31) as usize]
    }

    /// Maps the character following `^` to its canonical W:ET / ET:Legacy color.
    ///
    /// Matches W:ET / ET:Legacy `Q_IsColorString`: any printable ASCII graphic
    /// character other than `^` (which escapes a literal caret via `^^`) is a
    /// valid color code. `^*` (`COLOR_NULL` in ET:Legacy) resets to the default
    /// foreground color ([`Self::WHITE`]); all other printable ASCII graphic
    /// characters use `((c - '0') & 31)` into [`ET_COLOR_TABLE`]. Returns `None`
    /// for `^`, whitespace, control characters, and non-ASCII characters.
    #[must_use]
    pub const fn from_code(code: char) -> Option<Self> {
        if !code.is_ascii_graphic() || code == '^' {
            return None;
        }
        if code == '*' {
            return Some(Self::WHITE);
        }
        let idx = (code as u8).wrapping_sub(b'0') & 31;
        Some(ET_COLOR_TABLE[idx as usize])
    }

    /// Converts this color to normalized floating-point RGB in `0.0..=1.0`.
    #[must_use]
    pub fn to_rgb_f32(self) -> [f32; 3] {
        [
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
        ]
    }

    /// Converts this color to normalized floating-point RGBA with the given alpha.
    #[must_use]
    pub fn to_rgba_f32(self, alpha: f32) -> [f32; 4] {
        let [r, g, b] = self.to_rgb_f32();
        [r, g, b, alpha]
    }
}

impl Default for EtColor {
    fn default() -> Self {
        Self::WHITE
    }
}

/// Canonical 32-entry Wolfenstein: Enemy Territory color palette (`g_color_table` in `q_math.c`).
pub const ET_COLOR_TABLE: [EtColor; 32] = [
    EtColor::new(0, 0, 0),       // 0:  ^0 / ^p / ^P - Black
    EtColor::new(255, 0, 0),     // 1:  ^1 / ^q / ^Q - Red
    EtColor::new(0, 255, 0),     // 2:  ^2 / ^r / ^R - Green
    EtColor::new(255, 255, 0),   // 3:  ^3 / ^s / ^S - Yellow
    EtColor::new(0, 0, 255),     // 4:  ^4 / ^t / ^T - Blue
    EtColor::new(0, 255, 255),   // 5:  ^5 / ^u / ^U - Cyan
    EtColor::new(255, 0, 255),   // 6:  ^6 / ^v / ^V - Magenta
    EtColor::new(255, 255, 255), // 7:  ^7 / ^w / ^W - White
    EtColor::new(255, 128, 0),   // 8:  ^8 / ^x / ^X - Orange
    EtColor::new(128, 128, 128), // 9:  ^9 / ^y / ^Y - Medium Grey
    EtColor::new(191, 191, 191), // 10: ^: / ^z / ^Z - Light Grey
    EtColor::new(191, 191, 191), // 11: ^;           - Light Grey
    EtColor::new(0, 128, 0),     // 12: ^<           - Dark Green
    EtColor::new(128, 128, 0),   // 13: ^=           - Dark Yellow
    EtColor::new(0, 0, 128),     // 14: ^>           - Dark Blue
    EtColor::new(128, 0, 0),     // 15: ^?           - Dark Red
    EtColor::new(128, 64, 0),    // 16: ^@           - Brown
    EtColor::new(255, 153, 26),  // 17: ^a / ^A      - Orange-Gold
    EtColor::new(0, 128, 128),   // 18: ^b / ^B      - Turquoise
    EtColor::new(128, 0, 128),   // 19: ^c / ^C      - Dark Purple
    EtColor::new(0, 128, 255),   // 20: ^d / ^D      - Azure Blue
    EtColor::new(128, 0, 255),   // 21: ^e / ^E      - Violet
    EtColor::new(51, 153, 204),  // 22: ^f / ^F      - Sky Blue
    EtColor::new(204, 255, 204), // 23: ^g / ^G      - Mint Green
    EtColor::new(0, 102, 51),    // 24: ^h / ^H      - Forest Green
    EtColor::new(255, 0, 51),    // 25: ^i / ^I      - Coral / Crimson
    EtColor::new(179, 26, 26),   // 26: ^j / ^J      - Maroon
    EtColor::new(153, 51, 0),    // 27: ^k / ^K      - Rust / Ochre
    EtColor::new(204, 153, 51),  // 28: ^l / ^L      - Tan / Sand
    EtColor::new(153, 153, 51),  // 29: ^m / ^M      - Olive Drab
    EtColor::new(255, 255, 191), // 30: ^n / ^N      - Cream
    EtColor::new(255, 255, 128), // 31: ^o / ^O      - Pale Yellow
];

/// A contiguous run of text sharing the same [`EtColor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColorSpan {
    /// Foreground color of this span.
    pub color: EtColor,
    /// Text content with color escape codes stripped and `^^` unescaped to `^`.
    pub text: String,
}

impl ColorSpan {
    /// Constructs a new `ColorSpan`.
    #[must_use]
    pub fn new(color: EtColor, text: impl Into<String>) -> Self {
        Self {
            color,
            text: text.into(),
        }
    }
}

/// Parses a Quake / W:ET color-coded string into colored text spans.
///
/// - Initial color defaults to [`EtColor::WHITE`].
/// - `^0`–`^9`, `^a`–`^z`, `^A`–`^Z` (and `^:`–`^@`) switch the active color.
/// - `^^` produces a literal `^` character in the current color.
/// - Adjacent text with the same resolved color is coalesced into one span.
/// - Empty spans are never emitted.
#[must_use]
pub fn parse_color_spans(input: &str) -> Vec<ColorSpan> {
    if input.is_empty() {
        return Vec::new();
    }
    if !input.contains('^') {
        return vec![ColorSpan {
            color: EtColor::WHITE,
            text: input.to_owned(),
        }];
    }

    let mut spans = Vec::new();
    let mut current_color = EtColor::WHITE;
    let mut current_text = String::new();
    let mut rest = input;

    while let Some(pos) = rest.find('^') {
        current_text.push_str(&rest[..pos]);
        let after_caret = &rest[pos + 1..];
        let mut chars = after_caret.chars();
        match chars.next() {
            Some('^') => {
                current_text.push('^');
                rest = chars.as_str();
            }
            Some(code) => {
                if let Some(new_color) = EtColor::from_code(code) {
                    rest = chars.as_str();
                    if new_color != current_color {
                        if !current_text.is_empty() {
                            spans.push(ColorSpan {
                                color: current_color,
                                text: std::mem::take(&mut current_text),
                            });
                        }
                        current_color = new_color;
                    }
                } else {
                    current_text.push('^');
                    rest = after_caret;
                }
            }
            None => {
                current_text.push('^');
                rest = after_caret;
            }
        }
    }
    current_text.push_str(rest);

    if !current_text.is_empty() {
        spans.push(ColorSpan {
            color: current_color,
            text: current_text,
        });
    }

    spans
}

/// Removes all Quake / W:ET color escape sequences from `input`, unescaping `^^` to `^`.
#[must_use]
pub fn strip_colors(input: &str) -> String {
    if !input.contains('^') {
        return input.to_owned();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(pos) = rest.find('^') {
        out.push_str(&rest[..pos]);
        let after_caret = &rest[pos + 1..];
        let mut chars = after_caret.chars();
        match chars.next() {
            Some('^') => {
                out.push('^');
                rest = chars.as_str();
            }
            Some(code) if EtColor::from_code(code).is_some() => {
                rest = chars.as_str();
            }
            _ => {
                out.push('^');
                rest = after_caret;
            }
        }
    }
    out.push_str(rest);

    out
}

/// `Q_ParseColor`: named colors (`OSP_Colortable`, US/UK grey spellings, and `gold`),
/// `0xRRGGBB[AA]` / `#RRGGBB[AA]` / bare 6- or 8-digit hex, and `r g b [a]` floats (`0..1`)
/// or integers (`0..255`).
#[must_use]
pub fn parse_et_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim();
    let named = match s.to_ascii_lowercase().as_str() {
        "white" => Some([1.0, 1.0, 1.0]),
        "red" => Some([1.0, 0.0, 0.0]),
        "green" => Some([0.0, 1.0, 0.0]),
        "blue" => Some([0.0, 0.0, 1.0]),
        "yellow" => Some([1.0, 1.0, 0.0]),
        "magenta" => Some([1.0, 0.0, 1.0]),
        "cyan" => Some([0.0, 1.0, 1.0]),
        "orange" => Some([1.0, 0.5, 0.0]),
        "mdred" => Some([0.5, 0.0, 0.0]),
        "mdgreen" => Some([0.0, 0.5, 0.0]),
        "dkgreen" => Some([0.0, 0.2, 0.0]),
        "mdcyan" => Some([0.0, 0.5, 0.5]),
        "mdyellow" => Some([0.5, 0.5, 0.0]),
        "mdorange" => Some([0.5, 0.25, 0.0]),
        "mdblue" => Some([0.0, 0.0, 0.5]),
        "ltgrey" | "ltgray" => Some([0.75, 0.75, 0.75]),
        "mdgrey" | "mdgray" => Some([0.5, 0.5, 0.5]),
        "dkgrey" | "dkgray" => Some([0.25, 0.25, 0.25]),
        "black" => Some([0.0, 0.0, 0.0]),
        "gold" => Some([0.847, 0.682, 0.282]),
        _ => None,
    };
    if let Some([r, g, b]) = named {
        return Some([r, g, b, 1.0]);
    }
    let hex = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .or_else(|| s.strip_prefix('#'))
        .unwrap_or(s);
    if (hex.len() == 6 || hex.len() == 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let byte =
            |i: usize| f32::from(u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0)) / 255.0;
        let a = if hex.len() == 8 { byte(6) } else { 1.0 };
        return Some([byte(0), byte(2), byte(4), a]);
    }
    let nums: Vec<f32> = s.split_whitespace().map_while(|t| t.parse().ok()).collect();
    if nums.len() >= 3 {
        let scale_255 =
            nums.iter().take(4).all(|v| v.fract() == 0.0) && nums.iter().take(4).any(|&v| v > 1.0);
        let norm = |v: f32| {
            let scaled = if scale_255 { v / 255.0 } else { v };
            scaled.clamp(0.0, 1.0)
        };
        let a = nums.get(3).map_or(1.0, |&v| norm(v));
        return Some([norm(nums[0]), norm(nums[1]), norm(nums[2]), a]);
    }
    None
}

/// [`parse_et_color`] quantized to `[u8; 4]` RGBA (`0..=255`).
#[must_use]
pub fn parse_et_color_rgba8(s: &str) -> Option<[u8; 4]> {
    parse_et_color(s).map(|c| c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_et_colors_and_case_insensitivity() {
        assert_eq!(EtColor::from_code('0'), Some(EtColor::BLACK));
        assert_eq!(EtColor::from_code('1'), Some(EtColor::RED));
        assert_eq!(EtColor::from_code('2'), Some(EtColor::GREEN));
        assert_eq!(EtColor::from_code('3'), Some(EtColor::YELLOW));
        assert_eq!(EtColor::from_code('4'), Some(EtColor::BLUE));
        assert_eq!(EtColor::from_code('5'), Some(EtColor::CYAN));
        assert_eq!(EtColor::from_code('6'), Some(EtColor::MAGENTA));
        assert_eq!(EtColor::from_code('7'), Some(EtColor::WHITE));
        assert_eq!(EtColor::from_code('8'), Some(EtColor::ORANGE));
        assert_eq!(EtColor::from_code('9'), Some(EtColor::GREY));

        // Lowercase and uppercase letters must map identically for all a..=z.
        for lower in 'a'..='z' {
            let upper = lower.to_ascii_uppercase();
            let c_lower = EtColor::from_code(lower);
            let c_upper = EtColor::from_code(upper);
            assert!(c_lower.is_some(), "expected color for ^{lower}");
            assert_eq!(c_lower, c_upper, "case mismatch for ^{lower}/^{upper}");
        }

        // Canonical wrap-around: ^p == ^0 (Black), ^q == ^1 (Red), ^w == ^7 (White).
        assert_eq!(EtColor::from_code('p'), Some(EtColor::BLACK));
        assert_eq!(EtColor::from_code('Q'), Some(EtColor::RED));
        assert_eq!(EtColor::from_code('w'), Some(EtColor::WHITE));
        assert_eq!(EtColor::from_code('a'), Some(EtColor::new(255, 153, 26)));
        assert_eq!(EtColor::from_code('d'), Some(EtColor::new(0, 128, 255)));

        // ET:Legacy `^*` (`COLOR_NULL`) resets to default white, and other printable ASCII
        // punctuation codes map through `ColorIndex(c) = ((c - '0') & 31)`.
        assert_eq!(EtColor::from_code('*'), Some(EtColor::WHITE));
        assert_eq!(
            EtColor::from_code('!'),
            Some(ET_COLOR_TABLE[(b'!'.wrapping_sub(b'0') & 31) as usize])
        );
        assert_eq!(
            EtColor::from_code('-'),
            Some(ET_COLOR_TABLE[(b'-'.wrapping_sub(b'0') & 31) as usize])
        );

        // Non-color characters return None.
        assert_eq!(EtColor::from_code(' '), None);
        assert_eq!(EtColor::from_code('\n'), None);
        assert_eq!(EtColor::from_code('^'), None);
        assert_eq!(EtColor::from_code('é'), None);
    }

    #[test]
    fn parse_spans_basic_and_coalescing() {
        let spans = parse_color_spans("^1Axis ^7vs ^4Allies");
        assert_eq!(
            spans,
            vec![
                ColorSpan::new(EtColor::RED, "Axis "),
                ColorSpan::new(EtColor::WHITE, "vs "),
                ColorSpan::new(EtColor::BLUE, "Allies"),
            ]
        );

        // Consecutive color codes do not produce empty spans.
        let spans = parse_color_spans("^1^2^3Gold");
        assert_eq!(spans, vec![ColorSpan::new(EtColor::YELLOW, "Gold")]);

        // Equivalent colors (^1 and ^q are both Red) coalesce cleanly.
        let spans = parse_color_spans("^1Red^qStillRed");
        assert_eq!(spans, vec![ColorSpan::new(EtColor::RED, "RedStillRed")]);

        assert!(parse_color_spans("").is_empty());
        assert!(parse_color_spans("^1^2").is_empty());
    }

    #[test]
    fn caret_escaping_and_edge_cases() {
        assert_eq!(
            parse_color_spans("^1a^^1b"),
            vec![ColorSpan::new(EtColor::RED, "a^1b")]
        );
        assert_eq!(strip_colors("^1a^^1b"), "a^1b");

        assert_eq!(
            parse_color_spans("^^^2Green"),
            vec![
                ColorSpan::new(EtColor::WHITE, "^"),
                ColorSpan::new(EtColor::GREEN, "Green"),
            ]
        );
        assert_eq!(strip_colors("^^^2Green"), "^Green");

        // Trailing lone caret and whitespace escape remain literal.
        assert_eq!(strip_colors("trail^"), "trail^");
        assert_eq!(strip_colors("^ literal"), "^ literal");
        assert_eq!(strip_colors("^^^^"), "^^");

        // ET:Legacy `^*` reset and printable punctuation escapes are parsed and stripped (#317).
        assert_eq!(
            parse_color_spans("Deploying in ^327 ^*seconds"),
            vec![
                ColorSpan::new(EtColor::WHITE, "Deploying in "),
                ColorSpan::new(EtColor::YELLOW, "27 "),
                ColorSpan::new(EtColor::WHITE, "seconds"),
            ]
        );
        assert_eq!(
            strip_colors("Deploying in ^327 ^*seconds"),
            "Deploying in 27 seconds"
        );
        assert_eq!(strip_colors("27 ^*seconds"), "27 seconds");
        assert_eq!(strip_colors("^!stripped"), "stripped");
    }

    #[test]
    fn strip_colors_matches_joined_spans() {
        let samples = [
            "",
            "Plain text",
            "^1[^7ET^4Gold^1] ^aPlayer^^99^7: ^2Hello^!",
            "Deploying in ^327 ^*seconds",
            "^0^1^2^3^4^5^6^7^8^9^a^A^z^Z^*^ ",
            "UTF-8 ^3日本語^7テスト^^",
        ];

        for sample in samples {
            let joined: String = parse_color_spans(sample)
                .into_iter()
                .map(|s| s.text)
                .collect();
            assert_eq!(strip_colors(sample), joined);
        }
    }
}
