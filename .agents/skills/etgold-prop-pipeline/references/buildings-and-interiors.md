# Enterable buildings and interior dressing

## Fit the building to the plot

- Keep the model, its `col_*` nodes, the map's plot dimensions and the furniture
  transforms in the same local frame. Include projecting towers, exterior steps,
  porches and rear walls when reserving space. Account for instance yaw and scale.
- Give the building a solid skirt, a separate raised walkable floor and steps
  or a ramp joining the actual ground. Dublon buildings commonly use −32 u
  skirts and +16 to +24 u floors. Iron Valley's prepared plots accommodate
  shallower plinths and lower floors (`565c8c0a`). Retain the existing kit's
  offsets when replacing components.
- Check the [terrain fit](../../etgold-large-map-pipeline/references/terrain-and-dressing.md)
  on the final quantized grid. For example, with terrain from 96 to 112 u,
  a −32 u skirt and a +16 u floor, placing at 96 makes the floor touch the
  high point. Placing at 112 buries the skirt to 80 and leaves the floor at
  128. Reconnect the entry to 128 and check every riser. A step sized for a
  flat plot may now be too high.

## Prove a continuous route through the collision

Use [wet_move.rs](../../../../crates/etgold-physics/src/wet_move.rs) for hull
dimensions. The standing box extends 18 u on either side of the center in XY,
24 u below the origin and 48 u above. At a floor height F, the origin is
F + 24 and the head reaches F + 72.

1. Draw a section from outside the threshold through the stair to the next
   room. Measure clear openings **after** adding jambs, rails, posts, sills
   and furnishings. Aim for 80 × 112 u doorways and rises ≤16 u.
2. Derive treads, ramp hull, stairwell cut, landings and rail ends from the
   same floor heights and run. Check the whole footprint through the turn
   at each landing, then along the incline against the underside of the
   upper slab. Leave margin for the leading and trailing edges of the box.
   A passable last step alone doesn't establish headroom.
3. In `3f2aa983` the Iron Valley house, farmhouse and watermill used 20 u
   tread runs with 15.6–16 u rises. The repairs left 72, 64 and 56 u lower
   landings respectively. The [house](../../../../maps/ironvalley/props/house/build.py)
   also opened the slab 16 u into the flight and moved the rail clear of
   the partition. Use the actual obstructions to choose these dimensions.
4. For a ladder, match the climbable face to the approach and open a path
   through the parapet onto a solid deck. Check dismount and descent as well
   as ascent. See the [watchtower](../../../../maps/ironvalley/props/watchtower/build.py)
   repair in `e599a736`.

## Furnish the room that will be built

- Iron Valley's [interior layout](../../../../crates/etgold-modkit/src/showcase/compounds/interiors.rs)
  infers rooms from floor hulls, walls and openings. Preserve meaningful
  `floor`, `stair` and `ladder` names. Floor candidates need both XY spans
  ≥120 u. Split wall hulls around real openings.
  Reserve stairs, landing turns and doors first. Its 64 u doorway clearance
  and 20 u window clearance serve different purposes (`0f0dbf6f`).
- Place room-defining pieces before generic furniture. Attach tabletop items
  to the final support height and ceiling items at their top. Transform local
  XY offsets by building yaw and add local yaw to the instance yaw. In Dublon
  follow `add_interior` in the greybox generator for each actual floor offset.
- Check backing across the entire width and height of a wall hanging, including
  high windows and vents (`e2b04d9c`). Keep the bounds tolerance compatible
  with the wall offset. Iron Valley once rejected every hanging despite valid
  models. Inspect placement counts or available room traces and look for
  missing categories as well as intersections.
- Review the furnished route from both directions. Inspect seams at ground
  level, the backs of door frames, the underside of stairs and the view from
  the upper landing. A four-panel preview cannot establish in-game traversal.
