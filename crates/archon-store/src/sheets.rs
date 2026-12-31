//! Decisions: what an install or a removal does, and questions from pacman.
use std::rc::Rc;

use gtk::prelude::*;
use serde_json::json;

use crate::draw::{self, Ring};
use crate::model::*;
use crate::store::{Store, Width};
use crate::widgets::*;
use crate::{client, pages};

struct Sheet {
    body: gtk::Box,
    foot: gtk::Box,
}

pub fn close(store: &Rc<Store>) {
    store.close_cover();
}

fn closing(store: &Rc<Store>) -> impl Fn() + 'static {
    let store = store.clone();
    move || {
        let store = store.clone();
        // the button that was pressed goes away with the sheet
        gtk::glib::idle_add_local_once(move || close(&store));
    }
}

fn sheet(store: &Rc<Store>, width: i32, name: &str) -> Sheet {
    let narrow = store.width.get() == Width::Narrow;
    let all = vbox(0).class("sheet").named(name);
    all.set_halign(if narrow {
        gtk::Align::Fill
    } else {
        gtk::Align::Center
    });
    all.set_valign(if narrow {
        gtk::Align::End
    } else {
        gtk::Align::Center
    });
    all.set_margin(20);
    all.set_size_request(if narrow { -1 } else { width }, -1);
    let (body, foot) = (vbox(20).class("sb"), hbox(10).class("sf"));
    let scroll = scroller(&body, false);
    scroll.set_propagate_natural_height(true);
    let most = (store.window.allocated_height() - 140).max(200);
    scroll.set_max_content_height(most);
    // GTK guesses the height from unwrapped text; the real one is known once there is a width
    let weak = scroll.downgrade();
    body.connect_size_allocate(move |body, place| {
        let want = body.preferred_height_for_width(place.width()).1.min(most);
        let weak = weak.clone();
        gtk::glib::idle_add_local_once(move || {
            if let Some(scroll) = weak.upgrade().filter(|s| s.min_content_height() != want) {
                scroll.set_min_content_height(want);
            }
        });
    });
    all.add(&scroll);
    all.add(&foot);
    store.cover(&all);
    Sheet { body, foot }
}

fn fill_foot(foot: &gtk::Box, buttons: &[gtk::Button]) {
    clear(foot);
    for button in buttons.iter().rev() {
        foot.pack_end(button, false, false, 0);
    }
    foot.show_all();
}

fn head(card: &Card, title: &str, below: &gtk::Widget) -> gtk::Box {
    let head = hbox(16);
    head.add(&draw::tile(card, 56));
    let words = vbox(4).grow().middle();
    words.add(&para(title, "h2"));
    words.add(below);
    head.add(&words);
    head
}

/// Shows what installing does, then does it when that was approved.
pub fn install(store: &Rc<Store>, card: &Card) {
    review(store, card, vec![card.package.clone()], false);
}

/// Updates of AUR apps. Asks only when more than the app itself changes.
pub fn update(store: &Rc<Store>, card: &Card, packages: Vec<String>) {
    review(store, card, packages, true);
}

fn review(store: &Rc<Store>, card: &Card, packages: Vec<String>, update: bool) {
    let sheet = sheet(store, 600, &format!("Install {}", card.name));
    let wait = hbox(14);
    wait.add(&Ring::new(20).area);
    wait.add(&para(&format!("Working out what {} needs…", card.name), "").grow());
    sheet.body.add(&wait);
    sheet.body.show_all();
    fill_foot(&sheet.foot, &[button("Cancel", "sec", closing(store))]);
    let (this, card, open) = (store.clone(), card.clone(), alive(&sheet.body));
    client::call("plan", &json!({"packages": packages}), move |answer| {
        if !open.get() {
            return; // cancelled meanwhile
        }
        clear(&sheet.body);
        match answer {
            Ok(value) => decide(&this, &sheet, &card, &read(&value), update),
            Err(error) => {
                sheet
                    .body
                    .add(&para(&format!("{} can’t be installed", card.name), "h2"));
                sheet.body.add(&para(&error, "f2"));
                fill_foot(&sheet.foot, &[button("Close", "sec", closing(&this))]);
            }
        }
        sheet.body.show_all();
        sheet.foot.child_focus(gtk::DirectionType::TabForward);
    });
}

fn start(store: &Rc<Store>, card: &Card, plan: &Plan) -> impl Fn() + 'static {
    let (store, title, packages) = (store.clone(), card.name.clone(), plan.packages.clone());
    move || {
        let title = if title == "all AUR apps" {
            "AUR updates"
        } else {
            &title
        };
        store.request(
            "install",
            json!({"packages": packages, "title": title}),
            |_| {},
        );
        closing(&store)();
    }
}

fn decide(store: &Rc<Store>, sheet: &Sheet, card: &Card, plan: &Plan, update: bool) {
    let cancel = || button("Cancel", "sec", closing(store));
    if plan.official + plan.aur == 0 {
        sheet
            .body
            .add(&para(&format!("{} is installed already", card.name), "h2"));
        fill_foot(&sheet.foot, &[button("Close", "sec", closing(store))]);
        store.refresh();
        return;
    }
    if plan.setup.iter().any(|s| s == "bubblewrap") {
        sheet
            .body
            .add(&para("Install the build sandbox first", "h2"));
        sheet.body.add(&para("AUR apps are built in a sandbox so that a recipe can’t reach your files. That needs the small package bubblewrap from Arch.", "f2"));
        let this = store.clone();
        let sandbox = Card {
            name: "bubblewrap".into(),
            package: "bubblewrap".into(),
            source: "official".into(),
            ..Card::default()
        };
        fill_foot(
            &sheet.foot,
            &[
                cancel(),
                button("Continue", "pri", move || {
                    let (this, sandbox) = (this.clone(), sandbox.clone());
                    gtk::glib::idle_add_local_once(move || install(&this, &sandbox));
                }),
            ],
        );
        return;
    }
    if plan.setup.iter().any(|s| s == "helper") {
        sheet.body.add(&para("Set up AUR apps", "h2"));
        sheet.body.add(&para(&format!("Before the first AUR app, Archon puts a small installer in place that only accepts packages it has just built. You’ll be asked for your password. {} continues afterwards.", card.name), "f2"));
        let (this, app) = (store.clone(), card.clone());
        fill_foot(
            &sheet.foot,
            &[
                cancel(),
                button("Set up", "pri", move || {
                    this.after_setup.replace(Some(app.clone()));
                    this.request("setup", json!({}), |_| {});
                    closing(&this)();
                }),
            ],
        );
        return;
    }
    let stale = plan
        .lists_age_days
        .filter(|days| *days >= 7 && plan.official > 0);
    if let Some(days) = stale {
        sheet.body.add(&para("Update your system first", "h2"));
        sheet.body.add(&para(&format!("Your app list is {days} days old. Arch may have replaced the files it names, so installing {} could fail or leave some apps not working.", card.name), "f2"));
        let this = store.clone();
        fill_foot(
            &sheet.foot,
            &[
                cancel(),
                button("Install anyway", "gh", start(store, card, plan)),
                button("Update system", "pri", move || {
                    pages::system_update(&this);
                    closing(&this)();
                }),
            ],
        );
        return;
    }
    if !plan.conflicts.is_empty() {
        return replace(store, sheet, card, plan);
    }
    let only_itself = plan.official == 0 && plan.items.iter().all(|i| i.installed || i.requested);
    if update && only_itself && plan.packages.len() < 3 {
        start(store, card, plan)();
        return;
    }

    let title = if update {
        format!("Update {}?", card.name)
    } else {
        format!("Install {}?", card.name)
    };
    let below = hbox(10);
    if !card.source.is_empty() {
        below.add(&badge(card));
    }
    let own = plan.items.iter().find(|i| i.requested);
    if let Some(item) = own.filter(|_| plan.packages.len() == 1) {
        below.add(&line(&item.version, "f2 sm"));
    }
    sheet.body.add(&head(card, &title, below.upcast_ref()));
    if plan.packages.len() == 1 {
        sheet
            .body
            .add(&para(&pages::needs(&card.name, plan), "s16"));
    }
    let list = vbox(0).class("pl");
    let rows: Vec<_> = [
        (
            plan.official,
            if plan.origin() == "Arch" {
                "Downloaded from Arch"
            } else {
                "Downloaded from your repositories"
            },
            "official",
            if plan.origin() == "Arch" {
                "Official"
            } else {
                "Packaged"
            },
        ),
        (plan.aur, "Built from the AUR", "aur", "AUR"),
        (plan.already, "Already on your system", "check", "Installed"),
    ]
    .into_iter()
    .filter(|r| r.0 > 0)
    .collect();
    for (i, (n, text, icon, word)) in rows.iter().enumerate() {
        let row = hbox(12).class("row");
        has(&row, "line", i + 1 < rows.len());
        let number = gtk::Label::new(Some(&n.to_string())).class("b");
        number.set_width_chars(4);
        number.set_xalign(1.0);
        row.add(&number);
        row.add(&line(text, "").grow());
        row.add(&mark(
            icon,
            word,
            if *icon == "check" { "f3" } else { "f2" },
        ));
        list.add(&row);
    }
    sheet.body.add(&list);
    let figures = hbox(16);
    figures.set_homogeneous(true);
    let known = |n: u64| {
        if n > 0 {
            size(n)
        } else {
            "Not known yet".into()
        }
    };
    for (name, value) in [
        ("Download", known(plan.download)),
        ("Disk space", known(plan.installed_size)),
        ("Replaces", "Nothing".into()),
    ] {
        let part = vbox(0);
        part.add(&line(name, "f3 sm"));
        part.add(&line(&value, "b"));
        figures.add(&part);
    }
    sheet.body.add(&figures);
    let mut buttons = Vec::new();
    if plan.aur > 0 {
        // Arch's sizes do not include what a recipe downloads
        sheet.body.add(&para("Built on your computer in a sandbox, with network access off while it builds. The size of its sources isn’t known before. Your password is asked for when the build is done.", "f2 s13"));
        if plan.packages.len() == 1 {
            let (this, app, again) = (store.clone(), card.clone(), plan.packages.clone());
            buttons.push(button("View build recipe", "gh", move || {
                recipe(&this, &app, Some((again.clone(), update)))
            }));
        }
    }
    buttons.push(cancel());
    buttons.push(button(
        if update { "Update" } else { "Install" },
        "pri",
        start(store, card, plan),
    ));
    fill_foot(&sheet.foot, &buttons);
}

fn replace(store: &Rc<Store>, sheet: &Sheet, card: &Card, plan: &Plan) {
    let conflict = &plan.conflicts[0];
    let top = hbox(14);
    let icon = draw::icon("swap", 18).class("warn").top(3);
    icon.set_valign(gtk::Align::Start);
    top.add(&icon);
    let words = vbox(8).grow();
    words.add(&para(&format!("Replace {}?", conflict.with), "h2"));
    words.add(&para(&format!("{} and {} can’t be installed at the same time. Your files and settings stay where they are.", conflict.package, conflict.with), "f2"));
    top.add(&words);
    sheet.body.add(&top);
    let list = vbox(0).class("pl");
    let olds = plan
        .conflicts
        .iter()
        .map(|c| ("Will be removed", c.with.clone()));
    let news = std::iter::once(("Will be installed", plan.packages.join(", ")));
    let rows: Vec<_> = olds.chain(news).collect();
    for (i, (what, name)) in rows.iter().enumerate() {
        let row = vbox(0).class("row");
        has(&row, "line", i + 1 < rows.len());
        row.add(&line(what, "f3 sm"));
        row.add(&line(name, "b"));
        list.add(&row);
    }
    sheet.body.add(&list);
    fill_foot(
        &sheet.foot,
        &[
            button("Keep current version", "sec", closing(store)),
            button("Replace and install", "pri", start(store, card, plan)),
        ],
    );
}

/// The PKGBUILD, to read before trusting it. `back` returns to the review.
pub fn recipe(store: &Rc<Store>, card: &Card, back: Option<(Vec<String>, bool)>) {
    let (store, card) = (store.clone(), card.clone());
    gtk::glib::idle_add_local_once(move || {
        let sheet = sheet(&store, 760, "Build recipe");
        let words = vbox(6);
        words.add(&para(&format!("Build recipe for {}", card.package), "h2"));
        let by = card
            .maintainer
            .as_ref()
            .map(|m| format!("Maintained by {m} on the AUR. "))
            .unwrap_or_default();
        words.add(&para(
            &format!("{by}Archon follows these steps to build the app."),
            "f2",
        ));
        sheet.body.add(&words);
        let (scroll, view) = code("Reading the recipe…");
        let scroll = scroll.class("code");
        scroll.set_size_request(-1, (store.window.allocated_height() - 380).clamp(160, 420));
        sheet.body.add(&scroll);
        sheet.body.show_all();
        let (this, app) = (store.clone(), card.clone());
        fill_foot(
            &sheet.foot,
            &[match back {
                Some((packages, update)) => button("Back", "sec", move || {
                    let (this, app, packages) = (this.clone(), app.clone(), packages.clone());
                    gtk::glib::idle_add_local_once(move || review(&this, &app, packages, update));
                }),
                None => button("Close", "sec", closing(&store)),
            }],
        );
        client::call(
            "recipe",
            &json!({"id": format!("aur:{}", card.package)}),
            move |answer| {
                if let Some(buffer) = view.buffer() {
                    let text = answer.map(|v| v["text"].as_str().unwrap_or_default().to_string());
                    buffer.set_text(&text.unwrap_or_else(|error| error));
                }
            },
        );
    });
}

pub fn remove_dmon(store: &Rc<Store>, card: &Card) {
    let sheet = sheet(store, 560, &format!("Uninstall {}", card.name));
    let below = para("Your files and settings stay. You can reinstall it anytime from Dmon apps.", "f2");
    sheet.body.add(&head(
        card,
        &format!("Uninstall {}?", card.name),
        below.upcast_ref(),
    ));
    sheet.body.show_all();
    let (this, app) = (store.clone(), card.clone());
    let go = button("Uninstall", "bad", move || {
        let store = this.clone();
        let after = this.clone();
        let name = app.name.clone();
        store.request("dmon-uninstall", json!({"id": app.id}), move |_| {
            after.say(&format!("{name} uninstalled"));
            after.refresh();
        });
        closing(&this)();
    });
    fill_foot(&sheet.foot, &[button("Cancel", "sec", closing(store)), go]);
}

pub fn remove(store: &Rc<Store>, card: &Card) {
    let sheet = sheet(store, 600, &format!("Remove {}", card.name));
    let below = para("Your files and settings stay.", "f2");
    sheet.body.add(&head(
        card,
        &format!("Remove {}?", card.name),
        below.upcast_ref(),
    ));
    let wait = para("Checking what else is no longer needed…", "f2");
    sheet.body.add(&wait);
    sheet.body.show_all();
    fill_foot(&sheet.foot, &[button("Cancel", "sec", closing(store))]);
    let (this, card, open) = (store.clone(), card.clone(), alive(&sheet.body));
    client::call(
        "removal",
        &json!({"packages": [card.package]}),
        move |answer| {
            if !open.get() {
                return;
            }
            let plan: Removal = match &answer {
                Ok(value) => read(value),
                Err(error) => Removal {
                    blocked: Some(error.clone()),
                    ..Removal::default()
                },
            };
            if let Some(reason) = plan.blocked {
                wait.set_text(&reason);
                fill_foot(&sheet.foot, &[button("Close", "sec", closing(&this))]);
                return;
            }
            wait.hide();
            let unused: Vec<_> = plan.removes.iter().filter(|r| r.unused).collect();
            if !unused.is_empty() {
                let part = vbox(8);
                part.add(&para("Also removed, because nothing else needs them", "h3"));
                let list = vbox(0).class("pl");
                for (i, item) in unused.iter().enumerate() {
                    let row = hbox(12).class("row");
                    has(&row, "line", i + 1 < unused.len());
                    row.add(&line(&item.name, "").grow());
                    row.add(&line(&size(item.size), "f2 sm"));
                    list.add(&row);
                }
                part.add(&list);
                sheet.body.add(&part);
                part.show_all();
            }
            let sum = para(&format!("Frees {} in total.", size(plan.frees)), "f2");
            sheet.body.add(&sum);
            sum.show();
            let (store, app) = (this.clone(), card.clone());
            let go = button("Remove", "bad", move || {
                store.request(
                    "remove",
                    json!({"packages": [app.package], "title": app.name}),
                    |_| {},
                );
                closing(&store)();
            });
            fill_foot(&sheet.foot, &[button("Cancel", "sec", closing(&this)), go]);
        },
    );
}

/// pacman asks something that was not in the reviewed plan.
pub fn follow_question(store: &Rc<Store>) {
    let open = store
        .jobs
        .borrow()
        .iter()
        .find_map(|j| Some((j.clone(), j.question.clone().filter(|_| j.running())?)));
    let Some((job, question)) = open else {
        // answered or gone: the sheet for it goes too
        if store.asked.take().is_some_and(|(_, id)| id > 0)
            && store
                .sheet
                .borrow()
                .as_ref()
                .is_some_and(|s| s.widget_name() == "question")
        {
            close(store);
        }
        return;
    };
    let key = (job.id.clone(), question.id);
    if store.asked.borrow().as_ref() == Some(&key) {
        return;
    }
    store.asked.replace(Some(key));
    let sheet = sheet(store, 600, "Archon needs your answer");
    if let Some(cover) = store.sheet.borrow().as_ref() {
        cover.set_widget_name("question");
    }
    let top = hbox(14);
    let icon = draw::icon("question", 18).class("warn").top(3);
    icon.set_valign(gtk::Align::Start);
    top.add(&icon);
    let words = vbox(8).grow();
    words.add(&para(&format!("{} needs your answer", job.title), "h2"));
    let numbered = question.kind == "number";
    let text = para(&question.text, if numbered { "f2 s13" } else { "" });
    text.set_selectable(false);
    words.add(&text);
    top.add(&words);
    sheet.body.add(&top);
    let answer = {
        let (store, job, id) = (store.clone(), job.id.clone(), question.id);
        move |text: String| {
            store.request(
                "answer",
                json!({"id": job, "question": id, "answer": text}),
                |_| {},
            );
            closing(&store)();
        }
    };
    if numbered {
        let field = hbox(0).class("field");
        let entry = gtk::Entry::new().grow().named("Your choice");
        entry.set_has_frame(false);
        entry.set_text(&question.default);
        entry.set_activates_default(false);
        field.add(&entry);
        sheet.body.add(&field);
        let send = answer.clone();
        let typed = entry.clone();
        entry.connect_activate(move |entry| send(entry.text().to_string()));
        fill_foot(
            &sheet.foot,
            &[button("Continue", "pri", move || {
                answer(typed.text().to_string())
            })],
        );
    } else {
        // the answer pacman suggests stands out
        let look = |yes: bool| {
            if (question.default == "y") == yes {
                "pri"
            } else {
                "sec"
            }
        };
        let (yes, no) = (answer.clone(), answer);
        fill_foot(
            &sheet.foot,
            &[
                button("No", look(false), move || no("n".into())),
                button("Yes", look(true), move || yes("y".into())),
            ],
        );
    }
    sheet.body.show_all();
}
