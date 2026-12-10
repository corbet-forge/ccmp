//! Drivers: a row and a project become ONE cargo invocation (pure, so it is tested without any tool), and the
//! check of what that invocation produced.

use crate::project::Selection;
use crate::table::{Driver, Row};
use crate::tools::Tools;
use crate::{elf, fail, macho, shim, Result};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// What to build.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    pub row: &'a Row,
    /// The workspace's `Cargo.toml`, absolute (the build runs in a scratch directory).
    pub manifest: PathBuf,
    /// The workspace root (cargo metadata), where rustc runs the linker.
    pub workspace_root: PathBuf,
    pub selection: Selection,
    /// A cargo profile name: `release` (default), `dev`, or a custom one.
    pub profile: String,
    /// Build the test executables instead of the binaries.
    pub tests: bool,
    /// `--locked` (default true).
    pub locked: bool,
    /// Extra arguments for cargo, after `--`.
    pub cargo_args: Vec<OsString>,
}

/// One process to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invocation {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub env: BTreeMap<String, OsString>,
    /// Directories put in front of PATH, first one first.
    pub path_prepend: Vec<PathBuf>,
    /// Test executables are read from cargo's JSON messages on stdout.
    pub json_messages: bool,
}

/// Where cargo leaves a profile's output inside `<target>/<triple>/`.
pub fn profile_dir(profile: &str) -> &str {
    match profile {
        "dev" | "test" => "debug",
        "release" | "bench" => "release",
        other => other,
    }
}

/// Which drivers this version of ccmp can build with.
pub fn available(driver: Driver) -> bool {
    matches!(driver, Driver::Cargo | Driver::Zigbuild | Driver::Apple)
}

pub fn not_yet(driver: Driver) -> crate::Error {
    fail(format!(
        "the {driver} driver is not in this version of ccmp (available: cargo, zigbuild, apple)"
    ))
}

/// The glibc baseline of a build: the crate's own (lower) one, else the row's.
fn glibc<'a>(req: &'a Request<'_>) -> Result<Option<&'a str>> {
    let crate_glibc = req.selection.settings.glibc.as_deref();
    if crate_glibc.is_some() && req.row.glibc.is_none() {
        return Err(fail(format!(
            "[package.metadata.ccmp] glibc is set, but row {} has no glibc baseline",
            req.row.id
        )));
    }
    Ok(crate_glibc.or(req.row.glibc.as_deref()))
}

/// The minimum macOS of a build: the crate's own, else the row's.
pub fn min_macos<'a>(req: &'a Request<'_>) -> Option<&'a str> {
    req.selection
        .settings
        .min_macos
        .as_deref()
        .or(req.row.min_macos.as_deref())
}

fn cargo_args(sub: &str, target: &str, req: &Request<'_>) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec![
        sub.into(),
        "--manifest-path".into(),
        req.manifest.clone().into_os_string(),
    ];
    a.push("--target".into());
    a.push(target.into());
    match req.profile.as_str() {
        "dev" => {}
        "release" => a.push("--release".into()),
        other => {
            a.push("--profile".into());
            a.push(other.into());
        }
    }
    if req.locked {
        a.push("--locked".into());
    }
    for p in &req.selection.packages {
        a.push("-p".into());
        a.push(p.into());
    }
    if req.tests {
        a.push("--tests".into());
        a.push("--message-format=json-render-diagnostics".into());
    } else {
        for b in &req.selection.bins {
            a.push("--bin".into());
            a.push(b.into());
        }
    }
    a.extend(req.cargo_args.iter().cloned());
    a
}

/// The invocation of one build. `scratch` is the build's working directory; for the apple driver it holds the
/// shim link ([`shim::NAME`]), which the caller creates.
pub fn plan(req: &Request<'_>, tools: &Tools, scratch: &Path) -> Result<Invocation> {
    let row = req.row;
    let mut env: BTreeMap<String, OsString> = BTreeMap::new();
    if let Some(extra) = req.selection.settings.env.get(&row.triple) {
        for (k, v) in extra {
            env.insert(k.clone(), v.into());
        }
    }
    let mut path_prepend = Vec::new();
    let args = match row.driver {
        Driver::Cargo => cargo_args("build", &row.triple, req),
        Driver::Zigbuild => {
            let target = match glibc(req)? {
                Some(g) => format!("{}.{g}", row.triple),
                None => row.triple.clone(),
            };
            env.insert(
                "CARGO_ZIGBUILD_ZIG_PATH".into(),
                tools.path("zigbuild", "zig")?.into_os_string(),
            );
            path_prepend.push(parent(&tools.path("zigbuild", "cargo-zigbuild")?)?);
            cargo_args("zigbuild", &target, req)
        }
        Driver::Apple => {
            let min =
                min_macos(req).ok_or_else(|| fail(format!("row {} has no min-macos", row.id)))?;
            env.insert(
                "CARGO_ZIGBUILD_ZIG_PATH".into(),
                scratch.join(shim::NAME).into_os_string(),
            );
            env.insert(
                shim::ENV_REAL.into(),
                tools.path("zigbuild", "zig")?.into_os_string(),
            );
            env.insert(shim::ENV_MACOS_MIN.into(), min.into());
            env.insert("MACOSX_DEPLOYMENT_TARGET".into(), min.into());
            env.insert(
                "SDKROOT".into(),
                tools.path("apple", "sdk")?.into_os_string(),
            );
            path_prepend.push(parent(&tools.path("zigbuild", "cargo-zigbuild")?)?);
            cargo_args("zigbuild", &row.triple, req)
        }
        other => return Err(not_yet(other)),
    };
    Ok(Invocation {
        program: "cargo".into(),
        args,
        env,
        path_prepend,
        json_messages: req.tests,
    })
}

/// The variables a plain `cargo build/check --target <triple>` needs for a row (`ccmp env`).
pub fn exports(row: &Row, tools: &Tools) -> Result<BTreeMap<String, String>> {
    let mut env = BTreeMap::new();
    match row.driver {
        Driver::Cargo => {}
        Driver::Apple => {
            env.insert("SDKROOT".into(), tools.path("apple", "sdk")?.display().to_string());
            if let Some(min) = &row.min_macos {
                env.insert("MACOSX_DEPLOYMENT_TARGET".into(), min.clone());
            }
        }
        Driver::Zigbuild => {
            return Err(fail(format!(
                "row {} links through cargo-zigbuild, which plain cargo cannot do: use `ccmp build --row {}` (a `cargo check --target {}` needs no variable)",
                row.id, row.id, row.triple
            )))
        }
        other => return Err(not_yet(other)),
    }
    Ok(env)
}

fn parent(p: &Path) -> Result<PathBuf> {
    p.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| fail(format!("{} has no directory", p.display())))
}

/// Check one produced file against its row. Returns a short description for the manifest.
pub fn check_output(row: &Row, min_macos: Option<&str>, bytes: &[u8]) -> Result<String> {
    match row.driver {
        Driver::Zigbuild | Driver::Pkgscross | Driver::Ndk => {
            let h = elf::header(bytes)?;
            let want = elf::machine_of_triple(&row.triple)
                .ok_or_else(|| fail(format!("no ELF machine is known for {}", row.triple)))?;
            if h.machine != want || h.class != 2 {
                return Err(fail(format!(
                    "the file is ELF machine {} class {}, row {} wants machine {want} class 2",
                    h.machine, h.class, row.id
                )));
            }
            Ok(format!("ELF machine {}", h.machine))
        }
        Driver::Apple => {
            let want = macho::arch_of_triple(&row.triple).ok_or_else(|| {
                fail(format!(
                    "no Mach-O architecture is known for {}",
                    row.triple
                ))
            })?;
            let slices = macho::slices(bytes)?;
            if slices.len() != 1 || slices[0].arch != want {
                return Err(fail(format!(
                    "the file's slices are {:?}, row {} wants one {want} slice",
                    slices.iter().map(|s| s.arch.as_str()).collect::<Vec<_>>(),
                    row.id
                )));
            }
            if slices[0].minos.as_deref() != min_macos {
                return Err(fail(format!(
                    "the file says minos {:?}, the build declared {:?}",
                    slices[0].minos, min_macos
                )));
            }
            Ok(format!("Mach-O {want} minos {}", min_macos.unwrap_or("?")))
        }
        Driver::Cargo => {
            if row.triple.starts_with("wasm32-") && !bytes.starts_with(b"\0asm") {
                return Err(fail(format!(
                    "the file is not WebAssembly (row {})",
                    row.id
                )));
            }
            Ok("checked".into())
        }
        other => Err(not_yet(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Settings;
    use crate::table::Table;

    fn tools() -> Tools {
        // existing paths stand in for the tools: only existence is checked when planning
        Tools::parse(
            r#"{"schema": 1, "drivers": {
                 "zigbuild": {"zig": "/bin/sh", "cargo-zigbuild": "/bin/sh"},
                 "apple": {"sdk": "/", "sdk-version": "14.4", "rcodesign": "/bin/sh"}}}"#,
        )
        .unwrap()
    }

    fn req<'a>(row: &'a Row, settings: Settings, tests: bool) -> Request<'a> {
        Request {
            row,
            manifest: "/w/Cargo.toml".into(),
            workspace_root: "/w".into(),
            selection: Selection {
                packages: vec!["app".into()],
                bins: vec!["app".into()],
                settings,
            },
            profile: "release".into(),
            tests,
            locked: true,
            cargo_args: vec![],
        }
    }

    fn strings(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn zigbuild_carries_the_glibc_baseline_in_the_target() {
        let t = Table::builtin();
        let row = t.row("linux-arm64").unwrap();
        let inv = plan(
            &req(row, Settings::default(), false),
            &tools(),
            Path::new("/s"),
        )
        .unwrap();
        assert_eq!(inv.program, "cargo");
        assert_eq!(
            strings(&inv.args),
            [
                "zigbuild",
                "--manifest-path",
                "/w/Cargo.toml",
                "--target",
                "aarch64-unknown-linux-gnu.2.39",
                "--release",
                "--locked",
                "-p",
                "app",
                "--bin",
                "app"
            ]
        );
        assert_eq!(inv.env["CARGO_ZIGBUILD_ZIG_PATH"], "/bin/sh");
        assert_eq!(inv.path_prepend, [PathBuf::from("/bin")]);
        // never a generic CC: the runner's CC must not reach a foreign target
        assert!(!inv.env.contains_key("CC") && !inv.env.contains_key("CXX"));
    }

    #[test]
    fn a_crate_may_lower_the_baseline_and_musl_has_none() {
        let t = Table::builtin();
        let lambda = Settings {
            glibc: Some("2.34".into()),
            ..Settings::default()
        };
        let inv = plan(
            &req(t.row("linux-arm64").unwrap(), lambda.clone(), false),
            &tools(),
            Path::new("/s"),
        )
        .unwrap();
        assert!(strings(&inv.args).contains(&"aarch64-unknown-linux-gnu.2.34".to_owned()));
        let musl = plan(
            &req(t.row("linux-x64-musl").unwrap(), Settings::default(), false),
            &tools(),
            Path::new("/s"),
        )
        .unwrap();
        assert!(strings(&musl.args).contains(&"x86_64-unknown-linux-musl".to_owned()));
        let e = plan(
            &req(t.row("linux-x64-musl").unwrap(), lambda, false),
            &tools(),
            Path::new("/s"),
        )
        .unwrap_err();
        assert!(e.to_string().contains("no glibc baseline"), "{e}");
    }

    #[test]
    fn apple_goes_through_the_shim_with_the_sdk_and_the_minimum() {
        let t = Table::builtin();
        let mut settings = Settings::default();
        settings.env.insert(
            "aarch64-apple-darwin".into(),
            [("VARIANT".to_owned(), "arm64".to_owned())].into(),
        );
        let inv = plan(
            &req(t.row("macos-arm64").unwrap(), settings, true),
            &tools(),
            Path::new("/scratch"),
        )
        .unwrap();
        assert_eq!(inv.env["CARGO_ZIGBUILD_ZIG_PATH"], "/scratch/ccmp-zig");
        assert_eq!(inv.env[shim::ENV_REAL], "/bin/sh");
        assert_eq!(inv.env[shim::ENV_MACOS_MIN], "11.0");
        assert_eq!(inv.env["MACOSX_DEPLOYMENT_TARGET"], "11.0");
        assert_eq!(inv.env["SDKROOT"], "/");
        assert_eq!(inv.env["VARIANT"], "arm64");
        let a = strings(&inv.args);
        assert!(a.contains(&"aarch64-apple-darwin".to_owned()));
        assert!(a.contains(&"--tests".to_owned()) && !a.contains(&"--bin".to_owned()));
        assert!(inv.json_messages);
    }

    #[test]
    fn profiles_and_unavailable_drivers() {
        let t = Table::builtin();
        let mut r = req(t.row("web-wasm32").unwrap(), Settings::default(), false);
        r.profile = "dev".into();
        let a = strings(&plan(&r, &tools(), Path::new("/s")).unwrap().args);
        assert!(!a.contains(&"--release".to_owned()) && a[0] == "build");
        r.profile = "dist".into();
        let a = strings(&plan(&r, &tools(), Path::new("/s")).unwrap().args);
        assert!(a.windows(2).any(|w| w == ["--profile", "dist"]));
        assert_eq!(profile_dir("dev"), "debug");
        assert_eq!(profile_dir("dist"), "dist");
        let e = plan(
            &req(t.row("windows-x64").unwrap(), Settings::default(), false),
            &tools(),
            Path::new("/s"),
        )
        .unwrap_err();
        assert!(e.to_string().contains("not in this version"));
    }

    #[test]
    fn a_driver_without_its_tools_refuses() {
        let t = Table::builtin();
        let none = Tools::parse(r#"{"schema": 1}"#).unwrap();
        let e = plan(
            &req(t.row("macos-x64").unwrap(), Settings::default(), false),
            &none,
            Path::new("/s"),
        )
        .unwrap_err();
        assert!(e.to_string().contains("not provisioned"), "{e}");
    }

    #[test]
    fn exports_for_plain_cargo() {
        let t = Table::builtin();
        let e = exports(t.row("macos-x64").unwrap(), &tools()).unwrap();
        assert_eq!(e["SDKROOT"], "/");
        assert!(exports(t.row("linux-arm64").unwrap(), &tools()).is_err());
        assert!(exports(t.row("web-wasm32").unwrap(), &tools())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn outputs_are_checked_against_the_row() {
        let t = Table::builtin();
        let arm = t.row("linux-arm64").unwrap();
        assert!(check_output(arm, None, &elf::tests::elf(elf::EM_AARCH64, 0)).is_ok());
        assert!(check_output(arm, None, &elf::tests::elf(elf::EM_X86_64, 0)).is_err());
        let mac = t.row("macos-arm64").unwrap();
        let good = macho::tests::thin(macho::CPU_ARM64, [1; 16], 11 << 16, b"x");
        assert!(check_output(mac, Some("11.0"), &good).is_ok());
        assert!(check_output(mac, Some("12.0"), &good)
            .unwrap_err()
            .to_string()
            .contains("minos"));
        let x86 = macho::tests::thin(macho::CPU_X86_64, [1; 16], 11 << 16, b"x");
        assert!(check_output(mac, Some("11.0"), &x86).is_err());
        assert!(check_output(t.row("web-wasm32").unwrap(), None, b"\0asm\x01\0\0\0").is_ok());
        assert!(check_output(t.row("web-wasm32").unwrap(), None, b"\x7fELF").is_err());
    }
}
