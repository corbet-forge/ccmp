//! The `ccmp` command. See `ccmp help`.

use ccmp::driver::{self, Request};
use ccmp::project::{declared_rows, Workspace};
use ccmp::table::{Driver, Table};
use ccmp::tools::{self, Tools};
use ccmp::{fail, shim, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
ccmp: build a Rust project for one row of the target table

  ccmp build --row ID [-p PKG]... [--bin NAME]... [--profile P] [--manifest-path PATH]
             [--out DIR] [--tests [--root DIR] [--source PATH]...] [-- CARGO_ARGS...]
      build the workspace for one row with the row's driver; write <bin>-<row>[.exe] and ccmp-<row>.json
      into DIR (default <target-dir>/ccmp/<row>).
      --tests builds the test executables instead, below the fixed root DIR (default
      /var/tmp/ccmp-<workspace>-<row>) from the tracked files of the workspace and of each --source PATH
      (relative to the Git top), and writes the bundle tests-<row>.tar.gz
  ccmp test --bundle FILE [--skip FILE] [--report FILE] [-- TEST_ARGS...]
      on the row's executor: unpack the bundle at its root, run every test executable in its package
      directory, write the report; exit 1 unless every executable passed (tests the skip list names
      are left out) and at least one test ran
  ccmp env --row ID
      print the variables a plain `cargo build/check --target` needs for the row (shell exports)
  ccmp rows [--project DIR]
      print the table as JSON, or the rows DIR/.ci/ccid.toml declares, joined with the table
  ccmp doctor
      which drivers this host provides (the tools file named by CCMP_TOOLS); exit 1 if a named tool is missing

A row id may be given in an older spelling the table lists as an alias.";

struct Args {
    rest: std::vec::IntoIter<OsString>,
}

impl Args {
    fn value(&mut self, flag: &str) -> Result<String> {
        self.rest
            .next()
            .and_then(|v| v.into_string().ok())
            .ok_or_else(|| fail(format!("{flag} needs a value")))
    }
}

fn absolute(p: &Path) -> Result<PathBuf> {
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(p))
    }
}

fn build(mut args: Args) -> Result<()> {
    let (mut row, mut packages, mut bins) = (None, Vec::new(), Vec::new());
    let (mut profile, mut tests, mut manifest, mut out) = ("release".to_owned(), false, None, None);
    let (mut root, mut sources) = (None, Vec::new());
    let mut cargo_args = Vec::new();
    while let Some(a) = args.rest.next() {
        match a.to_str() {
            Some("--row") => row = Some(args.value("--row")?),
            Some("-p" | "--package") => packages.push(args.value("-p")?),
            Some("--bin") => bins.push(args.value("--bin")?),
            Some("--profile") => profile = args.value("--profile")?,
            Some("--release") => profile = "release".into(),
            Some("--tests") => tests = true,
            Some("--manifest-path") => {
                manifest = Some(PathBuf::from(args.value("--manifest-path")?))
            }
            Some("--out") => out = Some(PathBuf::from(args.value("--out")?)),
            Some("--root") => root = Some(PathBuf::from(args.value("--root")?)),
            Some("--source") => sources.push(args.value("--source")?),
            Some("--") => cargo_args.extend(args.rest.by_ref()),
            _ => {
                return Err(fail(format!(
                    "build: unknown argument {}\n\n{USAGE}",
                    a.to_string_lossy()
                )))
            }
        }
    }
    let row_id = row.ok_or_else(|| fail(format!("build needs --row\n\n{USAGE}")))?;
    let table = Table::builtin();
    let row = table.row(&row_id)?;
    let tools = Tools::from_env()?;
    if !tests && (root.is_some() || !sources.is_empty()) {
        return Err(fail("--root and --source belong to a test build (--tests)"));
    }
    let manifest = absolute(&manifest.unwrap_or_else(|| PathBuf::from("Cargo.toml")))?;
    let ws = Workspace::load(Path::new("cargo"), &manifest)?;
    let out = match out {
        Some(o) => absolute(&o)?,
        None => ws.target_directory().join("ccmp").join(&row.id),
    };
    // a test build runs on a copy of the tracked files below the fixed root
    let (claim, copied) = if tests {
        let dir = match root {
            Some(r) => absolute(&r)?,
            None => PathBuf::from(format!(
                "/var/tmp/ccmp-{}-{}",
                ws.root()
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "project".into()),
                row.id
            )),
        };
        let claim = ccmp::bundle::Root::claim(&dir, true)?;
        let top = ccmp::bundle::git_top(ws.root())?;
        let ws_rel = ccmp::bundle::relative_to_top(&top, ws.root(), "the workspace")?;
        let mut paths = vec![if ws_rel.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            ws_rel.to_string_lossy().into_owned()
        }];
        paths.extend(sources);
        let copied = ccmp::bundle::copy_tracked(&top, &paths, &claim.src())?;
        // the manifest's directory is resolved, its own name is kept (a manifest may itself be a link)
        let manifest_rel = ccmp::bundle::relative_to_top(
            &top,
            manifest.parent().unwrap_or(Path::new("/")),
            "the manifest",
        )?
        .join(manifest.file_name().unwrap_or_default());
        (Some((claim, manifest_rel)), copied)
    } else {
        (None, Vec::new())
    };
    let (ws, manifest, target_dir) = match &claim {
        Some((c, manifest_rel)) => {
            let m = c.src().join(manifest_rel);
            (Workspace::load(Path::new("cargo"), &m)?, m, c.target())
        }
        None => {
            let t = ws.target_directory().to_path_buf();
            (ws, manifest, t)
        }
    };
    let selection = ws.select(&packages, &bins)?;
    let req = Request {
        row,
        manifest,
        workspace_root: ws.root().to_path_buf(),
        root: claim.as_ref().map(|(c, _)| c.dir().to_path_buf()),
        sources: copied,
        selection,
        profile,
        tests,
        locked: true,
        cargo_args,
    };
    let m = ccmp::build::run(&req, &tools, table.tested(row), &target_dir, &out)?;
    drop(claim);
    for f in &m.files {
        println!("{}  {}", f.sha256, out.join(&f.path).display());
    }
    eprintln!(
        "ccmp: row {} built in {} s, {} file(s) in {}",
        m.row,
        m.seconds,
        m.files.len(),
        out.display()
    );
    Ok(())
}

fn test(mut args: Args) -> Result<bool> {
    let (mut bundle, mut skip, mut report, mut extra) = (None, None, None, Vec::new());
    while let Some(a) = args.rest.next() {
        match a.to_str() {
            Some("--bundle") => bundle = Some(PathBuf::from(args.value("--bundle")?)),
            Some("--skip") => skip = Some(PathBuf::from(args.value("--skip")?)),
            Some("--report") => report = Some(PathBuf::from(args.value("--report")?)),
            Some("--") => extra.extend(args.rest.by_ref()),
            _ => {
                return Err(fail(format!(
                    "test: unknown argument {}\n\n{USAGE}",
                    a.to_string_lossy()
                )))
            }
        }
    }
    let bundle = absolute(&bundle.ok_or_else(|| fail("test needs --bundle"))?)?;
    let skip = match skip {
        Some(p) => ccmp::suite::parse_skip(
            &std::fs::read_to_string(&p).map_err(|e| fail(format!("{}: {e}", p.display())))?,
        ),
        None => Vec::new(),
    };
    let r = ccmp::suite::run(&bundle, &skip, &extra)?;
    let json = serde_json::to_string_pretty(&r).unwrap_or_default() + "\n";
    if let Some(p) = report {
        std::fs::write(&p, &json).map_err(|e| fail(format!("{}: {e}", p.display())))?;
    }
    eprintln!(
        "ccmp: row {}: {} passed, {} failed, {} ignored, {} left out in {} test executables: {}",
        r.row,
        r.counts.passed,
        r.counts.failed,
        r.counts.ignored,
        r.counts.filtered_out,
        r.executables,
        if r.ok { "ok" } else { "FAILED" }
    );
    Ok(r.ok)
}

fn shell_quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', r"'\''"))
}

fn env(mut args: Args) -> Result<()> {
    let mut row = None;
    while let Some(a) = args.rest.next() {
        match a.to_str() {
            Some("--row") => row = Some(args.value("--row")?),
            _ => {
                return Err(fail(format!(
                    "env: unknown argument {}",
                    a.to_string_lossy()
                )))
            }
        }
    }
    let table = Table::builtin();
    let row = table.row(&row.ok_or_else(|| fail("env needs --row"))?)?;
    for (k, v) in driver::exports(row, &Tools::from_env()?)? {
        println!("export {k}={}", shell_quote(&v));
    }
    Ok(())
}

fn rows(mut args: Args) -> Result<()> {
    let mut project = None;
    while let Some(a) = args.rest.next() {
        match a.to_str() {
            Some("--project") => project = Some(PathBuf::from(args.value("--project")?)),
            _ => {
                return Err(fail(format!(
                    "rows: unknown argument {}",
                    a.to_string_lossy()
                )))
            }
        }
    }
    let table = Table::builtin();
    let rows: Vec<serde_json::Value> = match project {
        None => table.rows().map(|r| row_json(&table, r)).collect(),
        Some(dir) => {
            let path = dir.join(".ci/ccid.toml");
            let text = std::fs::read_to_string(&path)
                .map_err(|e| fail(format!("{}: {e}", path.display())))?;
            declared_rows(&text)?
                .iter()
                .map(|id| {
                    let r = table.row(id)?;
                    let mut v = row_json(&table, r);
                    v["declared_as"] = id.as_str().into();
                    Ok(v)
                })
                .collect::<Result<_>>()?
        }
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&rows).unwrap_or_default()
    );
    Ok(())
}

fn row_json(table: &Table, r: &ccmp::table::Row) -> serde_json::Value {
    let mut v = serde_json::to_value(r).unwrap_or_default();
    v["tested_class"] = table.tested(r).into();
    v
}

fn doctor() -> Result<()> {
    let tools = Tools::from_env()?;
    let table = Table::builtin();
    let mut missing = 0;
    println!("tools file: {}", tools.origin());
    for d in Driver::ALL {
        let rows: Vec<&str> = table
            .rows()
            .filter(|r| r.driver == d)
            .map(|r| r.id.as_str())
            .collect();
        let state = match tools.check(d) {
            Ok(()) => "ready".to_owned(),
            Err(e) => {
                if tools::needs(d)
                    .iter()
                    .any(|(s, k, _)| tools.value(s, k).is_ok())
                {
                    missing += 1;
                }
                format!("not provisioned: {e}")
            }
        };
        println!("{d:<11} {state}  (rows: {})", rows.join(", "));
    }
    if missing > 0 {
        return Err(fail(format!(
            "{missing} driver(s) are named in the tools file with a tool missing"
        )));
    }
    Ok(())
}

fn main() -> ExitCode {
    let mut argv = std::env::args_os();
    let argv0 = argv.next().unwrap_or_default();
    if shim::invoked_as_shim(&argv0) {
        let e = shim::exec(&argv.collect::<Vec<_>>());
        eprintln!("{e}");
        return ExitCode::from(2);
    }
    let all: Vec<OsString> = argv.collect();
    let mut it = all.into_iter();
    let cmd = it
        .next()
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args = Args { rest: it };
    let result = match cmd.as_str() {
        "build" => build(args),
        "env" => env(args),
        "test" => match test(args) {
            Ok(true) => Ok(()),
            Ok(false) => return ExitCode::FAILURE,
            Err(e) => Err(e),
        },
        "rows" => rows(args),
        "doctor" => doctor(),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(fail(USAGE)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ccmp: {e}");
            ExitCode::FAILURE
        }
    }
}
