use anyhow::Result;
use crossterm::event::{self, Event, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};

use super::{Screen, Theme, chrome, pressed};
use crate::search::Hit;
use crate::ui::terminal_text;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub fn select_package(
    initial: &str,
    all: bool,
    search: impl Fn(&str) -> Vec<Hit> + Send + 'static,
) -> Result<Option<(String, bool)>> {
    let mut screen = Screen::open()?;
    let theme = Theme::current();
    let (requests, queries) = mpsc::channel::<String>();
    let (responses, results) = mpsc::channel();
    std::thread::spawn(move || {
        while let Ok(mut query) = queries.recv() {
            for newer in queries.try_iter() {
                query = newer;
            }
            let hits = search(&query);
            if responses.send((query, hits)).is_err() {
                break;
            }
        }
    });
    let mut query = initial.to_owned();
    let mut state = ListState::default().with_selected(Some(0));
    let mut hits = Vec::new();
    let mut pending = Some(Instant::now());
    let mut loading = false;
    loop {
        if pending.is_some_and(|at| Instant::now() >= at) {
            pending = None;
            loading = query.trim().chars().count() >= 2;
            if loading {
                requests.send(query.clone())?;
            }
        }
        while let Ok((requested, found)) = results.try_recv() {
            if requested == query {
                hits = found;
                state.select(Some(0));
                loading = false;
            }
        }
        let shown = if all { hits.len() } else { hits.len().min(15) };
        let message = if query.trim().chars().count() < 2 {
            "Type at least two characters"
        } else if loading || pending.is_some() {
            "Searching repositories…"
        } else {
            "No matching packages"
        };
        screen.0.draw(|frame| {
            draw(
                frame,
                theme,
                &query,
                &hits[..shown],
                hits.len(),
                &mut state,
                message,
            )
        })?;
        if !event::poll(Duration::from_millis(70))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if !pressed(key) {
            continue;
        }
        let selected = state.selected().unwrap_or(0);
        let last = shown.saturating_sub(1);
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c')
                if key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                return Ok(None);
            }
            KeyCode::Enter | KeyCode::F(2) if selected < shown => {
                return Ok(Some((
                    hits[selected].name.clone(),
                    key.code == KeyCode::F(2),
                )));
            }
            KeyCode::Up => state.select(Some(selected.saturating_sub(1))),
            KeyCode::Down => state.select(Some((selected + 1).min(last))),
            KeyCode::PageUp => state.select(Some(selected.saturating_sub(10))),
            KeyCode::PageDown => state.select(Some((selected + 10).min(last))),
            KeyCode::Home => state.select(Some(0)),
            KeyCode::End => state.select(Some(last)),
            KeyCode::Backspace | KeyCode::Char(_) => {
                match key.code {
                    KeyCode::Backspace => {
                        query.pop();
                    }
                    KeyCode::Char(c) if !c.is_control() && query.len() < 256 => query.push(c),
                    _ => continue,
                }
                hits.clear();
                state.select(Some(0));
                pending = Some(Instant::now() + Duration::from_millis(300));
            }
            _ => {}
        }
    }
}

fn draw(
    frame: &mut Frame<'_>,
    theme: Theme,
    term: &str,
    hits: &[Hit],
    total: usize,
    state: &mut ListState,
    message: &str,
) {
    let body = chrome(
        frame,
        theme,
        &format!("Search › {}▏", terminal_text(term)),
        &[
            ("↑↓", "Select"),
            ("Enter", "Preview"),
            ("F2", "Install"),
            ("Esc", "Close"),
        ],
    );
    if body.width < 30 || body.height < 6 {
        frame.render_widget(
            Paragraph::new("Enlarge the terminal to browse packages. Esc closes the picker.")
                .wrap(Wrap { trim: true }),
            body,
        );
        return;
    }
    let (results, details): (Rect, Rect) = if body.width >= 82 {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(53), Constraint::Percentage(47)])
                .spacing(1)
                .areas(body);
        (left, right)
    } else if body.height >= 11 {
        let [top, bottom] =
            Layout::vertical([Constraint::Min(4), Constraint::Length(7)]).areas(body);
        (top, bottom)
    } else {
        (body, Rect::default())
    };

    let title = if hits.is_empty() {
        message.into()
    } else if hits.len() == total {
        format!("Results · {total}")
    } else {
        format!("Results · top {} of {total}", hits.len())
    };
    let mut block = theme.panel(&title, theme.accent);
    if hits.len() < total && results.width >= 38 {
        block = block.title_bottom(Line::styled(" Use --all for every match ", theme.muted));
    }
    let rows = hits.iter().map(|hit| {
        ListItem::new(Line::from(vec![
            Span::styled(
                if hit.source == "aur" {
                    "AUR   "
                } else {
                    "Repo  "
                },
                source_style(theme, hit),
            ),
            Span::raw(terminal_text(&hit.name)),
        ]))
    });
    frame.render_stateful_widget(
        List::new(rows)
            .block(block)
            .highlight_style(theme.strong.reversed())
            .highlight_symbol("› ")
            .scroll_padding(1),
        results,
        state,
    );
    if !details.is_empty()
        && let Some(hit) = state.selected().and_then(|index| hits.get(index))
    {
        let source = if hit.source == "aur" {
            format!("AUR · {} votes", hit.votes)
        } else {
            "Official repository".into()
        };
        let mut lines = vec![
            Line::styled(terminal_text(&hit.name), theme.strong),
            Line::styled(terminal_text(&hit.version), theme.muted),
            Line::styled(source, source_style(theme, hit)),
        ];
        if let Some(description) = &hit.description {
            lines.push(Line::default());
            lines.push(Line::raw(terminal_text(description)));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .block(theme.panel("Package details", theme.muted))
                .wrap(Wrap { trim: true }),
            details,
        );
    }
}

fn source_style(theme: Theme, hit: &Hit) -> ratatui::style::Style {
    if hit.source == "aur" {
        theme.warning
    } else {
        theme.accent
    }
}
