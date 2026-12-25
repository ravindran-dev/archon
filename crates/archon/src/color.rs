//! Minimal ANSI color helpers. No dependency needed for a handful of SGR
//! codes; respects `NO_COLOR` (https://no-color.org) and disables itself
//! when stdout isn't a terminal (piped output, `archon ... | tee log`).

use std::io::IsTerminal;
use std::sync::OnceLock;

pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::io::stdout().is_terminal() && allows_color())
}

pub fn allows_color() -> bool {
    std::env::var_os("NO_COLOR").is_none()
        && std::env::var_os("TERM").as_deref() != Some("dumb".as_ref())
}

fn wrap(s: &str, code: &str) -> String {
    if enabled() {
        format!("\x1b[{code}m{s}\x1b[0m")
    } else {
        s.to_string()
    }
}

pub fn red(s: &str) -> String {
    wrap(s, "31")
}
pub fn green(s: &str) -> String {
    wrap(s, "32")
}
pub fn yellow(s: &str) -> String {
    wrap(s, "33")
}
pub fn cyan(s: &str) -> String {
    wrap(s, "36")
}
pub fn bold(s: &str) -> String {
    wrap(s, "1")
}
pub fn dim(s: &str) -> String {
    wrap(s, "2")
}
pub fn bold_red(s: &str) -> String {
    wrap(s, "1;31")
}
pub fn bold_green(s: &str) -> String {
    wrap(s, "1;32")
}

/// A colour of the active Dmon theme, such as "accent". The full-screen views
/// use it; ordinary output uses the terminal's palette, which Dmon sets too.
pub fn dmon(name: &str) -> Option<(u8, u8, u8)> {
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    type Colours = BTreeMap<String, (u8, u8, u8)>;
    static KNOWN: Mutex<Option<(Instant, Colours)>> = Mutex::new(None);
    let truecolor = std::env::var("COLORTERM").is_ok_and(|s| s == "truecolor" || s == "24bit");
    if !truecolor || !allows_color() || cfg!(test) {
        return None;
    }
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // read again now and then: the theme can change while a view is open
    if known
        .as_ref()
        .is_none_or(|(at, _)| at.elapsed() > Duration::from_secs(1))
    {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".config")));
        let text =
            config.and_then(|c| std::fs::read_to_string(c.join("dmon/theme/tokens.json")).ok());
        *known = Some((Instant::now(), theme_colours(&text.unwrap_or_default())));
    }
    known.as_ref()?.1.get(name).copied()
}

fn theme_colours(tokens: &str) -> std::collections::BTreeMap<String, (u8, u8, u8)> {
    let tokens: serde_json::Value = serde_json::from_str(tokens).unwrap_or_default();
    let hex = |text: &str| {
        let digits = text.strip_prefix('#').filter(|d| d.len() == 6)?;
        let n = u32::from_str_radix(digits, 16).ok()?;
        Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
    };
    let all = tokens["colors"].as_object().into_iter().flatten();
    all.filter_map(|(name, colour)| Some((name.clone(), hex(colour.as_str()?)?)))
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_only_real_colours_from_a_theme() {
        let colours = super::theme_colours(
            r##"{"colors": {"accent": "#1A1A1A", "bg0": "red", "fg": "#12", "x": 3}}"##,
        );
        assert_eq!(colours.len(), 1);
        assert_eq!(colours["accent"], (26, 26, 26));
        assert!(super::theme_colours("not json").is_empty());
    }
}
