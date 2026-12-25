//! Installs and removals that outlive the window that asked for them.
//!
//! Each job is a directory with `job.json` and `log`. One detached worker at a
//! time runs the queue: it starts the ordinary `archon` command in a terminal of
//! its own, so resolution, sandboxing and the signed handoff are the same as on
//! the command line. Polkit asks for the password; this process never sees it.
use std::collections::HashSet;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::telemetry::{Event, Receiver};
use crate::transaction_state::ProcessIdentity;
use crate::tui::pacman::terminal::NativeTerminal;

const KEEP: usize = 200;
const MAX_LOG: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Install,
    Remove,
    Upgrade,
    /// Installs the root-owned helper AUR packages need.
    Setup,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
    /// The computer or the worker stopped in the middle.
    Interrupted,
}

impl Status {
    pub fn ended(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Queued,
    Resolve,
    Password,
    Download,
    Fetch,
    Build,
    Install,
    Finish,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Changes with every question, so an answer cannot reach the next one.
    pub id: u32,
    pub text: String,
    /// "yes_no" or "number"
    pub kind: String,
    pub default: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub kind: Kind,
    pub title: String,
    pub packages: Vec<String>,
    /// Every package the reviewed plan installs or removes.
    pub reviewed: Vec<String>,
    pub status: Status,
    pub stage: Stage,
    pub detail: String,
    /// Absent while building: a compiler cannot say how far it is.
    pub fraction: Option<f64>,
    pub bytes_per_second: Option<u64>,
    /// An AUR package was built; what pacman does now installs it.
    #[serde(default)]
    pub built: bool,
    /// pacman is changing the system; stopping now could break it.
    pub changing: bool,
    pub question: Option<Question>,
    pub error: Option<Failure>,
    /// Packages pacman has already put in place or taken away.
    pub changed: Vec<String>,
    pub created_at: u64,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
    pub worker: Option<ProcessIdentity>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub fn root() -> Result<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(super::system::home()?.join(".local/state")))
        .context("HOME is not set")?;
    let root = state.join("archon/store/jobs");
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&root)?;
    Ok(root)
}

fn directory(root: &Path, id: &str) -> Result<PathBuf> {
    ensure!(
        !id.is_empty()
            && id.len() < 64
            && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "invalid job id"
    );
    Ok(root.join(id))
}

fn save(root: &Path, job: &Job) -> Result<()> {
    let directory = directory(root, &job.id)?;
    let mut file = tempfile::NamedTempFile::new_in(&directory)?;
    serde_json::to_writer(&mut file, job)?;
    file.persist(directory.join("job.json"))?;
    Ok(())
}

fn alive(worker: Option<&ProcessIdentity>) -> bool {
    worker.is_some_and(|w| ProcessIdentity::read(w.pid).ok().flatten().as_ref() == Some(w))
}

pub fn load(root: &Path, id: &str) -> Result<Job> {
    let text =
        std::fs::read(directory(root, id)?.join("job.json")).context("there is no such job")?;
    let mut job: Job = serde_json::from_slice(&text)?;
    if job.status == Status::Running && !alive(job.worker.as_ref()) {
        job.status = Status::Interrupted;
        job.question = None;
        job.error = Some(Failure {
            code: "interrupted".into(),
            message:
                "It stopped before it was finished. Nothing is running any more; you can try again."
                    .into(),
        });
    }
    Ok(job)
}

/// Oldest first.
pub fn list(root: &Path) -> Vec<Job> {
    let mut jobs: Vec<_> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| load(root, e.file_name().to_str()?).ok())
        .collect();
    jobs.sort_by(|a, b| a.id.cmp(&b.id));
    jobs
}

pub fn log(root: &Path, id: &str) -> Result<String> {
    let bytes = std::fs::read(directory(root, id)?.join("log")).unwrap_or_default();
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn enqueue(
    root: &Path,
    kind: Kind,
    title: &str,
    packages: Vec<String>,
    reviewed: Vec<String>,
) -> Result<Job> {
    crate::commands::install::validate_package_names(&packages)?;
    // Pressing the button twice must not install twice.
    if let Some(same) = list(root)
        .into_iter()
        .find(|j| !j.status.ended() && j.kind == kind && j.packages == packages)
    {
        return Ok(same);
    }
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let job = Job {
        // sorts by time; the process id keeps two clients apart
        id: format!("{:020}-{}", since.as_nanos(), std::process::id()),
        kind,
        title: title.chars().take(120).collect(),
        packages,
        reviewed,
        status: Status::Queued,
        stage: Stage::Queued,
        detail: String::new(),
        fraction: None,
        bytes_per_second: None,
        built: false,
        changing: false,
        question: None,
        error: None,
        changed: Vec::new(),
        created_at: since.as_secs(),
        started_at: None,
        finished_at: None,
        worker: None,
    };
    std::fs::create_dir(directory(root, &job.id)?)?;
    save(root, &job)?;
    Ok(job)
}

/// Starts the worker in a session of its own. A second worker waits for the
/// first and then finds the queue empty.
pub fn start_worker() -> Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["store", "work"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    let mut child = command.spawn().context("cannot start the install worker")?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

pub fn cancel(root: &Path, id: &str) -> Result<()> {
    let job = load(root, id)?;
    ensure!(!job.status.ended(), "this has already ended");
    ensure!(
        !job.changing,
        "pacman is changing the system; stopping now could break it"
    );
    std::fs::write(directory(root, id)?.join("cancel"), "")?;
    Ok(())
}

pub fn answer(root: &Path, id: &str, question: u32, text: &str) -> Result<()> {
    let job = load(root, id)?;
    ensure!(
        job.question.as_ref().is_some_and(|q| q.id == question),
        "this question is no longer open"
    );
    ensure!(
        !text.is_empty()
            && text.len() <= 32
            && text
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" ,-^".contains(&c)),
        "invalid answer"
    );
    let directory = directory(root, id)?;
    let mut file = tempfile::NamedTempFile::new_in(&directory)?;
    write!(file, "{question} {text}")?;
    file.persist(directory.join("answer"))?;
    Ok(())
}

// ---- reading what the programs print -------------------------------------------------

/// Text without colours and cursor movement.
fn plain(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']') => while chars.next().is_some_and(|c| c != '\u{7}' && c != '\u{1b}') {},
                _ => {}
            },
            c if c.is_control() => {}
            c => clean.push(c),
        }
    }
    clean
}

#[derive(Debug, PartialEq)]
enum Ask {
    /// The person has already said yes to exactly this.
    Yes,
    Person(Question),
}

/// Follows one job from the text and events of its program.
struct Follow<'a> {
    job: &'a mut Job,
    tail: Vec<u8>,
    recent: Vec<String>,
    total: f64,
    downloads: f64,
    expected: HashSet<String>,
    /// pacman listed a package that was not in the reviewed plan.
    surprise: Vec<String>,
    asked: u32,
}

impl<'a> Follow<'a> {
    fn new(job: &'a mut Job) -> Self {
        let expected = job.reviewed.iter().chain(&job.packages).cloned().collect();
        Self {
            job,
            tail: Vec::new(),
            recent: Vec::new(),
            total: 1.0,
            downloads: 0.0,
            expected,
            surprise: Vec::new(),
            asked: 0,
        }
    }

    fn stage(&mut self, stage: Stage, detail: impl Into<String>) {
        if self.job.stage != stage {
            self.job.bytes_per_second = None;
        }
        self.job.built |= stage == Stage::Build;
        self.job.stage = stage;
        self.job.detail = detail.into();
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Stage(label) => {
                self.job.fraction = None;
                let after = |verb: &str| label.strip_prefix(verb).map(str::to_string);
                if label == "Review install plan" {
                    self.stage(Stage::Resolve, "");
                } else if label == "Native package transaction"
                    || label.starts_with("Install built archive")
                {
                    (self.downloads, self.total) = (0.0, 1.0);
                    self.stage(Stage::Password, "");
                } else if let Some(name) = after("Building ") {
                    self.stage(Stage::Build, name);
                } else if let Some(name) = ["Cloning ", "Refreshing ", "Updating ", "Fetching "]
                    .into_iter()
                    .find_map(after)
                {
                    self.stage(Stage::Fetch, name.trim_end_matches(" (fast-forward only)"));
                }
            }
            Event::Transfer { rate, .. } => self.job.bytes_per_second = Some(rate),
            Event::Package { .. } | Event::Plan { .. } | Event::Activity(_) => {}
        }
    }

    /// Takes new output and returns it cleaned, for the log.
    fn output(&mut self, bytes: &[u8]) -> String {
        self.tail.extend_from_slice(bytes);
        let mut lines = String::new();
        while let Some(end) = self.tail.iter().position(|b| matches!(b, b'\n' | b'\r')) {
            let raw: Vec<u8> = self.tail.drain(..=end).collect();
            let line = plain(&String::from_utf8_lossy(&raw));
            let line = line.trim_end();
            if !line.is_empty() {
                self.line(line);
                lines.push_str(line);
                lines.push('\n');
            }
        }
        // A program that never ends its line must not fill the memory.
        if self.tail.len() > 1 << 20 {
            self.tail.clear();
        }
        lines
    }

    fn line(&mut self, line: &str) {
        self.recent.push(line.to_string());
        if self.recent.len() > 400 {
            self.recent.drain(..200);
        }
        // Text a build prints cannot pretend to be pacman.
        if matches!(self.job.stage, Stage::Fetch | Stage::Build) {
            return;
        }
        let word = |verb: &str| {
            line.strip_prefix(verb)
                .and_then(|l| l.strip_suffix("..."))
                .map(str::to_string)
        };
        if let Some((count, names)) = line
            .strip_prefix("Packages (")
            .and_then(|l| l.split_once(')'))
        {
            self.total = count.parse::<f64>().unwrap_or(1.0).max(1.0);
            let expected = &self.expected;
            // name-version-release
            let known = |entry: &str| {
                let mut parts = entry.rsplitn(3, '-');
                let (_, _, name) = (parts.next(), parts.next(), parts.next());
                name.is_some_and(|n| expected.contains(n))
            };
            self.surprise = names
                .split_whitespace()
                .filter(|e| !e.starts_with('[') && !known(e))
                .map(str::to_string)
                .collect();
        } else if line == "resolving dependencies..."
            || line == "loading packages..."
            || line == "checking dependencies..."
        {
            // The password was accepted: pacman runs.
            self.stage(Stage::Resolve, "");
        } else if line.starts_with(":: Synchronizing") {
            self.stage(Stage::Download, "package lists");
        } else if line.starts_with(":: Retrieving packages") {
            self.stage(Stage::Download, "");
            self.job.fraction = Some(0.0);
        } else if let Some(name) = line
            .trim()
            .strip_suffix(" downloading...")
            .filter(|_| self.job.stage == Stage::Download)
        {
            self.downloads += 1.0;
            self.job.detail = name.to_string();
            self.job.fraction = Some(0.6 * (self.downloads / self.total).min(1.0));
        } else if line.starts_with(":: Processing package changes") {
            self.stage(Stage::Install, "");
            self.job.changing = true;
        } else if let Some(name) = [
            "installing ",
            "upgrading ",
            "reinstalling ",
            "downgrading ",
            "removing ",
        ]
        .into_iter()
        .find_map(word)
        {
            // `pacman -Rs` prints no heading before it starts
            self.job.changing = true;
            self.job.changed.push(name.clone());
            self.stage(Stage::Install, name);
            self.job.fraction =
                Some(0.6 + 0.35 * (self.job.changed.len() as f64 / self.total).min(1.0));
        } else if line.starts_with(":: Running post-transaction hooks") {
            self.stage(Stage::Finish, "");
            self.job.fraction = Some(0.95);
        }
    }

    /// The question the program waits at, if it does.
    fn asks(&mut self) -> Option<Ask> {
        if matches!(self.job.stage, Stage::Fetch | Stage::Build) {
            return None;
        }
        let line = plain(&String::from_utf8_lossy(&self.tail));
        let line = line.trim();
        let (kind, default) = if line.ends_with("[Y/n]") {
            ("yes_no", "y")
        } else if line.ends_with("[y/N]") {
            ("yes_no", "n")
        } else if line.starts_with("Enter a ") && line.ends_with("):") {
            (
                "number",
                line.rsplit_once("default=")
                    .map_or("1", |d| d.1.trim_end_matches("):")),
            )
        } else {
            return None;
        };
        let text = line
            .trim_start_matches(":: ")
            .trim_end_matches("[Y/n]")
            .trim_end_matches("[y/N]")
            .trim();
        let reviewed =
            text == "Proceed with installation?" || text == "Do you want to remove these packages?";
        if reviewed && self.surprise.is_empty() {
            return Some(Ask::Yes);
        }
        let text = if reviewed {
            format!(
                "This also changes packages that were not in the plan: {}. Continue?",
                self.surprise.join(", ")
            )
        } else if kind == "number" {
            // the choices are the lines above the prompt
            let from = self
                .recent
                .iter()
                .rposition(|l| l.starts_with(":: "))
                .unwrap_or(0);
            format!("{}\n{text}", self.recent[from..].join("\n"))
        } else {
            text.to_string()
        };
        self.asked += 1;
        Some(Ask::Person(Question {
            id: self.asked,
            text,
            kind: kind.into(),
            default: default.into(),
        }))
    }
}

/// Why it failed, in words a person can act on.
fn explain(kind: Kind, text: &str) -> Failure {
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    let (code, message) = if has(&[
        "Request dismissed",
        "Not authorized",
        "Authentication failed",
    ]) {
        (
            "password",
            "The password was not given, so nothing was changed.",
        )
    } else if has(&["No authentication agent", "polkit-agent-helper"]) {
        (
            "no_agent",
            "This desktop has no password window running, so the change could not be approved.",
        )
    } else if has(&["unable to lock database"]) {
        (
            "busy",
            "Another program is installing or updating software. Try again when it has finished.",
        )
    } else if has(&[
        "package helper needs an update",
        "helper is not securely installed",
        "installation helper",
    ]) {
        (
            "helper",
            "AUR apps need a one-time setup on this computer before they can be installed.",
        )
    } else if has(&["Build stage failed"])
        && has(&[
            "dial tcp",
            "Could not resolve host",
            "Temporary failure in name resolution",
            "failed to lookup address",
            "EAI_AGAIN",
            "ENOTFOUND",
        ])
    {
        (
            "offline_build",
            "Its AUR recipe downloads more files while it builds. Archon builds apps without internet to keep you safe, so this one cannot be built. If the AUR has a version ending in -bin, install that one.",
        )
    } else if has(&["The requested URL returned error: 404"]) {
        (
            "outdated",
            "The package lists are out of date. Update the system, then install again.",
        )
    } else if has(&[
        "failed retrieving file",
        "Could not resolve host",
        "Operation too slow",
    ]) {
        (
            "network",
            "The download did not finish. Check your connection, then try again.",
        )
    } else if has(&[
        "not enough free disk space",
        "No space left on device",
        "free disk space",
    ]) {
        ("disk", "There is not enough free disk space.")
    } else if has(&["breaks dependency", "could not satisfy dependencies"]) {
        ("needed", "Another package needs this, so pacman refused.")
    } else if has(&["conflicting files", "are in conflict"]) {
        ("conflict", "It conflicts with something already installed.")
    } else if has(&["Fetch stage failed", "Cloning", "Refreshing"]) && has(&["failed ("])
        || has(&["Fetch stage failed"])
    {
        ("fetch", "The sources could not be downloaded.")
    } else if has(&["Build stage failed"]) {
        ("build", "The app could not be built from its AUR recipe.")
    } else if has(&["AUR RPC", "network deadline"]) {
        ("aur", "The AUR could not be reached.")
    } else {
        (
            "failed",
            if kind == Kind::Remove {
                "It could not be removed."
            } else {
                "It could not be installed."
            },
        )
    };
    Failure {
        code: code.into(),
        message: message.into(),
    }
}

// ---- the worker ----------------------------------------------------------------------

fn command(job: &Job) -> Result<Command> {
    let own = std::env::current_exe()?;
    let mut arguments: Vec<String> = match job.kind {
        Kind::Install => vec!["install".into(), "--yes".into(), "--".into()],
        Kind::Remove => vec!["remove".into(), "--yes".into(), "--".into()],
        Kind::Upgrade => vec!["upgrade".into(), "--yes".into()],
        Kind::Setup => vec!["setup-helper".into()],
    };
    arguments.extend(job.packages.iter().cloned());
    let inhibit = Path::new("/usr/bin/systemd-inhibit");
    let mut command = if inhibit.is_file() && std::env::var_os("ARCHON_STORE_TEST").is_none() {
        let mut command = Command::new(inhibit);
        command
            .args([
                "--what=sleep:shutdown:handle-lid-switch",
                "--who=Archon",
                "--why=Installing software",
                "--",
            ])
            .arg(own);
        command
    } else {
        Command::new(own)
    };
    command
        .args(arguments)
        .env(crate::elevate::ELEVATE, "pkexec")
        // the full-screen terminal view is not wanted here
        .env("ARCHON_INSIDE_PANE", "1")
        .env("LC_ALL", "C.UTF-8")
        .env("NO_COLOR", "1");
    Ok(command)
}

pub fn work() -> Result<()> {
    let root = root()?;
    let lock = File::create(root.join("lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut failed = HashSet::new();
    while let Some(mut job) = list(&root)
        .into_iter()
        .find(|j| j.status == Status::Queued && !failed.contains(&j.id))
    {
        if let Err(error) = run(&root, &mut job) {
            job.status = Status::Failed;
            job.question = None;
            job.changing = false;
            job.finished_at = Some(now());
            job.error = Some(Failure {
                code: "failed".into(),
                message: format!("{error:#}"),
            });
            // a job that cannot even be saved must not be tried for ever
            failed.insert(job.id.clone());
            let _ = save(&root, &job);
        }
        notify(&job);
    }
    let ended: Vec<_> = list(&root)
        .into_iter()
        .filter(|j| j.status.ended())
        .collect();
    for old in ended.iter().rev().skip(KEEP) {
        std::fs::remove_dir_all(directory(&root, &old.id)?)?;
    }
    Ok(())
}

fn notify(job: &Job) {
    if std::env::var_os("ARCHON_STORE_TEST").is_some() {
        return;
    }
    let what = &job.title;
    let (title, text) = match (job.status, job.kind) {
        (Status::Done, Kind::Install) => (format!("{what} is ready"), String::new()),
        (Status::Done, Kind::Remove) => (format!("{what} was removed"), String::new()),
        (Status::Done, Kind::Upgrade) => ("The system is up to date".into(), String::new()),
        (Status::Failed, _) => (
            format!("{what} did not finish"),
            job.error
                .as_ref()
                .map(|e| e.message.clone())
                .unwrap_or_default(),
        ),
        _ => return,
    };
    let _ = Command::new("notify-send")
        .args([
            "-a",
            "Archon",
            "-i",
            "system-software-install",
            "--",
            &title,
            &text,
        ])
        .status();
}

fn run(root: &Path, job: &mut Job) -> Result<()> {
    let directory = directory(root, &job.id)?;
    let cancel = directory.join("cancel");
    job.worker = Some(ProcessIdentity::current()?);
    job.started_at = Some(now());
    if cancel.exists() {
        job.status = Status::Cancelled;
        job.finished_at = Some(now());
        return save(root, job);
    }
    job.status = Status::Running;
    job.stage = Stage::Resolve;
    save(root, job)?;

    let mut command = command(job)?;
    let events = Receiver::attach(&mut command)?;
    // Very wide: pacman folds its package list at the edge of the terminal.
    let mut terminal = NativeTerminal::start(&mut command, 50, 4000)?;
    let mut log = File::create(directory.join("log"))?;
    let (mut written, mut stopping, mut answered) = (0u64, None::<Instant>, false);
    let mut saved = serde_json::to_vec(&*job)?;
    let mut follow = Follow::new(job);
    let status = loop {
        let ended = terminal.child.try_wait()?;
        events.drain(|event| follow.event(event));
        let mut text = String::new();
        let mut quiet = true;
        terminal.drain_with(|bytes| {
            quiet = false;
            text.push_str(&follow.output(bytes));
        })?;
        if !quiet {
            answered = false;
        }
        if written < MAX_LOG {
            log.write_all(text.as_bytes())?;
            written += text.len() as u64;
        }
        if let Some(status) = ended {
            break status;
        }
        if terminal.private_input() && stopping.is_none() {
            // pkexec fell back to asking in the terminal: nobody can answer there
            follow.recent.push("No authentication agent".into());
            terminal.write(b"\x03")?;
            stopping = Some(Instant::now());
        }
        if follow.job.question.is_none() && !answered && quiet && stopping.is_none() {
            match follow.asks() {
                Some(Ask::Yes) => {
                    terminal.write(b"y\n")?;
                    answered = true;
                }
                Some(Ask::Person(question)) => follow.job.question = Some(question),
                None => {}
            }
        }
        if let Some(question) = follow.job.question.clone()
            && let Ok(answer) = std::fs::read_to_string(directory.join("answer"))
        {
            std::fs::remove_file(directory.join("answer"))?;
            if let Some((id, text)) = answer.split_once(' ')
                && id == question.id.to_string()
            {
                terminal.write(format!("{text}\n").as_bytes())?;
                follow.job.question = None;
                answered = true;
            }
        }
        match stopping {
            None if cancel.exists() && !follow.job.changing => {
                follow.job.question = None;
                // Ctrl+C reaches pacman too, although it runs as root
                terminal.write(b"\x03")?;
                stopping = Some(Instant::now());
            }
            Some(since) if since.elapsed() > Duration::from_secs(8) && !follow.job.changing => {
                // the program leads its own group; root's processes are not ours to kill
                unsafe { libc::kill(-(terminal.child.id() as libc::pid_t), libc::SIGTERM) };
            }
            _ => {}
        }
        let state = serde_json::to_vec(&*follow.job)?;
        if state != saved {
            save(root, follow.job)?;
            saved = state;
        }
        std::thread::sleep(Duration::from_millis(if quiet { 60 } else { 5 }));
    };
    let rest = follow.output(b"\n");
    log.write_all(rest.as_bytes())?;
    let recent = follow.recent.join("\n");
    job.changing = false;
    job.question = None;
    job.bytes_per_second = None;
    job.finished_at = Some(now());
    if status.success() {
        match missing(job) {
            None => {
                job.status = Status::Done;
                job.stage = Stage::Finish;
                job.fraction = Some(1.0);
            }
            Some(message) => {
                job.status = Status::Failed;
                job.error = Some(Failure {
                    code: "not_applied".into(),
                    message,
                });
            }
        }
    } else if cancel.exists() {
        job.status = Status::Cancelled;
    } else {
        job.status = Status::Failed;
        job.error = Some(explain(job.kind, &recent));
    }
    save(root, job)
}

/// Success is what the package database says, not an exit code.
fn missing(job: &Job) -> Option<String> {
    if !matches!(job.kind, Kind::Install | Kind::Remove) {
        return None;
    }
    let installed =
        super::system::installed(Path::new(&crate::commands::install::local_dir())).ok()?;
    let wrong: Vec<_> = job
        .packages
        .iter()
        .filter(|p| installed.contains_key(*p) != (job.kind == Kind::Install))
        .cloned()
        .collect();
    (!wrong.is_empty()).then(|| {
        let state = if job.kind == Kind::Install {
            "not installed"
        } else {
            "still installed"
        };
        format!(
            "{} {state} although the command ended normally.",
            wrong.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(root: &Path, kind: Kind, packages: &[&str], reviewed: &[&str]) -> Job {
        let own = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        enqueue(root, kind, "App", own(packages), own(reviewed)).unwrap()
    }

    #[test]
    fn follows_pacman_and_confirms_only_the_reviewed_plan() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path(), Kind::Install, &["vlc"], &["vlc", "libvlc"]);
        let mut follow = Follow::new(&mut job);
        follow.event(Event::Stage("Native package transaction".into()));
        assert_eq!(follow.job.stage, Stage::Password);
        follow.output(b"resolving dependencies...\r\nPackages (2) libvlc-3.0-1  vlc-3.0.21-9\r\n\r\n:: Proceed with installation? [Y/n] ");
        assert_eq!(follow.asks(), Some(Ask::Yes));
        follow.output(b"y\r\n:: Retrieving packages...\r\n vlc-3.0.21-9-x86_64 downloading...\r\n");
        assert_eq!(follow.job.stage, Stage::Download);
        assert!((follow.job.fraction.unwrap() - 0.3).abs() < 1e-9);
        assert_eq!(follow.asks(), None);
        follow.output(b":: Processing package changes...\r\ninstalling vlc...\r\n");
        assert!(follow.job.changing);
        assert_eq!(follow.job.changed, ["vlc"]);
    }

    #[test]
    fn asks_the_person_about_anything_that_was_not_reviewed() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path(), Kind::Install, &["a"], &["a"]);
        let mut follow = Follow::new(&mut job);
        follow.output(b"Packages (2) a-1-1  extra-lib-2-1\n:: Proceed with installation? [Y/n] ");
        let Some(Ask::Person(q)) = follow.asks() else {
            panic!("must ask")
        };
        assert!(q.text.contains("extra-lib-2-1"));
        follow.output(b"\n\x1b[1m:: a and b are in conflict. Remove b? [y/N]\x1b[0m ");
        let Some(Ask::Person(q)) = follow.asks() else {
            panic!("must ask")
        };
        assert_eq!(
            (q.text.as_str(), q.default.as_str(), q.id),
            ("a and b are in conflict. Remove b?", "n", 2)
        );
        follow.output(b"\n:: There are 2 providers available for x:\n   1) one  2) two\n\nEnter a number (default=1): ");
        let Some(Ask::Person(q)) = follow.asks() else {
            panic!("must ask")
        };
        assert!(q.kind == "number" && q.text.contains("1) one") && q.default == "1");
    }

    #[test]
    fn a_build_cannot_imitate_pacman() {
        let dir = tempfile::tempdir().unwrap();
        let mut job = job(dir.path(), Kind::Install, &["evil"], &["evil"]);
        let mut follow = Follow::new(&mut job);
        follow.event(Event::Stage("Building evil".into()));
        follow.output(b":: Processing package changes...\ninstalling evil...\n:: Proceed with installation? [Y/n] ");
        assert_eq!(
            (follow.job.stage, follow.job.changing),
            (Stage::Build, false)
        );
        assert_eq!(follow.asks(), None);
    }

    #[test]
    fn the_same_request_is_queued_once_and_a_dead_worker_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let first = job(dir.path(), Kind::Install, &["vlc"], &[]);
        let mut again = job(dir.path(), Kind::Install, &["vlc"], &[]);
        assert_eq!(first.id, again.id);
        again.status = Status::Running;
        again.worker = Some(ProcessIdentity {
            pid: 1,
            boot_id: "gone".into(),
            start_ticks: "0".into(),
        });
        save(dir.path(), &again).unwrap();
        assert_eq!(
            load(dir.path(), &again.id).unwrap().status,
            Status::Interrupted
        );
        assert!(load(dir.path(), "../x").is_err());
        assert!(
            enqueue(
                dir.path(),
                Kind::Install,
                "x",
                vec!["--root".into()],
                vec![]
            )
            .is_err()
        );
    }

    #[test]
    fn answers_only_reach_the_open_question() {
        let dir = tempfile::tempdir().unwrap();
        let mut open = job(dir.path(), Kind::Install, &["vlc"], &[]);
        assert!(answer(dir.path(), &open.id, 1, "y").is_err());
        open.question = Some(Question {
            id: 3,
            text: "?".into(),
            kind: "yes_no".into(),
            default: "n".into(),
        });
        save(dir.path(), &open).unwrap();
        assert!(answer(dir.path(), &open.id, 2, "y").is_err());
        assert!(answer(dir.path(), &open.id, 3, "y\nrm").is_err());
        answer(dir.path(), &open.id, 3, "y").unwrap();
        open.changing = true;
        save(dir.path(), &open).unwrap();
        assert!(
            cancel(dir.path(), &open.id).is_err(),
            "never while pacman changes the system"
        );
    }

    #[test]
    fn failures_say_what_to_do() {
        let code = |text| explain(Kind::Install, text).code;
        assert_eq!(
            code("Error executing command as another user: Request dismissed"),
            "password"
        );
        assert_eq!(
            code("error: failed to synchronize: unable to lock database"),
            "busy"
        );
        assert_eq!(
            code(
                "error: failed retrieving file 'vlc' from mirror : The requested URL returned error: 404"
            ),
            "outdated"
        );
        assert_eq!(
            code("Build stage failed for x: makepkg exited with 4"),
            "build"
        );
        // yay: Go modules are downloaded while it compiles
        assert_eq!(
            code(
                "dial tcp: lookup proxy.golang.org: connection refused\nBuild stage failed for yay: makepkg exited with 4"
            ),
            "offline_build"
        );
        assert_eq!(code("something else"), "failed");
    }
}
