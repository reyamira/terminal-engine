"""Fast deployment-policy checks. No relay process, network, or systemd is used."""

from contextlib import redirect_stdout
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
import uuid

spec = importlib.util.spec_from_file_location("relay_manage", Path(__file__).with_name("manage.py"))
manage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(manage)


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        old_umask = os.umask(0o077)
        self.addCleanup(os.umask, old_umask)
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.state = manage.state_directory(self.root / "state")

    def release(self, endpoints, state=None):
        state = state or self.state
        release = uuid.uuid4().hex
        directory = state / "releases" / release
        directory.mkdir(mode=0o700)
        manage.write_json(directory / "relay.json", {
            "approved": endpoints, "http_bind": "127.0.0.1:8080", "https_bind": "127.0.0.1:8443",
        })
        return release

    def test_staging_snapshots_acme_symlinks_and_keeps_private_key_private(self):
        certificate = self.root / "fullchain.pem"
        certificate.write_text("-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n")
        key = self.root / "key.pem"
        key.write_bytes(b"private-key-snapshot")
        key.chmod(0o600)
        link = self.root / "privkey.pem"
        link.symlink_to(key.name)
        config = self.root / "relay.json"
        config.write_text(json.dumps({"certificate": certificate.name, "private_key": link.name,
                                      "approved": [], "enabled": True}))
        with patch.object(manage, "preflight"):
            release = manage.stage(self.state, "device", config, "https://relay.test/healthz")
        key.write_bytes(b"renewed-key")
        directory = manage.release_path(self.state, release)
        self.assertEqual((directory / "relay.key").read_bytes(), b"private-key-snapshot")
        self.assertEqual((directory / "relay.key").stat().st_mode & 0o777, 0o600)
        self.assertEqual(manage.read_json(directory / "relay.json")["private_key"], "relay.key")

    def test_private_key_permissions_and_release_traversal_fail_closed(self):
        path = self.root / "public-key.pem"
        path.write_bytes(b"key")
        path.chmod(0o640)
        with self.assertRaisesRegex(ValueError, "group or other"):
            manage.read_file(path, private=True)
        for release in ("../outside", "f" * 31, "/" * 32, "F" * 32):
            with self.assertRaises(ValueError):
                manage.release_path(self.state, release)

    def test_probe_rejects_plaintext_credentials_redirect_targets_and_zero_port(self):
        for url in ("http://relay.test/healthz", "https://secret@relay.test/healthz",
                    "https://relay.test/healthz?token=secret", "https://relay.test/other",
                    "https://relay.test:0/healthz", "https://relay.test/healthz#fragment"):
            with self.assertRaises(ValueError):
                manage.validate_url(url)

    def test_probe_cannot_confirm_another_relays_certificate(self):
        directory = self.state / "probe"
        directory.mkdir()
        manage.write_json(directory / "deployment.json", {
            "probe_url": "https://relay.test/healthz", "custom_ca": False,
            "certificate_sha256": "not-the-live-certificate",
        })
        connection = Mock()
        connection.sock.getpeercert.return_value = b"another-relay-certificate"
        with patch.object(manage.http.client, "HTTPSConnection", return_value=connection):
            with self.assertRaisesRegex(ValueError, "different certificate"):
                manage.probe(directory)
        connection.request.assert_not_called()
        connection.close.assert_called_once()

    def test_rollback_cannot_restore_revoked_admission(self):
        old = self.release(["approved", "revoked"])
        revoked = self.release(["approved"])
        manage.check_rollback(self.state, old, revoked)
        with self.assertRaisesRegex(ValueError, "restore admission"):
            manage.check_rollback(self.state, revoked, old)

    def test_failed_revocation_never_reactivates_previous_policy(self):
        old = self.release(["approved", "revoked"])
        target = self.release(["approved"])
        manage.activate(self.state, old)
        child = Mock()
        child.health.return_value = {"generation": 1}
        with patch.object(manage, "preflight"), patch.object(manage, "probe", side_effect=OSError("unreachable")):
            with self.assertRaisesRegex(ValueError, "relay stopped"):
                manage.apply_release(self.state, "device", child, target, old)
        self.assertEqual(manage.current(self.state), target)
        self.assertEqual(manage.read_json(self.state / "pending.json"), {"old": old, "new": target})
        child.stop.assert_called_once()
        with self.assertRaisesRegex(ValueError, "restore admission"):
            manage.check_rollback(self.state, target, old)

    def test_failed_tls_rotation_restores_previous_configuration(self):
        old = self.release(["approved"])
        target = self.release(["approved"])
        manage.activate(self.state, old)
        child = Mock()
        child.health.return_value = {"generation": 1}
        with patch.object(manage, "preflight"), patch.object(manage, "probe", side_effect=[OSError("expired"), None]):
            with self.assertRaisesRegex(ValueError, "previous configuration restored"):
                manage.apply_release(self.state, "device", child, target, old)
        self.assertEqual(manage.current(self.state), old)
        self.assertFalse((self.state / "pending.json").exists())
        child.stop.assert_not_called()

    def test_stale_deploy_does_not_change_current_release(self):
        old = self.release(["approved"])
        target = self.release(["approved"])
        manage.activate(self.state, target)
        with self.assertRaisesRegex(ValueError, "Active release changed"):
            manage.apply_release(self.state, "device", Mock(), old, old)
        self.assertEqual(manage.current(self.state), target)
        self.assertFalse((self.state / "pending.json").exists())

    def test_offline_recovery_cannot_clear_a_revocation_by_restoring_old_release(self):
        old = self.release(["approved", "revoked"])
        target = self.release(["approved"])
        manage.activate(self.state, target)
        manage.pending(self.state, old, target)
        with patch.object(manage, "preflight"), patch.object(manage.sys, "argv", [
                "manage.py", "recover", str(self.state), old]):
            with self.assertRaisesRegex(ValueError, "restore admission"):
                manage.main()
        self.assertTrue((self.state / "pending.json").exists())
        with patch.object(manage, "preflight"), patch.object(manage.sys, "argv", [
                "manage.py", "recover", str(self.state), target]), redirect_stdout(io.StringIO()):
            manage.main()
        self.assertEqual(manage.current(self.state), target)
        self.assertFalse((self.state / "pending.json").exists())

    def test_offline_renewal_validates_before_activation_and_keeps_policy(self):
        old = self.release(["approved"])
        directory = manage.release_path(self.state, old)
        manage.write_json(directory / "deployment.json", {
            "probe_url": "https://relay.test/healthz", "custom_ca": True,
        })
        (directory / "ca.crt").write_bytes(b"trust-snapshot")
        target = self.release(["approved"])
        manage.activate(self.state, old)
        with patch.object(manage, "stage", return_value=target) as stage, \
                patch.object(manage, "validate_tls", side_effect=ValueError("expired")), \
                patch.object(manage, "control") as control:
            with self.assertRaisesRegex(ValueError, "expired"):
                manage.renew(self.state, "device", "new.crt", "new.key", offline=True)
        self.assertEqual(manage.current(self.state), old)
        self.assertFalse((self.state / "pending.json").exists())
        control.assert_not_called()
        stage.assert_called_once_with(
            self.state, "device", directory / "relay.json", "https://relay.test/healthz",
            directory / "ca.crt", "new.crt", "new.key")
        with patch.object(manage, "stage", return_value=target), \
                patch.object(manage, "validate_tls") as validate, \
                patch.object(manage, "control") as control:
            result = manage.renew(self.state, "device", "new.crt", "new.key", offline=True)
        validate.assert_called_once_with(manage.release_path(self.state, target))
        self.assertEqual(result, {"release": target, "offline": True})
        self.assertEqual(manage.current(self.state), target)
        self.assertEqual(manage.read_json(self.state / "previous.json"), {"release": old})
        self.assertFalse((self.state / "pending.json").exists())
        control.assert_not_called()

    def test_offline_renewal_rejects_running_supervisor_and_pending_recovery(self):
        old = self.release(["approved"])
        manage.activate(self.state, old)
        with manage.exclusive(self.state), patch.object(manage, "stage") as stage:
            with self.assertRaisesRegex(ValueError, "in use"):
                manage.renew(self.state, "device", "new.crt", "new.key", offline=True)
        stage.assert_not_called()
        manage.pending(self.state, old, old)
        with patch.object(manage, "stage") as stage:
            with self.assertRaisesRegex(ValueError, "recovery before renewal"):
                manage.renew(self.state, "device", "new.crt", "new.key", offline=True)
        stage.assert_not_called()
        self.assertEqual(manage.current(self.state), old)
        self.assertTrue((self.state / "pending.json").exists())

    def test_online_renewal_uses_acknowledged_apply_without_offline_fallback(self):
        old = self.release(["approved"])
        target = self.release(["approved"])
        manage.activate(self.state, old)
        with patch.object(manage, "renewal_release", return_value=(old, target)), \
                patch.object(manage, "control", side_effect=ConnectionRefusedError) as control:
            with self.assertRaises(ConnectionRefusedError):
                manage.renew(self.state, "device", "new.crt", "new.key")
        control.assert_called_once_with(
            self.state, {"op": "apply", "release": target, "expected": old})
        self.assertEqual(manage.current(self.state), old)
        self.assertFalse((self.state / "pending.json").exists())

    def test_fleet_revocation_quarantines_stale_nodes_without_rolling_back(self):
        entries = []
        old_ids = {}
        for index in range(3):
            state = manage.state_directory(self.root / f"node-{index}")
            old = self.release(["approved", "revoked"], state)
            target = self.release(["approved"], state)
            old_ids[state] = old
            entries.append({"state": str(state), "release": target})
        manifest = self.root / "fleet.json"
        manifest.write_text(json.dumps(entries))
        calls = []

        def control(state, request):
            calls.append((state, request["op"]))
            if request["op"] == "status":
                return {"release": old_ids[state]}
            if request["op"] == "apply" and state.name == "node-1":
                raise OSError("node lost")
            return {"healthy": True}

        with patch.object(manage, "control", side_effect=control):
            with self.assertRaisesRegex(ValueError, "Fleet revocation failed"):
                manage.fleet(manifest)
        self.assertEqual([state.name for state, op in calls if op == "quarantine"], ["node-1", "node-2"])
        self.assertFalse(any(op == "rollback" for _, op in calls))

    def test_fleet_rotation_restores_changed_nodes_after_failure(self):
        entries = []
        old_ids = {}
        for index in range(2):
            state = manage.state_directory(self.root / f"node-{index}")
            old_ids[state] = self.release(["approved"], state)
            entries.append({"state": str(state), "release": self.release(["approved"], state)})
        manifest = self.root / "fleet.json"
        manifest.write_text(json.dumps(entries))
        calls = []

        def control(state, request):
            calls.append((state, request["op"]))
            if request["op"] == "status":
                return {"release": old_ids[state]}
            if request["op"] == "apply" and state.name == "node-1":
                raise OSError("node lost")
            return {}

        with patch.object(manage, "control", side_effect=control):
            with self.assertRaisesRegex(ValueError, "Fleet deployment failed"):
                manage.fleet(manifest)
        self.assertEqual([state.name for state, op in calls if op == "rollback"], ["node-1", "node-0"])
        self.assertFalse(any(op == "quarantine" for _, op in calls))


if __name__ == "__main__":
    unittest.main()
