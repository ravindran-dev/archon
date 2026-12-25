//! What the backend sends. Missing fields are normal, so everything has a default.
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn read<T: DeserializeOwned + Default>(value: &Value) -> T {
    fn without_nulls(value: &Value) -> Value {
        match value {
            Value::Object(all) => all
                .iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| (k.clone(), without_nulls(v)))
                .collect(),
            Value::Array(all) => all.iter().map(without_nulls).collect(),
            other => other.clone(),
        }
    }
    T::deserialize(without_nulls(value)).unwrap_or_else(|error| {
        eprintln!("archon-store: unexpected answer: {error}");
        T::default()
    })
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Card {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub package: String,
    /// "official", "aur", "dmon" or "local"
    pub source: String,
    pub repo: Option<String>,
    pub version: Option<String>,
    pub installed: Option<String>,
    pub icon: Option<String>,
    pub icon_names: Vec<String>,
    pub categories: Vec<String>,
    pub votes: Option<u64>,
    pub can_open: bool,
    pub companion: Option<String>,
    pub others: Vec<Card>,
    // shelves
    pub picture: Option<String>,
    /// The part of Arch systems that have it, in percent.
    pub share: Option<f64>,
    pub headline: Option<String>,
    pub text: Option<String>,
    // the installed list
    pub installed_size: Option<u64>,
    pub installed_at: Option<i64>,
    pub removable: bool,
    // the app page
    pub description: Vec<Block>,
    pub screenshots: Vec<Shot>,
    pub developer: Option<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub maintainer: Option<String>,
    pub updated: Option<String>,
    pub updated_at: Option<i64>,
    pub out_of_date: Option<i64>,
    pub download_size: Option<u64>,
}

impl Card {
    pub fn aur(&self) -> bool {
        self.source == "aur"
    }
    pub fn game(&self) -> bool {
        self.companion.as_deref() == Some("gaming")
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Block {
    pub kind: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Shot {
    pub url: String,
    pub caption: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct PageData {
    pub featured: Vec<Card>,
    pub shelves: Vec<Shelf>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Shelf {
    pub id: String,
    pub title: String,
    pub apps: Vec<Card>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Categories {
    pub categories: Vec<Category>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Category {
    pub id: String,
    pub title: String,
    pub count: usize,
    pub apps: Vec<Card>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Apps {
    pub apps: Vec<Card>,
    pub total: usize,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Results {
    pub results: Vec<Card>,
    pub total: usize,
    pub suggestion: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Versions {
    pub versions: Vec<Card>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Updates {
    pub system: Vec<Update>,
    pub system_problem: Option<String>,
    pub restart: bool,
    pub aur: Vec<Update>,
}

impl Updates {
    pub fn count(&self, aur: bool) -> usize {
        self.system.len() + if aur { self.aur.len() } else { 0 }
    }
    pub fn of(&self, package: &str) -> Option<&Update> {
        self.aur
            .iter()
            .find(|u| !package.is_empty() && u.packages.iter().any(|p| p == package))
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Update {
    pub package: String,
    pub packages: Vec<String>,
    pub from: String,
    pub to: String,
    pub app: Option<Card>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Plan {
    pub packages: Vec<String>,
    pub items: Vec<Item>,
    pub total: usize,
    pub already: usize,
    pub official: usize,
    pub aur: usize,
    pub download: u64,
    pub installed_size: u64,
    pub conflicts: Vec<Conflict>,
    pub setup: Vec<String>,
    pub lists_age_days: Option<u64>,
}

impl Plan {
    /// Where the ready-made packages come from.
    pub fn origin(&self) -> &'static str {
        let arch = |i: &Item| {
            i.installed || i.source == "aur" || crate::widgets::from_arch(i.repo.as_deref())
        };
        if self.items.iter().all(arch) {
            "Arch"
        } else {
            "your repositories"
        }
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Item {
    pub name: String,
    pub version: String,
    pub from: Option<String>,
    pub source: String,
    pub repo: Option<String>,
    pub requested: bool,
    pub required_by: Vec<String>,
    pub installed: bool,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct Conflict {
    pub package: String,
    pub with: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Removal {
    pub blocked: Option<String>,
    pub removes: Vec<Removed>,
    pub frees: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Removed {
    pub name: String,
    pub size: u64,
    pub unused: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Job {
    pub id: String,
    /// "install", "remove", "upgrade" or "setup"
    pub kind: String,
    pub title: String,
    pub packages: Vec<String>,
    /// "queued", "running", "done", "failed", "cancelled" or "interrupted"
    pub status: String,
    pub stage: String,
    pub detail: String,
    pub fraction: Option<f64>,
    pub bytes_per_second: Option<u64>,
    pub built: bool,
    pub changing: bool,
    pub question: Option<Question>,
    pub error: Option<Failure>,
    pub changed: Vec<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl Job {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
    pub fn queued(&self) -> bool {
        self.status == "queued"
    }
    pub fn live(&self) -> bool {
        self.running() || self.queued()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Question {
    pub id: u32,
    pub text: String,
    pub kind: String,
    pub default: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Failure {
    pub code: String,
    pub message: String,
}
