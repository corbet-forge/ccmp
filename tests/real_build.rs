//! Real builds of the fixture crate `tests/fixtures/hello` with the real tools.
//!
//! Ignored by default: they need the tools file (`CCMP_TOOLS`) of a host that provides every driver of the table
//! (zigbuild, apple, llvm-mingw, pkgscross, ndk, xwin). Run:
//! `CCMP_TOOLS=/path/tools.json cargo test --test real_build -- --ignored`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hello")
}

/// The fixture's own target directory, inside this crate's target directory.
fn target_dir() -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target"));
    base.join("fixture-hello")
}

fn ccmp(args: &[&str]) -> std::process::Output {
    assert!(
        std::env::var_os("CCMP_TOOLS").is_some(),
        "set CCMP_TOOLS to the tools file of this host"
    );
    Command::new(env!("CARGO_BIN_EXE_ccmp"))
        .args(args)
        .current_dir(fixture())
        .env("CARGO_TARGET_DIR", target_dir())
        .output()
        .expect("run ccmp")
}

/// One value of the tools file of this host.
fn tool(driver: &str, key: &str) -> String {
    let path = std::env::var_os("CCMP_TOOLS").expect("CCMP_TOOLS");
    let file: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    file["drivers"][driver][key]
        .as_str()
        .unwrap_or_else(|| panic!("the tools file has no {driver}.{key}"))
        .to_owned()
}

/// The manifest of a row in an output directory.
/// The revision the NDK of the tools file names in its `source.properties`.
fn ndk_revision() -> String {
    let props = Path::new(&tool("ndk", "home")).join("source.properties");
    std::fs::read_to_string(&props)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("Pkg.Revision = ").map(str::to_owned))
        .expect("Pkg.Revision")
}

fn manifest_in(dir: &Path, row: &str) -> serde_json::Value {
    let path = dir.join(format!("ccmp-{row}.json"));
    serde_json::from_slice(&std::fs::read(&path).expect("manifest")).expect("json")
}

fn manifest(row: &str) -> serde_json::Value {
    manifest_in(&target_dir().join("ccmp").join(row), row)
}

fn build(row: &str) -> serde_json::Value {
    let out = ccmp(&["build", "--row", row]);
    assert!(
        out.status.success(),
        "{row}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    manifest(row)
}

#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn linux_rows_link_for_their_machine() {
    for (row, check) in [
        ("linux-x64", "ELF machine 62"),
        ("linux-arm64", "ELF machine 183"),
        ("linux-x64-musl", "ELF machine 62"),
    ] {
        let m = build(row);
        assert_eq!(m["files"][0]["check"], check, "{row}");
        assert_eq!(m["driver"], "zigbuild");
    }
    assert_eq!(manifest("linux-arm64")["tools"]["glibc"], "2.39");
    // the x86_64 binaries run here
    for row in ["linux-x64", "linux-x64-musl"] {
        let bin = target_dir()
            .join("ccmp")
            .join(row)
            .join(format!("hello-{row}"));
        let out = Command::new(&bin).output().expect("run the built binary");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).trim(),
            "hello plain true"
        );
    }
}

#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn apple_rows_are_signed_say_their_minimum_and_rebuild_to_the_same_bytes() {
    for (row, arch) in [("macos-x64", "x86_64"), ("macos-arm64", "arm64")] {
        let first = build(row);
        assert_eq!(
            first["files"][0]["check"],
            format!("Mach-O {arch} minos 11.0")
        );
        assert_eq!(first["tools"]["macos-sdk"], tool("apple", "sdk-version"));
        // a relink of the same inputs gives the same bytes
        let main = fixture().join("src/main.rs");
        let text = std::fs::read(&main).unwrap();
        std::fs::write(&main, &text).unwrap();
        let second = build(row);
        assert_eq!(
            first["files"][0]["sha256"], second["files"][0]["sha256"],
            "{row}"
        );
    }
    // the per-target environment of [package.metadata.ccmp] reached the arm64 build only
    let arm = std::fs::read(target_dir().join("ccmp/macos-arm64/hello-macos-arm64")).unwrap();
    let x86 = std::fs::read(target_dir().join("ccmp/macos-x64/hello-macos-x64")).unwrap();
    let has = |d: &[u8]| d.windows(5).any(|w| w == b"arm64");
    assert!(has(&arm) && !has(&x86));
}

/// A test build of a signed macOS row: the bundle holds the test executables, the binary they drive and the sources,
/// each finished by the apple driver.
#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn a_test_build_leaves_the_test_executables_and_their_suite() {
    let root = target_dir().join("xroot").join("bundle-macos-x64");
    // its own output directory: the other tests write ccmp/macos-x64 at the same time
    let out_dir = target_dir().join("ccmp-tests");
    let out = ccmp(&[
        "build",
        "--row",
        "macos-x64",
        "--tests",
        "--profile",
        "dev",
        "--root",
        root.to_str().unwrap(),
        "--out",
        out_dir.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let suite = ccmp::bundle::read_suite(&out_dir.join("tests-macos-x64.tar.gz")).unwrap();
    assert_eq!(
        (suite.row.as_str(), suite.triple.as_str()),
        ("macos-x64", "x86_64-apple-darwin")
    );
    assert_eq!(suite.root, root.display().to_string());
    // the unit tests of the binary and the integration test, both run in the package directory of the fixture
    assert_eq!(suite.tests.len(), 2);
    for t in &suite.tests {
        assert!(t.exe.starts_with("target/") && suite.files.contains_key(&t.exe));
        assert!(t.cwd.ends_with("tests/fixtures/hello"), "{}", t.cwd);
    }
    assert!(suite.bins["hello"].starts_with("target/"));
    assert!(suite
        .files
        .contains_key("src/tests/fixtures/hello/data/greeting.txt"));
    let m = manifest_in(&out_dir, "macos-x64");
    assert!(m["files"][0]["check"]
        .as_str()
        .unwrap()
        .ends_with("Mach-O x86_64 minos 11.0"));
}

#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn windows_rows_import_system_libraries_only() {
    for (row, machine) in [("windows-x64", "0x8664"), ("windows-arm64", "0xaa64")] {
        let m = build(row);
        let check = m["files"][0]["check"].as_str().unwrap().to_owned();
        assert!(
            check.starts_with(&format!("PE machine {machine},")),
            "{row}: {check}"
        );
        assert_eq!(m["files"][0]["path"], format!("hello-{row}.exe"));
    }
}

#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn freebsd_binaries_name_the_freebsd_loader() {
    let m = build("freebsd-x64");
    assert_eq!(
        m["files"][0]["check"],
        "ELF machine 62 FreeBSD, interpreter /libexec/ld-elf.so.1"
    );
}

/// A test bundle built here for linux-x64 and run here, the host being that row's executor: the fixed root is
/// recreated (a test reads a file through CARGO_MANIFEST_DIR, another drives the binary through
/// CARGO_BIN_EXE_hello), the skip list leaves out a test that would fail, and without it the run is red.
#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn a_test_bundle_runs_on_its_executor() {
    let root = target_dir().join("xroot").join("bundle-linux-x64");
    let out = target_dir().join("ccmp-bundle");
    let built = ccmp(&[
        "build",
        "--row",
        "linux-x64",
        "--tests",
        "--profile",
        "dev",
        "--root",
        root.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ]);
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let m: serde_json::Value =
        serde_json::from_slice(&std::fs::read(out.join("ccmp-linux-x64.json")).unwrap()).unwrap();
    assert_eq!(m["files"][0]["path"], "tests-linux-x64.tar.gz");
    assert!(m["files"][0]["check"]
        .as_str()
        .unwrap()
        .starts_with("2 test executables, 1 binaries,"));
    let bundle = out.join("tests-linux-x64.tar.gz");
    let skip = out.join("skip.txt");
    std::fs::write(
        &skip,
        "tests::left_out_by_the_skip_list # fails when it runs\n",
    )
    .unwrap();
    let report = out.join("report.json");
    let run = |with_skip: bool| {
        let mut args = vec![
            "test",
            "--bundle",
            bundle.to_str().unwrap(),
            "--report",
            report.to_str().unwrap(),
        ];
        if with_skip {
            args.extend(["--skip", skip.to_str().unwrap()]);
        }
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_ccmp"));
        c.args(&args).env("HELLO_RUN_THE_SKIPPED", "1");
        let o = c.output().unwrap();
        let r: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
        (o.status.success(), r)
    };
    let (ok, r) = run(true);
    assert!(ok, "{r}");
    assert_eq!(
        (
            r["passed"].as_u64(),
            r["failed"].as_u64(),
            r["filtered_out"].as_u64()
        ),
        (Some(3), Some(0), Some(1))
    );
    let (ok, r) = run(false);
    assert!(!ok);
    assert_eq!(r["failed"], 1);
    assert!(
        !root.join("src").exists(),
        "the executor leaves nothing below the root"
    );
}

#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn android_binaries_name_the_android_loader() {
    for (row, machine) in [("android-x64", 62), ("android-arm64", 183)] {
        let m = build(row);
        assert_eq!(
            m["files"][0]["check"],
            format!("ELF machine {machine} Android, interpreter /system/bin/linker64")
        );
        assert_eq!(m["tools"]["ndk"], ndk_revision());
    }
}

#[test]
#[ignore = "needs the real tools (CCMP_TOOLS)"]
fn the_msvc_row_links_against_the_read_only_splat() {
    let m = build("windows-x64-msvc");
    let check = m["files"][0]["check"].as_str().unwrap();
    assert!(check.starts_with("PE machine 0x8664,"), "{check}");
    assert!(m["tools"]["windows-sdk"]
        .as_str()
        .unwrap()
        .starts_with("10."));
}
