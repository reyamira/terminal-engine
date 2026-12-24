"""Make a release package from a checked SDK package by adding the source commit to its build record.

The producers of the native SDK graph know no commit, so their packages and all checks survive a new commit.
Only a record without a commit is accepted: a package that already names its source cannot get another one.
native_distributions.require_checked_payload then compares the release package with the checked package.
"""

import base64
import hashlib
import json
import re

import native_archive
from native_distributions import provenance_files


def stamped(data, commit, dirty):
    """Return a build record that names the source."""
    record = json.loads(data)
    source = record["source"]
    if not source or source["commit"] is not None or source["dirty"] is not None:
        raise ValueError("Only a build record without a commit can get one")
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Expected a full lowercase commit ID")
    source["commit"], source["dirty"] = commit, dirty
    return (json.dumps(record, indent=2) + "\n").encode()


def c_checksum(_name, data):
    return f"{hashlib.sha256(data).hexdigest()}  BUILD.json\n"


def wheel_checksum(name, data):
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return f"{name},sha256={digest},{len(data)}"


CHECKSUMS = {"c": c_checksum, "python": wheel_checksum}


def changes(language, package, commit, dirty):
    """Return the new content of the build record and of the checksum file that covers it, if there is one."""
    name, *covering = provenance_files(language, native_archive.names(package))
    old = native_archive.read(package, name)
    contents = {name: stamped(old, commit, dirty)}
    for sums in covering:
        line, lines = CHECKSUMS[language], native_archive.read(package, sums).decode()
        if lines.count(line(name, old)) != 1:
            raise ValueError(f"{sums} does not cover {name} exactly once")
        contents[sums] = lines.replace(line(name, old), line(name, contents[name])).encode()
    return contents


def assemble(language, checked, output, commit, dirty):
    """Copy the CHECKED package to OUTPUT with its commit."""
    package = native_archive.load(checked)
    native_archive.store(output, native_archive.replace(package, changes(language, package, commit, dirty)))
