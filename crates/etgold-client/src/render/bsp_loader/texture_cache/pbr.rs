//! Visual Lab PBR maps of [`super::TextureCache`]: drop-in / cosmetic sidecars (`_n`, `_r`,
//! `_m`, `_orm`, `_ao`, `_h`) and procedural multi-scale normal, ORM, and POM height maps, with
//! BC5/BC7 `.dds` pass-through, lockstep HD sidecar streaming, Toksvig roughness folding,
//! persistent disk caching, and `r_textureVramBudgetMb` VRAM accounting.

mod procedural;
mod sidecar;
mod upload;
