//! Mach-O facts the apple driver checks and the one change it makes.
//!
//! * [`slices`]: the architecture and the minimum macOS (LC_BUILD_VERSION minos) of every slice, thin or fat.
//! * [`normalize_uuid`]: zig gives every link a fresh LC_UUID, the only difference between two links of the same
//!   inputs (plus, on arm64, the signature zig computes over it). The UUID is replaced by the first 16 bytes of the
//!   sha256 of the slice with the UUID and the code-signature blob left out, so the same inputs give the same bytes,
//!   signed or not.

use crate::{fail, Result};
use sha2::{Digest, Sha256};

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const FAT_MAGIC: u32 = 0xCAFE_BABE;
const LC_UUID: u32 = 0x1B;
const LC_CODE_SIGNATURE: u32 = 0x1D;
const LC_BUILD_VERSION: u32 = 0x32;
pub const CPU_X86_64: u32 = 0x0100_0007;
pub const CPU_ARM64: u32 = 0x0100_000C;

/// One slice of a Mach-O file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slice {
    /// `x86_64`, `arm64`, or the CPU type in hex.
    pub arch: String,
    /// LC_BUILD_VERSION minos as `<major>.<minor>[.<patch>]`, if the slice has one.
    pub minos: Option<String>,
}

fn u32_le(d: &[u8], at: usize) -> Result<u32> {
    d.get(at..at + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| fail(format!("Mach-O: truncated at byte {at}")))
}

fn u32_be(d: &[u8], at: usize) -> Result<u32> {
    d.get(at..at + 4)
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| fail(format!("Mach-O: truncated at byte {at}")))
}

/// The (offset, size) of every 64-bit slice: one for a thin file, one per architecture for a fat one.
fn slice_ranges(d: &[u8]) -> Result<Vec<(usize, usize)>> {
    if u32_be(d, 0)? == FAT_MAGIC {
        let n = u32_be(d, 4)? as usize;
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            let off = u32_be(d, 8 + 20 * i + 8)? as usize;
            let size = u32_be(d, 8 + 20 * i + 12)? as usize;
            if off.checked_add(size).is_none_or(|end| end > d.len()) {
                return Err(fail(format!(
                    "Mach-O: fat slice {i} reaches past the end of the file"
                )));
            }
            v.push((off, size));
        }
        Ok(v)
    } else {
        Ok(vec![(0, d.len())])
    }
}

/// The load commands of the slice at `off`: (position, cmd, cmdsize).
fn commands(d: &[u8], off: usize) -> Result<Vec<(usize, u32, u32)>> {
    if u32_le(d, off)? != MH_MAGIC_64 {
        return Err(fail(format!(
            "Mach-O: the slice at byte {off} is not a 64-bit little-endian Mach-O"
        )));
    }
    let ncmds = u32_le(d, off + 16)?;
    let mut pos = off + 32;
    let mut v = Vec::with_capacity(ncmds as usize);
    for _ in 0..ncmds {
        let cmd = u32_le(d, pos)?;
        let size = u32_le(d, pos + 4)?;
        if size < 8 {
            return Err(fail(format!(
                "Mach-O: load command at byte {pos} has size {size}"
            )));
        }
        v.push((pos, cmd, size));
        pos += size as usize;
    }
    Ok(v)
}

fn version(v: u32) -> String {
    let (major, minor, patch) = (v >> 16, (v >> 8) & 0xff, v & 0xff);
    if patch == 0 {
        format!("{major}.{minor}")
    } else {
        format!("{major}.{minor}.{patch}")
    }
}

/// Whether the bytes start like a Mach-O file (thin 64-bit or fat).
pub fn is_macho(d: &[u8]) -> bool {
    matches!(u32_le(d, 0), Ok(MH_MAGIC_64)) || matches!(u32_be(d, 0), Ok(FAT_MAGIC))
}

/// The architecture and minos of every slice.
pub fn slices(d: &[u8]) -> Result<Vec<Slice>> {
    let mut out = Vec::new();
    for (off, _) in slice_ranges(d)? {
        let cpu = u32_le(d, off + 4)?;
        let arch = match cpu {
            CPU_X86_64 => "x86_64".to_owned(),
            CPU_ARM64 => "arm64".to_owned(),
            other => format!("{other:#x}"),
        };
        let mut minos = None;
        for (pos, cmd, _) in commands(d, off)? {
            if cmd == LC_BUILD_VERSION {
                minos = Some(version(u32_le(d, pos + 12)?));
                break;
            }
        }
        out.push(Slice { arch, minos });
    }
    Ok(out)
}

/// The Mach-O architecture name of a Rust triple's CPU.
pub fn arch_of_triple(triple: &str) -> Option<&'static str> {
    match triple.split('-').next() {
        Some("x86_64") => Some("x86_64"),
        Some("aarch64") => Some("arm64"),
        _ => None,
    }
}

/// Give every slice a content-derived LC_UUID, in place. Fails when no slice has an LC_UUID.
pub fn normalize_uuid(d: &mut [u8]) -> Result<()> {
    let mut patched = 0;
    for (off, size) in slice_ranges(d)? {
        let mut uuid_at = None;
        let mut sig = None;
        for (pos, cmd, _) in commands(d, off)? {
            if cmd == LC_UUID {
                uuid_at = Some(pos + 8);
            } else if cmd == LC_CODE_SIGNATURE {
                sig = Some((u32_le(d, pos + 8)? as usize, u32_le(d, pos + 12)? as usize));
            }
        }
        let Some(uuid_at) = uuid_at else { continue };
        let end = off + size;
        let mut cuts = vec![(uuid_at, uuid_at + 16)];
        if let Some((dataoff, datasize)) = sig {
            cuts.push((off + dataoff, off + dataoff + datasize));
        }
        cuts.sort();
        let mut h = Sha256::new();
        let mut cur = off;
        for (a, b) in cuts {
            if a < cur || b > d.len() {
                return Err(fail(format!(
                    "Mach-O: overlapping or out-of-range regions in the slice at byte {off}"
                )));
            }
            h.update(&d[cur..a]);
            cur = b;
        }
        h.update(&d[cur.min(end)..end]);
        let digest = h.finalize();
        d[uuid_at..uuid_at + 16].copy_from_slice(&digest[..16]);
        patched += 1;
    }
    if patched == 0 {
        return Err(fail("Mach-O: no LC_UUID found"));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal thin Mach-O: header, LC_UUID, LC_BUILD_VERSION, then `body`.
    pub(crate) fn thin(cpu: u32, uuid: [u8; 16], minos: u32, body: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        for v in [MH_MAGIC_64, cpu, 3, 2, 2, 24 + 24, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&LC_UUID.to_le_bytes());
        d.extend_from_slice(&24u32.to_le_bytes());
        d.extend_from_slice(&uuid);
        for v in [LC_BUILD_VERSION, 24, 1, minos, minos, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(body);
        d
    }

    fn fat(parts: &[&[u8]]) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&FAT_MAGIC.to_be_bytes());
        d.extend_from_slice(&(parts.len() as u32).to_be_bytes());
        let mut off = 4096u32;
        let mut offs = Vec::new();
        for p in parts {
            let cpu = u32::from_le_bytes([p[4], p[5], p[6], p[7]]);
            for v in [cpu, 3, off, p.len() as u32, 12] {
                d.extend_from_slice(&v.to_be_bytes());
            }
            offs.push(off);
            off += (p.len() as u32).div_ceil(4096) * 4096;
        }
        for (p, o) in parts.iter().zip(offs) {
            d.resize(o as usize, 0);
            d.extend_from_slice(p);
        }
        d
    }

    const V11: u32 = 11 << 16;

    #[test]
    fn slices_report_arch_and_minos() {
        let x = thin(CPU_X86_64, [1; 16], V11, b"text");
        assert_eq!(
            slices(&x).unwrap(),
            vec![Slice {
                arch: "x86_64".into(),
                minos: Some("11.0".into())
            }]
        );
        let a = thin(CPU_ARM64, [2; 16], (13 << 16) | (4 << 8) | 1, b"text");
        let f = fat(&[&x, &a]);
        let s = slices(&f).unwrap();
        assert_eq!(s[0].arch, "x86_64");
        assert_eq!(s[1].arch, "arm64");
        assert_eq!(s[1].minos.as_deref(), Some("13.4.1"));
        assert!(is_macho(&x) && is_macho(&f) && !is_macho(b"\x7fELF...."));
    }

    #[test]
    fn two_links_that_differ_only_in_the_uuid_normalise_to_the_same_bytes() {
        let mut a = thin(CPU_ARM64, [7; 16], V11, b"the same code");
        let mut b = thin(CPU_ARM64, [9; 16], V11, b"the same code");
        assert_ne!(a, b);
        normalize_uuid(&mut a).unwrap();
        normalize_uuid(&mut b).unwrap();
        assert_eq!(a, b);
        // idempotent: the UUID is not part of what it is derived from
        let before = a.clone();
        normalize_uuid(&mut a).unwrap();
        assert_eq!(a, before);
        // a different body gives a different UUID
        let mut c = thin(CPU_ARM64, [7; 16], V11, b"other code!!!");
        normalize_uuid(&mut c).unwrap();
        assert_ne!(a[32 + 8..32 + 24], c[32 + 8..32 + 24]);
    }

    #[test]
    fn every_slice_of_a_fat_file_is_normalised() {
        let x1 = thin(CPU_X86_64, [1; 16], V11, b"x");
        let a1 = thin(CPU_ARM64, [2; 16], V11, b"a");
        let x2 = thin(CPU_X86_64, [3; 16], V11, b"x");
        let a2 = thin(CPU_ARM64, [4; 16], V11, b"a");
        let mut f1 = fat(&[&x1, &a1]);
        let mut f2 = fat(&[&x2, &a2]);
        normalize_uuid(&mut f1).unwrap();
        normalize_uuid(&mut f2).unwrap();
        assert_eq!(f1, f2);
    }

    #[test]
    fn a_file_without_uuid_or_magic_is_refused() {
        assert!(normalize_uuid(&mut b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0".to_vec()).is_err());
        let mut d = Vec::new();
        for v in [MH_MAGIC_64, CPU_X86_64, 3, 2, 0, 0, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        assert!(normalize_uuid(&mut d)
            .unwrap_err()
            .to_string()
            .contains("no LC_UUID"));
    }

    #[test]
    fn arch_names_of_triples() {
        assert_eq!(arch_of_triple("aarch64-apple-darwin"), Some("arm64"));
        assert_eq!(arch_of_triple("x86_64-apple-darwin"), Some("x86_64"));
        assert_eq!(arch_of_triple("riscv64gc-unknown-linux-gnu"), None);
    }
}
