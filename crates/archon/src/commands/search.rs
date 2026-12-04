//! `archon search <term>` — substring match against package names in the
//! official repos and the AUR, so a name you're not sure of the exact
//! spelling for (`cuttlefish` when the real package is
//! `cuttlefish-base-git`) is actually discoverable instead of just failing.
//!
//! Off Arch, there's no locally parsed package database to search
//! structurally (`archon_repo::OfficialRepos::search` is pacman-sync-db-
//! specific), so this just runs the native tool's own search and prints
//! its output as-is.

use std::io::IsTerminal;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use archon_aur::AurClient;
use archon_distro::Distro;

use super::install;
use crate::color;
use crate::spinner::Spinner;

/// Shown by default; ranking (see `crate::search::rank`) means these are
/// the popular/relevant hits, so the long tail below them is noise for the
/// common "what's this package actually called" question — `--all` prints
/// everything for the times it isn't.
const DEFAULT_LIMIT: usize = 15;

pub fn run(term: &str, all: bool, select: bool) -> Result<()> {
    let distro = Distro::detect();
    if !distro.is_arch() {
        ensure!(!term.trim().is_empty(), "Enter a package search term");
        ensure!(
            !select,
            "Interactive selection is available on Arch; run `archon search` without --select on this distro"
        );
        return run_foreign_distro(&distro, term);
    }
    if select {
        crate::tui::check_terminal("archon search <term>")?;
    }

    let interactive = crate::tui::check_terminal("archon search <term>").is_ok();
    ensure!(
        interactive || !term.trim().is_empty(),
        "Enter a search term when using plain output"
    );
    let term_display = crate::ui::terminal_text(term);
    let spinner = Spinner::start(format!("Searching for {term_display}"));
    let sync_dir = install::sync_dir();
    let official = match install::load_official_repos(true)
        .with_context(|| format!("failed to load official repo databases from {sync_dir}"))
    {
        Ok(v) => v,
        Err(e) => {
            spinner.fail("search failed");
            return Err(e);
        }
    };
    let aur = AurClient::new(install::aur_url())?;

    if interactive {
        spinner.clear();
        if let Some((name, install_now)) = crate::tui::select_package(term, all, move |query| {
            crate::search::discover(&official, &aur, query)
        })? {
            if install_now {
                let status = std::process::Command::new(std::env::current_exe()?)
                    .args(["install", "--", &name])
                    .status()?;
                ensure!(status.success(), "Installation exited with {status}");
            } else {
                return install::run(&[name], install::Mode::Preview, false, false, false);
            }
        }
        return Ok(());
    }
    let hits = crate::search::find(&official, &aur, term);
    if hits.is_empty() {
        spinner.fail(format!("no matches for {term_display}"));
        return Ok(());
    }
    let shown = if all {
        hits.len()
    } else {
        hits.len().min(DEFAULT_LIMIT)
    };
    let terminal = std::io::stdout().is_terminal();
    if terminal {
        spinner.clear();
        println!(
            "{} {} · {} results",
            color::bold("Search"),
            color::cyan(&term_display),
            hits.len()
        );
    } else {
        spinner.success(format!("{} match(es)", hits.len()));
    }
    display_results(&term_display, &hits[..shown], hits.len(), terminal);
    Ok(())
}

fn display_results(term: &str, hits: &[crate::search::Hit], total: usize, terminal: bool) {
    println!();
    for hit in hits {
        let tag = match hit.source {
            "official" => color::green("official"),
            _ => color::yellow("aur"),
        };
        print!(
            "  {} {} {}",
            tag,
            color::bold(&crate::ui::terminal_text(&hit.name)),
            color::dim(&crate::ui::terminal_text(&hit.version))
        );
        if hit.votes > 0 {
            print!(" {}", color::dim(&format!("({} votes)", hit.votes)));
        }
        if let Some(desc) = &hit.description {
            let prefix = if terminal { "\n    " } else { " — " };
            print!("{prefix}{}", crate::ui::terminal_text(desc));
        }
        println!();
    }
    if hits.len() < total {
        println!(
            "\n{}",
            color::dim(&format!(
                "…and {} more (sorted by popularity — run `archon search {term} --all` to see everything)",
                total - hits.len()
            ))
        );
    }
}

fn run_foreign_distro(distro: &Distro, term: &str) -> Result<()> {
    let Some(backend) = distro.backend() else {
        bail!(
            "no supported package manager detected for {distro}. archon currently supports \
             Arch (pacman), Debian/Ubuntu (apt), Fedora/RHEL (dnf), openSUSE (zypper), Alpine (apk), NixOS (nix-env), Void (xbps), and Gentoo (emerge)."
        );
    };
    let argv = backend.search_argv(term);
    println!(
        "{}",
        color::dim(&format!(
            "Detected {distro} — delegating to {}",
            backend.name()
        ))
    );
    println!("{}\n", color::dim(&argv.join(" ")));
    let status = Command::new(&argv[0])
        .args(&argv[1..])
        .status()
        .with_context(|| {
            format!(
                "failed to execute {} (is it installed and in PATH?)",
                backend.name()
            )
        })?;
    if !status.success() {
        bail!("{} exited with {status}", backend.name());
    }
    Ok(())
}
