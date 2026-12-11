//! `ccmp build`: run a driver's invocation, collect and check what it produced, and write the manifest.
//!
//! The output directory receives `<bin>-<row>[.exe]` for a binary build, or the test bundle `tests-<row>.tar.gz`
//! (see [`crate::bundle`]) for a test build, and `ccmp-<row>.json`: the row, the tools and their identities, and
//! the sha256 and size of every file.

use crate::driver::{self, Request};
use crate::table::{Driver, Row};
use crate::tools::Tools;
use crate::{bundle, fail, shim, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub kind: &'static str,
    pub sha256: String,
    pub bytes: u64,
    pub check: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Manifest {
    pub schema: u32,
    pub row: String,
    pub triple: String,
    pub driver: Driver,
    pub test: String,
    pub tested_class: bool,
    pub profile: String,
    pub tools: BTreeMap<String, String>,
    pub files: Vec<File>,
    pub seconds: f64,
}

/// The working directory of one build, removed when the build ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("ccmp-{}-{nanos}", std::process::id()));
        std::fs::create_dir(&dir).map_err(|e| fail(format!("{}: {e}", dir.display())))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a test build produced, from cargo's JSON messages.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Artifacts {
    /// Test executables (`compiler-artifact` of a test profile) and the package directory of each.
    pub tests: Vec<(PathBuf, PathBuf)>,
    /// The binaries built beside them, by cargo's name of the target (integration tests drive them through
    /// `CARGO_BIN_EXE_<name>`).
    pub bins: Vec<(String, PathBuf)>,
}

pub fn artifacts(stdout: &[u8]) -> Artifacts {
    let mut a = Artifacts::default();
    for m in String::from_utf8_lossy(stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|m| m["reason"] == "compiler-artifact")
    {
        let Some(exe) = m["executable"].as_str().map(PathBuf::from) else {
            continue;
        };
        if m["profile"]["test"] == true {
            let dir = m["manifest_path"]
                .as_str()
                .and_then(|p| Path::new(p).parent())
                .map(Path::to_path_buf)
                .unwrap_or_default();
            a.tests.push((exe, dir));
        } else if m["target"]["kind"]
            .as_array()
            .is_some_and(|k| k.iter().any(|k| k == "bin"))
        {
            let name = m["target"]["name"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| exe.file_stem().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_default();
            a.bins.push((name, exe));
        }
    }
    a.tests.sort();
    a.tests.dedup();
    a.bins.sort();
    a.bins.dedup();
    a
}

/// `p` relative to `base`, with `/` separators, or an error naming what was expected.
fn relative(p: &Path, base: &Path, what: &str) -> Result<String> {
    let rel = p.strip_prefix(base).map_err(|_| {
        fail(format!(
            "{what} {} is not below {}",
            p.display(),
            base.display()
        ))
    })?;
    Ok(rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/"))
}

/// The first line a tool prints about its version, or why there is none.
fn identity(program: &Path, args: &[&str]) -> String {
    match Command::new(program).args(args).output() {
        Ok(o) => {
            let text = if o.stdout.is_empty() {
                o.stderr
            } else {
                o.stdout
            };
            String::from_utf8_lossy(&text)
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_owned()
        }
        Err(e) => format!("unavailable: {e}"),
    }
}

/// zig keeps every object file of a link open: a crate with hundreds of codegen units fails at the usual soft limit
/// of 1024 descriptors. The soft limit goes to the hard one; cargo and zig inherit it.
#[cfg(unix)]
fn raise_fd_limit() {
    use rustix::process::{getrlimit, setrlimit, Resource};
    let mut limit = getrlimit(Resource::Nofile);
    if limit.current < limit.maximum {
        limit.current = limit.maximum;
        let _ = setrlimit(Resource::Nofile, limit);
    }
}

/// The object files (`*.o`) directly in a directory.
fn objects_in(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".o"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Sign `src` ad hoc into `dst` with rcodesign, the identifier being `dst`'s file name (rcodesign otherwise takes
/// the temporary input's name, and two builds of the same inputs would differ).
fn sign_adhoc(rcodesign: &Path, src: &Path, dst: &Path) -> Result<()> {
    let name = dst
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // quiet unless it fails: rcodesign reports every step on stderr
    let signed = Command::new(rcodesign)
        .args(["sign", "--binary-identifier", &name])
        .arg(src)
        .arg(dst)
        .output()
        .map_err(|e| fail(format!("cannot run {}: {e}", rcodesign.display())))?;
    if !signed.status.success() {
        return Err(fail(format!(
            "rcodesign sign {} failed ({}): {}",
            dst.display(),
            signed.status,
            String::from_utf8_lossy(&signed.stderr).trim()
        )));
    }
    let info = Command::new(rcodesign)
        .arg("print-signature-info")
        .arg(dst)
        .output()
        .map_err(|e| fail(format!("cannot run {}: {e}", rcodesign.display())))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&info.stdout),
        String::from_utf8_lossy(&info.stderr)
    );
    if !text.to_ascii_uppercase().contains("ADHOC") {
        return Err(fail(format!(
            "{}: no ad-hoc signature after rcodesign sign",
            dst.display()
        )));
    }
    Ok(())
}

/// Bring one produced file to `dst`, with the driver's finishing step and its check.
fn finish(row: &Row, req: &Request<'_>, tools: &Tools, src: &Path, dst: &Path) -> Result<String> {
    let min = driver::min_macos(req);
    if let Some(dir) = dst.parent() {
        std::fs::create_dir_all(dir)?;
    }
    match row.driver {
        Driver::Apple => {
            let mut bytes =
                std::fs::read(src).map_err(|e| fail(format!("{}: {e}", src.display())))?;
            crate::macho::normalize_uuid(&mut bytes)?;
            let unsigned = dst.with_extension("unsigned");
            std::fs::write(&unsigned, &bytes)?;
            let signed = sign_adhoc(&tools.path("apple", "rcodesign")?, &unsigned, dst);
            let _ = std::fs::remove_file(&unsigned);
            signed?;
        }
        Driver::Pkgscross => {
            // the cross linker writes the build host's loader path; the binary runs with the target's own
            let mut bytes =
                std::fs::read(src).map_err(|e| fail(format!("{}: {e}", src.display())))?;
            if let (Some(_), Some(loader)) = (
                crate::elf::interpreter(&bytes)?,
                crate::elf::loader_of_triple(&row.triple),
            ) {
                crate::elf::set_interpreter(&mut bytes, loader)?;
            }
            std::fs::write(dst, &bytes)?;
            // the mode of cargo's output (an executable)
            std::fs::set_permissions(dst, std::fs::metadata(src)?.permissions())?;
        }
        _ => {
            std::fs::copy(src, dst)
                .map_err(|e| fail(format!("{} -> {}: {e}", src.display(), dst.display())))?;
        }
    }
    let bytes = std::fs::read(dst)?;
    driver::check_output(row, min, &bytes).map_err(|e| fail(format!("{}: {e}", dst.display())))
}

/// Run one build into `out`.
pub fn run(
    req: &Request<'_>,
    tools: &Tools,
    table_class_tested: bool,
    target_dir: &Path,
    out: &Path,
) -> Result<Manifest> {
    let row = req.row;
    tools.check(row.driver)?;
    let started = Instant::now();
    let scratch = Scratch::new()?;
    if row.driver == Driver::Apple {
        let exe =
            std::env::current_exe().map_err(|e| fail(format!("cannot find this program: {e}")))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&exe, scratch.0.join(shim::NAME))?;
        #[cfg(not(unix))]
        return Err(fail(format!(
            "the apple driver runs on a Unix build host ({} cannot stand in for zig here)",
            exe.display()
        )));
        #[cfg(unix)]
        raise_fd_limit();
    }
    let inv = driver::plan(req, tools, &scratch.0)?;
    // rustc runs the linker in the workspace root whatever the working directory: zig leaves an object file
    // (`a.o`) there when no output is named. What is new after the build is removed and named.
    let objects_before = objects_in(&req.workspace_root);
    let mut path: OsString = OsString::new();
    for p in &inv.path_prepend {
        path.push(p.as_os_str());
        path.push(":");
    }
    path.push(std::env::var_os("PATH").unwrap_or_default());
    for p in &inv.path_append {
        path.push(":");
        path.push(p.as_os_str());
    }

    let mut cmd = Command::new(&inv.program);
    // cargo runs in the scratch directory: a relative CARGO_TARGET_DIR would land there, so the target directory
    // cargo metadata resolved (absolute) is passed on
    cmd.args(&inv.args)
        .envs(&inv.env)
        .env("CARGO_TARGET_DIR", target_dir)
        .env("PATH", &path)
        .current_dir(inv.cwd.as_deref().unwrap_or(&scratch.0));
    eprintln!(
        "ccmp: {} {} (row {}, driver {})",
        inv.program.to_string_lossy(),
        inv.args
            .iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" "),
        row.id,
        row.driver
    );
    let stdout = if inv.json_messages {
        let o = cmd
            .stderr(Stdio::inherit())
            .output()
            .map_err(|e| fail(format!("cannot run cargo: {e}")))?;
        if !o.status.success() {
            return Err(fail(format!(
                "the build of row {} failed ({})",
                row.id, o.status
            )));
        }
        o.stdout
    } else {
        let st = cmd
            .status()
            .map_err(|e| fail(format!("cannot run cargo: {e}")))?;
        if !st.success() {
            return Err(fail(format!("the build of row {} failed ({st})", row.id)));
        }
        Vec::new()
    };
    let new_objects: Vec<String> = objects_in(&req.workspace_root)
        .into_iter()
        .filter(|o| !objects_before.contains(o))
        .collect();
    for o in &new_objects {
        let _ = std::fs::remove_file(req.workspace_root.join(o));
    }
    if !new_objects.is_empty() {
        eprintln!(
            "ccmp: removed what the linker left in the workspace root: {}",
            new_objects.join(" ")
        );
    }
    // the same probes write into the working directory: the scratch directory, never the checkout
    let strays: Vec<String> = std::fs::read_dir(&scratch.0)?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != shim::NAME)
        .collect();
    if !strays.is_empty() {
        eprintln!(
            "ccmp: the build left files in its working directory (kept out of the checkout): {}",
            strays.join(" ")
        );
    }

    std::fs::create_dir_all(out)?;
    let mut files = Vec::new();
    if req.tests {
        let root = req
            .root
            .as_deref()
            .ok_or_else(|| fail("a test build needs its fixed root"))?;
        let found = artifacts(&stdout);
        if found.tests.is_empty() {
            return Err(fail(format!(
                "the test build of row {} produced no test executable",
                row.id
            )));
        }
        let stage = scratch.0.join("bundle");
        let mut entries: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut checks = BTreeMap::new();
        let mut tests = Vec::new();
        for exe in found
            .tests
            .iter()
            .map(|(e, _)| e)
            .chain(found.bins.iter().map(|(_, e)| e))
        {
            let name = format!("target/{}", relative(exe, target_dir, "the executable")?);
            let staged = stage.join(&name);
            checks.insert(name.clone(), finish(row, req, tools, exe, &staged)?);
            entries.insert(name, staged);
        }
        let mut bins = BTreeMap::new();
        for (name, exe) in &found.bins {
            let path = format!("target/{}", relative(exe, target_dir, "the binary")?);
            if bins.insert(name.clone(), path).is_some() {
                return Err(fail(format!(
                    "two binaries are named `{name}`: CARGO_BIN_EXE_{name} could name only one; select one package with -p"
                )));
            }
        }
        for (exe, dir) in &found.tests {
            tests.push(bundle::Test {
                exe: format!("target/{}", relative(exe, target_dir, "the executable")?),
                cwd: format!("src/{}", relative(dir, &root.join("src"), "the package")?)
                    .trim_end_matches('/')
                    .to_owned(),
            });
        }
        for rel in &req.sources {
            entries.insert(format!("src/{rel}"), root.join("src").join(rel));
        }
        let fingerprints = entries
            .iter()
            .map(|(k, v)| Ok((k.clone(), bundle::fingerprint(v)?)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let suite = bundle::Suite {
            schema: 1,
            row: row.id.clone(),
            triple: row.triple.clone(),
            root: root.display().to_string(),
            tests,
            bins,
            files: fingerprints,
        };
        let name = format!("tests-{}.tar.gz", row.id);
        let archive = out.join(&name);
        bundle::write(&archive, &suite, &entries)?;
        let bytes = std::fs::metadata(&archive)?.len();
        files.push(File {
            path: name,
            kind: "tests",
            sha256: bundle::fingerprint(&archive)?,
            bytes,
            check: format!(
                "{} test executables, {} binaries, {} source files; {}",
                suite.tests.len(),
                found.bins.len(),
                req.sources.len(),
                checks
                    .values()
                    .next()
                    .map(String::as_str)
                    .unwrap_or_default()
            ),
        });
    } else {
        if req.selection.bins.is_empty() {
            return Err(fail("the selected packages have no binary to build"));
        }
        let built = target_dir
            .join(&row.triple)
            .join(driver::profile_dir(&req.profile));
        for bin in &req.selection.bins {
            let name = format!("{bin}{}", row.exe_suffix());
            let src = built.join(&name);
            let out_name = format!("{bin}-{}{}", row.id, row.exe_suffix());
            let dst = out.join(&out_name);
            let check = finish(row, req, tools, &src, &dst)?;
            let bytes = std::fs::read(&dst)?;
            files.push(File {
                path: out_name,
                kind: "bin",
                sha256: sha256_hex(&bytes),
                bytes: bytes.len() as u64,
                check,
            });
        }
    }

    let mut ids = BTreeMap::new();
    ids.insert(
        "rustc".to_owned(),
        identity(Path::new("rustc"), &["--version"]),
    );
    ids.insert(
        "cargo".to_owned(),
        identity(Path::new("cargo"), &["--version"]),
    );
    if matches!(row.driver, Driver::Zigbuild | Driver::Apple) {
        ids.insert(
            "zig".to_owned(),
            identity(&tools.path("zigbuild", "zig")?, &["version"]),
        );
        ids.insert(
            "cargo-zigbuild".to_owned(),
            identity(&tools.path("zigbuild", "cargo-zigbuild")?, &["--version"]),
        );
    }
    if row.driver == Driver::Apple {
        ids.insert(
            "macos-sdk".to_owned(),
            tools.value("apple", "sdk-version")?.to_owned(),
        );
        ids.insert(
            "rcodesign".to_owned(),
            identity(&tools.path("apple", "rcodesign")?, &["--version"]),
        );
    }
    match row.driver {
        Driver::LlvmMingw => {
            let root = tools.path("llvm-mingw", "root")?;
            let name = root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            ids.insert("llvm-mingw".to_owned(), name);
            ids.insert(
                "clang".to_owned(),
                identity(&root.join("bin/clang"), &["--version"]),
            );
        }
        Driver::Ndk => {
            let home = tools.path("ndk", "home")?;
            let revision = std::fs::read_to_string(home.join("source.properties"))
                .ok()
                .and_then(|t| {
                    t.lines()
                        .find_map(|l| l.strip_prefix("Pkg.Revision = ").map(str::to_owned))
                })
                .unwrap_or_else(|| "unknown".into());
            ids.insert("ndk".to_owned(), revision);
            // cargo-ndk answers only when cargo is its caller
            let version = Command::new(tools.path("ndk", "cargo-ndk")?)
                .args(["ndk", "--version"])
                .env("CARGO", "cargo")
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                .unwrap_or_else(|e| format!("unavailable: {e}"));
            ids.insert("cargo-ndk".to_owned(), version);
        }
        Driver::Xwin => {
            let sdk = tools.path("xwin", "sdk")?;
            let mut versions: Vec<String> = std::fs::read_dir(sdk.join("sdk/include"))
                .map(|d| {
                    d.filter_map(|e| e.ok())
                        .map(|e| e.file_name().to_string_lossy().into_owned())
                        .filter(|n| n.starts_with(|c: char| c.is_ascii_digit()))
                        .collect()
                })
                .unwrap_or_default();
            versions.sort();
            ids.insert("windows-sdk".to_owned(), versions.join(" "));
            // the splat's own record of the packages it holds
            ids.insert(
                "xwin-splat".to_owned(),
                std::fs::read(sdk.join("DONE"))
                    .map(|b| format!("DONE sha256 {}", &sha256_hex(&b)[..16]))
                    .unwrap_or_else(|_| "no DONE record".into()),
            );
            ids.insert(
                "clang-cl".to_owned(),
                identity(
                    &tools.path("xwin", "llvm")?.join("clang-cl"),
                    &["--version"],
                ),
            );
        }
        Driver::Pkgscross => {
            let cc = tools
                .path("pkgscross", &row.triple)?
                .join(format!("bin/{}-cc", row.triple));
            ids.insert("cc".to_owned(), identity(&cc, &["--version"]));
        }
        _ => {}
    }
    if let Some(g) = req
        .selection
        .settings
        .glibc
        .as_deref()
        .or(row.glibc.as_deref())
    {
        if row.driver == Driver::Zigbuild {
            ids.insert("glibc".to_owned(), g.to_owned());
        }
    }
    let manifest = Manifest {
        schema: 1,
        row: row.id.clone(),
        triple: row.triple.clone(),
        driver: row.driver,
        test: row.test.clone(),
        tested_class: table_class_tested,
        profile: req.profile.clone(),
        tools: ids,
        files,
        seconds: (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
    };
    let path = out.join(format!("ccmp-{}.json", row.id));
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&manifest).unwrap_or_default() + "\n",
    )?;
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_and_binary_artifacts_come_from_cargo_messages() {
        let out = br#"{"reason":"compiler-artifact","manifest_path":"/r/src/app/Cargo.toml","target":{"kind":["bin"]},"profile":{"test":true},"executable":"/r/target/t/debug/deps/app-1"}
{"reason":"compiler-artifact","manifest_path":"/r/src/app/Cargo.toml","target":{"kind":["bin"],"name":"app-cli"},"profile":{"test":false},"executable":"/r/target/t/debug/app"}
{"reason":"compiler-artifact","manifest_path":"/r/src/lib/Cargo.toml","target":{"kind":["lib"]},"profile":{"test":false},"executable":null}
{"reason":"build-finished","success":true}
not json
{"reason":"compiler-artifact","manifest_path":"/r/src/app/Cargo.toml","target":{"kind":["test"]},"profile":{"test":true},"executable":"/r/target/t/debug/deps/it-2"}"#;
        let a = artifacts(out);
        assert_eq!(
            a.tests,
            [
                (
                    PathBuf::from("/r/target/t/debug/deps/app-1"),
                    PathBuf::from("/r/src/app")
                ),
                (
                    PathBuf::from("/r/target/t/debug/deps/it-2"),
                    PathBuf::from("/r/src/app")
                )
            ]
        );
        assert_eq!(
            a.bins,
            [("app-cli".to_owned(), PathBuf::from("/r/target/t/debug/app"))]
        );
        assert_eq!(
            relative(Path::new("/r/target/t/x"), Path::new("/r/target"), "x").unwrap(),
            "t/x"
        );
        assert!(relative(Path::new("/elsewhere/x"), Path::new("/r/target"), "x").is_err());
    }

    #[test]
    fn sha256_is_lowercase_hex() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
