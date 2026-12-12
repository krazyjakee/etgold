# Terrain openings and underground routes

Dublon Island's ten entrances were repaired together in `67c8fc63`. Use the same
geometry to generate the terrain, cutout, portal mesh placement, brush casing
and vegetation exclusions. Keep the dimensions specific to the kit.

## Lay out the opening in cells

1. Record the portal origin, yaw, floor, opening half-width and clearance,
   uphill direction, low grid line (toe), minimum high rim and rear socket.
   See [tunnel_portals.py](../../../../maps/dublonisland/scripts/tunnel_portals.py).
   Transform the socket into world space before joining a gallery. Snapping the
   **mesh origin** to the grid can separate the socket from the next segment.
2. Derive cell width `C = tile_size / (resolution - 1)`. For each axis and
   affected tile, subtract its origin, divide by C, floor the low edge and ceil
   the high edge. The resulting interval excludes the high index. Clip to the
   tile. [stamp_world_aabb](../../../../crates/etgold-modkit/src/cutout.rs)
   checks the tile Z range, then removes **whole XY cells**. A low trigger
   ceiling cannot save part of a cell. World and tile cutout masks add holes
   to the same ECM1 mask. Check all three sources if a hole persists.
3. Snap the span outward across the opening. Keep the transition one cell
   deep from toe to rim. Inset the trigger slightly inside the cell perimeter
   to tolerate brush plane rounding. Size the seal from the full cells.

**Worked example** — Dublon's `t1_south` faces +X. Its center Y is 968 and
half-width is 74. At 64 u spacing, Y = 894..1042 expands to 832..1088.
The toe is X = −3776 and the rim is X = −3840. The 2 u inset trigger
covers X = −3838..−3778 and Y = 834..1086. All four cells need sealing.
The medium portal's rear socket is another 64 u uphill at X = −3904
(origin −3824 minus 80). End the next vault there.

## Shape and enclose the passage

- Apply the portal profile **after** roads and pads. In
  [generate_terrain.py](../../../../maps/dublonisland/scripts/generate_terrain.py)
  the low side sits 2 u below the threshold. Only the removed row climbs to
  the high side. Grass growth is zeroed two cells beyond the opening. Allow
  for the width of cards, flared walls, scatter and hand-placed rocks.
- Follow `add_sealed_cutout` in
  [build_greybox_map.py](../../../../maps/dublonisland/scripts/build_greybox_map.py).
  Sample **every** rear vertex, including the middle. Overlap solid shoulders
  with the uncut bank. Slope the cap from above the lintel to the highest
  rim sample plus 32 u. Keep jambs outside the walkable opening.
- Underlap the entire opening with a solid apron below the lowest slab face.
  Dublon's apron top is `floor_z - 14` under an 8 u slab. Stop before any
  descending stairs. Give each exposed threshold exactly one visible floor.
  Fill the depth of doorways between rooms, butt-join the vault floors and
  continue collision through the joins. Look for gaps at turns and steps.
- Terrain is single-sided. Enclose vaults and drifts with solid side and roof
  brushes, including the corners between rectangular doorways and arches.
  Texture visible undersides and lintels. Reserve `caulk` for hidden faces.
  Aim for 120 u clear height and 160 u of cover above buried crowns, then
  check the actual standing hull, terrain collision depth and lowest triangle
  vertices along the full width. A high ridge center alone proves little.
- For a closed hillside shelter, embed the back in the uphill bank and seal
  it without cutting through. The Dublon cave audit samples 64 u along local
  −X and expects terrain at least 64 u above the origin there.

## Localize failures

| Symptom | Inspect first |
| --- | --- |
| Hole widens only at a distance | Compare ECM1 cells with the near and coarse terrain meshes. Cutout boundaries must retain full resolution at every LOD. |
| Sky visible beside an arch | Check the entire snapped span, highest rear vertex, side casing and roof over the doorway corners. |
| Player stops at a visually open mouth | Trace the standing hull across the toe, socket, casing, stair headroom and surviving terrain triangles. |
| Floor flickers or drops at a join | Compare adjacent floor endpoints and heights, including brush thickness, hidden apron and GLB collision. |

For requested playtests, inspect from above, below and both sides of each LOD
transition, then walk both directions without noclip. Include every branch,
room threshold and exit. Record the portal name and coordinates of failures.
