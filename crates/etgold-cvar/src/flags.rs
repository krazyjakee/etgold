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
        /// Unsafe system cvar; archived as `seta x "v" unsafe` (`CVAR_UNSAFE`).
        const UNSAFE              = 0x0000_1000;
        /// Advertised in OOB `getstatus` / `serverinfo` without triggering automatic `cs 0`
        /// broadcasts on change (`CVAR_SERVERINFO_NOUPDATE`, `BIT(13)`).
        const SERVERINFO_NOUPDATE = 0x0000_2000;
        /// Created by a server's `systeminfo`; cleared on engine registration
        /// (`CVAR_SERVER_CREATED`).
        const SERVER_CREATED      = 0x0000_4000;
        /// Cannot be modified by a server or VM, only locally (`CVAR_PROTECTED`).
        const PROTECTED      = 0x0001_0000;
        /// Hidden from console tab-completion (`CVAR_NOTABCOMPLETE`).
        const NOTABCOMPLETE  = 0x0004_0000;
        /// Not written to the config while it equals its default (`CVAR_NODEFAULT`).
        const NODEFAULT      = 0x0008_0000;
    }
}

impl CvarFlags {
    /// Mask of flags whose cvars are serialized into Quake `InfoString`s.
    pub const INFO_MASK: Self = Self::USERINFO
        .union(Self::SERVERINFO)
        .union(Self::SYSTEMINFO)
        .union(Self::WOLFINFO);

    /// `CVAR_ARCHIVE_ND`: archived, but only when changed from the default.
    pub const ARCHIVE_ND: Self = Self::ARCHIVE.union(Self::NODEFAULT);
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
        // ET:Legacy extensions (`q_shared.h` BIT(12), BIT(13), BIT(14), BIT(16), BIT(18), BIT(19)).
        assert_eq!(CvarFlags::UNSAFE.bits(), 1 << 12);
        assert_eq!(CvarFlags::SERVERINFO_NOUPDATE.bits(), 1 << 13);
        assert_eq!(CvarFlags::SERVER_CREATED.bits(), 1 << 14);
        assert_eq!(CvarFlags::PROTECTED.bits(), 1 << 16);
        assert_eq!(CvarFlags::NOTABCOMPLETE.bits(), 1 << 18);
        assert_eq!(CvarFlags::NODEFAULT.bits(), 1 << 19);

        assert_eq!(CvarFlags::default(), CvarFlags::empty());
        let combined = CvarFlags::ARCHIVE | CvarFlags::USERINFO;
        assert!(combined.contains(CvarFlags::ARCHIVE));
        assert!(combined.contains(CvarFlags::USERINFO));
        assert!(!combined.contains(CvarFlags::CHEAT));
    }
}
