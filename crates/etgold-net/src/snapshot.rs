//! Protocol 84 server message parser (`svc_gamestate`, `svc_snapshot`, `svc_serverCommand`,
//! `svc_download`) and 32-entry delta snapshot history ring (`client/cl_parse.c`).

mod gamestate;
mod history;
mod parse;
#[cfg(test)]
mod tests;
mod write;

pub use gamestate::{
    DL_FLAG_DISCON, DL_FLAG_URL, DLTYPE_WWW, DownloadBlock, DownloadMessage, Gamestate,
    ServerEvent, ServerMessage,
};
pub(crate) use gamestate::{SharedServerEvent, SharedServerMessage, resolve_systeminfo_profile};
pub use history::{InlineAreaMask, Snapshot, SnapshotHistory};
pub(crate) use parse::parse_server_message_shared;
pub use parse::{
    parse_download, parse_gamestate, parse_packet_entities, parse_packet_entities_into,
    parse_server_message,
};
pub use write::{
    write_download_block, write_gamestate, write_snapshot, write_snapshot_with_raw,
    write_snapshot_with_slice,
};
