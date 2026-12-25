//! Small builders, so the pages read like their layout.
use gtk::prelude::*;
use gtk::{gdk, glib, pango};

use crate::draw;

pub trait Look: IsA<gtk::Widget> + Sized {
    fn class(self, names: &str) -> Self {
        let context = self.style_context();
        names
            .split_whitespace()
            .for_each(|name| context.add_class(name));
        self
    }
    fn grow(self) -> Self {
        self.set_hexpand(true);
        self
    }
    fn top(self, margin: i32) -> Self {
        self.set_margin_top(margin);
        self
    }
    fn middle(self) -> Self {
        self.set_valign(gtk::Align::Center);
        self
    }
    fn start(self) -> Self {
        self.set_halign(gtk::Align::Start);
        self
    }
    fn named(self, name: &str) -> Self {
        if let Some(accessible) = self.accessible() {
            accessible.set_name(name);
        }
        self
    }
}
impl<W: IsA<gtk::Widget>> Look for W {}

pub fn vbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

pub fn hbox(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

pub fn has(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    let context = widget.style_context();
    if on {
        context.add_class(class)
    } else {
        context.remove_class(class)
    }
}

/// One line, shortened when there is no room.
pub fn line(text: &str, classes: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label.class(classes)
}

/// Text that wraps.
pub fn para(text: &str, classes: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(0.0);
    label.set_line_wrap(true);
    label.set_line_wrap_mode(pango::WrapMode::WordChar);
    label.class(classes)
}

/// A few lines at most.
pub fn clamp(text: &str, classes: &str, lines: i32) -> gtk::Label {
    let label = para(text, classes);
    label.set_lines(lines);
    label.set_ellipsize(pango::EllipsizeMode::End);
    label
}

pub fn button(text: &str, classes: &str, go: impl Fn() + 'static) -> gtk::Button {
    let button = gtk::Button::with_label(text)
        .class("btn")
        .class(classes)
        .middle();
    button.connect_clicked(move |_| go());
    button
}

pub fn icon_button(
    icon: &'static str,
    name: &str,
    classes: &str,
    go: impl Fn() + 'static,
) -> gtk::Button {
    let button = gtk::Button::new()
        .class("btn")
        .class(classes)
        .middle()
        .named(name);
    button.add(&draw::icon(icon, 18));
    button.set_tooltip_text(Some(name));
    button.connect_clicked(move |_| go());
    button
}

/// Text and a small icon in one button.
pub fn labelled(
    icon: &'static str,
    text: &str,
    classes: &str,
    icon_first: bool,
    go: impl Fn() + 'static,
) -> gtk::Button {
    let button = gtk::Button::new().class(classes).start();
    let content = hbox(6);
    let (label, icon) = (gtk::Label::new(Some(text)), draw::icon(icon, 14));
    if icon_first {
        content.add(&icon);
        content.add(&label);
    } else {
        content.add(&label);
        content.add(&icon);
    }
    content.set_halign(gtk::Align::Center);
    button.add(&content);
    button.connect_clicked(move |_| go());
    button
}

/// Arch's own repositories. Others, such as a vendor's, are named as they are.
pub fn from_arch(repo: Option<&str>) -> bool {
    const ARCH: [&str; 7] = [
        "core",
        "extra",
        "multilib",
        "core-testing",
        "extra-testing",
        "multilib-testing",
        "gnome-unstable",
    ];
    repo.is_none_or(|r| ARCH.contains(&r))
}

pub fn badge(card: &crate::model::Card) -> gtk::Box {
    let other = card
        .repo
        .as_deref()
        .filter(|r| card.source == "official" && !from_arch(Some(r)));
    source(&card.source, other)
}

fn source(source: &str, repo: Option<&str>) -> gtk::Box {
    let (icon, text) = match source {
        _ if repo.is_some() => ("official", repo.unwrap_or_default()),
        "aur" => ("aur", "AUR"),
        "dmon" => ("dmon", "Dmon"),
        "local" => ("installed", "This computer"),
        _ => ("official", "Official"),
    };
    let badge = hbox(6).class("src").class(source).middle().start();
    badge.add(&draw::icon(icon, 13));
    badge.add(&gtk::Label::new(Some(text)));
    badge
}

/// Icon and a short word, as in the plan's rows.
pub fn mark(icon: &'static str, text: &str, classes: &str) -> gtk::Box {
    let mark = hbox(6).class("sm").class(classes).middle();
    mark.add(&draw::icon(icon, 14));
    mark.add(&gtk::Label::new(Some(text)));
    mark
}

/// Makes the whole of `child` a link. Buttons inside keep their own clicks.
pub fn link(child: &impl IsA<gtk::Widget>, name: &str, go: impl Fn() + 'static) -> gtk::EventBox {
    let area = gtk::EventBox::new().class("hit").named(name);
    area.set_can_focus(true);
    area.add(child);
    area.add_events(
        gdk::EventMask::BUTTON_PRESS_MASK
            | gdk::EventMask::BUTTON_RELEASE_MASK
            | gdk::EventMask::ENTER_NOTIFY_MASK
            | gdk::EventMask::LEAVE_NOTIFY_MASK
            | gdk::EventMask::KEY_PRESS_MASK,
    );
    let go = std::rc::Rc::new(go);
    let act = go.clone();
    area.connect_button_release_event(move |area, event| {
        // a button inside, such as Install, has a purpose of its own
        let mut at = gtk::event_widget(&mut event.clone());
        while let Some(widget) = at.filter(|w| w != area) {
            if widget.is::<gtk::Button>() {
                return glib::Propagation::Proceed;
            }
            at = widget.parent();
        }
        let (x, y) = event.position();
        let inside = x >= 0.0
            && y >= 0.0
            && x <= f64::from(area.allocated_width())
            && y <= f64::from(area.allocated_height());
        if event.button() == 1 && inside {
            act();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    area.connect_key_press_event(move |area, event| {
        let key = event.keyval();
        if area.is_focus()
            && [
                gdk::keys::constants::Return,
                gdk::keys::constants::KP_Enter,
                gdk::keys::constants::space,
            ]
            .contains(&key)
        {
            go();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    });
    area.connect_enter_notify_event(|area, _| {
        area.set_state_flags(gtk::StateFlags::PRELIGHT, false);
        glib::Propagation::Proceed
    });
    area.connect_leave_notify_event(|area, event| {
        if event.detail() != gdk::NotifyType::Inferior {
            area.unset_state_flags(gtk::StateFlags::PRELIGHT);
        }
        glib::Propagation::Proceed
    });
    area
}

pub fn field(placeholder: &str) -> (gtk::Box, gtk::Entry) {
    let field = hbox(10).class("field");
    field.add(&draw::icon("search", 18));
    let entry = gtk::Entry::new().grow().named(placeholder);
    entry.set_has_frame(false);
    entry.set_width_chars(4);
    entry.set_placeholder_text(Some(placeholder));
    field.add(&entry);
    for (signal_in, on) in [(true, true), (false, false)] {
        let weak = field.downgrade();
        let mark = move |_: &gtk::Entry, _: &gdk::EventFocus| {
            if let Some(field) = weak.upgrade() {
                has(&field, "focus", on);
            }
            glib::Propagation::Proceed
        };
        if signal_in {
            entry.connect_focus_in_event(mark)
        } else {
            entry.connect_focus_out_event(mark)
        };
    }
    (field, entry)
}

/// Turns false when the widget is destroyed, however long something still holds it.
pub fn alive(widget: &impl IsA<gtk::Widget>) -> std::rc::Rc<std::cell::Cell<bool>> {
    let alive = std::rc::Rc::new(std::cell::Cell::new(true));
    let flag = alive.clone();
    widget.connect_destroy(move |_| flag.set(false));
    alive
}

/// Calls `f` with the text once typing pauses, or at once on Enter.
pub fn on_typing(entry: &gtk::Entry, f: impl Fn(String) + 'static) {
    let (run, f) = (
        std::rc::Rc::new(std::cell::Cell::new(0u32)),
        std::rc::Rc::new(f),
    );
    let (count, act) = (run.clone(), f.clone());
    entry.connect_changed(move |entry| {
        let now = count.get() + 1;
        count.set(now);
        let (count, act, text) = (count.clone(), act.clone(), entry.text().to_string());
        glib::timeout_add_local_once(std::time::Duration::from_millis(180), move || {
            if count.get() == now {
                act(text);
            }
        });
    });
    entry.connect_activate(move |entry| {
        run.set(run.get() + 1);
        f(entry.text().to_string());
    });
}

/// Removes and frees everything inside.
pub fn clear(container: &impl IsA<gtk::Container>) {
    for child in container.children() {
        // SAFETY: the child belongs to this container alone; closures hold it weakly.
        unsafe { child.destroy() };
    }
}

pub fn scroller(child: &impl IsA<gtk::Widget>, horizontal: bool) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    let (h, v) = if horizontal {
        (gtk::PolicyType::Automatic, gtk::PolicyType::Never)
    } else {
        (gtk::PolicyType::Never, gtk::PolicyType::Automatic)
    };
    scroll.set_policy(h, v);
    scroll.add(child);
    scroll
}

/// Text to read and copy, in a box of its own that scrolls.
pub fn code(text: &str) -> (gtk::ScrolledWindow, gtk::TextView) {
    let view = gtk::TextView::new();
    view.set_editable(false);
    view.set_cursor_visible(false);
    view.set_monospace(true);
    if let Some(buffer) = view.buffer() {
        buffer.set_text(text);
    }
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.add(&view);
    (scroll, view)
}

// ---- words ---------------------------------------------------------------------------

pub fn size(bytes: u64) -> String {
    let n = bytes as f64;
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", n / 1e3),
        1_000_000..100_000_000 => format!("{:.1} MB", n / 1e6),
        100_000_000..1_000_000_000 => format!("{:.0} MB", n / 1e6),
        _ => format!("{:.1} GB", n / 1e9),
    }
}

pub fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", thousands(n as u64))
    }
}

pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn clock(seconds: i64) -> String {
    let s = seconds.max(0);
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

pub fn now() -> i64 {
    glib::real_time() / 1_000_000
}

pub fn day(unix: i64) -> String {
    let date = glib::DateTime::from_unix_local(unix).and_then(|d| d.format("%-d %b %Y"));
    date.map(String::from).unwrap_or_default()
}

pub fn when(unix: i64) -> String {
    let start_of = |unix: i64| {
        glib::DateTime::from_unix_local(unix)
            .ok()
            .map(|d| (d.year(), d.day_of_year()))
    };
    match now() - unix {
        ago if ago < 90 => "Just now".into(),
        ago if ago < 3600 => format!("{} min ago", ago / 60),
        _ if start_of(unix) == start_of(now()) => "Today".into(),
        _ if start_of(unix) == start_of(now() - 86400) => "Yesterday".into(),
        _ => day(unix),
    }
}

/// pacman's "Sun Nov 22 18:04:53 2026" as "22 Nov 2026".
pub fn build_date(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    match words[..] {
        [_, month, day, _, .., year] => format!("{day} {month} {year}"),
        _ => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_read_like_the_design() {
        assert_eq!(size(12_400_000), "12.4 MB");
        assert_eq!(size(118_000_000), "118 MB");
        assert_eq!(size(3_100_000_000), "3.1 GB");
        assert_eq!(thousands(2310), "2,310");
        assert_eq!(clock(48), "0:48");
        assert_eq!(count(1, "package", "packages"), "1 package");
        assert_eq!(build_date("Sun Nov 22 18:04:53 2026"), "22 Nov 2026");
        assert_eq!(build_date("Sun Nov 22 18:04:53 UTC 2026"), "22 Nov 2026");
    }
}
