//! Shared compass and command-map pictograms. Draw once at load time so even
//! servers without a stock art pack get the same high-contrast silhouettes.

use super::{MapIcon, MapIconKind, UiVfsImage};
use crate::ui::vfs_assets::build_alpha_weighted_mip_image;
use bevy::prelude::*;
use std::collections::HashMap;

const FLAG: &str = "@objective/flag";
const SHIELD: &str = "@objective/shield";
const CHARGE: &str = "@objective/charge";
const TIMER: &str = "@objective/timer";
const HAMMER: &str = "@objective/hammer";
const DOCUMENT: &str = "@objective/document";
const DELIVERY: &str = "@objective/delivery";
const ESCORT: &str = "@objective/escort";
const STOP: &str = "@objective/stop";
const WARNING: &str = "@objective/warning";
const SWITCH: &str = "@objective/switch";
const LINK: &str = "@objective/link";

impl MapIcon {
    pub(in crate::ui) fn art_path(&self) -> Option<&'static str> {
        if self.kind == MapIconKind::ObjectiveCarrier {
            return Some(DOCUMENT);
        }
        action_art(self.tag_override).or_else(|| self.kind.art_path(self.team))
    }
}

pub(in crate::ui) fn action_art(tag: Option<&str>) -> Option<&'static str> {
    Some(match tag {
        Some("CAPTURE" | "SECURE") => FLAG,
        Some("DEFEND" | "GUARD") => SHIELD,
        Some("DYNAMITE") => CHARGE,
        Some("DEFUSE" | "CANCEL") => TIMER,
        Some("BUILD") => HAMMER,
        Some("COLLECT" | "RECOVER") => DOCUMENT,
        Some("DELIVER" | "RETURN") => DELIVERY,
        Some("ESCORT") => ESCORT,
        Some("STOP" | "DISCONNECT") => STOP,
        Some("DANGER") => WARNING,
        Some("ACTIVATE") => SWITCH,
        Some("CUT OFF") => LINK,
        _ => return None,
    })
}

/// Use the same action wording on the map, hover text and projected badges.
pub(in crate::ui) fn action_label(tag: Option<&str>, name: &str) -> String {
    match tag {
        Some(
            action @ ("DEFUSE" | "GUARD" | "DYNAMITE" | "BUILD" | "CAPTURE" | "COLLECT" | "RETURN"
            | "SECURE" | "DEFEND" | "DELIVER" | "RECOVER"),
        ) if !["Guard ", "Deliver ", "Get ", "Secure ", "Run "]
            .iter()
            .any(|verb| name.starts_with(*verb)) =>
        {
            format!("{action} · {name}")
        }
        _ => name.to_owned(),
    }
}

pub(super) fn load(icons: &mut HashMap<&'static str, UiVfsImage>, images: &mut Assets<Image>) {
    for key in [
        FLAG, SHIELD, CHARGE, TIMER, HAMMER, DOCUMENT, DELIVERY, ESCORT, STOP, WARNING, SWITCH,
        LINK,
    ] {
        let pixels = image::RgbaImage::from_fn(64, 64, |x, y| {
            let x = (x as f32 - 31.5) / 2.;
            let y = (y as f32 - 31.5) / 2.;
            let r = x.hypot(y);
            let ink = match key {
                FLAG => [255, 211, 94],
                SHIELD => [140, 218, 255],
                CHARGE | TIMER | WARNING | STOP => [255, 144, 101],
                _ => [255, 239, 192],
            };
            let [red, green, blue] = if r > 15.5 {
                return image::Rgba([0, 0, 0, 0]);
            } else if r > 14. || symbol(key, x, y, r) {
                ink
            } else {
                [19, 24, 27]
            };
            image::Rgba([red, green, blue, 255])
        });
        let handle = images.add(build_alpha_weighted_mip_image(pixels));
        icons.insert(key, UiVfsImage::shared(handle, UVec2::splat(64)));
    }
}

/// Local coordinates span -16..16. Keep important strokes at least three units wide.
fn symbol(key: &str, x: f32, y: f32, r: f32) -> bool {
    let a = x.abs();
    let b = y.abs();
    match key {
        FLAG => {
            ((-8.0..=-5.0).contains(&x) && b <= 10.)
                || (x >= -5. && x + (y + 4.).abs() < 10. && (-9.0..=1.0).contains(&y))
        }
        SHIELD => a < 9. && y > -10. + a * 0.3 && y < 11. - a * a * 0.1,
        CHARGE => {
            (a < 9. && (y - 2.).abs() < 7.5 && ((a - 3.).abs() > 0.9 || y.abs() < 1.5))
                || (a < 1.6 && (-10.0..=-5.0).contains(&y))
                || ((x - 3.).abs() < 4. && (y + 10.).abs() < 1.5)
        }
        TIMER => {
            (7.5..=10.5).contains(&r)
                || (a < 1.5 && (-6.0..=1.5).contains(&y))
                || (b < 1.5 && (0.0..=5.5).contains(&x))
        }
        HAMMER => {
            let u = (x + y) * std::f32::consts::FRAC_1_SQRT_2;
            let v = (y - x) * std::f32::consts::FRAC_1_SQRT_2;
            (u.abs() < 8.5 && (v + 6.).abs() < 3.5) || (u.abs() < 2.3 && v > -4. && v < 11.)
        }
        DOCUMENT => a < 8. && b < 10. && !(a < 5. && ((y + 4.).abs() < 1.3 || b < 1.3)),
        DELIVERY => {
            (a < 2. && (-10.0..=3.0).contains(&y))
                || (a < 8. && (y + a - 3.).abs() < 2.5)
                || (a < 9. && (y - 9.).abs() < 1.7)
        }
        ESCORT => b < 8. && ((x + b - 1.).abs() < 2.5 || (x + b - 9.).abs() < 2.5),
        STOP => a < 9. && b < 9. && a + b < 13. && !(a < 6. && b < 2.),
        WARNING => a < (y + 12.) * 0.55 && y < 8. && !(a < 1.5 && (b < 3. || (y - 5.).abs() < 1.5)),
        SWITCH => {
            (a < 2. && (-11.0..=0.0).contains(&y))
                || ((7.0..=10.5).contains(&r) && (y >= 0. || a > 4.))
        }
        LINK => ((a - 5.).hypot(y) - 5.).abs() < 1.8,
        _ => false,
    }
}
