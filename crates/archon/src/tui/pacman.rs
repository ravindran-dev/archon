//! Native package transaction dashboard and journal.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub mod terminal;
use anyhow::Result;
use archon_distro::Distro;
use crossterm::event::{self, Event, KeyCode, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::prelude::{Color, Frame, Rect, Style};
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::{Block, BorderType, Padding};
use ratatui::widgets::{Paragraph, Wrap};
use std::time::Instant;
use terminal::NativeTerminal;

use super::{Screen, check_terminal, pressed, quit};
use crate::ui::terminal_text;

// Reopen on each poll to follow rotation. Read only the newest 64 KiB and
// leave incomplete records for the next refresh.
#[derive(Default)]
struct Journal {
    revision: Option<(u64, u64, i64, i64)>,
    entries: Vec<String>,
}

impl Journal {
    fn refresh(&mut self, path: &Path) -> std::io::Result<()> {
        let mut file = File::open(path)?;
        let meta = file.metadata()?;
        let revision = (meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec());
        if self.revision == Some(revision) {
            return Ok(());
        }
        let start = meta.len().saturating_sub(65536);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.take(meta.len() - start).read_to_end(&mut bytes)?;
        self.entries = bytes
            .split_inclusive(|&b| b == b'\n')
            .skip(usize::from(start > 0))
            .filter_map(|line| line.strip_suffix(b"\n"))
            .map(|line| terminal_text(&String::from_utf8_lossy(line)))
            .collect();
        self.revision = Some(revision);
        Ok(())
    }
}

/// The Dmon theme's colour `name`; elsewhere Archon's own.
fn tone(name: &str, rgb: (u8, u8, u8), fallback: Color) -> Style {
    if !crate::color::allows_color() {
        return Style::default();
    }
    let truecolor = std::env::var("COLORTERM").is_ok_and(|s| s == "truecolor" || s == "24bit");
    let rgb = crate::color::dmon(name).unwrap_or(rgb);
    Style::default().fg(if truecolor {
        Color::Rgb(rgb.0, rgb.1, rgb.2)
    } else {
        fallback
    })
}
/// Native progress is advisory UI data. The command still owns the transaction.
fn transfer_rate(row: &str, distro: &Distro) -> Option<String> {
    let parts: Vec<_> = row.split_whitespace().collect();
    let rate = parts.windows(2).find(|pair| {
        matches!(
            pair[1],
            "B/s" | "kB/s" | "KB/s" | "KiB/s" | "MB/s" | "MiB/s" | "GB/s" | "GiB/s"
        ) && pair[0].parse::<f64>().is_ok()
    })?;
    let name = if *distro == Distro::Fedora {
        row.split('|')
            .next()?
            .split_whitespace()
            .find(|token| !token.starts_with(['[', '(']))?
    } else {
        parts.first()?
    };
    Some(format!("{} {}  ·  {}", rate[0], rate[1], name))
}

struct InstallInfo {
    name: String,
    version: String,
    source: String,
    description: String,
    plan: String,
    stage: String,
    detail: String,
    transfer: Option<(String, u64, u64)>,
    started: Instant,
}
impl InstallInfo {
    fn new(target: &str) -> Self {
        Self {
            name: target.into(),
            version: String::new(),
            source: String::new(),
            description: String::new(),
            plan: String::new(),
            stage: "Starting".into(),
            detail: String::new(),
            transfer: None,
            started: Instant::now(),
        }
    }
    fn update(&mut self, event: crate::telemetry::Event) {
        use crate::telemetry::Event;
        match event {
            Event::Package {
                name,
                version,
                source,
                description,
            } => {
                self.name = terminal_text(&name);
                self.version = terminal_text(&version);
                self.source = terminal_text(&source);
                self.description = terminal_text(&description);
                self.transfer = None;
            }
            Event::Plan { official, aur } => {
                self.plan = format!("{official} official  ·  {aur} AUR")
            }
            Event::Stage(label) => {
                self.stage = terminal_text(&label);
                self.detail.clear();
                self.started = Instant::now();
                if self.stage.starts_with("Fetching ") {
                    self.transfer = None;
                }
            }
            Event::Activity(line) => self.detail = terminal_text(&line),
            Event::Transfer { file, bytes, rate } => {
                self.transfer = Some((terminal_text(&file), bytes, rate))
            }
        }
    }
}
struct View {
    install: Option<InstallInfo>,
    distro: Distro,
    title: String,
    activity: String,
    journal: Journal,
    path: PathBuf,
    error: Option<String>,
    kernel: String,
    memory: String,
    packages: Vec<String>,
    offset: usize,
    help: bool,
    history: bool,
    refreshed: Instant,
}
impl View {
    fn new(distro: &Distro, title: &str, activity: &str, preview: bool) -> Self {
        let path = if *distro == Distro::Fedora {
            ["/var/log/dnf5.log", "/var/log/dnf.log"]
                .into_iter()
                .find(|path| Path::new(path).exists())
                .unwrap_or("/var/log/dnf5.log")
                .into()
        } else {
            Command::new("/usr/bin/pacman-conf")
                .arg("LogFile")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| "/var/log/pacman.log".into())
        };
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
        let packages = if preview {
            Command::new("/usr/bin/pacman")
                .arg("-Qu")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(terminal_text)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let mut view = Self {
            distro: distro.clone(),
            install: (*distro == Distro::Fedora
                || matches!(title, "Install Pipeline" | "Build Pipeline"))
            .then(|| InstallInfo::new(activity)),
            title: title.into(),
            activity: activity.into(),
            journal: Journal::default(),
            path,
            error: None,
            kernel,
            memory: String::new(),
            packages,
            offset: 0,
            help: false,
            history: false,
            refreshed: Instant::now(),
        };
        view.refresh();
        view
    }
    fn refresh(&mut self) {
        self.refreshed = Instant::now();
        self.error = self
            .journal
            .refresh(&self.path)
            .err()
            .map(|e| e.to_string());
        if let Ok(info) = std::fs::read_to_string("/proc/meminfo") {
            let kib = |name: &str| {
                info.lines()
                    .find_map(|l| l.strip_prefix(name))?
                    .split_whitespace()
                    .next()?
                    .parse::<u64>()
                    .ok()
            };
            if let (Some(total), Some(free)) = (kib("MemTotal:"), kib("MemAvailable:")) {
                self.memory = format!(
                    "{:.1} / {:.1} GiB",
                    total.saturating_sub(free) as f64 / 1048576.,
                    total as f64 / 1048576.
                );
            }
        }
    }
    fn draw(
        &mut self,
        f: &mut Frame<'_>,
        cmd: Option<&str>,
        native: Option<&NativeTerminal>,
    ) -> Rect {
        let aqua = tone("accent", (127, 210, 203), Color::Cyan);
        let rose = tone("magenta", (209, 150, 166), Color::Magenta);
        let lime = tone("success", (186, 226, 140), Color::Green);
        let gold = tone("warning", (241, 210, 127), Color::Yellow);
        let blue = tone("info", (137, 193, 230), Color::Blue);
        let muted = Style::default().dim();
        let panel = |title: &str, style: Style| {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(style)
                .title(Line::styled(format!(" {title} "), style.bold()))
                .padding(Padding::horizontal(1))
        };
        let area = f.area().inner(ratatui::layout::Margin::new(1, 0));
        let [brand, crumb, rule, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        f.render_widget(
            Line::from(vec![
                Span::styled("Archon", aqua.bold()),
                Span::styled(concat!("  v", env!("CARGO_PKG_VERSION")), muted),
            ])
            .centered(),
            brand,
        );
        f.render_widget(
            Line::from(vec![
                Span::styled("Transactions", blue),
                Span::raw(format!("  ›  {}", self.title)),
            ])
            .centered(),
            crumb,
        );
        f.render_widget(
            Line::styled("─".repeat(usize::from(rule.width)), muted),
            rule,
        );
        let wide = body.width >= 80 && body.height >= 13;
        let [side, main] = if wide {
            Layout::horizontal([Constraint::Percentage(34), Constraint::Min(0)])
                .spacing(1)
                .areas(body)
        } else {
            [Rect::default(), body]
        };
        if wide {
            let [env, journal] =
                Layout::vertical([Constraint::Length(7), Constraint::Min(0)]).areas(side);
            let env_lines = vec![
                Line::styled(self.distro.to_string(), aqua.bold()),
                Line::raw(format!("Kernel  {}", self.kernel.trim())),
                Line::default(),
                Line::raw(format!("Memory  {}", self.memory)),
                Line::styled(
                    if self.distro.is_arch() {
                        "Backend  pacman"
                    } else {
                        "Backend  dnf"
                    },
                    muted,
                ),
            ];
            f.render_widget(
                Paragraph::new(env_lines).block(panel("Environment", aqua)),
                env,
            );
            f.render_widget(
                Paragraph::new(self.journal_lines(journal.height.saturating_sub(2), 0, rose))
                    .block(panel("Transaction Journal", rose)),
                journal,
            );
        }
        let main = if let Some(info) = &self.install
            && !self.help
            && !self.history
            && main.height >= 10
        {
            let expanded = main.height >= 17;
            let [card, output] = Layout::vertical([
                Constraint::Length(if expanded { 8 } else { 5 }),
                Constraint::Min(0),
            ])
            .areas(main);
            let mut lines = vec![Line::from(vec![
                Span::styled(&info.name, lime.bold()),
                Span::raw(format!("  {}  ", info.version)),
                Span::styled(&info.source, aqua.bold()),
            ])];
            if expanded {
                lines.push(Line::styled(&info.description, muted));
                lines.push(Line::from(vec![
                    Span::styled("Plan     ", muted),
                    Span::raw(&info.plan),
                ]));
            }
            let elapsed = info.started.elapsed().as_secs();
            lines.push(Line::from(vec![
                Span::styled("Stage    ", muted),
                Span::styled(&info.stage, gold.bold()),
                Span::styled(format!("   {:02}:{:02}", elapsed / 60, elapsed % 60), muted),
            ]));
            let fetching = info.stage.starts_with("Fetching ");
            let native_rate = native.and_then(|term| {
                term.parser
                    .screen()
                    .rows(0, term.parser.screen().size().1)
                    .filter_map(|row| transfer_rate(&row, &self.distro))
                    .last()
            });
            let transfer = if let Some(rate) = native_rate {
                rate
            } else if let Some((file, bytes, rate)) = &info.transfer {
                if fetching {
                    format!(
                        "{}/s  ·  {} written  ·  {file}",
                        crate::ui::bytes(*rate),
                        crate::ui::bytes(*bytes)
                    )
                } else {
                    format!("{} source data written", crate::ui::bytes(*bytes))
                }
            } else if fetching {
                "Waiting for source data".into()
            } else {
                "No active download".into()
            };
            lines.push(Line::from(vec![
                Span::styled("Transfer ", muted),
                Span::styled(transfer, blue),
            ]));
            if expanded {
                lines.push(Line::styled(&info.detail, aqua));
            }
            f.render_widget(
                Paragraph::new(lines).block(panel("Package Details", aqua)),
                card,
            );
            output
        } else {
            main
        };
        let block = panel(
            if self.help {
                "Help"
            } else if self.history {
                "Transaction Journal"
            } else if self.install.is_some() {
                "Transaction Output"
            } else if native.is_some() {
                &self.activity
            } else if cmd.is_some() {
                "Upgrade Preview"
            } else {
                "Package Activity"
            },
            lime,
        );
        let inner = block.inner(main);
        f.render_widget(block, main);
        let height = usize::from(inner.height);
        if self.help {
            f.render_widget(Paragraph::new("F1   Close help\nF5   Show the transaction journal\n↑ ↓  Scroll the package preview or journal\n\nY starts the upgrade from its preview. During execution, type directly into the native command pane. Ctrl+C sends an interrupt to the native command.").wrap(Wrap{trim:true}),inner);
        } else if self.history {
            f.render_widget(
                Paragraph::new(self.journal_lines(inner.height, self.offset, rose)),
                inner,
            );
        } else if let Some(term) = native {
            let scr = term.parser.screen();
            let lines = scr
                .rows(0, inner.width)
                .map(|row| {
                    let style = if row.contains('%') {
                        blue
                    } else if row.starts_with("::") {
                        aqua.bold()
                    } else if row.contains("[Y/n]") || row.contains("password") {
                        gold
                    } else {
                        Style::default()
                    };
                    let mut display = row;
                    if display.contains('%')
                        && let Some(start) = display.rfind('[')
                        && let Some(end) = display[start..].find(']')
                    {
                        let bar = &display[start + 1..start + end];
                        if bar.contains('#') && bar.bytes().all(|b| matches!(b, b'#' | b'-' | b' '))
                        {
                            let filled = bar.replace('#', "━").replace('-', "─");
                            display.replace_range(start + 1..start + end, &filled);
                        }
                    }
                    Line::styled(display, style)
                })
                .collect::<Vec<_>>();
            f.render_widget(Paragraph::new(lines), inner);
            let (r, c) = scr.cursor_position();
            if !scr.hide_cursor() && c < inner.width && r < inner.height {
                f.set_cursor_position((inner.x + c, inner.y + r));
            }
        } else {
            let recent = self.packages.is_empty() || cmd.is_none();
            let mut lines = vec![Line::styled(
                if recent {
                    "Recent package changes".into()
                } else {
                    format!(
                        "{} available upgrades · cached repositories",
                        self.packages.len()
                    )
                },
                lime.bold(),
            )];
            if let Some(c) = cmd {
                lines.push(Line::styled(format!("Review and run  {c}"), muted));
            }
            lines.push(Line::styled("─".repeat(usize::from(inner.width)), muted));
            let count = height.saturating_sub(lines.len());
            if recent {
                let changes = self
                    .journal
                    .entries
                    .iter()
                    .rev()
                    .filter_map(|e| {
                        let (_, s) = e.split_once("] [ALPM] ")?;
                        let (action, rest) = s.split_once(' ')?;
                        matches!(
                            action,
                            "upgraded" | "installed" | "removed" | "reinstalled" | "downgraded"
                        )
                        .then_some((action, rest))
                    })
                    .collect::<Vec<_>>();
                self.offset = self.offset.min(changes.len().saturating_sub(count));
                for &(action, pkg) in changes.iter().skip(self.offset).take(count) {
                    lines.push(Line::from(vec![
                        Span::styled("✓ ", lime),
                        Span::styled(format!("{action:<11}"), aqua),
                        Span::raw(pkg),
                    ]));
                }
                if changes.is_empty() {
                    lines.push(Line::styled("No recent package changes in the log", muted));
                }
            } else {
                self.offset = self.offset.min(self.packages.len().saturating_sub(count));
                for p in self.packages.iter().skip(self.offset).take(count) {
                    lines.push(Line::from(vec![
                        Span::styled("↑ ", blue),
                        Span::raw(p.as_str()),
                    ]));
                }
            }
            f.render_widget(Paragraph::new(lines), inner);
        }
        let mut keys = vec![("F1", "Help"), ("F5", "Journal")];
        if native.is_some() {
            keys.extend([("PgUp/Dn", "Output"), ("Ctrl+C", "Interrupt")]);
        } else if cmd.is_some() {
            keys.extend([("Y", "Upgrade"), ("N", "Cancel")]);
        } else {
            keys.push(("Q", "Close"));
        }
        let spans = keys
            .iter()
            .flat_map(|(k, a)| {
                [
                    Span::styled(format!(" {k} "), gold.bold()),
                    Span::styled(format!(" {a} "), aqua.reversed()),
                    Span::raw("  "),
                ]
            })
            .collect::<Vec<_>>();
        f.render_widget(Line::from(spans).centered(), footer);
        if let Some(term) = native
            && term.private_input()
        {
            let area = f.area();
            let width = area.width.min(60);
            let height = area.height.min(9);
            let popup = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            let screen = term.parser.screen();
            let (row, _) = screen.cursor_position();
            let prompt = screen
                .rows(0, screen.size().1)
                .nth(usize::from(row))
                .unwrap_or_default();
            let prompt = if prompt.trim().is_empty() {
                "Enter password"
            } else {
                prompt.trim()
            };
            let border = tone("accent", (126, 156, 166), Color::Cyan);
            let primary = tone("fg", (222, 232, 235), Color::Reset);
            let surface = if crate::color::allows_color()
                && std::env::var("COLORTERM")
                    .is_ok_and(|v| matches!(v.as_str(), "truecolor" | "24bit"))
            {
                let (r, g, b) = crate::color::dmon("surface").unwrap_or((23, 31, 37));
                Style::default().bg(Color::Rgb(r, g, b))
            } else {
                Style::default()
            };
            let block = panel("Private terminal input", border).style(surface);
            let content = block.inner(popup);
            f.render_widget(ratatui::widgets::Clear, popup);
            f.render_widget(block, popup);
            if !content.is_empty() {
                f.render_widget(
                    Line::styled(terminal_text(prompt), primary.bold()),
                    Rect::new(content.x, content.y, content.width, 1),
                );
                let field_offset = if content.height >= 5 { 2 } else { 1 };
                if content.height > field_offset {
                    let field = Rect::new(content.x, content.y + field_offset, content.width, 1);
                    let shown = term
                        .mask_len()
                        .min(usize::from(field.width.saturating_sub(1)));
                    let mask = format!(
                        "{:<width$}",
                        "*".repeat(shown),
                        width = usize::from(field.width)
                    );
                    f.render_widget(
                        Line::styled(mask, surface.patch(primary).underlined()),
                        field,
                    );
                    f.set_cursor_position((field.x + shown as u16, field.y));
                }
                if content.height > field_offset + 1 {
                    f.render_widget(
                        Line::from(vec![
                            Span::styled("Enter", border.bold()),
                            Span::styled(" Submit   ", muted),
                            Span::styled("Ctrl+C", border.bold()),
                            Span::styled(" Cancel", muted),
                        ]),
                        Rect::new(content.x, content.bottom() - 1, content.width, 1),
                    );
                }
            }
        }
        inner
    }
    fn journal_lines(&self, h: u16, offset: usize, accent: Style) -> Vec<Line<'_>> {
        if let Some(e) = &self.error {
            return vec![Line::raw(e.as_str())];
        }
        self.journal
            .entries
            .iter()
            .rev()
            .skip(offset)
            .take(usize::from(h))
            .map(|e| {
                let (stamp, msg) = if self.distro == Distro::Fedora {
                    e.split_once(' ').unwrap_or(("", e))
                } else {
                    e.split_once("] ").unwrap_or(("", e))
                };
                let time = stamp
                    .split_once('T')
                    .and_then(|(_, time)| time.get(..8))
                    .unwrap_or("");
                Line::from(vec![
                    Span::styled(format!("{time}  "), accent),
                    Span::raw(msg.strip_prefix("[ALPM] ").unwrap_or(msg)),
                ])
            })
            .collect()
    }
    fn toggle(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::F(1) => {
                self.help = !self.help;
                self.history = false;
            }
            KeyCode::F(5) => {
                self.history = !self.history;
                self.help = false;
                self.offset = 0;
            }
            _ => return false,
        }
        true
    }
}
pub fn dashboard(command: Option<&str>) -> Result<bool> {
    check_terminal("archon upgrade --dry-run")?;
    let mut view = View::new(
        &Distro::Arch,
        "Upgrade Pipeline",
        "Upgrading & Installing Packages",
        true,
    );
    let mut screen = Screen::open()?;
    loop {
        if view.refreshed.elapsed() >= Duration::from_secs(1) {
            view.refresh();
        }
        screen.0.draw(|f| {
            view.draw(f, command, None);
        })?;
        if event::poll(Duration::from_millis(750))?
            && let Event::Key(key) = event::read()?
            && pressed(key)
        {
            if view.toggle(key.code) {
                continue;
            }
            if quit(key) || key.code == KeyCode::Char('n') {
                return Ok(false);
            }
            match key.code {
                KeyCode::Char('y' | 'Y') if command.is_some() && !view.help && !view.history => {
                    return Ok(true);
                }
                KeyCode::Up if view.history => {
                    view.offset = view
                        .offset
                        .saturating_add(1)
                        .min(view.journal.entries.len().saturating_sub(1))
                }
                KeyCode::Down if view.history => view.offset = view.offset.saturating_sub(1),
                KeyCode::Down => view.offset = view.offset.saturating_add(1),
                KeyCode::Up => view.offset = view.offset.saturating_sub(1),
                KeyCode::End => view.offset = 0,
                _ => {}
            }
        }
    }
}
pub fn run_pipeline(
    command: &mut Command,
    distro: &Distro,
    title: &str,
    activity: &str,
) -> Result<std::process::ExitStatus> {
    let mut view = View::new(distro, title, activity, false);
    if *distro == Distro::Fedora
        && let Some(info) = &mut view.install
    {
        info.source = "DNF".into();
        info.stage = "Native package transaction".into();
    }
    let mut screen = Screen::open()?;
    let mut inner = Rect::default();
    screen.0.draw(|f| {
        inner = view.draw(f, None, None);
    })?;
    let telemetry = if view.install.is_some() {
        Some(crate::telemetry::Receiver::attach(command)?)
    } else {
        None
    };
    let mut term = NativeTerminal::start(command, inner.height.max(1), inner.width.max(1))?;
    loop {
        term.drain()?;
        if !term.private_input() {
            term.clear_mask();
        }
        if let (Some(receiver), Some(info)) = (&telemetry, &mut view.install) {
            receiver.drain(|event| info.update(event));
        }
        let status = term.child.try_wait()?;
        if status.is_some() {
            term.drain()?;
        }
        if view.refreshed.elapsed() >= Duration::from_secs(1) {
            view.refresh();
        }
        screen.0.draw(|f| {
            inner = view.draw(f, None, Some(&term));
        })?;
        term.resize(inner.height.max(1), inner.width.max(1))?;
        if let Some(status) = status {
            drop(screen);
            for line in term
                .parser
                .screen()
                .contents()
                .lines()
                .rev()
                .take(4)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                println!("{}", terminal_text(line));
            }
            return Ok(status);
        }
        if event::poll(Duration::from_millis(80))?
            && let Event::Key(key) = event::read()?
            && pressed(key)
        {
            let private = term.private_input();
            let interrupt = matches!(key.code, KeyCode::Char('c' | 'C'))
                && key.modifiers.contains(KeyModifiers::CONTROL);
            // Native interrupt remains available even while reviewing help or the journal.
            if private || interrupt {
                term.parser.set_scrollback(0);
                if private {
                    term.private_key(key)?;
                } else {
                    term.input(key)?;
                }
                continue;
            }
            if view.toggle(key.code) || view.help || view.history {
                continue;
            }
            let offset = term.parser.screen().scrollback();
            let page = usize::from(inner.height.saturating_sub(1).max(1));
            match key.code {
                KeyCode::PageUp => term.parser.set_scrollback(offset.saturating_add(page)),
                KeyCode::PageDown => term.parser.set_scrollback(offset.saturating_sub(page)),
                _ => {
                    term.parser.set_scrollback(0);
                    term.input(key)?;
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dnf_transfer_uses_archive_name_instead_of_progress_counter() {
        for row in [
            "[1/3] curl-8.1-1.fc42.x86_64.rpm | 120 KiB/s | 240 KiB | 00m02s",
            "(1/3): curl-8.1-1.fc42.x86_64.rpm   120 KiB/s | 240 KiB     00:02",
        ] {
            assert_eq!(
                transfer_rate(row, &Distro::Fedora).as_deref(),
                Some("120 KiB/s  ·  curl-8.1-1.fc42.x86_64.rpm")
            );
        }
        assert_eq!(transfer_rate("Is this ok [y/N]:", &Distro::Fedora), None);
    }

    #[test]
    fn journal_handles_partial_entries_and_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pacman.log");
        let mut journal = Journal::default();
        std::fs::write(&path, b"first\npartial").unwrap();
        journal.refresh(&path).unwrap();
        assert_eq!(journal.entries, ["first"]);
        std::fs::write(&path, b"first\npartial done\n").unwrap();
        journal.refresh(&path).unwrap();
        assert_eq!(journal.entries, ["first", "partial done"]);
        std::fs::rename(&path, dir.path().join("rotated")).unwrap();
        std::fs::write(&path, b"new log\n").unwrap();
        journal.refresh(&path).unwrap();
        assert_eq!(journal.entries, ["new log"]);
    }
}
