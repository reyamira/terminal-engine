"""Select and identify the Node development headers used by the native SDK bridge."""

from pathlib import Path
import subprocess

from cargo_inputs import digest as file_digest

# Keep this search order equal to crates/bindings/typescript/build-native.mjs.
_SELECT = """
const { existsSync } = require('node:fs');
const { dirname, resolve } = require('node:path');
const headers = [process.env.NODE_INCLUDE_DIR, resolve(dirname(process.execPath), '../include/node'),
  '/usr/include/node', '/usr/local/include/node'].find(path => path && existsSync(resolve(path, 'node_api.h')));
if (!headers) throw new Error('Node development headers are required; set NODE_INCLUDE_DIR');
process.stdout.write(resolve(headers));
"""


def resolve(environment):
    """Use the selected Node executable's installation, not the Python executable's installation."""
    return Path(subprocess.check_output(
        ['node', '-e', _SELECT], env=environment, stdin=subprocess.DEVNULL, text=True, timeout=10))


def content_digest(directory):
    """Hash every visible header-tree file, including content reached through installed header symlinks."""
    files = []

    def visit(path, relative, ancestors):
        if path.is_dir():
            real = path.resolve()
            if real in ancestors:
                raise ValueError('Node headers contain a directory link cycle')
            for child in sorted(path.iterdir()):
                visit(child, relative / child.name, ancestors | {real})
        elif path.is_file():
            files.append((relative.as_posix(), path))
        else:
            raise ValueError('Node headers contain a broken link or a non-file input')

    directory = Path(directory)
    if not (directory / 'node_api.h').is_file():
        raise ValueError('Node development headers must contain node_api.h')
    visit(directory, Path(), set())
    return file_digest(files)


def digest(environment):
    return content_digest(resolve(environment))
