use serde::Deserialize;

use archon_types::{Dependency, PackageMeta, PackageSource, Version};

use crate::AurError;

/// Wire format of one result object from the AUR RPC v5.
/// Field names follow the RPC's PascalCase JSON.
///
/// Note: `search` results carry only a subset of fields (no dependency
/// arrays), which is why everything list-like defaults to empty — full
/// metadata always comes from a follow-up `info` call.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct AurPackage {
    pub name: String,
    pub version: String,
    /// Base package for split packages; `makepkg` builds the base, and the
    /// clone URL is derived from it, not from `name`.
    pub package_base: String,
    pub description: Option<String>,
    #[serde(default)]
    pub depends: Vec<String>,
    #[serde(default)]
    pub make_depends: Vec<String>,
    #[serde(default)]
    pub check_depends: Vec<String>,
    #[serde(default)]
    pub conflicts: Vec<String>,
    #[serde(default)]
    pub provides: Vec<String>,
    /// Unix timestamp; surfaced in install plans so the user can spot
    /// abandoned packages.
    pub out_of_date: Option<i64>,
    /// All-time user vote count; present on search results.
    #[serde(default)]
    pub num_votes: u64,
    /// The AUR's recency-weighted vote metric — its own proxy for "what
    /// users currently actually install", which is exactly the signal
    /// `archon search` ranks by.
    #[serde(default)]
    pub popularity: f64,
    /// Absent when nobody maintains the recipe any more.
    pub maintainer: Option<String>,
    #[serde(rename = "URL")]
    pub url: Option<String>,
    /// Unix time of the last change to the recipe.
    #[serde(default)]
    pub last_modified: i64,
    #[serde(default)]
    pub license: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct RpcResponse {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub results: Vec<AurPackage>,
    pub error: Option<String>,
}

impl AurPackage {
    /// Convert wire format to archon's unified metadata.
    /// Fails only on malformed version/dependency strings, which the AUR
    /// does occasionally serve — the error must name the offending package.
    pub fn into_meta(self) -> Result<PackageMeta, AurError> {
        let bad = |detail: String| AurError::BadMetadata {
            name: self.name.clone(),
            detail,
        };
        let parse_deps = |list: &[String]| -> Result<Vec<Dependency>, AurError> {
            list.iter()
                .map(|s| s.split(": ").next().unwrap_or(s).trim())
                .filter(|s| !s.is_empty())
                .map(|s| Dependency::parse(s).map_err(|e| bad(format!("dependency {s:?}: {e}"))))
                .collect()
        };
        let mut build_dependencies = parse_deps(&self.make_depends)?;
        for dependency in parse_deps(&self.check_depends)? {
            if !build_dependencies.contains(&dependency) {
                build_dependencies.push(dependency);
            }
        }
        Ok(PackageMeta {
            package_base: Some(self.package_base.clone()),
            version: Version::parse(&self.version)
                .map_err(|e| bad(format!("version {:?}: {e}", self.version)))?,
            depends: parse_deps(&self.depends)?,
            make_depends: build_dependencies,
            conflicts: parse_deps(&self.conflicts)?,
            provides: parse_deps(&self.provides)?,
            name: self.name,
            description: self.description,
            source: PackageSource::Aur,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checkdepends_are_required_for_default_makepkg_checks() {
        let pkg: AurPackage = serde_json::from_str(
            r#"{
            "Name":"scanner", "Version":"1-1", "PackageBase":"scanner",
            "MakeDepends":["cmake"], "CheckDepends":["pytest>=8", "cmake"]
        }"#,
        )
        .unwrap();
        let meta = pkg.into_meta().unwrap();
        assert_eq!(
            meta.make_depends
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["cmake", "pytest>=8"]
        );
    }

    #[test]
    fn split_package_metadata_preserves_its_build_base() {
        let pkg: AurPackage = serde_json::from_str(
            r#"{
            "Name":"suite-cli", "Version":"1-1", "PackageBase":"suite"
        }"#,
        )
        .unwrap();
        let metadata = serde_json::to_value(pkg.into_meta().unwrap()).unwrap();
        assert_eq!(
            metadata
                .get("package_base")
                .and_then(|value| value.as_str()),
            Some("suite")
        );
    }

    #[test]
    fn deserializes_rpc_json_and_converts() {
        let json = r#"{
            "Name": "paru",
            "Version": "2.0.4-1",
            "PackageBase": "paru",
            "Description": "AUR helper",
            "Depends": ["git", "pacman>=6.1"],
            "MakeDepends": ["cargo"],
            "OutOfDate": null
        }"#;
        let pkg: AurPackage = serde_json::from_str(json).unwrap();
        let meta = pkg.into_meta().unwrap();
        assert_eq!(meta.name, "paru");
        assert!(meta.is_aur());
        assert_eq!(meta.depends[1].to_string(), "pacman>=6.1");
        assert_eq!(meta.make_depends[0].name, "cargo");
        assert!(meta.provides.is_empty());
    }

    #[test]
    fn bad_version_error_names_the_package() {
        let pkg = AurPackage {
            name: "broken".into(),
            version: ":".into(),
            package_base: "broken".into(),
            description: None,
            depends: vec![],
            make_depends: vec![],
            check_depends: vec![],
            conflicts: vec![],
            provides: vec![],
            out_of_date: None,
            num_votes: 0,
            popularity: 0.0,
            maintainer: None,
            url: None,
            last_modified: 0,
            license: vec![],
            keywords: vec![],
        };
        let err = pkg.into_meta().unwrap_err();
        assert!(err.to_string().contains("broken"), "got: {err}");
    }
}
