#!/usr/bin/env python3
"""Privacy contracts of native SDK recovery: what public caches get, and who can read a private checkpoint."""

import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.dont_write_bytecode = True
import gihon_history
import gihon_packages
import native_recovery


class Store:
    """The export side of one finished Gihon build: its manifest or checkpoint, without a Gihon program."""

    def __init__(self, directory, artifacts, failed):
        self.store = directory / "store"
        pin = "a" * 64
        record = self.store / ("checkpoints" if failed else "manifests") / f"{pin}.json"
        record.parent.mkdir(parents=True)
        record.write_text(json.dumps({"artifacts": artifacts}))
        gihon_history.remember(gihon_packages.history(self.store), pin, artifacts)
        self.exported = None

    def recover(self, pin, products, output):
        output.mkdir()

    def export(self, pin, products, output, checkpoint=False):
        self.exported = list(products)
        output.write_bytes(b"bundle")
        return {"digest": "b" * 64, "manifest": {}}


def artifact(*dependencies, commit=False):
    return {"dependencies": list(dependencies), "fingerprint": {"commit": "c" * 40} if commit else {}}


# A gate with preserved clients: the Go client and its captures must never leave through a public cache.
ARTIFACTS = {
    "compiled": artifact(), "payload_c": artifact("compiled"), "payload_go": artifact("payload_c"),
    "client_go": artifact("payload_go"), "check_go": artifact("client_go"), "go": artifact("payload_go", commit=True),
    "baseline": artifact("go", "check_go", commit=True), "replay_latest_go": artifact("payload_c"),
    "reports": artifact("payload_c"),
    # An allowlisted name never carries a private dependency along.
    "typescript_compiled": artifact("client_go"),
}


class PublicRecovery(unittest.TestCase):
    def send(self, failed, private):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            store = Store(directory, ARTIFACTS, failed)
            output = directory / "gihon.bundle"
            result = gihon_packages.send_completed(store, output, private)
            self.assertEqual(result["products"], sorted(store.exported or ()))
            self.assertEqual(output.exists(), bool(result["products"]))
            return result["products"]

    def test_public_transfer_holds_only_shared_build_products_of_a_passed_gate(self):
        self.assertEqual(self.send(failed=False, private=False), ["compiled", "payload_c", "payload_go"])
        self.assertEqual(self.send(failed=True, private=False), [])

    def test_private_transfer_recovers_every_finished_product(self):
        for failed in (False, True):
            self.assertEqual(self.send(failed, private=True), sorted(ARTIFACTS))

    def test_public_receive_refuses_private_products(self):
        arguments = ["gihon_packages.py", "receive", "--completed", "--transfer", "b" * 64, "--input", "bundle",
                     "--product", "client_go"]
        with mock.patch.object(sys, "argv", arguments), mock.patch.object(gihon_packages, "Gihon") as gihon:
            _, args = gihon_packages.parse_arguments()
            with self.assertRaisesRegex(ValueError, "Public recovery"):
                gihon_packages.execute(args, Path("."))
        gihon.return_value.receive.assert_not_called()


class GateDelivery(unittest.TestCase):
    def test_only_full_gate_recovers_and_delivers_the_private_baseline(self):
        for full in (False, True):
            with self.subTest(full=full), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                output = directory / "output"
                gihon = mock.Mock()

                def recover(pin, products, destination):
                    self.assertEqual(pin, "a" * 64)
                    self.assertEqual(products, ("c", "reports", *(("baseline",) if full else ())))
                    for product in products:
                        target = destination / product
                        if product == "c":
                            target.parent.mkdir(parents=True, exist_ok=True)
                            target.write_bytes(b"package")
                            continue
                        target.mkdir(parents=True)
                        for name in gihon_packages.inputs.BASELINE if product == "baseline" else gihon_packages.inputs.REPORTS:
                            (target / name).write_text(name)

                gihon.recover.side_effect = recover
                build = {"digest": "a" * 64, "built": [], "diagnostics": {}}
                with mock.patch.object(gihon_packages, "name_packages", return_value={"c": {}}):
                    result = gihon_packages.deliver(gihon, build, output, languages=("c",), full=full)
                self.assertEqual(json.loads((output / "result.json").read_text()), result)
                self.assertTrue(all((output / name).is_file() for name in gihon_packages.inputs.REPORTS))
                for name in gihon_packages.inputs.BASELINE:
                    self.assertEqual((output / name).exists(), full)
                    if full:
                        self.assertEqual((output / name).stat().st_mode & 0o777, 0o600)


class CheckpointContext(unittest.TestCase):
    ENVIRONMENT = {"GITHUB_REPOSITORY": "reyamira/terminal-engine", "GITHUB_REF": "refs/heads/main",
                   "TRUSTED_MAIN": "true", "GITHUB_RUN_ID": "1", "GITHUB_SHA": "d" * 40,
                   "REQUEST": '{"artifact":"ci-plan-1"}', "SLOT": "clients"}

    def test_only_the_trusted_main_job_has_a_checkpoint_context(self):
        with mock.patch.dict(os.environ, self.ENVIRONMENT, clear=True):
            native_recovery.context()
        for name, value in (("TRUSTED_MAIN", "false"), ("GITHUB_REF", "refs/heads/topic"),
                            ("GITHUB_REPOSITORY", "fork/terminal-engine"), ("REQUEST", "")):
            with mock.patch.dict(os.environ, {**self.ENVIRONMENT, name: value}, clear=True):
                with self.assertRaises(ValueError, msg=name):
                    native_recovery.context()


@unittest.skipUnless(importlib.util.find_spec("cryptography"), "cryptography is installed only where checkpoints run")
class CheckpointCipher(unittest.TestCase):
    def test_only_the_same_key_and_job_open_an_unchanged_checkpoint(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            plain, sealed = directory / "plain", directory / "sealed"
            plain.write_bytes(os.urandom(3 * native_recovery.CHUNK // 2))
            key = os.urandom(32)
            native_recovery.seal(plain, sealed, key, b"job")
            self.assertNotIn(plain.read_bytes()[:64], sealed.read_bytes())
            native_recovery.unseal(sealed, directory / "opened", key, b"job")
            self.assertEqual((directory / "opened").read_bytes(), plain.read_bytes())

            changed = directory / "changed"
            data = bytearray(sealed.read_bytes())
            data[len(data) // 2] ^= 1
            changed.write_bytes(data)
            for source, secret, aad in ((changed, key, b"job"), (sealed, os.urandom(32), b"job"),
                                        (sealed, key, b"other job")):
                with self.assertRaises(Exception):
                    native_recovery.unseal(source, directory / "rejected", secret, aad)
                self.assertFalse((directory / "rejected").exists())


if __name__ == "__main__":
    unittest.main()
