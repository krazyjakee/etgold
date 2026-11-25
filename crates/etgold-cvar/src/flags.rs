//! idTech3 / Wolfenstein: Enemy Territory cvar flags (`CVAR_*`).

use bitflags::bitflags;
use serde::{Deserialize, Serialize};

bitflags! {
    /// Bitflags controlling cvar persistence, network replication, and write protection.
    ///
    /// Bit assignments match canonical Wolfenstein: Enemy Territory (`q_shared.h`).
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct CvarFlags: u32 {
        /// Saved to `etconfig.cfg` via `seta`.
        const ARCHIVE      = 0x0001;
        /// Replicated from client to server in the `userinfo` `InfoString`.
        const USERINFO     = 0x0002;
        /// Advertised by servers in the `serverinfo` `InfoString`.
        const SERVERINFO   = 0x0004;
        /// Replicated from server to all clients in the `systeminfo` `InfoString`.
        const SYSTEMINFO   = 0x0008;
        /// Write-protected after startup initialization (can only be set via CLI or forced).
        const INIT         = 0x0010;
        /// Changes are stored as a latched value until [`crate::CvarRegistry::apply_latched`].
        const LATCH        = 0x0020;
        /// Read-only display cvar; cannot be modified by users.
        const ROM          = 0x0040;
        /// Created dynamically by a user `set` command before engine registration.
        const USER_CREATED = 0x0080;
        /// Temporary cvar; mutable without cheats enabled and never archived.
        const TEMP         = 0x0100;
        /// Cannot be modified unless cheats are enabled.
        const CHEAT        = 0x0200;
        /// Preserved across `cvar_restart` / [`crate::CvarRegistry::reset_all`].
        const NORESTART    = 0x0400;
        /// Wolfenstein: Enemy Territory multiplayer info (`CVAR_WOLFINFO`).
        const WOLFINFO     = 0x0800;
    }
}

impl CvarFlags {
    /// Mask of flags whose cvars are serialized into Quake `InfoString`s.
    pub const INFO_MASK: Self = Self::USERINFO
        .union(Self::SERVERINFO)
        .union(Self::SYSTEMINFO)
        .union(Self::WOLFINFO);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_idtech3_bit_values() {
        assert_eq!(CvarFlags::ARCHIVE.bits(), 0x0001);
        assert_eq!(CvarFlags::USERINFO.bits(), 0x0002);
        assert_eq!(CvarFlags::SERVERINFO.bits(), 0x0004);
        assert_eq!(CvarFlags::SYSTEMINFO.bits(), 0x0008);
        assert_eq!(CvarFlags::INIT.bits(), 0x0010);
        assert_eq!(CvarFlags::LATCH.bits(), 0x0020);
        assert_eq!(CvarFlags::ROM.bits(), 0x0040);
        assert_eq!(CvarFlags::USER_CREATED.bits(), 0x0080);
        assert_eq!(CvarFlags::TEMP.bits(), 0x0100);
        assert_eq!(CvarFlags::CHEAT.bits(), 0x0200);
        assert_eq!(CvarFlags::NORESTART.bits(), 0x0400);
        assert_eq!(CvarFlags::WOLFINFO.bits(), 0x0800);

        assert_eq!(CvarFlags::default(), CvarFlags::empty());
        let combined = CvarFlags::ARCHIVE | CvarFlags::USERINFO;
        assert!(combined.contains(CvarFlags::ARCHIVE));
        assert!(combined.contains(CvarFlags::USERINFO));
        assert!(!combined.contains(CvarFlags::CHEAT));
    }
}
