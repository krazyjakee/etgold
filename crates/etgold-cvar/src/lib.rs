//! Typed cvars with idTech3 flags, Quake `InfoString`s, `.cfg` command parser,
//! and Wolfenstein: Enemy Territory color spans.

pub mod color;
pub mod error;
pub mod flags;
pub mod info_string;
pub mod parser;
pub mod registry;
pub mod svcvar;
pub mod tokenize;

pub use color::{
    ColorSpan, ET_COLOR_TABLE, EtColor, parse_color_spans, parse_et_color, parse_et_color_rgba8,
    strip_colors,
};
pub use error::CvarError;
pub use flags::CvarFlags;
pub use info_string::{InfoString, MAX_INFO_STRING};
pub use parser::{
    CommandLine, ConfigCommand, MAX_VSTR_DEPTH, ParsedCommand, parse_cfg, tokenize_commands,
};
pub use registry::{Cvar, CvarRegistry};
pub use svcvar::{
    MAX_SVCVARS, SvCvarEnforcer, SvCvarMode, SvCvarRule, c_atof, c_atoi, c_atoi_i64, parse_sv_cvars,
};
pub use tokenize::{CmdArgs, TokenizeOptions};
