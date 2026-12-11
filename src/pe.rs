//! PE facts the llvm-mingw driver checks: the machine and the DLLs an executable imports.
//!
//! A Windows executable of the gnullvm ABI must import Windows system libraries only: a mingw runtime DLL
//! (libunwind, libc++, libwinpthread) is not on a clean Windows, and an ARM64 build is never run here, so the
//! import table is the one place that can tell.

use crate::{fail, Result};

pub const MACHINE_AMD64: u16 = 0x8664;
pub const MACHINE_ARM64: u16 = 0xAA64;

fn truncated(at: usize) -> crate::Error {
    fail(format!("PE: truncated at byte {at}"))
}

/// `a + b`, or the failure of a file field that points outside any file.
fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or_else(|| truncated(a))
}

fn u16_at(d: &[u8], at: usize) -> Result<u16> {
    d.get(at..add(at, 2)?)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| truncated(at))
}

fn u32_at(d: &[u8], at: usize) -> Result<u32> {
    d.get(at..add(at, 4)?)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| truncated(at))
}

/// The header facts and the imported DLL names of a PE32+ file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub machine: u16,
    pub imports: Vec<String>,
}

pub fn is_pe(d: &[u8]) -> bool {
    d.starts_with(b"MZ")
}

/// One section header: virtual address, virtual size, raw size, raw pointer.
struct Section {
    va: u32,
    vsize: u32,
    raw_size: u32,
    raw: u32,
}

impl Section {
    /// The file offset of `rva` if this section holds it.
    fn offset(&self, rva: u32) -> Option<usize> {
        let inside = rva.checked_sub(self.va)?;
        if inside >= self.vsize.max(self.raw_size) {
            return None;
        }
        (self.raw as usize).checked_add(inside as usize)
    }
}

/// Every field of the file is checked against its length: a truncated or malformed image is an error, never a panic.
pub fn read(d: &[u8]) -> Result<Image> {
    if !is_pe(d) {
        return Err(fail("not a PE file (no MZ header)"));
    }
    let pe = u32_at(d, 0x3C)? as usize;
    if d.get(pe..add(pe, 4)?) != Some(b"PE\0\0") {
        return Err(fail("PE: no PE signature"));
    }
    let coff = add(pe, 4)?;
    let machine = u16_at(d, coff)?;
    let sections = u16_at(d, add(coff, 2)?)? as usize;
    let opt_size = u16_at(d, add(coff, 16)?)? as usize;
    let opt = add(coff, 20)?;
    if u16_at(d, opt)? != 0x20B {
        return Err(fail("PE: not a PE32+ image"));
    }
    // data directory 1 (imports) of a PE32+ optional header: at offset 112 + 8, 8 bytes long
    if opt_size < 128 {
        return Err(fail("PE: the optional header has no import directory"));
    }
    let (import_rva, import_size) = (u32_at(d, add(opt, 120)?)?, u32_at(d, add(opt, 124)?)?);
    let table = add(opt, opt_size)?;
    let mut map = Vec::with_capacity(sections);
    for i in 0..sections {
        let s = add(table, 40 * i)?;
        map.push(Section {
            vsize: u32_at(d, add(s, 8)?)?,
            va: u32_at(d, add(s, 12)?)?,
            raw_size: u32_at(d, add(s, 16)?)?,
            raw: u32_at(d, add(s, 20)?)?,
        });
    }
    let offset = |rva: u32| -> Result<usize> {
        map.iter()
            .find_map(|s| s.offset(rva))
            .ok_or_else(|| fail(format!("PE: RVA {rva:#x} is in no section")))
    };
    let mut imports = Vec::new();
    if import_rva != 0 && import_size != 0 {
        let mut at = offset(import_rva)?;
        loop {
            let name_rva = u32_at(d, add(at, 12)?)?;
            let first_thunk = u32_at(d, add(at, 16)?)?;
            if name_rva == 0 && first_thunk == 0 {
                break;
            }
            let start = offset(name_rva)?;
            let name = d.get(start..).ok_or_else(|| truncated(start))?;
            let len = name
                .iter()
                .position(|b| *b == 0)
                .ok_or_else(|| fail("PE: an import name has no end"))?;
            imports.push(String::from_utf8_lossy(&name[..len]).into_owned());
            at = add(at, 20)?;
        }
    }
    Ok(Image { machine, imports })
}

/// The PE machine of a Rust triple's CPU.
pub fn machine_of_triple(triple: &str) -> Option<u16> {
    match triple.split('-').next() {
        Some("x86_64") => Some(MACHINE_AMD64),
        Some("aarch64") => Some(MACHINE_ARM64),
        _ => None,
    }
}

/// An import a clean Windows does not have: a mingw runtime DLL.
pub fn is_mingw_runtime(dll: &str) -> bool {
    let l = dll.to_ascii_lowercase();
    l.starts_with("lib") || l.starts_with("msys") || l.starts_with("mingw")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A minimal PE32+ image with one section holding an import table of `dlls`.
    pub(crate) fn image(machine: u16, dlls: &[&str]) -> Vec<u8> {
        let mut d = vec![0u8; 0x400];
        d[0..2].copy_from_slice(b"MZ");
        d[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        d[0x80..0x84].copy_from_slice(b"PE\0\0");
        let coff = 0x84;
        d[coff..coff + 2].copy_from_slice(&machine.to_le_bytes());
        d[coff + 2..coff + 4].copy_from_slice(&1u16.to_le_bytes());
        let opt_size = 240u16;
        d[coff + 16..coff + 18].copy_from_slice(&opt_size.to_le_bytes());
        let opt = coff + 20;
        d[opt..opt + 2].copy_from_slice(&0x20Bu16.to_le_bytes());
        // one section: VA 0x1000, raw at 0x200, 0x200 bytes
        let sec = opt + opt_size as usize;
        d[sec..sec + 5].copy_from_slice(b".idat");
        d[sec + 8..sec + 12].copy_from_slice(&0x200u32.to_le_bytes());
        d[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        d[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
        d[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        // the import directory at RVA 0x1000, names after the descriptors
        d[opt + 120..opt + 124].copy_from_slice(&0x1000u32.to_le_bytes());
        d[opt + 124..opt + 128].copy_from_slice(&(20 * (dlls.len() as u32 + 1)).to_le_bytes());
        let mut name_rva = 0x1000 + 20 * (dlls.len() as u32 + 1);
        for (i, dll) in dlls.iter().enumerate() {
            let desc = 0x200 + 20 * i;
            d[desc + 12..desc + 16].copy_from_slice(&name_rva.to_le_bytes());
            d[desc + 16..desc + 20].copy_from_slice(&0x1100u32.to_le_bytes());
            let off = (name_rva - 0x1000 + 0x200) as usize;
            d[off..off + dll.len()].copy_from_slice(dll.as_bytes());
            name_rva += dll.len() as u32 + 1;
        }
        d
    }

    #[test]
    fn reads_machine_and_imports() {
        let img = read(&image(
            MACHINE_ARM64,
            &["KERNEL32.dll", "api-ms-win-core-synch-l1-2-0.dll"],
        ))
        .unwrap();
        assert_eq!(img.machine, MACHINE_ARM64);
        assert_eq!(
            img.imports,
            ["KERNEL32.dll", "api-ms-win-core-synch-l1-2-0.dll"]
        );
        assert!(read(b"\x7fELF").is_err());
    }

    #[test]
    fn mingw_runtime_dlls_are_named() {
        assert!(is_mingw_runtime("libunwind.dll") && is_mingw_runtime("libc++.dll"));
        assert!(is_mingw_runtime("libwinpthread-1.dll") && is_mingw_runtime("mingwm10.dll"));
        assert!(!is_mingw_runtime("KERNEL32.dll") && !is_mingw_runtime("ws2_32.dll"));
        assert_eq!(
            machine_of_triple("x86_64-pc-windows-gnullvm"),
            Some(MACHINE_AMD64)
        );
    }

    /// Offsets of `image()`: the optional header and the one section header.
    const OPT: usize = 0x84 + 20;
    const SEC: usize = OPT + 240;

    fn put32(d: &mut [u8], at: usize, v: u32) {
        d[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn a_truncated_image_is_an_error_not_a_panic() {
        let dlls = ["KERNEL32.dll", "ws2_32.dll"];
        let good = image(MACHINE_AMD64, &dlls);
        // the descriptors, then the names with their NULs, as `image()` lays them out
        let end = 0x200 + 20 * (dlls.len() + 1) + dlls.iter().map(|n| n.len() + 1).sum::<usize>();
        assert_eq!(read(&good[..end]).unwrap().imports, dlls);
        for n in 0..end {
            assert!(read(&good[..n]).is_err(), "{n} bytes");
        }
        // the import descriptor is whole, the names are cut off
        let one = image(MACHINE_AMD64, &["KERNEL32.dll"]);
        let e = read(&one[..0x214]).unwrap_err();
        assert!(e.to_string().contains("truncated"), "{e}");
    }

    #[test]
    fn fields_that_point_outside_the_file_are_errors() {
        let cases: [(&str, Vec<u8>); 7] = [
            ("a section at the top of the address space", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                put32(&mut d, SEC + 12, 0xFFFF_F000);
                put32(&mut d, SEC + 8, 0x2000);
                put32(&mut d, OPT + 120, 0xFFFF_FFF0);
                d
            }),
            ("a raw pointer at the top of the address space", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                put32(&mut d, SEC + 20, u32::MAX);
                d
            }),
            ("a name that is in no section", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                put32(&mut d, 0x200 + 12, 0x9000);
                d
            }),
            ("a raw pointer past the end of the file", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                put32(&mut d, SEC + 20, 0x7FFF_0000);
                d
            }),
            ("65535 sections", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                d[0x84 + 2..0x84 + 4].copy_from_slice(&u16::MAX.to_le_bytes());
                d
            }),
            ("an optional header too small for the import directory", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                d[0x84 + 16..0x84 + 18].copy_from_slice(&64u16.to_le_bytes());
                d
            }),
            ("the PE header past the end", {
                let mut d = image(MACHINE_AMD64, &["KERNEL32.dll"]);
                put32(&mut d, 0x3C, u32::MAX);
                d
            }),
        ];
        for (what, d) in cases {
            assert!(read(&d).is_err(), "{what}");
        }
    }
}
