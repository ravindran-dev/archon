//! Terminal presentation for install plans, confirmation prompts, and
//! build reports. Colors are applied here, not in the library crates
//! (`archon-resolver`, `archon-monitor`) — they shouldn't force ANSI codes
//! on every consumer, only the CLI cares about presentation.

use std::collections::{BTreeMap, HashSet};
use std::io::{IsTerminal, Write};

use anyhow::Result;
use archon_distro::transaction::ChangeAction;
use archon_monitor::BuildReport;
use archon_repo::LocalDb;
use archon_resolver::{InstallPlan, PlannedPackage};

use crate::color;
use crate::transaction_state::Status;

pub fn bytes(size: u64) -> String {
    let mut amount = size as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if amount < 1024.0 || unit == "EiB" {
            return if unit == "B" {
                format!("{size} B")
            } else {
                format!("{amount:.1} {unit}")
            };
        }
        amount /= 1024.0;
    }
    unreachable!("EiB covers every u64 byte count")
}

pub fn action_label(action: ChangeAction) -> &'static str {
    match action {
        ChangeAction::Install => "Install",
        ChangeAction::Remove => "Remove",
        ChangeAction::Upgrade => "Upgrade",
        ChangeAction::Downgrade => "Downgrade",
        ChangeAction::Reinstall => "Reinstall",
        ChangeAction::Replaced => "Replaced",
        ChangeAction::ReasonChange => "Reason change",
    }
}

pub fn status_label(status: Status) -> &'static str {
    match status {
        Status::Planned => "Plan saved",
        Status::Resolving => "Revalidating plan",
        Status::AwaitingConfirmation => "Awaiting confirmation",
        Status::Downloading => "Downloading archives",
        Status::Verifying => "Verifying archives",
        Status::Committing => "Applying package changes",
        Status::Completed => "Completed",
        Status::Cancelled => "Cancelled",
        Status::Failed => "Failed",
        Status::Uncertain => "Needs recovery",
    }
}

/// Each new durable phase confirms the preceding stage finished.
pub fn completed_phases(status: Status) -> Option<u64> {
    match status {
        Status::Planned
        | Status::Resolving
        | Status::AwaitingConfirmation
        | Status::Downloading => Some(0),
        Status::Verifying => Some(1),
        Status::Committing => Some(2),
        Status::Completed => Some(3),
        Status::Cancelled | Status::Failed | Status::Uncertain => None,
    }
}

pub fn help_styles() -> clap::builder::Styles {
    use clap::builder::styling::{AnsiColor, Effects};
    clap::builder::Styles::styled()
        .header(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .usage(AnsiColor::Cyan.on_default() | Effects::BOLD)
        .literal(AnsiColor::Cyan.on_default())
        .placeholder(AnsiColor::Yellow.on_default())
}

/// Keep repository metadata and native diagnostics from emitting terminal commands.
pub fn terminal_text(text: &str) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' | '\r' | '\t' => ' ',
            ch if ch.is_control()
                || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') =>
            {
                '�'
            }
            ch => ch,
        })
        .collect()
}

pub fn print_error(error: &anyhow::Error) {
    if !std::io::stderr().is_terminal() {
        eprintln!("Error: {error:#}");
        return;
    }
    let label = if color::allows_color() {
        "\x1b[1;31mError\x1b[0m"
    } else {
        "Error"
    };
    for (index, cause) in error.chain().enumerate() {
        for (line_index, line) in cause.to_string().lines().enumerate() {
            let prefix = if index == 0 && line_index == 0 {
                label
            } else {
                "  "
            };
            eprintln!("{prefix}  {}", terminal_text(line));
        }
    }
}

/// Above this many official packages, per-package detail (version,
/// required-by) stops being "relevant detail" and starts being a wall of
/// text — a `firefox`-sized 260-package tree would otherwise print
/// hundreds of `required by: glibc, systemd, ...` lines. Below it (the
/// common case — most installs are a handful of packages), full detail is
/// exactly what's worth showing.
const DETAIL_THRESHOLD: usize = 12;

/// Above this many, even a bare wrapped name list is too much to scan —
/// collapse to a count and a sample instead.
const SAMPLE_THRESHOLD: usize = 60;
const SAMPLE_SIZE: usize = 16;

/// AUR packages always get a full line each (name, version, and why —
/// that's the part worth reading closely before a build runs unsandboxed
/// code) regardless of tree size, since there are rarely more than one or
/// two of them and they're the security-relevant part of the plan.
///
/// `local` (pacman's install database, best-effort — `None` if it
/// couldn't be read) filters out anything already installed at a
/// satisfying version, the same bar `pacman -S --needed` itself uses.
/// Without this, a library-heavy package's plan shows its full
/// theoretical dependency closure regardless of what's actually on the
/// system — for something like `okular` that's 424 entries when the real
/// answer might be "4 new, 420 already installed".
pub fn print_plan(plan: &InstallPlan, local: Option<&LocalDb>) {
    let total = plan.package_count();
    println!("{} {}", color::cyan("╭─"), color::bold("Install plan"));
    println!(
        "{}  {} package{} · {} official · {} AUR",
        color::cyan("│"),
        total,
        if total == 1 { "" } else { "s" },
        plan.official.len(),
        plan.aur.len()
    );
    println!("{}", color::cyan("│"));

    let is_satisfied =
        |p: &&PlannedPackage| local.is_some_and(|db| db.satisfies(&p.meta.name, &p.meta.version));

    if !plan.aur.is_empty() {
        let (already, new): (Vec<&PlannedPackage>, Vec<&PlannedPackage>) =
            plan.aur.iter().partition(is_satisfied);
        println!("{}  {}", color::cyan("│"), color::yellow("AUR"));
        for p in &new {
            let mut line = format!(
                "{}    {}  {}",
                color::cyan("│"),
                terminal_text(&p.meta.name),
                color::dim(&terminal_text(&p.meta.version.to_string()))
            );
            if !p.required_by.is_empty() {
                line.push_str(&color::dim(&format!(
                    "  (required by: {})",
                    terminal_text(&p.required_by.join(", "))
                )));
            }
            println!("{line}");
        }
        if !already.is_empty() {
            let names: Vec<&str> = already.iter().map(|p| p.meta.name.as_str()).collect();
            println!(
                "{}    {}",
                color::cyan("│"),
                color::dim(&format!(
                    "already installed: {}",
                    terminal_text(&names.join(", "))
                ))
            );
        }
        println!("{}", color::cyan("│"));
    }

    if !plan.official.is_empty() {
        let (already, new): (Vec<&PlannedPackage>, Vec<&PlannedPackage>) =
            plan.official.iter().partition(is_satisfied);
        if new.is_empty() {
            println!(
                "{}  {}",
                color::cyan("│"),
                color::green(&format!(
                    "✓ Official · all {} already up to date",
                    plan.official.len()
                )),
            );
        } else {
            let suffix = if already.is_empty() {
                String::new()
            } else {
                format!(", {} already current", already.len())
            };
            println!(
                "{}  {}",
                color::cyan("│"),
                color::cyan(&format!("Official · {} new{suffix}", new.len()))
            );
            if new.len() <= DETAIL_THRESHOLD {
                print_detailed(&new);
            } else if new.len() <= SAMPLE_THRESHOLD {
                let names: Vec<&str> = new.iter().map(|p| p.meta.name.as_str()).collect();
                print_wrapped(&names);
            } else {
                let names: Vec<&str> = new
                    .iter()
                    .take(SAMPLE_SIZE)
                    .map(|p| p.meta.name.as_str())
                    .collect();
                print_wrapped(&names);
                println!(
                    "{}    {}",
                    color::cyan("│"),
                    color::dim(&format!("… and {} more", new.len() - SAMPLE_SIZE))
                );
            }
        }
    }
    println!("{}", color::cyan("╰─"));
}

pub fn print_tree(plan: &InstallPlan, local: Option<&LocalDb>) {
    let packages: BTreeMap<_, _> = plan
        .official
        .iter()
        .chain(&plan.aur)
        .map(|package| (package.meta.name.as_str(), package))
        .collect();
    let mut children: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut roots = Vec::new();
    for (&name, package) in &packages {
        let mut parents = package
            .required_by
            .iter()
            .filter(|parent| packages.contains_key(parent.as_str()))
            .peekable();
        if parents.peek().is_none() {
            roots.push(name);
        }
        for parent in parents {
            children.entry(parent).or_default().push(name);
        }
    }

    println!(
        "{}  {} packages",
        color::bold("Dependency tree"),
        packages.len()
    );
    let mut expanded = HashSet::new();
    // Visit remaining nodes too, including components whose roots form a cycle.
    for root in roots.into_iter().chain(packages.keys().copied()) {
        if expanded.contains(root) {
            continue;
        }
        let mut pending = vec![(root, String::new(), None)];
        while let Some((name, indent, is_last)) = pending.pop() {
            let package = packages[name];
            let first_visit = expanded.insert(name);
            let branch = match is_last {
                Some(true) => "└─ ",
                Some(false) => "├─ ",
                None => "",
            };
            let source = if package.meta.is_aur() {
                color::yellow("AUR")
            } else {
                color::cyan("official")
            };
            let installed = local.is_some_and(|db| db.satisfies(name, &package.meta.version));
            print!(
                "{}{}  {}  {}",
                color::dim(&format!("{indent}{branch}")),
                color::bold(&terminal_text(name)),
                terminal_text(&package.meta.version.to_string()),
                source
            );
            if installed {
                print!("  {}", color::green("installed"));
            }
            if !first_visit {
                print!("  {}", color::dim("↳ shown above"));
            }
            println!();
            if first_visit && let Some(children) = children.get(name) {
                let mut indent = indent;
                if indent.len() < 32 {
                    indent.push_str(match is_last {
                        Some(true) => "   ",
                        Some(false) => "│  ",
                        None => "",
                    });
                }
                pending.extend(children.iter().enumerate().rev().map(|(index, &child)| {
                    (child, indent.clone(), Some(index + 1 == children.len()))
                }));
            }
        }
    }
}

/// One line per package — name, version, and (if it's a transitive
/// dependency, not a direct target) what pulled it in.
fn print_detailed(pkgs: &[&PlannedPackage]) {
    let name_width = pkgs.iter().map(|p| p.meta.name.len()).max().unwrap_or(0);
    for p in pkgs {
        let mut line = format!(
            "{}    {:<name_width$}  {}",
            color::cyan("│"),
            terminal_text(&p.meta.name),
            color::dim(&terminal_text(&p.meta.version.to_string())),
            name_width = name_width
        );
        if !p.required_by.is_empty() {
            line.push_str(&color::dim(&format!(
                "  (required by: {})",
                terminal_text(&p.required_by.join(", "))
            )));
        }
        println!("{line}");
    }
}

/// Word-wraps `names` (comma-separated) to a fixed width, indented and
/// dimmed — the plan's official-package list uses this to stay compact
/// regardless of how large the dependency tree is.
fn print_wrapped(names: &[&str]) {
    const INDENT: &str = "    ";
    let width = if std::io::stdout().is_terminal() {
        crossterm::terminal::size().map_or(92, |(cols, _)| {
            usize::from(cols.saturating_sub(2)).clamp(24, 92)
        })
    } else {
        92
    };
    let mut line = String::from(INDENT);
    for (i, name) in names.iter().enumerate() {
        let piece = if i + 1 == names.len() {
            terminal_text(name)
        } else {
            format!("{}, ", terminal_text(name))
        };
        if line.len() > INDENT.len() && line.len() + piece.len() > width {
            println!("{}{}", color::cyan("│"), color::dim(&line));
            line = String::from(INDENT);
        }
        line.push_str(&piece);
    }
    if line.len() > INDENT.len() {
        println!("{}{}", color::cyan("│"), color::dim(&line));
    }
}

/// Diff-style build report: a clean report prints green, a flagged one
/// prints its violations in red so they can't be scanned past by accident.
pub fn print_report(report: &BuildReport) {
    println!(
        "\n{}",
        color::bold(&format!("Build report for {}", report.package))
    );
    println!("  {} syscall event(s) observed", report.total_events);
    if report.lost_events > 0 {
        println!(
            "  {}",
            color::bold_red(&format!(
                "Monitoring incomplete · {} event(s) lost",
                report.lost_events
            ))
        );
    } else if report.total_events == 0 {
        println!(
            "  {}",
            color::bold_red("Monitoring incomplete · no events captured")
        );
    }
    if report.is_clean() {
        println!(
            "  {}",
            color::green("no policy violations — nothing flagged")
        );
        return;
    }
    if report.flagged.is_empty() {
        return;
    }
    println!(
        "  {}",
        color::bold_red(&format!("{} event(s) FLAGGED:", report.flagged.len()))
    );
    for flagged in &report.flagged {
        println!(
            "    {} pid={} comm={} — {}",
            color::red("[!]"),
            flagged.event.pid,
            terminal_text(flagged.event.comm_str()),
            color::red(&terminal_text(&flagged.reason.to_string()))
        );
    }
}

/// Interactive `[y/N]` prompt. Anything but an explicit y/yes is a no —
/// this runs on the user's daily-driver machine, so ambiguous input must
/// never be treated as consent.
pub fn confirm(prompt: &str) -> Result<bool> {
    print!("{} {} [y/N] ", color::cyan("◆"), color::bold(prompt.trim()));
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_lowercase().as_str(), "y" | "yes"))
}
