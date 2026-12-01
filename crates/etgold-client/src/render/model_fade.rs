//! Whole-model opacity fades ([`ModelFade`]): while a model root is partly transparent, each of
//! its meshes draws with a private alpha-blended copy of its material; the shared materials come
//! back once it is fully opaque again (so normal rendering, sorting and shadows are untouched).

use bevy::prelude::*;

use crate::render::material::Q3EnhancedMaterial;

/// Opacity (`0.0..=1.0`) of a model root and all its descendant meshes.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct ModelFade(pub f32);

/// Per-root bookkeeping of the faded material copies.
#[derive(Component, Debug, Default)]
pub struct ModelFadeState {
    parts: Vec<FadedPart>,
    alpha: f32,
}

#[derive(Debug)]
struct FadedPart {
    mesh: Entity,
    material: FadedMaterial,
    /// Original `base_color` / `alpha_mode`, the reference for every fade step.
    color: Color,
    mode: AlphaMode,
}

#[derive(Debug)]
enum FadedMaterial {
    Standard {
        original: Handle<StandardMaterial>,
        faded: Handle<StandardMaterial>,
    },
    Enhanced {
        original: Handle<Q3EnhancedMaterial>,
        faded: Handle<Q3EnhancedMaterial>,
    },
}

/// `(base_color, alpha_mode)` drawing a surface with original `color` / `mode` at `alpha`
/// opacity. Additive surfaces fade by darkening, multiplicative ones by whitening, everything
/// else alpha-blends.
#[must_use]
pub fn faded_color(color: Color, mode: AlphaMode, alpha: f32) -> (Color, AlphaMode) {
    let a = if alpha.is_finite() {
        alpha.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let c = color.to_linear();
    match mode {
        AlphaMode::Add | AlphaMode::Premultiplied => (
            LinearRgba::new(c.red * a, c.green * a, c.blue * a, c.alpha * a).into(),
            mode,
        ),
        AlphaMode::Multiply => {
            let w = |v: f32| 1.0 + (v - 1.0) * a;
            (
                LinearRgba::new(w(c.red), w(c.green), w(c.blue), c.alpha).into(),
                mode,
            )
        }
        AlphaMode::Opaque | AlphaMode::Mask(_) | AlphaMode::Blend | AlphaMode::AlphaToCoverage => (
            LinearRgba::new(c.red, c.green, c.blue, c.alpha * a).into(),
            AlphaMode::Blend,
        ),
    }
}

fn apply_fade(material: &mut StandardMaterial, color: Color, mode: AlphaMode, alpha: f32) {
    let (color, mode) = faded_color(color, mode, alpha);
    material.base_color = color;
    material.alpha_mode = mode;
}

/// Mesh material handles of a faded model's descendants.
type FadeMeshData = (
    Option<&'static mut MeshMaterial3d<StandardMaterial>>,
    Option<&'static mut MeshMaterial3d<Q3EnhancedMaterial>>,
);

/// `PostUpdate`: applies [`ModelFade`] to every descendant mesh. Runs after the systems that
/// swap model material handles (lightgrid variants); a handle swapped away from its faded copy
/// is re-copied from the new shared material.
pub fn apply_model_fade_system(
    mut commands: Commands,
    mut roots: Query<(Entity, &ModelFade, Option<&mut ModelFadeState>)>,
    children: Query<&Children>,
    mut meshes: Query<FadeMeshData>,
    mut std_mats: ResMut<Assets<StandardMaterial>>,
    mut q3_mats: ResMut<Assets<Q3EnhancedMaterial>>,
) {
    for (root, fade, state) in &mut roots {
        let alpha = if fade.0.is_finite() {
            fade.0.clamp(0.0, 1.0)
        } else {
            1.0
        };
        if alpha >= 1.0 {
            // Fully opaque: hand the shared materials back.
            if let Some(state) = state {
                for part in &state.parts {
                    let Ok((std_h, q3_h)) = meshes.get_mut(part.mesh) else {
                        continue;
                    };
                    match (&part.material, std_h, q3_h) {
                        (FadedMaterial::Standard { original, faded }, Some(mut h), _)
                            if h.0 == *faded =>
                        {
                            h.0 = original.clone();
                        }
                        (FadedMaterial::Enhanced { original, faded }, _, Some(mut h))
                            if h.0 == *faded =>
                        {
                            h.0 = original.clone();
                        }
                        _ => {}
                    }
                }
                commands.entity(root).remove::<ModelFadeState>();
            }
            continue;
        }
        let mut fresh = ModelFadeState::default();
        let state = match state {
            Some(s) => s.into_inner(),
            None => &mut fresh,
        };
        let alpha_changed = (state.alpha - alpha).abs() > 1e-4;
        state.alpha = alpha;
        for mesh in children.iter_descendants(root) {
            let Ok((std_h, q3_h)) = meshes.get_mut(mesh) else {
                continue;
            };
            let known = state.parts.iter().position(|p| p.mesh == mesh);
            if let Some(mut h) = std_h {
                let current = known.filter(|&i| {
                    matches!(&state.parts[i].material,
                        FadedMaterial::Standard { faded, .. } if *faded == h.0)
                });
                if let Some(i) = current {
                    let part = &state.parts[i];
                    if alpha_changed
                        && let FadedMaterial::Standard { faded, .. } = &part.material
                        && let Some(mut m) = std_mats.get_mut(faded)
                    {
                        apply_fade(&mut m, part.color, part.mode, alpha);
                    }
                } else if let Some(source) = std_mats.get(&h.0) {
                    let (color, mode) = (source.base_color, source.alpha_mode);
                    let mut copy = source.clone();
                    apply_fade(&mut copy, color, mode, alpha);
                    let faded = std_mats.add(copy);
                    let part = FadedPart {
                        mesh,
                        material: FadedMaterial::Standard {
                            original: h.0.clone(),
                            faded: faded.clone(),
                        },
                        color,
                        mode,
                    };
                    h.0 = faded;
                    match known {
                        Some(i) => state.parts[i] = part,
                        None => state.parts.push(part),
                    }
                }
            } else if let Some(mut h) = q3_h {
                let current = known.filter(|&i| {
                    matches!(&state.parts[i].material,
                        FadedMaterial::Enhanced { faded, .. } if *faded == h.0)
                });
                if let Some(i) = current {
                    let part = &state.parts[i];
                    if alpha_changed
                        && let FadedMaterial::Enhanced { faded, .. } = &part.material
                        && let Some(mut m) = q3_mats.get_mut(faded)
                    {
                        apply_fade(&mut m.base, part.color, part.mode, alpha);
                    }
                } else if let Some(source) = q3_mats.get(&h.0) {
                    let (color, mode) = (source.base.base_color, source.base.alpha_mode);
                    let mut copy = source.clone();
                    apply_fade(&mut copy.base, color, mode, alpha);
                    let faded = q3_mats.add(copy);
                    let part = FadedPart {
                        mesh,
                        material: FadedMaterial::Enhanced {
                            original: h.0.clone(),
                            faded: faded.clone(),
                        },
                        color,
                        mode,
                    };
                    h.0 = faded;
                    match known {
                        Some(i) => state.parts[i] = part,
                        None => state.parts.push(part),
                    }
                }
            }
        }
        if !fresh.parts.is_empty() {
            commands.entity(root).insert(fresh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faded_color_blends_opaque_and_dims_additive_surfaces() {
        let (c, m) = faded_color(Color::WHITE, AlphaMode::Opaque, 0.25);
        assert_eq!(m, AlphaMode::Blend);
        assert!((c.alpha() - 0.25).abs() < 1e-6);
        let (c, m) = faded_color(Color::WHITE, AlphaMode::Mask(0.5), 0.0);
        assert_eq!((c.alpha(), m), (0.0, AlphaMode::Blend));
        let (c, m) = faded_color(Color::WHITE, AlphaMode::Add, 0.5);
        assert_eq!(m, AlphaMode::Add);
        assert!((c.to_linear().red - 0.5).abs() < 1e-6);
        let (c, _) = faded_color(Color::BLACK, AlphaMode::Multiply, 0.0);
        assert!((c.to_linear().red - 1.0).abs() < 1e-6);
        let (c, _) = faded_color(Color::WHITE, AlphaMode::Opaque, f32::NAN);
        assert_eq!(c.alpha(), 1.0);
    }

    #[test]
    fn faded_models_get_private_materials_and_restore_the_shared_ones() {
        let mut app = App::new();
        app.init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .add_systems(Update, apply_model_fade_system);
        let shared = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        let root = app.world_mut().spawn(ModelFade(0.5)).id();
        let mesh = app
            .world_mut()
            .spawn((MeshMaterial3d(shared.clone()), ChildOf(root)))
            .id();
        app.update();
        let faded = app
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(mesh)
            .unwrap()
            .0
            .clone();
        assert_ne!(faded, shared);
        let mats = app.world().resource::<Assets<StandardMaterial>>();
        assert_eq!(mats.get(&faded).unwrap().alpha_mode, AlphaMode::Blend);
        assert!((mats.get(&faded).unwrap().base_color.alpha() - 0.5).abs() < 1e-6);
        assert_eq!(mats.get(&shared).unwrap().alpha_mode, AlphaMode::Opaque);

        // Fade steps update the private copy in place.
        app.world_mut().entity_mut(root).insert(ModelFade(0.1));
        app.update();
        let h = &app
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(mesh)
            .unwrap()
            .0;
        assert_eq!(*h, faded);
        let mats = app.world().resource::<Assets<StandardMaterial>>();
        assert!((mats.get(&faded).unwrap().base_color.alpha() - 0.1).abs() < 1e-6);

        // Fully opaque again: the shared material is back.
        app.world_mut().entity_mut(root).insert(ModelFade(1.0));
        app.update();
        let h = &app
            .world()
            .get::<MeshMaterial3d<StandardMaterial>>(mesh)
            .unwrap()
            .0;
        assert_eq!(*h, shared);
        assert!(app.world().get::<ModelFadeState>(root).is_none());
    }
}
