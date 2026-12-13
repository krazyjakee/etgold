//! Pure-Rust binary header CPU architecture inspection for native mod libraries.
//!
//! Legacy W:ET mods (`etpro`, `jaymod`, `silent`, `nitmod`) and PunkBuster ship native `.so`,
//! `.dll`, or `.dylib` libraries that may be 32-bit x86 (`i386` / `x86`) rather than matching the
//! host process. Inspecting the ELF, PE, or Mach-O header upfront lets the client and dedicated
//! server produce clear diagnostics or route 32-bit modules to an out-of-process bridge before
//! attempting `dlopen` / `LoadLibrary`.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// Detected executable / shared-library CPU architecture from an ELF, PE, or Mach-O binary header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BinaryArch {
    /// 32-bit x86 (`EM_386` / `IMAGE_FILE_MACHINE_I386` / `CPU_TYPE_X86`).
    X86_32,
    /// 64-bit x86_64 (`EM_X86_64` / `IMAGE_FILE_MACHINE_AMD64` / `CPU_TYPE_X86_64`).
    X86_64,
    /// 64-bit ARM64 (`EM_AARCH64` / `IMAGE_FILE_MACHINE_ARM64` / `CPU_TYPE_ARM64`).
    Aarch64,
    /// Unrecognized, truncated, or unsupported binary format.
    Unknown,
}

impl BinaryArch {
    /// Returns the architecture of the currently running ETGold process.
    #[must_use]
    pub const fn host() -> Self {
        #[cfg(target_arch = "x86")]
        {
            Self::X86_32
        }
        #[cfg(target_arch = "x86_64")]
        {
            Self::X86_64
        }
        #[cfg(target_arch = "aarch64")]
        {
            Self::Aarch64
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            Self::Unknown
        }
    }

    /// Returns `true` when this binary requires an out-of-process 32-bit bridge on the current
    /// host architecture.
    #[must_use]
    pub const fn requires_32bit_bridge(self) -> bool {
        matches!(self, Self::X86_32) && !matches!(Self::host(), Self::X86_32)
    }

    /// Human-readable architecture label for diagnostics, logs, and dialogs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_32 => "x86 (32-bit)",
            Self::X86_64 => "x86_64 (64-bit)",
            Self::Aarch64 => "arm64 (64-bit)",
            Self::Unknown => "unknown",
        }
    }
}

/// Inspects the header bytes of an ELF (`.so`), PE (`.dll`), or Mach-O (`.dylib`) module binary
/// and returns its [`BinaryArch`]. Never panics on truncated, malformed, or hostile inputs.
#[must_use]
pub fn inspect_binary_arch(bytes: &[u8]) -> BinaryArch {
    // ELF: 0x7F 'E' 'L' 'F', e_ident[4] = class (1=32, 2=64), e_ident[5] = data (1=LE, 2=BE),
    // e_machine at offset 18..20.
    if bytes.len() >= 20 && &bytes[0..4] == b"\x7fELF" {
        let class = bytes[4];
        let endian = bytes[5];
        let machine = match endian {
            1 => u16::from_le_bytes([bytes[18], bytes[19]]),
            2 => u16::from_be_bytes([bytes[18], bytes[19]]),
            _ => return BinaryArch::Unknown,
        };
        return match (class, machine) {
            (1, 3) => BinaryArch::X86_32,    // ELFCLASS32 + EM_386
            (2, 62) => BinaryArch::X86_64,   // ELFCLASS64 + EM_X86_64
            (2, 183) => BinaryArch::Aarch64, // ELFCLASS64 + EM_AARCH64
            _ => BinaryArch::Unknown,
        };
    }

    // PE / COFF: 'M' 'Z', e_lfanew (u32 LE) at 0x3C..0x40, "PE\0\0" + u16 LE Machine.
    if bytes.len() >= 0x40 && &bytes[0..2] == b"MZ" {
        let pe_off =
            u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
        if let Some(pe_hdr) = bytes.get(pe_off..pe_off.saturating_add(6))
            && &pe_hdr[0..4] == b"PE\0\0"
        {
            let machine = u16::from_le_bytes([pe_hdr[4], pe_hdr[5]]);
            return match machine {
                0x014c => BinaryArch::X86_32,  // IMAGE_FILE_MACHINE_I386
                0x8664 => BinaryArch::X86_64,  // IMAGE_FILE_MACHINE_AMD64
                0xaa64 => BinaryArch::Aarch64, // IMAGE_FILE_MACHINE_ARM64
                _ => BinaryArch::Unknown,
            };
        }
    }

    // Mach-O: 4-byte magic (MH_MAGIC = 0xFEEDFACE for 32-bit, MH_MAGIC_64 = 0xFEEDFACF for 64-bit)
    // followed by 4-byte cputype in matching endianness.
    if bytes.len() >= 8 {
        let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
        let cpu_raw = [bytes[4], bytes[5], bytes[6], bytes[7]];
        return match magic {
            // MH_MAGIC (32-bit LE / BE)
            [0xce, 0xfa, 0xed, 0xfe] => match u32::from_le_bytes(cpu_raw) {
                7 => BinaryArch::X86_32, // CPU_TYPE_X86
                _ => BinaryArch::Unknown,
            },
            [0xfe, 0xed, 0xfa, 0xce] => match u32::from_be_bytes(cpu_raw) {
                7 => BinaryArch::X86_32,
                _ => BinaryArch::Unknown,
            },
            // MH_MAGIC_64 (64-bit LE / BE)
            [0xcf, 0xfa, 0xed, 0xfe] => match u32::from_le_bytes(cpu_raw) {
                0x0100_0007 => BinaryArch::X86_64,  // CPU_TYPE_X86_64
                0x0100_000c => BinaryArch::Aarch64, // CPU_TYPE_ARM64
                _ => BinaryArch::Unknown,
            },
            [0xfe, 0xed, 0xfa, 0xcf] => match u32::from_be_bytes(cpu_raw) {
                0x0100_0007 => BinaryArch::X86_64,
                0x0100_000c => BinaryArch::Aarch64,
                _ => BinaryArch::Unknown,
            },
            _ => BinaryArch::Unknown,
        };
    }

    BinaryArch::Unknown
}

/// Read up to 4 KiB from `path` and inspect its ELF, PE, or Mach-O architecture.
#[must_use]
pub fn inspect_file_arch(path: &Path) -> BinaryArch {
    let Ok(mut file) = File::open(path) else {
        return BinaryArch::Unknown;
    };
    let mut header = [0u8; 4096];
    let mut filled = 0usize;
    while filled < header.len() {
        match file.read(&mut header[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return BinaryArch::Unknown,
        }
    }
    inspect_binary_arch(&header[..filled])
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn detects_elf32_and_elf64_headers() {
        let mut elf32 = vec![0u8; 20];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf32), BinaryArch::X86_32);

        let mut elf64 = vec![0u8; 20];
        elf64[0..4].copy_from_slice(b"\x7fELF");
        elf64[4] = 2;
        elf64[5] = 1;
        elf64[18..20].copy_from_slice(&62u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf64), BinaryArch::X86_64);

        elf64[18..20].copy_from_slice(&183u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&elf64), BinaryArch::Aarch64);

        // Big-endian ELF64 aarch64
        elf64[5] = 2;
        elf64[18..20].copy_from_slice(&183u16.to_be_bytes());
        assert_eq!(inspect_binary_arch(&elf64), BinaryArch::Aarch64);

        // Invalid endianness byte
        elf64[5] = 9;
        assert_eq!(inspect_binary_arch(&elf64), BinaryArch::Unknown);
    }

    #[test]
    fn detects_pe32_and_pe32_plus_headers() {
        let mut pe = vec![0u8; 0x80];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");

        pe[0x44..0x46].copy_from_slice(&0x014cu16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe), BinaryArch::X86_32);

        pe[0x44..0x46].copy_from_slice(&0x8664u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe), BinaryArch::X86_64);

        pe[0x44..0x46].copy_from_slice(&0xaa64u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe), BinaryArch::Aarch64);

        pe[0x44..0x46].copy_from_slice(&0x1234u16.to_le_bytes());
        assert_eq!(inspect_binary_arch(&pe), BinaryArch::Unknown);
    }

    #[test]
    fn detects_macho_32_and_64_headers() {
        let mut macho32 = [0u8; 8];
        macho32[0..4].copy_from_slice(&[0xce, 0xfa, 0xed, 0xfe]);
        macho32[4..8].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(inspect_binary_arch(&macho32), BinaryArch::X86_32);

        let mut macho64_x64 = [0u8; 8];
        macho64_x64[0..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        macho64_x64[4..8].copy_from_slice(&0x0100_0007u32.to_le_bytes());
        assert_eq!(inspect_binary_arch(&macho64_x64), BinaryArch::X86_64);

        let mut macho64_arm = [0u8; 8];
        macho64_arm[0..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        macho64_arm[4..8].copy_from_slice(&0x0100_000cu32.to_le_bytes());
        assert_eq!(inspect_binary_arch(&macho64_arm), BinaryArch::Aarch64);

        let mut macho64_be_arm = [0u8; 8];
        macho64_be_arm[0..4].copy_from_slice(&[0xfe, 0xed, 0xfa, 0xcf]);
        macho64_be_arm[4..8].copy_from_slice(&0x0100_000cu32.to_be_bytes());
        assert_eq!(inspect_binary_arch(&macho64_be_arm), BinaryArch::Aarch64);
    }

    #[test]
    fn rejects_unknown_truncated_and_hostile_inputs_safely() {
        assert_eq!(inspect_binary_arch(&[]), BinaryArch::Unknown);
        assert_eq!(inspect_binary_arch(b"not-a-binary"), BinaryArch::Unknown);
        assert_eq!(inspect_binary_arch(b"\x7fELF"), BinaryArch::Unknown);
        assert_eq!(inspect_binary_arch(b"MZ"), BinaryArch::Unknown);
        assert_eq!(
            inspect_binary_arch(&[0xcf, 0xfa, 0xed, 0xfe]),
            BinaryArch::Unknown
        );

        let mut bad_pe = vec![0u8; 0x40];
        bad_pe[0..2].copy_from_slice(b"MZ");
        bad_pe[0x3c..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(inspect_binary_arch(&bad_pe), BinaryArch::Unknown);
    }

    #[test]
    fn inspect_file_arch_reads_disk_and_handles_missing_files() {
        let missing = std::env::temp_dir().join("etgold-vfs-binary-arch-missing.bin");
        let _ = fs::remove_file(&missing);
        assert_eq!(inspect_file_arch(&missing), BinaryArch::Unknown);

        let path =
            std::env::temp_dir().join(format!("etgold-vfs-binary-arch-{}.so", std::process::id()));
        let mut elf32 = vec![0u8; 64];
        elf32[0..4].copy_from_slice(b"\x7fELF");
        elf32[4] = 1;
        elf32[5] = 1;
        elf32[18..20].copy_from_slice(&3u16.to_le_bytes());
        fs::write(&path, &elf32).expect("write temp binary");
        assert_eq!(inspect_file_arch(&path), BinaryArch::X86_32);
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn binary_arch_labels_and_bridge_helper() {
        assert_eq!(BinaryArch::X86_32.as_str(), "x86 (32-bit)");
        assert_eq!(BinaryArch::X86_64.as_str(), "x86_64 (64-bit)");
        assert_eq!(BinaryArch::Aarch64.as_str(), "arm64 (64-bit)");
        assert_eq!(BinaryArch::Unknown.as_str(), "unknown");
        assert!(!BinaryArch::X86_64.requires_32bit_bridge());
        assert!(!BinaryArch::Unknown.requires_32bit_bridge());
        assert_eq!(
            BinaryArch::X86_32.requires_32bit_bridge(),
            !matches!(BinaryArch::host(), BinaryArch::X86_32)
        );
    }
}
