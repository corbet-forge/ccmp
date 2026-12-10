//! The tools file: where this host keeps the tools of each driver.
//!
//! ccmp holds no tool path of its own. The deployment that installs ccmp writes one JSON file and names it in
//! `CCMP_TOOLS`; a driver whose tools are not in it is not provisioned on this host and refuses to build.
//!
//! ```json
//! { "schema": 1,
//!   "drivers": {
//!     "zigbuild": { "zig": "/…/bin/zig", "cargo-zigbuild": "/…/bin/cargo-zigbuild" },
//!     "apple":    { "sdk": "/…/MacOSX.sdk", "sdk-version": "14.4", "rcodesign": "/…/bin/rcodesign" },
//!     "llvm-mingw": { "root": "/…/llvm-mingw" },
//!     "pkgscross": { "x86_64-unknown-freebsd": "/…/x86_64-unknown-freebsd-clang-wrapper" },
//!     "ndk": { "home": "/…/ndk/<version>", "cargo-ndk": "/…/bin/cargo-ndk" },
//!     "xwin": { "sdk": "/…/xwin-splat", "llvm": "/…/llvm-bin" } } }
//! ```

use crate::table::Driver;
use crate::{fail, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The variable that names the tools file.
pub const ENV: &str = "CCMP_TOOLS";

/// What one driver needs from the tools file: (section, key, is a path).
pub fn needs(driver: Driver) -> &'static [(&'static str, &'static str, bool)] {
    match driver {
        Driver::Cargo => &[],
        Driver::Zigbuild => &[
            ("zigbuild", "zig", true),
            ("zigbuild", "cargo-zigbuild", true),
        ],
        Driver::Apple => &[
            ("zigbuild", "zig", true),
            ("zigbuild", "cargo-zigbuild", true),
            ("apple", "sdk", true),
            ("apple", "sdk-version", false),
            ("apple", "rcodesign", true),
        ],
        Driver::LlvmMingw => &[("llvm-mingw", "root", true)],
        Driver::Pkgscross => &[("pkgscross", "x86_64-unknown-freebsd", true)],
        Driver::Ndk => &[("ndk", "home", true), ("ndk", "cargo-ndk", true)],
        Driver::Xwin => &[("xwin", "sdk", true), ("xwin", "llvm", true)],
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    schema: u32,
    #[serde(default)]
    drivers: BTreeMap<String, BTreeMap<String, String>>,
    /// Where the file was read from (for messages).
    #[serde(skip)]
    origin: String,
}

impl Tools {
    /// The tools of this host: the file `CCMP_TOOLS` names, else an empty set (only the `cargo` driver works).
    pub fn from_env() -> Result<Tools> {
        match std::env::var_os(ENV) {
            Some(path) if !path.is_empty() => Tools::read(Path::new(&path)),
            _ => Ok(Tools {
                schema: 1,
                drivers: BTreeMap::new(),
                origin: format!("{ENV} (not set)"),
            }),
        }
    }

    pub fn read(path: &Path) -> Result<Tools> {
        let text =
            std::fs::read_to_string(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
        let mut tools =
            Tools::parse(&text).map_err(|e| fail(format!("{}: {e}", path.display())))?;
        tools.origin = path.display().to_string();
        Ok(tools)
    }

    pub fn parse(text: &str) -> Result<Tools> {
        let tools: Tools = serde_json::from_str(text).map_err(|e| fail(e.to_string()))?;
        if tools.schema != 1 {
            return Err(fail(format!("schema {} is not 1", tools.schema)));
        }
        let known: Vec<&str> = Driver::ALL.iter().map(|d| d.name()).collect();
        if let Some(name) = tools.drivers.keys().find(|k| !known.contains(&k.as_str())) {
            return Err(fail(format!(
                "`{name}` is no driver (drivers: {})",
                known.join(", ")
            )));
        }
        Ok(tools)
    }

    /// A value of the file, or why the driver is not provisioned here.
    pub fn value(&self, section: &str, key: &str) -> Result<&str> {
        self.drivers
            .get(section)
            .and_then(|s| s.get(key))
            .map(String::as_str)
            .ok_or_else(|| {
                fail(format!(
                    "{section}.{key} is not in the tools file {}: the driver is not provisioned on this host",
                    self.origin
                ))
            })
    }

    /// A path of the file; it must exist.
    pub fn path(&self, section: &str, key: &str) -> Result<PathBuf> {
        let p = PathBuf::from(self.value(section, key)?);
        if !p.exists() {
            return Err(fail(format!(
                "{section}.{key} = {} (tools file {}) does not exist",
                p.display(),
                self.origin
            )));
        }
        Ok(p)
    }

    /// Whether every tool of the driver is present; the first missing one otherwise.
    pub fn check(&self, driver: Driver) -> Result<()> {
        for (section, key, is_path) in needs(driver) {
            if *is_path {
                self.path(section, key)?;
            } else {
                self.value(section, key)?;
            }
        }
        Ok(())
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_driver_without_tools_is_not_provisioned() {
        let t =
            Tools::parse(r#"{"schema": 1, "drivers": {"zigbuild": {"zig": "/bin/sh"}}}"#).unwrap();
        assert!(t.check(Driver::Cargo).is_ok());
        let e = t.check(Driver::Zigbuild).unwrap_err().to_string();
        assert!(e.contains("zigbuild.cargo-zigbuild"), "{e}");
        assert!(t.check(Driver::Apple).is_err());
    }

    #[test]
    fn a_path_must_exist() {
        let t = Tools::parse(
            r#"{"schema": 1, "drivers": {"xwin": {"sdk": "/nonexistent/xwin", "llvm": "/"}}}"#,
        )
        .unwrap();
        assert!(t
            .check(Driver::Xwin)
            .unwrap_err()
            .to_string()
            .contains("does not exist"));
    }

    #[test]
    fn the_file_is_strict() {
        assert!(Tools::parse(r#"{"schema": 2}"#).is_err());
        assert!(Tools::parse(r#"{"schema": 1, "drivers": {"gcc": {}}}"#).is_err());
        assert!(Tools::parse(r#"{"schema": 1, "extra": 1}"#).is_err());
    }
}
