//! Backend of the graphical store. The window is a client: it starts
//! `archon store serve` and exchanges one JSON object per line. Other Dmon
//! programs can ask single questions with `archon store call METHOD JSON`.
mod appstream;
mod catalog;
mod jobs;
mod plan;
mod system;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, bail, ensure};
use archon_aur::{AurClient, AurPackage};
use archon_repo::OfficialRepos;
use archon_repo::cache::{self, Fingerprint};
use clap::Subcommand;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::commands::install::{aur_url, cache_dir, load_official_repos, local_dir, sync_dir};
use catalog::{App, Source};
use system::Installed;

const POPULARITY: &str = "https://pkgstats.archlinux.de/api/packages?limit=10000";
const WEEK: Duration = Duration::from_secs(7 * 24 * 3600);
const MAX_PICTURE: u64 = 16 * 1024 * 1024;

#[derive(Subcommand)]
pub enum StoreCommand {
    /// Answer requests on standard input, one JSON object per line.
    Serve,
    /// Answer one request and exit.
    Call {
        method: String,
        /// Parameters as one JSON object.
        #[arg(default_value = "{}")]
        params: String,
    },
    /// Run the queued jobs. Started by the store itself.
    #[command(hide = true)]
    Work,
}

pub fn run(command: StoreCommand) -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } != 0,
        "the store runs as your normal user, never as root"
    );
    ensure!(
        archon_distro::Distro::detect().is_arch(),
        "the store needs Arch Linux and pacman"
    );
    match command {
        StoreCommand::Work => jobs::work(),
        StoreCommand::Serve => serve(),
        StoreCommand::Call { method, params } => {
            let params =
                serde_json::from_str(&params).context("the parameters are not valid JSON")?;
            println!("{}", Store::new()?.call(&method, params)?);
            Ok(())
        }
    }
}

// ---- the line protocol ---------------------------------------------------------------

#[derive(Deserialize)]
struct Request {
    id: u64,
    method: String,
    #[serde(default)]
    params: Value,
}

fn say(value: &Value) {
    let mut out = std::io::stdout().lock();
    if writeln!(out, "{value}").and_then(|()| out.flush()).is_err() {
        // the window is gone; jobs run in their own process
        std::process::exit(0);
    }
}

fn serve() -> Result<()> {
    let store = Arc::new(Store::new()?);
    let watched = store.clone();
    std::thread::spawn(move || watched.watch());
    let warm = store.clone();
    std::thread::spawn(move || {
        let _ = warm.catalog();
        if warm.refresh_popularity() {
            say(&json!({"event": "packages"})); // the order of the shelves changed
        }
    });
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let request: Request = match serde_json::from_str(&line) {
            Ok(request) => request,
            Err(error) => {
                say(&json!({"id": null, "error": {"message": format!("not a request: {error}")}}));
                continue;
            }
        };
        // A slow AUR answer must not hold up the page that is on screen.
        let store = store.clone();
        std::thread::spawn(move || {
            let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                store.call(&request.method, request.params)
            }));
            say(&match answer {
                Ok(Ok(result)) => json!({"id": request.id, "result": result}),
                Ok(Err(error)) => {
                    json!({"id": request.id, "error": {"message": format!("{error:#}")}})
                }
                Err(_) => {
                    json!({"id": request.id, "error": {"message": "the store had an internal error"}})
                }
            });
        });
    }
    Ok(())
}

// ---- state ---------------------------------------------------------------------------

struct Catalog {
    apps: Vec<App>,
    by_id: HashMap<String, usize>,
    /// The main application of each package.
    by_package: HashMap<String, usize>,
    official: OfficialRepos,
    versions: HashMap<String, (String, String)>,
}

#[derive(Clone)]
struct AurAnswer {
    at: Instant,
    found: Vec<AurPackage>,
    replaces: HashMap<String, HashSet<String>>,
}

type Stamped<T> = Mutex<Option<(Option<SystemTime>, Arc<T>)>>;

/// When the files behind the catalogue last changed.
type Stamps = Vec<Option<SystemTime>>;

struct Store {
    jobs: PathBuf,
    catalog: Mutex<Option<(Stamps, Arc<Catalog>)>>,
    installed: Stamped<BTreeMap<String, Installed>>,
    searches: Mutex<HashMap<String, AurAnswer>>,
}

#[derive(Default, Serialize, Deserialize)]
struct Popularity(HashMap<String, f64>);

/// A thread that panicked must not take the store with it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn modified(path: impl AsRef<Path>) -> Option<SystemTime> {
    path.as_ref().metadata().ok()?.modified().ok()
}

fn store_cache() -> PathBuf {
    cache_dir().join("store")
}

fn web() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(25))
        .user_agent(concat!("archon/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

fn download(url: &str, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    web()?
        .get(url)
        .send()?
        .error_for_status()?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "the file is too large");
    Ok(bytes)
}

/// The apps of the big banner: the most installed ones, Arch's and the AUR's in turn,
/// those this computer does not have yet first.
fn banner(arch: &[Value], aur: &[Value]) -> Vec<Value> {
    let pick = |cards: &[Value]| -> Vec<Value> {
        let (new, had): (Vec<_>, Vec<_>) = cards
            .iter()
            .cloned()
            .partition(|c| c["installed"].is_null());
        new.into_iter().chain(had).take(5).collect()
    };
    let (arch, aur) = (pick(arch), pick(aur));
    (0..5)
        .flat_map(|i| [arch.get(i), aur.get(i)])
        .flatten()
        .cloned()
        .collect()
}

/// Written beside the target first, so a reader never sees half a file.
fn write_whole(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("no directory")?;
    std::fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.persist(path)?;
    Ok(())
}

fn params<T: DeserializeOwned>(value: Value) -> Result<T> {
    let value = if value.is_null() { json!({}) } else { value };
    serde_json::from_value(value).context("wrong parameters")
}

#[derive(Deserialize)]
struct Packages {
    packages: Vec<String>,
    #[serde(default)]
    title: String,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Search {
    query: String,
    /// "all", "official", "aur" or "installed"
    #[serde(default)]
    filter: String,
    #[serde(default = "sixty")]
    limit: usize,
}

#[derive(Deserialize)]
struct Page {
    id: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "sixty")]
    limit: usize,
}

#[derive(Deserialize)]
struct Answer {
    id: String,
    question: u32,
    answer: String,
}

fn sixty() -> usize {
    60
}

impl Store {
    fn new() -> Result<Self> {
        Ok(Self {
            jobs: jobs::root()?,
            catalog: Mutex::default(),
            installed: Mutex::default(),
            searches: Mutex::default(),
        })
    }

    fn call(&self, method: &str, value: Value) -> Result<Value> {
        Ok(match method {
            "page" => self.page(&params::<Id>(value)?.id)?,
            "categories" => self.categories()?,
            "category" => self.category(&params(value)?)?,
            "search" => self.search(&params(value)?)?,
            "app" => self.app(&params::<Id>(value)?.id)?,
            "versions" => self.versions(&params::<Id>(value)?.id)?,
            "recipe" => self.recipe(&params::<Id>(value)?.id)?,
            "picture" => self.picture(&params::<Id>(value)?.id)?,
            "installed" => self.installed_apps()?,
            "updates" => self.updates()?,
            "plan" => serde_json::to_value(self.plan(&params::<Packages>(value)?.packages)?)?,
            "removal" => serde_json::to_value(plan::remove(
                &params::<Packages>(value)?.packages,
                &*self.installed()?,
            )?)?,
            "install" => self.install(params(value)?)?,
            "remove" => self.remove(params(value)?)?,
            "update_system" => self.update_system()?,
            "setup" => self.queue(jobs::Kind::Setup, "AUR setup", vec![], vec![])?,
            "open" => self.open(&params::<Id>(value)?.id)?,
            "dmon-uninstall" => self.dmon_uninstall(&params::<Id>(value)?.id)?,
            "dmon-install" => self.dmon_install(&params::<Id>(value)?.id)?,
            "jobs" => json!({"jobs": jobs::list(&self.jobs)}),
            "log" => json!({"text": jobs::log(&self.jobs, &params::<Id>(value)?.id)?}),
            "cancel" => {
                jobs::cancel(&self.jobs, &params::<Id>(value)?.id)?;
                json!({})
            }
            "answer" => {
                let a: Answer = params(value)?;
                jobs::answer(&self.jobs, &a.id, a.question, &a.answer)?;
                json!({})
            }
            _ => bail!("there is no method {method}"),
        })
    }

    /// Tells the window when a job moves on or packages change.
    fn watch(&self) {
        let (mut jobs_seen, mut packages) = (String::new(), modified(local_dir()));
        loop {
            // An unchanged file needs no reading: the newest change is enough.
            let list = jobs::list(&self.jobs);
            let busy = list.iter().any(|j| !j.status.ended());
            let text = serde_json::to_string(&list).unwrap_or_default();
            if text != jobs_seen {
                say(&json!({"event": "jobs", "jobs": list}));
                jobs_seen = text;
            }
            let now = modified(local_dir());
            if now != packages && !busy {
                packages = now;
                say(&json!({"event": "packages"}));
            }
            std::thread::sleep(Duration::from_millis(if busy { 150 } else { 700 }));
        }
    }

    fn installed(&self) -> Result<Arc<BTreeMap<String, Installed>>> {
        let stamp = modified(local_dir());
        let mut slot = lock(&self.installed);
        if let Some((seen, all)) = slot.as_ref()
            && *seen == stamp
        {
            return Ok(all.clone());
        }
        let all = Arc::new(system::installed(Path::new(&local_dir()))?);
        *slot = Some((stamp, all.clone()));
        Ok(all)
    }

    fn popularity() -> Popularity {
        let read = || {
            serde_json::from_slice(&std::fs::read(store_cache().join("popularity.json")).ok()?).ok()
        };
        read().unwrap_or_default()
    }

    /// How many Arch systems have each package, from Arch's own statistics.
    /// Reads a public list; nothing about this computer is sent.
    fn refresh_popularity(&self) -> bool {
        let path = store_cache().join("popularity.json");
        if modified(&path)
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < WEEK)
        {
            return false;
        }
        let fetch = || -> Result<()> {
            let answer: Value = serde_json::from_slice(&download(POPULARITY, 16 * 1024 * 1024)?)?;
            let list = answer["packagePopularities"]
                .as_array()
                .context("unexpected answer")?;
            let all = list
                .iter()
                .filter_map(|p| Some((p["name"].as_str()?.to_string(), p["popularity"].as_f64()?)))
                .collect();
            write_whole(&path, &serde_json::to_vec(&Popularity(all))?)?;
            *lock(&self.catalog) = None;
            Ok(())
        };
        let fetched = fetch();
        if let Err(error) = &fetched {
            log::info!("no package statistics: {error:#}");
        }
        fetched.is_ok()
    }

    fn catalog(&self) -> Result<Arc<Catalog>> {
        let directory = appstream::directory();
        let files = appstream::files(&directory);
        let mut stamps: Vec<_> = files.iter().map(modified).collect();
        stamps.push(modified(sync_dir()));
        let databases = std::fs::read_dir(sync_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path());
        stamps.extend(
            databases
                .filter(|p| p.extension().is_some_and(|e| e == "db"))
                .map(modified),
        );
        let mut slot = lock(&self.catalog);
        if let Some((seen, all)) = slot.as_ref()
            && *seen == stamps
        {
            return Ok(all.clone());
        }
        // Reading 50 MB of XML takes a while; the result is kept on disk.
        let saved = store_cache().join("appstream.json");
        let components = match Fingerprint::of_files(&files) {
            Ok(print) => cache::try_read(&saved, &print).unwrap_or_else(|| {
                let components = appstream::load(&directory);
                cache::write(&saved, print, &components);
                components
            }),
            Err(_) => appstream::load(&directory),
        };
        let catalog = Arc::new(build(
            components,
            load_official_repos(true)?,
            &Self::popularity(),
        ));
        *slot = Some((stamps, catalog.clone()));
        Ok(catalog)
    }

    // ---- showing apps ----

    /// An app as the window draws it.
    fn card(&self, app: &App, catalog: &Catalog, installed: &BTreeMap<String, Installed>) -> Value {
        let mut app = app.clone();
        let own = installed.get(&app.package);
        // The entry of the installed package fills in what the AUR does not say.
        if let Some(entry) = own.and_then(|i| main_entry(&app, i)) {
            app.adopt(entry);
        }
        let disabled = disabled_dmon_apps();
        let is_disabled = app.source == Source::Dmon && disabled.contains(&app.id);
        let bundle = (app.source == Source::Dmon)
            .then(|| app.id.strip_prefix("dmon:").and_then(catalog::bundle_dir))
            .flatten();
        let bundle_manifest = bundle.as_deref().and_then(read_bundle_manifest);
        let there = !is_disabled
            && (own.is_some()
                || (app.source == Source::Dmon && app.open.is_some())
                || app.source == Source::Local);
        let (version, repo) = catalog
            .versions
            .get(&app.package)
            .cloned()
            .unwrap_or_default();
        let version = if version.is_empty() {
            bundle_manifest
                .as_ref()
                .map(|m| m.version.clone())
                .unwrap_or_default()
        } else {
            version
        };
        let installed_ver = own.map(|i| i.version.clone()).or_else(|| {
            there.then(|| {
                bundle_manifest
                    .as_ref()
                    .map(|m| m.version.clone())
                    .unwrap_or_default()
            })
        });
        let game = app.categories.iter().any(|c| c == "games");
        let hub = catalog
            .apps
            .iter()
            .any(|a| a.id == "dmon:gaming" && a.open.is_some());
        json!({
            "id": app.id, "name": app.name, "summary": app.summary, "package": app.package,
            "source": app.source, "repo": Some(repo).filter(|r| !r.is_empty()),
            "version": Some(version).filter(|v| !v.is_empty()),
            "installed": installed_ver,
            "icon": app.icon, "icon_names": app.icon_names, "categories": app.categories,
            "popularity": app.popularity, "votes": app.votes,
            "can_open": there && (app.open.is_some() || app.desktop_id.is_some()),
            // Games live in the Gaming Hub: installed ones open there.
            "companion": (game && hub && app.id != "dmon:gaming").then_some("gaming"),
        })
    }

    fn cards<'a>(&self, apps: impl Iterator<Item = &'a App>) -> Result<Vec<Value>> {
        let (catalog, installed) = (self.catalog()?, self.installed()?);
        Ok(apps
            .map(|app| self.card(app, &catalog, &installed))
            .collect())
    }

    /// AUR details by name; without a network, what the store knows itself.
    fn aur_apps(&self, names: &[String]) -> (Vec<App>, bool) {
        let details = AurClient::new(aur_url()).and_then(|c| c.details(names));
        let online = details.is_ok();
        let found = details.unwrap_or_default();
        let by_name: HashMap<_, _> = found.into_iter().map(|p| (p.name.clone(), p)).collect();
        (
            names
                .iter()
                .filter_map(|n| Some(App::from_aur(by_name.get(n)?.clone())))
                .collect(),
            online,
        )
    }

    fn page(&self, page: &str) -> Result<Value> {
        let (catalog, installed) = (self.catalog()?, self.installed()?);
        let editorial = catalog::editorial();
        if page == "dmon" {
            let apps: Vec<_> = catalog
                .apps
                .iter()
                .filter(|a| a.source == Source::Dmon)
                .map(|a| self.card(a, &catalog, &installed))
                .collect();
            return Ok(
                json!({"shelves": [{"id": "dmon", "title": "Dmon apps", "apps": apps}], "aur_online": true}),
            );
        }
        let shelves = editorial.pages.get(page).context("there is no such page")?;
        // one request for the whole page
        let mut names: Vec<String> = shelves.iter().flat_map(|s| s.aur.iter().cloned()).collect();
        let popular: &[catalog::Popular] = if page == "discover" {
            &editorial.popular
        } else {
            &[]
        };
        let recipes = popular.iter().map(|p| &p.package);
        names.extend(recipes.filter(|p| editorial.aur.contains_key(*p)).cloned());
        names.sort_unstable();
        names.dedup();
        let (aur, online) = if names.is_empty() {
            (Vec::new(), true)
        } else {
            self.aur_apps(&names)
        };
        let card = |app: &App| {
            let mut card = self.card(app, &catalog, &installed);
            card["picture"] = json!(app.screenshots.first().map(|s| &s.url));
            card
        };
        let official = |name: &String| catalog.by_package.get(name).map(|i| &catalog.apps[*i]);
        let mut shown: Vec<Value> = shelves
            .iter()
            .filter_map(|shelf| {
                let recipes = shelf
                    .aur
                    .iter()
                    .filter_map(|n| aur.iter().find(|a| a.package == *n));
                let apps: Vec<_> = shelf
                    .packages
                    .iter()
                    .filter_map(official)
                    .chain(recipes)
                    .map(card)
                    .collect();
                (!apps.is_empty())
                    .then(|| json!({"id": shelf.id, "title": shelf.title, "apps": apps}))
            })
            .collect();
        let mut featured = Vec::new();
        if page == "discover" {
            let shares = Self::popularity();
            let mut ranked: Vec<Value> = popular
                .iter()
                .filter_map(|p| {
                    let app = official(&p.package)
                        .or_else(|| aur.iter().find(|a| a.package == p.package))?;
                    let mut card = card(app);
                    card["share"] = json!(shares.0.get(&p.package));
                    card["headline"] = json!(p.headline);
                    card["text"] = json!(p.text);
                    Some(card)
                })
                .collect();
            let share = |card: &Value| card["share"].as_f64().unwrap_or(0.0);
            ranked.sort_by(|a, b| share(b).total_cmp(&share(a)));
            let of = |source: &str| -> Vec<Value> {
                ranked
                    .iter()
                    .filter(|c| c["source"] == source)
                    .cloned()
                    .collect()
            };
            let (arch, recipes) = (of("official"), of("aur"));
            featured = banner(&arch, &recipes);
            let top = |cards: Vec<Value>, count| cards.into_iter().take(count).collect::<Vec<_>>();
            shown.insert(
                0,
                json!({"id": "popular", "title": "Most installed on Arch", "apps": top(arch, 8)}),
            );
            shown.insert(1, json!({"id": "aur", "title": "Most installed from the AUR", "apps": top(recipes, 12)}));
            let dmon: Vec<_> = catalog
                .apps
                .iter()
                .filter(|a| a.source == Source::Dmon)
                .take(8)
                .map(|a| self.card(a, &catalog, &installed))
                .collect();
            if !dmon.is_empty() {
                shown.insert(
                    1.min(shown.len()),
                    json!({"id": "dmon", "title": "Made for Dmon", "apps": dmon}),
                );
            }
        }
        Ok(json!({"featured": featured, "shelves": shown, "aur_online": online}))
    }

    fn categories(&self) -> Result<Value> {
        let catalog = self.catalog()?;
        let mut all = Vec::new();
        for (id, title) in catalog::categories() {
            let mut apps: Vec<_> = catalog
                .apps
                .iter()
                .filter(|a| a.categories.iter().any(|c| c == id))
                .collect();
            if apps.is_empty() {
                continue;
            }
            apps.sort_by(|a, b| {
                b.popularity
                    .total_cmp(&a.popularity)
                    .then_with(|| a.name.cmp(&b.name))
            });
            // the best known ones that have a picture to show
            let top = apps.iter().filter(|a| a.icon.is_some()).take(3).copied();
            all.push(
                json!({"id": id, "title": title, "count": apps.len(), "apps": self.cards(top)?}),
            );
        }
        Ok(json!({"categories": all}))
    }

    fn category(&self, page: &Page) -> Result<Value> {
        let catalog = self.catalog()?;
        ensure!(
            catalog::categories().any(|(id, _)| id == page.id),
            "there is no such category"
        );
        let mut apps: Vec<_> = catalog
            .apps
            .iter()
            .filter(|a| a.categories.contains(&page.id))
            .collect();
        apps.sort_by(|a, b| {
            b.popularity
                .total_cmp(&a.popularity)
                .then_with(|| a.name.cmp(&b.name))
        });
        let cards = self.cards(
            apps.iter()
                .skip(page.offset)
                .take(page.limit.min(200))
                .copied(),
        )?;
        Ok(json!({"apps": cards, "total": apps.len()}))
    }

    /// The AUR's answer for one word, kept for ten minutes while someone types.
    fn aur_search(&self, word: &str, mains: &HashSet<String>) -> Result<AurAnswer> {
        const FRESH: Duration = Duration::from_secs(600);
        if let Some(known) = lock(&self.searches)
            .get(word)
            .filter(|a| a.at.elapsed() < FRESH)
        {
            return Ok(known.clone());
        }
        let client = AurClient::new(aur_url())?;
        let found = client.search_descriptions(word)?;
        // "obs-studio-tytan652" says itself that it stands in for obs-studio
        let builds: Vec<String> = found
            .iter()
            .filter(|p| mains.iter().any(|m| p.name.starts_with(&format!("{m}-"))))
            .map(|p| p.name.clone())
            .take(200)
            .collect();
        let mut replaces = HashMap::new();
        for p in client.details(&builds).unwrap_or_default() {
            let names = p.provides.iter().chain(&p.conflicts);
            let bare = names
                .map(|n| n.split(['=', '<', '>']).next().unwrap_or(n).to_string())
                .collect();
            replaces.insert(p.name, bare);
        }
        let answer = AurAnswer {
            at: Instant::now(),
            found,
            replaces,
        };
        let mut searches = lock(&self.searches);
        searches.retain(|_, a| a.at.elapsed() < FRESH);
        searches.insert(word.into(), answer.clone());
        Ok(answer)
    }

    fn search(&self, search: &Search) -> Result<Value> {
        let words = catalog::words(&search.query);
        if words.is_empty() {
            return Ok(json!({"results": [], "aur_online": true}));
        }
        let (catalog, installed) = (self.catalog()?, self.installed()?);
        let mut hits: Vec<(f64, App)> = Vec::new();
        if search.filter != "aur" {
            hits.extend(
                catalog
                    .apps
                    .iter()
                    .filter_map(|a| Some((catalog::score(a, &words)?, a.clone()))),
            );
            // command-line tools and libraries come after the apps they belong to
            for package in catalog.official.search("") {
                if !catalog.by_package.contains_key(&package.name) {
                    let app = App {
                        popularity: 0.0,
                        ..App::from_package(
                            &package.name,
                            package.description.as_deref().unwrap_or_default(),
                        )
                    };
                    if let Some(score) = catalog::score(&app, &words) {
                        hits.push((score - 60.0, app));
                    }
                }
            }
        }
        let mut online = true;
        // The AUR refuses shorter words.
        if let Some(word) = words
            .iter()
            .max_by_key(|w| w.len())
            .filter(|w| w.len() >= 2 && search.filter != "official")
        {
            let mains = hits
                .iter()
                .map(|(_, a)| a.package.clone())
                .filter(|p| !p.is_empty())
                .collect();
            match self.aur_search(word, &mains) {
                Ok(answer) => {
                    let taken: HashSet<_> = hits.iter().map(|(_, a)| a.package.clone()).collect();
                    let recipes = answer
                        .found
                        .into_iter()
                        .filter(|p| !taken.contains(&p.name))
                        .map(App::from_aur);
                    hits.extend(recipes.filter_map(|a| Some((catalog::score(&a, &words)?, a))));
                    hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
                    return self.results(
                        hits,
                        &answer.replaces,
                        search,
                        &catalog,
                        &installed,
                        true,
                    );
                }
                Err(error) => {
                    log::info!("AUR search failed: {error}");
                    online = false;
                }
            }
        }
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        self.results(hits, &HashMap::new(), search, &catalog, &installed, online)
    }

    fn results(
        &self,
        hits: Vec<(f64, App)>,
        replaces: &HashMap<String, HashSet<String>>,
        search: &Search,
        catalog: &Catalog,
        installed: &BTreeMap<String, Installed>,
        online: bool,
    ) -> Result<Value> {
        let here = |a: &App| installed.contains_key(&a.package) || a.source == Source::Dmon;
        let ranked = hits
            .into_iter()
            .map(|h| h.1)
            .filter(|a| search.filter != "installed" || here(a))
            .take(400)
            .collect();
        let groups = catalog::group(ranked, replaces);
        let total = groups.len();
        let results: Vec<_> = groups
            .iter()
            .take(search.limit.min(200))
            .map(|(main, others)| {
                let mut card = self.card(main, catalog, installed);
                card["others"] = others
                    .iter()
                    .map(|a| self.card(a, catalog, installed))
                    .collect();
                card
            })
            .collect();
        let suggestion = if results.is_empty() {
            suggest(&search.query, catalog)
        } else {
            None
        };
        Ok(
            json!({"results": results, "total": total, "aur_online": online, "suggestion": suggestion}),
        )
    }

    /// An app by its id, or by a plain package name.
    fn find(&self, id: &str) -> Result<App> {
        let catalog = self.catalog()?;
        if let Some(at) = catalog.by_id.get(id) {
            return Ok(catalog.apps[*at].clone());
        }
        let name = id.strip_prefix("pkg:").unwrap_or(id);
        if let Some(entry) = id.strip_prefix("local:") {
            let entry = system::own_desktop_entries()
                .into_iter()
                .find(|e| e.id == entry)
                .context("this app is gone")?;
            return Ok(local_app(&entry));
        }
        if !id.starts_with("aur:") {
            if let Some(at) = catalog.by_package.get(name) {
                return Ok(catalog.apps[*at].clone());
            }
            if let Some(package) = catalog
                .official
                .search(name)
                .into_iter()
                .find(|p| p.name == name)
            {
                return Ok(App::from_package(
                    name,
                    package.description.as_deref().unwrap_or_default(),
                ));
            }
        }
        let name = id.strip_prefix("aur:").unwrap_or(name);
        let (mut found, online) = self.aur_apps(&[name.to_string()]);
        if let Some(app) = found.pop() {
            return Ok(app);
        }
        // still installed, but offline or gone from the AUR
        if let Some(own) = self.installed()?.get(name) {
            let app = App::from_package(name, &own.description);
            return Ok(App {
                id: format!("aur:{name}"),
                source: if online { Source::Local } else { Source::Aur },
                ..app
            });
        }
        if online {
            bail!("{name} is in no repository")
        } else {
            bail!("The AUR cannot be reached.")
        }
    }

    fn app(&self, id: &str) -> Result<Value> {
        let app = self.find(id)?;
        let (catalog, installed) = (self.catalog()?, self.installed()?);
        let mut page = self.card(&app, &catalog, &installed);
        page["description"] = json!(app.description);
        page["screenshots"] = json!(app.screenshots);
        page["developer"] = json!(app.developer);
        page["license"] = json!(app.license);
        page["homepage"] = json!(app.homepage);
        if let Some(own) = installed.get(&app.package) {
            page["installed_size"] = json!(own.size);
            page["installed_at"] = json!(own.installed_at);
        }
        if app.source == Source::Aur {
            let details = AurClient::new(aur_url())?
                .details(std::slice::from_ref(&app.package))
                .unwrap_or_default();
            if let Some(p) = details.into_iter().next() {
                page["version"] = json!(p.version);
                page["maintainer"] = json!(p.maintainer);
                page["updated_at"] = json!(p.last_modified);
                page["out_of_date"] = json!(p.out_of_date);
            }
        } else if catalog.versions.contains_key(&app.package) {
            let text = system::query(
                "pacman",
                &["-Si", "--", &app.package],
                Duration::from_secs(10),
            )
            .unwrap_or_default();
            if let Some(record) = system::records(&text).first() {
                let field = |key: &str| record.get(key).filter(|v| *v != "None").cloned();
                page["maintainer"] = json!(
                    field("Packager").map(|p| p.split(" <").next().unwrap_or(&p).to_string())
                );
                page["updated"] = json!(field("Build Date"));
                page["download_size"] = json!(field("Download Size").map(|s| system::bytes(&s)));
                if page["installed_size"].is_null() {
                    page["installed_size"] =
                        json!(field("Installed Size").map(|s| system::bytes(&s)));
                }
                if page["license"].is_null() {
                    page["license"] = json!(field("Licenses"));
                }
                if page["homepage"].is_null() {
                    page["homepage"] = json!(field("URL"));
                }
            }
        }
        Ok(page)
    }

    /// Other builds of the same program, for the source picker.
    fn versions(&self, id: &str) -> Result<Value> {
        let app = self.find(id)?;
        ensure!(!app.package.is_empty(), "this is no package");
        let found = self.search(&Search {
            query: catalog::stem(&app.package).into(),
            filter: String::new(),
            limit: 200,
        })?;
        let all = found["results"].as_array().into_iter().flatten();
        let same = |v: &Value| v["package"] == app.package.as_str();
        let group = all
            .into_iter()
            .find(|r| same(r) || r["others"].as_array().is_some_and(|o| o.iter().any(same)));
        let mut versions = Vec::new();
        if let Some(group) = group {
            let mut main = group.clone();
            let others = main["others"].take();
            versions.push(main);
            versions.extend(others.as_array().cloned().unwrap_or_default());
        }
        Ok(json!({"versions": versions, "aur_online": found["aur_online"]}))
    }

    /// The PKGBUILD, to read before trusting it.
    fn recipe(&self, id: &str) -> Result<Value> {
        let name = id.strip_prefix("aur:").unwrap_or(id).to_string();
        let found = AurClient::new(aur_url())?
            .details(std::slice::from_ref(&name))
            .context("The AUR cannot be reached.")?;
        let package = found
            .into_iter()
            .next()
            .with_context(|| format!("{name} is not in the AUR"))?;
        let mut url = reqwest::Url::parse(&format!("{}/cgit/aur.git/plain/PKGBUILD", aur_url()))?;
        url.query_pairs_mut()
            .append_pair("h", &package.package_base);
        let text = download(url.as_str(), 1024 * 1024).context("the recipe could not be read")?;
        Ok(json!({"text": String::from_utf8_lossy(&text), "url": url.as_str()}))
    }

    /// A screenshot as a local file. Only addresses the catalogue names.
    fn picture(&self, url: &str) -> Result<Value> {
        let catalog = self.catalog()?;
        ensure!(
            catalog
                .apps
                .iter()
                .any(|a| a.screenshots.iter().any(|s| s.url == url)),
            "unknown picture"
        );
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        url.hash(&mut hash);
        let path = store_cache().join(format!("pictures/{:016x}", hash.finish()));
        if !path.is_file() {
            write_whole(&path, &download(url, MAX_PICTURE)?)?;
        }
        Ok(json!({"path": path}))
    }

    fn installed_apps(&self) -> Result<Value> {
        let (catalog, installed) = (self.catalog()?, self.installed()?);
        let mut cards = Vec::new();
        for own in installed.values() {
            let known = catalog
                .by_package
                .get(&own.name)
                .map(|i| catalog.apps[*i].clone());
            if known.is_none() && own.desktop.is_empty() {
                continue; // libraries and tools are not apps
            }
            let foreign = !catalog.versions.contains_key(&own.name);
            let app = known.unwrap_or_else(|| {
                let known = catalog::editorial().aur.get(&own.name);
                App {
                    id: format!("{}:{}", if foreign { "aur" } else { "pkg" }, own.name),
                    source: if foreign {
                        Source::Aur
                    } else {
                        Source::Official
                    },
                    name: known.map_or_else(|| own.name.clone(), |k| k.name.clone()),
                    ..App::from_package(&own.name, &own.description)
                }
            });
            let mut card = self.card(&app, &catalog, &installed);
            card["installed_size"] = json!(own.size);
            card["installed_at"] = json!(own.installed_at);
            card["removable"] = json!(true);
            card["dependency"] = json!(!own.explicit);
            cards.push(card);
        }
        let disabled = disabled_dmon_apps();
        let parts = catalog.apps.iter().filter(|a| {
            a.source == Source::Dmon
                && !installed.contains_key(&a.package)
                && a.open.is_some()
                && !disabled.contains(&a.id)
        });
        cards.extend(parts.map(|a| self.card(a, &catalog, &installed)));
        let dmon: HashSet<_> = catalog
            .apps
            .iter()
            .filter(|a| a.source == Source::Dmon)
            .map(|a| a.name.as_str())
            .collect();
        let own = system::own_desktop_entries();
        let own = own
            .iter()
            .filter(|e| !dmon.contains(e.name.as_str()))
            .map(local_app);
        cards.extend(own.map(|a| self.card(&a, &catalog, &installed)));
        cards.sort_by_key(|c| c["name"].as_str().unwrap_or_default().to_lowercase());
        Ok(json!({"apps": cards}))
    }

    // ---- updates ----

    fn updates(&self) -> Result<Value> {
        let (catalog, installed) = (self.catalog()?, self.installed()?);
        // checkupdates reads fresh lists into a copy; the system's own stay as they are
        let (system, problem) =
            match system::query("checkupdates", &["--nocolor"], Duration::from_secs(60)) {
                Ok(text) => (text, None),
                Err(error) => (
                    String::new(),
                    Some(
                        error
                            .to_string()
                            .trim_start_matches("==>")
                            .trim()
                            .trim_start_matches("ERROR:")
                            .trim()
                            .to_string(),
                    ),
                ),
            };
        let official: Vec<_> = system
            .lines()
            .filter_map(|l| {
                let mut words = l.split_whitespace();
                let (name, old, _, new) =
                    (words.next()?, words.next()?, words.next()?, words.next()?);
                let app = catalog
                    .by_package
                    .get(name)
                    .map(|i| self.card(&catalog.apps[*i], &catalog, &installed));
                Some(json!({"package": name, "from": old, "to": new, "app": app}))
            })
            .collect();
        let restart = official.iter().any(|u| {
            let name = u["package"].as_str().unwrap_or_default();
            matches!(
                name,
                "linux" | "linux-lts" | "linux-zen" | "systemd" | "glibc" | "mesa"
            ) || name.starts_with("nvidia")
        });
        // -debug packages come and go with the package they belong to
        let foreign: Vec<String> = installed
            .keys()
            .filter(|n| !catalog.versions.contains_key(*n) && !n.ends_with("-debug"))
            .cloned()
            .collect();
        let details = AurClient::new(aur_url()).and_then(|c| c.details(&foreign));
        let online = details.is_ok();
        // One recipe can make several packages, such as a driver and its libraries.
        // They only work at the same version, so they are updated together.
        let mut bases: BTreeMap<String, Vec<AurPackage>> = BTreeMap::new();
        for p in details.unwrap_or_default() {
            bases.entry(p.package_base.clone()).or_default().push(p);
        }
        let aur: Vec<_> = bases
            .into_values()
            .filter_map(|members| {
                let old = |p: &AurPackage| {
                    installed
                        .get(&p.name)
                        .map(|i| i.version.clone())
                        .unwrap_or_default()
                };
                let first = members
                    .iter()
                    .find(|p| system::newer(&p.version, &old(p)))?;
                let app = self.card(&App::from_aur(first.clone()), &catalog, &installed);
                let names: Vec<_> = members.iter().map(|p| &p.name).collect();
                Some(
                    json!({"packages": names, "from": old(first), "to": first.version, "app": app}),
                )
            })
            .collect();
        Ok(
            json!({"system": official, "system_problem": problem, "restart": restart, "aur": aur, "aur_online": online}),
        )
    }

    /// Pure `.application` bundle uninstall for standalone Dmon apps, and disable-toggle
    /// for built-in Dmon shell features. NEVER touches the core `dmon` CLI binary or user data.
    fn dmon_uninstall(&self, id: &str) -> Result<Value> {
        let short = id.strip_prefix("dmon:").unwrap_or(id);
        if catalog::bundle_dir(short).is_some() {
            uninstall_bundle(short)?;
        } else {
            let mut disabled = disabled_dmon_apps();
            disabled.insert(id.to_string());
            save_disabled_dmon_apps(&disabled);
        }
        *lock(&self.catalog) = None;
        say(&json!({"event": "packages"}));
        Ok(json!({"removed": id}))
    }

    /// Pure `.application` bundle install for standalone Dmon apps, and re-enable
    /// for built-in Dmon shell features.
    fn dmon_install(&self, id: &str) -> Result<Value> {
        let short = id.strip_prefix("dmon:").unwrap_or(id);
        if catalog::bundle_dir(short).is_some() {
            install_bundle(short)?;
        } else {
            let mut disabled = disabled_dmon_apps();
            disabled.remove(id);
            save_disabled_dmon_apps(&disabled);
        }
        *lock(&self.catalog) = None;
        say(&json!({"event": "packages"}));
        Ok(json!({"installed": id}))
    }

    fn update_system(&self) -> Result<Value> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let config = config
            .or_else(|| Some(system::home()?.join(".config")))
            .context("HOME is not set")?;
        let script = config.join("sway/dmon-run.sh");
        if script.is_file() {
            detach(Command::new(script).arg("update-window"))?;
            return Ok(json!({"opened": "dmon"}));
        }
        self.queue(jobs::Kind::Upgrade, "System update", vec![], vec![])
    }

    // ---- changing the system ----

    fn plan(&self, packages: &[String]) -> Result<plan::InstallPlan> {
        plan::install(packages, &self.catalog()?.official, &*self.installed()?)
    }

    fn queue(
        &self,
        kind: jobs::Kind,
        title: &str,
        packages: Vec<String>,
        reviewed: Vec<String>,
    ) -> Result<Value> {
        let job = jobs::enqueue(&self.jobs, kind, title, packages, reviewed)?;
        jobs::start_worker()?;
        Ok(json!({"job": job}))
    }

    fn title(&self, wanted: &Packages) -> String {
        if wanted.title.trim().is_empty() {
            wanted.packages.join(", ")
        } else {
            wanted.title.trim().into()
        }
    }

    fn install(&self, wanted: Packages) -> Result<Value> {
        let plan = self.plan(&wanted.packages)?;
        ensure!(
            plan.official + plan.aur > 0,
            "everything is installed already"
        );
        ensure!(
            plan.setup.is_empty(),
            "AUR apps need a one-time setup first: {}",
            plan.setup.join(", ")
        );
        self.queue(
            jobs::Kind::Install,
            &self.title(&wanted),
            wanted.packages,
            plan.changes(),
        )
    }

    fn remove(&self, wanted: Packages) -> Result<Value> {
        let plan = plan::remove(&wanted.packages, &*self.installed()?)?;
        if let Some(reason) = plan.blocked {
            bail!(reason);
        }
        let reviewed = plan.removes.into_iter().map(|r| r.name).collect();
        self.queue(
            jobs::Kind::Remove,
            &self.title(&wanted),
            wanted.packages,
            reviewed,
        )
    }

    fn open(&self, id: &str) -> Result<Value> {
        if disabled_dmon_apps().contains(id) {
            bail!("This app is uninstalled. Install it from Dmon apps first.");
        }
        let mut app = self.find(id)?;
        let installed = self.installed()?;
        if let Some(entry) = installed
            .get(&app.package)
            .and_then(|own| main_entry(&app, own))
        {
            app.adopt(entry);
        }
        if let Some(command) = &app.open {
            detach(Command::new(&command[0]).args(&command[1..]))?;
            return Ok(json!({}));
        }
        let desktop = app
            .desktop_id
            .as_deref()
            .context("this app has no window to open")?;
        ensure!(
            !desktop.starts_with('-') && !desktop.contains('/'),
            "invalid desktop entry"
        );
        // The Hub's own Play button applies GameMode, the GPU choice and the overlay.
        if app.categories.iter().any(|c| c == "games")
            && let Some(hub) = self
                .catalog()?
                .apps
                .iter()
                .find(|a| a.id == "dmon:gaming")
                .and_then(|a| a.open.clone())
        {
            // a Dmon from before `gaming show` opens the Hub without a page
            let mut asked = Command::new(&hub[0]);
            asked
                .args(&hub[1..])
                .args(["show", "--help"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let mut command = Command::new(&hub[0]);
            command.args(&hub[1..]);
            if asked.status().is_ok_and(|s| s.success()) {
                command.args(["show", desktop]);
            }
            detach(&mut command)?;
            return Ok(json!({"opened": "gaming"}));
        }
        detach(Command::new("gtk-launch").arg(desktop))?;
        Ok(json!({}))
    }
}

fn detach(command: &mut Command) -> Result<()> {
    use std::os::unix::process::CommandExt;
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot start {}", command.get_program().to_string_lossy()))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn local_app(entry: &system::DesktopEntry) -> App {
    let mut app = App {
        id: format!("local:{}", entry.id),
        source: Source::Local,
        ..App::default()
    };
    app.adopt(entry);
    app
}

/// A package can bring several desktop entries: the one the catalogue names,
/// else the one that is called like the package.
fn main_entry<'a>(app: &App, own: &'a Installed) -> Option<&'a system::DesktopEntry> {
    let named = own
        .desktop
        .iter()
        .find(|e| Some(&e.id) == app.desktop_id.as_ref());
    let stem = catalog::stem(&own.name);
    named
        .or_else(|| {
            own.desktop
                .iter()
                .find(|e| e.id.trim_end_matches(".desktop") == stem)
        })
        .or_else(|| own.desktop.first())
}

fn suggest(query: &str, catalog: &Catalog) -> Option<String> {
    use archon_resolver::suggest::{PackageRef, suggest};
    let known = catalogue_names(catalog);
    let candidates: Vec<_> = known
        .into_iter()
        .map(|name| PackageRef {
            name,
            source: String::new(),
            repo: None,
        })
        .collect();
    suggest(
        &query.trim().to_lowercase().replace(' ', "-"),
        &candidates,
        1,
    )
    .pop()
    .map(|s| s.pkg.name)
}

fn catalogue_names(catalog: &Catalog) -> Vec<String> {
    catalog
        .by_package
        .keys()
        .cloned()
        .chain(catalog::editorial().aur.keys().cloned())
        .collect()
}

fn build(
    components: Vec<appstream::Component>,
    official: OfficialRepos,
    popularity: &Popularity,
) -> Catalog {
    let versions: HashMap<_, _> = official
        .search("")
        .into_iter()
        .map(|p| {
            let repo = match &p.source {
                archon_types::PackageSource::Official { repo } => repo.clone(),
                _ => String::new(),
            };
            (p.name.clone(), (p.version.to_string(), repo))
        })
        .collect();
    let mut apps: Vec<App> = catalog::dmon(|package| versions.contains_key(package));
    let dmon: HashSet<String> = apps
        .iter()
        .map(|a| a.package.clone())
        .filter(|p| !p.is_empty())
        .collect();
    apps.extend(
        components
            .into_iter()
            // The catalogue can be older than the repositories.
            .filter(|c| versions.contains_key(&c.package) && !dmon.contains(&c.package))
            .map(|c| {
                let popularity = popularity.0.get(&c.package).copied().unwrap_or(0.0);
                App {
                    popularity,
                    ..App::from(c)
                }
            }),
    );
    let mut by_id = HashMap::new();
    let mut by_package: HashMap<String, usize> = HashMap::new();
    // One package, several apps: the one named like the package stands for it.
    let distance = |app: &App| {
        let stem = catalog::stem(&app.package).to_lowercase();
        let own = app.id.to_lowercase().contains(&stem) || app.name.to_lowercase() == stem;
        (!own, app.name.len())
    };
    for (at, app) in apps.iter().enumerate() {
        by_id.entry(app.id.clone()).or_insert(at);
        if !app.package.is_empty() {
            let best = by_package.entry(app.package.clone()).or_insert(at);
            if distance(app) < distance(&apps[*best]) {
                *best = at;
            }
        }
    }
    Catalog {
        apps,
        by_id,
        by_package,
        official,
        versions,
    }
}

fn dmon_state_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| system::home().map(|h| h.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("dmon")
}

fn disabled_dmon_apps() -> HashSet<String> {
    let path = dmon_state_dir().join("disabled-apps.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<HashSet<String>>(&s).ok())
        .unwrap_or_default()
}

fn save_disabled_dmon_apps(set: &HashSet<String>) {
    let dir = dmon_state_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(json) = serde_json::to_string_pretty(set) {
        let _ = write_whole(&dir.join("disabled-apps.json"), json.as_bytes());
    }
}

#[derive(Default, Deserialize)]
struct BundleManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    binaries: Vec<String>,
    #[serde(default)]
    desktop: Option<String>,
    #[serde(default)]
    icons: Vec<String>,
}

pub(crate) struct BundleSummary {
    pub short_id: String,
    pub name: String,
    pub version: String,
}

/// Maps `dmon-notes`, `dmon:notes`, or `notes` to `"notes"` if a matching `.application` bundle exists.
pub(crate) fn bundle_short_id(name: &str) -> Option<String> {
    let short = name
        .strip_prefix("dmon:")
        .or_else(|| name.strip_prefix("dmon-"))
        .unwrap_or(name);
    catalog::bundle_dir(short).map(|_| short.to_string())
}

pub(crate) fn bundle_summary(short: &str) -> Option<BundleSummary> {
    let dir = catalog::bundle_dir(short)?;
    let manifest = read_bundle_manifest(&dir).unwrap_or_default();
    Some(BundleSummary {
        short_id: short.to_string(),
        name: if manifest.name.is_empty() {
            format!("dmon-{short}")
        } else {
            manifest.name
        },
        version: if manifest.version.is_empty() {
            "0.1.0".into()
        } else {
            manifest.version
        },
    })
}

pub(crate) fn is_bundle_installed(short: &str) -> bool {
    let id = format!("dmon:{short}");
    if disabled_dmon_apps().contains(&id) {
        return false;
    }
    let Some(bundle) = catalog::bundle_dir(short) else {
        return false;
    };
    let Some(home) = system::home() else {
        return false;
    };
    let files = bundle_files(&bundle);
    !files.binaries.is_empty()
        && files
            .binaries
            .iter()
            .all(|b| home.join(".local/bin").join(b).is_file())
}

pub(crate) fn install_bundle(short: &str) -> Result<BundleSummary> {
    let bundle = catalog::bundle_dir(short)
        .with_context(|| format!("Dmon application bundle not found for {short}"))?;
    let home = system::home().context("HOME is not set")?;
    let files = bundle_files(&bundle);
    let bin_dir = home.join(".local/bin");
    std::fs::create_dir_all(&bin_dir)?;
    for name in &files.binaries {
        if name == "dmon" {
            continue;
        }
        let src = bundle.join("bin").join(name);
        if src.is_file() {
            let dest = bin_dir.join(name);
            std::fs::copy(&src, &dest).with_context(|| format!("failed to install {name}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))?;
            }
        }
    }
    let apps_dir = home.join(".local/share/applications");
    std::fs::create_dir_all(&apps_dir)?;
    for name in &files.desktops {
        let src = bundle.join("share/applications").join(name);
        if src.is_file() {
            let dest = apps_dir.join(name);
            std::fs::copy(&src, &dest).with_context(|| format!("failed to install {name}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644))?;
            }
        }
    }
    let icons_root = home.join(".local/share/icons");
    for rel in &files.icons {
        let src = bundle.join("share/icons").join(rel);
        if src.is_file() {
            let dest = icons_root.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(&src, &dest).with_context(|| format!("failed to install icon {rel}"))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o644))?;
            }
        }
    }
    refresh_desktop_caches(&home);
    let mut disabled = disabled_dmon_apps();
    disabled.remove(&format!("dmon:{short}"));
    save_disabled_dmon_apps(&disabled);
    bundle_summary(short).context("bundle summary missing")
}

pub(crate) fn uninstall_bundle(short: &str) -> Result<BundleSummary> {
    let bundle = catalog::bundle_dir(short)
        .with_context(|| format!("Dmon application bundle not found for {short}"))?;
    let home = system::home().context("HOME is not set")?;
    let files = bundle_files(&bundle);
    for name in &files.binaries {
        if name == "dmon" {
            continue;
        }
        let path = home.join(".local/bin").join(name);
        if path.exists() || path.is_symlink() {
            let _ = std::fs::remove_file(&path);
        }
    }
    for name in &files.desktops {
        let path = home.join(".local/share/applications").join(name);
        if path.exists() || path.is_symlink() {
            let _ = std::fs::remove_file(&path);
        }
    }
    for rel in &files.icons {
        let path = home.join(".local/share/icons").join(rel);
        if path.exists() || path.is_symlink() {
            let _ = std::fs::remove_file(&path);
        }
    }
    refresh_desktop_caches(&home);
    let mut disabled = disabled_dmon_apps();
    disabled.insert(format!("dmon:{short}"));
    save_disabled_dmon_apps(&disabled);
    bundle_summary(short).context("bundle summary missing")
}

struct BundleFiles {
    binaries: Vec<String>,
    desktops: Vec<String>,
    icons: Vec<String>,
}

fn read_bundle_manifest(bundle: &Path) -> Option<BundleManifest> {
    let text = std::fs::read_to_string(bundle.join("manifest.json")).ok()?;
    serde_json::from_str(&text).ok()
}

fn safe_rel(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('/') && !name.contains("..") && !name.contains('\\')
}

fn collect_relative_files(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_relative_files(root, &path, out);
        } else if path.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}

fn bundle_files(bundle: &Path) -> BundleFiles {
    if let Some(m) = read_bundle_manifest(bundle) {
        let mut binaries: Vec<String> = m.binaries.into_iter().filter(|s| safe_rel(s)).collect();
        let mut desktops: Vec<String> = m.desktop.into_iter().filter(|s| safe_rel(s)).collect();
        let mut icons: Vec<String> = m.icons.into_iter().filter(|s| safe_rel(s)).collect();
        if !binaries.is_empty() || !desktops.is_empty() || !icons.is_empty() {
            binaries.sort();
            binaries.dedup();
            desktops.sort();
            desktops.dedup();
            icons.sort();
            icons.dedup();
            return BundleFiles {
                binaries,
                desktops,
                icons,
            };
        }
    }
    let mut binaries = Vec::new();
    let mut desktops = Vec::new();
    let mut icons = Vec::new();
    collect_relative_files(&bundle.join("bin"), &bundle.join("bin"), &mut binaries);
    collect_relative_files(
        &bundle.join("share/applications"),
        &bundle.join("share/applications"),
        &mut desktops,
    );
    collect_relative_files(
        &bundle.join("share/icons"),
        &bundle.join("share/icons"),
        &mut icons,
    );
    BundleFiles {
        binaries,
        desktops,
        icons,
    }
}

fn refresh_desktop_caches(home: &Path) {
    let _ = Command::new("update-desktop-database")
        .arg(home.join(".local/share/applications"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new("gtk-update-icon-cache")
        .args(["-f", "-t"])
        .arg(home.join(".local/share/icons/hicolor"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_banner_takes_turns_and_starts_with_what_is_missing() {
        let card =
            |name: &str, installed: Option<&str>| json!({"package": name, "installed": installed});
        let arch = [
            card("firefox", Some("1")),
            card("vlc", None),
            card("gimp", None),
        ];
        let aur = [card("google-chrome", Some("1")), card("spotify", None)];
        let shown: Vec<_> = banner(&arch, &aur)
            .iter()
            .map(|c| c["package"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            shown,
            ["vlc", "spotify", "gimp", "google-chrome", "firefox"]
        );
        assert!(banner(&[], &[]).is_empty());
    }
}
