#!/usr/bin/env python3
"""Validate live eBPF and the privileged signed-package path in a disposable Arch VM."""

import argparse
import os
from pathlib import Path
import re
import selectors
import shlex
import socket
import struct
import subprocess
import tempfile
import time
import uuid


def run(*argv, check=True, input=None):
    result = subprocess.run(
        argv, input=input, text=True, stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT, timeout=120, check=False,
    )
    print(result.stdout, end="", flush=True)
    if check:
        result.check_returncode()
    return result


def encode_archive(archive, signature):
    name = archive.name.encode()
    payload = archive.read_bytes()
    return (
        b"ARCHON1\n" + struct.pack("<IH", 1, len(name)) + name
        + struct.pack("<Q", len(payload)) + payload + b"\x01"
        + struct.pack("<Q", len(signature)) + signature
    )


def archive_fixture(directory, name):
    payload = directory / name
    payload.mkdir()
    (payload / ".PKGINFO").write_text(
        f"pkgname = {name}\npkgbase = {name}\npkgver = 1-1\n"
        "pkgdesc = Disposable Archon signature fixture\n"
        "size = 5\narch = any\nlicense = MIT\n"
    )
    file = payload / "usr/share" / name / "marker"
    file.parent.mkdir(parents=True)
    file.write_text("arch\n")
    archive = directory / f"{name}-1-1-any.pkg.tar.zst"
    run("bsdtar", "--zstd", "-cf", str(archive), "-C", str(payload), ".PKGINFO", "usr")
    return archive


def run_helper(helper, payload):
    nonce = str(uuid.uuid4())
    command = f"sudo -n {shlex.quote(str(helper))} --transport {nonce}"
    argv = ["script", "--quiet", "--return", "--command", command, "/dev/null"]
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind("\0archon-install-" + nonce)
        listener.listen(1)
        listener.settimeout(15)
        with subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT) as result, selectors.DefaultSelector() as poll:
            output = bytearray()
            try:
                channel, _ = listener.accept()
                with channel:
                    credentials = channel.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
                    if struct.unpack("iii", credentials)[1] != 0:
                        raise RuntimeError("expected a privileged package receiver")
                    channel.sendall(payload)
                    channel.shutdown(socket.SHUT_WR)
                poll.register(result.stdout, selectors.EVENT_READ)
                confirmed = False
                deadline = time.monotonic() + 60
                while True:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not poll.select(remaining):
                        raise TimeoutError("pacman did not finish on its controlling terminal")
                    block = os.read(result.stdout.fileno(), 4096)
                    if not block:
                        break
                    output.extend(block)
                    if b"Proceed with installation?" in output and not confirmed:
                        result.stdin.write(b"y\n")
                        result.stdin.flush()
                        confirmed = True
                status = result.wait(timeout=5)
            finally:
                if result.poll() is None:
                    result.kill()
                text = output.decode(errors="replace")
                print(text, end="", flush=True)
            return status, text


def validate_handoff(helper, directory):
    keyring = directory / "gnupg"
    keyring.mkdir(mode=0o700)
    gpg = ["gpg", "--homedir", str(keyring), "--batch"]
    signer = ["--pinentry-mode", "loopback", "--passphrase", ""]
    run(*gpg, *signer, "--quick-generate-key", "Archon VM <fixture@example.invalid>",
        "ed25519", "sign", "1d")
    keys = run(*gpg, "--with-colons", "--list-keys").stdout
    key_id = next(line.split(":")[9] for line in keys.splitlines() if line.startswith("fpr:"))
    public = directory / "fixture-key.asc"
    run(*gpg, "--armor", "--output", str(public), "--export", key_id)
    run("sudo", "-n", "pacman-key", "--init")
    run("sudo", "-n", "pacman-key", "--add", str(public))
    run("sudo", "-n", "pacman-key", "--lsign-key", key_id)

    config = Path("/etc/pacman.conf")
    policy = re.sub(r"(?m)^\s*LocalFileSigLevel\s*=.*$", "", config.read_text())
    policy, count = re.subn(r"(?m)^\[options\]$", "[options]\nLocalFileSigLevel = Required TrustedOnly",
                            policy, count=1)
    if count != 1:
        raise RuntimeError("guest pacman.conf has no options section")
    fixture_config = directory / "pacman.conf"
    fixture_config.write_text(policy)
    run("sudo", "-n", "install", "-o", "root", "-g", "root", "-m", "0644",
        str(fixture_config), str(config))

    suffix = uuid.uuid4().hex[:8]
    good_name = f"archon-vm-signed-{suffix}"
    bad_name = f"archon-vm-badsig-{suffix}"
    good = archive_fixture(directory, good_name)
    bad = archive_fixture(directory, bad_name)
    run(*gpg, *signer, "--detach-sign", str(good))
    signature = Path(f"{good}.sig").read_bytes()
    for archive, name, accepted in [(good, good_name, True), (bad, bad_name, False)]:
        # Use the same detached signature with different package bytes for
        # the negative case. The real privileged receiver invokes pacman.
        status, output = run_helper(helper, encode_archive(archive, signature))
        installed = run("pacman", "-Q", name, check=False).returncode == 0
        if (status == 0) != accepted or installed != accepted:
            raise RuntimeError(f"unexpected privileged signature outcome for {name}")
        if not accepted and "signature" not in output.lower():
            raise RuntimeError("pacman rejected the package for an unexpected reason")
    print("PASS: privileged receiver accepted a trusted signature and rejected mismatched bytes")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--helper", type=Path, required=True)
    parser.add_argument("--acknowledge-disposable-vm", action="store_true")
    args = parser.parse_args()
    if not args.acknowledge_disposable_vm:
        parser.error("use a fresh disposable VM and pass --acknowledge-disposable-vm")
    if subprocess.run(["systemd-detect-virt", "--vm", "--quiet"]).returncode:
        raise SystemExit("a disposable VM is required")
    if not re.search(r"(?m)^ID=arch$", Path("/etc/os-release").read_text()):
        raise SystemExit("this probe requires Arch Linux")
    binary, helper = (path.resolve(strict=True) for path in [args.binary, args.helper])
    with tempfile.TemporaryDirectory(prefix="archon-arch-vm-") as work:
        directory = Path(work)
        recipe = directory / "archon-vm-monitor"
        recipe.mkdir()
        (recipe / "PKGBUILD").write_text(
            "pkgname=archon-vm-monitor\npkgver=1\npkgrel=1\narch=('any')\n"
            "license=('MIT')\n"
            "build() { [[ $(id -u) != 0 ]]; }\n"
            "package() {\n"
            "    install -Dm644 /dev/null \"$pkgdir/usr/share/$pkgname/marker\"\n"
            "}\n"
        )
        validate_handoff(helper, directory)
        result = run("sudo", "-n", str(binary), "build", str(recipe), "--report", check=False)
        if not re.search(r"\b[1-9][0-9]* syscall event\(s\) observed", result.stdout):
            raise RuntimeError("live monitor captured no build syscalls")
        if not list(recipe.glob("*.pkg.tar.zst")):
            raise RuntimeError("monitored build produced no archive")
        if result.returncode:
            raise RuntimeError("monitor flagged the benign fixture")
        print("PASS: live eBPF observed an unprivileged Arch build")
        with (recipe / "PKGBUILD").open("a") as recipe_file:
            recipe_file.write(
                "build() { for attempt in 1 2 3; do sleep .2; /usr/bin/users >/dev/null; done; }\n"
            )
        result = run("sudo", "-n", str(binary), "build", str(recipe), "--report", check=False)
        if result.returncode == 0 or "executed unexpected program: /usr/bin/users" not in result.stdout:
            raise RuntimeError("monitor did not flag the deliberately unexpected executable")
        print("PASS: live eBPF flagged the unexpected executable")


if __name__ == "__main__":
    main()
