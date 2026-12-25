//! Display-only messages between an Archon workflow and its terminal dashboard.
use archon_types::{PackageMeta, PackageSource};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::os::unix::{fs::MetadataExt, net::UnixDatagram};
use std::path::Path;
use std::process::Command;
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

#[derive(Serialize, Deserialize)]
pub enum Event {
    Package {
        name: String,
        version: String,
        source: String,
        description: String,
    },
    Plan {
        official: usize,
        aur: usize,
    },
    Stage(String),
    Activity(String),
    Transfer {
        file: String,
        bytes: u64,
        rate: u64,
    },
}
pub struct Receiver {
    socket: UnixDatagram,
    _dir: tempfile::TempDir,
}
impl Receiver {
    pub fn attach(command: &mut Command) -> std::io::Result<Self> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("display.sock");
        let socket = UnixDatagram::bind(&path)?;
        socket.set_nonblocking(true)?;
        command.env("ARCHON_DISPLAY_SOCKET", path);
        Ok(Self { socket, _dir: dir })
    }
    pub fn drain(&self, mut apply: impl FnMut(Event)) {
        let mut buf = [0u8; 8192];
        for _ in 0..64 {
            let Ok(n) = self.socket.recv(&mut buf) else {
                break;
            };
            if let Ok(event) = serde_json::from_slice(&buf[..n]) {
                apply(event);
            }
        }
    }
}
fn sender() -> Option<&'static UnixDatagram> {
    static SOCKET: OnceLock<Option<UnixDatagram>> = OnceLock::new();
    SOCKET
        .get_or_init(|| {
            let path = std::env::var_os("ARCHON_DISPLAY_SOCKET")?;
            let s = UnixDatagram::unbound().ok()?;
            s.connect(path).ok()?;
            s.set_nonblocking(true).ok()?;
            Some(s)
        })
        .as_ref()
}
pub fn enabled() -> bool {
    sender().is_some()
}
pub fn send(event: Event) {
    if let Some(s) = sender()
        && let Ok(bytes) = serde_json::to_vec(&event)
    {
        let _ = s.send(&bytes);
    }
}
pub fn package(pkg: &PackageMeta) {
    let source = match &pkg.source {
        PackageSource::Official { repo } => repo.clone(),
        PackageSource::Aur => "AUR".into(),
        PackageSource::Apt => "APT".into(),
    };
    send(Event::Package {
        name: pkg.name.clone(),
        version: pkg.version.to_string(),
        source,
        description: pkg
            .description
            .as_deref()
            .unwrap_or("")
            .chars()
            .take(240)
            .collect(),
    });
}
pub fn stage(label: &str) {
    send(Event::Stage(label.into()));
}

// Sample regular source files by inode so a .part → final rename is not
// counted twice. Baseline existing files before makepkg starts.
fn files(dir: &Path) -> HashMap<(u64, u64), (u64, String)> {
    let mut sizes = HashMap::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if let Ok(m) = e.metadata()
                && m.is_file()
            {
                sizes.insert(
                    (m.dev(), m.ino()),
                    (m.len(), e.file_name().to_string_lossy().into_owned()),
                );
            }
        }
    }
    sizes
}
pub struct FetchMonitor {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl FetchMonitor {
    pub fn start(dir: &Path) -> Option<Self> {
        if !enabled() {
            return None;
        }
        let dir = dir.to_owned();
        let mut previous = HashMap::<(u64, u64), (u64, String)>::new();
        let (stop, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut total = 0u64;
            let mut file = String::new();
            let mut last = Instant::now();
            loop {
                let finished = rx.recv_timeout(Duration::from_millis(600)).is_ok();
                let next = files(&dir);
                let mut growth = 0u64;
                for (id, (len, name)) in &next {
                    let delta = len.saturating_sub(previous.get(id).map_or(0, |item| item.0));
                    if delta > 0 {
                        growth = growth.saturating_add(delta);
                        file = name.clone();
                    }
                }
                total = total.saturating_add(growth);
                let elapsed = last.elapsed().as_secs_f64().max(0.001);
                if total > 0 {
                    send(Event::Transfer {
                        file: file.clone(),
                        bytes: total,
                        rate: (growth as f64 / elapsed) as u64,
                    });
                }
                if finished {
                    break;
                }
                previous = next;
                last = Instant::now();
            }
        });
        Some(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}
impl Drop for FetchMonitor {
    fn drop(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}
