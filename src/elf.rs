//! ELF facts the Linux and FreeBSD drivers check: the machine a file is for.

use crate::{fail, Result};

pub const EM_X86_64: u16 = 62;
pub const EM_AARCH64: u16 = 183;

/// The header facts of an ELF file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    /// 1 = 32-bit, 2 = 64-bit.
    pub class: u8,
    /// e_ident[EI_OSABI] (0 = System V, 9 = FreeBSD).
    pub osabi: u8,
    pub machine: u16,
}

pub fn is_elf(d: &[u8]) -> bool {
    d.starts_with(b"\x7fELF")
}

pub fn header(d: &[u8]) -> Result<Header> {
    if !is_elf(d) || d.len() < 20 {
        return Err(fail("not an ELF file"));
    }
    let machine = match d[5] {
        1 => u16::from_le_bytes([d[18], d[19]]),
        2 => u16::from_be_bytes([d[18], d[19]]),
        other => return Err(fail(format!("ELF: unknown data encoding {other}"))),
    };
    Ok(Header {
        class: d[4],
        osabi: d[7],
        machine,
    })
}

/// The ELF machine of a Rust triple's CPU, for the architectures the table builds.
pub fn machine_of_triple(triple: &str) -> Option<u16> {
    match triple.split('-').next() {
        Some("x86_64") => Some(EM_X86_64),
        Some("aarch64") => Some(EM_AARCH64),
        _ => None,
    }
}

const PT_INTERP: u32 = 3;

fn u64_le(d: &[u8], at: usize) -> Result<u64> {
    d.get(at..at + 8)
        .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        .ok_or_else(|| fail(format!("ELF: truncated at byte {at}")))
}

/// The program header of PT_INTERP of a 64-bit little-endian ELF: (header position, string offset, string size).
fn interp_header(d: &[u8]) -> Result<Option<(usize, usize, usize)>> {
    let h = header(d)?;
    if h.class != 2 || d[5] != 1 {
        return Err(fail("ELF: only 64-bit little-endian files are handled"));
    }
    let phoff = u64_le(d, 32)? as usize;
    let phentsize = u16::from_le_bytes([d[54], d[55]]) as usize;
    let phnum = u16::from_le_bytes([d[56], d[57]]) as usize;
    for i in 0..phnum {
        let at = phoff + i * phentsize;
        let kind = d
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .ok_or_else(|| fail("ELF: truncated program header"))?;
        if kind == PT_INTERP {
            return Ok(Some((
                at,
                u64_le(d, at + 8)? as usize,
                u64_le(d, at + 32)? as usize,
            )));
        }
    }
    Ok(None)
}

/// The program interpreter (PT_INTERP) of a 64-bit little-endian ELF, if it has one.
pub fn interpreter(d: &[u8]) -> Result<Option<String>> {
    let Some((_, off, size)) = interp_header(d)? else {
        return Ok(None);
    };
    let raw = d
        .get(off..off + size)
        .ok_or_else(|| fail("ELF: PT_INTERP reaches past the end"))?;
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    Ok(Some(String::from_utf8_lossy(&raw[..end]).into_owned()))
}

/// Set the program interpreter in place. The new path must fit the old string; the rest is zero-filled and the
/// segment's sizes become the new string's (with its NUL), as a loader reads them.
pub fn set_interpreter(d: &mut [u8], interp: &str) -> Result<()> {
    let (ph, off, size) = interp_header(d)?.ok_or_else(|| fail("ELF: no PT_INTERP to set"))?;
    let new = interp.as_bytes();
    if new.len() + 1 > size || off + size > d.len() {
        return Err(fail(format!(
            "ELF: the interpreter {interp} does not fit the {size} bytes of PT_INTERP"
        )));
    }
    d[off..off + size].fill(0);
    d[off..off + new.len()].copy_from_slice(new);
    let len = (new.len() as u64 + 1).to_le_bytes();
    d[ph + 32..ph + 40].copy_from_slice(&len); // p_filesz
    d[ph + 40..ph + 48].copy_from_slice(&len); // p_memsz
    Ok(())
}

/// The loader of a target whose binaries the cross linker points at a build-host path.
pub fn loader_of_triple(triple: &str) -> Option<&'static str> {
    if triple.ends_with("-freebsd") {
        Some("/libexec/ld-elf.so.1")
    } else {
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 64-bit little-endian ELF with one PT_INTERP segment holding `interp`.
    pub(crate) fn with_interp(machine: u16, osabi: u8, interp: &str) -> Vec<u8> {
        let mut d = elf(machine, osabi);
        d[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        d[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
        d[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
        let mut ph = vec![0u8; 56];
        ph[0..4].copy_from_slice(&PT_INTERP.to_le_bytes());
        ph[8..16].copy_from_slice(&120u64.to_le_bytes());
        let size = interp.len() as u64 + 1;
        ph[32..40].copy_from_slice(&size.to_le_bytes());
        ph[40..48].copy_from_slice(&size.to_le_bytes());
        d.extend_from_slice(&ph);
        d.extend_from_slice(interp.as_bytes());
        d.push(0);
        d
    }

    #[test]
    fn the_interpreter_is_read_and_set_in_place() {
        let store = "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-freebsd-libc/libexec/ld-elf.so.1";
        let mut d = with_interp(EM_X86_64, 9, store);
        let len = d.len();
        assert_eq!(interpreter(&d).unwrap().as_deref(), Some(store));
        set_interpreter(&mut d, "/libexec/ld-elf.so.1").unwrap();
        assert_eq!(
            interpreter(&d).unwrap().as_deref(),
            Some("/libexec/ld-elf.so.1")
        );
        assert_eq!(d.len(), len);
        assert_eq!(u64_le(&d, 64 + 32).unwrap(), 21);
        // a longer path does not fit
        assert!(set_interpreter(&mut d, &"/x".repeat(40)).is_err());
        // no PT_INTERP: nothing to read, nothing to set
        let mut s = elf(EM_X86_64, 9);
        assert_eq!(interpreter(&s).unwrap(), None);
        assert!(set_interpreter(&mut s, "/a").is_err());
        assert_eq!(
            loader_of_triple("x86_64-unknown-freebsd"),
            Some("/libexec/ld-elf.so.1")
        );
        assert_eq!(loader_of_triple("x86_64-unknown-linux-gnu"), None);
    }

    pub(crate) fn elf(machine: u16, osabi: u8) -> Vec<u8> {
        let mut d = b"\x7fELF\x02\x01\x01".to_vec();
        d.push(osabi);
        d.resize(18, 0);
        d.extend_from_slice(&machine.to_le_bytes());
        d.resize(64, 0);
        d
    }

    #[test]
    fn reads_machine_and_osabi() {
        let h = header(&elf(EM_AARCH64, 0)).unwrap();
        assert_eq!((h.class, h.osabi, h.machine), (2, 0, EM_AARCH64));
        assert_eq!(header(&elf(EM_X86_64, 9)).unwrap().osabi, 9);
        assert!(header(b"MZ\x90\0").is_err());
        assert_eq!(
            machine_of_triple("aarch64-unknown-linux-gnu"),
            Some(EM_AARCH64)
        );
        assert_eq!(
            machine_of_triple("x86_64-unknown-linux-musl"),
            Some(EM_X86_64)
        );
    }
}
