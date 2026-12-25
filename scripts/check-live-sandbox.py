#!/usr/bin/env python3
"""Real unprivileged demo builds in disposable directories; NEVER installs.

Only tests bwrap/makepkg isolation. Does not load eBPF or claim policy coverage.
The evil demo's connection is attempted only in the network-isolated Build stage.
"""
from functools import partial
import hashlib
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
from threading import Thread

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get('ARCHON_AUDIT_BIN', ROOT / 'target/debug/archon'))
for tool in ['bwrap', 'makepkg', 'gcc', 'fakeroot', 'pacman', 'gpg', 'gpgconf', 'git']:
    if not shutil.which(tool):
        raise SystemExit(f'UNVERIFIED: missing {tool}; live sandbox builds cannot run')
if os.geteuid() == 0:
    raise SystemExit('UNVERIFIED: run this check as an ordinary build user, never root')

def fingerprint(path):
    if not path.exists(): return None
    return (hashlib.sha256(path.read_bytes()).hexdigest(), path.stat().st_mtime_ns)

markers = [Path('/tmp/archon-evil-marker'), Path('/var/tmp/archon-evil-marker')]
before = [fingerprint(path) for path in markers]
with tempfile.TemporaryDirectory(prefix='archon-live-sandbox-') as tmp:
    for name in ['archon-demo-benign', 'archon-demo-evil']:
        recipe = Path(tmp) / name
        recipe.mkdir()
        shutil.copyfile(ROOT / 'demo' / name / 'PKGBUILD', recipe / 'PKGBUILD')
        command = [str(BINARY), 'build', str(recipe)]
        print('$', ' '.join(command), flush=True)
        result = subprocess.run(command, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
        print(result.stdout, end='')
        print('EXIT:', result.returncode, flush=True)
        assert result.returncode == 0, f'{name} real sandbox build failed'
        archives = list(recipe.glob('*.pkg.tar*'))
        assert archives and all(not p.name.endswith('.sig') for p in archives)
        print(f'PASS: real {name} sandbox build; archive metadata inspected without installation', flush=True)

    # Serve a disposable, checksummed source on the host. Fetch can reach
    # it. Top-level recipe evaluation and prepare() both run offline.
    sources = Path(tmp) / 'sources'
    sources.mkdir()
    content = b'archon live source fixture\n'
    payload = sources / 'payload.txt'
    payload.write_bytes(content)
    keyring = Path(tmp) / 'signing-keyring'
    keyring.mkdir(mode=0o700)
    gpg = ['gpg', '--homedir', str(keyring), '--batch']
    try:
        signer = ['--pinentry-mode', 'loopback', '--passphrase', '']
        identity = 'Archon live fixture <archon-fixture@example.invalid>'
        subprocess.run(gpg + signer + ['--quick-generate-key', identity, 'ed25519', 'sign', '1d'],
                       check=True, timeout=15, capture_output=True)
        keys = subprocess.check_output(gpg + ['--with-colons', '--list-keys', identity],
                                       text=True, timeout=15)
        key_id = next(line.split(':')[9] for line in keys.splitlines() if line.startswith('fpr:'))
        subprocess.run(gpg + signer + ['--detach-sign', str(payload)],
                       check=True, timeout=15, capture_output=True)
        public_key = subprocess.check_output(gpg + ['--armor', '--export', key_id], timeout=15)
    finally:
        subprocess.run(['gpgconf', '--homedir', str(keyring), '--kill', 'all'], timeout=15, check=True)

    git_worktree = Path(tmp) / 'git-worktree'
    git_worktree.mkdir()
    git = ['git', '-C', str(git_worktree)]
    subprocess.run(git + ['init', '-b', 'main'], check=True, capture_output=True)
    (git_worktree / 'revision.txt').write_text('native Git source\n')
    subprocess.run(git + ['add', 'revision.txt'], check=True)
    subprocess.run(git + ['-c', 'user.name=Archon fixture', '-c', 'user.email=fixture@example.invalid',
                          '-c', 'commit.gpgsign=false', 'commit', '-m', 'fixture'],
                   check=True, capture_output=True)
    subprocess.run(git + ['update-server-info'], check=True)
    (sources / 'origin.git').symlink_to(git_worktree / '.git', target_is_directory=True)

    handler = partial(SimpleHTTPRequestHandler, directory=sources)
    with ThreadingHTTPServer(('127.0.0.1', 0), handler) as server:
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            port = server.server_port
            recipe = Path(tmp) / 'archon-demo-fetch'
            key_bundle = recipe / 'keys/pgp'
            key_bundle.mkdir(parents=True)
            (key_bundle / f'{key_id}.asc').write_bytes(public_key)
            (recipe / 'PKGBUILD').write_text(f"""pkgname=archon-demo-fetch
pkgver=1
pkgrel=1
arch=('any')
license=('MIT')
source=('http://127.0.0.1:{port}/payload.txt' 'http://127.0.0.1:{port}/payload.txt.sig'
        'vcs::git+http://127.0.0.1:{port}/origin.git#branch=main')
sha256sums=('{hashlib.sha256(content).hexdigest()}' 'SKIP' 'SKIP')
validpgpkeys=('{key_id}')
if curl --silent --fail --max-time 2 'http://127.0.0.1:{port}/payload.txt' >/dev/null; then
    exit 1
fi
prepare() {{
    if curl --silent --fail --max-time 2 'http://127.0.0.1:{port}/payload.txt' >/dev/null; then
        return 1
    fi
    grep -qx 'native Git source' vcs/revision.txt || return 1
    cp payload.txt prepared.txt
}}
package() {{
    install -Dm644 prepared.txt "$pkgdir/usr/share/$pkgname/payload.txt"
}}
""")
            command = [str(BINARY), 'build', str(recipe)]
            result = subprocess.run(command, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
            print(result.stdout, end='')
            assert result.returncode == 0, 'network fetch or offline prepare failed'
            assert list(recipe.glob('*.pkg.tar.zst'))
            print('PASS: makepkg verified the signature and reused a Git source with the recipe offline')
            (sources / 'payload.txt.sig').write_text('invalid detached signature')
            result = subprocess.run(command, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
            assert result.returncode != 0 and 'Build stage failed' in result.stdout, result.stdout
            print('PASS: makepkg rejected an invalid source signature before building')
        finally:
            server.shutdown()
            worker.join()

assert [fingerprint(path) for path in markers] == before, 'evil demo changed a host marker'
print('PASS: evil demo did not create/change host /tmp or /var/tmp markers')
print('UNVERIFIED: eBPF flagging, root uid/gid drop and privileged installation; this check exercises none of them')
