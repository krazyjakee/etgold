use crate::ir::SurfaceParms;

use super::MaterialClass;

/// Curated stock `pak0.pk3` path prefixes whose material family overrides generic filename tokens
/// (e.g. camouflaged military vehicles and dark blued/parkerized WWII weapons whose shaders
/// already composite selective `envmap_slate` highlights over dark diffuse coats).
pub(super) const STOCK_PRIORITY_PREFIXES: &[(&str, MaterialClass)] = &[
    ("models/mapobjects/tanks_sd/", MaterialClass::PaintedArmor),
    ("models/mapobjects/blitz_sd/", MaterialClass::PaintedArmor),
    ("models/mapobjects/vehicles/", MaterialClass::PaintedArmor),
    ("models/weapons2/", MaterialClass::PaintedArmor),
    ("models/multiplayer/gold/", MaterialClass::Chrome),
];

/// Curated stock `pak0.pk3` texture/model directory families used as a fallback when neither
/// explicit `SurfaceParms` nor filename tokens identify a more specific material.
///
/// Must stay sorted lexicographically by prefix for binary search in [`lookup_dir_family`].
/// Every entry has exactly two `/`-terminated ASCII lowercase segments of length at most
/// [`MAX_DIR_FAMILY_PREFIX_LEN`].
pub(super) const STOCK_DIR_FAMILIES: &[(&str, MaterialClass)] = &[
    ("models/characters/", MaterialClass::Cloth),
    ("models/foliage/", MaterialClass::GrassFoliage),
    ("models/furniture/", MaterialClass::DryWood),
    ("models/players/", MaterialClass::Cloth),
    ("textures/assault/", MaterialClass::WeatheredConcrete),
    ("textures/assault_rock/", MaterialClass::RoughStone),
    ("textures/battery_wall/", MaterialClass::WeatheredConcrete),
    ("textures/broken_castle/", MaterialClass::RoughStone),
    ("textures/bunker_sd/", MaterialClass::WeatheredConcrete),
    ("textures/castle_door/", MaterialClass::DryWood),
    ("textures/castle_wall/", MaterialClass::RoughStone),
    ("textures/castle_wood/", MaterialClass::DryWood),
    ("textures/cathedrale_wall/", MaterialClass::RoughStone),
    ("textures/chat_wood/", MaterialClass::DryWood),
    ("textures/chateau/", MaterialClass::RoughStone),
    ("textures/desert_sd/", MaterialClass::DirtSand),
    ("textures/doors/", MaterialClass::DryWood),
    ("textures/egypt_door_sd/", MaterialClass::DryWood),
    ("textures/egypt_floor_sd/", MaterialClass::RoughStone),
    ("textures/egypt_trim_sd/", MaterialClass::RoughStone),
    ("textures/egypt_walls_sd/", MaterialClass::RoughStone),
    ("textures/egypt_walls_xp/", MaterialClass::RoughStone),
    ("textures/egypt_wood_sd/", MaterialClass::DryWood),
    ("textures/factory_sd/", MaterialClass::WeatheredConcrete),
    ("textures/forest_sd/", MaterialClass::DirtSand),
    ("textures/graveyard/", MaterialClass::RoughStone),
    ("textures/metal_misc/", MaterialClass::BareMetal),
    ("textures/metals_sd/", MaterialClass::BareMetal),
    ("textures/miltary_wall/", MaterialClass::WeatheredConcrete),
    ("textures/occult/", MaterialClass::RoughStone),
    ("textures/rubble/", MaterialClass::DirtSand),
    ("textures/seawall_wall/", MaterialClass::WeatheredConcrete),
    ("textures/sleepy/", MaterialClass::WeatheredConcrete),
    ("textures/snow/", MaterialClass::Snow),
    ("textures/snow_sd/", MaterialClass::Snow),
    ("textures/stone/", MaterialClass::RoughStone),
    ("textures/temperate_sd/", MaterialClass::DirtSand),
    ("textures/terrain/", MaterialClass::DirtSand),
    ("textures/tobruk_roof_sd/", MaterialClass::WeatheredConcrete),
    ("textures/tobruk_wall_sd/", MaterialClass::WeatheredConcrete),
    ("textures/town_floor/", MaterialClass::WeatheredConcrete),
    ("textures/town_roof/", MaterialClass::WeatheredConcrete),
    ("textures/town_wall/", MaterialClass::WeatheredConcrete),
    ("textures/town_wood/", MaterialClass::DryWood),
    ("textures/tree/", MaterialClass::GrassFoliage),
    ("textures/village/", MaterialClass::WeatheredConcrete),
    (
        "textures/village_interior/",
        MaterialClass::WeatheredConcrete,
    ),
    ("textures/wood/", MaterialClass::DryWood),
    ("textures/xlab_floor/", MaterialClass::WeatheredConcrete),
    ("textures/xlab_wall/", MaterialClass::WeatheredConcrete),
];

/// Maximum byte length of any prefix in [`STOCK_DIR_FAMILIES`].
pub(super) const MAX_DIR_FAMILY_PREFIX_LEN: usize = 26;

pub(super) const TF_LAVA: u32 = 1 << 0;
pub(super) const TF_SLIME: u32 = 1 << 1;
pub(super) const TF_PUDDLE: u32 = 1 << 2;
pub(super) const TF_ICE_NON_WATER: u32 = 1 << 3;
pub(super) const TF_WATER: u32 = 1 << 4;
pub(super) const TF_GLASS: u32 = 1 << 5;
pub(super) const TF_EMISSIVE: u32 = 1 << 6;
pub(super) const TF_PAINTED_ARMOR: u32 = 1 << 7;
pub(super) const TF_CHROME: u32 = 1 << 8;
pub(super) const TF_BARE_METAL: u32 = 1 << 9;
pub(super) const TF_ICE: u32 = 1 << 10;
pub(super) const TF_SNOW: u32 = 1 << 11;
pub(super) const TF_WET: u32 = 1 << 12;
pub(super) const TF_WOOD: u32 = 1 << 13;
pub(super) const TF_GRASS: u32 = 1 << 14;
pub(super) const TF_CLOTH: u32 = 1 << 15;
pub(super) const TF_DIRT_SAND: u32 = 1 << 16;
pub(super) const TF_ROUGH_STONE: u32 = 1 << 17;
pub(super) const TF_CONCRETE: u32 = 1 << 18;
pub(super) const TF_GENERIC_TERRAIN: u32 = 1 << 19;

/// Maximum byte length of any ASCII lowercase keyword in [`KEYWORD_FLAGS`].
pub(super) const MAX_KEYWORD_LEN: usize = 14;

/// Sorted ASCII lowercase keyword-to-bitmask table searched once per stem token via binary search.
pub(super) const KEYWORD_FLAGS: &[(&str, u32)] = &[
    ("acid", TF_SLIME),
    ("afloor", TF_CONCRETE),
    ("alu", TF_BARE_METAL),
    ("aluminium", TF_BARE_METAL),
    ("aluminum", TF_BARE_METAL),
    ("ametal", TF_BARE_METAL),
    ("armor", TF_PAINTED_ARMOR),
    ("armour", TF_PAINTED_ARMOR),
    ("ash", TF_DIRT_SAND),
    ("asphalt", TF_CONCRETE),
    ("atruss", TF_BARE_METAL),
    ("awall", TF_CONCRETE),
    ("bags", TF_CLOTH),
    ("banner", TF_CLOTH),
    ("banners", TF_CLOTH),
    ("barb", TF_BARE_METAL),
    ("bark", TF_WOOD),
    ("barrel", TF_BARE_METAL),
    ("barrels", TF_BARE_METAL),
    ("bars", TF_BARE_METAL),
    ("beam", TF_WOOD),
    ("beams", TF_WOOD),
    ("bedlinen", TF_CLOTH),
    ("bedlinenpillow", TF_CLOTH),
    ("bench", TF_WOOD),
    ("bigblock", TF_ROUGH_STONE),
    ("bigpuddle", TF_PUDDLE | TF_DIRT_SAND),
    ("bigrock", TF_ROUGH_STONE),
    ("blitz", TF_PAINTED_ARMOR),
    ("block", TF_ROUGH_STONE),
    ("board", TF_WOOD),
    ("boards", TF_WOOD),
    ("boots", TF_CLOTH),
    ("borderroad", TF_DIRT_SAND),
    ("boulder", TF_ROUGH_STONE),
    ("branch", TF_GRASS),
    ("branches", TF_GRASS),
    ("bracket", TF_BARE_METAL),
    ("brackets", TF_BARE_METAL),
    ("brass", TF_CHROME),
    ("brick", TF_ROUGH_STONE),
    ("bricks", TF_ROUGH_STONE),
    ("bricktrim", TF_ROUGH_STONE),
    ("bronze", TF_CHROME),
    ("bulb", TF_EMISSIVE),
    ("bulbs", TF_EMISSIVE),
    ("bunker", TF_CONCRETE),
    ("bunkertrim", TF_CONCRETE),
    ("bunkerwall", TF_CONCRETE),
    ("bush", TF_GRASS),
    ("bushes", TF_GRASS),
    ("cable", TF_BARE_METAL),
    ("cables", TF_BARE_METAL),
    ("cage", TF_BARE_METAL),
    ("canvas", TF_CLOTH),
    ("carpet", TF_CLOTH),
    ("castle", TF_ROUGH_STONE),
    ("cathedral", TF_ROUGH_STONE),
    ("cathedrale", TF_ROUGH_STONE),
    ("ceiling", TF_CONCRETE),
    ("cement", TF_CONCRETE),
    ("chain", TF_BARE_METAL),
    ("chains", TF_BARE_METAL),
    ("chair", TF_WOOD),
    ("chrome", TF_CHROME),
    ("churchill", TF_PAINTED_ARMOR),
    ("chwood", TF_WOOD),
    ("cinder", TF_DIRT_SAND),
    ("cliff", TF_ROUGH_STONE),
    ("cloth", TF_CLOTH),
    ("coal", TF_DIRT_SAND),
    ("cobble", TF_ROUGH_STONE),
    ("cobblestone", TF_ROUGH_STONE),
    ("column", TF_ROUGH_STONE),
    ("concrete", TF_CONCRETE),
    ("copper", TF_CHROME),
    ("crate", TF_WOOD),
    ("crates", TF_WOOD),
    ("ctrim", TF_CONCRETE),
    ("curb", TF_CONCRETE),
    ("curtain", TF_CLOTH),
    ("curtains", TF_CLOTH),
    ("cwood", TF_WOOD),
    ("damp", TF_WET),
    ("debri", TF_DIRT_SAND),
    ("debris", TF_DIRT_SAND),
    ("desk", TF_WOOD),
    ("dirt", TF_DIRT_SAND),
    ("door", TF_WOOD),
    ("doors", TF_WOOD),
    ("duct", TF_BARE_METAL),
    ("ducts", TF_BARE_METAL),
    ("dust", TF_DIRT_SAND),
    ("dusty", TF_DIRT_SAND),
    ("earth", TF_DIRT_SAND),
    ("fabric", TF_CLOTH),
    ("fern", TF_GRASS),
    ("ferns", TF_GRASS),
    ("fire", TF_EMISSIVE),
    ("flag", TF_CLOTH),
    ("flags", TF_CLOTH),
    ("flagstone", TF_ROUGH_STONE),
    ("flame", TF_EMISSIVE),
    ("flames", TF_EMISSIVE),
    ("floor", TF_CONCRETE),
    ("floorboard", TF_WOOD),
    ("foliage", TF_GRASS),
    ("frost", TF_ICE),
    ("generator", TF_BARE_METAL),
    ("girder", TF_BARE_METAL),
    ("girders", TF_BARE_METAL),
    ("glacier", TF_ICE),
    ("glass", TF_GLASS),
    ("glow", TF_EMISSIVE),
    ("gold", TF_CHROME),
    ("granite", TF_ROUGH_STONE),
    ("grass", TF_GRASS),
    ("grassfoliage", TF_GRASS),
    ("grate", TF_BARE_METAL),
    ("grates", TF_BARE_METAL),
    ("grave", TF_ROUGH_STONE),
    ("gravel", TF_DIRT_SAND),
    ("graveyard", TF_ROUGH_STONE),
    ("grill", TF_BARE_METAL),
    ("grille", TF_BARE_METAL),
    ("ground", TF_GENERIC_TERRAIN),
    ("guardh", TF_CONCRETE),
    ("guardrail", TF_BARE_METAL),
    ("guardrails", TF_BARE_METAL),
    ("halftrack", TF_PAINTED_ARMOR),
    ("handrail", TF_BARE_METAL),
    ("handrails", TF_BARE_METAL),
    ("hedge", TF_GRASS),
    ("hedgehog", TF_BARE_METAL),
    ("hedgehogs", TF_BARE_METAL),
    ("hedges", TF_GRASS),
    ("ice", TF_ICE_NON_WATER | TF_ICE),
    ("icelake", TF_ICE_NON_WATER | TF_ICE),
    ("icicle", TF_ICE_NON_WATER | TF_ICE),
    ("iron", TF_BARE_METAL),
    ("ivy", TF_GRASS),
    ("jagdpanther", TF_PAINTED_ARMOR),
    ("lake", TF_WATER),
    ("lamp", TF_EMISSIVE),
    ("lamps", TF_EMISSIVE),
    ("lava", TF_LAVA),
    ("leaf", TF_GRASS),
    ("leaves", TF_GRASS),
    ("linen", TF_CLOTH),
    ("lmterrain", TF_GENERIC_TERRAIN),
    ("log", TF_WOOD),
    ("logs", TF_WOOD),
    ("machine", TF_BARE_METAL),
    ("magma", TF_LAVA),
    ("marble", TF_CONCRETE),
    ("marblefloor", TF_CONCRETE),
    ("masonry", TF_ROUGH_STONE),
    ("mdoor", TF_BARE_METAL),
    ("menhir", TF_ROUGH_STONE),
    ("metal", TF_BARE_METAL),
    ("metaltrim", TF_BARE_METAL),
    ("minemetal", TF_BARE_METAL),
    ("mirror", TF_CHROME),
    ("mortar", TF_CONCRETE),
    ("moss", TF_GRASS),
    ("mud", TF_DIRT_SAND),
    ("muddy", TF_DIRT_SAND),
    ("mxdebri", TF_DIRT_SAND),
    ("mxrock", TF_ROUGH_STONE),
    ("mxsnow", TF_SNOW),
    ("neon", TF_EMISSIVE),
    ("ocean", TF_WATER),
    ("pallet", TF_WOOD),
    ("panel", TF_CONCRETE),
    ("panzer", TF_PAINTED_ARMOR),
    ("path", TF_DIRT_SAND),
    ("pavement", TF_ROUGH_STONE),
    ("pendant", TF_BARE_METAL),
    ("pillar", TF_ROUGH_STONE),
    ("pillow", TF_CLOTH),
    ("pine", TF_GRASS),
    ("pipe", TF_BARE_METAL),
    ("pipes", TF_BARE_METAL),
    ("plank", TF_WOOD),
    ("planks", TF_WOOD),
    ("plant", TF_GRASS),
    ("plants", TF_GRASS),
    ("plaster", TF_CONCRETE),
    ("polish", TF_CHROME),
    ("polished", TF_CHROME),
    ("pond", TF_WATER),
    ("puddle", TF_PUDDLE | TF_DIRT_SAND),
    ("quarry", TF_ROUGH_STONE),
    ("rafter", TF_WOOD),
    ("rail", TF_BARE_METAL),
    ("railing", TF_BARE_METAL),
    ("railings", TF_BARE_METAL),
    ("rails", TF_BARE_METAL),
    ("river", TF_WATER),
    ("riverbed", TF_ICE_NON_WATER | TF_DIRT_SAND),
    ("rivet", TF_BARE_METAL),
    ("rivets", TF_BARE_METAL),
    ("road", TF_DIRT_SAND),
    ("rock", TF_ROUGH_STONE),
    ("rocks", TF_ROUGH_STONE),
    ("roof", TF_CONCRETE),
    ("roughbrick", TF_ROUGH_STONE),
    ("rubble", TF_DIRT_SAND),
    ("rug", TF_CLOTH),
    ("rugs", TF_CLOTH),
    ("ruin", TF_ROUGH_STONE),
    ("ruins", TF_ROUGH_STONE),
    ("sand", TF_DIRT_SAND),
    ("sandbag", TF_CLOTH),
    ("sandbags", TF_CLOTH),
    ("sandstone", TF_ROUGH_STONE),
    ("sandy", TF_DIRT_SAND),
    ("sandygrass", TF_DIRT_SAND),
    ("sdkfz", TF_PAINTED_ARMOR),
    ("sea", TF_WATER),
    ("seawall", TF_CONCRETE),
    ("sherman", TF_PAINTED_ARMOR),
    ("shine", TF_CHROME),
    ("shiny", TF_CHROME),
    ("shrub", TF_GRASS),
    ("shrubs", TF_GRASS),
    ("shudder", TF_WOOD),
    ("shutter", TF_WOOD),
    ("silver", TF_CHROME),
    ("slate", TF_ROUGH_STONE),
    ("slick", TF_WET),
    ("slime", TF_SLIME),
    ("snow", TF_SNOW),
    ("snowdetail", TF_SNOW),
    ("snowdrift", TF_SNOW),
    ("snowfade", TF_SNOW),
    ("snowy", TF_SNOW),
    ("soil", TF_DIRT_SAND),
    ("stairs", TF_CONCRETE),
    ("steel", TF_BARE_METAL),
    ("steelplate", TF_BARE_METAL),
    ("step", TF_CONCRETE),
    ("steps", TF_CONCRETE),
    ("stone", TF_ROUGH_STONE),
    ("stucco", TF_CONCRETE),
    ("table", TF_WOOD),
    ("tankhull", TF_PAINTED_ARMOR),
    ("tapestry", TF_CLOTH),
    ("tarmac", TF_CONCRETE),
    ("tarp", TF_CLOTH),
    ("tarpaulin", TF_CLOTH),
    ("tent", TF_CLOTH),
    ("tents", TF_CLOTH),
    ("terrain", TF_GENERIC_TERRAIN),
    ("tile", TF_CONCRETE),
    ("tiles", TF_CONCRETE),
    ("timber", TF_WOOD),
    ("tinfx", TF_CHROME),
    ("tobruk", TF_CONCRETE),
    ("trail", TF_DIRT_SAND),
    ("tree", TF_GRASS),
    ("trees", TF_GRASS),
    ("trim", TF_CONCRETE),
    ("trunck", TF_WOOD),
    ("trunk", TF_WOOD),
    ("truss", TF_BARE_METAL),
    ("turret", TF_PAINTED_ARMOR),
    ("uniform", TF_CLOTH),
    ("valve", TF_BARE_METAL),
    ("valves", TF_BARE_METAL),
    ("vent", TF_BARE_METAL),
    ("vents", TF_BARE_METAL),
    ("vine", TF_GRASS),
    ("vines", TF_GRASS),
    ("wall", TF_CONCRETE),
    ("walltest", TF_CONCRETE),
    ("water", TF_WATER),
    ("weapon", TF_PAINTED_ARMOR),
    ("weapons", TF_PAINTED_ARMOR),
    ("weed", TF_GRASS),
    ("weeds", TF_GRASS),
    ("wet", TF_WET),
    ("wetcobble", TF_WET),
    ("wetroad", TF_WET),
    ("wetstone", TF_WET),
    ("window", TF_GLASS),
    ("windows", TF_GLASS),
    ("windshield", TF_GLASS),
    ("wire", TF_BARE_METAL),
    ("wood", TF_WOOD),
    ("wooden", TF_WOOD),
    ("xconcrete", TF_CONCRETE),
    ("xfloor", TF_CONCRETE),
    ("xmetal", TF_BARE_METAL),
    ("xpanel", TF_CONCRETE),
    ("xtrim", TF_CONCRETE),
];

/// Bitmask of keyword groups matched across a shader's filename stem and primary diffuse stem,
/// scanned once per shader using a small stack buffer.
#[derive(Clone, Copy, Default)]
pub(super) struct StemTokens(u32);

impl StemTokens {
    pub(super) fn from_stems(shader_stem: &str, diffuse_stem: Option<&str>) -> Self {
        let mut flags = 0u32;
        Self::scan(shader_stem, &mut flags);
        if let Some(stem) = diffuse_stem.filter(|&s| s != shader_stem) {
            Self::scan(stem, &mut flags);
        }
        Self(flags)
    }

    #[inline]
    pub(super) const fn has(self, flag: u32) -> bool {
        (self.0 & flag) != 0
    }

    /// Splits `stem` into maximal ASCII alphabetic runs, lowercases each candidate on the stack,
    /// and ORs its matched keyword flags into `flags`.
    fn scan(stem: &str, flags: &mut u32) {
        let bytes = stem.as_bytes();
        let mut i = 0;
        let mut buf = [0u8; MAX_KEYWORD_LEN];
        while i < bytes.len() {
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let len = i - start;
            if len == 0 || len > MAX_KEYWORD_LEN {
                continue;
            }
            for (dst, &src) in buf[..len].iter_mut().zip(&bytes[start..i]) {
                *dst = src.to_ascii_lowercase();
            }
            if let Ok(tok) = std::str::from_utf8(&buf[..len])
                && let Ok(idx) = KEYWORD_FLAGS.binary_search_by_key(&tok, |&(kw, _)| kw)
            {
                *flags |= KEYWORD_FLAGS[idx].1;
            }
        }
    }
}

pub(super) fn classify_from_surface_parms(
    parms: SurfaceParms,
    tokens: StemTokens,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> Option<MaterialClass> {
    if parms.contains(SurfaceParms::SLICK) {
        return Some(MaterialClass::Ice);
    }
    if parms.contains(SurfaceParms::METALSTEPS) {
        let is_chrome = (has_env_map && !envmap_under_diffuse_coat) || tokens.has(TF_CHROME);
        return Some(if is_chrome {
            MaterialClass::Chrome
        } else {
            MaterialClass::BareMetal
        });
    }
    if parms.contains(SurfaceParms::SNOWSTEPS) {
        return Some(MaterialClass::Snow);
    }
    if parms.contains(SurfaceParms::WOODSTEPS) {
        return Some(MaterialClass::DryWood);
    }
    if parms.contains(SurfaceParms::GRASSSTEPS) {
        return Some(MaterialClass::GrassFoliage);
    }
    if parms.intersects(SurfaceParms::GRAVELSTEPS | SurfaceParms::RUBBLESTEPS) {
        return Some(MaterialClass::DirtSand);
    }
    if parms.contains(SurfaceParms::CARPETSTEPS) {
        return Some(MaterialClass::Cloth);
    }
    if parms.contains(SurfaceParms::STONESTEPS) {
        return Some(MaterialClass::RoughStone);
    }
    if parms.contains(SurfaceParms::ROOFSTEPS) {
        return Some(MaterialClass::WeatheredConcrete);
    }
    None
}

pub(super) fn classify_from_stem_tokens(
    tokens: StemTokens,
    has_env_map: bool,
    envmap_under_diffuse_coat: bool,
) -> Option<MaterialClass> {
    if tokens.has(TF_PAINTED_ARMOR) {
        return Some(MaterialClass::PaintedArmor);
    }
    if tokens.has(TF_CHROME) {
        return Some(MaterialClass::Chrome);
    }
    if tokens.has(TF_BARE_METAL) {
        return Some(if has_env_map && !envmap_under_diffuse_coat {
            MaterialClass::Chrome
        } else {
            MaterialClass::BareMetal
        });
    }
    if tokens.has(TF_ICE) {
        return Some(MaterialClass::Ice);
    }
    if tokens.has(TF_SNOW) {
        return Some(MaterialClass::Snow);
    }
    if tokens.has(TF_WET) {
        return Some(MaterialClass::WetStone);
    }
    if tokens.has(TF_WOOD) {
        return Some(MaterialClass::DryWood);
    }
    if tokens.has(TF_GRASS) {
        return Some(MaterialClass::GrassFoliage);
    }
    if tokens.has(TF_CLOTH) {
        return Some(MaterialClass::Cloth);
    }
    if tokens.has(TF_DIRT_SAND) {
        return Some(MaterialClass::DirtSand);
    }
    if tokens.has(TF_ROUGH_STONE) {
        return Some(MaterialClass::RoughStone);
    }
    if tokens.has(TF_CONCRETE) {
        return Some(MaterialClass::WeatheredConcrete);
    }
    if tokens.has(TF_GENERIC_TERRAIN) {
        return Some(MaterialClass::DirtSand);
    }
    None
}

/// Case-insensitive forward-slash prefix match against [`STOCK_PRIORITY_PREFIXES`], checking the
/// shader name first and then the primary diffuse texture path.
pub(super) fn lookup_priority_prefix(
    shader_name: &str,
    diffuse_path: Option<&str>,
) -> Option<MaterialClass> {
    let find = |path: &str| {
        let trimmed = path.trim_start_matches(['/', '\\']);
        if !starts_with_path_ci(trimmed, "models/") {
            return None;
        }
        STOCK_PRIORITY_PREFIXES
            .iter()
            .find_map(|&(prefix, class)| starts_with_path_ci(trimmed, prefix).then_some(class))
    };
    find(shader_name).or_else(|| diffuse_path.filter(|&p| p != shader_name).and_then(find))
}

/// Case-insensitive forward-slash two-segment directory lookup against sorted
/// [`STOCK_DIR_FAMILIES`], checking the shader name first and then the primary diffuse texture
/// path.
pub(super) fn lookup_dir_family(
    shader_name: &str,
    diffuse_path: Option<&str>,
) -> Option<MaterialClass> {
    let find = |path: &str| {
        let mut buf = [0u8; MAX_DIR_FAMILY_PREFIX_LEN];
        let prefix = two_segment_prefix(path, &mut buf)?;
        STOCK_DIR_FAMILIES
            .binary_search_by_key(&prefix, |&(p, _)| p)
            .ok()
            .map(|idx| STOCK_DIR_FAMILIES[idx].1)
    };
    find(shader_name).or_else(|| diffuse_path.filter(|&p| p != shader_name).and_then(find))
}

/// Normalizes the leading two path segments (including the trailing `/`, e.g.
/// `"textures/bunker_sd/"`) into `buf` in ASCII lowercase with forward slashes.
fn two_segment_prefix<'a>(
    path: &str,
    buf: &'a mut [u8; MAX_DIR_FAMILY_PREFIX_LEN],
) -> Option<&'a str> {
    let trimmed = path.trim_start_matches(['/', '\\']).as_bytes();
    let mut slashes = 0u8;
    for (len, &b) in trimmed.iter().enumerate() {
        if len >= buf.len() || !b.is_ascii() {
            return None;
        }
        let norm = if b == b'\\' {
            b'/'
        } else {
            b.to_ascii_lowercase()
        };
        buf[len] = norm;
        if norm == b'/' {
            slashes += 1;
            if slashes == 2 {
                return std::str::from_utf8(&buf[..=len]).ok();
            }
        }
    }
    None
}

fn starts_with_path_ci(path: &str, prefix: &str) -> bool {
    let p = path.as_bytes();
    let pre = prefix.as_bytes();
    if p.len() < pre.len() {
        return false;
    }
    p[..pre.len()].iter().zip(pre.iter()).all(|(&a, &b)| {
        let norm_a = if a == b'\\' { b'/' } else { a };
        norm_a.eq_ignore_ascii_case(&b)
    })
}
