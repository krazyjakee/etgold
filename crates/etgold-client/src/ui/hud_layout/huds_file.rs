//! ET:Legacy `hud_v9.dat` JSON schema (`cg_hud_io.c`): HUD profiles to / from [`Json`].

use bevy::prelude::*;

use crate::ui::virtual_screen::VRect;

use super::{AnchorPoint, HudComponent, HudProfile, stock_components, stock_rect};
use super::json::Json;

/// `CG_ColorToHex` (`rrggbbaa`).
#[must_use]
pub fn color_to_hex(c: [f32; 4]) -> String {
    let b = |v: f32| ((v.clamp(0.0, 1.0) * 255.0) as i32) & 0xff;
    format!(
        "{:02x}{:02x}{:02x}{:02x}",
        b(c[0]),
        b(c[1]),
        b(c[2]),
        b(c[3])
    )
}

/// Parses `rrggbb[aa]` (optional `#` / `0x`).
#[must_use]
pub fn hex_to_color(s: &str) -> Option<[f32; 4]> {
    let s = s.trim();
    let s = s
        .strip_prefix('#')
        .or_else(|| s.strip_prefix("0x"))
        .unwrap_or(s);
    if !(s.len() == 6 || s.len() == 8) || !s.is_ascii() {
        return None;
    }
    let byte = |i: usize| {
        u8::from_str_radix(&s[i..i + 2], 16)
            .ok()
            .map(|v| f32::from(v) / 255.0)
    };
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if s.len() == 8 { byte(6)? } else { 1.0 },
    ])
}

fn num(v: f32) -> Json {
    Json::Num(f64::from(v))
}

fn component_to_json(c: &HudComponent) -> Json {
    let rect = Json::Obj(vec![
        ("x".to_owned(), num(c.rect.x)),
        ("y".to_owned(), num(c.rect.y)),
        ("w".to_owned(), num(c.rect.w)),
        ("h".to_owned(), num(c.rect.h)),
    ]);
    let color = |c: [f32; 4]| Json::Str(color_to_hex(c));
    Json::Obj(vec![
        ("rect".to_owned(), rect),
        ("visible".to_owned(), Json::Bool(c.visible)),
        ("style".to_owned(), Json::Num(f64::from(c.style))),
        ("scale".to_owned(), num(c.scale)),
        ("mainColor".to_owned(), color(c.main_color)),
        ("secondaryColor".to_owned(), color(c.secondary_color)),
        ("showBackGround".to_owned(), Json::Bool(c.show_background)),
        ("backgroundColor".to_owned(), color(c.background_color)),
        ("showBorder".to_owned(), Json::Bool(c.show_border)),
        ("borderColor".to_owned(), color(c.border_color)),
        ("textStyle".to_owned(), Json::Num(f64::from(c.text_style))),
        ("textAlign".to_owned(), Json::Num(f64::from(c.text_align))),
        ("autoAdjust".to_owned(), Json::Num(f64::from(c.auto_adjust))),
        ("anchor".to_owned(), Json::Num(f64::from(c.anchor.as_i32()))),
        (
            "parent".to_owned(),
            Json::Obj(vec![
                (
                    "anchor".to_owned(),
                    Json::Num(f64::from(c.parent_anchor.as_i32())),
                ),
                (
                    "component".to_owned(),
                    c.parent.clone().map_or(Json::Null, Json::Str),
                ),
            ]),
        ),
    ])
}

pub(super) fn hud_to_json(hud: &HudProfile) -> Json {
    let comps = hud
        .components
        .iter()
        .map(|(name, c)| (name.clone(), component_to_json(c)))
        .collect();
    Json::Obj(vec![
        ("name".to_owned(), Json::Str(hud.name.clone())),
        ("parent".to_owned(), Json::Bool(false)),
        ("components".to_owned(), Json::Obj(comps)),
    ])
}

/// Merges the JSON fields present in `obj` into `c` (`CG_ReadHudJsonObject` field by field).
fn merge_component(c: &mut HudComponent, obj: &Json) {
    let f = |k: &str| obj.get(k).and_then(Json::as_f64);
    let color = |k: &str| obj.get(k).and_then(Json::as_str).and_then(hex_to_color);
    if let Some(r) = obj.get("rect") {
        let g = |k: &str, d: f32| r.get(k).and_then(Json::as_f64).map_or(d, |v| v as f32);
        c.rect = VRect::new(
            g("x", c.rect.x),
            g("y", c.rect.y),
            g("w", c.rect.w),
            g("h", c.rect.h),
        );
    }
    if let Some(v) = obj.get("visible").and_then(Json::as_bool) {
        c.visible = v;
    }
    if let Some(v) = f("style") {
        c.style = v as i32;
    }
    if let Some(v) = f("scale") {
        c.scale = v as f32;
    }
    if let Some(v) = color("mainColor") {
        c.main_color = v;
    }
    if let Some(v) = color("secondaryColor") {
        c.secondary_color = v;
    }
    if let Some(v) = obj.get("showBackGround").and_then(Json::as_bool) {
        c.show_background = v;
    }
    if let Some(v) = color("backgroundColor") {
        c.background_color = v;
    }
    if let Some(v) = obj.get("showBorder").and_then(Json::as_bool) {
        c.show_border = v;
    }
    if let Some(v) = color("borderColor") {
        c.border_color = v;
    }
    if let Some(v) = f("textStyle") {
        c.text_style = v as i32;
    }
    if let Some(v) = f("textAlign") {
        c.text_align = v as i32;
    }
    if let Some(v) = f("autoAdjust") {
        c.auto_adjust = v as i32;
    }
    if let Some(p) = f("anchor").and_then(|v| AnchorPoint::from_i32(v as i32)) {
        c.anchor = p;
    }
    if let Some(parent) = obj.get("parent") {
        if let Some(p) = parent
            .get("anchor")
            .and_then(Json::as_f64)
            .and_then(|v| AnchorPoint::from_i32(v as i32))
        {
            c.parent_anchor = p;
        }
        match parent.get("component") {
            Some(Json::Str(name)) if !name.is_empty() => c.parent = Some(name.clone()),
            Some(_) => c.parent = None,
            None => {}
        }
    }
}

/// Parses a HUD file (`CG_ReadHudsFromFile`). HUDs inherit their parent HUD's components
/// (`"parent": "<name>"`, `hud 0` when absent, the stock layout for `false`), then apply
/// their own per-field overrides. `known` provides the HUDs parents may refer to.
pub fn parse_huds_json(text: &str, known: &[HudProfile]) -> Result<Vec<HudProfile>, String> {
    let root = Json::parse(text)?;
    let Some(Json::Arr(items)) = root.get("huds") else {
        return Err("missing \"huds\" array".to_owned());
    };
    let mut out: Vec<HudProfile> = Vec::new();
    for item in items {
        let Some(name) = item.get("name").and_then(Json::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let lookup = |n: &str| {
            out.iter()
                .chain(known.iter())
                .find(|h| h.name.eq_ignore_ascii_case(n))
                .map(|h| h.components.clone())
        };
        let base = match item.get("parent") {
            Some(Json::Str(parent)) => lookup(parent),
            Some(Json::Num(n)) => known.get(*n as usize).map(|h| h.components.clone()),
            _ => None,
        }
        .or_else(|| known.first().map(|h| h.components.clone()))
        .unwrap_or_else(stock_components);
        let mut hud = HudProfile {
            name: name.to_owned(),
            builtin: false,
            components: base,
        };
        if let Some(Json::Obj(comps)) = item.get("components") {
            for (cname, cobj) in comps {
                let entry = hud.components.entry(cname.clone()).or_insert_with(|| {
                    HudComponent::from_absolute(
                        stock_rect(cname).unwrap_or(VRect::new(0.0, 0.0, 32.0, 32.0)),
                        true,
                    )
                });
                merge_component(entry, cobj);
            }
        }
        out.push(hud);
    }
    Ok(out)
}
