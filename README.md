<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/archon-horizontal-on-dark.svg">
  <img alt="Archon package manager" src="assets/archon-horizontal-on-light.svg" width="360">
</picture>

# archon

[![Crates.io](https://img.shields.io/crates/v/archon-cli.svg?logo=rust)](https://crates.io/crates/archon-cli)
[![Downloads](https://img.shields.io/crates/d/archon-cli.svg)](https://crates.io/crates/archon-cli)
[![docs.rs](https://img.shields.io/docsrs/archon-cli)](https://docs.rs/archon-cli)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Audit](https://img.shields.io/badge/audit-incomplete-yellow)](AUDIT.md)
[![Platform](https://img.shields.io/badge/platform-Linux-informational?logo=linux&logoColor=white)](#supported-distros)

**One package-management interface for Linux, with native distro adapters and sandboxed AUR builds on Arch.**

On Arch, archon resolves dependencies across the official repos and AUR,
builds AUR packages in a bubblewrap sandbox, and installs the resulting
archives through pacman. Optional eBPF monitoring is available with `--report`.
Other supported distro families delegate installation to their native package
manager. Version 0.2.1 is experimental; unresolved security findings and
verification limits are documented in [AUDIT.md](AUDIT.md).

## Features

- **Unified dependency resolution** (Arch): official repos + AUR in one
  graph, with `provides=()` virtual packages, version constraints,
  conflict detection, bounded backtracking, check dependencies, and
  dependency-first AUR builds grouped by PackageBase.
- **Sandboxed AUR builds**: two-stage `makepkg` under bubblewrap — network
  allowed only while fetching sources, fully unshared during the build.
- **eBPF build monitoring** (`--report`): policy checks for captured exec,
  file-open and connection events. Flagged and zero-event reports block
  installation. Live coverage and root-path safety remain unverified.
- **Smart search**: results ranked by AUR popularity (what users actually
  install), exact matches pinned first — plus automatic "did you mean"
  suggestions when an exact name isn't found.
- **Cross-distro**: detects the host via `/etc/os-release` and delegates
  to `apt`, `dnf`, `zypper`, `apk`, `nix-env`, `xbps`, or `emerge`.
- **Plans and confirmation**: inspect a request with `--dry-run` before
  installation. Cross-distro end-to-end behavior remains unverified.

## Installation

```sh
cargo install archon-cli
```

This installs a binary named `archon` into `~/.cargo/bin` (make sure it's
on your `PATH`). The package is `archon-cli` because the name `archon` was
taken on crates.io — the command you type is still `archon`.

To use `sudo archon ... --report` (root is required to load the eBPF
monitor), symlink the binary onto root's `secure_path`:

```sh
sudo ln -sf "$(which archon)" /usr/local/bin/archon
```

**Requirements**: Rust stable (that's all — the compiled eBPF monitor
ships embedded in the binary). On Arch, the sandbox additionally needs
`bubblewrap` (`sudo pacman -S bubblewrap`) and cgroups v2 (the default on
any current install). Other distros need nothing beyond their own package
manager.

**From source:**

```sh
git clone https://github.com/ravindran-dev/archon
cd archon
cargo install --path crates/archon --locked
```

To update Archon itself from the latest GitHub `main` branch:

```sh
archon self-update               # also available as: archon update
archon self-update --dry-run     # preview without fetching or changing files
```

This requires Cargo/Rust, shows Git fetch and compiler output, and updates both
`archon` and `archon-install-helper` in the running executable's installation
root (for example `~/.local` or `~/.cargo`). Use `--root ~/.local` to choose a
root explicitly, or `--yes` to skip confirmation. Run it as your normal user.
The update builds GitHub source, including changes not yet released on crates.io.
If you use the privileged AUR helper, run `archon setup-helper` afterward to
refresh its trusted copy. `archon upgrade` continues to upgrade system packages.

### The app store window

`archon-store` is Archon as an app store for the Dmon desktop: one place for the
official repositories and the AUR, with categories, search, updates, progress and
the build recipe before an AUR app is built. It needs GTK 3 (`gtk3`).

```sh
scripts/install-store.sh           # archon, its helper and the store, into ~/.local
archon-store                       # or: archon-store page updates
                                   #     archon-store app obs-studio
                                   #     archon-store search krita
```

- It takes its colours, font and motion setting from the active Dmon theme and
  changes with it. Archon's full-screen terminal views use the theme's colours too.
- Installed games open in the Dmon Gaming Hub, on their own page.
- pacman runs through polkit, so the desktop's own password window asks; the store
  never sees the password. AUR apps are built first, and it asks when the build is done.
- `archon self-update` does not update the window; run the script again for that.

The window holds no package logic. It talks to `archon store serve`: one JSON object
per line on stdin (`{"id": 1, "method": "search", "params": {"query": "krita"}}`),
one per answer on stdout (`{"id": 1, "result": ...}` or `{"id": 1, "error": ...}`),
and lines with `"event"` when jobs or packages change. `archon store call METHOD JSON`
asks once. Jobs keep running when the window is closed.

## Quick start

```sh
archon search chrome              # ranked search: official repos + AUR
archon plan firefox               # show the full install plan, change nothing
archon install firefox            # resolve, confirm, install
archon install google-chrome      # sandbox-build AUR package, then install via pacman
sudo archon install spotify --report   # build under eBPF monitoring, install only if clean
archon remove firefox             # pre-checked removal via pacman -Rs
archon build ./path/to/pkgbuild   # sandbox-build a local PKGBUILD (never installs)
archon capabilities              # show operations implemented for this host
archon upgrade --dry-run         # preview the native upgrade command
archon info firefox              # native package details
archon list                      # installed packages
# Fedora/openSUSE:
archon list --json               # structured RPM inventory, including epoch/arch
archon repos                     # native repository configuration
# Fedora:
archon check                     # native dependency consistency check
```

Useful flags: `--dry-run` (plan only, no changes), `--yes` (skip archon's
prompt), `--all` (search: show every match instead of the top 15).

### Terminal views

![Arch Linux upgrade dashboard showing recent pacman activity](docs/images/arch-upgrade-dashboard.png)

On Arch Linux, `archon upgrade` opens an interactive pacman dashboard when
run in a terminal. Review the command and recent pacman activity, then press
Y to start the native upgrade or N to cancel. On wide terminals, the environment
and journal sit beside the live pacman pane. Enter native confirmations and sudo
credentials in that pane. F1 opens help and F5 toggles the journal. Pacman
supplies download progress, rates and verification messages. In a second terminal,
`archon upgrade --watch` follows pacman's configured log, including changes
made by other pacman clients. Use ↑/↓ to scroll and End to follow the latest
entries. This view also works before a transaction starts.

- `archon search` opens a type-to-search picker on Arch. Type `google` or
  `google browser` to find the stable Chrome package, `google-chrome`. The
  picker matches words against package names and descriptions in the official
  repositories and AUR. ↑/↓ selects, Enter previews, and F2 starts the install
  workflow. `archon search firefox` starts with a query already entered.
  Use `--all` for the full result set. Piped searches retain plain output.
- `archon install google-chrome-bin` resolves the compatibility alias to
  `google-chrome` and opens the install dashboard in an interactive Arch
  terminal. Review the resolved plan and confirmations there. Archive
  downloads, sandbox build stages, and native installation output appear
  in the live pane. The package card shows version, repository, description,
  plan counts, current stage and elapsed time. During AUR fetches the transfer
  row measures source-file growth in the build directory. Pacman downloads
  use the rates pacman prints. A centered private-input dialog appears when
  a native prompt disables terminal echo. The field shows asterisks as you type
  and forwards keystrokes directly to the native command.
  `archon build ./path/to/pkgbuild` uses the same layout
  for local builds and leaves the resulting archives in the build directory.
- On Fedora and RHEL systems managed by DNF, interactive `install`,
  `upgrade`, `reinstall`, `remove`, and `refresh` open the transaction
  dashboard. DNF displays its package plan and progress in the live output
  pane, and the transfer card shows the native rate when available. Password
  prompts use the same masked input field. Use `--dry-run` to print the
  native command for review.
- `archon plan firefox --tree` shows the resolved Arch dependency tree with
  versions, sources, installed markers, and links to shared dependencies.
- `archon transaction watch ID` opens the dashboard for a saved Fedora
  transaction. Run `archon transaction apply ID` in another terminal to follow
  it live. Use ↑/↓ to scroll package changes, J or F5 to open the observed
  journal, and Q or Esc to close. Closing the dashboard leaves the running
  transaction in progress. The meter counts completed native stages, and the
  package list shows planned changes. Checkpoints between screen refreshes
  can be skipped in the observed journal.

The terminal views use your terminal palette and respect `NO_COLOR`. For
redirected output, use `archon search` and `archon transaction show ID`. The
existing `--json` transaction commands retain their event schema.

On Arch, normal installation uses the current local repository databases and
does **not** refresh repositories or upgrade the system. Already-current
requests finish without invoking pacman. Use `archon install qemu --refresh`
when you want a repository refresh and full system upgrade first, or retry it
when stale databases cause download 404s. With `--refresh`, Archon runs
`sudo pacman -Syu` after confirmation, then resolves and displays a fresh
installation plan for confirmation. Refresh happens before resolution so
packages absent from stale databases can also be found. A failed upgrade stops
installation.
`--dry-run` never refreshes, upgrades or builds. Archon never runs a standalone
`pacman -Sy` partial upgrade. Persistent mirror 404s may still require checking
mirror synchronization or `sudo pacman -Syyu`.

Archon resolves Arch dependencies from pacman's local databases and AUR
metadata before execution. The resolver indexes selected virtual providers
and conflicts. Repository archives, download parallelism, the package cache,
and signature checks use pacman's configuration. Pacman performs its final
dependency and transaction validation before committing the selected targets.

The local metadata snapshots use compressed storage when refreshed.
Set `ARCHON_NO_METADATA_CACHE=1` to read the native databases directly
without writing Archon metadata snapshots. Pacman's archive cache remains
available in either mode.

AUR fetch/build stages show a two-stage progress bar, elapsed time, output volume,
the latest build output and seconds since the last output. Stage counts are not
a compilation percentage: compilers can spend time working silently. Redirected
build output gets a heartbeat every 30 seconds. Failed stages print the last
256 KiB of output, and makepkg's own dependency checks remain enabled. AUR RPC
requests have a 10-second connection timeout and 30-second total timeout.

Cached AUR recipes update by Git fast-forward; local edits and diverged commits
are preserved and reported. Current installed AUR packages are skipped (VCS
packages remain eligible for rebuilding), and concurrent Archon builds cannot
use the same tree. Archive versions are checked against the resolved plan.
See the [reliability review](docs/RELIABILITY-REVIEW.md) for verification and
remaining production limits.

## Supported distros

| Family | Detected via | Delegates to |
|---|---|---|
| **Arch** (Manjaro, EndeavourOS, …) | `ID`/`ID_LIKE=arch` | resolver + AUR + sandbox; optional eBPF monitor |
| Debian / Ubuntu (Mint, Pop!_OS, …) | `debian`/`ubuntu` | `apt` |
| Fedora / RHEL (Rocky, Alma, …) | `fedora`/`rhel` | `dnf` |
| openSUSE / SLE | `suse`/`opensuse` | `zypper` |
| Alpine | `alpine` | `apk` |
| NixOS | `nixos` | `nix-env` (no sudo — installs to your user profile) |
| Void | `void` | `xbps` |
| Gentoo | `gentoo` | `emerge` |

Off Arch, the native tool owns dependency resolution and its own
confirmation — archon provides detection and one consistent CLI. `--yes`
maps to each tool's own assume-yes flag; `--report` isn't available off
Arch (it needs the PKGBUILD build-recipe model) and says so instead of
silently ignoring the flag. Anything unlisted gets a clear error naming
what was detected. Adding a backend is a small trait impl — see
[docs/DESIGN.md](docs/DESIGN.md#cross-distro-support).

Native lifecycle commands now include `upgrade`, `refresh`, `info`, `list`,
`reinstall`, `repos`, `check`, `history`, and `provides`, with availability
declared by each adapter. Fedora implements all nine plus structured RPM
inventory. Arch rejects standalone `refresh`; its `upgrade` uses `pacman -Syu`
and currently upgrades official packages only. Nix operations apply to user
profiles/channels. Command previews do not resolve native transactions.
Fedora rpm-ostree mutations require a dedicated adapter and are rejected by
the DNF adapter. See [the capability matrix and development rules](docs/CROSS-DISTRO.md)
for exact support and the roadmap toward deeper integration across families.

Fedora also has an opt-in prepared transaction path using `python3-libdnf5`:
`archon plan --native firefox` saves a dependency-resolved plan; review it with
`archon transaction show ID` and execute it with `archon transaction apply ID`.
It includes versions, dependencies, replacements, removals and archive sizes,
refuses stale plans, and persists recovery checkpoints. Transaction commands
support `--json`; interrupted commits require native inspection before retry.
The bridge and supplied VM harness still require successful real Fedora runs.
See [native transactions and release validation](docs/NATIVE-TRANSACTIONS.md).

## Security monitoring in action

The repo ships a deliberately malicious demo package. Building it under
the monitor:

```sh
sudo archon build ./demo/archon-demo-evil --report
```

```
Build report for archon-demo-evil
  3022 syscall event(s) observed
  9 event(s) FLAGGED:
    [!] wrote outside $srcdir/$pkgdir: /var/tmp/archon-evil-marker
    [!] wrote outside $srcdir/$pkgdir: /tmp/archon-evil-marker
    [!] connected to undeclared address: 1.1.1.1:80

==> build FLAGGED — treat the output as untrusted.
```

The example above is a pre-audit demonstration, not a result reproduced by
this audit. Live benign/malicious build behavior remains UNVERIFIED. Details in [docs/DESIGN.md](docs/DESIGN.md#demo-walkthrough).

## Development

```sh
cargo build --workspace   # stable toolchain only
cargo test --workspace    # HTTP mocks need localhost sockets; sandbox tests need bwrap support
```

The workspace is nine crates (types, repo parser, AUR client, resolver,
sandbox, eBPF monitor + common ABI, distro backends, CLI). Architecture,
crate map, testing philosophy, the crates.io publishing procedure, and
the design notes behind every non-obvious decision — including the bugs
only live testing could find — are in
**[docs/DESIGN.md](docs/DESIGN.md)**.

## Known Limitations

Archon 0.2.1 remains experimental. See [AUDIT.md](AUDIT.md) for failed-first
regressions, raw verification logs, and unresolved security findings. The
empty-database fixture and all-target clippy failures reported on 2026-10-20
are fixed, and the full locked workspace suite and strict all-target clippy
have since passed on the user's Arch environment. The six-distro container
matrix, live privileged AUR transaction/signature enforcement, and eBPF
monitoring still need successful end-to-end runs before production use.

- Arch resolution now backtracks across alternatives and providers, including
  late conflicts. Search is bounded (100,000 steps by default); exhaustion
  returns an explicit error. This does not guarantee every solvable request
  completes within the limit.
- AUR check dependencies are included, and selected split outputs sharing a
  PackageBase build together. Dynamic PKGBUILD metadata, VCS freshness, stale
  clones, and changing upstream dependencies still need live coverage.
- Non-Arch installs delegate to native package managers. The experimental
  AptLists parser/resolver is not used for these installs; Debian multiarch
  qualifiers, Breaks, and Replaces are not fully modeled in that API.
- Local `archon build` requires the Arch makepkg toolchain. A managed Arch
  container backend and a clearer non-Arch preflight remain unresolved.
- Ordinary AUR installs build in bwrap and then install through native pacman.
  Before the first AUR install, run `archon setup-helper` once; this requests
  administrator authorization to copy the companion `archon-install-helper`
  to `/usr/local/libexec` as root-owned mode 0755. It does not set the helper
  setuid. An Archon installed as a system package brings its helper in
  `/usr/lib/archon` and needs no setup.
  The CLI and receiver authenticate each other over a local Unix
  socket. The receiver stages bounded package and signature bytes in
  root-private storage and passes staged archives to pacman
  without changing `/etc/pacman.conf`; pacman remains responsible for native
  signature verification and transaction confirmation. `LocalFileSigLevel`
  requirements are supported when valid adjacent signatures are provided.
  eBPF is optional through `--report`. Flagged reports, lost events and
  reports with zero captured events block installation. A disposable Arch
  guest verified live capture, event-loss detection, and native signature
  acceptance and rejection. Broader kernel coverage remains open.
- `--report` fails closed on non-Arch systems because their native package
  managers do not use Archon’s AUR build/monitor pipeline.
- Install/remove reject empty package names and names beginning with `-` so
  CLI input cannot be consumed as a native package-manager option.
- The install helper gives pacman the controlling terminal for its transaction
  prompt; package bytes remain on the helper protocol stream. The root-owned
  helper must be refreshed with `archon setup-helper` for this fix to take effect.
- PGP imports now execute inside bwrap as the build user, with strict
  fingerprints and GPG options disabled. The parent never modifies the build
  keyring. Real unprivileged bwrap/GPG preparation and signed-source
  verification are covered by the Arch sandbox probe.
- Archive identity is checked with pacman; ambiguous outputs fail explicitly.
  The archive and adjacent signature are frozen before transfer, then staged
  privately by the root-owned receiver. The privileged VM probe verifies
  the receiver and native signature enforcement. Custom pacman.conf
  repository priority, cache concurrency,
  and all package relationship combinations have not been exhaustively audited.
- ALPM comparison matched native vercmp for 900 tested pairs. Native dpkg parity
  remains UNVERIFIED here because dpkg is absent. Cross-backend comparisons now
  return typed errors instead of panicking.
- Build, strict all-target clippy, formatting, and the full locked workspace
  suite passed in the user's Arch environment (229 tests, 0 failures) before
  the latest fail-closed report and argument-validation changes. Their focused
  regressions and strict clippy pass; rerun the full suite before release. The
  agent sandbox cannot bind localhost sockets for HTTP mock tests.
  A real benign sandbox build reaches Fetch but Build fails because the
  environment denies NETLINK_ROUTE sockets; network isolation remains enabled.
  The six-distro Docker matrix is supplied but UNVERIFIED because Docker is
  absent. Run `scripts/matrix.sh` and optionally `scripts/matrix.sh --install`
  on a Docker host; transactions occur only inside disposable containers.

## License

[MIT](LICENSE)

<!-- about-the-author:start -->

<br />

<div align="center">

<img src="https://capsule-render.vercel.app/api?type=waving&color=gradient&customColorList=6,11,20&height=120&section=header&text=About%20the%20Author&fontSize=30&fontColor=ffffff&fontAlignY=65&animation=fadeIn" width="100%" alt="About the Author" />

<a href="https://github.com/ravindran-dev">
  <img src="https://avatars.githubusercontent.com/ravindran-dev?size=220" width="110" alt="Ravindran S" />
</a>

<h3>Ravindran S</h3>

<a href="https://github.com/ravindran-dev">
  <img src="https://readme-typing-svg.demolab.com?font=Fira+Code&weight=500&size=16&duration=2800&pause=900&color=7F3FF2&center=true&vCenter=true&width=520&height=32&lines=AI+%26+ML+Engineer;Linux+%26+Systems+Builder;Full-Stack+Developer;Edge+AI+%C2%B7+Wayland+%C2%B7+Rust" alt="AI & ML Engineer · Linux & Systems Builder · Full-Stack Developer" />
</a>

<p>
  <img src="https://img.shields.io/badge/B.E.%20CSE%20(AI%20%26%20ML)-Chennai%20Institute%20of%20Technology-7F3FF2?style=flat-square" alt="B.E. CSE (AI & ML), Chennai Institute of Technology" />
  <img src="https://img.shields.io/badge/Based%20in-Chennai%2C%20India-1f2937?style=flat-square" alt="Chennai, India" />
</p>

<sub>I build keyboard-first Linux desktops, small and fast edge-AI models, and full-stack products that run where people need them.</sub>

<br /><br />

<table>
  <tr>
    <td align="center" width="25%"><img src="https://raw.githubusercontent.com/Tarikul-Islam-Anik/Animated-Fluent-Emojis/master/Emojis/Animals/Penguin.png" width="36" alt="" /><br /><b>Linux &amp; Systems</b><br /><sub>Wayland desktops, Arch tooling, kernel-level security</sub></td>
    <td align="center" width="25%"><img src="https://raw.githubusercontent.com/Tarikul-Islam-Anik/Animated-Fluent-Emojis/master/Emojis/Hand%20gestures/Brain.png" width="36" alt="" /><br /><b>Edge AI &amp; ML</b><br /><sub>Sub-1 GFLOP vision models, local LLM agents</sub></td>
    <td align="center" width="25%"><img src="https://raw.githubusercontent.com/Tarikul-Islam-Anik/Animated-Fluent-Emojis/master/Emojis/Objects/Laptop.png" width="36" alt="" /><br /><b>Full-Stack</b><br /><sub>FastAPI, TypeScript and Next.js, native Kotlin</sub></td>
    <td align="center" width="25%"><img src="https://raw.githubusercontent.com/Tarikul-Islam-Anik/Animated-Fluent-Emojis/master/Emojis/Objects/Keyboard.png" width="36" alt="" /><br /><b>R NVIM</b><br /><sub>A fast, keyboard-first Neovim setup</sub></td>
  </tr>
</table>

<br />

<img src="https://skillicons.dev/icons?i=py,cpp,rust,go,ts,react,fastapi,pytorch,linux,arch,docker,aws&theme=dark" alt="Python, C++, Rust, Go, TypeScript, React, FastAPI, PyTorch, Linux, Arch, Docker, AWS" />

<br /><br />

<a href="https://ravindran-dev.github.io"><img src="https://img.shields.io/badge/Portfolio-ravindran--dev.github.io-7F3FF2?style=for-the-badge&logo=googlechrome&logoColor=white" alt="Portfolio" /></a>
<a href="https://github.com/ravindran-dev"><img src="https://img.shields.io/badge/GitHub-ravindran--dev-181717?style=for-the-badge&logo=github&logoColor=white" alt="GitHub" /></a>
<a href="https://www.linkedin.com/in/ravindran-s-982702327"><img src="https://img.shields.io/badge/LinkedIn-Ravindran%20S-0A66C2?style=for-the-badge&logo=linkedin&logoColor=white" alt="LinkedIn" /></a>
<br />
<a href="https://leetcode.com/u/ravindrans_dev/"><img src="https://img.shields.io/badge/LeetCode-ravindrans__dev-FFA116?style=for-the-badge&logo=leetcode&logoColor=111111" alt="LeetCode" /></a>
<a href="https://stackoverflow.com/users/32134462/ravindran-s"><img src="https://img.shields.io/badge/Stack%20Overflow-Ravindran%20S-F58025?style=for-the-badge&logo=stackoverflow&logoColor=white" alt="Stack Overflow" /></a>
<a href="mailto:ravindrans.dev@gmail.com"><img src="https://img.shields.io/badge/Email-ravindrans.dev%40gmail.com-EA4335?style=for-the-badge&logo=gmail&logoColor=white" alt="Email" /></a>

<br /><br />

<a href="https://github.com/ravindran-dev"><img src="https://img.shields.io/github/followers/ravindran-dev?label=Follow%20%40ravindran-dev&style=social" alt="Follow @ravindran-dev" /></a>

<sub>If this project helped you, a star on the repo means a lot.</sub>

<img src="https://capsule-render.vercel.app/api?type=waving&color=gradient&customColorList=6,11,20&height=90&section=footer" width="100%" alt="" />

</div>

<!-- about-the-author:end -->
