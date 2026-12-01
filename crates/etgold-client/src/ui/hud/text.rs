//! Quake-coloured TTF text spans and VFS `ariblk_27` glyph-atlas readouts.

use bevy::prelude::*;
use etgold_cvar::{EtColor, parse_color_spans};

use crate::ui::fonts::{CustomFonts, EtVfsFonts, layout_et_text};
use crate::ui::theme;
use crate::ui::virtual_screen::et_textscale_to_virtual_px;

use super::{HudBitmapLabel, HudBitmapTwin, HudFontPx, HudViewport};

/// Spawns one shadowed Quake-coloured text line sized in virtual units, with `alpha` applied to
/// every span (popup fades).
pub fn spawn_quake_text(
    parent: &mut ChildSpawnerCommands<'_>,
    quake_text: &str,
    font_px: f32,
    alpha: f32,
) {
    let spans = parse_color_spans(quake_text);
    let a = alpha.clamp(0.0, 1.0);
    parent
        .spawn((
            Text::new(""),
            TextFont::from_font_size(FontSize::Px(font_px)),
            HudFontPx(font_px),
            TextColor(theme::TEXT_PARCHMENT.with_alpha(a)),
            TextShadow {
                offset: Vec2::splat(1.0),
                color: Color::srgba(0.0, 0.0, 0.0, 0.8 * a),
            },
        ))
        .with_children(|text_root| {
            for span in spans {
                let color = if span.color == EtColor::WHITE {
                    theme::TEXT_PARCHMENT
                } else {
                    theme::et_color_to_bevy(span.color)
                };
                text_root.spawn((
                    TextSpan::new(span.text),
                    TextFont::from_font_size(FontSize::Px(font_px)),
                    HudFontPx(font_px),
                    TextColor(color.with_alpha(color.alpha() * a)),
                ));
            }
        });
}

/// Pooled glyph quad child of a [`HudBitmapLabel`]: the shadow pass slots followed by the
/// character slots, repositioned in place when the label text changes (no despawn / respawn
/// churn per shot). Slots beyond the current text are hidden and kept for reuse.
#[derive(Component, Debug)]
pub struct HudBitmapGlyph;

/// Rebuilds [`HudBitmapLabel`] glyph quads from the VFS `ariblk_27` atlas and toggles the TTF
/// twins (bundled font) when the glyph font is unavailable. Glyph children are pooled
/// ([`HudBitmapGlyph`]) and updated in place.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_hud_bitmap_text_system(
    mut commands: Commands,
    fonts: Res<EtVfsFonts>,
    custom: Option<Res<CustomFonts>>,
    viewport: Res<HudViewport>,
    ui_scale: Res<UiScale>,
    mut labels: Query<
        (
            Entity,
            Ref<HudBitmapLabel>,
            &mut Visibility,
            Option<&Children>,
        ),
        (Without<HudBitmapTwin>, Without<HudBitmapGlyph>),
    >,
    mut twins: Query<
        &mut Visibility,
        (
            With<HudBitmapTwin>,
            Without<HudBitmapLabel>,
            Without<HudBitmapGlyph>,
        ),
    >,
    mut glyphs: Query<
        (&mut Node, &mut ImageNode, &mut Visibility),
        (
            With<HudBitmapGlyph>,
            Without<HudBitmapLabel>,
            Without<HudBitmapTwin>,
        ),
    >,
) {
    // A `cg_customFont1` TrueType face replaces the stock glyph font (TTF twins shown).
    let custom_hud = custom.as_ref().is_some_and(|c| c.hud.is_some());
    let has_vfs_hud = !custom_hud && (fonts.hud.is_some() || fonts.hud_small.is_some());
    let (label_vis, twin_vis) = if has_vfs_hud {
        (Visibility::Inherited, Visibility::Hidden)
    } else {
        (Visibility::Hidden, Visibility::Inherited)
    };
    for mut vis in &mut twins {
        vis.set_if_neq(twin_vis);
    }

    let relayout_all = fonts.is_changed()
        || viewport.is_changed()
        || ui_scale.is_changed()
        || custom.as_ref().is_some_and(|c| c.is_changed());
    let k = viewport.0.scale / ui_scale.0.max(0.01);
    for (entity, label, mut vis, children) in &mut labels {
        vis.set_if_neq(label_vis);
        if !relayout_all && !label.is_changed() {
            continue;
        }
        // Every child of a label is a pooled glyph slot, in draw order.
        let pool: &[Entity] = children.map_or(&[][..], |c| &c[..]);
        let mut used = 0_usize;
        let font = (!custom_hud)
            .then(|| fonts.best_hud_for_px(et_textscale_to_virtual_px(label.textscale)))
            .flatten();
        if let Some(font) = font {
            let layout = layout_et_text(&font.info, &label.text, label.textscale);
            let off_x = match label.align {
                Justify::Center => (label.box_size.x - layout.width) * 0.5,
                Justify::Right | Justify::End => label.box_size.x - layout.width,
                _ => 0.0,
            };
            let off_y = (label.box_size.y - layout.height) * 0.5;
            // Shadow pass (ITEM_TEXTSTYLE_SHADOWED, 1 unit offset) then the glyphs.
            for (shadow_pass, offset) in [(true, 1.0_f32), (false, 0.0)] {
                for quad in &layout.quads {
                    let Some((handle, size)) = font.pages.get(quad.page) else {
                        continue;
                    };
                    let size = size.as_vec2();
                    let color = if shadow_pass {
                        Color::srgba(0.0, 0.0, 0.0, 0.8)
                    } else if quad.color == EtColor::WHITE {
                        label.color
                    } else {
                        theme::et_color_to_bevy(quad.color)
                    };
                    let (left, top, width, height) = (
                        Val::Px((off_x + quad.x + offset) * k),
                        Val::Px((off_y + quad.y + offset) * k),
                        Val::Px(quad.w * k),
                        Val::Px(quad.h * k),
                    );
                    let rect = Some(Rect::new(
                        quad.uv[0] * size.x,
                        quad.uv[1] * size.y,
                        quad.uv[2] * size.x,
                        quad.uv[3] * size.y,
                    ));
                    if let Some(&slot) = pool.get(used)
                        && let Ok((mut node, mut image, mut slot_vis)) = glyphs.get_mut(slot)
                    {
                        if node.left != left
                            || node.top != top
                            || node.width != width
                            || node.height != height
                        {
                            node.left = left;
                            node.top = top;
                            node.width = width;
                            node.height = height;
                        }
                        if image.image != *handle || image.rect != rect || image.color != color {
                            image.image = handle.clone();
                            image.rect = rect;
                            image.color = color;
                        }
                        slot_vis.set_if_neq(Visibility::Inherited);
                    } else {
                        let child = commands
                            .spawn((
                                HudBitmapGlyph,
                                Node {
                                    position_type: PositionType::Absolute,
                                    left,
                                    top,
                                    width,
                                    height,
                                    ..default()
                                },
                                ImageNode {
                                    image: handle.clone(),
                                    rect,
                                    color,
                                    image_mode: NodeImageMode::Stretch,
                                    ..default()
                                },
                            ))
                            .id();
                        commands.entity(entity).add_child(child);
                    }
                    used += 1;
                }
            }
        }
        // Park the unused tail of the pool.
        for &slot in pool.iter().skip(used) {
            if let Ok((_, _, mut slot_vis)) = glyphs.get_mut(slot) {
                slot_vis.set_if_neq(Visibility::Hidden);
            }
        }
    }
}
