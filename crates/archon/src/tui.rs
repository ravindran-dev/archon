mod dashboard;
pub mod pacman;
mod picker;

use std::io::{IsTerminal, stderr, stdin, stdout};

use anyhow::{Context, Result, ensure};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::prelude::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};
use ratatui::{DefaultTerminal, Frame};

pub use dashboard::watch;
pub use picker::select_package;

pub fn check_terminal(alternative: &str) -> Result<()> {
    ensure!(
        stdin().is_terminal()
            && stdout().is_terminal()
            && std::env::var_os("TERM").is_some_and(|term| !term.is_empty() && term != "dumb"),
        "This view requires an interactive terminal. Use `{alternative}` for plain output."
    );
    Ok(())
}

struct Screen(DefaultTerminal);

impl Screen {
    fn open() -> Result<Self> {
        match ratatui::try_init() {
            Ok(terminal) => Ok(Self(terminal)),
            Err(error) => {
                ratatui::restore();
                Err(error).context("opening the Archon terminal interface")
            }
        }
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        let _ = self.0.show_cursor();
        if let Err(error) = ratatui::try_restore() {
            use std::io::Write;
            let _ = writeln!(stderr(), "Could not restore terminal: {error}");
        }
    }
}

fn quit(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Esc | KeyCode::Char('q'))
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

fn pressed(key: KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

#[derive(Clone, Copy)]
struct Theme {
    accent: Style,
    good: Style,
    warning: Style,
    error: Style,
    muted: Style,
    strong: Style,
}

impl Theme {
    fn current() -> Self {
        let color = |name, tone| {
            if let Some((r, g, b)) = crate::color::dmon(name) {
                Style::new().fg(Color::Rgb(r, g, b))
            } else if crate::color::allows_color() {
                Style::new().fg(tone)
            } else {
                Style::new()
            }
        };
        Self {
            accent: color("accent", Color::Cyan),
            good: color("success", Color::Green),
            warning: color("warning", Color::Yellow),
            error: color("error", Color::Red),
            muted: Style::new().dim(),
            strong: Style::new().bold(),
        }
    }

    fn panel(self, title: &str, edge: Style) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(edge)
            .title(Line::styled(format!(" {title} "), edge.patch(self.strong)))
    }
}

fn chrome(frame: &mut Frame<'_>, theme: Theme, title: &str, controls: &[(&str, &str)]) -> Rect {
    let area = frame.area();
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(0),
        Constraint::Length(2),
    ])
    .areas(area);
    let top = Block::new()
        .borders(Borders::BOTTOM)
        .border_style(theme.muted);
    let top_inner = top.inner(header);
    frame.render_widget(top, header);
    let [brand, view] =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas(top_inner);
    frame.render_widget(
        Line::from(vec![
            Span::styled("ARCHON", theme.accent.patch(theme.strong)),
            Span::styled(concat!("  v", env!("CARGO_PKG_VERSION")), theme.muted),
        ])
        .centered(),
        brand,
    );
    frame.render_widget(Line::styled(title, theme.strong).centered(), view);

    let bottom = Block::new().borders(Borders::TOP).border_style(theme.muted);
    let bottom_inner = bottom.inner(footer);
    frame.render_widget(bottom, footer);
    let legend: Vec<_> = controls
        .iter()
        .flat_map(|(key, action)| {
            [
                Span::styled(*key, theme.accent.patch(theme.strong)),
                Span::raw(format!(" {action}   ")),
            ]
        })
        .collect();
    frame.render_widget(Line::from(legend).centered(), bottom_inner);
    body
}
