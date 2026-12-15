//! Wolfenstein: Enemy Territory content and surface flags (`surfaceflags.h`)
//! plus shared collision constants.

/// Distance to keep swept AABBs away from solid planes (`SURFACE_CLIP_EPSILON` in id Tech 3).
pub const SURFACE_CLIP_EPSILON: f32 = 0.125;

/// Entity number representing static world geometry (`ENTITYNUM_WORLD` in W:ET).
pub const ENTITYNUM_WORLD: i32 = 1022;

/// Sentinel entity number representing no entity (`ENTITYNUM_NONE` in W:ET).
pub const ENTITYNUM_NONE: i32 = 1023;

// Raw CONTENTS_* constants (matching W:ET `src/game/surfaceflags.h`)

/// Solid opaque brush volume.
pub const CONTENTS_SOLID: u32 = 0x0000_0001;
/// Volumetric lightgrid hint brush.
pub const CONTENTS_LIGHTGRID: u32 = 0x0000_0004;
/// Lava hazard volume.
pub const CONTENTS_LAVA: u32 = 0x0000_0008;
/// Slime hazard volume.
pub const CONTENTS_SLIME: u32 = 0x0000_0010;
/// Water volume.
pub const CONTENTS_WATER: u32 = 0x0000_0020;
/// Atmospheric fog volume.
pub const CONTENTS_FOG: u32 = 0x0000_0040;
/// Blocks projectiles/missiles.
pub const CONTENTS_MISSILECLIP: u32 = 0x0000_0080;
/// Collectible item brush.
pub const CONTENTS_ITEM: u32 = 0x0000_0100;
/// Dynamic mover brush (doors, trains, tanks).
pub const CONTENTS_MOVER: u32 = 0x0000_4000;
/// Area portal divider.
pub const CONTENTS_AREAPORTAL: u32 = 0x0000_8000;
/// Invisible clip brush blocking players.
pub const CONTENTS_PLAYERCLIP: u32 = 0x0001_0000;
/// Invisible clip brush blocking AI/monsters.
pub const CONTENTS_MONSTERCLIP: u32 = 0x0002_0000;
/// Teleporter trigger volume.
pub const CONTENTS_TELEPORTER: u32 = 0x0004_0000;
/// Jump pad volume.
pub const CONTENTS_JUMPPAD: u32 = 0x0008_0000;
/// Bot cluster portal.
pub const CONTENTS_CLUSTERPORTAL: u32 = 0x0010_0000;
/// Bot navigation avoid volume.
pub const CONTENTS_DONOTENTER: u32 = 0x0020_0000;
/// Large-agent navigation avoid volume.
pub const CONTENTS_DONOTENTER_LARGE: u32 = 0x0040_0000;
/// Brush model rotation origin marker (stripped at compile time).
pub const CONTENTS_ORIGIN: u32 = 0x0100_0000;
/// Living player / entity bounding box.
pub const CONTENTS_BODY: u32 = 0x0200_0000;
/// Dead player corpse bounding box.
pub const CONTENTS_CORPSE: u32 = 0x0400_0000;
/// Non-structural detail brush.
pub const CONTENTS_DETAIL: u32 = 0x0800_0000;
/// Structural BSP splitting brush.
pub const CONTENTS_STRUCTURAL: u32 = 0x1000_0000;
/// Translucent brush (glass, grates).
pub const CONTENTS_TRANSLUCENT: u32 = 0x2000_0000;
/// Trigger brush volume.
pub const CONTENTS_TRIGGER: u32 = 0x4000_0000;
/// Prevent dropped weapons/items from resting inside this volume.
pub const CONTENTS_NODROP: u32 = 0x8000_0000;

// Standard content trace masks.

/// Matches any non-zero content bit.
pub const MASK_ALL: u32 = 0xFFFF_FFFF;
/// Solid world brushes only.
pub const MASK_SOLID: u32 = CONTENTS_SOLID;
/// Brushes and bodies that block a living player.
pub const MASK_PLAYERSOLID: u32 = CONTENTS_SOLID | CONTENTS_PLAYERCLIP | CONTENTS_BODY;
/// Brushes that block a dead player body.
pub const MASK_DEADSOLID: u32 = CONTENTS_SOLID | CONTENTS_PLAYERCLIP;
/// All liquid volumes (water, lava, slime).
pub const MASK_WATER: u32 = CONTENTS_WATER | CONTENTS_LAVA | CONTENTS_SLIME;
/// Opaque volumes blocking line of sight.
pub const MASK_OPAQUE: u32 = CONTENTS_SOLID | CONTENTS_SLIME | CONTENTS_LAVA;
/// Volumes hit by bullets and hitscan weapons.
pub const MASK_SHOT: u32 = CONTENTS_SOLID | CONTENTS_BODY | CONTENTS_CORPSE;
/// Volumes blocking missiles and rockets.
pub const MASK_MISSILESIGHT: u32 = CONTENTS_SOLID | CONTENTS_MISSILECLIP;

// Raw SURF_* constants (matching W:ET `src/game/surfaceflags.h`)

/// Never give falling damage when landing on this surface.
pub const SURF_NODAMAGE: u32 = 0x0000_0001;
/// Low-friction icy/slick surface.
pub const SURF_SLICK: u32 = 0x0000_0002;
/// Skybox surface.
pub const SURF_SKY: u32 = 0x0000_0004;
/// Climbable ladder surface.
pub const SURF_LADDER: u32 = 0x0000_0008;
/// Suppress projectile impact effects.
pub const SURF_NOIMPACT: u32 = 0x0000_0010;
/// Suppress bullet holes and scorch decals.
pub const SURF_NOMARKS: u32 = 0x0000_0020;
/// Splash footsteps (shallow puddles).
pub const SURF_SPLASH: u32 = 0x0000_0040;
/// Invisible collision-only surface (caulk, clip).
pub const SURF_NODRAW: u32 = 0x0000_0080;
/// BSP compiler hint plane.
pub const SURF_HINT: u32 = 0x0000_0100;
/// Skipped surface during compilation.
pub const SURF_SKIP: u32 = 0x0000_0200;
/// Surface does not receive a lightmap.
pub const SURF_NOLIGHTMAP: u32 = 0x0000_0400;
/// Vertex-lit pointlight surface.
pub const SURF_POINTLIGHT: u32 = 0x0000_0800;
/// Metallic surface (clanking footsteps and sparks).
pub const SURF_METAL: u32 = 0x0000_1000;
/// Silent footsteps.
pub const SURF_NOSTEPS: u32 = 0x0000_2000;
/// Non-solid decorative surface.
pub const SURF_NONSOLID: u32 = 0x0000_4000;
/// Lightmap light filter surface.
pub const SURF_LIGHTFILTER: u32 = 0x0000_8000;
/// Alpha-tested shadow caster.
pub const SURF_ALPHASHADOW: u32 = 0x0001_0000;
/// Ignore dynamic lights.
pub const SURF_NODLIGHT: u32 = 0x0002_0000;
/// Wood material footsteps.
pub const SURF_WOOD: u32 = 0x0004_0000;
/// Grass / dirt material footsteps.
pub const SURF_GRASS: u32 = 0x0008_0000;
/// Gravel material footsteps.
pub const SURF_GRAVEL: u32 = 0x0010_0000;
/// Glass surface.
pub const SURF_GLASS: u32 = 0x0020_0000;
/// Snow material footsteps.
pub const SURF_SNOW: u32 = 0x0040_0000;
/// Roof material footsteps.
pub const SURF_ROOF: u32 = 0x0080_0000;
/// Rubble material footsteps.
pub const SURF_RUBBLE: u32 = 0x0100_0000;
/// Carpet material footsteps.
pub const SURF_CARPET: u32 = 0x0200_0000;
/// AI slick surface.
pub const SURF_MONSTERSLICK: u32 = 0x0400_0000;
/// AI slick west.
pub const SURF_MONSLICK_W: u32 = 0x0800_0000;
/// AI slick north.
pub const SURF_MONSLICK_N: u32 = 0x1000_0000;
/// ETJump no-jump-delay surface flag (repurposes `SURF_MONSLICK_N`, `surfaceparm monsterslicknorth`).
pub const SURF_NOJUMPDELAY: u32 = SURF_MONSLICK_N;
/// AI slick east.
pub const SURF_MONSLICK_E: u32 = 0x2000_0000;
/// AI slick south.
pub const SURF_MONSLICK_S: u32 = 0x4000_0000;
/// Surface supports planting Engineer landmines.
pub const SURF_LANDMINE: u32 = 0x8000_0000;
