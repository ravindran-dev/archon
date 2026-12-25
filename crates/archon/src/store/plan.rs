//! What an install or a removal would do, before anything is changed.
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use archon_aur::AurClient;
use archon_repo::OfficialRepos;
use archon_resolver::{PlannedPackage, ResolveError, Resolver};
use archon_types::{PackageProvider, PackageSource};
use serde::Serialize;

use super::system::{self, Installed};
use crate::commands::install;

/// Removing one of these can leave a computer that does not start or has no desktop.
const PROTECTED: [&str; 18] = [
    "base",
    "bash",
    "glibc",
    "systemd",
    "pacman",
    "linux",
    "linux-lts",
    "linux-zen",
    "linux-firmware",
    "sudo",
    "polkit",
    "grub",
    "mkinitcpio",
    "networkmanager",
    "dmon-core",
    "dmon-shell",
    "dmon-desktop",
    "swayfx",
];

#[derive(Debug, Serialize)]
pub struct Item {
    pub name: String,
    pub version: String,
    /// Set when an older version is on the computer.
    pub from: Option<String>,
    pub source: &'static str,
    pub repo: Option<String>,
    pub requested: bool,
    pub required_by: Vec<String>,
    pub installed: bool,
    pub download: u64,
    pub installed_size: u64,
}

#[derive(Debug, Serialize)]
pub struct Conflict {
    pub package: String,
    pub with: String,
}

#[derive(Debug, Serialize)]
pub struct InstallPlan {
    pub packages: Vec<String>,
    pub items: Vec<Item>,
    pub total: usize,
    pub already: usize,
    pub official: usize,
    pub aur: usize,
    pub download: u64,
    pub installed_size: u64,
    pub conflicts: Vec<Conflict>,
    /// What is missing before an AUR package can be built: "helper", "bubblewrap".
    pub setup: Vec<&'static str>,
    /// Since the package lists were last refreshed. Mirrors drop old files, so
    /// downloads from an old list fail.
    pub lists_age_days: Option<u64>,
}

impl InstallPlan {
    /// The packages that change; the worker confirms these and no others.
    pub fn changes(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|i| !i.installed)
            .map(|i| i.name.clone())
            .collect()
    }
}

fn conflicts(
    planned: &[&PlannedPackage],
    installed: &BTreeMap<String, Installed>,
) -> Vec<Conflict> {
    let mut found = Vec::new();
    for package in planned {
        let own = &package.meta;
        for old in installed.values().filter(|old| old.name != own.name) {
            let theirs = || {
                old.conflicts
                    .iter()
                    .filter_map(|c| archon_types::Dependency::parse(c).ok())
                    .any(|c| own.satisfies(&c).unwrap_or(false))
            };
            if own.conflicts.iter().any(|c| old.satisfies(c)) || theirs() {
                found.push(Conflict {
                    package: own.name.clone(),
                    with: old.name.clone(),
                });
            }
        }
    }
    found
}

pub fn install(
    packages: &[String],
    official: &OfficialRepos,
    installed: &BTreeMap<String, Installed>,
) -> Result<InstallPlan> {
    ensure!(!packages.is_empty(), "nothing was chosen");
    install::validate_package_names(packages)?;
    let mut aur = AurClient::new(install::aur_url())?;
    aur.set_resolution_deadline(Some(Instant::now() + Duration::from_secs(60)));
    let names: HashSet<String> = installed.keys().cloned().collect();
    let providers: Vec<&dyn PackageProvider> = vec![official, &aur];
    let plan = Resolver::new(providers)
        .prefer_installed(&names)
        .resolve(packages)
        .map_err(|error| match error {
            ResolveError::NotFound { name, required_by }
                if required_by == archon_resolver::TARGET =>
            {
                anyhow::anyhow!("{name} is in no repository")
            }
            ResolveError::NotFound { name, required_by } => {
                anyhow::anyhow!("{required_by} needs {name}, which is in no repository")
            }
            other => other.into(),
        })?;

    let current = |p: &PlannedPackage| {
        installed
            .get(&p.meta.name)
            .is_some_and(|i| !system::newer(&p.meta.version.to_string(), &i.version))
    };
    let all: Vec<&PlannedPackage> = plan.official.iter().chain(&plan.aur).collect();
    let changing: Vec<&PlannedPackage> = all.iter().copied().filter(|p| !current(p)).collect();
    let wanted: Vec<&str> = changing
        .iter()
        .filter(|p| !p.meta.is_aur())
        .map(|p| p.meta.name.as_str())
        .collect();
    let sizes = sizes(&wanted);
    let items: Vec<Item> = all
        .iter()
        .map(|p| {
            let (download, installed_size) = sizes.get(&p.meta.name).copied().unwrap_or_default();
            Item {
                name: p.meta.name.clone(),
                version: p.meta.version.to_string(),
                from: installed
                    .get(&p.meta.name)
                    .filter(|_| !current(p))
                    .map(|i| i.version.clone()),
                source: if p.meta.is_aur() { "aur" } else { "official" },
                repo: match &p.meta.source {
                    PackageSource::Official { repo } => Some(repo.clone()),
                    _ => None,
                },
                requested: packages.contains(&p.meta.name),
                required_by: p.required_by.clone(),
                installed: current(p),
                download,
                installed_size,
            }
        })
        .collect();
    let builds = changing.iter().any(|p| p.meta.is_aur());
    let mut setup = Vec::new();
    if builds && !archon_sandbox::SandboxRunner::bwrap_available() {
        setup.push("bubblewrap");
    }
    if builds && !helper_ready() {
        setup.push("helper");
    }
    Ok(InstallPlan {
        packages: packages.to_vec(),
        total: items.len(),
        already: items.iter().filter(|i| i.installed).count(),
        official: items
            .iter()
            .filter(|i| !i.installed && i.source == "official")
            .count(),
        aur: items
            .iter()
            .filter(|i| !i.installed && i.source == "aur")
            .count(),
        download: items.iter().map(|i| i.download).sum(),
        installed_size: items.iter().map(|i| i.installed_size).sum(),
        conflicts: conflicts(&changing, installed),
        setup,
        lists_age_days: lists_age_days(),
        items,
    })
}

fn lists_age_days() -> Option<u64> {
    let lists = std::fs::read_dir(install::sync_dir()).ok()?.flatten();
    let lists = lists.filter(|e| e.path().extension().is_some_and(|x| x == "db"));
    // pacman keeps the server's time, so an unchanged repository looks old: the newest one counts
    let newest = lists
        .filter_map(|e| e.metadata().ok()?.modified().ok())
        .max()?;
    Some(newest.elapsed().ok()?.as_secs() / 86400)
}

/// The root-owned helper is there and accepts the desktop's password window.
pub fn helper_ready() -> bool {
    let output = std::process::Command::new(crate::handoff::helper())
        .arg("--pkexec-support")
        .output();
    output.is_ok_and(|o| {
        o.status.success() && o.stdout == format!("{}\n", crate::handoff::PKEXEC_SUPPORT).as_bytes()
    })
}

/// Download and installed bytes. Only for show: an empty answer hides the sizes.
fn sizes(names: &[&str]) -> BTreeMap<String, (u64, u64)> {
    if names.is_empty() {
        return BTreeMap::new();
    }
    let mut arguments = vec!["-Si", "--"];
    arguments.extend(names);
    let text = system::query("pacman", &arguments, Duration::from_secs(20)).unwrap_or_default();
    let size = |r: &BTreeMap<String, String>, key: &str| r.get(key).map_or(0, |v| system::bytes(v));
    system::records(&text)
        .iter()
        .rev() // the first repository wins when two offer the same name
        .filter_map(|r| {
            Some((
                r.get("Name")?.clone(),
                (size(r, "Download Size"), size(r, "Installed Size")),
            ))
        })
        .collect()
}

#[derive(Debug, Serialize)]
pub struct RemovalPlan {
    pub packages: Vec<String>,
    pub removes: Vec<Removed>,
    pub frees: u64,
    /// Why it cannot be removed, in words.
    pub blocked: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Removed {
    pub name: String,
    pub version: String,
    pub size: u64,
    /// Not chosen, but nothing else needs it any more.
    pub unused: bool,
}

pub fn remove(packages: &[String], installed: &BTreeMap<String, Installed>) -> Result<RemovalPlan> {
    ensure!(!packages.is_empty(), "nothing was chosen");
    install::validate_package_names(packages)?;
    for name in packages {
        installed
            .get(name)
            .with_context(|| format!("{name} is not installed"))?;
    }
    let mut arguments = vec!["-Rs", "--print", "--print-format", "%n", "--"];
    arguments.extend(packages.iter().map(String::as_str));
    let (names, mut blocked) = match system::query("pacman", &arguments, Duration::from_secs(20)) {
        Ok(text) => (
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect(),
            None,
        ),
        Err(error) => (packages.to_vec(), Some(needed_by(&error.to_string()))),
    };
    if let Some(name) = names.iter().find(|n| PROTECTED.contains(&n.as_str())) {
        blocked = Some(format!(
            "{name} is part of the system and cannot be removed here."
        ));
    }
    let removes: Vec<Removed> = names
        .iter()
        .filter_map(|n| installed.get(n))
        .map(|i| Removed {
            name: i.name.clone(),
            version: i.version.clone(),
            size: i.size,
            unused: !packages.contains(&i.name),
        })
        .collect();
    Ok(RemovalPlan {
        packages: packages.to_vec(),
        frees: removes.iter().map(|r| r.size).sum(),
        removes,
        blocked,
    })
}

/// `:: removing gtk3 breaks dependency 'gtk3' required by firefox`
fn needed_by(error: &str) -> String {
    let mut needs: Vec<_> = error
        .lines()
        .filter_map(|l| Some(l.split_once(" required by ")?.1.trim()))
        .collect();
    needs.sort_unstable();
    needs.dedup();
    match needs.len() {
        0 => error.trim().to_string(),
        1..=4 => format!("It is needed by {}.", needs.join(", ")),
        n => format!(
            "It is needed by {} and {} more.",
            needs[..3].join(", "),
            n - 3
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_who_needs_a_package() {
        let text = "error: failed to prepare transaction (could not satisfy dependencies)\n:: removing gtk3 breaks dependency 'gtk3' required by firefox\n:: removing gtk3 breaks dependency 'gtk3>=3' required by firefox\n";
        assert_eq!(needed_by(text), "It is needed by firefox.");
        assert_eq!(needed_by("error: x"), "error: x");
    }
}
