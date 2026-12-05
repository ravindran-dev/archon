#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
work=$(mktemp -d /tmp/archon-bench.XXXXXX)
trap 'rm -rf "$work"' EXIT
PYTHONPATH="$PWD/scripts${PYTHONPATH:+:$PYTHONPATH}" python3 - "$work/probe" <<'PY'
import subprocess, sys
from pathlib import Path
import cargo_artifacts
flags = cargo_artifacts.flags(Path.cwd(), ['archon_repo', 'archon_resolver'], release=True)
command = ['rustc', '--edition=2024', '-O', 'scripts/bench-resolver.rs', *flags, '-o', sys.argv[1]]
subprocess.run(command, check=True)
PY
"$work/probe"
