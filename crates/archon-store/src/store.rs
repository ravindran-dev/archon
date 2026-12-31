//! The window: navigation, answers from the backend, and what is running.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};
use serde_json::{Value, json};

use crate::draw::{self, Ring};
use crate::model::{Card, Job, Updates, read};
use crate::widgets::*;
use crate::{client, pages, sheets, theme};

#[derive(Clone, Debug, PartialEq)]
pub enum Page {
    Discover,
    /// create, work, play, develop, dmon
    Shelves(String),
    Categories,
    Category(String, String),
    Search(String),
    App(String),
    Installed,
    Updates,
    Activity,
    Settings,
}

impl Page {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "discover" => Self::Discover,
            "create" | "work" | "play" | "develop" | "dmon" => Self::Shelves(name.into()),
            "categories" => Self::Categories,
            "installed" => Self::Installed,
            "updates" => Self::Updates,
            "activity" => Self::Activity,
            "settings" => Self::Settings,
            _ => return None,
        })
    }

    /// The sidebar entry it belongs to.
    fn section(&self) -> &'static str {
        match self {
            Self::Discover => "discover",
            Self::Categories | Self::Category(..) | Self::Shelves(_) => "categories",
            Self::Installed => "installed",
            Self::Updates => "updates",
            Self::Activity => "activity",
            Self::Settings => "settings",
            Self::Search(_) | Self::App(_) => "",
        }
    }
}

const SECTIONS: [(&str, &str); 5] = [
    ("discover", "Discover"),
    ("categories", "Categories"),
    ("installed", "Installed"),
    ("updates", "Updates"),
    ("activity", "Activity"),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    Narrow,
    Medium,
    Wide,
}

type Draw = Rc<dyn Fn(&Rc<Store>, &gtk::Box, Result<&Value, &str>)>;

/// A part of the page that shows one answer of the backend.
struct Fill {
    host: glib::WeakRef<gtk::Box>,
    alive: Rc<Cell<bool>>,
    method: String,
    params: Value,
    draw: Draw,
    shown: RefCell<Option<Value>>,
}

type Watch = (Rc<Cell<bool>>, Rc<dyn Fn(&Store)>);

pub struct Store {
    pub window: gtk::ApplicationWindow,
    overlay: gtk::Overlay,
    shell: gtk::Box,
    side: gtk::Box,
    pub search: gtk::Entry,
    nbar: gtk::Box,
    notice: gtk::Box,
    scroll: gtk::ScrolledWindow,
    host: gtk::Box,
    dockbar: gtk::Box,
    drawer: gtk::Box,
    toast: gtk::Label,
    toast_run: Cell<u32>,
    pub width: Cell<Width>,
    pub page: RefCell<Page>,
    past: RefCell<Vec<(Page, f64)>>,
    known: RefCell<HashMap<String, Value>>,
    fills: RefCell<Vec<Rc<Fill>>>,
    watches: RefCell<Vec<Watch>>,
    pub jobs: RefCell<Vec<Job>>,
    jobs_known: Cell<bool>,
    pub updates: RefCell<Option<Updates>>,
    pub updates_at: Cell<i64>,
    checking: Cell<bool>,
    pub show_aur: Cell<bool>,
    pub aur_online: Cell<bool>,
    /// Asked for before the one-time setup; continues when that is done.
    pub after_setup: RefCell<Option<Card>>,
    pub sheet: RefCell<Option<gtk::Widget>>,
    before_sheet: RefCell<Option<gtk::Widget>>,
    pub asked: RefCell<Option<(String, u32)>>,
    /// The results on screen, so typing replaces them without a flicker.
    pub seeking: RefCell<Option<pages::Seek>>,
    log_of: RefCell<Option<String>>,
}

/// What an app's button offers right now.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Queued,
    Working(String, Option<f64>),
    Retry,
    Update,
    Open,
    Install,
    Unavailable,
    Nothing,
}

pub fn working_word(job: &Job) -> &'static str {
    match (job.stage.as_str(), job.kind.as_str()) {
        ("password", _) => "Approve",
        ("download", _) => "Downloading",
        ("fetch", _) => "Fetching",
        ("build", _) => "Building",
        ("install" | "finish", "remove") => "Removing",
        ("install" | "finish", _) => "Installing",
        _ => "Resolving",
    }
}

/// Discover as it was last time, shown until the fresh answer is there.
fn first_page_file() -> std::path::PathBuf {
    glib::user_cache_dir().join("archon/store/first-page.json")
}

const FIRST_PAGE: &str = r#"page {"id":"discover"}"#;

fn settings_file() -> std::path::PathBuf {
    theme::config_home().join("archon/store.json")
}

impl Store {
    pub fn new(app: &gtk::Application, first: Page) -> Rc<Self> {
        let window = gtk::ApplicationWindow::new(app).class("archon");
        window.set_title("Archon");
        window.set_default_size(1280, 800);
        window.set_icon_name(Some(crate::APP_ID));
        // The compositor draws the frame in Dmon; elsewhere the desktop does.
        if std::env::var_os("SWAYSOCK").is_some() {
            window.set_decorated(false);
        }
        let saved = std::fs::read(settings_file())
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or_default();

        let overlay = gtk::Overlay::new();
        let shell = hbox(0);
        let side = vbox(4);
        side.set_hexpand(false); // the search field inside must not widen it
        let (field, search) = field("Search");
        field.add(&gtk::Label::new(Some("Ctrl K")).class("xs11"));
        field.set_margin_bottom(12);
        let main = vbox(0);
        let nbar = hbox(12).class("nbar");
        let notice = hbox(12).class("notice");
        let host = vbox(0);
        host.set_margin_top(32);
        host.set_margin_bottom(56);
        let scroll = scroller(&host, false);
        scroll.set_vexpand(true);
        // A page never widens the window: the layout follows the window instead.
        scroll.set_policy(gtk::PolicyType::External, gtk::PolicyType::Automatic);
        let dockbar = vbox(0).class("dockbar");
        let drawer = vbox(0).class("draw");
        let page_area = gtk::Overlay::new().grow();
        main.add(&nbar);
        main.add(&notice);
        main.add(&scroll);
        main.add(&dockbar);
        page_area.add(&main);
        drawer.set_valign(gtk::Align::End);
        drawer.set_size_request(-1, 340);
        page_area.add_overlay(&drawer);
        let toast = line("", "toast");
        toast.set_halign(gtk::Align::Center);
        toast.set_valign(gtk::Align::End);
        toast.set_margin_bottom(24);
        page_area.add_overlay(&toast);
        shell.add(&side);
        shell.add(&page_area);
        overlay.add(&shell);
        window.add(&overlay);

        let store = Rc::new(Self {
            window,
            overlay,
            shell,
            side,
            search,
            nbar,
            notice,
            scroll,
            host,
            dockbar,
            drawer,
            toast,
            toast_run: Cell::new(0),
            width: Cell::new(Width::Wide),
            page: RefCell::new(first.clone()),
            past: RefCell::default(),
            known: RefCell::default(),
            fills: RefCell::default(),
            watches: RefCell::default(),
            jobs: RefCell::default(),
            jobs_known: Cell::new(false),
            updates: RefCell::default(),
            updates_at: Cell::new(0),
            checking: Cell::new(false),
            show_aur: Cell::new(saved["show_aur"].as_bool().unwrap_or(true)),
            aur_online: Cell::new(true),
            after_setup: RefCell::default(),
            sheet: RefCell::default(),
            before_sheet: RefCell::default(),
            asked: RefCell::default(),
            seeking: RefCell::default(),
            log_of: RefCell::default(),
        });
        theme::install({
            let store = Rc::downgrade(&store);
            move || {
                if let Some(store) = store.upgrade() {
                    store.window.queue_draw();
                }
            }
        });
        let last = std::fs::read(first_page_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
        if let Some(last) = last {
            store.known.borrow_mut().insert(FIRST_PAGE.into(), last);
        }
        store.build(&field);
        store.listen();
        store.window.show_all();
        store.window.set_focus(None::<&gtk::Widget>); // not in the search field, until asked
        for hidden in [
            store.notice.upcast_ref::<gtk::Widget>(),
            store.dockbar.upcast_ref(),
            store.drawer.upcast_ref(),
            store.toast.upcast_ref(),
        ] {
            hidden.hide();
        }
        store.lay_out();
        store.draw_page(true);
        store.check_updates();
        store
    }

    // ---- frame ----

    fn build(self: &Rc<Self>, field: &gtk::Box) {
        let this = self.clone();
        let brand = gtk::EventBox::new();
        let words = hbox(10).class("brand");
        words.add(&draw::logo(38));
        words.add(&line("Archon", "wide"));
        words.set_halign(gtk::Align::Start);
        brand.add(&words);
        // a handle to move the window by, where there is no title bar
        let window = self.window.clone();
        brand.connect_button_press_event(move |_, event| {
            if event.button() == 1 {
                let (x, y) = event.root();
                window.begin_move_drag(1, x as i32, y as i32, event.time());
            }
            glib::Propagation::Proceed
        });
        self.side.style_context().add_class("side");
        self.side.add(&brand);
        self.side.add(field);
        let seek = icon_nav(&this, "search", "Search", || {}, "rail-only");
        seek.connect_clicked({
            let this = self.clone();
            move |_| this.go(Page::Search(String::new()))
        });
        self.side.add(&seek);
        for (id, name) in SECTIONS {
            self.side.add(&self.nav(id, name));
        }
        let gap = vbox(0);
        gap.set_vexpand(true);
        self.side.add(&gap);
        self.side.add(&self.dock().class("wide"));
        self.side.add(&self.nav("settings", "Settings"));

        self.nbar.add(&icon_button("menu", "Open menu", "gh icon", {
            let this = this.clone();
            move || this.open_menu()
        }));
        self.nbar.add(&line("Archon", "").grow());
        self.nbar.add(&icon_button("search", "Search", "gh icon", {
            let this = this.clone();
            move || this.go(Page::Search(String::new()))
        }));

        self.notice.set_border_width(0);
        self.notice.add(&draw::icon("offline", 18));
        self.notice.add(
            &para(
                "The AUR can’t be reached. Official apps still work as usual.",
                "",
            )
            .grow()
            .middle(),
        );
        self.notice.add(&button("Try again", "gh xs", {
            let this = this.clone();
            move || this.refresh()
        }));
        for (i, child) in self.notice.children().into_iter().enumerate() {
            child.set_margin_top(8);
            child.set_margin_bottom(8);
            if i == 0 {
                child.set_margin_start(40)
            }
            if i == 2 {
                child.set_margin_end(40)
            }
        }
        self.dockbar.add(&self.dock());

        let weak = Rc::downgrade(self);
        on_typing(&self.search, move |text| {
            let Some(this) = weak.upgrade() else { return };
            // an emptied field elsewhere is no search
            if !text.is_empty() || matches!(*this.page.borrow(), Page::Search(_)) {
                this.typed(text);
            }
        });
        let weak = Rc::downgrade(self);
        self.overlay.connect_size_allocate(move |_, space| {
            let Some(this) = weak.upgrade() else { return };
            let width = match space.width() {
                0..=760 => Width::Narrow,
                761..=1100 => Width::Medium,
                _ => Width::Wide,
            };
            if this.width.get() != width {
                this.width.set(width);
                glib::idle_add_local_once(move || {
                    this.lay_out();
                    this.draw_page(false);
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.scroll.connect_size_allocate(move |_, space| {
            let Some(this) = weak.upgrade() else { return };
            let least = match this.width.get() {
                Width::Wide => 40,
                Width::Medium => 28,
                Width::Narrow => 20,
            };
            let margin = least.max((space.width() - 1120) / 2 + 40);
            if this.host.margin_start() != margin {
                glib::idle_add_local_once(move || {
                    this.host.set_margin_start(margin);
                    this.host.set_margin_end(margin);
                });
            }
        });
        let weak = Rc::downgrade(self);
        self.window
            .connect_key_press_event(move |window, event| match weak.upgrade() {
                Some(this) => this.key(window, event),
                None => glib::Propagation::Proceed,
            });
        let weak = Rc::downgrade(self);
        self.window.connect_button_press_event(move |_, event| {
            if event.button() == 8
                && let Some(this) = weak.upgrade()
            {
                this.back();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }

    fn nav(self: &Rc<Self>, id: &'static str, name: &'static str) -> gtk::Button {
        let this = self.clone();
        let nav = icon_nav(
            self,
            id,
            name,
            move || {
                if let Some(page) = Page::named(id) {
                    this.go(page);
                }
            },
            "",
        );
        self.watch(&nav, move |store, nav| {
            has(nav, "on", store.page.borrow().section() == id);
        });
        nav
    }

    /// The running job at the foot of the sidebar.
    fn dock(self: &Rc<Self>) -> gtk::Button {
        let dock = gtk::Button::new().class("dock");
        dock.set_no_show_all(true);
        let row = hbox(12);
        let ring = Ring::new(20);
        let (title, sub) = (line("", "b sm"), line("", "f2 sm"));
        let words = vbox(0).class("wide").grow(); // the ring alone fits the narrow bar
        words.add(&title);
        words.add(&sub);
        row.add(&ring.area);
        row.add(&words);
        row.show_all();
        dock.add(&row);
        let this = self.clone();
        dock.connect_clicked(move |_| this.go(Page::Activity));
        self.watch(&dock, move |store, dock| {
            let jobs = store.jobs.borrow();
            let live = jobs
                .iter()
                .find(|j| j.running())
                .or_else(|| jobs.iter().rev().find(|j| j.queued()));
            dock.set_visible(live.is_some());
            if let Some(job) = live {
                title.set_text(&job.title);
                let part = job.fraction.filter(|_| job.running());
                ring.set(part);
                sub.set_text(&if job.queued() {
                    "Queued".into()
                } else if let Some(part) = part {
                    format!("{} {:.0}%", working_word(job), part * 100.0)
                } else {
                    format!(
                        "{} {}",
                        working_word(job),
                        clock(now() - job.started_at.unwrap_or_else(now))
                    )
                });
                dock.set_tooltip_text(Some(&format!("{}: {}", title.text(), sub.text())));
            }
        });
        dock
    }

    /// Shows the parts that belong to the window's width.
    fn lay_out(self: &Rc<Self>) {
        let width = self.width.get();
        self.side.set_visible(width != Width::Narrow);
        self.nbar.set_visible(width == Width::Narrow);
        let rail = width == Width::Medium;
        has(&self.side, "rail", rail);
        self.side.set_size_request(if rail { 72 } else { 248 }, -1);
        if let Some(field) = self.search.parent() {
            field.set_visible(!rail);
        }
        fn each(widget: &gtk::Widget, rail: bool) {
            let context = widget.style_context();
            if context.has_class("wide") && !context.has_class("dock") {
                widget.set_visible(!rail);
            }
            if context.has_class("rail-only") {
                widget.set_visible(rail);
            }
            if let Some(container) = widget.downcast_ref::<gtk::Container>() {
                container.children().iter().for_each(|c| each(c, rail));
            }
        }
        each(self.side.upcast_ref(), rail);
        let alone = |c: &gtk::Widget| {
            let context = c.style_context();
            ["nav", "dock"].iter().any(|class| context.has_class(class))
        };
        for part in self.side.children() {
            if !alone(&part) {
                // the logo
                if let Some(brand) = part.downcast_ref::<gtk::EventBox>().and_then(|b| b.child()) {
                    brand.set_halign(if rail {
                        gtk::Align::Center
                    } else {
                        gtk::Align::Start
                    });
                }
                continue;
            }
            if let Some(row) = part.downcast_ref::<gtk::Bin>().and_then(|b| b.child()) {
                row.set_halign(if rail {
                    gtk::Align::Center
                } else {
                    gtk::Align::Fill
                });
                row.downcast_ref::<gtk::Box>()
                    .inspect(|b| b.set_spacing(if rail { 4 } else { 12 }));
            }
        }
        self.host
            .set_margin_top(if width == Width::Wide { 32 } else { 24 });
        self.changed();
    }

    fn open_menu(self: &Rc<Self>) {
        let menu = vbox(4).class("menu").start();
        menu.set_size_request(280, -1);
        let words = hbox(10).class("brand");
        words.add(&draw::logo(38));
        words.add(&line("Archon", ""));
        menu.add(&words);
        for (id, name) in SECTIONS.into_iter().chain([("settings", "Settings")]) {
            menu.add(&self.nav(id, name));
        }
        self.cover(&menu);
    }

    // ---- moving around ----

    pub fn go(self: &Rc<Self>, page: Page) {
        self.close_cover();
        if *self.page.borrow() == page {
            return;
        }
        let at = self.scroll.vadjustment().value();
        let old = self.page.replace(page);
        {
            let mut past = self.past.borrow_mut();
            past.push((old, at));
            let extra = past.len().saturating_sub(60);
            past.drain(..extra);
        }
        self.draw_page(true);
        self.scroll.vadjustment().set_value(0.0);
    }

    pub fn back(self: &Rc<Self>) {
        self.close_cover();
        let last = self.past.borrow_mut().pop();
        let (page, at) = last.unwrap_or((Page::Discover, 0.0));
        self.page.replace(page);
        self.draw_page(true);
        self.scroll_to(at);
    }

    fn scroll_to(&self, at: f64) {
        // the page has its height only after it was laid out
        let scroll = self.scroll.clone();
        glib::timeout_add_local_once(Duration::from_millis(20), move || {
            scroll.vadjustment().set_value(at)
        });
    }

    pub fn typed(self: &Rc<Self>, text: String) {
        if matches!(*self.page.borrow(), Page::Search(_)) {
            if *self.page.borrow() != Page::Search(text.clone()) {
                self.page.replace(Page::Search(text));
                pages::search_again(self);
            }
        } else {
            self.go(Page::Search(text));
        }
    }

    fn draw_page(self: &Rc<Self>, fresh: bool) {
        self.fills.borrow_mut().clear();
        let at = self.scroll.vadjustment().value();
        clear(&self.host);
        let page = self.page.borrow().clone();
        let text = if let Page::Search(text) = &page {
            text.as_str()
        } else {
            ""
        };
        if self.search.text() != text {
            self.search.set_text(text);
        }
        let body = vbox(0);
        if fresh {
            body.style_context().add_class("fresh");
        }
        self.host.add(&body);
        pages::draw(self, &body, &page);
        self.host.show_all();
        self.changed();
        if !fresh {
            self.scroll_to(at);
        }
    }

    fn key(
        self: &Rc<Self>,
        window: &gtk::ApplicationWindow,
        event: &gdk::EventKey,
    ) -> glib::Propagation {
        use gdk::keys::constants as k;
        let (key, state) = (event.keyval(), event.state());
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let sheet = self.sheet.borrow().clone();
        if key == k::Escape {
            if sheet.is_some() {
                sheets::close(self);
            } else if self.drawer.is_visible() {
                self.close_log();
            } else {
                return glib::Propagation::Proceed;
            }
            return glib::Propagation::Stop;
        }
        // GTK holds the keyboard for a moment before a button answers Enter, which
        // Wayland does not always allow
        if matches!(key, k::Return | k::KP_Enter | k::ISO_Enter)
            && let Some(button) = window
                .focused_widget()
                .and_then(|w| w.downcast::<gtk::Button>().ok())
                .filter(|b| b.is_sensitive())
        {
            button.emit_clicked();
            return glib::Propagation::Stop;
        }
        if let Some(sheet) = sheet {
            // Tab stays inside the sheet
            if key == k::Tab || key == k::ISO_Left_Tab {
                let way = if key == k::Tab {
                    gtk::DirectionType::TabForward
                } else {
                    gtk::DirectionType::TabBackward
                };
                if !sheet.child_focus(way) {
                    sheet.child_focus(way);
                }
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        if ctrl && (key == k::k || key == k::f) {
            if self.width.get() == Width::Wide {
                self.search.grab_focus();
            } else {
                self.go(Page::Search(String::new()));
            }
            return glib::Propagation::Stop;
        }
        if ctrl && (key == k::w || key == k::q) {
            window.close();
            return glib::Propagation::Stop;
        }
        if state.contains(gdk::ModifierType::MOD1_MASK) && key == k::Left {
            self.back();
            return glib::Propagation::Stop;
        }
        if key == k::F5 || (ctrl && key == k::r) {
            self.refresh();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    // ---- answers ----

    /// Shows an answer inside `host`: at once when it is known, and again when
    /// a fresh one differs. What is there stays until then.
    pub fn fill(
        self: &Rc<Self>,
        host: &gtk::Box,
        method: &str,
        params: Value,
        draw: impl Fn(&Rc<Self>, &gtk::Box, Result<&Value, &str>) + 'static,
    ) {
        let fill = Rc::new(Fill {
            host: host.downgrade(),
            alive: alive(host),
            method: method.into(),
            params,
            draw: Rc::new(draw),
            shown: RefCell::default(),
        });
        {
            let mut fills = self.fills.borrow_mut();
            // the same place now shows something else
            fills.retain(|f| f.alive.get() && f.host.upgrade().is_some_and(|h| h != *host));
            fills.push(fill.clone());
        }
        let known = self
            .known
            .borrow()
            .get(&format!("{method} {}", fill.params))
            .cloned();
        if let Some(value) = known {
            self.redraw(&fill, host, Ok(value));
        }
        self.ask(&fill);
    }

    fn redraw(self: &Rc<Self>, fill: &Rc<Fill>, host: &gtk::Box, answer: Result<Value, String>) {
        clear(host);
        match answer {
            Ok(value) => {
                (fill.draw)(self, host, Ok(&value));
                fill.shown.replace(Some(value));
            }
            Err(error) => (fill.draw)(self, host, Err(&error)),
        }
        host.show_all();
        self.changed();
    }

    fn ask(self: &Rc<Self>, fill: &Rc<Fill>) {
        let (weak, fill) = (Rc::downgrade(self), fill.clone());
        let (method, params) = (fill.method.clone(), fill.params.clone());
        client::call(&method, &params, move |answer| {
            let Some(this) = weak.upgrade() else { return };
            if let Ok(value) = &answer {
                if let Some(online) = value["aur_online"].as_bool() {
                    this.set_online(online);
                }
                let mut known = this.known.borrow_mut();
                if known.len() > 300 {
                    known.clear();
                }
                let key = format!("{} {}", fill.method, fill.params);
                if key == FIRST_PAGE && known.get(&key) != Some(value) {
                    // only a copy: without it the next start shows placeholders
                    let (file, text) = (first_page_file(), value.to_string());
                    gtk::gio::spawn_blocking(move || {
                        let part = file.with_extension("part");
                        let _ = std::fs::write(&part, text)
                            .and_then(|()| std::fs::rename(&part, &file));
                    });
                }
                known.insert(key, value.clone());
            }
            // Is it still on the page, and still asking this?
            let current = this.fills.borrow().iter().any(|f| Rc::ptr_eq(f, &fill));
            let Some(host) = fill.host.upgrade().filter(|_| current && fill.alive.get()) else {
                return;
            };
            let shown = fill.shown.borrow().clone();
            match answer {
                Ok(value) if shown.as_ref() == Some(&value) => {}
                Err(_) if shown.is_some() => {}
                answer => {
                    let at = this.scroll.vadjustment().value();
                    this.redraw(&fill, &host, answer);
                    if at > 0.0 {
                        this.scroll_to(at);
                    }
                }
            }
        });
    }

    /// Asks again for everything on screen.
    pub fn refresh(self: &Rc<Self>) {
        let fills = self.fills.borrow().clone();
        for fill in fills {
            if fill.alive.get() {
                self.ask(&fill);
            }
        }
        self.check_updates();
    }

    fn set_online(&self, online: bool) {
        self.aur_online.set(online);
        self.notice.set_visible(!online && self.show_aur.get());
        if self.notice.is_visible() {
            self.notice.show_all();
        }
    }

    pub fn check_updates(self: &Rc<Self>) {
        if self.checking.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        client::call("updates", &json!({}), move |answer| {
            let Some(this) = weak.upgrade() else { return };
            this.checking.set(false);
            if let Ok(value) = answer {
                this.updates_at.set(now());
                this.updates.replace(Some(read(&value)));
                if let Some(online) = value["aur_online"].as_bool() {
                    this.set_online(online);
                }
            } else if this.updates.borrow().is_none() {
                this.updates.replace(Some(Updates {
                    system_problem: answer.err(),
                    ..Updates::default()
                }));
            }
            if *this.page.borrow() == Page::Updates {
                this.draw_page(false);
            }
            this.changed();
        });
        if *self.page.borrow() == Page::Updates {
            self.changed();
        }
    }

    pub fn checking(&self) -> bool {
        self.checking.get()
    }

    /// Keeps a widget in step with jobs, updates and the page. `f` runs now and
    /// after every change, for as long as the widget exists.
    pub fn watch<W: IsA<gtk::Widget>>(
        self: &Rc<Self>,
        widget: &W,
        f: impl Fn(&Store, &W) + 'static,
    ) {
        let weak = widget.downgrade();
        let run: Rc<dyn Fn(&Store)> = Rc::new(move |store| {
            if let Some(widget) = weak.upgrade() {
                f(store, &widget);
            }
        });
        run(self);
        self.watches.borrow_mut().push((alive(widget), run));
    }

    pub fn changed(&self) {
        self.watches.borrow_mut().retain(|(alive, _)| alive.get());
        let all: Vec<_> = self.watches.borrow().iter().map(|w| w.1.clone()).collect();
        all.iter().for_each(|run| run(self));
    }

    fn listen(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        client::on_event(move |event| {
            let Some(this) = weak.upgrade() else { return };
            match event["event"].as_str() {
                Some("jobs") => this.jobs_changed(
                    event["jobs"]
                        .as_array()
                        .map(|a| a.iter().map(read).collect())
                        .unwrap_or_default(),
                ),
                Some("packages") => this.refresh(),
                _ => {}
            }
        });
        // elapsed times
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(1, move || {
            let Some(this) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if this.jobs.borrow().iter().any(Job::running) {
                this.changed();
                if this.drawer.is_visible() {
                    this.read_log();
                }
            }
            glib::ControlFlow::Continue
        });
    }

    fn jobs_changed(self: &Rc<Self>, mut jobs: Vec<Job>) {
        jobs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        let old = self.jobs.replace(jobs);
        let mut set_up = false;
        let mut redraw = !self.jobs_known.replace(true);
        for job in self.jobs.borrow().iter() {
            let before = old.iter().find(|j| j.id == job.id);
            if before.is_none_or(|b| b.status != job.status) {
                redraw = true;
                set_up |=
                    job.kind == "setup" && job.status == "done" && before.is_some_and(Job::live);
            }
        }
        // the list of jobs is part of these pages
        if redraw && matches!(*self.page.borrow(), Page::Activity) {
            self.draw_page(false);
        }
        self.changed();
        sheets::follow_question(self);
        if set_up && let Some(card) = self.after_setup.take() {
            sheets::install(self, &card);
        }
    }

    // ---- apps ----

    /// The newest job about this package.
    pub fn job_of(&self, package: &str) -> Option<Job> {
        self.jobs
            .borrow()
            .iter()
            .find(|j| !package.is_empty() && j.packages.iter().any(|p| p == package))
            .cloned()
    }

    pub fn act(&self, card: &Card) -> Act {
        let job = self.job_of(&card.package);
        if let Some(job) = &job {
            if job.queued() {
                return Act::Queued;
            }
            if job.running() {
                return Act::Working(working_word(job).into(), job.fraction);
            }
            // done, but this card is still from before: the fresh one is on its way
            let stale = match job.kind.as_str() {
                "install" => card.installed.is_none(),
                "remove" => card.installed.is_some(),
                _ => false,
            };
            if stale && job.status == "done" && now() - job.finished_at.unwrap_or(0) < 10 {
                return Act::Working("Finishing".into(), Some(1.0));
            }
        }
        if card.installed.is_some() {
            if card.aur()
                && self
                    .updates
                    .borrow()
                    .as_ref()
                    .is_some_and(|u| u.of(&card.package).is_some())
            {
                return Act::Update;
            }
            return if card.can_open {
                Act::Open
            } else {
                Act::Nothing
            };
        }
        if card.source == "dmon" {
            return Act::Install;
        }
        if card.package.is_empty() {
            return Act::Nothing;
        }
        // a failure stays on the button for an hour
        if job.is_some_and(|j| {
            j.status == "failed" && j.kind == "install" && now() - j.finished_at.unwrap_or(0) < 3600
        }) {
            return Act::Retry;
        }
        if card.aur() && !self.aur_online.get() {
            Act::Unavailable
        } else {
            Act::Install
        }
    }

    pub fn perform(self: &Rc<Self>, card: &Card) {
        match self.act(card) {
            Act::Install | Act::Retry => {
                if card.source == "dmon" && (card.package.is_empty() || card.version.is_none()) {
                    let store = self.clone();
                    let name = card.name.clone();
                    self.request("dmon-install", json!({"id": card.id}), move |_| {
                        store.say(&format!("{name} installed"));
                        store.refresh();
                    });
                    return;
                }
                self.go(Page::App(card.id.clone()));
                sheets::install(self, card);
            }
            Act::Update => {
                let update = self
                    .updates
                    .borrow()
                    .as_ref()
                    .and_then(|u| u.of(&card.package).cloned());
                if let Some(update) = update {
                    sheets::update(self, card, update.packages);
                }
            }
            Act::Open => self.open(card),
            Act::Working(..) | Act::Queued => self.go(Page::App(card.id.clone())),
            Act::Unavailable | Act::Nothing => {}
        }
    }

    pub fn open(self: &Rc<Self>, card: &Card) {
        let (this, name) = (self.clone(), card.name.clone());
        self.request("open", json!({"id": card.id}), move |value| {
            this.say(&if value["opened"] == "gaming" {
                format!("Opening {name} in Gaming Hub")
            } else {
                format!("Opening {name}")
            });
        });
    }

    /// The button that follows the app through its states.
    pub fn action(self: &Rc<Self>, card: &Card, big: bool) -> gtk::Button {
        let button = gtk::Button::new()
            .class("btn")
            .class(if big { "lg" } else { "xs" })
            .middle();
        button.set_no_show_all(true);
        let content = hbox(8);
        content.set_halign(gtk::Align::Center);
        let (ring, label) = (Ring::new(if big { 20 } else { 16 }), gtk::Label::new(None));
        content.add(&ring.area);
        content.add(&label);
        label.show();
        content.show();
        button.add(&content);
        let (this, app) = (self.clone(), card.clone());
        button.connect_clicked(move |_| this.perform(&app));
        let app = card.clone();
        self.watch(&button, move |store, button| {
            let act = store.act(&app);
            let (text, look, on) = match &act {
                Act::Queued => ("Queued", "wait", true),
                Act::Working(word, _) => (word.as_str(), "work", true),
                Act::Retry => ("Retry", "bad", true),
                Act::Update => ("Update", if big { "pri" } else { "sec" }, true),
                Act::Open => ("Open", if big { "pri" } else { "sec" }, true),
                Act::Install => ("Install", if big { "pri" } else { "sec" }, true),
                Act::Unavailable => ("Unavailable", "wait", false),
                Act::Nothing => ("", "sec", false),
            };
            for class in ["pri", "sec", "work", "wait", "bad"] {
                has(button, class, class == look);
            }
            label.set_text(text);
            ring.area.set_visible(matches!(act, Act::Working(..)));
            if let Act::Working(_, part) = act {
                ring.set(part);
            }
            button.set_sensitive(on);
            button.set_visible(!text.is_empty());
            if let Some(accessible) = button.accessible() {
                accessible.set_name(&format!("{text} {}", app.name));
            }
        });
        button
    }

    // ---- small things ----

    /// A request that shows its own failure.
    pub fn request(
        self: &Rc<Self>,
        method: &str,
        params: Value,
        done: impl FnOnce(Value) + 'static,
    ) {
        let weak = Rc::downgrade(self);
        client::call(method, &params, move |answer| match answer {
            Ok(value) => done(value),
            Err(error) => {
                if let Some(this) = weak.upgrade() {
                    this.say(&error);
                }
            }
        });
    }

    pub fn say(self: &Rc<Self>, text: &str) {
        self.toast.set_text(text);
        self.toast.set_max_width_chars(90);
        self.toast.show();
        let run = self.toast_run.get() + 1;
        self.toast_run.set(run);
        let this = self.clone();
        // long messages stay long enough to read
        let time = 2200 + 40 * text.len().min(120) as u64;
        glib::timeout_add_local_once(Duration::from_millis(time), move || {
            if this.toast_run.get() == run {
                this.toast.hide();
            }
        });
    }

    pub fn cancel(self: &Rc<Self>, job: &str) {
        self.request("cancel", json!({"id": job}), |_| {});
    }

    pub fn flip_aur(self: &Rc<Self>, on: bool) {
        self.show_aur.set(on);
        let file = settings_file();
        let text = json!({"show_aur": on}).to_string();
        let saved = file
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&file, text));
        if let Err(error) = saved {
            self.say(&format!("The setting could not be saved: {error}"));
        }
        self.set_online(self.aur_online.get());
        self.changed();
    }

    /// Puts something over the whole window, with everything behind it out of reach.
    pub fn cover(self: &Rc<Self>, child: &impl IsA<gtk::Widget>) {
        self.close_cover();
        self.before_sheet.replace(self.window.focused_widget());
        let all = gtk::Overlay::new();
        let scrim = gtk::EventBox::new().class("scrim").named("Close");
        let weak = Rc::downgrade(self);
        scrim.connect_button_press_event(move |_, _| {
            if let Some(this) = weak.upgrade() {
                glib::idle_add_local_once(move || sheets::close(&this));
            }
            glib::Propagation::Stop
        });
        all.add(&scrim);
        all.add_overlay(child);
        all.show_all();
        self.overlay.add_overlay(&all);
        self.sheet.replace(Some(all.clone().upcast()));
        child.child_focus(gtk::DirectionType::TabForward);
    }

    pub fn close_cover(&self) {
        let old = self.sheet.take();
        if let Some(old) = old {
            // SAFETY: the cover belongs to the overlay alone.
            unsafe { old.destroy() };
            if let Some(widget) = self.before_sheet.take().filter(|w| w.is_mapped()) {
                widget.grab_focus();
            }
            self.shell.queue_draw();
        }
    }

    pub fn show_log(self: &Rc<Self>, job: &Job) {
        self.log_of.replace(Some(job.id.clone()));
        clear(&self.drawer);
        let head = hbox(12).class("hd");
        head.add(&line(&format!("Log for {}", job.title), "h3").grow());
        let (scroll, view) = code("");
        scroll.set_vexpand(true);
        let this = self.clone();
        let copy = view.clone();
        head.add(&button("Copy", "gh xs", move || {
            if let Some((buffer, clipboard)) =
                copy.buffer().zip(gtk::Clipboard::default(&copy.display()))
            {
                let text = buffer
                    .text(&buffer.start_iter(), &buffer.end_iter(), false)
                    .unwrap_or_default();
                clipboard.set_text(&text);
                this.say("Log copied");
            }
        }));
        let this = self.clone();
        head.add(&button("Close", "sec xs", move || this.close_log()));
        self.drawer.add(&head);
        self.drawer.add(&scroll);
        self.drawer.show_all();
        self.read_log();
    }

    fn read_log(self: &Rc<Self>) {
        let Some(id) = self.log_of.borrow().clone() else {
            return;
        };
        let this = self.clone();
        self.request("log", json!({"id": id}), move |value| {
            if this.log_of.borrow().as_ref() != Some(&id) {
                return;
            }
            let Some(scroll) = this
                .drawer
                .children()
                .pop()
                .and_then(|w| w.downcast::<gtk::ScrolledWindow>().ok())
            else {
                return;
            };
            let Some(view) = scroll
                .child()
                .and_then(|w| w.downcast::<gtk::TextView>().ok())
            else {
                return;
            };
            let Some(buffer) = view.buffer() else { return };
            let text = value["text"].as_str().unwrap_or_default();
            let text = if text.is_empty() {
                "Nothing yet."
            } else {
                text
            };
            if buffer.char_count() as usize != text.chars().count() {
                let place = scroll.vadjustment();
                let end = place.value() + place.page_size() >= place.upper() - 30.0;
                buffer.set_text(text);
                if end {
                    glib::idle_add_local_once(move || place.set_value(place.upper()));
                }
            }
        });
    }

    pub fn close_log(&self) {
        self.log_of.replace(None);
        self.drawer.hide();
    }
}

fn icon_nav(
    store: &Rc<Store>,
    id: &'static str,
    name: &'static str,
    go: impl Fn() + 'static,
    classes: &str,
) -> gtk::Button {
    let nav = gtk::Button::new().class("nav").class(classes).named(name);
    let row = hbox(12);
    row.add(&draw::icon(id, 18));
    row.add(&line(name, "wide").grow());
    if id == "updates" {
        let count = gtk::Label::new(None).class("cnt").middle();
        count.set_no_show_all(true);
        store.watch(&count, |store, count| {
            let n = store
                .updates
                .borrow()
                .as_ref()
                .map_or(0, |u| u.count(store.show_aur.get()));
            count.set_text(&n.to_string());
            count.set_visible(n > 0);
        });
        row.add(&count);
    }
    nav.add(&row);
    nav.connect_clicked(move |_| go());
    nav
}
