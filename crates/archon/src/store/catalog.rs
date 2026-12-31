//! One catalogue from three sources: AppStream applications of the official
//! repositories, AUR recipes, and the apps of the Dmon desktop itself.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use archon_aur::AurPackage;
use serde::{Deserialize, Serialize};

use super::appstream::{Block, Component, Screenshot};
use super::system::{self, DesktopEntry};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Official,
    Aur,
    /// Part of the Dmon desktop.
    Dmon,
    /// Installed, but in no repository Archon knows.
    Local,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub description: Vec<Block>,
    /// Empty for parts of the desktop that are no package.
    pub package: String,
    pub source: Source,
    pub icon: Option<PathBuf>,
    /// Names to look up in the icon theme when there is no file.
    pub icon_names: Vec<String>,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub screenshots: Vec<Screenshot>,
    pub developer: Option<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub desktop_id: Option<String>,
    pub open: Option<Vec<String>>,
    /// Official: share of Arch systems (pkgstats, percent). AUR: its popularity.
    pub popularity: f64,
    pub votes: Option<u64>,
}

/// id, title, freedesktop categories that belong to it
const CATEGORIES: [(&str, &str, &[&str]); 18] = [
    (
        "develop",
        "Developer Tools",
        &[
            "Development",
            "IDE",
            "GUIDesigner",
            "Debugger",
            "WebDevelopment",
        ],
    ),
    (
        "graphics",
        "Graphics & Design",
        &[
            "Graphics",
            "2DGraphics",
            "3DGraphics",
            "VectorGraphics",
            "RasterGraphics",
        ],
    ),
    (
        "photo-video",
        "Photo & Video",
        &["Photography", "Video", "AudioVideoEditing", "Recorder"],
    ),
    (
        "music",
        "Music",
        &["Audio", "Music", "Midi", "Mixer", "Sequencer"],
    ),
    (
        "entertainment",
        "Entertainment",
        &["Player", "TV", "Amusement"],
    ),
    ("games", "Games", &["Game"]),
    (
        "productivity",
        "Productivity",
        &[
            "Office",
            "WordProcessor",
            "Spreadsheet",
            "Calendar",
            "ProjectManagement",
        ],
    ),
    ("finance", "Finance", &["Finance"]),
    (
        "social",
        "Social Networking",
        &[
            "InstantMessaging",
            "Chat",
            "IRCClient",
            "VideoConference",
            "Telephony",
        ],
    ),
    (
        "internet",
        "Internet",
        &["Network", "WebBrowser", "Email", "FileTransfer", "P2P"],
    ),
    ("news", "News", &["News", "Feed"]),
    ("education", "Education", &["Education", "Languages"]),
    (
        "science",
        "Science",
        &[
            "Science",
            "Math",
            "Astronomy",
            "Chemistry",
            "Physics",
            "Biology",
            "Electronics",
        ],
    ),
    (
        "reference",
        "Reference",
        &["Dictionary", "Documentation", "Literature"],
    ),
    (
        "travel",
        "Maps & Travel",
        &["Maps", "Geography", "Geoscience"],
    ),
    ("security", "Security", &["Security"]),
    (
        "utilities",
        "Utilities",
        &["Utility", "Calculator", "Clock", "Archiving", "TextEditor"],
    ),
    (
        "system",
        "System",
        &[
            "System",
            "Settings",
            "Monitor",
            "Filesystem",
            "TerminalEmulator",
        ],
    ),
];

pub fn categories() -> impl Iterator<Item = (&'static str, &'static str)> {
    CATEGORIES.iter().map(|(id, title, _)| (*id, *title))
}

pub fn categories_of(freedesktop: &[String]) -> Vec<String> {
    CATEGORIES
        .iter()
        .filter(|(_, _, names)| freedesktop.iter().any(|c| names.contains(&c.as_str())))
        .map(|(id, _, _)| (*id).to_string())
        .collect()
}

#[derive(Deserialize)]
pub struct Shelf {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub aur: Vec<String>,
}

#[derive(Deserialize)]
pub struct AurName {
    pub name: String,
    pub categories: Vec<String>,
    /// Its icon's names, where they differ from the package's.
    #[serde(default)]
    pub icons: Vec<String>,
}

#[derive(Deserialize)]
pub struct Popular {
    pub package: String,
    pub headline: String,
    pub text: String,
}

#[derive(Deserialize)]
pub struct Editorial {
    /// Apps people choose for themselves, with a line about each. How many Arch systems
    /// have them decides the order; the statistics alone are mostly libraries and tools.
    pub popular: Vec<Popular>,
    pub pages: BTreeMap<String, Vec<Shelf>>,
    pub aur: BTreeMap<String, AurName>,
}

pub fn editorial() -> &'static Editorial {
    static DATA: OnceLock<Editorial> = OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(include_str!("editorial.json")).expect("checked by a test")
    })
}

impl From<Component> for App {
    fn from(c: Component) -> Self {
        Self {
            categories: categories_of(&c.categories),
            icon_names: c.icon_name.into_iter().collect(),
            id: c.id,
            name: c.name,
            summary: c.summary,
            description: c.description,
            package: c.package,
            icon: c.icon,
            keywords: c.keywords,
            screenshots: c.screenshots,
            developer: c.developer,
            license: c.license,
            homepage: c.homepage,
            desktop_id: c.desktop_id,
            ..Self::default()
        }
    }
}

impl App {
    pub fn from_aur(package: AurPackage) -> Self {
        let known = editorial().aur.get(&package.name);
        Self {
            id: format!("aur:{}", package.name),
            name: known.map_or_else(|| package.name.clone(), |k| k.name.clone()),
            summary: package.description.unwrap_or_default(),
            categories: known.map(|k| k.categories.clone()).unwrap_or_default(),
            icon_names: known
                .filter(|k| !k.icons.is_empty())
                .map_or_else(|| icon_names(&package.name), |k| k.icons.clone()),
            keywords: package.keywords,
            license: Some(package.license.join(", ")).filter(|l| !l.is_empty()),
            homepage: package
                .url
                .filter(|u| u.starts_with("https://") || u.starts_with("http://")),
            popularity: package.popularity,
            votes: Some(package.num_votes),
            source: Source::Aur,
            package: package.name,
            ..Self::default()
        }
    }

    /// An official package without an AppStream entry, such as a command-line tool.
    pub fn from_package(name: &str, summary: &str) -> Self {
        Self {
            id: format!("pkg:{name}"),
            name: name.into(),
            summary: summary.into(),
            package: name.into(),
            icon_names: icon_names(name),
            ..Self::default()
        }
    }

    /// The desktop entry of an installed app knows its real name and icon.
    pub fn adopt(&mut self, entry: &DesktopEntry) {
        if self.name == self.package || self.name.is_empty() {
            self.name.clone_from(&entry.name);
        }
        if self.summary.is_empty() {
            self.summary.clone_from(&entry.comment);
        }
        if self.categories.is_empty() {
            self.categories = categories_of(&entry.categories);
        }
        if self.icon.is_none() && !entry.icon.is_empty() {
            let path = PathBuf::from(&entry.icon);
            if path.is_absolute() {
                self.icon = path.is_file().then_some(path);
            } else {
                self.icon_names.insert(0, entry.icon.clone());
            }
        }
        self.desktop_id = Some(entry.id.clone());
    }
}

/// `brave-bin` may have its icon in the theme as `brave`.
fn icon_names(package: &str) -> Vec<String> {
    let mut names = vec![package.to_string()];
    let short = stem(package);
    if short != package {
        names.push(short.into());
    }
    names
}

/// The name without the endings the AUR uses for other builds of one program.
pub fn stem(package: &str) -> &str {
    const ENDINGS: [&str; 9] = [
        "-git",
        "-bin",
        "-appimage",
        "-nightly",
        "-beta",
        "-dev",
        "-stable",
        "-electron",
        "-wayland",
    ];
    let mut name = package;
    while let Some(short) = ENDINGS
        .iter()
        .find_map(|e| name.strip_suffix(e))
        .filter(|s| !s.is_empty())
    {
        name = short;
    }
    name
}

// ---- Dmon ----------------------------------------------------------------------------

#[derive(Deserialize)]
struct DmonApp {
    id: String,
    name: String,
    summary: String,
    icon: String,
    category: String,
    #[serde(default)]
    package: String,
    #[serde(default)]
    open: Vec<String>,
    desktop: Option<String>,
}

fn executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn find_program(name: &str) -> Option<PathBuf> {
    // The desktop may start the store without ~/.local/bin in PATH.
    let own = system::home().map(|h| h.join(".local/bin"));
    let paths = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    own.into_iter()
        .chain(paths.into_iter().flatten())
        .map(|d| d.join(name))
        .find(|p| executable(p))
}

/// The real command, or nothing when this desktop does not have that part.
fn dmon_command(open: &[String]) -> Option<Vec<String>> {
    let (program, arguments) = open.split_first()?;
    let sway = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(system::home()?.join(".config")))?
        .join("sway");
    let path = if program == "@popup" {
        Some(sway.join("waybar/scripts/popup.sh")).filter(|p| executable(p))
    } else if let Some(script) = program.strip_prefix("@sway/") {
        Some(sway.join(script)).filter(|p| executable(p))
    } else {
        find_program(program)
    }?;
    let mut command = vec![path.to_string_lossy().into_owned()];
    command.extend(arguments.iter().cloned());
    Some(command)
}

/// Location of a local `.application` bundle for a Dmon app (e.g. `~/dmon-apps-repo/notes.application`).
pub fn bundle_dir(short_id: &str) -> Option<PathBuf> {
    if short_id.is_empty()
        || short_id.contains('/')
        || short_id.contains('\\')
        || short_id.contains("..")
    {
        return None;
    }
    let repo = std::env::var_os("DMON_APPS_REPO")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| system::home().map(|h| h.join("dmon-apps-repo")))?;
    let dir = repo.join(format!("{short_id}.application"));
    dir.is_dir().then_some(dir)
}

/// Dmon's own apps: those on this computer, those backed by a `.application` bundle,
/// those uninstalled/disabled from Archon, and those a repository offers.
pub fn dmon(available: impl Fn(&str) -> bool) -> Vec<App> {
    if find_program("dmon").is_none() {
        return Vec::new();
    }
    let disabled: std::collections::HashSet<String> = {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share")));
        base.and_then(|b| std::fs::read_to_string(b.join("dmon/disabled-apps.json")).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    };
    let all: Vec<DmonApp> =
        serde_json::from_str(include_str!("dmon.json")).expect("checked by a test");
    all.into_iter()
        .filter_map(|app| {
            let full_id = format!("dmon:{}", app.id);
            let open = dmon_command(&app.open);
            let entry = |id: &String| Path::new("/usr/share/applications").join(id).is_file();
            let offered = (!app.package.is_empty() && available(&app.package))
                || app.desktop.as_ref().is_some_and(entry);
            let was_disabled = disabled.contains(&full_id);
            let has_bundle = bundle_dir(&app.id).is_some();
            (open.is_some() || offered || was_disabled || has_bundle).then(|| App {
                id: full_id,
                name: app.name,
                summary: app.summary,
                icon_names: vec![app.icon],
                categories: vec![app.category],
                package: app.package,
                source: Source::Dmon,
                developer: Some("Dmon".into()),
                desktop_id: app.desktop,
                open,
                ..App::default()
            })
        })
        .collect()
}

// ---- search --------------------------------------------------------------------------

/// How well an app answers the words; nothing when a word is in no field.
pub fn score(app: &App, words: &[String]) -> Option<f64> {
    let (name, package) = (app.name.to_lowercase(), app.package.to_lowercase());
    let summary = app.summary.to_lowercase();
    let whole = words.join(" ");
    let mut total = 0.0;
    for word in words {
        total += if name
            .split([' ', '-'])
            .chain(package.split('-'))
            .any(|w| w == word)
        {
            300.0
        } else if name.starts_with(word) || package.starts_with(word) {
            220.0
        } else if name.contains(word) || package.contains(word) {
            120.0
        } else if app.keywords.iter().any(|k| k.to_lowercase() == *word) {
            90.0
        } else if summary.contains(word) {
            50.0
        } else {
            return None;
        };
    }
    total /= words.len().max(1) as f64;
    if name == whole || package == whole || package == whole.replace(' ', "-") {
        total += 1000.0;
    } else if stem(&package) == whole.replace(' ', "-") {
        total += 500.0;
    }
    // Both scales are open-ended in practice; the logarithm keeps a popular
    // library from beating the app whose name was typed.
    // Something with a window and a proper name is what a store is asked for;
    // plugins and libraries carry only their package name.
    if app.name != app.package {
        total += 150.0;
    }
    Some(
        total
            + (1.0 + app.popularity).ln() * 45.0
            + if app.source == Source::Aur { 0.0 } else { 15.0 },
    )
}

pub fn words(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split_whitespace()
        .take(8)
        .map(str::to_string)
        .collect()
}

/// Puts other builds of a program under it. `replaces` tells which package
/// names a package provides or conflicts with, which is how a recipe says
/// "I am another build of this".
pub fn group(
    ranked: Vec<App>,
    replaces: &HashMap<String, HashSet<String>>,
) -> Vec<(App, Vec<App>)> {
    let mut groups: Vec<(App, Vec<App>)> = Vec::new();
    for app in ranked {
        let same = |main: &App| {
            app.source == Source::Aur
                && !main.package.is_empty()
                && (stem(&app.package) == stem(&main.package)
                    || replaces.get(&app.package).is_some_and(|names| {
                        app.package
                            .starts_with(&format!("{}-", stem(&main.package)))
                            && (names.contains(&main.package)
                                || names.contains(stem(&main.package)))
                    }))
        };
        match groups.iter_mut().find(|(main, _)| same(main)) {
            Some((_, variants)) => variants.push(app),
            None => groups.push((app, Vec::new())),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(package: &str, source: Source, popularity: f64) -> App {
        App {
            popularity,
            source,
            ..App::from_package(package, "")
        }
    }

    #[test]
    fn shipped_data_is_valid_and_names_real_categories() {
        let known: HashSet<_> = categories().map(|c| c.0).collect();
        let data = editorial();
        for (package, entry) in &data.aur {
            assert!(
                entry.categories.iter().all(|c| known.contains(c.as_str())),
                "{package}"
            );
        }
        for shelf in data.pages.values().flatten() {
            assert!(
                shelf.aur.iter().all(|p| data.aur.contains_key(p)),
                "{} has an unnamed AUR app",
                shelf.id
            );
        }
        let popular: HashSet<_> = data.popular.iter().map(|p| &p.package).collect();
        assert_eq!(popular.len(), data.popular.len(), "an app is listed twice");
        let dmon: Vec<DmonApp> = serde_json::from_str(include_str!("dmon.json")).unwrap();
        assert!(dmon.iter().all(|a| known.contains(a.category.as_str())));
        assert!(
            dmon.iter()
                .all(|a| !a.open.is_empty() || a.desktop.is_some())
        );
    }

    #[test]
    fn other_builds_go_under_the_app_but_plugins_do_not() {
        let ranked = vec![
            app("obs-studio", Source::Official, 9.0),
            app("obs-studio-git", Source::Aur, 1.0),
            app("obs-studio-tytan652", Source::Aur, 1.0),
            app("obs-studio-plugin-x", Source::Aur, 1.0),
        ];
        let replaces = HashMap::from([
            (
                "obs-studio-tytan652".to_string(),
                HashSet::from(["obs-studio".to_string()]),
            ),
            (
                "obs-studio-plugin-x".to_string(),
                HashSet::from(["obs-x".to_string()]),
            ),
        ]);
        let groups = group(ranked, &replaces);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].1.len(), 2);
        assert_eq!(groups[1].0.package, "obs-studio-plugin-x");
    }

    #[test]
    fn the_app_comes_before_its_plugins() {
        let words = words("obs");
        let studio = App {
            name: "OBS Studio".into(),
            ..app("obs-studio", Source::Official, 0.0)
        };
        let plugin = app("obs-vkcapture", Source::Aur, 8.0);
        assert!(score(&studio, &words) > score(&plugin, &words));
    }

    #[test]
    fn the_typed_name_beats_popularity() {
        let words = words("Krita");
        let exact = score(&app("krita", Source::Official, 3.0), &words).unwrap();
        let other = score(&app("krita-plugin-gmic", Source::Official, 90.0), &words).unwrap();
        assert!(exact > other);
        assert_eq!(score(&app("gimp", Source::Official, 90.0), &words), None);
        assert_eq!(stem("visual-studio-code-bin"), "visual-studio-code");
        assert_eq!(stem("-git"), "-git");
    }
}
