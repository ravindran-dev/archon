use std::collections::VecDeque;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use archon_distro::Distro;
use archon_distro::transaction::ChangeAction;
use crossterm::event::{self, Event, KeyCode};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{LineGauge, Paragraph, Wrap};

use super::{Screen, Theme, check_terminal, chrome, pressed, quit};
use crate::transaction_state::{Record, Status, Store, state_directory};
use crate::ui::{action_label, bytes, completed_phases, status_label, terminal_text};

const REFRESH: Duration = Duration::from_millis(500);
const JOURNAL_LIMIT: usize = 24;

pub fn watch(id: &str) -> Result<()> {
    check_terminal("archon transaction show <id>")?;
    let store = Store::open_existing(&state_directory()?).context(
        "opening the saved journal; use `archon transaction list` to find transaction IDs",
    )?;
    let mut seen = None;
    let record = store
        .load_changed(id, &mut seen)?
        .context("transaction is missing")?;
    let mut view = Dashboard::new(record);
    let theme = Theme::current();
    let mut screen = Screen::open()?;
    let mut refresh_at = Instant::now() + REFRESH;
    let mut redraw = true;

    loop {
        if Instant::now() >= refresh_at {
            if let Some(record) = store.load_changed(id, &mut seen)? {
                view.update(record);
                redraw = true;
            }
            redraw |= view.check_coordinator();
            refresh_at = Instant::now() + REFRESH;
        }
        if redraw {
            screen.0.draw(|frame| view.draw(frame, theme))?;
            redraw = false;
        }
        if !event::poll(refresh_at.saturating_duration_since(Instant::now()))? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if pressed(key) => {
                if quit(key) {
                    return Ok(());
                }
                match key.code {
                    KeyCode::Char('j') | KeyCode::F(5) => view.journal_open = !view.journal_open,
                    KeyCode::Down if !view.journal_open => {
                        view.offset = view.offset.saturating_add(1)
                    }
                    KeyCode::Up if !view.journal_open => {
                        view.offset = view.offset.saturating_sub(1)
                    }
                    _ => continue,
                }
                redraw = true;
            }
            Event::Resize(..) => redraw = true,
            _ => {}
        }
    }
}

struct Dashboard {
    record: Record,
    journal: VecDeque<(u64, Status)>,
    distro: String,
    kernel: String,
    offset: usize,
    journal_open: bool,
    coordinator_stopped: bool,
}

impl Dashboard {
    fn new(record: Record) -> Self {
        let journal = VecDeque::from([(record.updated_at, record.status)]);
        let mut view = Self {
            record,
            journal,
            distro: terminal_text(&Distro::detect().to_string()),
            kernel: std::fs::read_to_string("/proc/sys/kernel/osrelease")
                .map(|value| terminal_text(value.trim()))
                .unwrap_or_else(|_| "Unavailable".into()),
            offset: 0,
            journal_open: false,
            coordinator_stopped: false,
        };
        view.check_coordinator();
        view
    }

    fn check_coordinator(&mut self) -> bool {
        let stopped =
            self.record.status.in_flight() && matches!(self.record.owner.alive(), Ok(false));
        std::mem::replace(&mut self.coordinator_stopped, stopped) != stopped
    }

    fn update(&mut self, record: Record) {
        let checkpoint = (record.updated_at, record.status);
        if self.journal.back() != Some(&checkpoint) {
            if self.journal.len() == JOURNAL_LIMIT {
                self.journal.pop_front();
            }
            self.journal.push_back(checkpoint);
        }
        self.record = record;
    }

    fn draw(&mut self, frame: &mut Frame<'_>, theme: Theme) {
        let operation = self.record.plan.request.operation;
        let controls = if self.journal_open {
            vec![("J/F5", "Pipeline"), ("Q", "Close")]
        } else {
            vec![("↑↓", "Packages"), ("J/F5", "Journal"), ("Q", "Close")]
        };
        let body = chrome(
            frame,
            theme,
            &format!("Transactions › {operation:?}"),
            &controls,
        );
        if body.height < 6 || body.width < 34 {
            frame.render_widget(
                Paragraph::new("Enlarge the terminal to view this transaction. Q closes the view.")
                    .wrap(Wrap { trim: true }),
                body,
            );
        } else if self.journal_open {
            self.draw_journal(frame, theme, body);
        } else {
            let main = if body.width >= 88 && body.height >= 18 {
                let [side, main] = Layout::horizontal([Constraint::Length(32), Constraint::Min(0)])
                    .spacing(1)
                    .areas(body);
                let [environment, journal] =
                    Layout::vertical([Constraint::Length(7), Constraint::Min(0)])
                        .spacing(1)
                        .areas(side);
                self.draw_environment(frame, theme, environment);
                self.draw_journal(frame, theme, journal);
                main
            } else {
                body
            };
            let pipeline_height = if main.height >= 12 { 7 } else { 4 };
            let [pipeline, packages] =
                Layout::vertical([Constraint::Length(pipeline_height), Constraint::Min(0)])
                    .areas(main);
            self.draw_pipeline(frame, theme, pipeline);
            self.draw_packages(frame, theme, packages);
        }
    }

    fn draw_environment(&self, frame: &mut Frame<'_>, theme: Theme, area: Rect) {
        let plan = &self.record.plan;
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(self.distro.as_str(), theme.strong),
                field(theme, "Kernel", &self.kernel),
                field(theme, "Engine", &plan.backend),
                Line::default(),
                field(theme, "Archive size", &bytes(plan.download_bytes)),
            ])
            .block(theme.panel("Environment", theme.accent)),
            area,
        );
    }

    fn draw_journal(&self, frame: &mut Frame<'_>, theme: Theme, area: Rect) {
        let title = if self.journal_open {
            "Transaction journal · observed checkpoints"
        } else {
            "Transaction journal"
        };
        let block = theme.panel(title, theme.accent);
        let inner = block.inner(area);
        let recovery_needed = self.record.error.is_some() || self.coordinator_stopped;
        let header_rows = if self.journal_open && recovery_needed {
            7
        } else if self.journal_open {
            2
        } else {
            0
        };
        let mut lines = Vec::new();
        if self.journal_open {
            lines.push(field(theme, "Transaction", &self.record.id));
            if let Some(error) = &self.record.error {
                lines.push(Line::styled(terminal_text(error), theme.error));
            }
            if recovery_needed {
                lines.push(Line::raw(format!(
                    "Inspect with `archon transaction recover {}`",
                    self.record.id
                )));
            }
            lines.push(Line::default());
        }
        for &(time, status) in self
            .journal
            .iter()
            .rev()
            .take(usize::from(inner.height.saturating_sub(header_rows)))
        {
            lines.push(Line::from(vec![
                Span::styled(
                    format!(
                        "{:02}:{:02}:{:02}Z  ",
                        time / 3600 % 24,
                        time / 60 % 60,
                        time % 60
                    ),
                    theme.muted,
                ),
                Span::styled(status_label(status), status_style(theme, status)),
            ]));
        }
        frame.render_widget(
            Paragraph::new(lines).block(block).wrap(Wrap { trim: true }),
            area,
        );
    }

    fn draw_pipeline(&self, frame: &mut Frame<'_>, theme: Theme, area: Rect) {
        let status = self.record.status;
        let color = if self.coordinator_stopped {
            theme.warning
        } else {
            status_style(theme, status)
        };
        let block = theme.panel("Transaction pipeline", color);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [status_row, gauge, stages] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
        ])
        .areas(inner);
        if self.coordinator_stopped {
            frame.render_widget(
                Line::styled("Coordinator stopped", color.patch(theme.strong)),
                status_row,
            );
            frame.render_widget(
                Line::styled("Open the journal for recovery", theme.muted),
                gauge,
            );
            return;
        }
        frame.render_widget(
            Line::styled(status_label(status), color.patch(theme.strong)),
            status_row,
        );
        let Some(completed) = completed_phases(status) else {
            if self.record.error.is_some() {
                frame.render_widget(
                    Line::styled("Open the journal for details", theme.muted),
                    gauge,
                );
            }
            return;
        };
        frame.render_widget(
            LineGauge::default()
                .filled_style(color)
                .unfilled_style(theme.muted)
                .ratio(completed as f64 / 3.0)
                .label(format!("{completed}/3 stages")),
            gauge,
        );
        if stages.is_empty() {
            return;
        }
        let mut phase_lines = Vec::new();
        for (index, (phase, label)) in [
            (Status::Downloading, "Download archives"),
            (Status::Verifying, "Verify archives"),
            (Status::Committing, "Apply changes"),
        ]
        .into_iter()
        .enumerate()
        {
            let (mark, style) = if (index as u64) < completed {
                ("✓", theme.good)
            } else if status == phase {
                ("›", theme.warning.patch(theme.strong))
            } else {
                ("·", theme.muted)
            };
            phase_lines.push(Line::styled(format!("{mark} {label}"), style));
        }
        frame.render_widget(Paragraph::new(phase_lines), stages);
    }

    fn draw_packages(&mut self, frame: &mut Frame<'_>, theme: Theme, area: Rect) {
        let plan = &self.record.plan;
        let total = plan.changes.len();
        let block = theme.panel(&format!("Package changes · {total}"), theme.accent);
        let rows = usize::from(block.inner(area).height / 2).max(1);
        self.offset = self.offset.min(total.saturating_sub(rows));
        let mut lines = Vec::new();
        for change in plan.changes.iter().skip(self.offset).take(rows) {
            let action = match change.action {
                ChangeAction::Remove | ChangeAction::Replaced => theme.error,
                ChangeAction::Downgrade => theme.warning,
                _ => theme.accent,
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{:<14}", action_label(change.action)), action),
                Span::styled(terminal_text(&change.package.name), theme.strong),
            ]));
            lines.push(Line::styled(
                format!(
                    "              {}.{} · {}",
                    terminal_text(&change.package.version),
                    terminal_text(&change.package.architecture),
                    terminal_text(&change.repository)
                ),
                theme.muted,
            ));
        }
        if total == 0 {
            lines.push(Line::styled("No package changes", theme.muted));
        }
        let block = if total > rows {
            block.title_bottom(
                Line::styled(
                    format!(" {}–{} of {total} ", self.offset + 1, self.offset + rows),
                    theme.muted,
                )
                .right_aligned(),
            )
        } else {
            block
        };
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }
}

fn field(theme: Theme, label: &str, value: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label}  "), theme.muted),
        Span::raw(value.to_owned()),
    ])
}

fn status_style(theme: Theme, status: Status) -> ratatui::style::Style {
    match status {
        Status::Completed => theme.good,
        Status::Failed | Status::Uncertain => theme.error,
        Status::AwaitingConfirmation | Status::Verifying | Status::Committing => theme.warning,
        Status::Cancelled => theme.muted,
        _ => theme.accent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    fn screen(view: &mut Dashboard, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| view.draw(frame, Theme::current()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .chunks(usize::from(width))
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn wide_and_narrow_views_show_real_checkpoint_and_package_changes() {
        let plan =
            serde_json::from_str(include_str!("../../tests/fixtures/native-plan.json")).unwrap();
        let mut record = Record::new(plan).unwrap();
        let mut view = Dashboard::new(record.clone());
        record.set_status(Status::Verifying);
        view.update(record.clone());
        let wide = screen(&mut view, 108, 28);
        assert!(wide.contains("Environment"));
        assert!(wide.contains("Transaction journal"));
        assert!(wide.contains("1/3 stages"));
        assert!(wide.contains("✓ Download archives"));
        assert!(wide.contains("› Verify archives"));
        assert!(wide.contains("old-demo"));
        let narrow = screen(&mut view, 44, 16);
        assert!(!narrow.contains("Environment"));
        assert!(narrow.contains("Verifying archives"));
        assert!(narrow.contains("Package changes"));

        record.set_status(Status::Uncertain);
        record.error = Some("Interrupted during native commit".into());
        view.update(record);
        let interrupted = screen(&mut view, 108, 28);
        assert!(interrupted.contains("Needs recovery"));
        assert!(!interrupted.contains("3/3 stages"));
        view.journal_open = true;
        assert!(screen(&mut view, 108, 28).contains("Interrupted during native commit"));
    }
}
