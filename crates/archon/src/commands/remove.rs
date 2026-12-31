//! `archon remove <packages>` — uninstall packages.
//!
//! archon does no dependency-removal computation of its own: `pacman -Rs`
//! already does exactly that (removing the named packages plus any
//! dependency that's no longer required by anything else), correctly and
//! safely, and reimplementing it would be exactly the kind of "our
//! value-add is the resolver and the security monitor, not reinventing
//! pacman" scope creep the project deliberately avoids. archon's part is
//! just the pre-flight check (are these actually installed? by which
//! version?) and the same plan/confirm UX `install` uses, so removing
//! feels consistent with installing rather than bolted on.

use anyhow::{Context, Result, bail};
use archon_distro::Distro;

use crate::commands::install;
use crate::spinner::Spinner;
use crate::{color, ui};

/// Non-Arch path: no local package database archon knows how to read (the
/// pre-flight "is this actually installed, at what version" check below is
/// pacman-specific), so this delegates straight to the native tool and
/// lets it say so if a name isn't installed — same reasoning as
/// `install::run_foreign_distro`.
fn run_foreign_distro(
    distro: &Distro,
    packages: &[String],
    dry_run: bool,
    yes: bool,
) -> Result<()> {
    let Some(backend) = distro.backend() else {
        bail!(
            "no supported package manager detected for {distro}. archon currently supports \
             Arch (pacman), Debian/Ubuntu (apt), Fedora/RHEL (dnf), openSUSE (zypper), Alpine (apk), NixOS (nix-env), Void (xbps), and Gentoo (emerge)."
        );
    };
    super::native::ensure_mutable_host(distro)?;
    let argv = backend.remove_argv(packages, yes);
    println!(
        "{}",
        color::dim(&format!(
            "Detected {distro} — delegating to {}",
            backend.name()
        ))
    );
    install::run_native_tool(
        distro,
        backend.as_ref(),
        &argv,
        dry_run,
        "Remove Pipeline",
        packages,
    )
}

pub fn run(packages: &[String], dry_run: bool, yes: bool) -> Result<()> {
    let mut bundles = Vec::new();
    let mut remaining = Vec::new();
    for pkg in packages {
        if let Some(short) = crate::store::bundle_short_id(pkg) {
            if !bundles.contains(&short) {
                bundles.push(short);
            }
        } else {
            remaining.push(pkg.clone());
        }
    }
    if !bundles.is_empty() {
        let mut missing = Vec::new();
        let mut infos = Vec::new();
        for short in &bundles {
            if !crate::store::is_bundle_installed(short) {
                missing.push(format!("dmon-{short}"));
            } else if let Some(info) = crate::store::bundle_summary(short) {
                infos.push(info);
            }
        }
        if !missing.is_empty() {
            bail!("not installed, nothing to remove: {}", missing.join(", "));
        }
        println!("{} {}", color::cyan("╭─"), color::bold("Remove plan"));
        println!("{}  {} Dmon app(s)", color::cyan("│"), infos.len());
        println!("{}", color::cyan("│"));
        let width = infos.iter().map(|i| i.name.len()).max().unwrap_or(0);
        for info in &infos {
            println!(
                "{}    {:<width$}  {}",
                color::cyan("│"),
                info.name,
                color::dim(&info.version),
                width = width
            );
        }
        println!(
            "{}  {}",
            color::cyan("│"),
            color::yellow("Removes installed binary, desktop entry, and icons (keeps user data).")
        );
        println!("{}", color::cyan("╰─"));
        if !dry_run {
            if !yes && !ui::confirm("\nProceed with removal?")? {
                println!("aborted — nothing was changed.");
                return Ok(());
            }
            for info in &infos {
                crate::store::uninstall_bundle(&info.short_id)?;
                println!("{} {} {}", color::green("✓"), color::bold(&info.name), color::dim("removed"));
            }
        }
        if remaining.is_empty() {
            return Ok(());
        }
    }
    let packages = &remaining;
    install::validate_package_names(packages)?;
    let distro = Distro::detect();
    if !distro.is_arch() {
        return run_foreign_distro(&distro, packages, dry_run, yes);
    }

    let spinner = Spinner::start(format!("Checking {}", packages.join(", ")));
    let local_dir = install::local_dir();
    let local_db = match install::load_local_metadata()
        .with_context(|| format!("failed to read the local package database at {local_dir}"))
    {
        Ok(v) => v,
        Err(e) => {
            spinner.fail("check failed");
            return Err(e);
        }
    };

    let mut missing = Vec::new();
    let mut found = Vec::new();
    for name in packages {
        match local_db.version_of(name) {
            Some(version) => found.push((name.clone(), version.to_string())),
            None => missing.push(name.clone()),
        }
    }
    if !missing.is_empty() {
        spinner.fail("not installed");
        bail!(
            "not installed, nothing to remove: {}\n(pacman -R would refuse this exact set too — \
             it's all-or-nothing, same as archon here)",
            missing.join(", ")
        );
    }
    spinner.success(format!(
        "{} package(s) installed, ready to remove",
        found.len()
    ));

    println!("{} {}", color::cyan("╭─"), color::bold("Remove plan"));
    println!("{}  {} package(s)", color::cyan("│"), found.len());
    println!("{}", color::cyan("│"));
    let name_width = found.iter().map(|(n, _)| n.len()).max().unwrap_or(0);
    for (name, version) in &found {
        println!(
            "{}    {:<name_width$}  {}",
            color::cyan("│"),
            name,
            color::dim(version),
            name_width = name_width
        );
    }
    println!(
        "{}  {}",
        color::cyan("│"),
        color::yellow("! pacman -Rs may also remove dependencies that become unused.")
    );
    println!("{}", color::cyan("╰─"));

    if dry_run {
        return Ok(());
    }
    if !yes && !ui::confirm("\nProceed with removal?")? {
        println!("aborted — nothing was changed.");
        return Ok(());
    }

    let names: Vec<&str> = found.iter().map(|(n, _)| n.as_str()).collect();
    println!("{}", color::dim(&format!("pacman -Rs {}", names.join(" "))));
    let status = crate::elevate::pacman()
        .arg("-Rs")
        .args(&names)
        .status()
        .context("failed to execute pacman (is it installed and in PATH?)")?;
    if !status.success() {
        bail!("pacman exited with {status}");
    }
    Ok(())
}
