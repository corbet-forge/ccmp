//! The test bundle of a row: the test executables, the binaries they drive, and the source tree they read, in one
//! archive the executor unpacks at the root they were built at.
//!
//! A test executable embeds absolute paths of its build: the package directory (`CARGO_MANIFEST_DIR`, read by
//! fixtures) and the binaries it drives (`CARGO_BIN_EXE_<name>`, in the target directory). The build therefore runs
//! below one fixed root, `<root>/src` holding the tracked files of the project and `<root>/target` the target
//! directory, and the executor recreates exactly that tree. On Windows a root such as `/var/tmp/x` resolves on the
//! current drive, the same path the executables were linked with.
//!
//! The archive is deterministic: `suite.json` first, then every file in name order, with mode 0644 or 0755,
//! owner 0 and time 0, in a gzip stream without a time stamp.

use crate::{fail, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SUITE: &str = "suite.json";
const MARKER: &str = "ccmp-claim";
const LOCK: &str = "ccmp-lock";
/// The value of a symbolic link in [`Suite::files`]: this prefix and the link's target.
const LINK: &str = "link:";

/// One test executable and the directory cargo would run it in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Test {
    /// Relative to the root, below `target/`.
    pub exe: String,
    /// Relative to the root, below `src/`: the package directory, as `cargo test` runs it.
    pub cwd: String,
}

/// `suite.json`: what the bundle holds and where it goes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub schema: u32,
    pub row: String,
    pub triple: String,
    /// The fixed root of the build; the executor recreates `src/` and `target/` below it.
    pub root: String,
    pub tests: Vec<Test>,
    /// The binaries built beside the tests, by cargo's name of the target: the path of each, relative to the root
    /// and below `target/`. The executor sets `CARGO_BIN_EXE_<name>` to it, as `cargo test` does.
    #[serde(default)]
    pub bins: BTreeMap<String, String>,
    /// Every file of the bundle but `suite.json`, relative to the root: its sha256, or `link:<target>`.
    pub files: BTreeMap<String, String>,
}

/// A relative path of plain components below `src/` or `target/`, in its one spelling (no `//`, `/./` or trailing
/// `/`), so that two names of one file are never two strings.
fn inside(p: &str) -> bool {
    let path = Path::new(p);
    let mut parts = path.components();
    matches!(parts.next(), Some(Component::Normal(first)) if first == "src" || first == "target")
        && path.components().all(|c| matches!(c, Component::Normal(_)))
        && !p.contains('\\')
        && path
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/")
            == p
}

impl Suite {
    pub fn check(&self) -> Result<()> {
        if self.schema != 1 {
            return Err(fail(format!(
                "suite.json schema {} (this ccmp reads 1)",
                self.schema
            )));
        }
        if !Path::new(&self.root).has_root() {
            return Err(fail(format!(
                "suite.json root `{}` is not absolute",
                self.root
            )));
        }
        if let Some(bad) = self.files.keys().find(|f| !inside(f)) {
            return Err(fail(format!(
                "suite.json names `{bad}`, outside src/ and target/"
            )));
        }
        // a file or a link is a leaf: nothing is made below it, so no write ever goes through a link
        for name in self.files.keys() {
            let below = format!("{name}/");
            if let Some((inner, _)) = self.files.range(below.clone()..).next() {
                if inner.starts_with(&below) {
                    return Err(fail(format!(
                        "suite.json lists `{inner}` below `{name}`, which is a file or a link"
                    )));
                }
            }
        }
        if self.tests.is_empty() {
            return Err(fail("suite.json lists no test executable"));
        }
        for (name, path) in &self.bins {
            let file = self.files.get(path);
            if name.is_empty()
                || name.contains(['=', '\0'])
                || !path.starts_with("target/")
                || file.is_none_or(|v| v.starts_with(LINK))
            {
                return Err(fail(format!(
                    "binary `{name}` is `{path}`, not a file of the bundle below target/"
                )));
            }
        }
        for t in &self.tests {
            let file = self.files.get(&t.exe);
            if !t.exe.starts_with("target/") || file.is_none_or(|v| v.starts_with(LINK)) {
                return Err(fail(format!(
                    "test `{}` is not a file of the bundle below target/",
                    t.exe
                )));
            }
            if !(t.cwd == "src" || t.cwd.starts_with("src/")) || !inside(&t.cwd) {
                return Err(fail(format!(
                    "test `{}` runs in `{}`, outside src/",
                    t.exe, t.cwd
                )));
            }
        }
        Ok(())
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn sha256_file(path: &Path) -> Result<String> {
    let mut f = File::open(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// The value of one file in [`Suite::files`]: the sha256 of a file's content (a link is not followed), or the link.
pub fn fingerprint(path: &Path) -> Result<String> {
    let m =
        std::fs::symlink_metadata(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    if m.file_type().is_symlink() {
        let target = std::fs::read_link(path)?;
        Ok(format!("{LINK}{}", target.to_string_lossy()))
    } else {
        sha256_file(path)
    }
}

/// The claim on a fixed root for the length of one build or one test run.
///
/// The root is a real directory of ours (never a symbolic link; on Unix owned by this user and not writable by group
/// or others), created when missing. A lock in it is held for the length of the claim: a second ccmp on the same
/// root is refused, never run alongside. `src/` is made only when absent or left by an earlier ccmp (the marker),
/// and removed when the claim ends. `target/` stays when the claim keeps it (the build side: it is the cache of the
/// next build at the same root), and goes with the rest otherwise (the executor side).
pub struct Root {
    dir: PathBuf,
    token: String,
    keep_target: bool,
    _lock: File,
}

fn refuse_link(p: &Path) -> Result<()> {
    if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(fail(format!(
            "{} is a symbolic link; refusing to use it",
            p.display()
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn private_dir(dir: &Path, m: &std::fs::Metadata) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::getuid().as_raw();
    if m.uid() != me {
        return Err(fail(format!(
            "{} belongs to uid {}, not to this user ({me}); refusing to build there",
            dir.display(),
            m.uid()
        )));
    }
    if m.mode() & 0o022 != 0 {
        return Err(fail(format!(
            "{} has mode {:o}: writable by group or others; refusing to build there",
            dir.display(),
            m.mode() & 0o7777
        )));
    }
    Ok(())
}

#[cfg(not(unix))]
fn private_dir(_dir: &Path, _m: &std::fs::Metadata) -> Result<()> {
    Ok(())
}

fn create_private(dir: &Path) -> Result<()> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
        .map_err(|e| fail(format!("cannot create {}: {e}", dir.display())))
}

impl Root {
    pub fn claim(dir: &Path, keep_target: bool) -> Result<Root> {
        if !dir.has_root() {
            return Err(fail(format!("the root {} is not absolute", dir.display())));
        }
        refuse_link(dir)?;
        if !dir.exists() {
            create_private(dir)?;
        }
        let m = std::fs::symlink_metadata(dir)?;
        if !m.is_dir() {
            return Err(fail(format!("{} is not a directory", dir.display())));
        }
        private_dir(dir, &m)?;
        let lock_path = dir.join(LOCK);
        refuse_link(&lock_path)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| fail(format!("{}: {e}", lock_path.display())))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(fail(format!(
                    "another ccmp holds {}; refusing to run alongside it",
                    lock_path.display()
                )))
            }
            Err(TryLockError::Error(e)) => {
                return Err(fail(format!("{}: {e}", lock_path.display())))
            }
        }
        let (marker, src, target) = (dir.join(MARKER), dir.join("src"), dir.join("target"));
        for p in [&marker, &src, &target] {
            refuse_link(p)?;
        }
        if (src.exists() || (target.exists() && !keep_target)) && !marker.is_file() {
            return Err(fail(format!(
                "{} holds a tree ccmp did not make; refusing to write over it",
                dir.display()
            )));
        }
        // what an earlier ccmp left: the lock is ours, so nobody is using it
        if src.exists() {
            std::fs::remove_dir_all(&src)?;
        }
        if target.exists() && !keep_target {
            std::fs::remove_dir_all(&target)?;
        }
        std::fs::create_dir(&src)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token =
            sha256_hex(format!("{}-{nanos}-{}", std::process::id(), dir.display()).as_bytes())
                [..32]
                .to_owned();
        std::fs::write(&marker, format!("{token}\n"))?;
        Ok(Root {
            dir: dir.to_path_buf(),
            token,
            keep_target,
            _lock: lock,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn src(&self) -> PathBuf {
        self.dir.join("src")
    }

    pub fn target(&self) -> PathBuf {
        self.dir.join("target")
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let marker = self.dir.join(MARKER);
        let ours = std::fs::read_to_string(&marker).is_ok_and(|t| t.trim() == self.token);
        if !ours {
            return;
        }
        let _ = std::fs::remove_dir_all(self.src());
        if !self.keep_target {
            let _ = std::fs::remove_dir_all(self.target());
            let _ = std::fs::remove_file(&marker);
        }
    }
}

/// The top of the Git working tree that holds `dir`.
pub fn git_top(dir: &Path) -> Result<PathBuf> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| fail(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(fail(format!(
            "{} is not in a Git working tree: a test bundle carries the tracked files",
            dir.display()
        )));
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&out.stdout).trim_end_matches('\n'),
    ))
}

/// `path` relative to the Git top. Both are resolved first: Git reports the top with symbolic links resolved, a path
/// given on the command line may still contain some.
pub fn relative_to_top(top: &Path, path: &Path, what: &str) -> Result<PathBuf> {
    let real =
        |p: &Path| std::fs::canonicalize(p).map_err(|e| fail(format!("{}: {e}", p.display())));
    let (top, path) = (real(top)?, real(path)?);
    path.strip_prefix(&top).map(Path::to_path_buf).map_err(|_| {
        fail(format!(
            "{what} {} is not below its Git top {}",
            path.display(),
            top.display()
        ))
    })
}

/// Copy the tracked files of `paths` (relative to the Git top `top`) from the working tree into `dst`, keeping
/// their relative paths, their executable bits and their symbolic links. Returns the copied paths, sorted.
pub fn copy_tracked(top: &Path, paths: &[String], dst: &Path) -> Result<Vec<String>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(top)
        .args(["ls-files", "-z", "--"])
        .args(paths)
        .output()
        .map_err(|e| fail(format!("cannot run git: {e}")))?;
    if !out.status.success() {
        return Err(fail(format!(
            "git ls-files in {} failed: {}",
            top.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let mut copied = Vec::new();
    for raw in out.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let rel =
            String::from_utf8(raw.to_vec()).map_err(|_| fail("a tracked path is not UTF-8"))?;
        let (from, to) = (top.join(&rel), dst.join(&rel));
        let m = std::fs::symlink_metadata(&from)
            .map_err(|e| fail(format!("{rel} is tracked but not in the working tree: {e}")))?;
        if let Some(parent) = to.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if m.file_type().is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(&from)?, &to)?;
            #[cfg(not(unix))]
            std::fs::copy(&from, &to)?;
        } else if m.is_dir() {
            return Err(fail(format!(
                "{rel} is a submodule; a test bundle carries files only"
            )));
        } else {
            std::fs::copy(&from, &to).map_err(|e| fail(format!("{rel}: {e}")))?;
        }
        copied.push(rel);
    }
    if copied.is_empty() {
        return Err(fail(format!("no tracked file under {paths:?}")));
    }
    copied.sort();
    Ok(copied)
}

fn executable(m: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        false
    }
}

fn header(kind: tar::EntryType, size: u64, mode: u32) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(kind);
    h.set_size(size);
    h.set_mode(mode);
    h.set_mtime(0);
    h.set_uid(0);
    h.set_gid(0);
    h
}

/// Write the archive `path`: `suite.json`, then each `(name in the bundle, file on disk)` in name order. Every name
/// must be in `suite.files` and every file of it must be given.
pub fn write(path: &Path, suite: &Suite, entries: &BTreeMap<String, PathBuf>) -> Result<()> {
    suite.check()?;
    if entries.keys().ne(suite.files.keys()) {
        return Err(fail("the bundle's files differ from suite.json's list"));
    }
    let part = path.with_extension("part");
    let file = File::create(&part).map_err(|e| fail(format!("{}: {e}", part.display())))?;
    let gz = flate2::GzBuilder::new()
        .mtime(0)
        .write(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let json = serde_json::to_vec_pretty(suite).map_err(|e| fail(e.to_string()))?;
    let mut h = header(tar::EntryType::Regular, json.len() as u64, 0o644);
    tar.append_data(&mut h, SUITE, json.as_slice())?;
    for (name, disk) in entries {
        let m = std::fs::symlink_metadata(disk)
            .map_err(|e| fail(format!("{}: {e}", disk.display())))?;
        if m.file_type().is_symlink() {
            let mut h = header(tar::EntryType::Symlink, 0, 0o777);
            tar.append_link(&mut h, name, std::fs::read_link(disk)?)?;
        } else {
            let mode = if executable(&m) { 0o755 } else { 0o644 };
            let mut h = header(tar::EntryType::Regular, m.len(), mode);
            tar.append_data(&mut h, name, File::open(disk)?)?;
        }
    }
    tar.into_inner()?.finish()?.flush()?;
    std::fs::rename(&part, path)?;
    Ok(())
}

fn open(path: &Path) -> Result<tar::Archive<flate2::read::GzDecoder<File>>> {
    let f = File::open(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
    Ok(tar::Archive::new(flate2::read::GzDecoder::new(f)))
}

/// The `suite.json` of an archive (its first entry), checked.
pub fn read_suite(path: &Path) -> Result<Suite> {
    let mut a = open(path)?;
    let mut entries = a.entries()?;
    let mut first = entries
        .next()
        .ok_or_else(|| fail(format!("{} is empty", path.display())))??;
    if first.path()?.as_ref() != Path::new(SUITE) {
        return Err(fail(format!(
            "{} does not start with {SUITE}: not a ccmp test bundle",
            path.display()
        )));
    }
    let mut text = String::new();
    first.read_to_string(&mut text)?;
    let suite: Suite = serde_json::from_str(&text).map_err(|e| fail(format!("{SUITE}: {e}")))?;
    suite.check()?;
    Ok(suite)
}

/// Unpack the archive below the claimed root: every listed file exactly once, each with the listed sha256, nothing
/// else. Symbolic links are made last, so no file is ever written through one.
pub fn unpack(path: &Path, suite: &Suite, root: &Root) -> Result<()> {
    suite.check()?;
    let mut a = open(path)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut links = Vec::new();
    for entry in a.entries()? {
        let mut entry = entry?;
        let name = entry.path()?.to_string_lossy().into_owned();
        if name == SUITE {
            continue;
        }
        let Some(want) = suite.files.get(&name) else {
            return Err(fail(format!(
                "the bundle holds `{name}`, which suite.json does not list"
            )));
        };
        if !seen.insert(name.clone()) {
            return Err(fail(format!("the bundle holds `{name}` twice")));
        }
        let dst = root.dir().join(&name);
        match entry.header().entry_type() {
            tar::EntryType::Symlink => {
                let target = entry
                    .link_name()?
                    .ok_or_else(|| fail(format!("{name}: a link without a target")))?
                    .to_string_lossy()
                    .into_owned();
                if want.strip_prefix(LINK) != Some(target.as_str()) {
                    return Err(fail(format!("{name}: the link differs from suite.json")));
                }
                links.push((dst, target));
            }
            tar::EntryType::Regular => {
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mode = entry.header().mode()?;
                let mut out =
                    File::create(&dst).map_err(|e| fail(format!("{}: {e}", dst.display())))?;
                let mut h = Sha256::new();
                let mut buf = vec![0u8; 1 << 16];
                loop {
                    let n = entry.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    h.update(&buf[..n]);
                    out.write_all(&buf[..n])?;
                }
                let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
                if &got != want {
                    return Err(fail(format!(
                        "{name} differs from the file that was bundled"
                    )));
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let m = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                    std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(m))?;
                }
                #[cfg(not(unix))]
                let _ = mode;
            }
            other => return Err(fail(format!("{name}: entry type {other:?} is not carried"))),
        }
    }
    if let Some(missing) = suite.files.keys().find(|f| !seen.contains(*f)) {
        return Err(fail(format!(
            "the bundle lacks `{missing}`, which suite.json lists"
        )));
    }
    for (dst, target) in links {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &dst)?;
        #[cfg(not(unix))]
        {
            // a link to a file of the bundle becomes a copy; links are not made without privileges there
            let from = dst.parent().unwrap_or(root.dir()).join(&target);
            if from.is_file() {
                std::fs::copy(&from, &dst)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ccmp-bundle-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn suite(root: &Path, files: BTreeMap<String, String>) -> Suite {
        Suite {
            schema: 1,
            row: "linux-x64".into(),
            triple: "x86_64-unknown-linux-gnu".into(),
            root: root.display().to_string(),
            tests: vec![Test {
                exe: "target/t/debug/deps/app-1".into(),
                cwd: "src/app".into(),
            }],
            bins: BTreeMap::new(),
            files,
        }
    }

    #[test]
    fn paths_stay_below_src_and_target() {
        assert!(inside("src/a/b.rs") && inside("target/x/debug/deps/t-1") && inside("src"));
        for bad in [
            "/etc/passwd",
            "src/../x",
            "lib/a",
            "./src/a",
            "src\\..\\x",
            "src//a",
            "src/./a",
            "src/a/",
            "",
        ] {
            assert!(!inside(bad), "{bad}");
        }
        let mut s = suite(Path::new("/r"), BTreeMap::new());
        assert!(
            s.check().is_err(),
            "the test executable is not a file of the bundle"
        );
        s.files
            .insert("target/t/debug/deps/app-1".into(), "00".into());
        s.check().unwrap();
        s.tests[0].cwd = "target".into();
        assert!(s.check().is_err());
        s.tests[0].cwd = "src".into();
        s.root = "relative".into();
        assert!(s.check().is_err());
    }

    #[test]
    fn a_bundle_round_trips_and_a_root_is_claimed_once() {
        let base = temp("rt");
        let stage = base.join("stage");
        std::fs::create_dir_all(stage.join("app")).unwrap();
        std::fs::write(stage.join("app/fixture.txt"), "fixture").unwrap();
        std::fs::write(stage.join("app-1"), "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(stage.join("app-1"), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            std::os::unix::fs::symlink("fixture.txt", stage.join("app/link.txt")).unwrap();
        }
        let root_dir = base.join("root");
        let mut entries = BTreeMap::new();
        entries.insert(
            "src/app/fixture.txt".to_owned(),
            stage.join("app/fixture.txt"),
        );
        entries.insert("target/t/debug/deps/app-1".to_owned(), stage.join("app-1"));
        #[cfg(unix)]
        entries.insert("src/app/link.txt".to_owned(), stage.join("app/link.txt"));
        let files = entries
            .iter()
            .map(|(k, v)| (k.clone(), fingerprint(v).unwrap()))
            .collect();
        let s = suite(&root_dir, files);
        let a = base.join("a.tar.gz");
        let b = base.join("b.tar.gz");
        write(&a, &s, &entries).unwrap();
        write(&b, &s, &entries).unwrap();
        assert_eq!(
            std::fs::read(&a).unwrap(),
            std::fs::read(&b).unwrap(),
            "deterministic"
        );
        assert_eq!(read_suite(&a).unwrap(), s);

        {
            let root = Root::claim(&root_dir, false).unwrap();
            assert!(
                Root::claim(&root_dir, false).is_err(),
                "a second claim is refused"
            );
            unpack(&a, &s, &root).unwrap();
            assert_eq!(
                std::fs::read_to_string(root_dir.join("src/app/fixture.txt")).unwrap(),
                "fixture"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let m = std::fs::metadata(root_dir.join("target/t/debug/deps/app-1")).unwrap();
                assert_eq!(m.permissions().mode() & 0o777, 0o755);
                assert_eq!(
                    std::fs::read_to_string(root_dir.join("src/app/link.txt")).unwrap(),
                    "fixture"
                );
                assert_eq!(
                    std::fs::metadata(&root_dir).unwrap().permissions().mode() & 0o777,
                    0o700
                );
            }
        }
        assert!(
            !root_dir.join("src").exists() && !root_dir.join("target").exists(),
            "released"
        );

        // a changed byte is found
        let mut wrong = s.clone();
        wrong
            .files
            .insert("src/app/fixture.txt".into(), sha256_hex(b"other"));
        let root = Root::claim(&root_dir, false).unwrap();
        let e = unpack(&a, &wrong, &root).unwrap_err();
        assert!(e.to_string().contains("differs"), "{e}");
        drop(root);

        // a tree ccmp did not make is never written over
        std::fs::create_dir_all(root_dir.join("src")).unwrap();
        let _ = std::fs::remove_file(root_dir.join(MARKER));
        assert!(Root::claim(&root_dir, false).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_build_side_keeps_its_target_directory() {
        let base = temp("keep");
        {
            let root = Root::claim(&base, true).unwrap();
            std::fs::create_dir_all(root.target().join("x")).unwrap();
            std::fs::write(root.src().join("a"), "a").unwrap();
        }
        assert!(base.join("target/x").is_dir() && !base.join("src").exists());
        let root = Root::claim(&base, true).unwrap();
        assert!(root.target().join("x").is_dir());
        drop(root);
        let _ = std::fs::remove_dir_all(&base);
    }

    fn with_files(files: &[(&str, &str)]) -> Suite {
        let mut s = suite(
            Path::new("/r"),
            files
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
        s.files
            .entry("target/t/debug/deps/app-1".into())
            .or_insert("00".into());
        s
    }

    #[test]
    fn nothing_is_made_below_a_file_or_a_link() {
        // a link below a link: an unpack would write through the first one
        let e = with_files(&[("src/a", "link:/elsewhere"), ("src/a/b", "link:x")])
            .check()
            .unwrap_err();
        assert!(e.to_string().contains("`src/a/b` below `src/a`"), "{e}");
        // a file below a link, a link below a file, a file below a file
        for (outer, inner) in [("link:/elsewhere", "00"), ("00", "link:x"), ("00", "11")] {
            assert!(
                with_files(&[("src/a", outer), ("src/a/b", inner)])
                    .check()
                    .is_err(),
                "{outer} / {inner}"
            );
        }
        // names that merely share a prefix are not nested
        with_files(&[
            ("src/a", "link:/elsewhere"),
            ("src/ab", "00"),
            ("src/a.txt", "link:ab"),
            ("src/b/c", "11"),
        ])
        .check()
        .unwrap();
    }

    #[test]
    fn binaries_are_files_of_the_bundle() {
        let mut s = with_files(&[
            ("target/t/debug/app", "11"),
            ("target/t/debug/lnk", "link:app"),
        ]);
        s.bins.insert("app".into(), "target/t/debug/app".into());
        s.check().unwrap();
        for (name, path) in [
            ("app", "target/t/debug/missing"),
            ("app", "target/t/debug/lnk"),
            ("app", "src/app"),
            ("", "target/t/debug/app"),
            ("a=b", "target/t/debug/app"),
        ] {
            let mut bad = s.clone();
            bad.bins.clear();
            bad.bins.insert(name.into(), path.into());
            assert!(bad.check().is_err(), "{name:?} {path}");
        }
    }

    #[test]
    fn a_suite_is_checked_again_before_it_is_unpacked() {
        let base = temp("recheck");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("app-1"), "x").unwrap();
        let mut entries = BTreeMap::new();
        entries.insert("target/t/debug/deps/app-1".to_owned(), base.join("app-1"));
        let files = entries
            .iter()
            .map(|(k, v)| (k.clone(), fingerprint(v).unwrap()))
            .collect();
        let s = suite(&base.join("root"), files);
        let a = base.join("a.tar.gz");
        write(&a, &s, &entries).unwrap();
        let root = Root::claim(&base.join("root"), false).unwrap();
        let mut bad = s.clone();
        bad.files.insert("src/l".into(), "link:/elsewhere".into());
        bad.files.insert("src/l/b".into(), "link:x".into());
        let e = unpack(&a, &bad, &root).unwrap_err();
        assert!(e.to_string().contains("below"), "{e}");
        drop(root);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_resolved_where_a_file_is_hashed_or_placed() {
        use std::os::unix::fs::symlink;
        let base = temp("links");
        std::fs::create_dir_all(base.join("real/sub")).unwrap();
        std::fs::write(base.join("real/sub/f"), "content").unwrap();
        symlink("real", base.join("via")).unwrap();
        // a path given through a link is below the Git top that Git reports resolved
        let rel =
            relative_to_top(&base.join("real"), &base.join("via/sub"), "the workspace").unwrap();
        assert_eq!(rel, Path::new("sub"));
        let top_via_link = relative_to_top(&base.join("via"), &base.join("real/sub"), "x").unwrap();
        assert_eq!(top_via_link, Path::new("sub"));
        let e = relative_to_top(&base.join("real/sub"), &base.join("real"), "the workspace")
            .unwrap_err();
        assert!(e.to_string().contains("not below its Git top"), "{e}");
        // the content hash of a file reached through a link is that of the file, a fingerprint of the link is the link
        symlink("real/sub/f", base.join("flink")).unwrap();
        assert_eq!(
            sha256_file(&base.join("flink")).unwrap(),
            sha256_hex(b"content")
        );
        assert_eq!(fingerprint(&base.join("flink")).unwrap(), "link:real/sub/f");
        let _ = std::fs::remove_dir_all(&base);
    }
}
