//! The Archon store window. Everything it shows and does comes from
//! `archon store serve`; this program never changes the system itself.
mod client;
mod draw;
mod model;
mod pages;
mod sheets;
mod store;
mod theme;
mod widgets;

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use store::{Page, Store};

pub const APP_ID: &str = "org.dmon.Archon";

const HELP: &str = "Archon app store

Usage: archon-store [PAGE]
       archon-store app ID        open one app, by package or catalogue id
       archon-store search WORDS
       archon-store page NAME     discover, create, work, play, develop, dmon,
                                  categories, installed, updates, activity, settings";

/// What the command line asks for, or nothing to just raise the window.
fn target(words: &[String]) -> Result<Option<Page>, String> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    Ok(Some(match words[..] {
        [] => return Ok(None),
        ["app", id] => Page::App(id.into()),
        ["search", ..] => Page::Search(words[1..].join(" ")),
        ["page", name] | [name] => {
            Page::named(name).ok_or_else(|| format!("There is no page {name}."))?
        }
        _ => return Err("Too many words.".into()),
    }))
}

fn main() -> glib::ExitCode {
    let words: Vec<String> = std::env::args().skip(1).collect();
    if words.iter().any(|w| w == "-h" || w == "--help") {
        println!("{HELP}");
        return glib::ExitCode::SUCCESS;
    }
    if words.iter().any(|w| w == "-V" || w == "--version") {
        println!("archon-store {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    if let Err(error) = target(&words) {
        eprintln!("archon-store: {error}\n\n{HELP}");
        return glib::ExitCode::from(2);
    }
    // Sway and the panel know the window by this name.
    glib::set_prgname(Some(APP_ID));
    glib::set_application_name("Archon");
    let app = gtk::Application::new(Some(APP_ID), gio::ApplicationFlags::HANDLES_COMMAND_LINE);
    let open: Rc<RefCell<Option<Rc<Store>>>> = Rc::default();
    let shown = open.clone();
    app.connect_command_line(move |app, line| {
        let words: Vec<String> = line
            .arguments()
            .iter()
            .skip(1)
            .map(|w| w.to_string_lossy().into_owned())
            .collect();
        let page = target(&words).ok().flatten();
        let known = shown.borrow().clone();
        if let Some(store) = known {
            if let Some(page) = page {
                store.go(page);
            }
            store.window.present();
            return 0;
        }
        let store = Store::new(app, page.unwrap_or(Page::Discover));
        *shown.borrow_mut() = Some(store);
        0
    });
    let code = app.run();
    client::stop();
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_opens_pages() {
        let of = |text: &str| {
            target(
                &text
                    .split_whitespace()
                    .map(String::from)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(of(""), Ok(None));
        assert_eq!(of("updates"), Ok(Some(Page::Updates)));
        assert_eq!(of("page play"), Ok(Some(Page::Shelves("play".into()))));
        assert_eq!(
            of("app obs-studio"),
            Ok(Some(Page::App("obs-studio".into())))
        );
        assert_eq!(
            of("search video editor"),
            Ok(Some(Page::Search("video editor".into())))
        );
        assert!(of("nonsense").is_err());
    }
}
