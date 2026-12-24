#!/usr/bin/env python3
"""Check workflow trust, inspect GitHub settings, or apply explicitly approved protection.

`check` is offline. `plan` uses metadata GET requests only. `apply` is opt-in and
requires both plan digests plus a successful current-main integration gate.
"""

import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
POLICY_PATH = ".github/repository-policy.json"
PINS_PATH = ".github/action-pins.json"
SHA = re.compile(r"[0-9a-f]{40}")


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def load_config(root=ROOT):
    policy = json.loads((root / POLICY_PATH).read_text())
    pins = json.loads((root / PINS_PATH).read_text())
    if policy.get("schema") != 1 or pins.get("schema") != 1:
        raise ValueError("unsupported repository policy schema")
    for pin in pins["pins"]:
        if not SHA.fullmatch(pin["sha"]) or not re.fullmatch(r"[\w.-]+/[\w.-]+", pin["repository"]):
            raise ValueError("invalid action pin")
    return policy, pins


def allowed_actions(pins):
    return sorted({pin["repository"] + ("/" + path if path else "") + "@" + pin["sha"]
                   for pin in pins["pins"] for path in pin.get("paths", [""])})


def parse_workflow(text):
    # BaseLoader keeps YAML 1.1's `on` and `false` as strings. Reject duplicate
    # keys rather than auditing a different interpretation from Actions.
    import yaml

    class Loader(yaml.BaseLoader):
        pass

    def mapping(loader, node):
        result = {}
        for key_node, value_node in node.value:
            key = loader.construct_object(key_node)
            if not isinstance(key, str) or key in result:
                raise ValueError("duplicate or non-scalar YAML key")
            result[key] = loader.construct_object(value_node)
        return result

    Loader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, mapping)
    value = yaml.load(text, Loader=Loader)
    if not isinstance(value, dict):
        raise ValueError("workflow must be a mapping")
    return value


def workflow_errors(document, label, approved, root=ROOT):
    errors = []
    permissions = document.get("permissions")
    if not isinstance(permissions, dict) or any(value not in ("read", "none") for value in permissions.values()):
        errors.append(f"{label}: declare read-only workflow permissions explicitly")
    events = document.get("on", {})
    event_names = {events} if isinstance(events, str) else set(events or ())
    if event_names & {"pull_request_target", "workflow_run", "repository_dispatch"}:
        errors.append(f"{label}: unapproved privileged event")
    seen = set()

    def visit(value):
        if not isinstance(value, (dict, list)) or id(value) in seen:
            return
        seen.add(id(value))
        if isinstance(value, list):
            for item in value:
                visit(item)
            return
        if "uses" in value:
            action = value["uses"]
            if not isinstance(action, str):
                errors.append(f"{label}: invalid action reference")
            elif action.startswith("./"):
                path = Path(action[2:])
                if ".." in path.parts or not action.startswith("./.github/") or not (root / path).exists():
                    errors.append(f"{label}: unapproved local action {action}")
            elif action not in approved:
                errors.append(f"{label}: action must match a verified full-SHA pin: {action}")
            if isinstance(action, str) and action.startswith("actions/checkout@"):
                if value.get("with", {}).get("persist-credentials") != "false":
                    errors.append(f"{label}: checkout must disable persisted credentials")
        for child in value.values():
            visit(child)

    visit(document)
    return errors


def gate_errors(document, gate):
    errors = []
    events = document.get("on", {})
    if not isinstance(events, dict) or not {"pull_request", "push", "merge_group"} <= events.keys():
        errors.append("CI gate must run for pull requests, main pushes and merge groups")
    elif any(isinstance(events.get(event), dict) and
             any(key in events[event] for key in ("paths", "paths-ignore", "branches-ignore"))
             for event in ("pull_request", "push", "merge_group")):
        errors.append("CI gate events must not use filters that suppress required checks")
    job = document.get("jobs", {}).get(gate["job"], {})
    if job.get("name") != gate["name"] or job.get("if") not in ("always()", "${{ always() }}"):
        errors.append("CI gate must have the configured name and run with always()")
    if job.get("continue-on-error") not in (None, "false"):
        errors.append("CI gate cannot allow failure")
    if not job.get("needs") or not job.get("steps"):
        errors.append("CI gate must check dependent job results")
    return errors


def check(root=ROOT):
    policy, pins = load_config(root)
    approved = set(allowed_actions(pins))
    errors = []
    workflow_files = sorted((root / ".github/workflows").glob("*.y*ml"))
    for path in workflow_files:
        label = path.relative_to(root).as_posix()
        document = parse_workflow(path.read_text())
        errors.extend(workflow_errors(document, label, approved, root))
        if label == policy["gate"]["workflow"]:
            errors.extend(gate_errors(document, policy["gate"]))
    for path in sorted((root / ".github/actions").glob("**/action.y*ml")):
        document = parse_workflow(path.read_text())
        # Composite actions inherit the caller's permissions; their step references
        # still need the same immutable allowlist.
        document["permissions"] = {}
        errors.extend(workflow_errors(document, path.relative_to(root).as_posix(), approved, root))
    if not (root / policy["gate"]["workflow"]).is_file():
        errors.append("required CI workflow is missing")
    return errors


def api(endpoint, method="GET", payload=None):
    command = ["gh", "api", "--method", method, "-H", "Accept: application/vnd.github+json",
               "-H", "X-GitHub-Api-Version: 2022-11-28", endpoint]
    if payload is not None:
        command += ["--input", "-"]
    result = subprocess.run(command, input=None if payload is None else json.dumps(payload),
                            text=True, capture_output=True, check=True)
    return json.loads(result.stdout) if result.stdout.strip() else None


def pages(endpoint, key=None):
    result = []
    page = 1
    while True:
        separator = "&" if "?" in endpoint else "?"
        data = api(f"{endpoint}{separator}per_page=100&page={page}")
        items = data[key] if key else data
        result.extend(items)
        if len(items) < 100:
            return result
        page += 1


def desired_settings(policy, pins):
    # Preserve the host's current allowed_actions scope. A server-side allowlist
    # of today's exact SHAs would prevent a PR from testing its next pin update.
    return policy["settings"]


def observe(policy):
    prefix = "repos/" + policy["repository"]
    repository = api(prefix)
    if repository["full_name"] != policy["repository"] or repository["default_branch"] != policy["default_branch"]:
        raise ValueError("repository identity or default branch differs from policy")
    if repository.get("archived") or repository.get("fork"):
        raise ValueError("cannot change protection on an archived repository or fork")
    rulesets = pages(prefix + "/rulesets?includes_parents=true")
    settings = {path: api(prefix + "/" + path) for path in policy["settings"]}
    # GitHub returns 409 for selected-action settings while allowed_actions is all.
    if settings["actions/permissions"]["allowed_actions"] == "selected":
        settings["actions/permissions/selected-actions"] = api(prefix + "/actions/permissions/selected-actions")
    detailed = [api(prefix + "/rulesets/" + str(item["id"])) for item in rulesets]
    tip = api(prefix + "/git/ref/heads/" + policy["default_branch"])["object"]["sha"]
    return {"repository": repository["full_name"], "default_branch": repository["default_branch"],
            "tip": tip, "settings": settings, "rulesets": detailed}


def contains(actual, expected):
    if isinstance(expected, dict):
        return isinstance(actual, dict) and all(key in actual and contains(actual[key], value)
                                                for key, value in expected.items())
    if isinstance(expected, list):
        # Order is irrelevant, but additional bypasses, rules or action patterns
        # must not hide in a subset comparison.
        return isinstance(actual, list) and len(actual) == len(expected) and all(
            any(contains(item, wanted) for item in actual) for wanted in expected)
    return actual == expected


def drift(policy, pins, state):
    errors = []
    for path, wanted in desired_settings(policy, pins).items():
        if not contains(state["settings"].get(path), wanted):
            errors.append(path)
    for wanted in policy["rulesets"]:
        found = [item for item in state["rulesets"] if item["name"] == wanted["name"]]
        if len(found) != 1 or not contains(found[0], wanted):
            errors.append("rulesets/" + wanted["name"])
    return errors


def deployment(policy, pins, state, root=ROOT):
    prefix = "repos/" + policy["repository"]
    tip = state["tip"]
    # Compare exact policy and workflow bytes with current main before granting
    # new privileges or enforcing a check that main cannot yet produce.
    paths = [POLICY_PATH, PINS_PATH, *[path.relative_to(root).as_posix()
             for path in sorted((root / ".github").glob("**/*.y*ml"))]]
    for path in paths:
        remote = api(prefix + "/contents/" + path + "?ref=" + tip)
        if remote.get("encoding") != "base64" or base64.b64decode(remote["content"]) != (root / path).read_bytes():
            raise ValueError(f"deploy the exact local policy and workflows to main first: {path}")
    workflow = api(prefix + "/actions/workflows/" + Path(policy["gate"]["workflow"]).name)
    if workflow.get("path") != policy["gate"]["workflow"] or workflow.get("state") != "active":
        raise ValueError("required CI workflow is not active")
    runs = pages(prefix + "/actions/workflows/" + str(workflow["id"]) +
                 "/runs?branch=" + policy["default_branch"] + "&head_sha=" + tip, "workflow_runs")
    runs = [run for run in runs if run.get("event") == "push" and run.get("head_sha") == tip
            and run.get("head_branch") == policy["default_branch"] and run.get("conclusion") == "success"]
    for run in runs:
        jobs = pages(prefix + "/actions/runs/" + str(run["id"]) + "/jobs?filter=latest", "jobs")
        matching = [job for job in jobs if job.get("name") == policy["gate"]["name"]]
        if len(matching) != 1 or matching[0].get("conclusion") != "success":
            continue
        check_url = matching[0].get("check_run_url", "")
        if not check_url.startswith("https://api.github.com/" + prefix + "/check-runs/"):
            continue
        check_run = api(check_url.removeprefix("https://api.github.com/"))
        if (check_run.get("app", {}).get("id") == policy["gate"]["integration_id"]
                and check_run.get("head_sha") == tip and check_run.get("conclusion") == "success"):
            return
    raise ValueError("current main lacks a successful push run with the exact GitHub Actions integration gate")


def apply(policy, pins, state, approve_policy, approve_state, root=ROOT):
    if approve_policy != digest({"policy": policy, "pins": pins}) or approve_state != digest(state):
        raise ValueError("approval digests do not match this policy and current GitHub state; run plan again")
    errors = check(root)
    if errors:
        raise ValueError("workflow policy failed: " + "; ".join(errors))
    deployment(policy, pins, state, root)
    # Recheck immediately before the first write. Never silently replace
    # concurrent changes, including a new main commit or ruleset.
    if digest(observe(policy)) != approve_state:
        raise ValueError("GitHub state changed during deployment verification; run plan again")
    prefix = "repos/" + policy["repository"]
    # Enforce immutable releases and branch/tag protection first. On partial
    # failure, plan exposes remaining drift; nothing weakens existing rules.
    for wanted in policy["rulesets"]:
        matching = [item for item in state["rulesets"] if item["name"] == wanted["name"]]
        if len(matching) > 1:
            raise ValueError("ambiguous ruleset name")
        if matching and not contains(matching[0], wanted):
            # Do not overwrite protections whose provenance or stricter rules
            # are unknown. A maintainer must reconcile that explicit conflict.
            raise ValueError("existing ruleset differs; review it before applying: " + wanted["name"])
    api(prefix + "/immutable-releases", "PUT")
    for wanted in policy["rulesets"]:
        if not any(item["name"] == wanted["name"] for item in state["rulesets"]):
            api(prefix + "/rulesets", "POST", wanted)
    settings = desired_settings(policy, pins)
    api(prefix + "/actions/permissions/workflow", "PUT", settings["actions/permissions/workflow"])
    api(prefix + "/actions/permissions", "PUT", settings["actions/permissions"])
    remaining = drift(policy, pins, observe(policy))
    if remaining:
        raise ValueError("settings did not converge: " + ", ".join(remaining))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("check", "plan", "audit", "apply"))
    parser.add_argument("--approve-policy-sha256")
    parser.add_argument("--approve-state-sha256")
    args = parser.parse_args()
    policy, pins = load_config()
    if args.command == "check":
        errors = check()
        if errors:
            raise ValueError("\n".join(errors))
        print("Workflow policy and immutable action pins passed")
        return
    state = observe(policy)
    if args.command == "apply":
        apply(policy, pins, state, args.approve_policy_sha256, args.approve_state_sha256)
        print("Approved repository protection applied and verified")
        return
    missing = drift(policy, pins, state)
    print(json.dumps({"policy_sha256": digest({"policy": policy, "pins": pins}),
                      "state_sha256": digest(state), "observed": state, "drift": missing,
                      "proposed": {"settings": desired_settings(policy, pins), "rulesets": policy["rulesets"]},
                      "limitations": policy["limitations"]}, indent=2, sort_keys=True))
    if args.command == "audit" and missing:
        raise ValueError("repository protection differs from policy")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, ImportError, subprocess.CalledProcessError) as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
