//! The pages, as in the design.
use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::draw::{self, Picture, Ring};
use crate::model::*;
use crate::store::{Act, Page, Store, Width, working_word};
use crate::widgets::*;
use crate::{sheets, theme};

pub fn draw(store: &Rc<Store>, body: &gtk::Box, page: &Page) {
    store.seeking.replace(None);
    match page {
        Page::Discover => shelves(store, body, "discover"),
        Page::Shelves(id) => shelves(store, body, id),
        Page::Categories => categories(store, body),
        Page::Category(id, title) => category(store, body, id, title),
        Page::Search(query) => search(store, body, query),
        Page::App(id) => app(store, body, id),
        Page::Installed => installed(store, body),
        Page::Updates => updates(store, body),
        Page::Activity => activity(store, body),
        Page::Settings => settings(store, body),
    }
}

// ---- shared parts --------------------------------------------------------------------

fn see(store: &Rc<Store>, page: Page) -> impl Fn() + 'static {
    let store = store.clone();
    move || store.go(page.clone())
}

fn see_app(store: &Rc<Store>, card: &Card) -> impl Fn() + 'static {
    see(store, Page::App(card.id.clone()))
}

fn open_dmon(store: &Rc<Store>, id: &'static str) -> impl Fn() + 'static {
    let store = store.clone();
    move || {
        let this = store.clone();
        store.request("open", json!({"id": id}), move |_| this.say("Opening"));
    }
}

fn back(store: &Rc<Store>, body: &gtk::Box) {
    let store = store.clone();
    let back = labelled("back", "Back", "btn gh xs", true, move || store.back());
    back.set_margin_bottom(20);
    body.add(&back);
}

fn message(icon: &'static str, title: &str, text: &str) -> gtk::Box {
    let empty = vbox(14);
    empty.set_margin_top(88);
    let ring = gtk::Box::new(gtk::Orientation::Horizontal, 0).class("big");
    ring.set_halign(gtk::Align::Center);
    let icon = draw::icon(icon, 22);
    icon.set_hexpand(true);
    ring.add(&icon);
    empty.add(&ring);
    for label in [para(title, "h2"), para(text, "f2")] {
        label.set_justify(gtk::Justification::Center);
        label.set_xalign(0.5);
        label.set_max_width_chars(60);
        empty.add(&label);
    }
    empty
}

fn failed(store: &Rc<Store>, body: &gtk::Box, error: &str) {
    let empty = message("warning", "This page could not be loaded", error);
    let this = store.clone();
    let again = button("Try again", "sec", move || this.refresh());
    again.set_halign(gtk::Align::Center);
    empty.add(&again);
    body.add(&empty);
}

fn bone(w: i32, h: i32) -> gtk::Box {
    let bone = vbox(0).class("sk").middle();
    bone.set_size_request(w, h);
    bone
}

fn loading_rows(store: &Rc<Store>, body: &gtk::Box, rows: usize) {
    let widgets = (0..rows).map(|_| {
        let row = hbox(16).class("row");
        row.add(&bone(56, 56));
        let words = vbox(10).grow().middle();
        words.add(&bone(150, 14).start());
        words.add(&bone(230, 12).start());
        row.add(&words);
        row.add(&bone(88, 32));
        row.upcast()
    });
    body.add(&two_columns(store, widgets.collect()));
}

/// Rows in two columns, or one where there is little room.
fn two_columns(store: &Rc<Store>, rows: Vec<gtk::Widget>) -> gtk::Grid {
    let columns = if store.width.get() == Width::Narrow {
        1
    } else {
        2
    };
    let grid = gtk::Grid::new();
    grid.set_column_homogeneous(true);
    grid.set_column_spacing(if store.width.get() == Width::Wide {
        40
    } else {
        28
    });
    let last = rows.len().saturating_sub(1) / columns;
    for (i, row) in rows.into_iter().enumerate() {
        row.set_hexpand(true);
        if i / columns < last {
            row.style_context().add_class("line");
        }
        grid.attach(&row, (i % columns) as i32, (i / columns) as i32, 1, 1);
    }
    grid
}

/// Icon, name, one line about it, and its button.
fn app_row(store: &Rc<Store>, card: &Card, tile: i32) -> gtk::Widget {
    let row = hbox(16).class("row");
    row.add(&draw::tile(card, tile));
    let words = vbox(2).grow().middle();
    words.add(&line(&card.name, "nm"));
    words.add(&line(&card.summary, "f2 sm"));
    row.add(&words);
    row.add(&store.action(card, false));
    link(&row, &card.name, see_app(store, card)).upcast()
}

fn app_rows(store: &Rc<Store>, cards: &[Card], tile: i32) -> gtk::Grid {
    two_columns(
        store,
        cards.iter().map(|c| app_row(store, c, tile)).collect(),
    )
}

/// AUR apps only while they are wanted and can be reached.
fn wanted(store: &Store, cards: &[Card]) -> Vec<Card> {
    cards
        .iter()
        .filter(|c| store.show_aur.get() || !c.aur() || c.installed.is_some())
        .cloned()
        .collect()
}

fn picture(card: &Card, radius: [f64; 4], w: i32, h: i32) -> gtk::DrawingArea {
    let picture = Picture::new(radius);
    let area = picture.area.clone();
    area.set_size_request(-1, h);
    if let Some(url) = &card.picture {
        show_picture(picture, url, w, h, |_, _| {}, || {}); // the placeholder stays
    }
    area
}

fn show_picture(
    picture: Picture,
    url: &str,
    w: i32,
    h: i32,
    then: impl FnOnce(&gtk::DrawingArea, f64) + 'static,
    missing: impl FnOnce() + 'static,
) {
    crate::client::call("picture", &json!({"id": url}), move |answer| {
        match answer
            .ok()
            .and_then(|v| v["path"].as_str().map(str::to_string))
        {
            Some(path) => picture.load(&path, w, h, then),
            None => missing(),
        }
    });
}

fn head(title: &str, note: Option<&str>, more: Option<gtk::Button>) -> gtk::Box {
    let head = hbox(16);
    head.set_margin_bottom(16);
    let words = vbox(4).grow();
    words.add(&para(title, "h2"));
    if let Some(note) = note {
        words.add(&para(note, "f2 sm"));
    }
    head.add(&words);
    if let Some(more) = more {
        head.add(&more);
    }
    head
}

fn note(icon: &'static str, tone: &str, text: &str) -> gtk::Box {
    let note = hbox(12).class("note");
    note.add(&draw::icon(icon, 18).class(tone).top(1));
    note.add(&para(text, "").grow().middle());
    note
}

/// The way from the store to the player's own library.
fn hub_note(store: &Rc<Store>, text: &str) -> gtk::Box {
    let note = note("game", "f1", text);
    note.add(&button(
        "Open Gaming Hub",
        "sec xs",
        open_dmon(store, "dmon:gaming"),
    ));
    note
}

// ---- Discover and the other shelves --------------------------------------------------

fn shelf_title(id: &str) -> (&'static str, &'static str) {
    match id {
        "create" => ("Create", "Draw, film, record and compose."),
        "work" => ("Work", "Write, plan and keep in touch."),
        "play" => ("Play", "Games, launchers, music and video."),
        "develop" => (
            "Develop",
            "Editors, engines and tools to start your next project.",
        ),
        "dmon" => ("Dmon apps", "Made for this desktop and already part of it."),
        _ => ("Discover", ""),
    }
}

fn shelves(store: &Rc<Store>, body: &gtk::Box, id: &str) {
    let discover = id == "discover";
    if !discover {
        back(store, body);
        let (title, text) = shelf_title(id);
        body.add(&para(title, "h1"));
        body.add(&para(text, "f2").top(6));
    }
    let host = vbox(0);
    if discover {
        host.add(&bone(-1, 372));
    }
    let rows = vbox(0).top(48);
    loading_rows(store, &rows, 6);
    host.add(&rows);
    body.add(&host);
    let id = id.to_string();
    store.fill(&host, "page", json!({"id": id}), move |store, host, answer| {
        let page: PageData = match answer {
            Ok(value) => read(value),
            Err(error) => return failed(store, host, error),
        };
        if discover {
            let shown = wanted(store, &page.featured);
            banner(store, host, &shown);
        }
        if id == "play" && page.shelves.iter().any(|s| s.apps.iter().any(Card::game)) {
            host.add(&hub_note(store, "Games you install appear in the Gaming Hub, with your performance settings.").top(24));
        }
        for shelf in &page.shelves {
            shelf_part(store, host, shelf, discover);
        }
    });
}

/// The most installed apps, one after the other. It waits while the pointer or the
/// keyboard is on it, and does not move by itself when motion is reduced.
fn banner(store: &Rc<Store>, host: &gtk::Box, cards: &[Card]) {
    let cards: Vec<&Card> = cards
        .iter()
        .filter(|c| c.picture.is_some() || draw::has_icon(c))
        .collect();
    if cards.is_empty() {
        return;
    }
    let stack = gtk::Stack::new();
    stack.set_transition_type(gtk::StackTransitionType::Crossfade);
    stack.set_transition_duration(350);
    for (i, card) in cards.iter().enumerate() {
        stack.add_named(&hero(store, card), &i.to_string());
    }
    let count = cards.len();
    let area = gtk::EventBox::new();
    area.add_events(gdk::EventMask::ENTER_NOTIFY_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
    area.add(&stack);
    host.add(&area);
    if count < 2 {
        return;
    }

    let at = Rc::new(Cell::new(0));
    let bar = hbox(4).top(12);
    bar.set_halign(gtk::Align::Center);
    let dots: Rc<RefCell<Vec<gtk::Button>>> = Rc::default();
    let show = {
        let (stack, at, dots) = (stack.downgrade(), at.clone(), Rc::downgrade(&dots));
        Rc::new(move |to: usize| {
            let (Some(stack), Some(dots)) = (stack.upgrade(), dots.upgrade()) else {
                return;
            };
            at.set(to % count);
            stack.set_visible_child_name(&at.get().to_string());
            for (i, dot) in dots.borrow().iter().enumerate() {
                has(dot, "on", i == at.get());
            }
        })
    };
    let step = |icon, name, by: usize| {
        let (show, at) = (show.clone(), at.clone());
        icon_button(icon, name, "gh xs", move || show(at.get() + by))
    };
    bar.add(&step("back", "Previous app", count - 1));
    for (i, card) in cards.iter().enumerate() {
        let dot = gtk::Button::new().class("pip").middle().named(&format!(
            "{}, {} of {count}",
            card.name,
            i + 1
        ));
        dot.add(&gtk::Box::new(gtk::Orientation::Horizontal, 0));
        let show = show.clone();
        dot.connect_clicked(move |_| show(i));
        bar.add(&dot);
        dots.borrow_mut().push(dot);
    }
    bar.add(&step("next", "Next app", 1));
    host.add(&bar);
    show(0);

    let over = Rc::new(Cell::new(false));
    let inside = over.clone();
    area.connect_enter_notify_event(move |_, _| {
        inside.set(true);
        glib::Propagation::Proceed
    });
    let inside = over.clone();
    area.connect_leave_notify_event(move |_, event| {
        // moving onto a button in it is not leaving
        if event.detail() != gdk::NotifyType::Inferior {
            inside.set(false);
        }
        glib::Propagation::Proceed
    });
    let (weak, bar, window) = (area.downgrade(), bar.downgrade(), store.window.downgrade());
    glib::timeout_add_seconds_local(7, move || {
        // `dots` lives as long as this timer, the timer as long as the page
        let _ = &dots;
        let (Some(area), Some(bar), Some(window)) =
            (weak.upgrade(), bar.upgrade(), window.upgrade())
        else {
            return glib::ControlFlow::Break;
        };
        let typing = window
            .focused_widget()
            .is_some_and(|w| w.is_ancestor(&area) || w.is_ancestor(&bar));
        if area.is_mapped() && window.is_active() && !over.get() && !typing && crate::theme::moves()
        {
            show(at.get() + 1);
        }
        glib::ControlFlow::Continue
    });
}

/// Without a picture of the app: its icon, large.
fn icon_art(card: &Card, h: i32) -> gtk::Box {
    let art = vbox(0).class("art");
    art.set_size_request(-1, h);
    let tile = draw::tile(card, 168);
    tile.set_vexpand(true);
    art.add(&tile);
    art
}

fn hero_art(card: &Card, corners: [f64; 4], h: i32) -> gtk::Widget {
    let Some(url) = &card.picture else {
        return icon_art(card, h).upcast();
    };
    let place = vbox(0);
    let picture = Picture::new(corners);
    picture.area.set_size_request(-1, h);
    picture.area.set_vexpand(true);
    place.add(&picture.area);
    let (weak, card) = (place.downgrade(), card.clone());
    let missing = move || {
        if let Some(place) = weak.upgrade() {
            clear(&place);
            place.add(&icon_art(&card, h));
            place.show_all();
        }
    };
    show_picture(picture, url, 900, h, |_, _| {}, missing);
    place.upcast()
}

fn hero(store: &Rc<Store>, card: &Card) -> gtk::Box {
    let narrow = store.width.get() == Width::Narrow;
    let hero = gtk::Box::new(
        if narrow {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        },
        0,
    )
    .class("card hero");
    hero.set_homogeneous(!narrow);
    let words = vbox(16).class("pad36").middle();
    let top = hbox(14);
    top.add(&draw::tile(card, 56));
    let names = vbox(4).middle();
    names.add(&line(&card.name, "b"));
    let from = hbox(10);
    from.add(&badge(card));
    if let Some(share) = card.share.filter(|s| *s >= 1.0) {
        from.add(&line(&format!("On {share:.0}% of Arch systems"), "f3 sm"));
    }
    names.add(&from);
    top.add(&names);
    words.add(&top);
    words.add(&para(
        card.headline.as_deref().unwrap_or(&card.summary),
        "h1",
    ));
    words.add(&para(card.text.as_deref().unwrap_or_default(), "f2"));
    let buttons = hbox(8).top(4);
    buttons.add(&store.action(card, true));
    buttons.add(&button("See the app", "gh lg", see_app(store, card)));
    words.add(&buttons);
    let corners = if narrow {
        [13.0, 13.0, 0.0, 0.0]
    } else {
        [0.0, 13.0, 13.0, 0.0]
    };
    let art = hero_art(card, corners, if narrow { 340 } else { 372 });
    if narrow {
        hero.add(&art);
        hero.add(&words);
    } else {
        hero.add(&words);
        hero.add(&art);
    }
    hero
}

fn shelf_part(store: &Rc<Store>, host: &gtk::Box, shelf: &Shelf, discover: bool) {
    let apps = wanted(store, &shelf.apps);
    if apps.is_empty() {
        if discover && shelf.id == "aur" && store.show_aur.get() {
            host.add(&note("offline", "", "This shelf comes back when the AUR can be reached again. Your installed AUR apps keep working.").top(48));
        }
        return;
    }
    let part = vbox(0).top(48);
    let page = if shelf.id == "popular" {
        Page::Categories
    } else {
        Page::Shelves(shelf.id.clone())
    };
    let more = |classes: &str| button("See all", classes, see(store, page.clone()));
    let pictured: Vec<&Card> = apps.iter().filter(|a| a.picture.is_some()).collect();
    let narrow = store.width.get() == Width::Narrow;
    match shelf.id.as_str() {
        "aur" if discover => {
            part.add(&head(
                &shelf.title,
                Some("Community recipes, built on your computer"),
                None,
            ));
            part.add(&carousel(store, &apps));
        }
        "dmon" if discover => {
            part.add(&head(
                &shelf.title,
                Some("Your desktop’s own apps"),
                Some(more("gh xs")),
            ));
            part.add(&carousel(store, &apps));
        }
        "create" if discover && pictured.len() >= 3 && !narrow => {
            part.add(&head(&shelf.title, None, Some(more("gh xs"))));
            let grid = gtk::Grid::new();
            grid.set_column_homogeneous(true);
            grid.set_column_spacing(16);
            grid.set_row_spacing(16);
            grid.attach(&art_card(store, pictured[0], 300), 0, 0, 3, 2);
            grid.attach(&side_card(store, pictured[1]), 3, 0, 2, 1);
            grid.attach(&side_card(store, pictured[2]), 3, 1, 2, 1);
            part.add(&grid);
        }
        "play" if discover && pictured.len() >= 2 => {
            part.add(&head(&shelf.title, None, Some(more("gh xs"))));
            let duo = gtk::Box::new(
                if narrow {
                    gtk::Orientation::Vertical
                } else {
                    gtk::Orientation::Horizontal
                },
                16,
            );
            duo.set_homogeneous(!narrow);
            // games before launchers: they have something to show
            let games = pictured
                .iter()
                .filter(|a| a.game() && a.id != "net.lutris.Lutris");
            games
                .take(2)
                .for_each(|card| duo.add(&art_card(store, card, 210)));
            part.add(&duo);
        }
        "develop" if discover => {
            let dev = gtk::Box::new(
                if narrow {
                    gtk::Orientation::Vertical
                } else {
                    gtk::Orientation::Horizontal
                },
                if narrow { 24 } else { 40 },
            )
            .class("dev");
            let words = vbox(8);
            words.set_size_request(if narrow { -1 } else { 220 }, -1);
            words.add(&para(&shelf.title, "h2"));
            let text = para(
                "Editors, engines and tools to start your next project.",
                "f2",
            );
            text.set_max_width_chars(26);
            words.add(&text);
            words.add(&more("sec xs").start().top(12));
            dev.add(&words);
            let rows = vbox(0).grow();
            for (i, card) in apps.iter().take(4).enumerate() {
                let row = app_row(store, card, 44);
                has(&row, "line", i < apps.len().min(4) - 1);
                rows.add(&row);
            }
            dev.add(&rows);
            part.add(&dev);
        }
        _ => {
            part.add(&head(&shelf.title, None, discover.then(|| more("gh xs"))));
            part.add(&app_rows(store, &apps, 56));
        }
    }
    host.add(&part);
}

fn carousel(store: &Rc<Store>, apps: &[Card]) -> gtk::ScrolledWindow {
    let strip = hbox(16);
    strip.set_margin_bottom(14);
    strip.set_margin_top(2);
    for card in apps {
        let content = vbox(12).class("pad20");
        content.set_size_request(184, -1);
        content.add(&draw::tile(card, 72).start());
        let words = vbox(4);
        words.add(&line(&card.name, "nm"));
        let text = clamp(&card.summary, "f2 sm", 2);
        text.set_size_request(-1, 36);
        text.set_yalign(0.0);
        text.set_max_width_chars(20);
        words.add(&text);
        content.add(&words);
        if let Some(votes) = card.votes {
            content.add(&mark("up", &format!("{} votes", thousands(votes)), "f2"));
        }
        let action = store.action(card, false);
        action.set_valign(gtk::Align::End);
        action.set_vexpand(true);
        content.add(&action);
        strip.add(&link(&content, &card.name, see_app(store, card)).class("card"));
    }
    scroller(&strip, true)
}

fn art_card(store: &Rc<Store>, card: &Card, height: i32) -> gtk::EventBox {
    let content = vbox(0);
    let art = picture(card, [11.0, 11.0, 0.0, 0.0], 800, height);
    art.set_vexpand(true);
    content.add(&art);
    let foot = hbox(14).class("pad16");
    foot.add(&draw::tile(card, 44));
    let words = vbox(0).grow().middle();
    words.add(&line(&card.name, "nm"));
    words.add(&line(&card.summary, "f2 sm"));
    foot.add(&words);
    foot.add(&store.action(card, false));
    content.add(&foot);
    link(&content, &card.name, see_app(store, card)).class("card")
}

fn side_card(store: &Rc<Store>, card: &Card) -> gtk::EventBox {
    let content = hbox(0);
    let art = picture(card, [11.0, 0.0, 0.0, 11.0], 500, 170);
    art.set_size_request(
        if store.width.get() == Width::Wide {
            160
        } else {
            90
        },
        170,
    );
    content.add(&art);
    let words = vbox(10).class("pad16").grow().middle();
    words.add(&line(&card.name, "nm"));
    let text = clamp(&card.summary, "f2 sm", 2);
    text.set_max_width_chars(20);
    words.add(&text);
    words.add(&store.action(card, false).start());
    content.add(&words);
    link(&content, &card.name, see_app(store, card)).class("card")
}

// ---- categories ----------------------------------------------------------------------

fn categories(store: &Rc<Store>, body: &gtk::Box) {
    body.add(&para("Categories", "h1"));
    let host = vbox(0).top(24);
    loading_rows(store, &host, 8);
    body.add(&host);
    store.fill(&host, "categories", json!({}), |store, host, answer| {
        let all: Categories = match answer {
            Ok(value) => read(value),
            Err(error) => return failed(store, host, error),
        };
        let grid = gtk::FlowBox::new();
        grid.set_selection_mode(gtk::SelectionMode::None);
        grid.set_homogeneous(true);
        grid.set_column_spacing(16);
        grid.set_row_spacing(16);
        grid.set_max_children_per_line(4);
        for (category, page) in all
            .categories
            .iter()
            .map(|c| (c, Page::Category(c.id.clone(), c.title.clone())))
        {
            let content = vbox(20).class("pad20");
            let icons = hbox(8);
            category
                .apps
                .iter()
                .for_each(|app| icons.add(&draw::tile(app, 44)));
            content.add(&icons);
            let words = vbox(4);
            words.add(&line(&category.title, "nm s16"));
            words.add(&line(&count(category.count, "app", "apps"), "f2 sm"));
            content.add(&words);
            let card = link(&content, &category.title, see(store, page)).class("card");
            card.set_size_request(224, -1);
            grid.add(&card);
        }
        for child in grid.children() {
            child.set_can_focus(false); // the card inside takes the focus
        }
        host.add(&grid);
    });
}

fn category(store: &Rc<Store>, body: &gtk::Box, id: &str, title: &str) {
    back(store, body);
    body.add(&para(title, "h1"));
    let host = vbox(0).top(16);
    loading_rows(store, &host, 10);
    body.add(&host);
    category_part(store, &host, id.to_string(), 60);
}

fn category_part(store: &Rc<Store>, host: &gtk::Box, id: String, limit: usize) {
    store.fill(
        host,
        "category",
        json!({"id": id, "limit": limit}),
        move |store, host, answer| {
            let apps: Apps = match answer {
                Ok(value) => read(value),
                Err(error) => return failed(store, host, error),
            };
            if id == "games" && apps.apps.iter().any(Card::game) {
                let note = hub_note(
                    store,
                    "Games you install appear in the Gaming Hub, with your performance settings.",
                );
                note.set_margin_bottom(12);
                host.add(&note);
            }
            host.add(&app_rows(store, &apps.apps, 56));
            if apps.total > apps.apps.len() && limit < 200 {
                let (this, place, id) = (store.clone(), host.downgrade(), id.clone());
                let more = button("Show more", "sec", move || {
                    if let Some(host) = place.upgrade() {
                        let (this, id) = (this.clone(), id.clone());
                        // not from inside the button that this replaces
                        glib::idle_add_local_once(move || category_part(&this, &host, id, 200));
                    }
                });
                more.set_halign(gtk::Align::Center);
                host.add(&more.top(24));
            }
        },
    );
}

// ---- search --------------------------------------------------------------------------

pub struct Seek {
    host: gtk::Box,
    title: gtk::Label,
    filter: Rc<RefCell<&'static str>>,
}

const FILTERS: [(&str, &str); 4] = [
    ("all", "All"),
    ("official", "Official"),
    ("aur", "AUR"),
    ("installed", "Installed"),
];

/// A row of choices of which one is on.
fn segments(
    choices: &[(&'static str, &'static str)],
    chosen: Rc<RefCell<&'static str>>,
    changed: impl Fn() + 'static,
) -> gtk::Box {
    let group = hbox(0).class("seg").start().middle();
    let buttons: Rc<RefCell<Vec<gtk::Button>>> = Rc::default();
    let changed = Rc::new(changed);
    for (id, name) in choices.iter().copied() {
        let choice = gtk::Button::with_label(name);
        has(&choice, "on", *chosen.borrow() == id);
        let (chosen, changed, weak) = (chosen.clone(), changed.clone(), Rc::downgrade(&buttons));
        choice.connect_clicked(move |me| {
            chosen.replace(id);
            if let Some(all) = weak.upgrade() {
                all.borrow().iter().for_each(|b| has(b, "on", b == me));
            }
            changed();
        });
        group.add(&choice);
        buttons.borrow_mut().push(choice);
    }
    // the group keeps the list for its buttons
    group.connect_destroy(move |_| buttons.borrow_mut().clear());
    group
}

fn search(store: &Rc<Store>, body: &gtk::Box, query: &str) {
    if store.width.get() != Width::Wide {
        let (field, entry) = field("Search");
        entry.set_text(query);
        field.set_margin_bottom(20);
        let this = store.clone();
        on_typing(&entry, move |text| this.typed(text));
        body.add(&field);
        glib::idle_add_local_once(move || {
            entry.grab_focus_without_selecting();
            entry.set_position(-1);
        });
    }
    let title = para("Search", "h1");
    body.add(&title);
    let filter = Rc::new(RefCell::new("all"));
    let this = store.clone();
    let tools = segments(&FILTERS, filter.clone(), move || search_again(&this)).top(20);
    tools.set_margin_bottom(12);
    body.add(&tools);
    let host = vbox(0);
    body.add(&host);
    store.seeking.replace(Some(Seek {
        host,
        title,
        filter,
    }));
    search_again(store);
}

pub fn search_again(store: &Rc<Store>) {
    let Page::Search(query) = store.page.borrow().clone() else {
        return;
    };
    let query = query.trim().to_string();
    let Some((host, title, filter)) = store
        .seeking
        .borrow()
        .as_ref()
        .map(|s| (s.host.clone(), s.title.clone(), *s.filter.borrow()))
    else {
        return;
    };
    title.set_text(&if query.is_empty() {
        "Search".into()
    } else {
        format!("Results for “{query}”")
    });
    if host.children().is_empty() && !query.is_empty() {
        loading_rows(store, &host, 6);
        host.show_all();
    }
    let sent = if filter == "all" && !store.show_aur.get() {
        "official"
    } else {
        filter
    };
    store.fill(
        &host,
        "search",
        json!({"query": query, "filter": sent}),
        move |store, host, answer| {
            if query.is_empty() {
                host.add(&message(
                    "search",
                    "Find an app",
                    "Type a name, or what it should do.",
                ));
                return;
            }
            let found: Results = match answer {
                Ok(value) => read(value),
                Err(error) => return failed(store, host, error),
            };
            if found.results.is_empty() {
                return nothing_found(store, host, filter, found.suggestion);
            }
            let list = vbox(0).class("lst");
            let last = found.results.len() - 1;
            for (i, card) in found.results.iter().enumerate() {
                let row = result(store, card);
                has(&row, "line", i < last);
                list.add(&row);
            }
            host.add(&list);
            if found.total > found.results.len() {
                let text = format!(
                    "The first {} of {} results. Add a word to narrow them down.",
                    found.results.len(),
                    thousands(found.total as u64)
                );
                host.add(&para(&text, "f3 sm").top(12));
            }
        },
    );
}

fn nothing_found(store: &Rc<Store>, host: &gtk::Box, filter: &str, suggestion: Option<String>) {
    let (title, text) = match (filter, &suggestion) {
        ("installed", _) => (
            "No installed app matches",
            "Try the All filter to see every result.",
        ),
        (_, Some(_)) => ("No apps found", "Nothing matches that spelling."),
        _ => (
            "No apps found",
            "Try a shorter word or the name of the package.",
        ),
    };
    let empty = message("search", title, text);
    if let Some(name) = suggestion.filter(|_| filter != "installed") {
        let this = store.clone();
        let word = name.clone();
        let try_it = button(&format!("Did you mean {name}?"), "pri", move || {
            // the sidebar's field follows the page
            this.go(Page::Search(word.clone()));
        });
        try_it.set_halign(gtk::Align::Center);
        empty.add(&try_it);
    }
    host.add(&empty);
}

fn result(store: &Rc<Store>, card: &Card) -> gtk::Box {
    let all = vbox(0);
    let row = hbox(16).class("row");
    row.add(&draw::tile(card, 56));
    let words = vbox(3).grow().middle();
    let top = hbox(10);
    top.add(&line(&card.name, "nm"));
    top.add(&badge(card));
    if let Some(votes) = card.votes.filter(|_| store.width.get() != Width::Narrow) {
        top.add(&mark("up", &thousands(votes), "f2"));
    }
    words.add(&top);
    words.add(&line(&card.summary, "f2 sm"));
    row.add(&words);
    row.add(&store.action(card, false));
    if card.others.is_empty() {
        all.add(&link(&row, &card.name, see_app(store, card)));
    } else {
        let sub = vbox(0);
        sub.set_margin_start(if store.width.get() == Width::Narrow {
            0
        } else {
            72
        });
        let list = vbox(0);
        list.set_no_show_all(true);
        let closed = count(card.others.len(), "other version", "other versions");
        let toggle = fold(&closed, "Hide other versions", &list, {
            let (store, others) = (store.clone(), card.others.clone());
            move |list| {
                for other in &others {
                    let row = hbox(12).class("row small");
                    let words = vbox(0).grow();
                    words.add(&line(&other.package, "b s13 nm"));
                    words.add(&line(&other.summary, "f2 sm"));
                    row.add(&words);
                    row.add(&badge(other));
                    row.add(&store.action(other, false));
                    list.add(&link(&row, &other.package, see_app(&store, other)));
                }
            }
        });
        words.add(&toggle);
        all.add(&link(&row, &card.name, see_app(store, card)));
        list.set_margin_bottom(12);
        sub.add(&list);
        all.add(&sub);
    }
    all
}

/// A small button that shows and hides `list`, which is built when first needed.
fn fold(
    closed: &str,
    open: &str,
    list: &gtk::Box,
    build: impl Fn(&gtk::Box) + 'static,
) -> gtk::Button {
    let toggle = gtk::Button::new().class("more").start();
    let content = hbox(6);
    let label = gtk::Label::new(Some(closed));
    content.add(&label);
    content.add(&draw::icon("down", 13));
    toggle.add(&content);
    let (closed, open, list) = (closed.to_string(), open.to_string(), list.downgrade());
    toggle.connect_clicked(move |_| {
        let Some(list) = list.upgrade() else { return };
        let show = !list.is_visible();
        if show && list.children().is_empty() {
            build(&list);
            list.foreach(|child| child.show_all());
        }
        list.set_visible(show);
        label.set_text(if show { &open } else { &closed });
    });
    toggle
}

// ---- one app -------------------------------------------------------------------------

fn app(store: &Rc<Store>, body: &gtk::Box, id: &str) {
    back(store, body);
    let host = vbox(0);
    let top = hbox(28);
    top.add(&bone(112, 112));
    let words = vbox(12).middle();
    words.add(&bone(260, 28));
    words.add(&bone(340, 16));
    top.add(&words);
    host.add(&top);
    host.add(&bone(-1, 330).top(28));
    body.add(&host);
    store.fill(
        &host,
        "app",
        json!({"id": id}),
        |store, host, answer| match answer {
            Ok(value) => app_page(store, host, &read(value)),
            Err(error) => failed(store, host, error),
        },
    );
}

fn app_page(store: &Rc<Store>, host: &gtk::Box, card: &Card) {
    let narrow = store.width.get() == Width::Narrow;
    let top = hbox(28);
    top.add(&draw::tile(card, if narrow { 88 } else { 112 }));
    let words = vbox(6).grow().middle();
    words.add(&para(&card.name, "h1"));
    words.add(&para(&card.summary, "f2 s15"));
    let facts = hbox(16).top(6);
    facts.add(&badge(card));
    if let Some(votes) = card.votes {
        facts.add(&mark("up", &format!("{} votes", thousands(votes)), "f2"));
    }
    if let Some(developer) = &card.developer {
        facts.add(&line(developer, "f2 sm"));
    }
    words.add(&facts);
    top.add(&words);
    let act = vbox(8).middle();
    let buttons = hbox(10);
    buttons.set_halign(if narrow { gtk::Align::Start } else { gtk::Align::End });
    let has_pacman_pkg =
        card.installed.as_deref().is_some_and(|v| !v.is_empty()) && !card.package.is_empty();
    let is_dmon_installed = card.source == "dmon" && card.installed.is_some();
    if has_pacman_pkg {
        let (this, app) = (store.clone(), card.clone());
        buttons.add(&button("Uninstall", "sec", move || sheets::remove(&this, &app)));
    } else if is_dmon_installed {
        let (this, app) = (store.clone(), card.clone());
        buttons.add(&button("Uninstall", "sec", move || sheets::remove_dmon(&this, &app)));
    }
    buttons.add(&store.action(card, true));
    act.add(&buttons);
    let hint = gtk::Label::new(None).class("f3 sm");
    hint.set_halign(if narrow { gtk::Align::Start } else { gtk::Align::End });
    let app = card.clone();
    store.watch(&hint, move |store, hint| {
        hint.set_text(&hint_for(store, &app))
    });
    act.add(&hint);
    if narrow {
        host.add(&top);
        host.add(&act.top(20));
    } else {
        top.add(&act);
        host.add(&top);
    }

    progress(store, host, card);
    if card.out_of_date.is_some() {
        host.add(&note("warning", "warn", "Someone reported this recipe as out of date. It may fail to build, or build an old version.").top(28));
    }
    shots(store, host, card);

    let wide = store.width.get() == Width::Wide;
    let columns = gtk::Box::new(
        if wide {
            gtk::Orientation::Horizontal
        } else {
            gtk::Orientation::Vertical
        },
        if wide { 48 } else { 32 },
    )
    .top(32);
    let left = vbox(32).grow();
    let about = vbox(10);
    about.add(&para("About", "h2"));
    if card.description.is_empty() {
        about.add(&para(&card.summary, "desc"));
    }
    for block in &card.description {
        let text = if block.kind == "item" {
            format!("•  {}", block.text)
        } else {
            block.text.clone()
        };
        let text = para(&text, "desc");
        text.set_max_width_chars(62);
        about.add(&text);
    }
    left.add(&about);
    if card.aur() {
        let recipe = hbox(12).class("note");
        recipe.add(&draw::icon("aur", 18).class("f1").top(1));
        let words = vbox(4).grow();
        words.add(&para("Built from a community recipe", "b f1"));
        words.add(&para("Archon builds it on your computer in a sandbox. Network access is off while it builds.", ""));
        let (this, app) = (store.clone(), card.clone());
        let view = gtk::Button::with_label("View build recipe")
            .class("more")
            .start()
            .top(4);
        view.connect_clicked(move |_| sheets::recipe(&this, &app, None));
        words.add(&view);
        recipe.add(&words);
        left.add(&recipe);
    }
    if card.game() && card.installed.is_some() {
        left.add(&hub_note(store, "This game is in your Gaming Hub. Playing it from there uses your performance settings."));
    }
    if !card.package.is_empty() && card.installed.is_none() {
        let part = vbox(0);
        part.add(&para("What will be installed", "h2"));
        let plan = vbox(14).top(8);
        plan.add(&para(
            &format!("Working out what {} needs…", card.name),
            "f2",
        ));
        part.add(&plan);
        left.add(&part);
        let name = card.name.clone();
        store.fill(
            &plan,
            "plan",
            json!({"packages": [card.package]}),
            move |_, host, answer| match answer {
                Ok(value) => plan_part(host, &name, &read(value)),
                Err(error) => host.add(&para(error, "f2")),
            },
        );
    }
    columns.add(&left);

    let right = vbox(0);
    right.set_size_request(if wide { 344 } else { -1 }, -1);
    if !card.package.is_empty() && matches!(card.source.as_str(), "official" | "aur") {
        let sources = vbox(0);
        right.add(&sources);
        let own = card.package.clone();
        store.fill(
            &sources,
            "versions",
            json!({"id": card.id}),
            move |store, host, answer| {
                if let Ok(value) = answer {
                    versions(store, host, &own, &read::<Versions>(value).versions);
                }
            },
        );
    }
    right.add(&details(card));
    columns.add(&right);
    host.add(&columns);
}

fn hint_for(store: &Store, card: &Card) -> String {
    match store.act(card) {
        Act::Install => match card.download_size {
            Some(bytes) if bytes > 0 => format!("{} download", size(bytes)),
            _ if card.aur() => "Built on your computer".into(),
            _ => String::new(),
        },
        Act::Queued => "Starts next".into(),
        Act::Open if card.game() => "Opens in Gaming Hub".into(),
        Act::Open | Act::Nothing if card.installed.is_some() => "Installed".into(),
        Act::Update => store
            .updates
            .borrow()
            .as_ref()
            .and_then(|u| u.of(&card.package))
            .map(|u| format!("to {}", u.to))
            .unwrap_or_default(),
        Act::Retry => "Failed".into(),
        Act::Unavailable => "The AUR can’t be reached".into(),
        Act::Working(_, Some(part)) => format!("{:.0}%", part * 100.0),
        Act::Working(..) => store
            .job_of(&card.package)
            .and_then(|j| j.started_at)
            .map(|t| format!("{} elapsed", clock(now() - t)))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// How many steps the job has, and which one it is at.
fn steps(job: &Job, aur: bool) -> (&'static [&'static str], usize) {
    let stage = job.stage.as_str();
    match job.kind.as_str() {
        "remove" => (
            &["Resolve", "Remove"],
            usize::from(matches!(stage, "install" | "finish")),
        ),
        _ if aur => {
            let at = match stage {
                "fetch" => 1,
                "build" => 2,
                "password" | "resolve" | "download" | "install" | "finish" if job.built => 3,
                _ => 0, // packages it needs come first
            };
            (&["Resolve", "Fetch sources", "Build", "Install"], at)
        }
        _ => (
            &["Resolve", "Download", "Install"],
            match stage {
                "download" => 1,
                "install" | "finish" => 2,
                _ => 0,
            },
        ),
    }
}

fn doing(job: &Job, name: &str) -> String {
    let some = |text: &str| {
        if job.detail.is_empty() {
            text.to_string()
        } else {
            job.detail.clone()
        }
    };
    match job.stage.as_str() {
        _ if job.question.is_some() => "Archon needs your answer to go on".into(),
        "password" => "Waiting for your password".into(),
        "download" => format!("Downloading {}", some("packages")),
        "fetch" => format!("Fetching the sources of {}", some(name)),
        "build" => format!("Building {}", some(name)),
        "install" if job.kind == "remove" => format!("Removing {}", some(name)),
        "install" => format!("Adding {} to your system", some(name)),
        "finish" => "Finishing up".into(),
        _ if job.kind == "remove" => "Checking what else is no longer needed".into(),
        _ => format!("Working out what {name} needs"),
    }
}

type Follow = Box<dyn Fn(&Job)>;

/// The job of this app while it runs, and how it ended.
fn progress(store: &Rc<Store>, host: &gtk::Box, card: &Card) {
    let place = vbox(0);
    host.add(&place);
    let shown: RefCell<(String, Option<Follow>)> = RefCell::default();
    let (this, app) = (store.clone(), card.clone());
    store.watch(&place, move |store, place| {
        let job = store.job_of(&app.package).filter(|j| {
            j.live()
                || (now() - j.finished_at.unwrap_or(0) < 3600
                    && (j.status != "done" || (j.kind == "install") == app.installed.is_some()))
        });
        let key = job
            .as_ref()
            .map(|j| format!("{} {} {}", j.id, j.status, j.question.is_some()))
            .unwrap_or_default();
        if shown.borrow().0 != key {
            clear(place);
            let follow = job.as_ref().and_then(|job| panel(&this, place, &app, job));
            place.show_all();
            shown.replace((key, follow));
        }
        if let (Some(job), Some(follow)) = (&job, &shown.borrow().1) {
            follow(job);
        }
    });
}

fn panel(store: &Rc<Store>, place: &gtk::Box, card: &Card, job: &Job) -> Option<Follow> {
    let log = |classes: &str, text: &str| {
        let (store, job) = (store.clone(), job.clone());
        button(text, classes, move || store.show_log(&job))
    };
    if job.running() {
        let panel = vbox(18).class("work-p").top(28);
        let (names, _) = steps(job, card.aur());
        let row = hbox(12);
        let mut parts = Vec::new();
        for (i, name) in names.iter().enumerate() {
            if i > 0 {
                row.add(&vbox(0).class("sep").grow().middle());
            }
            let step = hbox(10).class("st");
            let (ring, dot) = (Ring::new(20), hbox(0).class("dot").middle());
            let tick = draw::icon("check", 12);
            tick.set_no_show_all(true);
            tick.set_hexpand(true);
            dot.set_hexpand(false); // the tick fills the dot, not the row
            dot.add(&tick);
            ring.area.set_no_show_all(true);
            dot.set_no_show_all(true);
            step.add(&ring.area);
            step.add(&dot);
            step.add(&gtk::Label::new(Some(name)));
            row.add(&step);
            parts.push((step, ring, dot, tick));
        }
        panel.add(&row);
        let foot = hbox(16).class("wl");
        let words = vbox(2).grow().middle();
        let (what, sub) = (line("", ""), line("", "f3 sm"));
        words.add(&what);
        words.add(&sub);
        foot.add(&words);
        if job.question.is_some() {
            let this = store.clone();
            foot.add(&button("Answer", "pri xs", move || {
                this.asked.replace(None);
                sheets::follow_question(&this);
            }));
        }
        foot.add(&log("gh xs", "Show details"));
        let (this, id) = (store.clone(), job.id.clone());
        let cancel = button("Cancel", "sec xs", move || this.cancel(&id));
        foot.add(&cancel);
        panel.add(&foot);
        place.add(&panel);
        let (name, aur) = (card.name.clone(), card.aur());
        return Some(Box::new(move |job| {
            let (_, at) = steps(job, aur);
            for (i, (step, ring, dot, tick)) in parts.iter().enumerate() {
                has(step, "now", i == at);
                has(step, "dn", i < at);
                ring.area.set_visible(i == at);
                ring.set(job.fraction.filter(|_| i == at));
                dot.set_visible(i != at);
                has(dot, "done", i < at);
                tick.set_visible(i < at);
            }
            what.set_text(&doing(job, &name));
            let mut facts = Vec::new();
            if job.changing {
                facts.push("Can’t cancel while files are being installed".to_string());
            } else {
                if let Some(part) = job.fraction {
                    facts.push(format!("{:.0}%", part * 100.0));
                }
                if let Some(rate) = job.bytes_per_second.filter(|r| *r > 0) {
                    facts.push(format!("{}/s", size(rate)));
                }
                facts.push(format!(
                    "{} elapsed",
                    clock(now() - job.started_at.unwrap_or_else(now))
                ));
            }
            sub.set_text(&facts.join(", "));
            cancel.set_sensitive(!job.changing);
        }));
    }
    match job.status.as_str() {
        "failed" | "interrupted" => {
            let panel = hbox(14).class("work-p").top(28);
            panel.add(&draw::icon("warning", 18).class("bad-ink").top(3));
            if let Some(icon) = panel.children().first() {
                icon.set_valign(gtk::Align::Start);
            }
            let words = vbox(6).grow();
            let what = match job.kind.as_str() {
                "remove" => "removed",
                _ if job.error.as_ref().is_some_and(|e| e.code == "build") => "built",
                _ => "installed",
            };
            words.add(&para(
                &format!("{} couldn’t be {what}", card.name),
                "h3 s16",
            ));
            let reason = job
                .error
                .as_ref()
                .map_or("Archon was stopped before it had finished.", |e| {
                    e.message.as_str()
                });
            words.add(&para(reason, "f2"));
            // say only what is certain
            words.add(
                &para(
                    &if job.changed.is_empty() {
                        "Nothing on your system was changed.".into()
                    } else {
                        format!("Already changed: {}.", job.changed.join(", "))
                    },
                    "",
                )
                .top(4),
            );
            let buttons = hbox(8).top(10);
            let (this, app, removing) = (store.clone(), card.clone(), job.kind == "remove");
            buttons.add(&button("Retry", "sec", move || {
                if removing {
                    sheets::remove(&this, &app)
                } else {
                    sheets::install(&this, &app)
                }
            }));
            buttons.add(&log("gh", "View log"));
            words.add(&buttons);
            panel.add(&words);
            place.add(&panel);
        }
        "done" => {
            let time = clock(job.finished_at.unwrap_or(0) - job.started_at.unwrap_or(0));
            let text = match job.kind.as_str() {
                "remove" => format!("{} was removed.", card.name),
                _ if card.aur() => {
                    format!("{} is installed. Built and installed in {time}.", card.name)
                }
                _ => format!("{} is installed. Finished in {time}.", card.name),
            };
            let done = note("check", "good", &text).top(28);
            if card.game() && card.installed.is_some() {
                done.add(&button("Show in Gaming Hub", "sec xs", {
                    let (this, app) = (store.clone(), card.clone());
                    move || this.open(&app)
                }));
            }
            done.add(&log("gh xs", "Show details"));
            place.add(&done);
        }
        _ => {}
    }
    None
}

fn no_shots(text: &str) -> gtk::Box {
    let empty = hbox(14).class("nosh").top(28);
    empty.add(&draw::icon("picture", 18));
    empty.add(&para(text, "").grow());
    empty
}

fn shots(store: &Rc<Store>, host: &gtk::Box, card: &Card) {
    if card.screenshots.is_empty() {
        if matches!(card.source.as_str(), "aur" | "official") {
            host.add(&no_shots(if card.aur() { "No screenshots. AUR recipes don’t include them, so the details below are the best guide." } else { "No screenshots yet for this app." }));
        }
        return;
    }
    let height = match store.width.get() {
        Width::Wide => 330,
        Width::Medium => 300,
        Width::Narrow => 260,
    };
    let place = vbox(0);
    let strip = hbox(16);
    strip.set_margin_bottom(14);
    let left = Rc::new(std::cell::Cell::new(card.screenshots.len().min(8)));
    for shot in card.screenshots.iter().take(8) {
        let picture = Picture::new([12.0; 4]);
        let area = picture.area.clone();
        area.set_size_request(height * 16 / 10, height);
        let caption = shot
            .caption
            .clone()
            .unwrap_or_else(|| format!("Screenshot of {}", card.name));
        strip.add(&area.clone().named(&caption));
        area.set_tooltip_text(shot.caption.as_deref());
        // makers move their pictures without telling the catalogue
        let (left, weak, gone) = (left.clone(), place.downgrade(), area.downgrade());
        let missing = move || {
            left.set(left.get() - 1);
            if let Some(area) = gone.upgrade() {
                area.hide();
            }
            if let Some(place) = weak.upgrade().filter(|_| left.get() == 0) {
                clear(&place);
                place.add(&no_shots(
                    "The screenshots of this app could not be loaded.",
                ));
                place.show_all();
            }
        };
        show_picture(
            picture,
            &shot.url,
            height * 2,
            height,
            move |area, ratio| {
                area.set_size_request((f64::from(height) * ratio.clamp(0.4, 2.4)) as i32, height);
            },
            missing,
        );
    }
    place.add(&scroller(&strip, true).top(28));
    host.add(&place);
}

pub fn needs(name: &str, plan: &Plan) -> String {
    let mut text = format!("{name} needs {}.", count(plan.total, "package", "packages"));
    if plan.already > 0 {
        text.push_str(&format!(
            " {} already on your system.",
            if plan.already == 1 {
                "1 is".into()
            } else {
                format!("{} are", plan.already)
            }
        ));
    }
    if plan.official > 0 {
        text.push_str(&format!(
            " {} will be downloaded from {}.",
            plan.official,
            plan.origin()
        ));
    }
    if plan.aur > 0 {
        text.push_str(&format!(" {} will be built from the AUR.", plan.aur));
    }
    text
}

fn plan_part(host: &gtk::Box, name: &str, plan: &Plan) {
    let text = para(&needs(name, plan), "f2");
    text.set_max_width_chars(62);
    host.add(&text);
    let tree = vbox(0).class("tree");
    tree.set_no_show_all(true);
    let (items, rows) = (plan.items.clone(), tree.clone());
    let toggle = fold(
        "Show what it needs",
        "Hide what it needs",
        &rows,
        move |list| tree_rows(list, &items),
    );
    host.add(&toggle);
    host.add(&tree);
}

/// The app, everything new it brings, and the first of what is there already.
fn tree_rows(list: &gtk::Box, items: &[Item]) {
    let wanted: BTreeSet<&str> = items
        .iter()
        .filter(|i| i.requested)
        .map(|i| i.name.as_str())
        .collect();
    let direct = |i: &Item| i.required_by.iter().any(|r| wanted.contains(r.as_str()));
    let mut order: Vec<&Item> = items
        .iter()
        .filter(|i| i.requested || !i.installed)
        .collect();
    let there: Vec<&Item> = items
        .iter()
        .filter(|i| i.installed && !i.requested)
        .collect();
    order.sort_by_key(|i| (!i.requested, !direct(i)));
    order.extend(there.iter().filter(|i| direct(i)).take(8));
    let hidden = items.len() - order.len();
    for item in order {
        let row = hbox(10);
        row.set_size_request(-1, 34);
        row.set_margin_start(if item.requested {
            0
        } else if direct(item) {
            24
        } else {
            48
        });
        row.add(&line(&item.name, if item.requested { "b" } else { "" }).grow());
        row.add(&if item.installed {
            mark("check", "Installed", "f3")
        } else if item.source == "aur" {
            mark("aur", "AUR", "f2")
        } else {
            mark("official", "Official", "f2")
        });
        list.add(&row);
    }
    if hidden > 0 {
        let row = hbox(10);
        row.set_size_request(-1, 34);
        row.set_margin_start(24);
        row.add(&line(&format!("{hidden} more"), "f2").grow());
        row.add(&mark("check", "Installed", "f3"));
        list.add(&row);
    }
}

fn versions(store: &Rc<Store>, host: &gtk::Box, own: &str, all: &[Card]) {
    let all: Vec<&Card> = all
        .iter()
        .filter(|c| store.show_aur.get() || !c.aur() || c.package == own)
        .collect();
    if all.len() < 2 {
        return;
    }
    host.add(&para("Source", "h2"));
    host.set_margin_bottom(32);
    let list = vbox(8).top(12);
    let own_first = all
        .iter()
        .filter(|c| c.package == own)
        .chain(all.iter().filter(|c| c.package != own));
    for (i, card) in own_first.enumerate() {
        let on = card.package == own;
        let option = gtk::Button::new().class("op");
        has(&option, "on", on);
        let row = hbox(12);
        let dot = vbox(0).class("rd").top(4);
        dot.set_valign(gtk::Align::Start);
        row.add(&dot);
        let words = vbox(6).grow();
        words.add(&badge(card));
        let why = if card.aur() {
            format!("{}, built on your computer.", card.package)
        } else {
            "Recommended. Updates with your system, no building.".into()
        };
        words.add(&para(&why, "f2 sm"));
        row.add(&words);
        option.add(&row);
        let go = see_app(store, card);
        option.connect_clicked(move |_| {
            if !on {
                go()
            }
        });
        option.set_no_show_all(i >= 4);
        list.add(&option);
    }
    let hidden = all.len().saturating_sub(4);
    if hidden > 0 {
        let rows = list.downgrade();
        let more = gtk::Button::with_label(&count(hidden, "more version", "more versions"))
            .class("more")
            .start();
        more.connect_clicked(move |me| {
            if let Some(rows) = rows.upgrade() {
                for row in rows.children() {
                    row.set_no_show_all(false);
                    row.show_all();
                }
            }
            me.hide();
        });
        list.add(&more);
    }
    host.add(&list);
}

fn details(card: &Card) -> gtk::Box {
    let part = vbox(4);
    part.add(&para("Details", "h2"));
    let list = vbox(0);
    let from = match card.source.as_str() {
        "aur" => "AUR".to_string(),
        "dmon" => "Dmon".into(),
        "local" => "This computer".into(),
        _ => card.repo.as_ref().map_or("Official".into(), |r| {
            format!(
                "{}, {r}",
                if from_arch(Some(r)) {
                    "Official"
                } else {
                    "Other repository"
                }
            )
        }),
    };
    let filled = |text: Option<String>| text.filter(|t| !t.trim().is_empty());
    let bytes = |n: Option<u64>| n.filter(|n| *n > 0).map(size);
    let rows = [
        (
            "Version",
            filled(card.version.clone()).or_else(|| filled(card.installed.clone())),
        ),
        (
            "Installed",
            filled(card.installed.clone()).filter(|v| Some(v) != card.version.as_ref()),
        ),
        ("Package", filled(Some(card.package.clone()))),
        ("Source", Some(from)),
        ("Download", bytes(card.download_size)),
        ("Disk space", bytes(card.installed_size)),
        ("Licence", filled(card.license.clone())),
        (
            "Maintainer",
            filled(card.maintainer.clone())
                .or_else(|| card.aur().then(|| "Nobody at the moment".into())),
        ),
        (
            "Updated",
            card.updated_at
                .map(day)
                .or_else(|| card.updated.as_deref().map(build_date)),
        ),
        ("Added", card.installed_at.map(day)),
    ];
    let mut last = None;
    for (name, value) in rows.into_iter().filter_map(|(n, v)| Some((n, v?))) {
        let row = hbox(16).class("row small line s13");
        row.add(&gtk::Label::new(Some(name)).class("f3"));
        let text = line(&value, "b").grow();
        text.set_xalign(1.0);
        text.set_selectable(false);
        text.set_tooltip_text(Some(&value));
        row.add(&text);
        list.add(&row);
        last = Some(row);
    }
    if let Some(last) = last {
        has(&last, "line", false);
    }
    part.add(&list);
    if let Some(page) = card
        .homepage
        .clone()
        .filter(|p| p.starts_with("https://") || p.starts_with("http://"))
    {
        let open = gtk::Button::with_label("Visit website")
            .class("more")
            .start();
        open.set_tooltip_text(Some(&page));
        open.connect_clicked(move |_| {
            let _ =
                gtk::gio::AppInfo::launch_default_for_uri(&page, gtk::gio::AppLaunchContext::NONE);
        });
        part.add(&open);
    }
    part
}

// ---- installed -----------------------------------------------------------------------

fn installed(store: &Rc<Store>, body: &gtk::Box) {
    body.add(&para("Installed", "h1"));
    let narrow = store.width.get() == Width::Narrow;
    let tools = gtk::Box::new(
        if narrow {
            gtk::Orientation::Vertical
        } else {
            gtk::Orientation::Horizontal
        },
        12,
    )
    .top(20);
    tools.set_margin_bottom(12);
    let (field, entry) = field("Search installed apps");
    tools.add(&field.grow());
    let filter = Rc::new(RefCell::new("all"));
    let cards: Rc<RefCell<Vec<Card>>> = Rc::default();
    let sort = gtk::ComboBoxText::new().middle().named("Sort by");
    for (id, name) in [
        ("name", "Sort by name"),
        ("size", "Sort by size"),
        ("date", "Sort by date"),
    ] {
        sort.append(Some(id), name);
    }
    sort.set_active_id(Some("name"));
    let list = vbox(0);
    let show: Rc<dyn Fn()> = Rc::new({
        let (store, cards, filter) = (store.clone(), cards.clone(), filter.clone());
        let (entry, sort, list) = (entry.downgrade(), sort.downgrade(), list.downgrade());
        move || {
            let (Some(entry), Some(sort), Some(list)) =
                (entry.upgrade(), sort.upgrade(), list.upgrade())
            else {
                return;
            };
            let word = entry.text().to_lowercase();
            let mut shown: Vec<Card> = cards
                .borrow()
                .iter()
                .filter(|c| {
                    (*filter.borrow() == "all" || *filter.borrow() == c.source)
                        && (c.name.to_lowercase().contains(&word) || c.package.contains(&word))
                })
                .cloned()
                .collect();
            match sort.active_id().as_deref() {
                Some("size") => shown.sort_by_key(|c| std::cmp::Reverse(c.installed_size)),
                Some("date") => shown.sort_by_key(|c| std::cmp::Reverse(c.installed_at)),
                _ => {}
            }
            clear(&list);
            installed_rows(&store, &list, &shown);
            list.show_all();
            store.changed();
        }
    });
    let again = show.clone();
    let choices = segments(
        &[
            ("all", "All"),
            ("official", "Official"),
            ("aur", "AUR"),
            ("dmon", "Dmon"),
        ],
        filter,
        move || again(),
    );
    tools.add(&choices);
    tools.add(&sort);
    let again = show.clone();
    on_typing(&entry, move |_| again());
    let again = show.clone();
    sort.connect_changed(move |_| again());
    body.add(&tools);
    let host = vbox(0);
    let bones = vbox(0);
    loading_rows(store, &bones, 8);
    host.add(&bones);
    body.add(&host);
    body.add(&list);
    store.fill(
        &host,
        "installed",
        json!({}),
        move |store, host, answer| match answer {
            Ok(value) => {
                cards.replace(read::<Apps>(value).apps);
                show();
            }
            Err(error) => failed(store, host, error),
        },
    );
}

fn installed_rows(store: &Rc<Store>, host: &gtk::Box, cards: &[Card]) {
    if cards.is_empty() {
        host.add(&para("No installed app matches that.", "f2").top(24));
        return;
    }
    let list = vbox(0).class("lst");
    let wide = store.width.get() != Width::Narrow;
    let groups: [gtk::SizeGroup; 4] =
        std::array::from_fn(|_| gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal));
    let columns = |row: &gtk::Box, cells: [gtk::Widget; 4]| {
        for (i, cell) in cells.into_iter().enumerate() {
            if wide || i == 3 {
                groups[i].add_widget(&cell);
                row.add(&cell);
            }
        }
    };
    let top = hbox(24).class("row small line f3 sm");
    top.add(&line("App", "").grow());
    columns(
        &top,
        [
            line("Source", "").upcast(),
            line("Size", "").upcast(),
            line("Added", "").upcast(),
            line("", "").upcast(),
        ],
    );
    list.add(&top);
    for (i, card) in cards.iter().enumerate() {
        let row = hbox(24).class("row");
        let app = hbox(14).grow();
        app.add(&draw::tile(card, 44));
        let words = vbox(0).grow().middle();
        words.add(&line(&card.name, "nm"));
        words.add(&line(
            card.installed
                .as_deref()
                .filter(|v| !v.is_empty())
                .unwrap_or(&card.summary),
            "f3 sm",
        ));
        app.add(&words);
        row.add(&app);
        let remove = hbox(0).middle();
        if card.removable {
            let (this, app) = (store.clone(), card.clone());
            remove.pack_end(
                &button("Remove", "sec xs", move || sheets::remove(&this, &app)),
                false,
                false,
                0,
            );
        } else {
            remove.pack_end(&store.action(card, false), false, false, 0);
        }
        columns(
            &row,
            [
                {
                    let cell = hbox(0).middle();
                    cell.add(&badge(card));
                    cell.upcast()
                },
                line(&card.installed_size.map(size).unwrap_or_default(), "f2")
                    .middle()
                    .upcast(),
                line(&card.installed_at.map(day).unwrap_or_default(), "f2")
                    .middle()
                    .upcast(),
                remove.upcast(),
            ],
        );
        let row = link(&row, &card.name, see_app(store, card));
        has(&row, "line", i + 1 < cards.len());
        list.add(&row);
    }
    host.add(&list);
}

// ---- updates -------------------------------------------------------------------------

fn change(from: &str, to: &str) -> gtk::Box {
    let change = hbox(8).class("sm");
    change.add(&line(from, "f2"));
    change.add(&gtk::Label::new(Some("→")).class("f2"));
    change.add(&line(to, "b"));
    change
}

fn updates(store: &Rc<Store>, body: &gtk::Box) {
    let top = hbox(16);
    top.add(&para("Updates", "h1").grow());
    let this = store.clone();
    let check = button("Check again", "gh xs", move || this.check_updates());
    store.watch(&check, |store, check| {
        check.set_sensitive(!store.checking());
        check.set_label(if store.checking() {
            "Checking…"
        } else {
            "Check again"
        });
    });
    top.add(&check);
    body.add(&top);
    let all = store.updates.borrow().clone();
    let Some(all) = all else {
        body.add(&para("Asking Arch and the AUR what is new…", "f2").top(8));
        let rows = vbox(0).top(24);
        loading_rows(store, &rows, 6);
        body.add(&rows);
        return;
    };
    body.add(
        &line(
            &format!(
                "Last checked: {}",
                when(store.updates_at.get()).to_lowercase()
            ),
            "f3 sm",
        )
        .top(4),
    );
    if let Some(problem) = &all.system_problem {
        body.add(
            &note(
                "warning",
                "warn",
                &format!("Archon could not check for system updates. {problem}"),
            )
            .top(24),
        );
    }
    if all.count(store.show_aur.get()) == 0 {
        if all.system_problem.is_none() {
            let done = message(
                "check",
                "Everything is up to date",
                "Restart is not needed.",
            );
            body.add(&done);
        }
        return;
    }
    if !all.system.is_empty() {
        system_updates(store, body, &all);
    }
    if !all.aur.is_empty() && store.show_aur.get() {
        let part = vbox(0).top(36);
        let head = hbox(20);
        head.set_margin_bottom(16);
        let words = vbox(4).grow();
        words.add(&para("AUR apps", "h2"));
        words.add(&para(
            "Each one is rebuilt on your computer. Update them in any order.",
            "f2",
        ));
        head.add(&words);
        if all.aur.len() > 1 {
            let (this, packages) = (
                store.clone(),
                all.aur
                    .iter()
                    .flat_map(|u| u.packages.clone())
                    .collect::<Vec<_>>(),
            );
            let every = button("Update all", "sec", move || {
                sheets::update(
                    &this,
                    &Card {
                        name: "all AUR apps".into(),
                        ..Card::default()
                    },
                    packages.clone(),
                )
            });
            every.set_valign(gtk::Align::Start);
            head.add(&every);
        }
        part.add(&head);
        let list = vbox(0).class("lst");
        for (i, update) in all.aur.iter().enumerate() {
            let card = update.app.clone().unwrap_or_default();
            let row = hbox(16).class("row");
            row.add(&draw::tile(&card, 44));
            let words = vbox(2).grow().middle();
            words.add(&line(&card.name, "nm"));
            words.add(&change(&update.from, &update.to));
            row.add(&words);
            row.add(&store.action(&card, false));
            let row = link(&row, &card.name, see_app(store, &card));
            has(&row, "line", i + 1 < all.aur.len());
            list.add(&row);
        }
        part.add(&list);
        body.add(&part);
    }
}

fn system_updates(store: &Rc<Store>, body: &gtk::Box, all: &Updates) {
    let part = vbox(12).top(24);
    let head = hbox(20);
    let words = vbox(4).grow();
    words.add(&para("System and official apps", "h2"));
    words.add(&para(
        &format!(
            "{}. Arch updates these together to keep them working with each other.",
            count(all.system.len(), "package", "packages")
        ),
        "f2",
    ));
    head.add(&words);
    let this = store.clone();
    let update = button("Update system", "pri", move || system_update(&this));
    update.set_valign(gtk::Align::Start);
    store.watch(&update, |store, update| {
        let busy = store
            .jobs
            .borrow()
            .iter()
            .find(|j| j.kind == "upgrade" && j.live())
            .map(|j| {
                if j.queued() {
                    "Queued"
                } else {
                    working_word(j)
                }
            });
        update.set_sensitive(busy.is_none());
        update.set_label(busy.unwrap_or("Update system"));
    });
    head.add(&update);
    part.add(&head);
    if all.restart {
        part.add(&note("restart", "warn", "Restart your computer afterwards. This update changes the kernel or another part that only loads at start."));
    }
    let list = vbox(0).class("lst");
    let (apps, others): (Vec<&Update>, Vec<&Update>) =
        all.system.iter().partition(|u| u.app.is_some());
    for (i, update) in apps.iter().enumerate() {
        let Some(card) = &update.app else { continue };
        let row = hbox(16).class("row");
        row.add(&draw::tile(card, 44));
        let words = vbox(2).grow().middle();
        words.add(&line(&card.name, "nm"));
        words.add(&change(&update.from, &update.to));
        row.add(&words);
        let row = link(&row, &card.name, see_app(store, card));
        has(&row, "line", i + 1 < apps.len() || !others.is_empty());
        list.add(&row);
    }
    if !others.is_empty() {
        let rows = vbox(0);
        let others: Vec<Update> = others.into_iter().cloned().collect();
        let add = move |rows: &gtk::Box| {
            for update in &others {
                let row = hbox(16).class("row small");
                row.add(&line(&update.package, "s13").grow());
                row.add(&change(&update.from, &update.to));
                rows.add(&row);
            }
        };
        if apps.is_empty() {
            add(&rows);
        } else {
            rows.set_no_show_all(true);
            let closed = count(
                all.system.len() - apps.len(),
                "other package",
                "other packages",
            );
            list.add(&fold(&closed, "Hide other packages", &rows, add).top(8));
        }
        list.add(&rows);
    }
    part.add(&list);
    body.add(&part);
}

pub fn system_update(store: &Rc<Store>) {
    let this = store.clone();
    store.request("update_system", json!({}), move |value: Value| {
        if value["opened"] == "dmon" {
            this.say("Opening Dmon’s update window")
        } else {
            this.go(Page::Activity)
        }
    });
}

// ---- activity ------------------------------------------------------------------------

fn activity(store: &Rc<Store>, body: &gtk::Box) {
    body.add(&para("Activity", "h1"));
    let jobs = store.jobs.borrow().clone();
    let (live, past): (Vec<Job>, Vec<Job>) = jobs.into_iter().partition(Job::live);
    if live.is_empty() && past.is_empty() {
        body.add(&message(
            "activity",
            "Nothing yet",
            "What you install, update and remove appears here.",
        ));
        return;
    }
    if !live.is_empty() {
        body.add(&para("Now", "h2").top(24));
        let list = vbox(0).class("lst").top(12);
        let count = live.len();
        // the running one first, then in the order they will run
        for (i, job) in live.into_iter().rev().enumerate() {
            let row = live_row(store, &job);
            has(&row, "line", i + 1 < count);
            list.add(&row);
        }
        body.add(&list);
    }
    if past.is_empty() {
        return;
    }
    body.add(&para("Earlier", "h2").top(32));
    let list = vbox(0).class("lst").top(12);
    let shown = past.len().min(60);
    for (i, job) in past.iter().take(shown).enumerate() {
        let row = hbox(16).class("row");
        let words = vbox(0).grow().middle();
        words.add(&line(&job.title, "b nm"));
        let info = match (&job.error, job.kind.as_str()) {
            (Some(error), _) => error.message.clone(),
            _ if job.status == "cancelled" => "Stopped before anything was changed".into(),
            (_, "setup") => "AUR apps can be installed now".into(),
            _ => count(
                job.changed.len().max(job.packages.len()),
                "package",
                "packages",
            ),
        };
        words.add(&line(&info, "f2 sm"));
        row.add(&words);
        let (icon, word, tone) = match (job.status.as_str(), job.kind.as_str()) {
            ("done", "remove") => ("check", "Removed", "f2"),
            ("done", "upgrade") => ("check", "Updated", "f2"),
            ("done", "setup") => ("check", "Done", "f2"),
            ("done", _) => ("check", "Installed", "f2"),
            ("cancelled", _) => ("cross", "Cancelled", "f2"),
            ("interrupted", _) => ("warning", "Interrupted", "bad-ink"),
            _ => ("warning", "Failed", "bad-ink"),
        };
        row.add(&mark(icon, word, tone));
        if store.width.get() != Width::Narrow {
            let time = line(&when(job.finished_at.unwrap_or(job.created_at)), "f3 sm");
            time.set_size_request(100, -1);
            time.set_xalign(1.0);
            row.add(&time);
        }
        let (this, job) = (store.clone(), job.clone());
        let row = link(&row, &format!("Log for {}", job.title), move || {
            this.show_log(&job)
        });
        has(&row, "line", i + 1 < shown);
        list.add(&row);
    }
    body.add(&list);
}

fn live_row(store: &Rc<Store>, job: &Job) -> gtk::Box {
    let row = hbox(16).class("row");
    let ring = Ring::new(32);
    if job.running() {
        row.add(&ring.area);
    } else {
        let dot = hbox(0).class("dot large").middle();
        let icon = draw::icon("activity", 16);
        icon.set_hexpand(true);
        dot.add(&icon);
        row.add(&dot);
    }
    let words = vbox(0).grow().middle();
    let verb = match job.kind.as_str() {
        "remove" => "Removing ",
        "install" => "Installing ",
        _ => "",
    };
    words.add(&line(&format!("{verb}{}", job.title), "b"));
    let sub = line("Queued", "f2 sm");
    words.add(&sub);
    row.add(&words);
    let (this, id) = (store.clone(), job.id.clone());
    let answer = button("Answer", "pri xs", move || {
        this.asked.replace(None);
        sheets::follow_question(&this);
    });
    answer.set_no_show_all(true);
    row.add(&answer);
    let (this, logged) = (store.clone(), job.clone());
    row.add(&button("Show details", "gh xs", move || {
        this.show_log(&logged)
    }));
    let this = store.clone();
    let cancel = button("Cancel", "sec xs", move || this.cancel(&id));
    row.add(&cancel);
    let id = job.id.clone();
    store.watch(&row, move |store, _| {
        let jobs = store.jobs.borrow();
        let Some(job) = jobs.iter().find(|j| j.id == id && j.running()) else {
            return;
        };
        ring.set(job.fraction);
        let part = job.fraction.map_or_else(
            || {
                format!(
                    "{} elapsed",
                    clock(now() - job.started_at.unwrap_or_else(now))
                )
            },
            |p| format!("{:.0}%", p * 100.0),
        );
        sub.set_text(&format!("{}. {part}", doing(job, &job.title)));
        cancel.set_sensitive(!job.changing);
        answer.set_visible(job.question.is_some());
    });
    row
}

// ---- settings ------------------------------------------------------------------------

fn settings(store: &Rc<Store>, body: &gtk::Box) {
    body.add(&para("Settings", "h1"));
    let part = |title: &str| {
        body.add(&para(title, "h2").top(28));
        let list = vbox(0).class("lst").top(12);
        body.add(&list);
        list
    };
    let row = |list: &gtk::Box, title: &str, text: &str, control: &gtk::Widget| {
        let row = hbox(16).class("row");
        let words = vbox(2).grow().middle();
        words.add(&para(title, "b"));
        words.add(&para(text, "f2 sm"));
        row.add(&words);
        row.add(control);
        list.add(&row);
    };
    let theme = part("Theme");
    match theme::name() {
        Some(name) => row(
            &theme,
            &name,
            "Archon follows your Dmon theme.",
            button(
                "Open Dmon Themes",
                "sec xs",
                open_dmon(store, "dmon:themes"),
            )
            .upcast_ref(),
        ),
        None => row(
            &theme,
            "Dmon Void",
            "Archon follows your theme when it runs on Dmon.",
            vbox(0).upcast_ref(),
        ),
    }
    let aur = part("AUR");
    let switch = gtk::Switch::new().middle().named("Show AUR apps");
    switch.set_active(store.show_aur.get());
    let done = Cell::new(store.show_aur.get());
    let this = store.clone();
    switch.connect_active_notify(move |switch| {
        if done.replace(switch.is_active()) != switch.is_active() {
            this.flip_aur(switch.is_active());
        }
    });
    row(
        &aur,
        "Show AUR apps",
        "Include community recipes in search and browsing.",
        switch.upcast_ref(),
    );
}
