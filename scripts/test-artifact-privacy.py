#!/usr/bin/env python3
"""Fast privacy contracts for public binary and nested package payloads."""

import gzip
import io
from pathlib import Path
import struct
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile
import zlib

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from native_package import public_build_settings
import artifact_privacy as privacy


def elf(payload=b"", *, compressed=False, debug=False, loader=None, loader_tag=29, section_name=None):
    identity = b"\x7fELF\x02\x01\x01" + bytes(9)
    if loader is not None:
        strings = b"\0" + loader + b"\0"
        string_offset = 64 + 2 * 56 + 4 * 16
        size = string_offset + len(strings)
        header = struct.pack("<HHIQQQIHHHHHH", 3, 62, 1, 0, 64, 0, 0, 64, 56, 2, 0, 0, 0)
        load = struct.pack("<IIQQQQQQ", 1, 4, 0, 0x400000, 0, size, size, 4096)
        dynamic = struct.pack("<IIQQQQQQ", 2, 4, 176, 0x4000b0, 0, 64, 64, 8)
        entries = b"".join(struct.pack("<qQ", tag, value) for tag, value in
                           ((5, 0x400000 + string_offset), (10, len(strings)), (loader_tag, 1), (0, 0)))
        return identity + header + load + dynamic + entries + strings
    flags = 0
    if compressed:
        payload = struct.pack("<IIQQ", 1, 0, len(payload), 1) + zlib.compress(payload)
        flags = 0x800
    section_name = section_name or (b".debug_str" if debug or compressed else b".rodata")
    names = b"\0" + section_name + b"\0.shstrtab\0"
    header = struct.pack("<HHIQQQIHHHHHH", 1, 62, 1, 0, 0, 64, 0, 64, 0, 0, 64, 3, 2)
    section = struct.pack("<IIQQQQIIQQ", 1, 1, flags, 0, 256, len(payload), 0, 0, 1, 0)
    name_section = struct.pack("<IIQQQQIIQQ", len(section_name) + 2, 3, 0, 0,
                               256 + len(payload), len(names), 0, 0, 1, 0)
    return identity + header + bytes(64) + section + name_section + payload + names


def uleb(value):
    result = bytearray()
    while value > 127:
        result.append((value & 127) | 128)
        value >>= 7
    result.append(value)
    return bytes(result)


def wasm(payload):
    custom = uleb(10) + b".debug_str" + b"\0" + payload
    return b"\0asm\x01\0\0\0\0" + uleb(len(custom)) + custom


def zipped(entries):
    stream = io.BytesIO()
    with zipfile.ZipFile(stream, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for name, value in entries:
            archive.writestr(name, value)
    return stream.getvalue()


def tarred(entries):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w:gz") as archive:
        for name, value in entries:
            item = tarfile.TarInfo(name)
            item.size = len(value)
            archive.addfile(item, io.BytesIO(value))
    return stream.getvalue()


def ar(name, value):
    header = f"{name + '/':<16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(value):<10}`\n".encode()
    return b"!<arch>\n" + header + value + (b"\n" if len(value) % 2 else b"")


class ArtifactPrivacyTests(unittest.TestCase):
    def scan(self, data, name="artifact.bin", **kwargs):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / name
            path.write_bytes(data)
            return privacy.scan_path(path, **kwargs)

    def categories(self, data, **kwargs):
        return {item.category for item in self.scan(data, **kwargs).findings}

    def test_published_170_locations_fail_in_elf_and_wasm(self):
        # Public hosted-runner locations observed in the actual 1.7.0 assets.
        observed = (
            b"/home/runner/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/serde_json-1.0.157/src/raw.rs",
            b"/home/runner/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/hyper-1.13.1/src/proto/h1/decode.rs",
        )
        for source in observed:
            for binary in (elf(source), wasm(source)):
                with self.subTest(source=source, magic=binary[:4]):
                    self.assertIn("local-or-hosted-path", self.categories(binary))

    def test_compressed_elf_debug_cannot_hide_source_location(self):
        self.assertIn("local-or-hosted-path", self.categories(elf(b"/home/builder/src/private.c", compressed=True)))

    def test_public_build_metadata_omits_free_form_flags_and_keeps_typed_settings(self):
        private = "/private/build-machine/project"
        flags = {name: f"-ffile-prefix-map={private}=/terminal-engine -DAPI_TOKEN=private-value"
                 for name in ("CFLAGS", "CXXFLAGS", "RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS")}
        settings, supplied = public_build_settings({
            **flags, "CARGO_PROFILE_RELEASE_OPT_LEVEL": "0",
            "LIBGHOSTTY_VT_SYS_OPTIMIZE": "ReleaseFast", "TE_SDK_COMPAT_BUILD": "1",
        })
        self.assertEqual(settings, {"CARGO_PROFILE_RELEASE_OPT_LEVEL": "0",
                                   "LIBGHOSTTY_VT_SYS_OPTIMIZE": "ReleaseFast", "TE_SDK_COMPAT_BUILD": "1"})
        self.assertEqual(set(supplied), set(flags))
        self.assertNotIn(private, repr((settings, supplied)))
        self.assertNotIn("private-value", repr((settings, supplied)))

    def test_public_build_metadata_cannot_hide_compatibility_mode(self):
        self.assertNotIn("TE_SDK_COMPAT_BUILD", public_build_settings({"TE_SDK_COMPAT_BUILD": "0"})[0])
        self.assertEqual(public_build_settings({"TE_SDK_COMPAT_BUILD": "1"})[0]["TE_SDK_COMPAT_BUILD"], "1")
        with self.assertRaises(ValueError):
            public_build_settings({"TE_SDK_COMPAT_BUILD": "unexpected"})

    def test_length_prefixed_unknown_wasm_custom_section_cannot_hide_leading_path(self):
        custom = b"\x01x/home/runner/build/source.rs"
        binary = b"\0asm\x01\0\0\0\0" + uleb(len(custom)) + custom
        self.assertIn("local-or-hosted-path", self.categories(binary))

    def test_unknown_absolute_compilation_directories_fail_in_debug_metadata(self):
        for binary in (elf(b"/unusual/private-build\0", debug=True),
                       elf(b"/unusual/private-build\0", compressed=True),
                       wasm(b"/unusual/private-build\0")):
            with self.subTest(magic=binary[:4]):
                self.assertIn("absolute-debug-path", self.categories(binary))

    def test_debug_opcodes_do_not_become_source_directories(self):
        # These are real rejected byte runs from a Go cgo .debug_info section.
        opcodes = b"/B\0/%D\0/rE\0/.\0"
        self.assertFalse(self.scan(elf(opcodes, section_name=b".debug_info")).findings)
        roots = b"/.\0/_/GOROOT/src/runtime/cgo\0/tmp/go-build\0"
        self.assertFalse(self.scan(elf(roots, debug=True)).findings)
        self.assertIn("local-or-hosted-path", self.categories(elf(b"/home/builder/src/private.c", section_name=b".debug_info")))

    def test_private_swift_runtime_allowance_stays_file_scoped(self):
        runtimes = (b"/usr/lib/swift/linux", b"/usr/lib/swift/usr/lib/swift/linux", b"/usr/share/swift/usr/lib/swift/linux",
                    b"/opt/hostedtoolcache/swift-Ubuntu/6.2.1/x64/usr/lib/swift/linux")
        for runtime in runtimes:
            with self.subTest(runtime=runtime):
                binary = elf(loader=runtime)
                self.assertIn("loader-search-path", self.categories(binary))
                scanner = privacy.Scanner(private_loader_paths={"bin/DeviceProof": (runtime,)})
                scanner.payload(binary, "bin/DeviceProof", "bin/DeviceProof")
                self.assertFalse(scanner.result.findings)
                scanner.payload(binary, "bin/unrelated", "bin/unrelated")
                self.assertIn("loader-search-path", {item.category for item in scanner.result.findings})
                self.assertEqual(scanner.result.unique_binaries, 1)
                scanner = privacy.Scanner(private_loader_paths={"bin/DeviceProof": (runtime,)})
                scanner.payload(elf(loader=runtime + b"/private"), "bin/DeviceProof", "bin/DeviceProof")
                self.assertTrue(scanner.result.findings)

    def test_sectionless_dynamic_loader_paths_are_checked(self):
        cases = ((b"/unusual/private/lib", 29, "loader-search-path"),
                 (b"/unusual/private/libname.so", 1, "loader-dependency-path"),
                 (b"/unusual/private/libname.so", 14, "loader-dependency-path"))
        for value, tag, category in cases:
            with self.subTest(tag=tag):
                self.assertIn(category, self.categories(elf(loader=value, loader_tag=tag)))
        self.assertFalse(self.scan(elf(loader=b"$ORIGIN/../lib")).findings)
        self.assertFalse(self.scan(elf(loader=b"libc.so.6", loader_tag=1)).findings)

    def test_public_virtual_paths_and_system_runtime_paths_remain_valid(self):
        sources = [root.encode() + b"/src/source.rs" for root in privacy.VIRTUAL_ROOTS]
        payload = b"\0".join([*sources, b"/usr/include/stdio.h", b"/usr/lib/libc.so.6",
                               b"/tmp/.X11-unix/X0", b"https://example.org/source.rs", b"/worker"])
        self.assertFalse(self.scan(elf(payload)).findings)

    def test_explicit_prefix_matches_directory_boundaries(self):
        prefix = "/unusual/build"
        self.assertIn("local-build-prefix", self.categories(b"/unusual/build/output.bin", forbidden_prefixes=[prefix]))
        for payload in (b"/unusual/builder", b"/unusual/building.rs", b"https://example.org/unusual/build/file"):
            with self.subTest(payload=payload):
                self.assertNotIn("local-build-prefix", self.categories(payload, forbidden_prefixes=[prefix]))
        self.assertNotIn("local-build-prefix", self.categories(b"/worker", forbidden_prefixes=["/work"]))

    def test_windows_source_paths_in_managed_and_native_payloads(self):
        path = "C:\\Users\\builder\\checkout\\source.cpp"
        for encoding in ("utf-8", "utf-16-le", "utf-16-be"):
            for magic in (b"MZ", b"\xcf\xfa\xed\xfe"):
                with self.subTest(encoding=encoding, magic=magic):
                    self.assertTrue(self.scan(magic + b"\0\0" + path.encode(encoding) + b"\0\0").findings)

    def test_nested_public_distribution_formats_and_deduplication(self):
        library = elf(b"/home/runner/build/private.c")
        archive = tarred([("native.jar", zipped([("lib/libengine.so", library)])),
                          ("python.whl", zipped([("engine/libengine.so", library)])),
                          ("engine.nupkg", zipped([("runtimes/linux/native/libengine.so", library)])),
                          ("libengine.a", ar("object.o", library)),
                          ("browser.tgz", tarred([("package/engine.wasm", wasm(b"/home/runner/build/browser.rs"))]))])
        result = self.scan(archive, name="release.tar.gz")
        self.assertEqual(result.unique_binaries, 2)
        self.assertTrue(any("engine.wasm" in item.artifact for item in result.findings))
        self.assertEqual(sum(item.category == "local-or-hosted-path" for item in result.findings), 2)

    def test_require_private_shares_deduplication_across_packages(self):
        with tempfile.TemporaryDirectory() as directory:
            paths = []
            for name in ("a.whl", "b.jar"):
                path = Path(directory) / name
                path.write_bytes(zipped([("libengine.so", elf(b"/cargo/src/public.rs"))]))
                paths.append(path)
            result = privacy.require_private(paths)
            self.assertEqual(result.unique_binaries, 1)

    def test_file_uri_unc_and_gzip_metadata_are_checked(self):
        for path in (b"file:///home/builder/checkout/source.rs", b"\\\\buildhost\\private\\source.rs"):
            with self.subTest(path=path):
                self.assertIn("local-or-hosted-path", self.categories(path))
        compressed = gzip.compress(b"public")
        named = compressed[:3] + bytes([compressed[3] | 8]) + compressed[4:10]
        named += b"/home/builder/checkout/output\0" + compressed[10:]
        self.assertTrue(self.scan(named, name="artifact.gz").findings)

    def test_environment_build_prefixes_are_directory_scoped(self):
        with patch.dict("os.environ", {"CARGO_HOME": "/unusual/cargo-cache"}):
            self.assertIn("local-build-prefix", self.categories(b"/unusual/cargo-cache/src/build.log"))
            self.assertNotIn("local-build-prefix", self.categories(b"/unusual/cargo-cache-backup/notice"))

    def test_source_fixtures_and_notice_history_do_not_bless_binary_content(self):
        source = b'let fixture = "/home/example/src/private.c";'
        self.assertFalse(self.scan(source, name="source.rs").findings)
        self.assertFalse(self.scan(source, name="LICENSE").findings)
        self.assertTrue(self.scan(source, name="BUILD.json").findings)
        archive = zipped([("source.rs", source), ("opaque.bin", source)])
        self.assertTrue(self.scan(archive, name="package.zip").findings)
        exact = self.scan(source, name="source.rs", forbidden_prefixes=["/home/example"])
        self.assertIn("local-build-prefix", {item.category for item in exact.findings})

    def test_failure_does_not_disclose_matching_values(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "private.wasm"
            path.write_bytes(wasm(b"/home/private-person/checkout/source.rs"))
            with self.assertRaises(ValueError) as caught:
                privacy.require_private([path])
            self.assertNotIn("private-person", str(caught.exception))

    def test_malformed_binaries_fail_closed(self):
        for binary in (b"\x7fELF", b"\0asm\x01\0\0\0\0\x7f", b"!<arch>\nshort"):
            with self.subTest(magic=binary[:4]), self.assertRaises((ValueError, struct.error)):
                self.scan(binary)

    def test_archive_path_traversal_and_escaping_links_fail_closed(self):
        with self.assertRaises(ValueError):
            self.scan(zipped([("../outside", b"public")]), name="package.zip")
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode="w:gz") as archive:
            item = tarfile.TarInfo("lib/escape")
            item.type, item.linkname = tarfile.SYMTYPE, "../../outside"
            archive.addfile(item)
        with self.assertRaises(ValueError):
            self.scan(stream.getvalue(), name="package.tar.gz")

    def test_member_count_and_expansion_limits_fail_closed(self):
        with patch.object(privacy, "MAX_MEMBERS", 2), self.assertRaises(ValueError):
            self.scan(zipped([("a/", b""), ("b/", b""), ("c/", b"")]), name="package.zip")
        archive = gzip.compress(b"a" * 100)
        with patch.object(privacy, "MAX_FILE", len(archive) + 1), self.assertRaises(ValueError):
            self.scan(archive, name="payload.gz")


if __name__ == "__main__":
    unittest.main()
