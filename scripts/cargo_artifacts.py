"""Read Cargo's compiler artifact and native library locations from JSON."""
import json
from pathlib import Path
import subprocess


def load(root, release=False, artifacts=None):
    if artifacts:
        messages = Path(artifacts).read_text()
    else:
        command = ['cargo', 'build', '--locked', '--bin', 'archon', '--message-format=json']
        if release:
            command.append('--release')
        messages = subprocess.check_output(command, cwd=root, text=True)

    libraries = {}
    search_paths = set()
    for line in messages.splitlines():
        event = json.loads(line)
        if event['reason'] == 'compiler-artifact':
            for filename in event['filenames']:
                library = Path(filename)
                if library.suffix in {'.rlib', '.so'}:
                    search_paths.add(f'dependency={library.parent}')
                if library.suffix == '.rlib':
                    libraries[event['target']['name']] = library
        elif event['reason'] == 'build-script-executed':
            search_paths.update(event['linked_paths'])
    return libraries, search_paths


def flags(root, names, release=False, artifacts=None):
    libraries, search_paths = load(root, release, artifacts)
    result = []
    for path in sorted(search_paths):
        result += ['-L', path]
    for name in names:
        if name not in libraries:
            raise RuntimeError(f'Cargo did not report a compiled library for {name}')
        result += ['--extern', f'{name}={libraries[name]}']
    return result
