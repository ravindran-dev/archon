//! Talks to `archon store serve`: one JSON object per line in each direction.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};

use gtk::glib;
use serde_json::{Value, json};

pub type Answer = Result<Value, String>;
type Waiting = HashMap<u64, Box<dyn FnOnce(Answer)>>;

const STOPPED: &str = "Archon stopped unexpectedly. Try again.";

type Listener = std::rc::Rc<dyn Fn(&Value)>;

#[derive(Default)]
struct Client {
    pipe: RefCell<Option<(Child, ChildStdin)>>,
    /// Which process an answer or an end belongs to.
    run: Cell<u64>,
    next: Cell<u64>,
    waiting: RefCell<Waiting>,
    events: RefCell<Option<Listener>>,
}

thread_local! {
    static CLIENT: Client = Client::default();
}

/// The `archon` beside this program, else the installed one.
fn program() -> PathBuf {
    let own = || {
        std::env::current_exe()
            .ok()?
            .parent()
            .map(|d| d.join("archon"))
            .filter(|p| p.is_file())
    };
    std::env::var_os("ARCHON_BIN")
        .map(PathBuf::from)
        .or_else(own)
        .unwrap_or_else(|| "archon".into())
}

fn start(client: &Client) -> Result<(), String> {
    if client.pipe.borrow().is_some() {
        return Ok(());
    }
    let mut child = Command::new(program())
        .args(["store", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("Archon could not be started: {error}"))?;
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(STOPPED.into());
    };
    let run = client.run.get() + 1;
    client.run.set(run);
    client.pipe.replace(Some((child, stdin)));
    std::thread::spawn(move || {
        let main = glib::MainContext::default();
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Ok(value) = serde_json::from_str::<Value>(&line) {
                main.invoke(move || receive(run, value));
            }
        }
        main.invoke(move || ended(run));
    });
    Ok(())
}

fn receive(run: u64, mut value: Value) {
    CLIENT.with(|client| {
        if client.run.get() != run {
            return;
        }
        if let Some(id) = value["id"].as_u64() {
            let waiting = client.waiting.borrow_mut().remove(&id);
            if let Some(done) = waiting {
                done(match value["error"]["message"].as_str() {
                    Some(message) => Err(message.to_string()),
                    None => Ok(value["result"].take()),
                });
            }
        } else if value["event"].is_string() {
            let events = client.events.borrow().clone();
            if let Some(events) = events {
                events(&value);
            }
        }
    });
}

fn ended(run: u64) {
    CLIENT.with(|client| {
        if client.run.get() != run {
            return;
        }
        if let Some((mut child, _)) = client.pipe.take() {
            let _ = child.wait();
        }
        // nobody waits forever; the next request starts Archon again
        for (_, done) in client.waiting.take() {
            done(Err(STOPPED.into()));
        }
    });
}

pub fn on_event(handler: impl Fn(&Value) + 'static) {
    CLIENT.with(|client| *client.events.borrow_mut() = Some(std::rc::Rc::new(handler)));
}

pub fn call(method: &str, params: &Value, done: impl FnOnce(Answer) + 'static) {
    CLIENT.with(|client| {
        if let Err(error) = start(client) {
            glib::idle_add_local_once(move || done(Err(error)));
            return;
        }
        let id = client.next.get() + 1;
        client.next.set(id);
        client.waiting.borrow_mut().insert(id, Box::new(done));
        let line = json!({"id": id, "method": method, "params": params});
        let mut pipe = client.pipe.borrow_mut();
        // a broken pipe also ends the reader, which answers everyone
        if let Some((_, stdin)) = pipe.as_mut() {
            let _ = writeln!(stdin, "{line}").and_then(|()| stdin.flush());
        }
    });
}

/// Closing its input ends the backend. Jobs run in a process of their own.
pub fn stop() {
    CLIENT.with(|client| {
        client.run.set(client.run.get() + 1);
        if let Some((mut child, stdin)) = client.pipe.take() {
            drop(stdin);
            let _ = child.wait();
        }
    });
}
