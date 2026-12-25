//! Colours, font and motion of the running Dmon theme.
use std::cell::RefCell;
use std::path::PathBuf;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use serde_json::Value;

/// Dmon Void, for a desktop without Dmon and for names a theme leaves out.
const VOID: [(&str, &str); 19] = [
    ("bg0", "#090B0E"),
    ("bg1", "#101419"),
    ("surface", "#181D24"),
    ("elevated", "#222831"),
    ("border", "#2A323C"),
    ("faint", "#46505C"),
    ("fg", "#F4F6F8"),
    ("fg2", "#A4ADB8"),
    ("fg3", "#9AA1AA"),
    ("accent", "#B8F53D"),
    ("accent_hover", "#CCFF65"),
    ("on_accent", "#0B1003"),
    ("success", "#48D597"),
    ("warning", "#F5C451"),
    ("error", "#F87171"),
    ("info", "#79AAFF"),
    ("shadow", "#000000"),
    ("accent_ink", "#B8F53D"),
    ("overlay", "#FFFFFF"),
];

pub fn config_home() -> PathBuf {
    glib::user_config_dir()
}

/// The theme's name as Dmon shows it, if Dmon is installed.
pub fn name() -> Option<String> {
    let text = std::fs::read_to_string(config_home().join("dmon/theme/tokens.json")).ok()?;
    let tokens: Value = serde_json::from_str(&text).ok()?;
    Some(
        tokens["name"]
            .as_str()
            .or(tokens["id"].as_str())?
            .to_string(),
    )
}

fn sheet() -> String {
    let mut css = String::new();
    for (name, colour) in VOID {
        css.push_str(&format!("@define-color {name} {colour};\n"));
    }
    // later definitions win
    let theme = config_home().join("dmon/theme");
    css.push_str(&std::fs::read_to_string(theme.join("colors.css")).unwrap_or_default());
    css.push('\n');
    css.push_str(include_str!("style.css"));

    let tokens: Value = std::fs::read_to_string(theme.join("tokens.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let look = &tokens["appearance"];
    if let Some(font) = look["font_family"].as_str() {
        let family = font.trim_end_matches(|c: char| c.is_ascii_digit() || c == ' ');
        let family: String = family
            .chars()
            .filter(|c| c.is_alphanumeric() || " -_".contains(*c))
            .collect();
        if !family.is_empty() {
            css.push_str(&format!(
                ".archon {{ font-family: \"{family}\", monospace; }}\n"
            ));
        }
    }
    let config =
        std::fs::read_to_string(config_home().join("dmon/config.toml")).unwrap_or_default();
    let still = look["reduced_motion"].as_bool().unwrap_or(false)
        || config.lines().any(|l| {
            matches!(
                l.replace(' ', "").as_str(),
                "motion=\"reduced\"" | "motion=\"off\""
            )
        });
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(tokens["mode"].as_str() != Some("light"));
        settings.set_gtk_enable_animations(!still);
    }
    css
}

pub fn moves() -> bool {
    gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations())
}

/// Applies the theme now and whenever Dmon renders another one.
pub fn install(changed: impl Fn() + 'static) {
    let provider = gtk::CssProvider::new();
    if let Some(screen) = gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
        );
    }
    let shown = RefCell::new(String::new());
    let apply = move || {
        let css = sheet();
        if *shown.borrow() == css {
            return false;
        }
        if let Err(error) = provider.load_from_data(css.as_bytes()) {
            eprintln!("archon-store: theme: {error}");
        }
        shown.replace(css);
        true
    };
    apply();
    let folder = gio::File::for_path(config_home().join("dmon/theme"));
    let flags = gio::FileMonitorFlags::WATCH_MOVES;
    if let Ok(monitor) = folder.monitor_directory(flags, gio::Cancellable::NONE) {
        let apply = std::rc::Rc::new((apply, changed));
        monitor.connect_changed(move |_, _, _, _| {
            // several files change together: read them once they are all there
            let apply = apply.clone();
            glib::timeout_add_local_once(std::time::Duration::from_millis(120), move || {
                if apply.0() {
                    apply.1();
                }
            });
        });
        // it lives as long as the window's program
        std::mem::forget(monitor);
    }
}
