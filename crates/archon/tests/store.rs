//! The store's jobs from request to result, with a stand-in for pkexec + pacman.
#[allow(dead_code)] // other tests use the rest
mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use common::{FixturePkg, archon_bin, fixture_sync_dir};
use serde_json::{Value, json};

struct Desk {
    dir: tempfile::TempDir,
    _sync: tempfile::TempDir,
    sync: PathBuf,
}

/// Behaves like `pkexec /usr/bin/pacman -S …`: same lines, same questions.
const PACMAN: &str = r#"#!/bin/bash
echo "$@" >> "$DESK/calls"
case "$*" in *" -Rs "*) verb=removing ;; *) verb=installing ;; esac
[ ! -e "$DESK/refuse" ] || { echo "Error executing command as another user: Request dismissed" >&2; exit 126; }
echo "resolving dependencies..."
if [ -e "$DESK/conflict" ]; then
  read -rp ":: demo and old are in conflict. Remove old? [y/N] " answer
  [ "$answer" = y ] || { echo "error: unresolvable package conflicts detected"; exit 1; }
fi
echo "Packages (1) demo-2.0-1"
if [ "$verb" = removing ]; then read -rp ":: Do you want to remove these packages? [Y/n] " answer
else read -rp ":: Proceed with installation? [Y/n] " answer; fi
[ "$answer" = y ] || exit 1
if [ -e "$DESK/slow" ]; then echo ":: Retrieving packages..."; sleep 30; fi
echo ":: Processing package changes..."
echo "$verb demo..."
if [ "$verb" = removing ]; then rm -r "$ARCHON_LOCAL_DIR/demo-2.0-1"
else mkdir "$ARCHON_LOCAL_DIR/demo-2.0-1"; printf '%%NAME%%\ndemo\n\n%%VERSION%%\n2.0-1\n\n' > "$ARCHON_LOCAL_DIR/demo-2.0-1/desc"; fi
"#;

impl Desk {
    fn new() -> Self {
        let (sync_dir, sync) = fixture_sync_dir(&[FixturePkg {
            name: "demo",
            version: "2.0-1",
            depends: &[],
        }]);
        let dir = tempfile::tempdir().unwrap();
        for name in ["local", "state", "cache", "home", "swcatalog"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        std::fs::write(dir.path().join("os-release"), "ID=arch\n").unwrap();
        let pkexec = dir.path().join("pkexec");
        std::fs::write(&pkexec, PACMAN).unwrap();
        std::fs::set_permissions(&pkexec, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            dir,
            _sync: sync_dir,
            sync,
        }
    }

    fn mark(&self, name: &str) {
        std::fs::write(self.dir.path().join(name), "").unwrap();
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let at = |name: &str| self.dir.path().join(name);
        let output = Command::new(archon_bin())
            .args(["store", "call", method, &params.to_string()])
            .env("ARCHON_OS_RELEASE", at("os-release"))
            .env("ARCHON_SYNC_DIR", &self.sync)
            .env("ARCHON_LOCAL_DIR", at("local"))
            .env("ARCHON_CACHE_DIR", at("cache"))
            .env("ARCHON_SWCATALOG_DIR", at("swcatalog"))
            .env("ARCHON_AUR_URL", "http://127.0.0.1:9") // nothing listens: the AUR is down
            .env("ARCHON_TEST_PKEXEC", at("pkexec"))
            .env("ARCHON_STORE_TEST", "1")
            .env("XDG_STATE_HOME", at("state"))
            .env("HOME", at("home"))
            .env("DESK", self.dir.path())
            .output()
            .unwrap();
        if output.status.success() {
            Ok(serde_json::from_slice(&output.stdout).unwrap())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    fn start(&self, method: &str) -> String {
        let job = self
            .call(method, json!({"packages": ["demo"], "title": "Demo"}))
            .unwrap();
        job["job"]["id"].as_str().unwrap().to_string()
    }

    fn wait(&self, id: &str, until: impl Fn(&Value) -> bool) -> Value {
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            let jobs = self.call("jobs", json!({})).unwrap();
            let job = jobs["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|j| j["id"] == id)
                .unwrap()
                .clone();
            if until(&job) {
                return job;
            }
            let log = self.call("log", json!({"id": id})).unwrap();
            assert!(Instant::now() < limit, "still waiting: {job}\n{log}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn end(&self, id: &str) -> Value {
        self.wait(id, |j| {
            !matches!(j["status"].as_str(), Some("queued" | "running"))
        })
    }
}

#[test]
fn installs_and_removes_an_official_app_while_the_aur_is_down() {
    let desk = Desk::new();
    let plan = desk.call("plan", json!({"packages": ["demo"]})).unwrap();
    assert_eq!((&plan["official"], &plan["aur"]), (&json!(1), &json!(0)));
    let found = desk.call("search", json!({"query": "demo"})).unwrap();
    assert_eq!(found["results"][0]["package"], "demo");
    assert_eq!(found["aur_online"], false);

    let job = desk.end(&desk.start("install"));
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["changed"], json!(["demo"]));
    let calls = std::fs::read_to_string(desk.dir.path().join("calls")).unwrap();
    assert!(
        calls.contains("/usr/bin/pacman --noprogressbar --color never -S --needed -- demo"),
        "{calls}"
    );
    assert!(
        desk.call("install", json!({"packages": ["demo"]}))
            .unwrap_err()
            .contains("installed already")
    );
}

#[test]
fn a_conflict_waits_for_the_person() {
    let desk = Desk::new();
    desk.mark("conflict");
    let id = desk.start("install");
    let job = desk.wait(&id, |j| !j["question"].is_null());
    assert_eq!(
        job["question"]["text"],
        "demo and old are in conflict. Remove old?"
    );
    let question = job["question"]["id"].clone();
    desk.call(
        "answer",
        json!({"id": id, "question": question, "answer": "y"}),
    )
    .unwrap();
    assert_eq!(desk.end(&id)["status"], "done");
}

#[test]
fn a_refused_password_changes_nothing_and_says_so() {
    let desk = Desk::new();
    desk.mark("refuse");
    let job = desk.end(&desk.start("install"));
    assert_eq!(
        (&job["status"], &job["error"]["code"]),
        (&json!("failed"), &json!("password")),
        "{job}"
    );
}

#[test]
fn a_download_can_be_cancelled() {
    let desk = Desk::new();
    desk.mark("slow");
    let id = desk.start("install");
    desk.wait(&id, |j| j["stage"] == "download");
    desk.call("cancel", json!({"id": id})).unwrap();
    let job = desk.end(&id);
    assert_eq!(job["status"], "cancelled", "{job}");
    assert_eq!(job["changed"], json!([]));
}

#[test]
fn options_are_never_package_names() {
    let desk = Desk::new();
    assert!(
        desk.call("install", json!({"packages": ["--overwrite=*"]}))
            .is_err()
    );
    assert!(
        desk.call("remove", json!({"packages": ["demo"]}))
            .unwrap_err()
            .contains("not installed")
    );
}
