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
/// The size of one program header of a 64-bit ELF file.
const PHDR64: usize = 56;

fn truncated(at: usize) -> crate::Error {
    fail(format!("ELF: truncated at byte {at}"))
}

fn u16_le(d: &[u8], at: usize) -> Result<u16> {
    at.checked_add(2)
        .and_then(|end| d.get(at..end))
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| truncated(at))
}

fn u64_le(d: &[u8], at: usize) -> Result<u64> {
    at.checked_add(8)
        .and_then(|end| d.get(at..end))
        .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        .ok_or_else(|| truncated(at))
}

/// A file field as a position in this file, or the failure of one that no file of this size can hold.
fn position(v: u64, what: &str) -> Result<usize> {
    usize::try_from(v).map_err(|_| fail(format!("ELF: {what} {v} is out of range")))
}

/// The program header of PT_INTERP of a 64-bit little-endian ELF: (header position, string offset, string size).
/// Every field is checked against the length of the file: a truncated or malformed file is an error, never a panic.
fn interp_header(d: &[u8]) -> Result<Option<(usize, usize, usize)>> {
    let h = header(d)?;
    if h.class != 2 || d[5] != 1 {
        return Err(fail("ELF: only 64-bit little-endian files are handled"));
    }
    let phoff = position(u64_le(d, 32)?, "the program header offset")?;
    let phentsize = u16_le(d, 54)? as usize;
    let phnum = u16_le(d, 56)? as usize;
    if phnum > 0 && phentsize < PHDR64 {
        return Err(fail(format!(
            "ELF: program headers of {phentsize} bytes (a 64-bit file has {PHDR64})"
        )));
    }
    for i in 0..phnum {
        let at = i
            .checked_mul(phentsize)
            .and_then(|n| phoff.checked_add(n))
            .ok_or_else(|| truncated(phoff))?;
        let ph = at
            .checked_add(PHDR64)
            .and_then(|end| d.get(at..end))
            .ok_or_else(|| fail("ELF: truncated program header"))?;
        if u32::from_le_bytes([ph[0], ph[1], ph[2], ph[3]]) == PT_INTERP {
            let off = u64_le(ph, 8)?;
            let size = u64_le(ph, 32)?;
            return Ok(Some((
                at,
                position(off, "the PT_INTERP offset")?,
                position(size, "the PT_INTERP size")?,
            )));
        }
    }
    Ok(None)
}

/// The bytes of the interpreter string, or the failure of a segment that reaches outside the file.
fn interp_range(d: &[u8], off: usize, size: usize) -> Result<std::ops::Range<usize>> {
    match off.checked_add(size) {
        Some(end) if end <= d.len() => Ok(off..end),
        _ => Err(fail("ELF: PT_INTERP reaches past the end")),
    }
}

/// The program interpreter (PT_INTERP) of a 64-bit little-endian ELF, if it has one.
pub fn interpreter(d: &[u8]) -> Result<Option<String>> {
    let Some((_, off, size)) = interp_header(d)? else {
        return Ok(None);
    };
    let raw = &d[interp_range(d, off, size)?];
    let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
    Ok(Some(String::from_utf8_lossy(&raw[..end]).into_owned()))
}

/// Set the program interpreter in place. The new path must fit the old string; the rest is zero-filled and the
/// segment's sizes become the new string's (with its NUL), as a loader reads them.
pub fn set_interpreter(d: &mut [u8], interp: &str) -> Result<()> {
    let (ph, off, size) = interp_header(d)?.ok_or_else(|| fail("ELF: no PT_INTERP to set"))?;
    let range = interp_range(d, off, size)?;
    let new = interp.as_bytes();
    if new.len() + 1 > size {
        return Err(fail(format!(
            "ELF: the interpreter {interp} does not fit the {size} bytes of PT_INTERP"
        )));
    }
    d[range.clone()].fill(0);
    d[range.start..range.start + new.len()].copy_from_slice(new);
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

    /// `with_interp` with the fields of its one program header replaced.
    fn patched(edit: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut d = with_interp(EM_X86_64, 9, "/libexec/ld-elf.so.1");
        edit(&mut d);
        d
    }

    #[test]
    fn a_truncated_file_is_an_error_not_a_panic() {
        let good = with_interp(EM_X86_64, 9, "/libexec/ld-elf.so.1");
        assert_eq!(
            interpreter(&good).unwrap().as_deref(),
            Some("/libexec/ld-elf.so.1")
        );
        // every shorter prefix cuts the header, the program header or the string
        for n in 0..good.len() {
            let mut cut = good[..n].to_vec();
            assert!(interpreter(&cut).is_err(), "{n} bytes");
            assert!(set_interpreter(&mut cut, "/a").is_err(), "{n} bytes");
        }
        // an ELF64 header of 48 bytes ends before e_phentsize and e_phnum
        let mut short = elf(EM_X86_64, 0);
        short.truncate(48);
        let e = interpreter(&short).unwrap_err();
        assert!(e.to_string().contains("truncated"), "{e}");
        assert!(set_interpreter(&mut short, "/a").is_err());
    }

    #[test]
    fn fields_that_point_outside_the_file_are_errors() {
        let ph = 64;
        let cases: [(&str, Vec<u8>); 6] = [
            (
                "e_phoff near the top of the address space",
                patched(|d| d[32..40].copy_from_slice(&(u64::MAX - 3).to_le_bytes())),
            ),
            (
                "PT_INTERP offset near the top of the address space",
                patched(|d| d[ph + 8..ph + 16].copy_from_slice(&(u64::MAX - 7).to_le_bytes())),
            ),
            (
                "PT_INTERP size that wraps the end",
                patched(|d| d[ph + 32..ph + 40].copy_from_slice(&u64::MAX.to_le_bytes())),
            ),
            (
                "PT_INTERP past the end of the file",
                patched(|d| d[ph + 8..ph + 16].copy_from_slice(&4096u64.to_le_bytes())),
            ),
            (
                "program headers too small for a 64-bit file",
                patched(|d| d[54..56].copy_from_slice(&8u16.to_le_bytes())),
            ),
            (
                "a program header table past the end of the file",
                patched(|d| {
                    d[32..40].copy_from_slice(&1_000_000u64.to_le_bytes());
                    d[54..56].copy_from_slice(&u16::MAX.to_le_bytes());
                    d[56..58].copy_from_slice(&u16::MAX.to_le_bytes());
                }),
            ),
        ];
        for (what, d) in cases {
            assert!(interpreter(&d).is_err(), "{what}");
            let mut m = d.clone();
            assert!(set_interpreter(&mut m, "/a").is_err(), "{what}");
            assert_eq!(m, d, "{what}: a refused file is left as it was");
        }
    }
}
