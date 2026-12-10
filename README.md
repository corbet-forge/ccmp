# ccmp

One target table and one tool for compiling and cross-compiling Rust projects.

Every target a project is built for is a row of [`targets.toml`](targets.toml): its Rust triple, the driver that
builds it, and its test class (whether what was built is executed, and by which executor role). Every row is built
on a Linux x86_64 host. A project declares only the ids of the rows it supports; it carries no build script of its
own.

```text
ccmp build --row macos-arm64            # build the workspace in the current directory for one row
ccmp build --row windows-x64 --tests    # its test executables, for the executor of the row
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

| Driver | Rows | What it does | In this version |
|---|---|---|---|
| `cargo` | WebAssembly | `cargo build --target` | yes |
| `zigbuild` | Linux (gnu, musl) | `cargo zigbuild`, the glibc baseline in the target (`<triple>.<glibc>`); checks the ELF machine | yes |
| `apple` | macOS | `cargo zigbuild` against a macOS SDK through an argument shim (export lists, the minimum macOS in the zig triple, header padding for the signature), a content-derived LC_UUID, an ad-hoc signature; checks architecture and minimum macOS of the slice | yes |
| `llvm-mingw` | Windows (gnullvm) | plain cargo with the llvm-mingw clang, lld and mingw-w64 runtime (its programs last on PATH); checks the PE machine and refuses an import of a mingw runtime DLL | yes |
| `pkgscross` | FreeBSD | plain cargo with a nixpkgs cross compiler; the program interpreter set to the target's loader (`/libexec/ld-elf.so.1`); checks machine, OSABI and interpreter | yes |
| `ndk` | Android | `cargo ndk` with the Android NDK | not yet |
| `xwin` | Windows (MSVC) | `cargo xwin` (exception rows) | not yet |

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
    "pkgscross": { "x86_64-unknown-freebsd": "/…/x86_64-unknown-freebsd-clang-wrapper" } } }
```

A driver whose tools are missing refuses to build and says which one is missing; `ccmp doctor` lists them.

## Output

`ccmp build` writes into `--out` (default `<target-dir>/ccmp/<row>`):

| File | Content |
|---|---|
| `<bin>-<row>[.exe]` | each binary of the selected packages |
| `tests-<row>/` | with `--tests`: the test executables and `suite.json` (row, source root, test names, sha256 of each) |
| `ccmp-<row>.json` | row, triple, driver, class, profile, every tool's version, sha256 and size and check of every file, seconds |

## Tests

`cargo test` runs the unit tests. `tests/real_build.rs` builds `tests/fixtures/hello` with the real tools; it needs a
tools file: `CCMP_TOOLS=/path/tools.json cargo test --test real_build -- --ignored`.

## Licence

LGPL-3.0-only WITH LGPL-3.0-linking-exception; see `LICENSE` and `LICENSES/`.
