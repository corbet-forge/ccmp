//! The zig argument shim of the apple driver.
//!
//! cargo-zigbuild runs `$CARGO_ZIGBUILD_ZIG_PATH cc -- … -target aarch64-macos-none …` for every C compile and
//! every link. The apple driver points that variable at this program under the name [`NAME`]; it rewrites three
//! things and execs the real zig with every other argument untouched (found on zig 0.14 to 0.17):
//!
//! 1. A crate type that rustc gives an export list arrives as `-Wl,-exported_symbols_list -Wl,<file>`; zig takes
//!    the second word as an input file and the list is lost. The two are joined into the comma form.
//! 2. cargo-zigbuild hard-codes `<arch>-macos-none`, so every binary says minos 15.0. With a minimum set the
//!    version goes into the triple (`aarch64-macos.11.0-none`).
//! 3. zig leaves no spare room in a Mach-O header, so an ad-hoc signature cannot be added to an x86_64 binary.
//!    Every macOS link (not a compile-only call, not one that passes a headerpad flag itself) gets
//!    `-Wl,-headerpad_max_install_names`.

use crate::{fail, Error};
use std::ffi::{OsStr, OsString};

/// The program name under which ccmp acts as the shim.
pub const NAME: &str = "ccmp-zig";
/// The real zig the shim execs.
pub const ENV_REAL: &str = "CCMP_ZIG_REAL";
/// The minimum macOS written into the target triple.
pub const ENV_MACOS_MIN: &str = "CCMP_ZIG_MACOS_MIN";

/// The rewritten argument list (pure; see the module text).
pub fn rewrite(args: &[OsString], macos_min: Option<&str>) -> Vec<OsString> {
    let mut out = Vec::with_capacity(args.len() + 1);
    let (mut macos, mut compile_only, mut padded) = (false, false, false);
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let text = a.to_string_lossy();
        if text == "-Wl,-exported_symbols_list" && i + 1 < args.len() {
            let next = args[i + 1].to_string_lossy();
            let file = next.strip_prefix("-Wl,").unwrap_or(&next);
            out.push(OsString::from(format!("-Wl,-exported_symbols_list,{file}")));
            i += 2;
            continue;
        }
        if text == "-c" {
            compile_only = true;
        } else if text.starts_with("-Wl,-headerpad") || text.starts_with("-headerpad") {
            padded = true;
        }
        if text == "aarch64-macos-none" || text == "x86_64-macos-none" {
            macos = true;
            if let Some(min) = macos_min.filter(|m| !m.is_empty()) {
                let arch = text.trim_end_matches("-none");
                out.push(OsString::from(format!("{arch}.{min}-none")));
                i += 1;
                continue;
            }
        }
        out.push(a.clone());
        i += 1;
    }
    if macos && !compile_only && !padded {
        out.push(OsString::from("-Wl,-headerpad_max_install_names"));
    }
    out
}

/// Whether this process was started as the shim.
pub fn invoked_as_shim(argv0: &OsStr) -> bool {
    std::path::Path::new(argv0).file_name() == Some(OsStr::new(NAME))
}

/// Run as the shim: exec the real zig with the rewritten arguments. Returns only on failure.
#[cfg(not(unix))]
pub fn exec(_args: &[OsString]) -> Error {
    fail(format!("{NAME} runs on a Unix build host only"))
}

#[cfg(unix)]
pub fn exec(args: &[OsString]) -> Error {
    use std::os::unix::process::CommandExt;
    let Some(real) = std::env::var_os(ENV_REAL).filter(|r| !r.is_empty()) else {
        return fail(format!("{NAME}: {ENV_REAL} must name the real zig"));
    };
    let min = std::env::var(ENV_MACOS_MIN).ok();
    let err = std::process::Command::new(&real)
        .args(rewrite(args, min.as_deref()))
        .exec();
    fail(format!(
        "{NAME}: cannot run {}: {err}",
        real.to_string_lossy()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn r(args: &[&str], min: Option<&str>) -> Vec<String> {
        rewrite(&v(args), min)
            .into_iter()
            .map(|a| a.into_string().unwrap())
            .collect()
    }

    #[test]
    fn the_export_list_is_joined() {
        assert_eq!(
            r(
                &[
                    "cc",
                    "-target",
                    "aarch64-macos-none",
                    "-Wl,-exported_symbols_list",
                    "-Wl,/tmp/list",
                    "-o",
                    "x.dylib"
                ],
                None
            ),
            [
                "cc",
                "-target",
                "aarch64-macos-none",
                "-Wl,-exported_symbols_list,/tmp/list",
                "-o",
                "x.dylib",
                "-Wl,-headerpad_max_install_names"
            ]
        );
        // the last word alone is left as it is
        assert_eq!(
            r(&["cc", "-Wl,-exported_symbols_list"], None),
            ["cc", "-Wl,-exported_symbols_list"]
        );
    }

    #[test]
    fn the_minimum_goes_into_the_triple() {
        assert_eq!(
            r(&["cc", "-target", "x86_64-macos-none", "a.o"], Some("11.0")),
            [
                "cc",
                "-target",
                "x86_64-macos.11.0-none",
                "a.o",
                "-Wl,-headerpad_max_install_names"
            ]
        );
        assert_eq!(
            r(&["cc", "-target", "aarch64-macos-none"], Some("")),
            [
                "cc",
                "-target",
                "aarch64-macos-none",
                "-Wl,-headerpad_max_install_names"
            ]
        );
    }

    #[test]
    fn headerpad_only_on_macos_links_that_lack_one() {
        // compile-only
        assert_eq!(
            r(
                &["cc", "-c", "-target", "x86_64-macos-none", "a.c"],
                Some("11.0")
            ),
            ["cc", "-c", "-target", "x86_64-macos.11.0-none", "a.c"]
        );
        // the caller's own headerpad
        assert_eq!(
            r(
                &[
                    "cc",
                    "-target",
                    "x86_64-macos-none",
                    "-Wl,-headerpad,0x1000"
                ],
                None
            ),
            [
                "cc",
                "-target",
                "x86_64-macos-none",
                "-Wl,-headerpad,0x1000"
            ]
        );
        // not macOS: untouched
        assert_eq!(
            r(
                &["cc", "-target", "x86_64-linux-gnu.2.39", "a.o"],
                Some("11.0")
            ),
            ["cc", "-target", "x86_64-linux-gnu.2.39", "a.o"]
        );
        assert_eq!(r(&["version"], Some("11.0")), ["version"]);
    }

    #[test]
    fn shim_name_dispatch() {
        assert!(invoked_as_shim(OsStr::new("/tmp/x/ccmp-zig")));
        assert!(invoked_as_shim(OsStr::new("ccmp-zig")));
        assert!(!invoked_as_shim(OsStr::new("/usr/bin/ccmp")));
    }
}
