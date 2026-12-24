"""Guard repository settings from ambiguous approval and workflow trust regressions."""

import copy
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import repository_policy as policy


class RepositoryProtection(unittest.TestCase):
    def test_ruleset_comparison_rejects_bypasses_and_removed_rules(self):
        expected = {"enforcement": "active", "bypass_actors": [], "rules": [
            {"type": "deletion"}, {"type": "non_fast_forward"}]}
        self.assertTrue(policy.contains({**expected, "id": 7}, expected))
        self.assertFalse(policy.contains({**expected, "bypass_actors": [{"actor_id": 5}]}, expected))
        self.assertFalse(policy.contains({**expected, "rules": [{"type": "deletion"}]}, expected))
        self.assertFalse(policy.contains({**expected, "enforcement": "evaluate"}, expected))

    def test_action_check_rejects_mutable_unapproved_and_escaping_references(self):
        sha = "a" * 40
        allowed = {"actions/checkout@" + sha}
        for action in ("actions/checkout@v4", "attacker/checkout@" + sha,
                       "./.github/../secrets", "docker://example/tool:latest"):
            document = {"permissions": {}, "jobs": {"a": {"steps": [{"uses": action}]}}}
            self.assertTrue(policy.workflow_errors(document, "test", allowed))
        step = {"uses": "actions/checkout@" + sha, "with": {"persist-credentials": "false"}}
        document = {"permissions": {"contents": "read"}, "jobs": {"a": {"steps": [step]}}}
        self.assertEqual(policy.workflow_errors(document, "test", allowed), [])
        del step["with"]
        self.assertTrue(policy.workflow_errors(document, "test", allowed))

    def test_yaml_rejects_duplicate_keys_without_boolean_on_confusion(self):
        document = policy.parse_workflow("on:\n  push:\npermissions: {}\n")
        self.assertIn("on", document)
        with self.assertRaisesRegex(ValueError, "duplicate"):
            policy.parse_workflow("permissions: {}\npermissions: write-all\n")
        with self.assertRaises(ValueError):
            policy.parse_workflow("!!python/object/apply:os.system ['exit 0']")

    def test_gate_rejects_suppressed_or_failure_allowed_checks(self):
        gate = {"name": "CI integration", "job": "integration"}
        document = {"on": {"pull_request": {}, "push": {}, "merge_group": {}},
                    "jobs": {"integration": {"name": gate["name"], "if": "${{ always() }}",
                                             "needs": ["plan"], "steps": [{"run": "check"}]}}}
        self.assertEqual(policy.gate_errors(document, gate), [])
        changed = copy.deepcopy(document)
        changed["on"]["push"]["paths-ignore"] = ["docs/**"]
        self.assertTrue(policy.gate_errors(changed, gate))
        changed = copy.deepcopy(document)
        changed["jobs"]["integration"]["continue-on-error"] = "true"
        self.assertTrue(policy.gate_errors(changed, gate))
        changed = copy.deepcopy(document)
        changed["jobs"]["integration"]["if"] = "success()"
        self.assertTrue(policy.gate_errors(changed, gate))

    def test_settings_apply_rejects_missing_stale_or_undeployed_approval_before_writes(self):
        config, pins = policy.load_config()
        state = {"tip": "a" * 40, "rulesets": [], "settings": {}}
        approved = policy.digest({"policy": config, "pins": pins})
        observed = policy.digest(state)
        with patch.object(policy, "api") as api:
            for policy_digest, state_digest in ((None, None), (approved, "0" * 64), ("0" * 64, observed)):
                with self.assertRaisesRegex(ValueError, "approval digests"):
                    policy.apply(config, pins, state, policy_digest, state_digest)
            api.assert_not_called()
        with patch.object(policy, "api") as api, patch.object(policy, "check", return_value=[]), \
                patch.object(policy, "deployment", side_effect=ValueError("not deployed")):
            with self.assertRaisesRegex(ValueError, "not deployed"):
                policy.apply(config, pins, state, approved, observed)
            api.assert_not_called()
        with patch.object(policy, "api") as api, patch.object(policy, "check", return_value=[]), \
                patch.object(policy, "deployment"), patch.object(policy, "observe", return_value={**state, "tip": "b" * 40}):
            with self.assertRaisesRegex(ValueError, "state changed"):
                policy.apply(config, pins, state, approved, observed)
            api.assert_not_called()

    def test_apply_preserves_action_scope_and_uses_bodyless_immutable_endpoint(self):
        config, pins = policy.load_config()
        settings = {**config["settings"], "actions/permissions": {
            **config["settings"]["actions/permissions"], "allowed_actions": "selected"}}
        state = {"tip": "a" * 40, "settings": settings, "rulesets": []}
        converged = {**state, "rulesets": config["rulesets"]}
        with patch.object(policy, "api") as api, patch.object(policy, "check", return_value=[]), \
                patch.object(policy, "deployment"), patch.object(policy, "observe", side_effect=[state, converged]):
            policy.apply(config, pins, state, policy.digest({"policy": config, "pins": pins}), policy.digest(state))
        api.assert_any_call("repos/" + config["repository"] + "/immutable-releases", "PUT")
        action_writes = [call for call in api.call_args_list
                         if call.args[0].endswith("/actions/permissions")]
        self.assertEqual(len(action_writes), 1)
        self.assertNotIn("allowed_actions", action_writes[0].args[2])
        self.assertFalse(any(call.args[0].endswith("/selected-actions") for call in api.call_args_list))

    def test_deployment_requires_gate_from_successful_current_main_push(self):
        config, pins = policy.load_config()
        tip = "a" * 40
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / ".github").mkdir()
            for name in (policy.POLICY_PATH, policy.PINS_PATH):
                (root / name).write_text("{}")
            responses = [
                {"encoding": "base64", "content": "e30="},
                {"encoding": "base64", "content": "e30="},
                {"id": 1, "path": config["gate"]["workflow"], "state": "active"},
            ]
            # A successful pull-request run cannot establish a main push gate.
            run = {"event": "pull_request", "head_sha": tip, "head_branch": "main", "conclusion": "success"}
            with patch.object(policy, "api", side_effect=responses), patch.object(policy, "pages", return_value=[run]):
                with self.assertRaisesRegex(ValueError, "current main lacks"):
                    policy.deployment(config, pins, {"tip": tip}, root)


if __name__ == "__main__":
    unittest.main()
