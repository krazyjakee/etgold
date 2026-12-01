# Seasonal assets

## `santa_hat.glb`

Christmas props by **Polygonal Mind**: "LOWP - Christmas - CC0 Asset Pack"
(<https://sketchfab.com/3d-models/lowp-christmas-cc0-asset-pack-debacc83c8ee421ebd222969a74aca63>).
The pack is published as CC0. Sketchfab's export metadata says CC-BY-4.0, so we credit the
authors to be safe.

The prop was extracted from the diorama, re-centred and normalised (brim diameter 1, tip falling
towards -X). Its texture was cropped to 256 px. The build scripts are `extract_props.py` and
`make_santa_hat.py` in the out-of-repo seasonal pack pipeline.

## `props/*.glb`

- `present`, `present_gold`, `present_blue`, `stocking`, `sack`, `snowglobe`, `candy_cane`:
  extracted from the same Polygonal Mind "LOWP - Christmas - CC0 Asset Pack" as the hat.
- `sleigh`: built from **Kenney**'s "Holiday Kit" 2.0 (CC0 1.0, <https://kenney.nl/assets/holiday-kit>).
  It is assembled from `sled-long`, two `reindeer` and three presents.

Each prop is normalised so it faces +X, is centred on its footprint, sits on height 0 and has a
widest horizontal extent of 1. Textures are capped at 128 px (Kenney's colormap: cropped). The
build scripts are `make_prop.py` and `build_props.sh` in the out-of-repo seasonal pack pipeline.
