//! What ccmp reads from a project: its Cargo workspace (through `cargo metadata`), a crate's own deviations
//! (`[package.metadata.ccmp]`), and the rows it declares (`.ci/ccid.toml`).

use crate::{fail, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `[package.metadata.ccmp]` of a crate: only what deviates from its row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct Settings {
    /// A lower glibc baseline than the row's (zigbuild rows of *-linux-gnu).
    pub glibc: Option<String>,
    /// Another minimum macOS than the row's (apple rows).
    pub min_macos: Option<String>,
    /// Environment of the build per target triple (a value baked in with `option_env!`, for example).
    #[serde(default)]
    pub env: BTreeMap<String, BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct MetaTarget {
    name: String,
    kind: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct MetaPackage {
    name: String,
    id: String,
    targets: Vec<MetaTarget>,
    #[serde(default)]
    metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct Metadata {
    packages: Vec<MetaPackage>,
    workspace_root: PathBuf,
    target_directory: PathBuf,
    #[serde(default)]
    workspace_default_members: Option<Vec<String>>,
    workspace_members: Vec<String>,
}

/// A Cargo workspace as ccmp needs it.
#[derive(Debug, Clone)]
pub struct Workspace {
    meta: Metadata,
}

/// What one build produces and with which crate settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// `-p` arguments (empty: the workspace's default members).
    pub packages: Vec<String>,
    /// The binaries a non-test build leaves.
    pub bins: Vec<String>,
    pub settings: Settings,
}

impl Workspace {
    /// `cargo metadata --no-deps` of the workspace that holds `manifest`.
    pub fn load(cargo: &Path, manifest: &Path) -> Result<Workspace> {
        let out = Command::new(cargo)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--manifest-path",
            ])
            .arg(manifest)
            .output()
            .map_err(|e| fail(format!("cannot run {} metadata: {e}", cargo.display())))?;
        if !out.status.success() {
            return Err(fail(format!(
                "cargo metadata failed for {}: {}",
                manifest.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Workspace::parse(&out.stdout)
    }

    pub fn parse(json: &[u8]) -> Result<Workspace> {
        let meta: Metadata =
            serde_json::from_slice(json).map_err(|e| fail(format!("cargo metadata: {e}")))?;
        Ok(Workspace { meta })
    }

    pub fn root(&self) -> &Path {
        &self.meta.workspace_root
    }

    pub fn target_directory(&self) -> &Path {
        &self.meta.target_directory
    }

    /// The packages a build selects (by name), their binaries, and their merged settings.
    pub fn select(&self, packages: &[String], bins: &[String]) -> Result<Selection> {
        let members: Vec<&MetaPackage> = if packages.is_empty() {
            let ids = self
                .meta
                .workspace_default_members
                .as_ref()
                .unwrap_or(&self.meta.workspace_members);
            self.meta
                .packages
                .iter()
                .filter(|p| ids.contains(&p.id))
                .collect()
        } else {
            packages
                .iter()
                .map(|name| {
                    self.meta
                        .packages
                        .iter()
                        .find(|p| &p.name == name)
                        .ok_or_else(|| {
                            fail(format!("package `{name}` is not a member of the workspace"))
                        })
                })
                .collect::<Result<_>>()?
        };
        if members.is_empty() {
            return Err(fail("the workspace selects no package"));
        }
        let all_bins: Vec<String> = members
            .iter()
            .flat_map(|p| p.targets.iter())
            .filter(|t| t.kind.iter().any(|k| k == "bin"))
            .map(|t| t.name.clone())
            .collect();
        let bins = if bins.is_empty() {
            all_bins
        } else {
            for b in bins {
                if !all_bins.contains(b) {
                    return Err(fail(format!(
                        "`{b}` is no binary of the selected packages ({})",
                        all_bins.join(", ")
                    )));
                }
            }
            bins.to_vec()
        };
        let mut settings: Option<(String, Settings)> = None;
        for p in &members {
            let s = match p.metadata.as_ref().and_then(|m| m.get("ccmp")) {
                Some(v) => serde_json::from_value::<Settings>(v.clone())
                    .map_err(|e| fail(format!("{}: [package.metadata.ccmp]: {e}", p.name)))?,
                None => continue,
            };
            match &settings {
                Some((other, prev)) if *prev != s => {
                    return Err(fail(format!(
                        "[package.metadata.ccmp] of `{}` and `{other}` differ; build them separately (-p)",
                        p.name
                    )))
                }
                Some(_) => {}
                None => settings = Some((p.name.clone(), s)),
            }
        }
        Ok(Selection {
            packages: packages.to_vec(),
            bins,
            settings: settings.map(|(_, s)| s).unwrap_or_default(),
        })
    }
}

/// The row ids a repository declares in `.ci/ccid.toml`: `[release] supported` (or the legacy `platforms`) of the
/// single form, or of every `[release.<product>]`, each id once, in order of appearance.
pub fn declared_rows(ccid_toml: &str) -> Result<Vec<String>> {
    let v: toml::Value =
        toml::from_str(ccid_toml).map_err(|e| fail(format!(".ci/ccid.toml: {e}")))?;
    let Some(release) = v.get("release").and_then(|r| r.as_table()) else {
        return Ok(Vec::new());
    };
    let tables: Vec<&toml::value::Table> = if release.contains_key("kind") {
        vec![release]
    } else {
        release.values().filter_map(|p| p.as_table()).collect()
    };
    let mut ids: Vec<String> = Vec::new();
    for t in tables {
        for key in ["supported", "platforms"] {
            if let Some(list) = t.get(key).and_then(|l| l.as_array()) {
                for id in list {
                    let id = id.as_str().ok_or_else(|| {
                        fail(format!(".ci/ccid.toml: a `{key}` entry is not a string"))
                    })?;
                    if !ids.iter().any(|i| i == id) {
                        ids.push(id.to_owned());
                    }
                }
            }
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: &str = r#"{
      "packages": [
        {"name": "app", "id": "path+file:///w/app#0.1.0", "targets": [{"name": "app", "kind": ["bin"]}, {"name": "app", "kind": ["lib"]}],
         "metadata": null},
        {"name": "lambda", "id": "path+file:///w/lambda#0.1.0", "targets": [{"name": "bootstrap", "kind": ["bin"]}],
         "metadata": {"ccmp": {"glibc": "2.34"}}},
        {"name": "tool", "id": "path+file:///w/tool#0.1.0", "targets": [{"name": "tool", "kind": ["bin"]}, {"name": "helper", "kind": ["bin"]}],
         "metadata": {"ccmp": {"env": {"aarch64-apple-darwin": {"VARIANT": "arm64"}}}}}
      ],
      "workspace_members": ["path+file:///w/app#0.1.0", "path+file:///w/lambda#0.1.0", "path+file:///w/tool#0.1.0"],
      "workspace_default_members": ["path+file:///w/app#0.1.0"],
      "workspace_root": "/w", "target_directory": "/w/target", "version": 1
    }"#;

    fn ws() -> Workspace {
        Workspace::parse(META.as_bytes()).unwrap()
    }

    #[test]
    fn the_default_members_and_their_binaries() {
        let s = ws().select(&[], &[]).unwrap();
        assert_eq!(s.bins, ["app"]);
        assert_eq!(s.settings, Settings::default());
        assert_eq!(ws().target_directory(), Path::new("/w/target"));
    }

    #[test]
    fn a_package_brings_its_settings() {
        let s = ws().select(&["lambda".into()], &[]).unwrap();
        assert_eq!(s.bins, ["bootstrap"]);
        assert_eq!(s.settings.glibc.as_deref(), Some("2.34"));
        let t = ws().select(&["tool".into()], &["helper".into()]).unwrap();
        assert_eq!(t.bins, ["helper"]);
        assert_eq!(t.settings.env["aarch64-apple-darwin"]["VARIANT"], "arm64");
    }

    #[test]
    fn conflicts_and_unknowns_are_refused() {
        assert!(ws()
            .select(&["lambda".into(), "tool".into()], &[])
            .unwrap_err()
            .to_string()
            .contains("differ"));
        assert!(ws().select(&["nope".into()], &[]).is_err());
        assert!(ws().select(&["app".into()], &["tool".into()]).is_err());
        let bad = META.replace(r#"{"glibc": "2.34"}"#, r#"{"glib": "2.34"}"#);
        assert!(Workspace::parse(bad.as_bytes())
            .unwrap()
            .select(&["lambda".into()], &[])
            .is_err());
    }

    #[test]
    fn rows_of_the_single_and_the_product_form() {
        let single = "[release]\nkind = \"binary\"\nsupported = [\"linux-x64\", \"macos-arm64\"]\n";
        assert_eq!(declared_rows(single).unwrap(), ["linux-x64", "macos-arm64"]);
        let products = "[release.cli]\nkind = \"binary\"\nsupported = [\"linux-x64\", \"windows-x64\"]\n\
                        [release.tui]\nkind = \"binary\"\nplatforms = [\"linux-x86_64\", \"linux-x64\"]\n";
        assert_eq!(
            declared_rows(products).unwrap(),
            ["linux-x64", "windows-x64", "linux-x86_64"]
        );
        assert!(declared_rows("[checks.a]\nkind = \"commands\"\n")
            .unwrap()
            .is_empty());
    }
}
