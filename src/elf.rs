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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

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
