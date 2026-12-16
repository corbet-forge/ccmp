# ccmp

<!-- ccid:security:begin (rendered by ccid render; do not edit by hand) -->
**Security and dependencies:** watched by Renovate (with OSV vulnerability alerts); an update is merged only when its tests pass. See the [security policy](SECURITY.md).
<!-- ccid:security:end -->

One target table and one tool for compiling and cross-compiling Rust projects.

Every target a project is built for is a row of [`targets.toml`](targets.toml): its Rust triple, the driver that
builds it, and its test class (whether what was built is executed, and by which executor role). Every row is built
on a Linux x86_64 host. A project declares only the ids of the rows it supports; it carries no build script of its
own.

```text
ccmp build --row macos-arm64            # build the workspace in the current directory for one row
ccmp build --row windows-x64 --tests    # its test bundle, for the executor of the row
ccmp test --bundle tests-windows-x64.tar.gz   # on that executor: run the bundle, write the report
ccmp env --row macos-x64                # the variables a plain `cargo check --target` needs
ccmp rows [--project DIR]               # the table, or the rows a repository declares, as JSON
ccmp doctor                             # which drivers this host provides
```

ccmp builds ONE project for ONE row. Deciding which rows a release builds and where tests run belongs to the
caller (a CI planner), which links this crate for the table and calls the build per row.

## The table

| Key | Meaning |
|---|---|
| `[class.<name>]` | a test class: `tested` (a run makes a row "tested"), `executes` (it runs something on the executor) |
| `[row.<id>]` | `<os>-<arch>[-<abi>]`, lowercase |
| `triple` | the Rust target triple (unique) |
| `driver` | `cargo`, `zigbuild`, `apple`, `llvm-mingw`, `pkgscross`, `ndk`, `xwin` |
| `test` | a class name |
| `executor` | the role that executes the row (required exactly when the class executes) |
| `aliases` | older spellings of the id, accepted while they are in use |
| `glibc` | zigbuild rows of `*-linux-gnu`: the glibc baseline |
| `min-macos` | apple rows: the minimum macOS of every Mach-O slice |
| `api` | ndk rows: the Android platform level |

A further test class is one more `[class.<name>]` entry and the rows that name it; nothing in the code changes.

## Drivers

| Driver | Rows | What it does |
|---|---|---|
| `cargo` | WebAssembly | `cargo build --target` |
| `zigbuild` | Linux (gnu, musl) | `cargo zigbuild`, the glibc baseline in the target (`<triple>.<glibc>`); checks the ELF machine |
| `apple` | macOS | `cargo zigbuild` against a macOS SDK through an argument shim (export lists, the minimum macOS in the zig triple, header padding for the signature), a content-derived LC_UUID, an ad-hoc signature; checks architecture and minimum macOS of the slice |
| `llvm-mingw` | Windows (gnullvm) | plain cargo with the llvm-mingw clang, lld and mingw-w64 runtime (its programs last on PATH); checks the PE machine and refuses an import of a mingw runtime DLL |
| `pkgscross` | FreeBSD | plain cargo with a nixpkgs cross compiler; the program interpreter set to the target's loader (`/libexec/ld-elf.so.1`); checks machine, OSABI and interpreter |
| `ndk` | Android | `cargo ndk` with the Android NDK at the row's `api` level, run in the workspace directory; checks the ELF machine and the Android loader (`/system/bin/linker64`) |
| `xwin` | Windows (MSVC, exception rows) | plain cargo with clang-cl, lld-link and llvm-lib against a splat of the Microsoft CRT and Windows SDK (the layout `xwin splat` writes), read only; nothing is downloaded at build time. Checks the PE machine and names an import of the Visual C++ runtime |

The C compiler, C++ compiler, archiver and linker are always set per target (`CC_<triple>`, ...): a generic `CC` of
the host never reaches a foreign target.

## A crate's deviations

A crate that needs something other than its row's defaults says so in its own manifest:

```toml
[package.metadata.ccmp]
glibc = "2.34"                                   # a lower glibc baseline
min-macos = "12.0"                               # another minimum macOS
env.aarch64-apple-darwin = { VARIANT = "arm64" } # build environment per target triple
```

## The tools file

ccmp contains no tool path. The deployment that installs it writes one JSON file and names it in `CCMP_TOOLS`:

```json
{ "schema": 1,
  "drivers": {
    "zigbuild": { "zig": "/…/bin/zig", "cargo-zigbuild": "/…/bin/cargo-zigbuild" },
    "apple": { "sdk": "/…/MacOSX.sdk", "sdk-version": "14.4", "rcodesign": "/…/bin/rcodesign" },
    "llvm-mingw": { "root": "/…/llvm-mingw" },
    "pkgscross": { "x86_64-unknown-freebsd": "/…/x86_64-unknown-freebsd-clang-wrapper" },
    "ndk": { "home": "/…/ndk/<version>", "cargo-ndk": "/…/bin/cargo-ndk" },
    "xwin": { "sdk": "/…/xwin-splat", "llvm": "/…/bin (clang-cl, lld-link, llvm-lib)" } } }
```

A driver whose tools are missing refuses to build and says which one is missing; `ccmp doctor` lists them.

## Output

`ccmp build` writes into `--out` (default `<target-dir>/ccmp/<row>`):

| File | Content |
|---|---|
| `<bin>-<row>[.exe]` | each binary of the selected packages |
| `tests-<row>.tar.gz` | with `--tests`: the test bundle (below) |
| `ccmp-<row>.json` | row, triple, driver, class, profile, every tool's version, sha256 and size and check of every file, seconds |

## Test bundles

A test executable embeds absolute paths of its build: its package directory (`CARGO_MANIFEST_DIR`, through which
tests read their fixtures) and the binaries integration tests drive (`CARGO_BIN_EXE_<name>`). So a test build runs
below one fixed root that the executor recreates:

| Below the root | Content |
|---|---|
| `src/` | the tracked files of the workspace and of each `--source PATH` (relative to the Git top), copied from the working tree |
| `target/` | the target directory of the build; on the build host it stays as the cache of the next build at the same root |

The root is `--root DIR`, by default `/var/tmp/ccmp-<workspace>-<row>`. It must be a directory of the user that is
not writable by group or others; a lock in it refuses a second ccmp on the same root, and a tree ccmp did not make is
never written over. On Windows the same path resolves on the current drive.

The bundle holds `suite.json` (row, triple, root, each test executable with the directory it runs in, each binary by
name, the sha256 of every file) and the files below `src/` and `target/`. It is deterministic: entries in name order,
owner 0, time 0, modes 0644 or 0755. A suite is refused when a name has two spellings (`src//a`, `src/./a`) or when
something lies below a file or a link, so that no file is ever written through a link.

`ccmp test --bundle FILE` runs on a host of the row's own system only. It unpacks the bundle at its root (each file
checked against `suite.json`, links made last), runs every test executable in its package directory as `cargo test`
does, and removes the tree afterwards. Of the variables `cargo test` sets, a test executable gets `CARGO_MANIFEST_DIR`
(its package directory) and `CARGO_BIN_EXE_<name>` (each binary of the bundle); the others (`CARGO_PKG_*`, ...) are
compiled into the executable and are not set at run time. `--skip FILE` names tests to leave out (one exact name per
line, `#` starts a comment), `--report FILE` writes the counts per executable, arguments after `--` go to every test
executable. The exit status is 0 only when every executable passed and at least one test ran. Doc tests are not
executables and are not part of a bundle.

`ccmp test` starts native executables only. The two WebAssembly rows (`web-wasm32`, `wasi-wasm32`) are `native` in the
table: their executor role is the host that has a WebAssembly runtime. `ccmp build --tests` builds their bundle, and
`ccmp test` refuses it (`needs a WebAssembly runtime`); a caller that tests those rows runs the executables with its own
runtime.

## Tests

`cargo test` runs the unit tests. `tests/real_build.rs` builds `tests/fixtures/hello` with the real tools; it needs a
tools file: `CCMP_TOOLS=/path/tools.json cargo test --test real_build -- --ignored`.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception; see `LICENSE` and `LICENSES/`.
