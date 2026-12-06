# Iron Valley Props

Authored static `.glb` props for **Iron Valley** live in this directory, one
subdirectory per prop:

```text
maps/ironvalley/props/<prop_name>/
├── prop.toml               # Map ownership, dimensions, VFS vs original material manifest
├── reference.png           # Multi-view concept/turnaround sheet (agy or codex CLI; local, gitignored)
├── build.py                # Deterministic Blender Python script
├── textures/               # Optional: 100% original generated textures only (albedo, _n, _orm)
├── preview.png             # Blender headless 2x2 verification sheet (local, gitignored)
├── <prop_name>.glb         # LOD0 GLB (with convex col_* collision hulls)
└── <prop_name>_lod1.glb    # Optional LOD1 GLB (zero col_* nodes)
```

`_shared/` is not a prop: it holds `gen_textures.py` and the original (CC0) clay-roof and
red-brick textures that several buildings embed, because pak0 has no equivalent.

## Authoring Workflow

Use the workspace skill **`.agents/skills/etgold-prop-pipeline/SKILL.md`** to
author new props or replace Iron Valley's procedural archetypes with
Blender-built assets that match original Wolfenstein: Enemy Territory's look,
feel, scale, and material conventions.

## Rules

1. **Zero copyrighted game assets:** Never commit textures extracted from
   `pak0.pk3` or `z_etgold_hd_v1.pk3`, and never embed copyrighted pixels inside
   `.glb` files. Reuse original W:ET textures by normalized extensionless VFS
   material name (e.g. `textures/props/box_m01`) so ETGold resolves them
   through the active VFS (automatically using the HD pack when enabled).
2. **Coordinate space:** Author in id Tech 3 Z-up (`32` units = `1 m`, ground at
   `Z = 0`), export glTF with `export_yup=True`. Standard props face `+X`;
   enterable buildings face `-Y` with roof ridge along `X`.
3. **Validation:** Every prop directory must pass:
   ```bash
   python3 .agents/skills/etgold-prop-pipeline/scripts/validate_prop.py \
     maps/ironvalley/props/<prop_name>
   ```
