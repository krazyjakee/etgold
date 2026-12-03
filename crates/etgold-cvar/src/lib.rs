//! Typed cvars with idTech3 flags, Quake `InfoString`s, `.cfg` command parser,
//! and Wolfenstein: Enemy Territory color spans.

pub mod color;
pub mod error;
pub mod flags;
pub mod info_string;
pub mod numeric;
pub mod parser;
pub mod registry;
pub mod svcvar;
pub mod tokenize;

pub use color::{ColorSpan, ET_COLOR_TABLE, EtColor, parse_color_spans, strip_colors};
pub use error::CvarError;
pub use flags::CvarFlags;
pub use info_string::{
    BIG_INFO_STRING, BigInfoString, InfoString, MAX_INFO_STRING, info_value, info_value_for_key,
};
pub use numeric::{atof, atoi};
pub use parser::{ConfigCommand, MAX_VSTR_DEPTH, parse_cfg, tokenize_commands};
pub use registry::{Cvar, CvarRegistry};
pub use svcvar::{MAX_SVCVARS, SvCvarEnforcer, SvCvarMode, SvCvarRule, parse_sv_cvars};
pub use tokenize::CmdArgs;
