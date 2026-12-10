//! Drivers: a row and a project become ONE cargo invocation (pure, so it is tested without any tool), and the
//! check of what that invocation produced.

use crate::project::Selection;
use crate::table::{Driver, Row};
use crate::tools::Tools;
use crate::{elf, fail, macho, pe, shim, Result};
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
    /// A test build: the fixed root it runs below (`<root>/src` the project, `<root>/target` the target directory).
    pub root: Option<PathBuf>,
    /// A test build: the source files copied below `<root>/src`, relative to it.
    pub sources: Vec<String>,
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
    /// Directories put at the end of PATH (tools whose unprefixed names must never shadow the host's).
    pub path_append: Vec<PathBuf>,
    /// The working directory, when the tool needs one in the workspace (else a scratch directory).
    pub cwd: Option<PathBuf>,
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

/// The tool prefix of llvm-mingw for a gnullvm triple.
fn mingw_prefix(triple: &str) -> Result<&'static str> {
    match triple {
        "x86_64-pc-windows-gnullvm" => Ok("x86_64-w64-mingw32"),
        "aarch64-pc-windows-gnullvm" => Ok("aarch64-w64-mingw32"),
        other => Err(fail(format!("{other} is not a gnullvm Windows target"))),
    }
}

fn existing(p: PathBuf) -> Result<PathBuf> {
    if p.exists() {
        Ok(p)
    } else {
        Err(fail(format!("{} does not exist", p.display())))
    }
}

/// The per-target compiler, archiver and linker variables of the drivers that run plain cargo with a cross
/// toolchain (named per target, so a generic `CC` of the host never reaches the foreign target), and the
/// directory of that toolchain's programs.
fn cross_env(row: &Row, tools: &Tools) -> Result<(BTreeMap<String, String>, PathBuf)> {
    let (bin, cc, cxx, ar) = match row.driver {
        Driver::LlvmMingw => {
            let bin = tools.path("llvm-mingw", "root")?.join("bin");
            let p = mingw_prefix(&row.triple)?;
            (
                bin.clone(),
                bin.join(format!("{p}-clang")),
                bin.join(format!("{p}-clang++")),
                bin.join(format!("{p}-ar")),
            )
        }
        Driver::Pkgscross => {
            let bin = tools.path("pkgscross", &row.triple)?.join("bin");
            let t = &row.triple;
            (
                bin.clone(),
                bin.join(format!("{t}-cc")),
                bin.join(format!("{t}-c++")),
                bin.join(format!("{t}-ar")),
            )
        }
        Driver::Ndk => {
            let bin = tools
                .path("ndk", "home")?
                .join("toolchains/llvm/prebuilt/linux-x86_64/bin");
            let api = row
                .api
                .ok_or_else(|| fail(format!("row {} has no api", row.id)))?;
            let clang = format!("{}{api}-clang", row.triple);
            (
                bin.clone(),
                bin.join(&clang),
                bin.join(format!("{clang}++")),
                bin.join("llvm-ar"),
            )
        }
        other => {
            return Err(fail(format!(
                "the {other} driver has no cross toolchain variables"
            )))
        }
    };
    let u = row.triple_underscored();
    let mut env = BTreeMap::new();
    let cc = existing(cc)?.display().to_string();
    env.insert(
        format!("CARGO_TARGET_{}_LINKER", u.to_ascii_uppercase()),
        cc.clone(),
    );
    env.insert(format!("CC_{u}"), cc);
    env.insert(format!("CXX_{u}"), existing(cxx)?.display().to_string());
    env.insert(format!("AR_{u}"), existing(ar)?.display().to_string());
    Ok((env, bin))
}

/// The compiler, archiver, linker and the include and library paths of the MSVC ABI, from a splat of the Microsoft
/// CRT and Windows SDK (the layout `xwin splat` writes: `crt/`, `sdk/`) and an LLVM with clang-cl, lld-link and
/// llvm-lib. Read only: nothing is downloaded or written at build time.
fn msvc_env(row: &Row, tools: &Tools) -> Result<BTreeMap<String, String>> {
    let sdk = tools.path("xwin", "sdk")?;
    let llvm = tools.path("xwin", "llvm")?;
    let arch = row.arch();
    let dir = |p: &str| existing(sdk.join(p)).map(|p| p.display().to_string());
    let includes = [
        dir("crt/include")?,
        dir("sdk/include/ucrt")?,
        dir("sdk/include/um")?,
        dir("sdk/include/shared")?,
        dir("sdk/include/winrt")?,
    ];
    let libs = [
        dir(&format!("crt/lib/{arch}"))?,
        dir(&format!("sdk/lib/um/{arch}"))?,
        dir(&format!("sdk/lib/ucrt/{arch}"))?,
    ];
    let clang_cl = existing(llvm.join("clang-cl"))?.display().to_string();
    let u = row.triple_underscored();
    let mut cflags = format!(
        "--target={} -Wno-unused-command-line-argument -fuse-ld=lld-link",
        row.triple
    );
    for i in &includes {
        cflags.push_str(&format!(" /imsvc {i}"));
    }
    let mut rustflags = "-C linker-flavor=lld-link".to_owned();
    for l in &libs {
        rustflags.push_str(&format!(" -Lnative={l}"));
    }
    let mut env = BTreeMap::new();
    let upper = u.to_ascii_uppercase();
    env.insert(
        format!("CARGO_TARGET_{upper}_LINKER"),
        existing(llvm.join("lld-link"))?.display().to_string(),
    );
    env.insert(format!("CARGO_TARGET_{upper}_RUSTFLAGS"), rustflags);
    env.insert(format!("CC_{u}"), clang_cl.clone());
    env.insert(format!("CXX_{u}"), clang_cl);
    env.insert(
        format!("AR_{u}"),
        existing(llvm.join("llvm-lib"))?.display().to_string(),
    );
    env.insert(format!("CXXFLAGS_{u}"), format!("{cflags} /EHsc"));
    env.insert(format!("CFLAGS_{u}"), cflags);
    env.insert(
        format!("BINDGEN_EXTRA_CLANG_ARGS_{u}"),
        includes
            .iter()
            .map(|i| format!("-I{i}"))
            .collect::<Vec<_>>()
            .join(" "),
    );
    Ok(env)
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
    let mut path_append = Vec::new();
    let mut cwd = None;
    let args = match row.driver {
        Driver::Cargo => cargo_args("build", &row.triple, req),
        Driver::LlvmMingw | Driver::Pkgscross => {
            let (vars, bin) = cross_env(row, tools)?;
            for (k, v) in vars {
                env.insert(k, v.into());
            }
            // last on PATH: llvm-mingw's unprefixed clang and lld must never shadow the host toolchain
            path_append.push(bin);
            cargo_args("build", &row.triple, req)
        }
        Driver::Xwin => {
            for (k, v) in msvc_env(row, tools)? {
                env.insert(k, v.into());
            }
            cargo_args("build", &row.triple, req)
        }
        Driver::Ndk => {
            // cargo-ndk sets the compiler, archiver and linker of the target and the NDK's link workarounds
            let api = row
                .api
                .ok_or_else(|| fail(format!("row {} has no api", row.id)))?;
            env.insert(
                "ANDROID_NDK_HOME".into(),
                tools.path("ndk", "home")?.into_os_string(),
            );
            path_prepend.push(parent(&tools.path("ndk", "cargo-ndk")?)?);
            let mut a: Vec<OsString> = vec![
                "ndk".into(),
                "--target".into(),
                row.triple.clone().into(),
                "--platform".into(),
                api.to_string().into(),
                "--manifest-path".into(),
                req.manifest.clone().into_os_string(),
            ];
            // cargo-ndk reads `cargo metadata` of its working directory, whatever the manifest path says
            cwd = req.manifest.parent().map(Path::to_path_buf);
            // cargo-ndk passes --manifest-path on to cargo and refuses it twice
            let mut rest = cargo_args("build", &row.triple, req);
            if let Some(i) = rest.iter().position(|x| x == "--manifest-path") {
                rest.drain(i..i + 2);
            }
            a.extend(rest);
            a
        }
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
    };
    Ok(Invocation {
        program: "cargo".into(),
        args,
        env,
        path_prepend,
        path_append,
        cwd,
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
        Driver::LlvmMingw | Driver::Pkgscross | Driver::Ndk => env = cross_env(row, tools)?.0,
        Driver::Xwin => env = msvc_env(row, tools)?,
        Driver::Zigbuild => {
            return Err(fail(format!(
                "row {} links through cargo-zigbuild, which plain cargo cannot do: use `ccmp build --row {}` (a `cargo check --target {}` needs no variable)",
                row.id, row.id, row.triple
            )))
        }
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
        Driver::Pkgscross => {
            let h = elf::header(bytes)?;
            let want = elf::machine_of_triple(&row.triple)
                .ok_or_else(|| fail(format!("no ELF machine is known for {}", row.triple)))?;
            if h.machine != want || h.osabi != 9 {
                return Err(fail(format!(
                    "the file is ELF machine {} OSABI {}, row {} wants machine {want} OSABI 9 (FreeBSD)",
                    h.machine, h.osabi, row.id
                )));
            }
            let interp = elf::interpreter(bytes)?;
            let loader = elf::loader_of_triple(&row.triple);
            if interp.is_some() && interp.as_deref() != loader {
                return Err(fail(format!(
                    "the program interpreter is {interp:?}, row {} wants {loader:?}",
                    row.id
                )));
            }
            Ok(format!(
                "ELF machine {} FreeBSD, interpreter {}",
                h.machine,
                interp.as_deref().unwrap_or("none (static)")
            ))
        }
        Driver::LlvmMingw | Driver::Xwin => {
            let img = pe::read(bytes)?;
            let want = pe::machine_of_triple(&row.triple)
                .ok_or_else(|| fail(format!("no PE machine is known for {}", row.triple)))?;
            if img.machine != want {
                return Err(fail(format!(
                    "the file is PE machine {:#x}, row {} wants {want:#x}",
                    img.machine, row.id
                )));
            }
            if img.imports.is_empty() {
                return Err(fail("no import table was read from the file"));
            }
            if row.driver == Driver::Xwin {
                // the MSVC ABI may import the Visual C++ runtime (a redistributable a project ships or links
                // statically); named, not refused
                let vc: Vec<&String> = img
                    .imports
                    .iter()
                    .filter(|d| d.to_ascii_lowercase().starts_with("vcruntime"))
                    .collect();
                return Ok(format!(
                    "PE machine {:#x}, {} imports{}",
                    img.machine,
                    img.imports.len(),
                    if vc.is_empty() {
                        String::new()
                    } else {
                        format!(", Visual C++ runtime {vc:?}")
                    }
                ));
            }
            let runtime: Vec<&String> = img
                .imports
                .iter()
                .filter(|d| pe::is_mingw_runtime(d))
                .collect();
            if !runtime.is_empty() {
                return Err(fail(format!(
                    "the file imports a mingw runtime DLL that a clean Windows does not have: {runtime:?}"
                )));
            }
            Ok(format!(
                "PE machine {:#x}, {} system imports",
                img.machine,
                img.imports.len()
            ))
        }
        Driver::Ndk => {
            let h = elf::header(bytes)?;
            let want = elf::machine_of_triple(&row.triple)
                .ok_or_else(|| fail(format!("no ELF machine is known for {}", row.triple)))?;
            let interp = elf::interpreter(bytes)?;
            if h.machine != want || interp.as_deref() != Some("/system/bin/linker64") {
                return Err(fail(format!(
                    "the file is ELF machine {} with interpreter {interp:?}, row {} wants machine {want} and /system/bin/linker64",
                    h.machine, row.id
                )));
            }
            Ok(format!(
                "ELF machine {} Android, interpreter /system/bin/linker64",
                h.machine
            ))
        }
        Driver::Zigbuild => {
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
            root: None,
            sources: Vec::new(),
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
    fn profiles_map_to_cargo_arguments() {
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
    }

    /// A tools file whose cross toolchains are empty files in a fresh directory.
    fn cross_tools() -> (Tools, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "ccmp-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let mingw = root.join("llvm-mingw/bin");
        let bsd = root.join("freebsd-cc/bin");
        std::fs::create_dir_all(&mingw).unwrap();
        std::fs::create_dir_all(&bsd).unwrap();
        for p in ["x86_64-w64-mingw32", "aarch64-w64-mingw32"] {
            for t in ["clang", "clang++", "ar"] {
                std::fs::write(mingw.join(format!("{p}-{t}")), "").unwrap();
            }
        }
        for t in ["cc", "c++", "ar"] {
            std::fs::write(bsd.join(format!("x86_64-unknown-freebsd-{t}")), "").unwrap();
        }
        let json = format!(
            r#"{{"schema": 1, "drivers": {{"llvm-mingw": {{"root": "{}"}}, "pkgscross": {{"x86_64-unknown-freebsd": "{}"}}}}}}"#,
            root.join("llvm-mingw").display(),
            root.join("freebsd-cc").display()
        );
        (Tools::parse(&json).unwrap(), root)
    }

    #[test]
    fn llvm_mingw_names_every_tool_per_target_and_appends_its_bin() {
        let t = Table::builtin();
        let (tools, root) = cross_tools();
        let inv = plan(
            &req(t.row("windows-arm64").unwrap(), Settings::default(), false),
            &tools,
            Path::new("/s"),
        )
        .unwrap();
        let bin = root.join("llvm-mingw/bin");
        assert_eq!(
            inv.env["CARGO_TARGET_AARCH64_PC_WINDOWS_GNULLVM_LINKER"],
            bin.join("aarch64-w64-mingw32-clang").into_os_string()
        );
        assert_eq!(
            inv.env["CC_aarch64_pc_windows_gnullvm"],
            bin.join("aarch64-w64-mingw32-clang").into_os_string()
        );
        assert_eq!(
            inv.env["CXX_aarch64_pc_windows_gnullvm"],
            bin.join("aarch64-w64-mingw32-clang++").into_os_string()
        );
        assert_eq!(
            inv.env["AR_aarch64_pc_windows_gnullvm"],
            bin.join("aarch64-w64-mingw32-ar").into_os_string()
        );
        assert!(!inv.env.contains_key("CC"));
        assert_eq!(inv.path_append, [bin]);
        assert!(inv.path_prepend.is_empty());
        assert_eq!(strings(&inv.args)[0], "build");
        let e = exports(t.row("windows-x64").unwrap(), &tools).unwrap();
        assert_eq!(e.len(), 4);
        assert!(e.contains_key("CC_x86_64_pc_windows_gnullvm"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn pkgscross_points_cargo_and_cc_at_the_cross_compiler() {
        let t = Table::builtin();
        let (tools, root) = cross_tools();
        let e = exports(t.row("freebsd-x64").unwrap(), &tools).unwrap();
        let bin = root.join("freebsd-cc/bin");
        assert_eq!(
            e["CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_LINKER"],
            bin.join("x86_64-unknown-freebsd-cc").display().to_string()
        );
        assert_eq!(
            e["AR_x86_64_unknown_freebsd"],
            bin.join("x86_64-unknown-freebsd-ar").display().to_string()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn ndk_runs_cargo_ndk_at_the_row_api() {
        let t = Table::builtin();
        let root = std::env::temp_dir().join(format!("ccmp-ndk-{}", std::process::id()));
        let bin = root.join("ndk/toolchains/llvm/prebuilt/linux-x86_64/bin");
        std::fs::create_dir_all(&bin).unwrap();
        for f in [
            "x86_64-linux-android21-clang",
            "x86_64-linux-android21-clang++",
            "llvm-ar",
        ] {
            std::fs::write(bin.join(f), "").unwrap();
        }
        std::fs::write(root.join("cargo-ndk"), "").unwrap();
        let tools = Tools::parse(&format!(
            r#"{{"schema": 1, "drivers": {{"ndk": {{"home": "{}", "cargo-ndk": "{}"}}}}}}"#,
            root.join("ndk").display(),
            root.join("cargo-ndk").display()
        ))
        .unwrap();
        let row = t.row("android-x64").unwrap();
        let inv = plan(
            &req(row, Settings::default(), false),
            &tools,
            Path::new("/s"),
        )
        .unwrap();
        let a = strings(&inv.args);
        assert_eq!(
            a[..8],
            [
                "ndk",
                "--target",
                "x86_64-linux-android",
                "--platform",
                "21",
                "--manifest-path",
                "/w/Cargo.toml",
                "build"
            ]
        );
        assert_eq!(a.iter().filter(|x| *x == "--manifest-path").count(), 1);
        assert_eq!(inv.cwd.as_deref(), Some(Path::new("/w")));
        assert_eq!(
            inv.env["ANDROID_NDK_HOME"],
            root.join("ndk").into_os_string()
        );
        assert_eq!(inv.path_prepend, std::slice::from_ref(&root));
        let e = exports(row, &tools).unwrap();
        assert_eq!(
            e["CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER"],
            bin.join("x86_64-linux-android21-clang")
                .display()
                .to_string()
        );
        assert!(check_output(
            row,
            None,
            &elf::tests::with_interp(elf::EM_X86_64, 0, "/system/bin/linker64")
        )
        .is_ok());
        assert!(check_output(
            row,
            None,
            &elf::tests::with_interp(elf::EM_X86_64, 0, "/lib64/ld-linux-x86-64.so.2")
        )
        .is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn xwin_reads_a_splat_and_names_the_msvc_tools_per_target() {
        let t = Table::builtin();
        let root = std::env::temp_dir().join(format!("ccmp-xwin-{}", std::process::id()));
        for d in [
            "splat/crt/include",
            "splat/sdk/include/ucrt",
            "splat/sdk/include/um",
            "splat/sdk/include/shared",
            "splat/sdk/include/winrt",
            "splat/crt/lib/x86_64",
            "splat/sdk/lib/um/x86_64",
            "splat/sdk/lib/ucrt/x86_64",
            "llvm",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in ["clang-cl", "lld-link", "llvm-lib"] {
            std::fs::write(root.join("llvm").join(f), "").unwrap();
        }
        let tools = Tools::parse(&format!(
            r#"{{"schema": 1, "drivers": {{"xwin": {{"sdk": "{}", "llvm": "{}"}}}}}}"#,
            root.join("splat").display(),
            root.join("llvm").display()
        ))
        .unwrap();
        let row = t.row("windows-x64-msvc").unwrap();
        let inv = plan(
            &req(row, Settings::default(), false),
            &tools,
            Path::new("/s"),
        )
        .unwrap();
        let s = |k: &str| inv.env[k].to_string_lossy().into_owned();
        assert_eq!(
            s("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER"),
            root.join("llvm/lld-link").display().to_string()
        );
        assert!(
            s("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS").contains(&format!(
                "-Lnative={}",
                root.join("splat/sdk/lib/ucrt/x86_64").display()
            ))
        );
        assert!(s("CFLAGS_x86_64_pc_windows_msvc").contains("/imsvc "));
        assert!(s("CXXFLAGS_x86_64_pc_windows_msvc").ends_with("/EHsc"));
        assert!(!inv.env.contains_key("LIB") && !inv.env.contains_key("CC"));
        assert_eq!(strings(&inv.args)[0], "build");
        assert_eq!(exports(row, &tools).unwrap().len(), 8);
        let img = pe::tests::image(pe::MACHINE_AMD64, &["KERNEL32.dll", "VCRUNTIME140.dll"]);
        assert!(check_output(row, None, &img)
            .unwrap()
            .contains("Visual C++ runtime"));
        let _ = std::fs::remove_dir_all(root);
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
        let win = t.row("windows-x64").unwrap();
        assert!(check_output(
            win,
            None,
            &pe::tests::image(pe::MACHINE_AMD64, &["KERNEL32.dll"])
        )
        .is_ok());
        let e = check_output(
            win,
            None,
            &pe::tests::image(pe::MACHINE_AMD64, &["KERNEL32.dll", "libunwind.dll"]),
        )
        .unwrap_err();
        assert!(e.to_string().contains("mingw runtime"), "{e}");
        assert!(check_output(
            win,
            None,
            &pe::tests::image(pe::MACHINE_ARM64, &["KERNEL32.dll"])
        )
        .is_err());
        let bsd = t.row("freebsd-x64").unwrap();
        assert!(check_output(
            bsd,
            None,
            &elf::tests::with_interp(elf::EM_X86_64, 9, "/libexec/ld-elf.so.1")
        )
        .is_ok());
        assert!(check_output(
            bsd,
            None,
            &elf::tests::with_interp(elf::EM_X86_64, 9, "/nix/store/x/ld-elf.so.1")
        )
        .is_err());
        assert!(check_output(
            bsd,
            None,
            &elf::tests::with_interp(elf::EM_X86_64, 0, "/libexec/ld-elf.so.1")
        )
        .is_err());
    }
}
