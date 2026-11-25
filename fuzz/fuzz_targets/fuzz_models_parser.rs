#![no_main]

use etgold_models::{
    AnimGroup, AnimationTable, CharacterDef, Md3Model, MdmModel, MdsModel, MdxSkeleton,
    SkinMapping, TagFile, MD3_MAGIC, MDM_MAGIC, MDS_MAGIC, MDX_MAGIC, TAG_MAGIC, TAG_MAGIC_WET,
};
use glam::Vec3;
use libfuzzer_sys::fuzz_target;

fn fuzz_md3(bytes: &[u8]) {
    if let Ok(model) = Md3Model::from_bytes(bytes) {
        let _ = model.find_surface("u_body");
        let _ = model.resolve_shader(0, None);
        if !model.surfaces.is_empty() && !model.frames.is_empty() {
            let _ = model.evaluate_surface(0, 0, 0, 0.5);
        }
    }
}

fn fuzz_tag(bytes: &[u8]) {
    if let Ok(tags) = TagFile::from_bytes(bytes) {
        let _ = tags.len();
        let _ = tags.is_empty();
        let _ = tags.get("tag_head");
    }
}

fn fuzz_skin(bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    if let Ok(skin) = SkinMapping::parse(&text) {
        let _ = skin.len();
        let _ = skin.is_empty();
        let _ = skin.entries();
        let _ = skin.get("u_body");
    }
}

fn fuzz_mdm(bytes: &[u8]) {
    if let Ok(model) = MdmModel::from_bytes(bytes) {
        let _ = model.find_surface("u_body");
        let _ = model.find_tag("tag_weapon");
        let _ = model.resolve_shader(0, None);
        if let Some(surface) = model.surfaces.first() {
            let _ = model.lod_vertex_count(surface, 0.5);
            for vert in surface.vertices.iter().take(16) {
                let _ = surface.top_four_weights(vert);
            }
        }
    }
}

fn fuzz_mdx(bytes: &[u8]) {
    if let Ok(skel) = MdxSkeleton::from_bytes(bytes) {
        let _ = skel.find_bone("Bip01 Pelvis");
        if !skel.frames.is_empty() {
            let _ = skel.evaluate_pose(0, 0, 0.5, 0, 0, 0.5, Vec3::ZERO);
        }
    }
}

fn fuzz_mds(bytes: &[u8]) {
    if let Ok(model) = MdsModel::from_bytes(bytes) {
        let _ = model.resolve_shader(0, None);
        if !model.frames.is_empty() {
            if let Ok(pose) = model.evaluate_pose(0, 0, 0.5, 0, 0, 0.5, Vec3::ZERO) {
                if !model.surfaces.is_empty() {
                    let _ = model.skin_surface(0, &pose);
                }
                if let Some(tag) = model.tags.first() {
                    let _ = model.evaluate_tag(&tag.name, &pose);
                }
            }
        }
    }
}

fn fuzz_anim_cfgs(bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    if let Ok(table) = AnimationTable::parse(&text) {
        let _ = table.len();
        let _ = table.is_empty();
        let _ = table.get("LEGS_RUN");
        for anim in table.animations.iter().take(16) {
            let _ = anim.duration_secs();
        }
    }
    if let Ok(group) = AnimGroup::parse(&text, None) {
        let _ = group.find_animation("idle");
    }
    let _ = CharacterDef::parse(&text);
}

fuzz_target!(|data: &[u8]| {
    // Directly route real corpus files matching known 4-byte binary magics.
    if data.starts_with(MD3_MAGIC) {
        fuzz_md3(data);
        return;
    }
    if data.starts_with(TAG_MAGIC) || data.starts_with(TAG_MAGIC_WET) {
        fuzz_tag(data);
        return;
    }
    if data.starts_with(MDM_MAGIC) {
        fuzz_mdm(data);
        return;
    }
    if data.starts_with(MDX_MAGIC) {
        fuzz_mdx(data);
        return;
    }
    if data.starts_with(MDS_MAGIC) {
        fuzz_mds(data);
        return;
    }

    let Some((&mode, payload)) = data.split_first() else {
        return;
    };

    match mode % 7 {
        0 => fuzz_md3(payload),
        1 => fuzz_tag(payload),
        2 => fuzz_skin(data),
        3 => fuzz_mdm(payload),
        4 => fuzz_mdx(payload),
        5 => fuzz_mds(payload),
        _ => fuzz_anim_cfgs(data),
    }
});
