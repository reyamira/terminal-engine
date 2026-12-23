#!/usr/bin/env python3
"""Inspect release payloads without extracting or executing them."""

import argparse
from dataclasses import asdict, dataclass, field
import gzip
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import struct
import sys
import tarfile
import zipfile
import zlib

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from artifact_sensitive import environment_values, scan_content, scan_name

POLICY_ID = "terminal-engine-artifact-privacy-v1"
MAX_FILE = 512 * 1024 * 1024
MAX_TOTAL = 4 * 1024 * 1024 * 1024
MAX_MEMBERS = 50000
MAX_DEPTH = 8
AUTHORED_EXTENSIONS = frozenset((".rs", ".c", ".cc", ".cpp", ".cxx", ".h", ".hh", ".hpp", ".zig",
                                 ".go", ".swift", ".py", ".java", ".kt", ".cs", ".ts", ".tsx", ".js", ".mjs", ".md", ".rst"))
CACHES = {"__pycache__", ".build", ".cache", ".git", ".gradle", ".npm", ".nuget", ".swiftpm"}
# These roots are intentionally public source identities, not host directories.
VIRTUAL_ROOTS = ("/terminal-engine", "/target", "/cargo", "/rustc", "/rust-toolchain",
                 "/zig-cache", "/ghostty-source", "/ghostty-deps", "/build-home", "/build-tmp",
                 "/native-sdk", "/node-headers", "/rust/deps", "/_", "/tmp/go-build")
SYSTEM_ROOTS = ("/usr/include", "/usr/lib", "/lib", "/System/Library", "/Library/Developer/CommandLineTools/SDKs")
DEBUG_STRING_SECTIONS = frozenset((b".debug_str", b".debug_line_str", b".zdebug_str", b".zdebug_line_str",
                                   b".gnu_debuglink", b".gnu_debugaltlink"))
# A boundary lookbehind after a literal lets the regex engine skip to that literal
# instead of evaluating the boundary at every byte. Drive rules start at the colon.
_NOT_IN_PATH = rb"[A-Za-z0-9_./\\:-]"
_ROOTED = rb"/(?<!" + _NOT_IN_PATH + rb"/)"
_DRIVE = rb":(?<=[A-Za-z]:)(?<!" + _NOT_IN_PATH + rb"[A-Za-z]:)[\\/]"
LOCAL_ROOTS = (
    re.compile(
        _ROOTED + rb"(?:"
        rb"(?:home|Users|builds|workspace|work|__w|private/tmp|var/tmp|var/folders)/(?=[^\x00\s\"'/\\])"
        rb"|tmp/(?:rustc|cargo|build|te-|terminal|runner|tmp)[A-Za-z0-9_.-]*"
        rb"|opt/(?:hostedtoolcache|runner|actions-runner)(?=[/\\\x00\s\"']|$)"
        rb"|root/(?=[^\x00\s\"'/\\]))",
        re.IGNORECASE,
    ),
    re.compile(_DRIVE + rb"(?:Users|agent|a|hostedtoolcache|workspace|build|work|tmp|temp)[\\/]", re.IGNORECASE),
)
_SOURCE_FILE = (rb"[A-Za-z0-9_.$@+~%()/\\-]{1,1024}"
                rb"\.(?:rs|c|cc|cpp|cxx|h|hh|hpp|zig|go|swift|py|java|kt|cs|ts|tsx|js|mjs|s|S|pdb)"
                rb"(?=$|[\x00\s\"':,;<>()}\]])")
ROOTED_SOURCE = re.compile(_ROOTED + _SOURCE_FILE)
DRIVE_SOURCE = re.compile(_DRIVE + _SOURCE_FILE)
UNC_PATH = re.compile(rb"\\\\(?<![A-Za-z0-9_\\]\\\\)[A-Za-z0-9][A-Za-z0-9_.-]*\\[A-Za-z0-9_$.-]+\\")
FILE_URI = re.compile(rb"file://(?:localhost)?(/[^\x00\s\"']+)")
# Byte classes that locate UTF-16 text by substring search: NUL, printable ASCII, other.
_TEXT_SHAPE = bytes(0 if byte == 0 else 1 if 0x20 <= byte <= 0x7e else 2 for byte in range(256))
# UTF-16 markers that a path or assignment needs, the shape and rule for a text run, and its text offset.
UTF16_ENCODINGS = (
    ((b"/\0", b":\0\\\0", b"=\0"), b"\1\0" * 4, re.compile(rb"(?:[\x20-\x7e]\x00){4,}"), 0),
    ((b"\0/", b"\0:\0\\", b"\0="), b"\0\1" * 4, re.compile(rb"(?:\x00[\x20-\x7e]){4,}"), 1),
)
BINARY_MAGICS = (b"\x7fELF", b"\0asm", b"MZ", b"\xfe\xed\xfa\xce", b"\xce\xfa\xed\xfe",
                 b"\xfe\xed\xfa\xcf", b"\xcf\xfa\xed\xfe", b"\xca\xfe\xba\xbe", b"\xbe\xba\xfe\xca",
                 b"\xca\xfe\xba\xbf", b"\xbf\xba\xfe\xca")


@dataclass(frozen=True)
class Finding:
    artifact: str
    category: str
    detail: str


@dataclass
class ScanResult:
    findings: list[Finding] = field(default_factory=list)
    checked_files: int = 0
    unique_binaries: int = 0
    policy: str = POLICY_ID


def _authored_source(name):
    path = PurePosixPath(name)
    return (path.suffix.lower() in AUTHORED_EXTENSIONS
            or any(part.lower() in ("notices", "licenses") for part in path.parts)
            or path.name.upper().startswith(("LICENSE", "COPYING", "COPYRIGHT", "NOTICE", "AUTHORS")))


def _under(path, roots):
    return any(path == root or path.startswith(root + "/") for root in roots)


def default_prefixes():
    paths = [Path(__file__).resolve().parents[1], Path.cwd(), Path.home()]
    for name in ("CARGO_HOME", "CARGO_TARGET_DIR", "RUSTUP_HOME", "ZIG_GLOBAL_CACHE_DIR",
                 "GHOSTTY_SOURCE_DIR", "GHOSTTY_ZIG_SYSTEM_DIR", "RUNNER_TEMP", "GITHUB_WORKSPACE"):
        value = os.environ.get(name)
        if value:
            paths.append(Path(value).absolute())
    return tuple(dict.fromkeys(path for path in paths
                               if path.is_absolute() and str(path) != "/"
                               and not _under(path.as_posix(), VIRTUAL_ROOTS)))



def _prefix_pattern(prefix):
    value = os.fsencode(os.path.normpath(os.fspath(prefix)))
    if not os.path.isabs(os.fsdecode(value)) or value == b"/":
        raise ValueError("Forbidden privacy prefixes must be absolute directories, not filesystem roots")
    value = re.escape(value)
    return re.compile(value + rb"(?<![A-Za-z0-9_./\\-]" + value + rb")(?=$|[/\\\x00\s\"'`:=,;<>(){}\[\]])")


def _permitted_location(data, start, permitted_paths):
    for path in permitted_paths:
        end = start + len(path)
        if data.startswith(path, start) and (end == len(data) or data[end] in b"\x00 \t\r\n\"':,;<>(){}[]"):
            return True
    return False


def _path_categories(data, prefixes, *, infer_paths=True, permitted_paths=()):
    categories = set()
    if any(not _permitted_location(data, match.start(), permitted_paths)
           for pattern in prefixes for match in pattern.finditer(data)):
        categories.add("local-build-prefix")
    if not infer_paths:
        return categories
    if any(not _permitted_location(data, match.start(), permitted_paths)
           for pattern in LOCAL_ROOTS for match in pattern.finditer(data)):
        categories.add("local-or-hosted-path")
    if UNC_PATH.search(data):
        categories.add("local-or-hosted-path")
    for uri in FILE_URI.finditer(data):
        categories.update(_path_categories(uri.group(1), prefixes))
    # Public roots have no drive letter, so every drive source is private.
    if DRIVE_SOURCE.search(data) or any(
            not _under(match.group().decode("ascii").replace("\\", "/"), VIRTUAL_ROOTS + SYSTEM_ROOTS)
            for match in ROOTED_SOURCE.finditer(data)):
        categories.add("absolute-source-path")
    return categories


def _utf16_text(data):
    """Yield ASCII text from both UTF-16 byte orders without decoding entire binaries."""
    shape = None
    for markers, unit, run, start in UTF16_ENCODINGS:
        if not any(marker in data for marker in markers):
            continue
        if shape is None:
            shape = data.translate(_TEXT_SHAPE)
        offset = shape.find(unit)
        while offset >= 0:
            match = run.match(data, offset)
            yield match.group()[start::2]
            offset = shape.find(unit, match.end())


def _slice(data, offset, size):
    if offset < 0 or size < 0 or offset + size > len(data):
        raise ValueError("Binary structure exceeds payload bounds")
    return data[offset:offset + size]


def _unpack(fmt, data, offset):
    return struct.unpack(fmt, _slice(data, offset, struct.calcsize(fmt)))


def _inflate(data, expected=None):
    decoder = zlib.decompressobj()
    value = decoder.decompress(data, MAX_FILE + 1)
    if len(value) > MAX_FILE or decoder.unconsumed_tail or not decoder.eof:
        raise ValueError("Compressed debug section exceeds limits or is incomplete")
    if expected is not None and len(value) != expected:
        raise ValueError("Compressed debug section size mismatch")
    return value


def _elf_payloads(data):
    """Yield decompressed debug data and dynamic-loader strings, including sectionless ELF."""
    if data[4:6] not in (b"\x01\x01", b"\x01\x02", b"\x02\x01", b"\x02\x02"):
        raise ValueError("Invalid ELF encoding")
    wide, endian = data[4] == 2, "<" if data[5] == 1 else ">"
    header = _unpack(endian + ("HHIQQQIHHHHHH" if wide else "HHIIIIIHHHHHH"), data, 16)
    phoff, shoff, phsize, phnum, shsize, shnum = header[4], header[5], header[8], header[9], header[10], header[11]
    sections = []
    section_fmt = endian + ("IIQQQQIIQQ" if wide else "IIIIIIIIII")
    if shoff:
        first = _unpack(section_fmt, data, shoff)
        if shnum == 0:
            shnum = first[5]
        if phnum == 0xffff:
            phnum = first[7]
        if shnum > MAX_MEMBERS or shsize < struct.calcsize(section_fmt):
            raise ValueError("Invalid ELF section table")
        sections = [_unpack(section_fmt, data, shoff + index * shsize) for index in range(shnum)]
        name_index = first[6] if header[12] == 0xffff else header[12]
        if name_index >= len(sections):
            raise ValueError("Invalid ELF section-name table")
        names = _slice(data, sections[name_index][4], sections[name_index][5]) if name_index else b""
        for section in sections:
            name = names[section[0]:].split(b"\0", 1)[0]
            if section[1] == 8:  # SHT_NOBITS has no file payload.
                continue
            payload = _slice(data, section[4], section[5])
            strings = name in DEBUG_STRING_SECTIONS
            if section[2] & 0x800:  # SHF_COMPRESSED, ELF compression header.
                compression = _unpack(endian + ("IIQQ" if wide else "III"), payload, 0)
                if compression[0] != 1:
                    raise ValueError("Unsupported ELF debug compression")
                yield "debug-strings" if strings else "debug", _inflate(payload[24 if wide else 12:], compression[2 if wide else 1])
            elif payload.startswith(b"ZLIB") and len(payload) >= 12:
                yield "debug-strings" if strings else "debug", _inflate(payload[12:], int.from_bytes(payload[4:12], "big"))
            elif name.startswith((b".debug_", b".zdebug_", b".gnu_debug")):
                yield "debug-raw-strings" if strings else "debug-raw", payload
    loads, dynamic = [], []
    program_fmt = endian + ("IIQQQQQQ" if wide else "IIIIIIII")
    if phnum > MAX_MEMBERS or (phnum and phsize < struct.calcsize(program_fmt)):
        raise ValueError("Invalid ELF program table")
    for index in range(phnum):
        entry = _unpack(program_fmt, data, phoff + index * phsize)
        kind = entry[0]
        offset, address, size = (entry[2], entry[3], entry[5]) if wide else (entry[1], entry[2], entry[4])
        if kind == 1:
            loads.append((address, offset, size))
        elif kind == 2:
            dynamic.append(_slice(data, offset, size))
    # Relocatable objects can carry a section-based dynamic table without segments.
    if not dynamic:
        dynamic = [_slice(data, item[4], item[5]) for item in sections if item[1] == 6]
    for table in dynamic:
        entries, string_address, string_size = [], None, None
        step, fmt = (16, endian + "qQ") if wide else (8, endian + "iI")
        for offset in range(0, len(table), step):
            tag, value = _unpack(fmt, table, offset)
            if tag == 0:
                break
            entries.append((tag, value))
            if tag == 5:
                string_address = value
            elif tag == 10:
                string_size = value
        if not any(tag in (1, 14, 15, 29) for tag, _ in entries):
            continue
        if string_address is None or string_size is None:
            raise ValueError("ELF loader string table is missing")
        strings = None
        for address, offset, size in loads:
            if address <= string_address < address + size:
                strings = _slice(data, offset + string_address - address, string_size)
                break
        if strings is None:
            for section in sections:
                if section[3] == string_address:
                    strings = _slice(data, section[4], string_size)
                    break
        if strings is None:
            raise ValueError("ELF loader string table cannot be resolved")
        for tag, value in entries:
            if tag in (1, 14, 15, 29):
                if value >= len(strings) or b"\0" not in strings[value:]:
                    raise ValueError("Invalid ELF loader string")
                yield "loader-name" if tag in (1, 14) else "loader-search", strings[value:].split(b"\0", 1)[0]


def _uleb(data, offset):
    value, shift = 0, 0
    while True:
        byte = _slice(data, offset, 1)[0]
        offset += 1
        value |= (byte & 127) << shift
        if not byte & 128:
            return value, offset
        shift += 7
        if shift >= 35:
            raise ValueError("Invalid WASM length")


def _wasm_sections(data):
    if data[:8] != b"\0asm\x01\0\0\0":
        raise ValueError("Unsupported WASM header")
    offset = 8
    while offset < len(data):
        kind, offset = data[offset], offset + 1
        size, offset = _uleb(data, offset)
        if kind > 13:
            raise ValueError("Invalid WASM section kind")
        if offset + size > len(data):
            raise ValueError("WASM section exceeds payload bounds")
        if kind == 0:
            name_size, start = _uleb(data, offset)
            if start + name_size > offset + size:
                raise ValueError("WASM custom section name exceeds bounds")
            name = data[start:start + name_size]
            yield name, data[start + name_size:offset + size]
        offset += size


def _private_debug_path(data):
    # Only callers that identified an actual DWARF string table use this inference.
    pattern = rb"(?<![A-Za-z0-9_./\\:-])(?:[A-Za-z]:[\\/]|/)[\x20-\x7e]{1,2048}(?=\x00|$)"
    for match in re.finditer(pattern, data):
        path = match.group().decode("ascii").replace("\\", "/")
        if os.path.normpath(path) not in ("/", "//") and not _under(path, VIRTUAL_ROOTS + SYSTEM_ROOTS):
            return True
    return False


class Scanner:
    def __init__(self, *, forbidden_prefixes=(), verified_digests=(), private_loader_paths=None):
        self.result = ScanResult()
        self.prefixes = tuple(_prefix_pattern(prefix) for prefix in (*default_prefixes(), *forbidden_prefixes))
        self.environment = environment_values()
        self.seen = {(digest, True, ()) for digest in verified_digests}
        self.binary_digests = set()
        self.private_loader_paths = private_loader_paths
        self.total = 0
        self.members = 0
        self._reported = set()

    def finding(self, label, category, detail):
        key = (label, category, detail)
        if key not in self._reported:
            self._reported.add(key)
            self.result.findings.append(Finding(*key))

    def content(self, data, label, *, infer_paths=True, permitted_paths=()):
        for category, detail in scan_content(data, environment=self.environment):
            self.finding(label, category, detail)
        for category in _path_categories(data, self.prefixes, infer_paths=infer_paths, permitted_paths=permitted_paths):
            self.finding(label, category, "Artifact contains a private build or source location")
        for text in _utf16_text(data):
            for category, detail in scan_content(text, environment=self.environment):
                self.finding(label, category, detail)
            for category in _path_categories(text, self.prefixes, infer_paths=infer_paths, permitted_paths=permitted_paths):
                self.finding(label, category, "Artifact contains a private UTF-16 source location")

    def name(self, name, label):
        for category, detail in scan_name(name):
            self.finding(label, category, detail)
        if CACHES.intersection(PurePosixPath(name).parts):
            self.finding(label, "build-cache", "Artifact contains a build cache or repository directory")
        self.content(os.fsencode(name), label)

    def member_name(self, name, label):
        self.members += 1
        if self.members > MAX_MEMBERS:
            raise ValueError("Artifact scan exceeds member limit")
        path = PurePosixPath(name)
        if not name or path.is_absolute() or ".." in path.parts or "\\" in name or "\0" in name:
            raise ValueError("Archive contains an unsafe member path")
        self.name(name, label)

    def link(self, name, target, label, *, hard=False):
        self.content(os.fsencode(target), label)
        target_path = PurePosixPath(target)
        parts = [] if hard else list(PurePosixPath(name).parent.parts)
        if target_path.is_absolute() or "\\" in target:
            raise ValueError("Artifact link leaves its package")
        for part in target_path.parts:
            if part == "..":
                if not parts:
                    raise ValueError("Artifact link leaves its package")
                parts.pop()
            elif part != ".":
                parts.append(part)

    def payload(self, data, label, name, depth=0):
        self.members += 1
        self.total += len(data)
        self.result.checked_files += 1
        if len(data) > MAX_FILE or self.total > MAX_TOTAL or self.members > MAX_MEMBERS or depth > MAX_DEPTH:
            raise ValueError("Artifact scan exceeds resource limits")
        self.name(name, label)
        # Hash each payload once; archives and identical embedded libraries share work.
        digest = hashlib.sha256(data).digest()
        binary = data.startswith(BINARY_MAGICS)
        infer_paths = not _authored_source(name) or binary
        permitted_paths = self.private_loader_paths.get(label, ()) if self.private_loader_paths else ()
        identity = (digest, infer_paths, permitted_paths)
        if identity in self.seen:
            return
        self.seen.add(identity)
        if binary and digest not in self.binary_digests:
            self.binary_digests.add(digest)
            self.result.unique_binaries += 1
        if data.startswith(b"!<arch>\n"):
            self.ar(data, label, depth)
        elif zipfile.is_zipfile(io.BytesIO(data)):
            with zipfile.ZipFile(io.BytesIO(data)) as archive:
                self.content(archive.comment, label)
                seen = set()
                for item in archive.infolist():
                    self.content(item.comment, label)
                    self.content(item.extra, label)
                    self.member_name(item.filename, label)
                    if item.filename in seen:
                        raise ValueError("Archive contains duplicate member paths")
                    seen.add(item.filename)
                    if item.is_dir():
                        continue
                    if item.file_size > MAX_FILE or item.flag_bits & 1:
                        raise ValueError("Archive has oversized or encrypted content")
                    mode = item.external_attr >> 16
                    value = archive.read(item)
                    if mode & 0o170000 == 0o120000:
                        self.link(item.filename, value.decode("utf-8"), label)
                    else:
                        self.payload(value, label + "!" + item.filename, item.filename, depth + 1)
        elif (data.startswith(b"\x1f\x8b") or data[257:262] == b"ustar"
              or name.endswith((".tar", ".tar.gz", ".tgz", ".tar.xz", ".tar.bz2"))):
            self.tar_or_gzip(data, label, name, depth)
        else:
            # Source fixtures and license histories are not build-location metadata.
            # Exact current-context paths and every sensitive-content rule still apply.
            self.content(data, label, infer_paths=infer_paths, permitted_paths=permitted_paths)
            if data.startswith(b"\x7fELF"):
                for kind, value in _elf_payloads(data):
                    if kind in ("debug", "debug-strings"):
                        self.total += len(value)
                        if self.total > MAX_TOTAL:
                            raise ValueError("Expanded debug sections exceed scan limits")
                    if kind in ("debug-strings", "debug-raw-strings") and _private_debug_path(value):
                        self.finding(label, "absolute-debug-path", "Debug string metadata contains a private source directory")
                    if kind not in ("debug-raw", "debug-raw-strings"):
                        self.content(value, label, permitted_paths=permitted_paths if kind == "loader-search" else ())
                    if kind == "loader-name" and (b"/" in value or b"\\" in value):
                        self.finding(label, "loader-dependency-path", "ELF dependency or SONAME contains a filesystem path")
                    elif kind == "loader-search":
                        for entry in value.split(b":"):
                            if not (entry in permitted_paths or entry.startswith((b"$ORIGIN/", b"${ORIGIN}/")) or entry in (b"$ORIGIN", b"${ORIGIN}")):
                                self.finding(label, "loader-search-path", "ELF loader search path is not package-relative")
            elif data.startswith(b"\0asm"):
                for section_name, value in _wasm_sections(data):
                    # The length-prefixed name can otherwise hide a leading path boundary.
                    self.content(section_name, label)
                    self.content(value, label)
                    debug = section_name in DEBUG_STRING_SECTIONS
                    if (debug or section_name in (b"sourceMappingURL", b"external_debug_info")) and _private_debug_path(value):
                        self.finding(label, "absolute-debug-path", "WASM metadata contains a private source directory")

    def tar_or_gzip(self, data, label, name, depth):
        if data.startswith(b"\x1f\x8b"):
            # gzip's optional original name and comment are public metadata too.
            flags, offset = _slice(data, 3, 1)[0], 10
            if flags & 4:
                size = int.from_bytes(_slice(data, offset, 2), "little")
                offset += 2 + size
                _slice(data, 10, offset - 10)
            for flag in (8, 16):
                if flags & flag:
                    end = data.find(b"\0", offset)
                    if end < 0:
                        raise ValueError("Unterminated gzip metadata")
                    self.content(data[offset:end], label)
                    offset = end + 1
        try:
            archive = tarfile.open(fileobj=io.BytesIO(data), mode="r:*")
        except tarfile.ReadError:
            if not data.startswith(b"\x1f\x8b") or name.endswith((".tgz", ".tar.gz", ".tar")):
                raise ValueError("Artifact is not a readable archive") from None
            with gzip.GzipFile(fileobj=io.BytesIO(data)) as stream:
                self.payload(stream.read(MAX_FILE + 1), label + "!gzip", name.removesuffix(".gz"), depth + 1)
            return
        with archive:
            seen = set()
            for item in archive:
                for key, value in item.pax_headers.items():
                    self.content((key + "=" + value).encode("utf-8"), label)
                self.member_name(item.name, label)
                if item.name in seen:
                    raise ValueError("Archive contains duplicate member paths")
                seen.add(item.name)
                if item.isdir():
                    continue
                if item.issym() or item.islnk():
                    self.link(item.name, item.linkname, label, hard=item.islnk())
                elif item.isfile():
                    if item.size > MAX_FILE:
                        raise ValueError("Archive member exceeds size limit")
                    with archive.extractfile(item) as stream:
                        self.payload(stream.read(), label + "!" + item.name, item.name, depth + 1)
                else:
                    raise ValueError("Archive contains a special file")

    def ar(self, data, label, depth):
        offset, long_names = 8, b""
        while offset < len(data):
            header = _slice(data, offset, 60)
            if header[58:] != b"`\n":
                raise ValueError("Invalid ar member header")
            size = int(header[48:58])
            value = _slice(data, offset + 60, size)
            name = header[:16].decode("ascii").strip()
            offset += 60 + size + size % 2
            if name == "//":
                long_names = value
                continue
            if name in ("/", "/SYM64/"):
                continue
            if name.startswith("#1/"):
                length = int(name[3:])
                name, value = _slice(value, 0, length).rstrip(b"\0").decode("utf-8"), value[length:]
            elif name.startswith("/") and name[1:].isdigit():
                start = int(name[1:])
                if start >= len(long_names):
                    raise ValueError("Invalid ar long member name")
                name = long_names[start:].split(b"/\n", 1)[0].decode("utf-8")
            else:
                name = name.removesuffix("/")
            if name.startswith("__.SYMDEF"):
                continue
            self.member_name(name, label)
            self.payload(value, label + "!" + name, name, depth + 1)

    def path(self, path):
        path = Path(path)
        if path.is_symlink():
            raise ValueError("Artifact root must not be a symbolic link")
        if path.is_dir():
            for item in sorted(path.rglob("*")):
                self.members += 1
                if self.members > MAX_MEMBERS:
                    raise ValueError("Artifact scan exceeds member limit")
                name = item.relative_to(path).as_posix()
                self.name(name, name)
                if item.is_symlink():
                    self.link(name, os.readlink(item), name)
                elif item.is_file():
                    self.read_file(item, name, name)
                elif not item.is_dir():
                    raise ValueError("Artifact directory contains a special file")
        elif path.is_file():
            self.read_file(path, path.name, path.name)
        else:
            raise ValueError("Artifact input must be a regular file or directory")
        return self.result

    def read_file(self, path, label, name):
        if path.stat().st_size > MAX_FILE:
            raise ValueError("Artifact file exceeds size limit")
        try:
            self.payload(path.read_bytes(), label, name)
        except (struct.error, zlib.error, zipfile.BadZipFile, tarfile.TarError) as error:
            raise ValueError("Artifact has malformed binary or archive content") from error


def scan_path(path, *, forbidden_prefixes=()):
    return Scanner(forbidden_prefixes=forbidden_prefixes).path(path)


def require_private(paths, *, forbidden_prefixes=()):
    scanner = Scanner(forbidden_prefixes=forbidden_prefixes)
    for path in paths:
        scanner.path(path)
    if scanner.result.findings:
        summary = "; ".join(f"{item.artifact}: {item.category}" for item in scanner.result.findings[:20])
        raise ValueError("Artifact privacy check failed: " + summary)
    return scanner.result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("paths", nargs="+", type=Path)
    parser.add_argument("--forbid-prefix", action="append", default=[])
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args()
    try:
        scanner = Scanner(forbidden_prefixes=args.forbid_prefix)
        for path in args.paths:
            scanner.path(path)
        if args.json:
            print(json.dumps(asdict(scanner.result), sort_keys=True))
        elif scanner.result.findings:
            for item in scanner.result.findings:
                print(f"{item.artifact}: {item.category}", file=sys.stderr)
        return int(bool(scanner.result.findings))
    except (OSError, ValueError, struct.error, zipfile.BadZipFile, tarfile.TarError, zlib.error) as error:
        parser.exit(1, f"Artifact privacy inspection failed ({type(error).__name__})\n")


if __name__ == "__main__":
    sys.exit(main())
