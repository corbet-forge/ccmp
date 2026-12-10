//! The target table (`targets.toml`): rows, test classes, and the rules a table must satisfy.
//!
//! The table shipped with this crate is compiled in ([`Table::builtin`]), so a program that links a given
//! revision of ccmp plans with exactly that table.

use crate::{fail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// The table this revision of ccmp ships.
pub const BUILTIN: &str = include_str!("../targets.toml");

/// How a row is built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Driver {
    /// Plain `cargo build --target`: targets that need no foreign linker (WebAssembly).
    Cargo,
    /// `cargo zigbuild`: Linux targets, with a glibc baseline on `*-linux-gnu`.
    Zigbuild,
    /// `cargo zigbuild` against a macOS SDK, with the argument shim, a content-derived LC_UUID and an ad-hoc signature.
    Apple,
    /// Plain cargo with the clang, lld and mingw-w64 runtime of llvm-mingw (the `*-pc-windows-gnullvm` targets).
    LlvmMingw,
    /// Plain cargo with a nixpkgs cross compiler as C compiler and linker (FreeBSD).
    Pkgscross,
    /// `cargo ndk` with the Android NDK.
    Ndk,
    /// `cargo xwin` (the MSVC ABI; exception rows only).
    Xwin,
}

impl Driver {
    pub const ALL: [Driver; 7] = [
        Driver::Cargo,
        Driver::Zigbuild,
        Driver::Apple,
        Driver::LlvmMingw,
        Driver::Pkgscross,
        Driver::Ndk,
        Driver::Xwin,
    ];

    /// The name used in the table and in the tools file.
    pub fn name(self) -> &'static str {
        match self {
            Driver::Cargo => "cargo",
            Driver::Zigbuild => "zigbuild",
            Driver::Apple => "apple",
            Driver::LlvmMingw => "llvm-mingw",
            Driver::Pkgscross => "pkgscross",
            Driver::Ndk => "ndk",
            Driver::Xwin => "xwin",
        }
    }
}

impl fmt::Display for Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.name())
    }
}

/// A test class: what happens to a row's build after it is built.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Class {
    /// A run of this class makes the row "tested"; otherwise it stays "built".
    pub tested: bool,
    /// The class runs something on the row's executor (so the row names one).
    pub executes: bool,
}

/// One row of the table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub id: String,
    pub triple: String,
    pub driver: Driver,
    pub test: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub glibc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "min-macos")]
    pub min_macos: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<u32>,
}

impl Row {
    /// The executable suffix of the target (`.exe` on Windows, `.wasm` on WebAssembly, none elsewhere).
    pub fn exe_suffix(&self) -> &'static str {
        if self.triple.contains("-windows-") {
            ".exe"
        } else if self.triple.starts_with("wasm32-") {
            ".wasm"
        } else {
            ""
        }
    }

    /// The CPU architecture field of the triple (`x86_64`, `aarch64`, `wasm32`, ...).
    pub fn arch(&self) -> &str {
        self.triple.split('-').next().unwrap_or("")
    }

    /// The triple with `-` as `_`, the form cargo and the `cc` crate use in variable names.
    pub fn triple_underscored(&self) -> String {
        self.triple.replace('-', "_")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRow {
    triple: String,
    driver: Driver,
    test: String,
    executor: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    glibc: Option<String>,
    #[serde(rename = "min-macos")]
    min_macos: Option<String>,
    api: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTable {
    schema: u32,
    class: BTreeMap<String, Class>,
    row: BTreeMap<String, RawRow>,
}

/// The parsed and validated table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Table {
    classes: BTreeMap<String, Class>,
    rows: BTreeMap<String, Row>,
    /// alias -> id
    aliases: BTreeMap<String, String>,
}

/// `<os>-<arch>[-<abi>]`: two or three lowercase words of letters and digits, the first starting with a letter.
pub fn valid_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    (2..=3).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
        && parts[0].as_bytes()[0].is_ascii_lowercase()
}

/// An older spelling: lowercase letters, digits, `-` and `_` (`linux-x86_64`).
fn valid_alias(alias: &str) -> bool {
    alias.contains('-')
        && alias
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_word(word: &str) -> bool {
    !word.is_empty()
        && word.as_bytes()[0].is_ascii_lowercase()
        && word
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// `<major>.<minor>` in plain digits.
fn valid_version(text: &str) -> bool {
    let mut parts = text.split('.');
    let (Some(major), Some(minor), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [major, minor]
        .iter()
        .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

impl Table {
    /// The table compiled into this crate.
    pub fn builtin() -> Table {
        // The shipped table is checked by the crate's own tests; a revision whose table does not parse is never released.
        Table::parse(BUILTIN)
            .unwrap_or_else(|e| panic!("the built-in targets.toml is invalid: {e}"))
    }

    /// Parse and validate a table. Every rule is checked; the first broken one is reported.
    pub fn parse(text: &str) -> Result<Table> {
        let raw: RawTable = toml::from_str(text).map_err(|e| fail(format!("targets.toml: {e}")))?;
        if raw.schema != 1 {
            return Err(fail(format!(
                "targets.toml: schema {} is not 1",
                raw.schema
            )));
        }
        if raw.class.is_empty() {
            return Err(fail("targets.toml: no test class is declared"));
        }
        for name in raw.class.keys() {
            if !valid_word(name) {
                return Err(fail(format!(
                    "targets.toml: class name `{name}` is not a lowercase word"
                )));
            }
        }
        let mut rows = BTreeMap::new();
        let mut aliases: BTreeMap<String, String> = BTreeMap::new();
        let mut triples: BTreeMap<String, String> = BTreeMap::new();
        for (id, r) in raw.row {
            let at = format!("targets.toml: row `{id}`");
            if !valid_id(&id) {
                return Err(fail(format!(
                    "{at}: the id is not <os>-<arch>[-<abi>] in lowercase letters and digits"
                )));
            }
            if r.triple.is_empty() || r.triple.split('-').count() < 2 {
                return Err(fail(format!("{at}: `{}` is not a target triple", r.triple)));
            }
            if let Some(other) = triples.insert(r.triple.clone(), id.clone()) {
                return Err(fail(format!(
                    "{at}: triple {} is also the triple of row `{other}`",
                    r.triple
                )));
            }
            let class = raw.class.get(&r.test).ok_or_else(|| {
                fail(format!(
                    "{at}: test class `{}` is not declared in [class]",
                    r.test
                ))
            })?;
            match (&r.executor, class.executes) {
                (None, true) => {
                    return Err(fail(format!(
                        "{at}: class `{}` executes, so the row names its executor role",
                        r.test
                    )))
                }
                (Some(role), false) => {
                    return Err(fail(format!(
                        "{at}: class `{}` executes nothing, so the row names no executor (it names `{role}`)",
                        r.test
                    )))
                }
                (Some(role), true) if !valid_word(role) => {
                    return Err(fail(format!("{at}: executor role `{role}` is not a lowercase word")))
                }
                _ => {}
            }
            if let Some(glibc) = &r.glibc {
                if r.driver != Driver::Zigbuild || !r.triple.ends_with("-linux-gnu") {
                    return Err(fail(format!(
                        "{at}: glibc belongs to zigbuild rows of *-linux-gnu only"
                    )));
                }
                if !valid_version(glibc) {
                    return Err(fail(format!(
                        "{at}: glibc `{glibc}` is not <major>.<minor>"
                    )));
                }
            }
            if let Some(min) = &r.min_macos {
                if r.driver != Driver::Apple {
                    return Err(fail(format!("{at}: min-macos belongs to apple rows only")));
                }
                if !valid_version(min) {
                    return Err(fail(format!(
                        "{at}: min-macos `{min}` is not <major>.<minor>"
                    )));
                }
            }
            if r.driver == Driver::Apple && r.min_macos.is_none() {
                return Err(fail(format!("{at}: an apple row declares min-macos")));
            }
            if r.api.is_some() && r.driver != Driver::Ndk {
                return Err(fail(format!("{at}: api belongs to ndk rows only")));
            }
            if r.driver == Driver::Ndk && r.api.is_none() {
                return Err(fail(format!("{at}: an ndk row declares api")));
            }
            for alias in &r.aliases {
                if !valid_alias(alias) {
                    return Err(fail(format!(
                        "{at}: alias `{alias}` is not lowercase letters, digits, `-` and `_`"
                    )));
                }
                if let Some(other) = aliases.insert(alias.clone(), id.clone()) {
                    return Err(fail(format!(
                        "{at}: alias `{alias}` is also an alias of row `{other}`"
                    )));
                }
            }
            rows.insert(
                id.clone(),
                Row {
                    id,
                    triple: r.triple,
                    driver: r.driver,
                    test: r.test,
                    executor: r.executor,
                    aliases: r.aliases,
                    glibc: r.glibc,
                    min_macos: r.min_macos,
                    api: r.api,
                },
            );
        }
        if let Some((alias, _)) = aliases.iter().find(|(alias, _)| rows.contains_key(*alias)) {
            return Err(fail(format!(
                "targets.toml: alias `{alias}` is also a row id"
            )));
        }
        Ok(Table {
            classes: raw.class,
            rows,
            aliases,
        })
    }

    /// Every row, by id.
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.rows.values()
    }

    /// Every class, by name.
    pub fn classes(&self) -> &BTreeMap<String, Class> {
        &self.classes
    }

    /// The row of an id or of one of its aliases.
    pub fn row(&self, id_or_alias: &str) -> Result<&Row> {
        let id = self
            .aliases
            .get(id_or_alias)
            .map(String::as_str)
            .unwrap_or(id_or_alias);
        self.rows.get(id).ok_or_else(|| {
            fail(format!(
                "`{id_or_alias}` is no row of the target table (rows: {})",
                self.rows.keys().cloned().collect::<Vec<_>>().join(", ")
            ))
        })
    }

    /// The row whose triple this is.
    pub fn by_triple(&self, triple: &str) -> Option<&Row> {
        self.rows.values().find(|r| r.triple == triple)
    }

    /// The class of a row.
    pub fn class_of(&self, row: &Row) -> &Class {
        // Table::parse refuses a row whose class is not declared.
        &self.classes[&row.test]
    }

    /// Whether a row's class makes it "tested".
    pub fn tested(&self, row: &Row) -> bool {
        self.class_of(row).tested
    }

    /// The executor roles that the given rows need, in the order of first appearance, each once.
    pub fn executor_roles<'a>(
        &'a self,
        ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<String>> {
        let mut roles: Vec<String> = Vec::new();
        for id in ids {
            let row = self.row(id)?;
            if let Some(role) = &row.executor {
                if self.class_of(row).executes && !roles.contains(role) {
                    roles.push(role.clone());
                }
            }
        }
        Ok(roles)
    }

    /// The Rust standard library targets every row needs (sorted, each once).
    pub fn std_targets(&self) -> Vec<String> {
        let mut t: Vec<String> = self.rows.values().map(|r| r.triple.clone()).collect();
        t.sort();
        t.dedup();
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: &str = "schema = 1\n[class.native]\ntested = true\nexecutes = true\n[class.none]\ntested = false\nexecutes = false\n";

    fn with(rows: &str) -> Result<Table> {
        Table::parse(&format!("{MIN}{rows}"))
    }

    #[test]
    fn the_shipped_table_is_valid_and_complete() {
        let t = Table::builtin();
        let ids: Vec<&str> = t.rows().map(|r| r.id.as_str()).collect();
        for id in [
            "linux-x64",
            "linux-x64-musl",
            "linux-arm64",
            "macos-x64",
            "macos-arm64",
            "windows-x64",
            "windows-arm64",
            "windows-x64-msvc",
            "freebsd-x64",
            "android-x64",
            "android-arm64",
            "web-wasm32",
            "wasi-wasm32",
        ] {
            assert!(ids.contains(&id), "{id} missing from {ids:?}");
        }
        assert_eq!(ids.len(), 13);
        // the release catalog's ids and the older spellings both resolve
        assert_eq!(t.row("linux-x86_64").unwrap().id, "linux-x64");
        assert_eq!(t.row("linux-aarch64").unwrap().id, "linux-arm64");
        assert_eq!(t.row("macos-x86_64").unwrap().id, "macos-x64");
        assert_eq!(t.row("windows-x86_64").unwrap().id, "windows-x64");
        assert!(t.row("linux-riscv64").is_err());
    }

    #[test]
    fn tested_means_native_only_in_the_shipped_table() {
        let t = Table::builtin();
        for row in t.rows() {
            assert_eq!(t.tested(row), row.test == "native", "{}", row.id);
        }
        assert!(!t.tested(t.row("macos-arm64").unwrap()));
        assert!(t.tested(t.row("windows-x64").unwrap()));
    }

    #[test]
    fn every_row_is_built_by_a_driver_that_fits_its_triple() {
        for row in Table::builtin().rows() {
            let ok = match row.driver {
                Driver::Zigbuild => row.triple.contains("-linux-"),
                Driver::Apple => row.triple.ends_with("-apple-darwin"),
                Driver::LlvmMingw => row.triple.ends_with("-pc-windows-gnullvm"),
                Driver::Xwin => row.triple.ends_with("-pc-windows-msvc"),
                Driver::Pkgscross => row.triple.ends_with("-freebsd"),
                Driver::Ndk => row.triple.contains("-android"),
                Driver::Cargo => row.triple.starts_with("wasm32-"),
            };
            assert!(ok, "{} with driver {}", row.triple, row.driver);
        }
    }

    #[test]
    fn executor_roles_follow_the_class_not_the_os() {
        let t = Table::builtin();
        // a patch release of macos-arm64 alone needs no macOS executor
        assert!(t.executor_roles(["linux-x64", "macos-arm64"]).unwrap() == vec!["linux"]);
        assert_eq!(
            t.executor_roles([
                "linux-x64",
                "windows-x64",
                "macos-x64",
                "macos-arm64",
                "windows-arm64",
                "linux-arm64"
            ])
            .unwrap(),
            vec!["linux", "windows", "macos"]
        );
        assert!(t.executor_roles(["nope-x64"]).is_err());
    }

    #[test]
    fn std_targets_are_every_triple_once() {
        let t = Table::builtin();
        let std = t.std_targets();
        assert_eq!(std.len(), 13);
        assert!(std.contains(&"aarch64-pc-windows-gnullvm".to_owned()));
    }

    #[test]
    fn a_third_class_is_one_entry_not_a_redesign() {
        let t = with(
            "[class.smoke]\ntested = false\nexecutes = true\n\
             [row.linux-arm64]\ntriple = \"aarch64-unknown-linux-gnu\"\ndriver = \"zigbuild\"\ntest = \"smoke\"\nexecutor = \"linux\"\n",
        )
        .unwrap();
        let row = t.row("linux-arm64").unwrap();
        assert!(!t.tested(row));
        assert_eq!(t.executor_roles(["linux-arm64"]).unwrap(), vec!["linux"]);
    }

    #[test]
    fn the_rules_refuse_what_they_must() {
        let bad = [
            ("[row.Linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\n", "the id"),
            ("[row.linux]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\n", "the id"),
            ("[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"gcc\"\ntest = \"none\"\n", "unknown variant"),
            ("[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"smoke\"\n", "not declared"),
            ("[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"native\"\n", "names its executor"),
            ("[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\nexecutor = \"linux\"\n", "names no executor"),
            ("[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\ncolour = 1\n", "unknown field"),
            ("[row.linux-x64]\ntriple = \"x86_64-apple-darwin\"\ndriver = \"cargo\"\ntest = \"none\"\nglibc = \"2.39\"\n", "glibc belongs"),
            ("[row.linux-x64]\ntriple = \"x86_64-unknown-linux-gnu\"\ndriver = \"zigbuild\"\ntest = \"none\"\nglibc = \"2.39.1\"\n", "is not <major>.<minor>"),
            ("[row.macos-x64]\ntriple = \"x86_64-apple-darwin\"\ndriver = \"apple\"\ntest = \"none\"\n", "declares min-macos"),
            ("[row.linux-x64]\ntriple = \"x86_64-unknown-linux-gnu\"\ndriver = \"zigbuild\"\ntest = \"none\"\nmin-macos = \"11.0\"\n", "apple rows only"),
            ("[row.linux-x64]\ntriple = \"x86_64-unknown-linux-gnu\"\ndriver = \"zigbuild\"\ntest = \"none\"\napi = 26\n", "ndk rows only"),
            (
                "[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\n[row.linux-x65]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\n",
                "also the triple",
            ),
            (
                "[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\naliases = [\"linux-x86\"]\n[row.linux-x65]\ntriple = \"a-c\"\ndriver = \"cargo\"\ntest = \"none\"\naliases = [\"linux-x86\"]\n",
                "also an alias",
            ),
            (
                "[row.linux-x64]\ntriple = \"a-b\"\ndriver = \"cargo\"\ntest = \"none\"\naliases = [\"linux-x65\"]\n[row.linux-x65]\ntriple = \"a-c\"\ndriver = \"cargo\"\ntest = \"none\"\n",
                "also a row id",
            ),
        ];
        for (rows, why) in bad {
            let e = with(rows).expect_err(rows).to_string();
            assert!(e.contains(why), "{rows}\n=> {e}\n(expected: {why})");
        }
        assert!(Table::parse(
            "schema = 2\n[class.none]\ntested = false\nexecutes = false\n[row]\n"
        )
        .is_err());
    }

    #[test]
    fn row_helpers() {
        let t = Table::builtin();
        assert_eq!(t.row("windows-arm64").unwrap().exe_suffix(), ".exe");
        assert_eq!(t.row("linux-arm64").unwrap().exe_suffix(), "");
        assert_eq!(t.row("linux-arm64").unwrap().arch(), "aarch64");
        assert_eq!(
            t.row("macos-x64").unwrap().triple_underscored(),
            "x86_64_apple_darwin"
        );
        assert_eq!(
            t.by_triple("x86_64-unknown-freebsd").unwrap().id,
            "freebsd-x64"
        );
    }
}
