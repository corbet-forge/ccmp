//! `ccmp test`: run the test executables of a bundle on the executor of its row.
//!
//! The bundle is unpacked at the root it was built at (see [`crate::bundle`]), every executable runs in its package
//! directory as `cargo test` would run it, and the result is one report. A failing test fails the run unless the
//! skip list names it; a run in which nothing passed fails too.

use crate::bundle::{self, Root};
use crate::{fail, Result};
use serde::Serialize;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

/// The counts of libtest's `test result:` lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub passed: u64,
    pub failed: u64,
    pub ignored: u64,
    pub filtered_out: u64,
}

impl Counts {
    fn add(&mut self, o: &Counts) {
        self.passed += o.passed;
        self.failed += o.failed;
        self.ignored += o.ignored;
        self.filtered_out += o.filtered_out;
    }
}

/// The sum of every `test result:` line of a libtest output.
pub fn counts(output: &str) -> Counts {
    let mut c = Counts::default();
    for line in output.lines().filter(|l| l.starts_with("test result:")) {
        for part in line.split(';') {
            let words: Vec<&str> = part.split_whitespace().collect();
            let Some(i) = words.iter().position(|w| w.parse::<u64>().is_ok()) else {
                continue;
            };
            let n: u64 = words[i].parse().unwrap_or(0);
            match words.get(i + 1..).unwrap_or(&[]) {
                ["passed", ..] => c.passed += n,
                ["failed", ..] => c.failed += n,
                ["ignored", ..] => c.ignored += n,
                ["filtered", "out", ..] => c.filtered_out += n,
                _ => {}
            }
        }
    }
    c
}

/// The operating system and CPU of a triple, in the words of `std::env::consts`.
pub fn os_arch(triple: &str) -> Option<(&'static str, &str)> {
    let arch = triple.split('-').next()?;
    let os = if triple.contains("-apple-darwin") {
        "macos"
    } else if triple.contains("-windows-") {
        "windows"
    } else if triple.ends_with("-freebsd") {
        "freebsd"
    } else if triple.contains("-linux-android") {
        "android"
    } else if triple.contains("-linux-") {
        "linux"
    } else {
        return None;
    };
    Some((os, arch))
}

/// Refuse a bundle this host cannot run natively (the table tests natively only).
pub fn runs_here(triple: &str, host_os: &str, host_arch: &str) -> Result<()> {
    match os_arch(triple) {
        Some((os, arch)) if os == host_os && arch == host_arch => Ok(()),
        Some((os, arch)) => Err(fail(format!(
            "a bundle of {triple} runs on {os} {arch}, this host is {host_os} {host_arch}"
        ))),
        None => Err(fail(format!(
            "this version of ccmp runs no test bundle of {triple}"
        ))),
    }
}

/// One skip list: a test name per line, `#` starts a comment.
pub fn parse_skip(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub exe: String,
    pub code: Option<i32>,
    #[serde(flatten)]
    pub counts: Counts,
    pub seconds: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub schema: u32,
    pub row: String,
    pub triple: String,
    pub root: String,
    pub bundle_sha256: String,
    pub executables: usize,
    #[serde(flatten)]
    pub counts: Counts,
    pub skipped_by_list: Vec<String>,
    pub ok: bool,
    pub results: Vec<Outcome>,
}

/// Run a bundle. `skip` names tests libtest leaves out (exact names); `extra` goes to every executable.
pub fn run(path: &Path, skip: &[String], extra: &[OsString]) -> Result<Report> {
    let suite = bundle::read_suite(path)?;
    runs_here(&suite.triple, std::env::consts::OS, std::env::consts::ARCH)?;
    let bundle_sha256 = bundle::fingerprint(path)?;
    let root = Root::claim(Path::new(&suite.root), false)?;
    bundle::unpack(path, &suite, &root)?;
    let mut results = Vec::new();
    let mut total = Counts::default();
    for t in &suite.tests {
        let exe = root.dir().join(&t.exe);
        let mut cmd = Command::new(&exe);
        cmd.current_dir(root.dir().join(&t.cwd));
        if !skip.is_empty() {
            cmd.arg("--exact");
            for s in skip {
                cmd.arg("--skip").arg(s);
            }
        }
        cmd.args(extra);
        let started = Instant::now();
        let out = cmd
            .output()
            .map_err(|e| fail(format!("cannot run {}: {e}", exe.display())))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let c = counts(&text);
        println!(
            "==== {} (exit {:?})\n{}",
            t.exe,
            out.status.code(),
            text.trim_end()
        );
        total.add(&c);
        results.push(Outcome {
            exe: t.exe.clone(),
            code: out.status.code(),
            counts: c,
            seconds: (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
        });
    }
    let ok = results.iter().all(|r| r.code == Some(0)) && total.failed == 0 && total.passed > 0;
    Ok(Report {
        schema: 1,
        row: suite.row,
        triple: suite.triple,
        root: suite.root,
        bundle_sha256,
        executables: results.len(),
        counts: total,
        skipped_by_list: skip.to_vec(),
        ok,
        results,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libtest_result_lines_are_summed() {
        let out = "running 3 tests\n\
            test a ... ok\n\
            test result: ok. 3 passed; 0 failed; 1 ignored; 0 measured; 2 filtered out; finished in 0.01s\n\
            \n\
            test result: FAILED. 4 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.00s\n\
            not a test result: 9 passed\n";
        assert_eq!(
            counts(out),
            Counts {
                passed: 7,
                failed: 1,
                ignored: 1,
                filtered_out: 2
            }
        );
    }

    #[test]
    fn a_bundle_runs_on_its_own_system_only() {
        runs_here("x86_64-unknown-linux-gnu", "linux", "x86_64").unwrap();
        runs_here("x86_64-unknown-linux-musl", "linux", "x86_64").unwrap();
        runs_here("x86_64-apple-darwin", "macos", "x86_64").unwrap();
        runs_here("x86_64-pc-windows-gnullvm", "windows", "x86_64").unwrap();
        runs_here("x86_64-unknown-freebsd", "freebsd", "x86_64").unwrap();
        runs_here("x86_64-linux-android", "android", "x86_64").unwrap();
        assert!(runs_here("aarch64-apple-darwin", "macos", "x86_64").is_err());
        assert!(runs_here("x86_64-linux-android", "linux", "x86_64").is_err());
        assert!(runs_here("wasm32-wasip1", "linux", "x86_64").is_err());
    }

    #[test]
    fn skip_lists_take_one_name_per_line() {
        assert_eq!(
            parse_skip("# why\nnet::live_fetch\n\n  ui::font  # no fonts there\n"),
            ["net::live_fetch", "ui::font"]
        );
    }
}
