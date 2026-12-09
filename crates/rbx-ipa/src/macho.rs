//! Pure-Rust, read-only Mach-O / Universal Binary metadata reader.
//!
//! It records architecture, load dependencies, rpaths, minimum OS and FairPlay
//! `cryptid` *status only*. It never decrypts, patches, loads, or executes code.

use serde::{Deserialize, Serialize};

use crate::{IpaError, Result};

const MH_MAGIC: u32 = 0xfeed_face;
const MH_MAGIC_64: u32 = 0xfeed_facf;
const MH_CIGAM: u32 = 0xcefa_edfe;
const MH_CIGAM_64: u32 = 0xcffa_edfe;
const FAT_MAGIC: u32 = 0xcafe_babe;
const FAT_MAGIC_64: u32 = 0xcafe_babf;
const FAT_CIGAM: u32 = 0xbeba_feca;
const FAT_CIGAM_64: u32 = 0xbfba_feca;

const CPU_TYPE_ARM: u32 = 12;
const CPU_TYPE_X86_64: u32 = 0x0100_0007;
const CPU_TYPE_ARM64: u32 = 0x0100_000c;

const LC_ENCRYPTION_INFO: u32 = 0x21;
const LC_VERSION_MIN_IPHONEOS: u32 = 0x25;
const LC_ENCRYPTION_INFO_64: u32 = 0x2c;
const LC_BUILD_VERSION: u32 = 0x32;
const LC_RPATH: u32 = 0x8000_001c;

const MAX_FAT_SLICES: usize = 32;
const MAX_REPORTED_LIBS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncryptionStatus {
    NotEncrypted,
    Encrypted,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachoSlice {
    pub arch: String,
    pub cpu_type: u32,
    pub cpu_subtype: u32,
    pub filetype: u32,
    pub filetype_name: String,
    pub offset: u64,
    pub slice_size: u64,
    pub pie: bool,
    pub encryption: EncryptionStatus,
    pub cryptid: Option<u32>,
    pub encrypted_range_bytes: Option<u64>,
    pub min_os: Option<String>,
    pub sdk: Option<String>,
    pub install_name: Option<String>,
    pub dependencies: Vec<String>,
    pub rpaths: Vec<String>,
    pub truncated_load_commands: bool,
}

impl MachoSlice {
    pub fn non_system_dependencies(&self) -> Vec<String> {
        self.dependencies
            .iter()
            .filter(|d| !d.starts_with("/usr/lib/") && !d.starts_with("/System/Library/"))
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachoInfo {
    pub universal: bool,
    pub slices: Vec<MachoSlice>,
    pub notes: Vec<String>,
}

pub fn is_macho_magic(b: &[u8]) -> bool {
    matches!(
        b.get(..4),
        Some([0xcf, 0xfa, 0xed, 0xfe])
            | Some([0xce, 0xfa, 0xed, 0xfe])
            | Some([0xfe, 0xed, 0xfa, 0xcf])
            | Some([0xfe, 0xed, 0xfa, 0xce])
            | Some([0xca, 0xfe, 0xba, 0xbe])
            | Some([0xca, 0xfe, 0xba, 0xbf])
            | Some([0xbe, 0xba, 0xfe, 0xca])
            | Some([0xbf, 0xba, 0xfe, 0xca])
    )
}

pub fn looks_like_executable_path(path: &str, bundle_exec: Option<&str>) -> bool {
    if path.ends_with(".dylib") || path.ends_with(".appex") {
        return true;
    }
    let Some(name) = path.rsplit('/').next() else {
        return false;
    };
    if name.contains('.') {
        return false;
    }
    if Some(name) == bundle_exec {
        return true;
    }
    let comps: Vec<&str> = path.split('/').collect();
    for pair in comps.windows(2) {
        if let Some(fw) = pair[0].strip_suffix(".framework") {
            if fw == pair[1] {
                return true;
            }
        }
        if let Some(ext) = pair[0].strip_suffix(".appex") {
            if ext == pair[1] {
                return true;
            }
        }
    }
    false
}

fn rd_u32(b: &[u8], off: usize, le: bool) -> Result<u32> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| IpaError::malformed("Mach-O", "offset overflow"))?;
    let s = b
        .get(off..end)
        .ok_or_else(|| IpaError::malformed("Mach-O", "truncated u32"))?;
    let a: [u8; 4] = s.try_into().unwrap();
    Ok(if le {
        u32::from_le_bytes(a)
    } else {
        u32::from_be_bytes(a)
    })
}

fn rd_u64(b: &[u8], off: usize, le: bool) -> Result<u64> {
    let end = off
        .checked_add(8)
        .ok_or_else(|| IpaError::malformed("Mach-O", "offset overflow"))?;
    let s = b
        .get(off..end)
        .ok_or_else(|| IpaError::malformed("Mach-O", "truncated u64"))?;
    let a: [u8; 8] = s.try_into().unwrap();
    Ok(if le {
        u64::from_le_bytes(a)
    } else {
        u64::from_be_bytes(a)
    })
}

fn arch_name(cpu: u32, sub: u32) -> String {
    let low = sub & 0x0000_00ff;
    match (cpu, low) {
        (CPU_TYPE_ARM64, 2) => "arm64e".into(),
        (CPU_TYPE_ARM64, _) => "arm64".into(),
        (CPU_TYPE_ARM, 9) => "armv7".into(),
        (CPU_TYPE_ARM, 11) => "armv7s".into(),
        (CPU_TYPE_ARM, 12) => "armv7k".into(),
        (CPU_TYPE_ARM, _) => "arm".into(),
        (CPU_TYPE_X86_64, _) => "x86_64".into(),
        (7, _) => "i386".into(),
        _ => format!("cpu(0x{cpu:x},{})", sub & 0x00ff_ffff),
    }
}

fn filetype_name(ft: u32) -> String {
    match ft {
        1 => "MH_OBJECT",
        2 => "MH_EXECUTE",
        6 => "MH_DYLIB",
        8 => "MH_BUNDLE",
        9 => "MH_DYLIB_STUB",
        10 => "MH_DSYM",
        11 => "MH_KEXT_BUNDLE",
        _ => "UNKNOWN",
    }
    .into()
}

fn packed_version(v: u32) -> String {
    format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff)
}

fn read_lc_string(cmd: &[u8], str_off: usize) -> Result<String> {
    if str_off >= cmd.len() {
        return Err(IpaError::malformed(
            "Mach-O",
            "load-command string out of bounds",
        ));
    }
    let tail = &cmd[str_off..];
    let end = tail.iter().position(|&c| c == 0).unwrap_or(tail.len());
    let s = std::str::from_utf8(&tail[..end])
        .map_err(|_| IpaError::malformed("Mach-O", "non-UTF-8 load-command string"))?;
    if s.chars().any(|c| c.is_control()) {
        return Err(IpaError::malformed(
            "Mach-O",
            "control char in load-command string",
        ));
    }
    Ok(s.to_owned())
}

fn parse_thin(buf: &[u8], base: usize, slice_size: u64, max_cmds: u32) -> Result<MachoSlice> {
    let magic = rd_u32(buf, base, true)?;
    let (is64, le) = match magic {
        MH_MAGIC_64 => (true, true),
        MH_MAGIC => (false, true),
        // Read as BE when bytes were fe ed fa cf / fe ed fa ce.
        MH_CIGAM_64 => (true, false),
        MH_CIGAM => (false, false),
        _ => return Err(IpaError::malformed("Mach-O", "unknown thin magic")),
    };
    let header_len = if is64 { 32 } else { 28 };
    let cpu = rd_u32(buf, base + 4, le)?;
    let sub = rd_u32(buf, base + 8, le)?;
    let filetype = rd_u32(buf, base + 12, le)?;
    let ncmds = rd_u32(buf, base + 16, le)?;
    let sizeofcmds = rd_u32(buf, base + 20, le)? as usize;
    let flags = rd_u32(buf, base + 24, le)?;
    if ncmds > max_cmds {
        return Err(IpaError::LimitExceeded {
            limit: "max_macho_commands",
            actual: ncmds.to_string(),
            entry: "<mach-o>".into(),
        });
    }
    if sizeofcmds > 16 * 1024 * 1024 {
        return Err(IpaError::malformed(
            "Mach-O",
            "sizeofcmds exceeds sanity cap",
        ));
    }
    let cmds_start = base
        .checked_add(header_len)
        .ok_or_else(|| IpaError::malformed("Mach-O", "header overflow"))?;
    let declared_end = cmds_start
        .checked_add(sizeofcmds)
        .ok_or_else(|| IpaError::malformed("Mach-O", "load commands overflow"))?;
    let available_end = declared_end.min(buf.len());
    let mut truncated = declared_end > buf.len();

    let mut out = MachoSlice {
        arch: arch_name(cpu, sub),
        cpu_type: cpu,
        cpu_subtype: sub & 0x00ff_ffff,
        filetype,
        filetype_name: filetype_name(filetype),
        offset: base as u64,
        slice_size,
        pie: flags & 0x0020_0000 != 0,
        encryption: EncryptionStatus::NotApplicable,
        cryptid: None,
        encrypted_range_bytes: None,
        min_os: None,
        sdk: None,
        install_name: None,
        dependencies: Vec::new(),
        rpaths: Vec::new(),
        truncated_load_commands: truncated,
    };

    let mut off = cmds_start;
    let mut seen = 0u32;
    while seen < ncmds {
        if off.checked_add(8).is_none_or(|e| e > available_end) {
            truncated = true;
            break;
        }
        let cmd = rd_u32(buf, off, le)?;
        let cmdsize = rd_u32(buf, off + 4, le)? as usize;
        if cmdsize < 8 {
            return Err(IpaError::malformed("Mach-O", "cmdsize < 8"));
        }
        let next = off
            .checked_add(cmdsize)
            .ok_or_else(|| IpaError::malformed("Mach-O", "command offset overflow"))?;
        if next > declared_end {
            return Err(IpaError::malformed("Mach-O", "command crosses sizeofcmds"));
        }
        if next > available_end {
            truncated = true;
            break;
        }
        let body = &buf[off..next];
        match cmd {
            LC_ENCRYPTION_INFO | LC_ENCRYPTION_INFO_64 if cmdsize >= 20 => {
                let cryptoff = rd_u32(body, 8, le)? as u64;
                let cryptsize = rd_u32(body, 12, le)? as u64;
                let cryptid = rd_u32(body, 16, le)?;
                let _ = cryptoff;
                out.cryptid = Some(cryptid);
                out.encrypted_range_bytes = Some(cryptsize);
                out.encryption = if cryptid == 0 {
                    EncryptionStatus::NotEncrypted
                } else {
                    EncryptionStatus::Encrypted
                };
            }
            0x0d if cmdsize >= 24 => {
                // LC_ID_DYLIB
                let noff = rd_u32(body, 8, le)? as usize;
                out.install_name = Some(read_lc_string(body, noff)?);
            }
            0x0c | 0x0d | 0x18 | 0x1f | 0x20 | 0x23 | 0x8000_0018 | 0x8000_001f | 0x8000_0020
            | 0x8000_0023
                if cmdsize >= 24 =>
            {
                if out.dependencies.len() < MAX_REPORTED_LIBS {
                    let noff = rd_u32(body, 8, le)? as usize;
                    let name = read_lc_string(body, noff)?;
                    if !out.dependencies.contains(&name) {
                        out.dependencies.push(name);
                    }
                }
            }
            LC_RPATH if cmdsize >= 12 => {
                if out.rpaths.len() < 32 {
                    let roff = rd_u32(body, 8, le)? as usize;
                    out.rpaths.push(read_lc_string(body, roff)?);
                }
            }
            LC_VERSION_MIN_IPHONEOS if cmdsize >= 16 => {
                out.min_os = Some(packed_version(rd_u32(body, 8, le)?));
                out.sdk = Some(packed_version(rd_u32(body, 12, le)?));
            }
            LC_BUILD_VERSION if cmdsize >= 24 => {
                // platform: 2 = PLATFORM_IOS, 7 = PLATFORM_IOSSIMULATOR
                out.min_os = Some(packed_version(rd_u32(body, 12, le)?));
                out.sdk = Some(packed_version(rd_u32(body, 16, le)?));
            }
            _ => {}
        }
        off = next;
        seen += 1;
    }
    out.truncated_load_commands = truncated;
    Ok(out)
}

pub fn parse_macho_header(buf: &[u8], max_cmds: u32) -> Result<MachoInfo> {
    if buf.len() < 4 {
        return Err(IpaError::malformed("Mach-O", "shorter than magic"));
    }
    let magic_le = rd_u32(buf, 0, true)?;
    if matches!(magic_le, MH_MAGIC | MH_MAGIC_64 | MH_CIGAM | MH_CIGAM_64) {
        let slice = parse_thin(buf, 0, buf.len() as u64, max_cmds)?;
        return Ok(MachoInfo {
            universal: false,
            slices: vec![slice],
            notes: Vec::new(),
        });
    }

    let magic_be = rd_u32(buf, 0, false)?;
    let (fat_le, is64) = match magic_be {
        FAT_MAGIC => (false, false),
        FAT_CIGAM => (true, false),
        FAT_MAGIC_64 => (false, true),
        FAT_CIGAM_64 => (true, true),
        _ => return Err(IpaError::malformed("Mach-O", "not a Mach-O or FAT binary")),
    };
    let nfat = rd_u32(buf, 4, fat_le)? as usize;
    if nfat == 0 || nfat > MAX_FAT_SLICES {
        return Err(IpaError::LimitExceeded {
            limit: "fat slice count (1..=32)",
            actual: nfat.to_string(),
            entry: "<mach-o fat>".into(),
        });
    }
    let entry_size = if is64 { 32 } else { 20 };
    let mut slices = Vec::new();
    let mut notes = Vec::new();
    for idx in 0..nfat {
        let off = 8 + idx * entry_size;
        let (_cpu, _sub, slice_off, slice_len) = if is64 {
            (
                rd_u32(buf, off, fat_le)?,
                rd_u32(buf, off + 4, fat_le)?,
                rd_u64(buf, off + 8, fat_le)?,
                rd_u64(buf, off + 16, fat_le)?,
            )
        } else {
            (
                rd_u32(buf, off, fat_le)?,
                rd_u32(buf, off + 4, fat_le)?,
                u64::from(rd_u32(buf, off + 8, fat_le)?),
                u64::from(rd_u32(buf, off + 12, fat_le)?),
            )
        };
        let start = usize::try_from(slice_off)
            .map_err(|_| IpaError::malformed("Mach-O FAT", "slice offset overflow"))?;
        if start >= buf.len() {
            // The inspector only reads a header window; record that the slice lies
            // beyond the window instead of reading the whole multi-hundred-MB file.
            notes.push(format!(
                "slice {idx} starts at {slice_off} beyond header window {}",
                buf.len()
            ));
            continue;
        }
        if slice_len == 0 {
            return Err(IpaError::malformed("Mach-O FAT", "zero-sized slice"));
        }
        let mut s = parse_thin(buf, start, slice_len, max_cmds)?;
        if u64::try_from(buf.len() - start).unwrap_or(u64::MAX) < slice_len {
            s.truncated_load_commands = true;
            notes.push(format!(
                "slice {idx} extends past header window; load commands parsed only within window"
            ));
        }
        slices.push(s);
    }
    if slices.is_empty() && notes.is_empty() {
        return Err(IpaError::malformed("Mach-O FAT", "no parsable slices"));
    }
    Ok(MachoInfo {
        universal: true,
        slices,
        notes,
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    pub fn minimal_arm64_macho(cryptid: u32, dylib: &str, rpath: &str) -> Vec<u8> {
        let mut b = Vec::new();
        // mach_header_64: MH_EXECUTE, arm64, PIE, 5 commands.
        let mut cmds = Vec::new();
        let mut push_dylib = |cmd: u32, s: &str| {
            let padded = (24 + s.len() + 1 + 7) & !7;
            let mut c = Vec::with_capacity(padded);
            c.extend_from_slice(&cmd.to_le_bytes());
            c.extend_from_slice(&(padded as u32).to_le_bytes());
            c.extend_from_slice(&24u32.to_le_bytes());
            c.extend_from_slice(&0u32.to_le_bytes()); // timestamp
            c.extend_from_slice(&0x0001_0000u32.to_le_bytes());
            c.extend_from_slice(&0x0001_0000u32.to_le_bytes());
            c.extend_from_slice(s.as_bytes());
            c.resize(padded, 0);
            cmds.extend_from_slice(&c);
        };
        push_dylib(0x0c, dylib);
        push_dylib(0x0c, "/usr/lib/libSystem.B.dylib");
        // LC_RPATH
        let rp_pad = (12 + rpath.len() + 1 + 7) & !7;
        cmds.extend_from_slice(&0x8000_001cu32.to_le_bytes());
        cmds.extend_from_slice(&(rp_pad as u32).to_le_bytes());
        cmds.extend_from_slice(&12u32.to_le_bytes());
        cmds.extend_from_slice(rpath.as_bytes());
        cmds.resize(cmds.len() + (rp_pad - (12 + rpath.len())), 0);
        // LC_ENCRYPTION_INFO_64 (24 bytes)
        for v in [0x2cu32, 24, 0x1000, 0x4000, cryptid, 0] {
            cmds.extend_from_slice(&v.to_le_bytes());
        }
        // LC_BUILD_VERSION (24 bytes): iOS 14.0, SDK 26.2
        for v in [0x32u32, 24, 2, (14 << 16), (26 << 16) | (2 << 8), 0] {
            cmds.extend_from_slice(&v.to_le_bytes());
        }

        for v in [
            0xfeed_facfu32,
            0x0100_000c,
            0,
            2,
            5,
            cmds.len() as u32,
            0x0020_0000,
            0,
        ] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&cmds);
        b
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::minimal_arm64_macho;
    use super::*;

    #[test]
    fn parses_arm64_load_commands_and_cryptid() {
        let b = minimal_arm64_macho(
            0,
            "@rpath/RobloxLib.framework/RobloxLib",
            "@executable_path/Frameworks",
        );
        let info = parse_macho_header(&b, 64).unwrap();
        assert!(!info.universal);
        let s = &info.slices[0];
        assert_eq!(s.arch, "arm64");
        assert_eq!(s.filetype_name, "MH_EXECUTE");
        assert!(s.pie);
        assert_eq!(s.encryption, EncryptionStatus::NotEncrypted);
        assert_eq!(s.cryptid, Some(0));
        assert_eq!(s.min_os.as_deref(), Some("14.0.0"));
        assert_eq!(s.sdk.as_deref(), Some("26.2.0"));
        assert_eq!(
            s.non_system_dependencies(),
            vec!["@rpath/RobloxLib.framework/RobloxLib"]
        );
        assert_eq!(s.rpaths, vec!["@executable_path/Frameworks"]);

        let enc =
            parse_macho_header(&minimal_arm64_macho(1, "@rpath/A.dylib", "@rpath"), 64).unwrap();
        assert_eq!(enc.slices[0].encryption, EncryptionStatus::Encrypted);
    }

    #[test]
    fn parses_fat_binary_and_rejects_bad_commands() {
        let thin = minimal_arm64_macho(0, "@rpath/X.dylib", "@rpath");
        let off1 = 0x1000usize;
        let off2 = 0x2000usize;
        let mut fat = Vec::new();
        fat.extend_from_slice(&FAT_MAGIC.to_be_bytes());
        fat.extend_from_slice(&2u32.to_be_bytes());
        for (off, sub) in [(off1, 0u32), (off2, 2u32)] {
            fat.extend_from_slice(&CPU_TYPE_ARM64.to_be_bytes());
            fat.extend_from_slice(&sub.to_be_bytes());
            fat.extend_from_slice(&(off as u32).to_be_bytes());
            fat.extend_from_slice(&(thin.len() as u32).to_be_bytes());
            fat.extend_from_slice(&12u32.to_be_bytes());
        }
        let mut thin_e = thin.clone();
        thin_e[8..12].copy_from_slice(&2u32.to_le_bytes()); // CPU_SUBTYPE_ARM64E in slice header
        fat.resize(off1, 0);
        fat.extend_from_slice(&thin);
        fat.resize(off2, 0);
        fat.extend_from_slice(&thin_e);
        let info = parse_macho_header(&fat, 64).unwrap();
        assert!(info.universal);
        assert_eq!(info.slices.len(), 2);
        assert_eq!(info.slices[0].arch, "arm64");
        assert_eq!(info.slices[1].arch, "arm64e");

        let mut bad = thin.clone();
        bad[36..40].copy_from_slice(&4u32.to_le_bytes()); // first cmdsize < 8
        assert!(parse_macho_header(&bad, 64).is_err());
        bad = thin;
        bad[16..20].copy_from_slice(&10_000u32.to_le_bytes());
        assert!(parse_macho_header(&bad, 64).is_err());
    }

    #[test]
    fn every_truncation_is_bounded_error_not_panic() {
        let thin = minimal_arm64_macho(0, "@rpath/LongName.framework/LongName", "@rpath");
        for n in 0..thin.len() {
            let _ = parse_macho_header(&thin[..n], 64);
        }
    }
}
