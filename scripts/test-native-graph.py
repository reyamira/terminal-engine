"""Check native SDK cache boundaries and header identity without compiling or downloading."""

import contextlib
import io
import json
import os
from pathlib import Path
import tempfile
import tarfile
from types import SimpleNamespace
import unittest
from unittest import mock

import gihon_native_inputs as inputs
import node_headers
import native_stages
from package_files import ROOT
from products import CLIENTS


def selected(products, *names):
    found, pending = set(), list(names)
    while pending:
        name = pending.pop()
        if name not in found:
            found.add(name)
            pending.extend(products[name].dependencies)
    return found


class NativeScheduling(unittest.TestCase):
    def declarations(self, **options):
        return inputs.declarations(ROOT, {}, False, False, True, files=(), **options)

    def test_packaging_does_not_wait_for_compatibility_or_fixture_compilation(self):
        products = self.declarations()
        for language in CLIENTS:
            with self.subTest(language=language):
                needed = selected(products, language)
                self.assertIn('compiled', needed)
                self.assertFalse({'compatibility', 'fixtures', 'decoder', 'baseline'} & needed)
        self.assertEqual(set(products['compiled'].outputs), {inputs.LIBRARY, 'schema.json', 'record.tar'})

    def test_one_wrapper_does_not_require_other_language_toolchains(self):
        products = self.declarations(languages=('python',))
        needed = selected(products, 'routine')
        self.assertTrue({'abi', 'privacy', 'decoder', 'check_c', 'verify_c',
                         'check_python', 'verify_python', 'compatibility', 'fixtures'} <= needed)
        for language in set(CLIENTS) - {'c', 'python'}:
            self.assertNotIn('client_' + language, needed)
            self.assertNotIn('payload_' + language, needed)
        tools = {tool for name in needed for tool in products[name].tools}
        self.assertFalse({'node', 'npm', 'java', 'kotlinc', 'swift', 'dotnet', 'go'} & tools)
        self.assertFalse({'baseline', 'upgrades', 'stress', 'stress_sanitized'} & needed)

    def test_release_and_lifecycle_selection_keep_long_stress(self):
        routine = self.declarations(stress=True)
        self.assertTrue({'stress', 'stress_sanitized'} <= selected(routine, 'routine'))
        full = self.declarations(languages=('python',))
        self.assertTrue({'stress', 'stress_sanitized', 'upgrades',
                         *(f'verify_{language}' for language in CLIENTS)} <= selected(full, 'baseline'))

    def test_preserved_clients_do_not_expand_the_routine_language_selection(self):
        products = inputs.declarations(ROOT, {'latest': ('a' * 64, ('kotlin',))}, False, False, True,
                                       files=(), languages=('python',))
        needed = selected(products, 'routine')
        self.assertIn('check_python', needed)
        self.assertNotIn('client_kotlin', needed)
        self.assertIn('replay_latest_kotlin', selected(products, 'baseline'))


class RoutineReceipt(unittest.TestCase):
    def test_checked_package_identity_is_logged_without_an_output_artifact(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            package, output = directory / 'c.tar.gz', directory / 'routine'
            record = {'version': '2.0.0', 'features': ['local']}
            payload = json.dumps(record).encode()
            with tarfile.open(package, 'w:gz') as archive:
                member = tarfile.TarInfo('sdk/BUILD.json')
                member.size = len(payload)
                archive.addfile(member, io.BytesIO(payload))
            log = io.StringIO()
            with mock.patch.dict(os.environ, {'GIHON_DEP_c': str(package), 'GIHON_OUTPUT': str(output)}):
                with contextlib.redirect_stdout(log):
                    native_stages.routine(SimpleNamespace(languages=('c',)), directory)
            self.assertFalse(output.exists())
            self.assertEqual(json.loads(log.getvalue()), {'packages': {'c': {
                'sha256': native_stages.native_package.sha256(package), 'build': record}}})


class NodeHeaderIdentity(unittest.TestCase):
    def test_in_place_header_changes_invalidate_identity(self):
        with tempfile.TemporaryDirectory() as directory:
            headers = Path(directory)
            (headers / 'node_api.h').write_text('#include "js_native_api.h"\n')
            nested = headers / 'js_native_api.h'
            nested.write_text('first')
            first = node_headers.content_digest(headers)
            nested.write_text('second')
            changed = node_headers.content_digest(headers)
            self.assertNotEqual(first, changed)
            nested.rename(headers / 'renamed.h')
            self.assertNotEqual(changed, node_headers.content_digest(headers))

    def test_installed_header_links_include_target_content_and_reject_cycles(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            headers, system = root / 'node', root / 'system'
            headers.mkdir()
            system.mkdir()
            (headers / 'node_api.h').write_text('api')
            (system / 'v8.h').write_text('first')
            (headers / 'v8').symlink_to(system, target_is_directory=True)
            first = node_headers.content_digest(headers)
            (system / 'v8.h').write_text('second')
            self.assertNotEqual(first, node_headers.content_digest(headers))
            (system / 'cycle').symlink_to(headers, target_is_directory=True)
            with self.assertRaisesRegex(ValueError, 'cycle'):
                node_headers.content_digest(headers)


if __name__ == '__main__':
    unittest.main()
