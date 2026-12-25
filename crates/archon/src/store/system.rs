//! What is on this computer: pacman's local database and its desktop entries.
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use archon_types::{Dependency, Version};

#[derive(Clone, Debug, Default)]
pub struct Installed {
    pub name: String,
    pub version: String,
    pub description: String,
    pub size: u64,
    pub installed_at: i64,
    pub explicit: bool,
    pub conflicts: Vec<String>,
    pub provides: Vec<String>,
    pub desktop: Vec<DesktopEntry>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DesktopEntry {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub icon: String,
    pub categories: Vec<String>,
}

/// The `%FIELD%` sections of a pacman `desc` file.
fn sections(text: &str) -> HashMap<&str, Vec<&str>> {
    let mut all: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut current = None;
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() {
            current = None;
        } else if let Some(field) = line.strip_prefix('%').and_then(|l| l.strip_suffix('%')) {
            current = Some(field);
        } else if let Some(field) = current {
            all.entry(field).or_default().push(line);
        }
    }
    all
}

pub fn desktop_entry(id: &str, text: &str) -> Option<DesktopEntry> {
    let mut entry = DesktopEntry {
        id: id.into(),
        ..DesktopEntry::default()
    };
    let mut main = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            main = line == "[Desktop Entry]";
            continue;
        }
        let Some((key, value)) = line.split_once('=').filter(|_| main) else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Name" => entry.name = value.into(),
            "Comment" => entry.comment = value.into(),
            "Icon" => entry.icon = value.into(),
            "Categories" => {
                entry.categories = value
                    .split(';')
                    .filter(|c| !c.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            "NoDisplay" | "Hidden" if value == "true" => return None,
            "Type" if value != "Application" => return None,
            _ => {}
        }
    }
    (!entry.name.is_empty()).then_some(entry)
}

fn read_desktop(path: &Path) -> Option<DesktopEntry> {
    let id = path.file_name()?.to_str()?;
    desktop_entry(id, &std::fs::read_to_string(path).ok()?)
}

pub fn installed(local: &Path) -> Result<BTreeMap<String, Installed>> {
    let entries = std::fs::read_dir(local)
        .with_context(|| format!("cannot read the installed packages in {}", local.display()))?;
    let mut all = BTreeMap::new();
    for entry in entries.flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path().join("desc")) else {
            continue;
        };
        let fields = sections(&text);
        let one = |field: &str| {
            fields
                .get(field)
                .and_then(|v| v.first())
                .copied()
                .unwrap_or_default()
        };
        let many = |field: &str| -> Vec<String> {
            fields
                .get(field)
                .into_iter()
                .flatten()
                .map(|s| (*s).to_string())
                .collect()
        };
        if one("NAME").is_empty() {
            continue;
        }
        let files = std::fs::read_to_string(entry.path().join("files")).unwrap_or_default();
        let desktop = files
            .lines()
            .filter(|f| f.starts_with("usr/share/applications/") && f.ends_with(".desktop"))
            .filter_map(|f| read_desktop(&Path::new("/").join(f)))
            .collect();
        all.insert(
            one("NAME").to_string(),
            Installed {
                name: one("NAME").into(),
                version: one("VERSION").into(),
                description: one("DESC").into(),
                size: one("SIZE").parse().unwrap_or(0),
                installed_at: one("INSTALLDATE").parse().unwrap_or(0),
                // pacman writes the reason only for dependencies
                explicit: one("REASON") != "1",
                conflicts: many("CONFLICTS"),
                provides: many("PROVIDES"),
                desktop,
            },
        );
    }
    Ok(all)
}

/// Applications the user put in place without a package.
pub fn own_desktop_entries() -> Vec<DesktopEntry> {
    let Some(data) = data_home() else {
        return Vec::new();
    };
    let mut all: Vec<_> = std::fs::read_dir(data.join("applications"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "desktop"))
        .filter_map(|e| read_desktop(&e.path()))
        .collect();
    all.sort_by(|a, b| a.id.cmp(&b.id));
    all
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

pub fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(home()?.join(".local/share")))
}

pub fn newer(candidate: &str, than: &str) -> bool {
    match (Version::parse(candidate), Version::parse(than)) {
        (Ok(a), Ok(b)) => a.vercmp(&b).is_ok_and(|o| o == std::cmp::Ordering::Greater),
        _ => false,
    }
}

impl Installed {
    /// Whether this package is what `dependency` names, itself or through `provides`.
    pub fn satisfies(&self, dependency: &Dependency) -> bool {
        let itself = self.name == dependency.name
            && Version::parse(&self.version)
                .is_ok_and(|v| dependency.is_satisfied_by(&v).unwrap_or(false));
        itself
            || self
                .provides
                .iter()
                .filter_map(|p| Dependency::parse(p).ok())
                .any(|p| dependency.satisfied_by_provide(&p).unwrap_or(false))
    }
}

/// A read-only helper program: its output, or its error text. Never waits forever.
pub fn query(program: &str, args: &[&str], limit: Duration) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot run {program}"))?;
    // Read on threads: a full pipe would stop the program for good.
    let pipe = |source: Option<Box<dyn std::io::Read + Send>>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut source) = source {
                let _ = source.read_to_end(&mut bytes);
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    };
    let out = pipe(child.stdout.take().map(|p| Box::new(p) as _));
    let err = pipe(child.stderr.take().map(|p| Box::new(p) as _));
    let deadline = Instant::now() + limit;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} did not answer in time");
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let (out, err) = (
        out.join().unwrap_or_default(),
        err.join().unwrap_or_default(),
    );
    // checkupdates says "nothing" with status 2
    if !status.success() && !(program == "checkupdates" && status.code() == Some(2)) {
        // pacman explains a refused removal on standard output
        let text = format!("{}\n{}", err.trim(), out.trim());
        bail!(
            "{}",
            if text.trim().is_empty() {
                format!("{program} failed ({status})")
            } else {
                text.trim().into()
            }
        );
    }
    Ok(out)
}

/// `pacman -Si` / `-Qi` output, one map per package.
pub fn records(text: &str) -> Vec<BTreeMap<String, String>> {
    let mut all = vec![BTreeMap::new()];
    let mut last = String::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            if all.last().is_some_and(|r| !r.is_empty()) {
                all.push(BTreeMap::new());
            }
            continue;
        }
        let Some(record) = all.last_mut() else {
            continue;
        };
        match line.split_once(" : ").filter(|_| !line.starts_with(' ')) {
            Some((key, value)) => {
                last = key.trim().into();
                record.insert(last.clone(), value.trim().into());
            }
            // "Key             :" without a value, or a continued list
            None if !line.starts_with(' ') => last = line.trim_end_matches([' ', ':']).into(),
            None => {
                let value: &mut String = record.entry(last.clone()).or_default();
                value.push('\n');
                value.push_str(line.trim());
            }
        }
    }
    all.retain(|r| !r.is_empty());
    all
}

/// `7.15 MiB` in bytes.
pub fn bytes(text: &str) -> u64 {
    let mut words = text.split_whitespace();
    let number: f64 = words.next().and_then(|n| n.parse().ok()).unwrap_or(0.0);
    let unit = match words.next().unwrap_or("B") {
        "KiB" => 1024.0,
        "MiB" => 1048576.0,
        "GiB" => 1073741824.0,
        _ => 1.0,
    };
    (number * unit) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pacman_records_with_wrapped_lists() {
        let text = "Name            : obs-studio\nVersion         : 33.0.3-1\nOptional Deps   : a: first\n                  b: second\nGroups          : None\n\nName            : vlc\nDownload Size   : 7.15 MiB\n\n";
        let all = records(text);
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["Optional Deps"], "a: first\nb: second");
        assert_eq!(bytes(&all[1]["Download Size"]), 7497318);
        assert_eq!(bytes("0.00 B"), 0);
    }

    #[test]
    fn hidden_entries_and_actions_are_not_apps() {
        let text = "[Desktop Entry]\nName=Paint\nIcon=paint\nCategories=Graphics;2D;\n[Desktop Action new]\nName=New window\n";
        let entry = desktop_entry("paint.desktop", text).unwrap();
        assert_eq!((entry.name.as_str(), entry.categories.len()), ("Paint", 2));
        assert!(desktop_entry("x", "[Desktop Entry]\nName=X\nNoDisplay=true\n").is_none());
    }

    #[test]
    fn reads_installed_packages_and_what_they_provide() {
        let dir = tempfile::tempdir().unwrap();
        let package = dir.path().join("jdk-21-1");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(
            package.join("desc"),
            "%NAME%\njdk\n\n%VERSION%\n21-1\n\n%SIZE%\n42\n\n%REASON%\n1\n\n%PROVIDES%\njava=21\n\n",
        )
        .unwrap();
        let all = installed(dir.path()).unwrap();
        let jdk = &all["jdk"];
        assert!(!jdk.explicit && jdk.size == 42);
        assert!(jdk.satisfies(&Dependency::parse("java>=17").unwrap()));
        assert!(!jdk.satisfies(&Dependency::parse("java>=22").unwrap()));
        assert!(newer("1:1-1", "9-1") && !newer("1-1", "1-1"));
    }
}
