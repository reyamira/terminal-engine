"""One validation request policy for automatic, manual and local entry points.

Gihon declarations own executable capability requirements. This module owns user
scope selection and turns those requirements into a worker plan without probing tools.
"""

import re

import native_platforms
from products import BROWSER_SCOPES, CONTRACTS, ROUTINE

MODES = ("linux", "full", "release", "platform", "behavior", "gpu", "native", "browser-artifacts", "browser")
APPLE_PROVIDERS = ("blacksmith", "github", "namespace-6x14", "namespace-12x28", "blacksmith-12vcpu")
APPLE_RUNNERS = dict(zip(APPLE_PROVIDERS, ("blacksmith-6vcpu-macos-15", "macos-15",
    "nscloud-macos-sequoia-arm64-6x14", "nscloud-macos-sequoia-arm64-12x28", "blacksmith-12vcpu-macos-15")))
NATIVE_SCOPES = (*native_platforms.GATE, *native_platforms.SCOPES)
POLICY_PATHS = (".github/", ".actionlint.", "scripts/ci", "scripts/products.py", "scripts/validation_policy.py",
                "scripts/repository_policy.py", "scripts/test-repository-policy.py", "scripts/integration_proof.py")


def boolean(value):
    if value in (None, "", False, "false"):
        return False
    if value in (True, "true"):
        return True
    raise ValueError(f"Expected a boolean, got {value!r}")


def mode(payload):
    return (payload.get("inputs") or {}).get("mode") or "full"


def trusted_main(payload):
    repository = payload.get("repository") or {}
    return (repository.get("full_name") == "reyamira/terminal-engine" and not repository.get("fork", True)
            and payload.get("ref") in ("main", "refs/heads/main"))


def manual(payload):
    """Validate every dispatch before allocating workers. Return logical checks and routing options."""
    inputs = payload.get("inputs") or {}
    if any(inputs.get(name) for name in ("native_baseline_first_id", "native_baseline_latest_id")):
        raise ValueError("Native baselines require trusted private URLs and SHA256, not Actions artifact IDs")
    selected_mode = mode(payload)
    if selected_mode not in MODES:
        raise ValueError(f"Unsupported validation mode: {selected_mode}")
    provider = inputs.get("apple_runner") or "blacksmith"
    if provider not in APPLE_PROVIDERS:
        raise ValueError(f"Unsupported Apple provider: {provider}")
    scope = inputs.get("native_scope") or "full"
    gpu_scope = inputs.get("gpu_scope") or "portable"
    if scope not in NATIVE_SCOPES:
        raise ValueError(f"Unsupported native scope: {scope}")
    if gpu_scope not in ("portable", "linux", "dx12"):
        raise ValueError(f"Unsupported GPU scope: {gpu_scope}")
    hardware, windows = (boolean(inputs.get(name)) for name in ("hardware", "windows"))
    pinned = inputs.get("release_sha") or ""
    if hardware and (selected_mode != "gpu" or gpu_scope != "portable" or not trusted_main(payload)):
        raise ValueError("Physical Metal requires an upstream main portable GPU dispatch")
    if windows and (selected_mode != "gpu" or gpu_scope != "portable"):
        raise ValueError("windows requires the portable GPU scope")
    if pinned:
        if (selected_mode != "native" or scope not in ("platforms", "full") or not trusted_main(payload)
                or not re.fullmatch(r"[0-9a-f]{40}", pinned)):
            raise ValueError("Pinned Apple validation requires an upstream main native platforms/full dispatch and full SHA")
    if selected_mode == "platform" and not trusted_main(payload):
        raise ValueError("Platform release evidence requires upstream main")
    if selected_mode == "native" and scope.startswith("node-") and provider not in ("github", "blacksmith"):
        raise ValueError("Node Apple checks support only github or blacksmith")
    if selected_mode not in ("native",) and provider not in ("github", "blacksmith"):
        raise ValueError("Extended Apple providers require native mode")
    glibc = inputs.get("glibc") or "2.28"
    if not re.fullmatch(r"[0-9]+\.[0-9]+", glibc):
        raise ValueError("glibc must be a major.minor version")
    checks = set()
    if pinned:
        pass  # The isolated Apple job verifies the historical checkout, not this tree's graph.
    elif selected_mode == "linux":
        checks.update(ROUTINE)
    elif selected_mode == "full":
        checks.update(ROUTINE | {"platforms"})
    elif selected_mode == "release":
        checks.update(ROUTINE - BROWSER_SCOPES - {"browser"} | {"platforms", "archives"})
    elif selected_mode == "platform":
        checks.update({"platforms", "privacy", "release"})
    elif selected_mode == "behavior":
        groups = inputs.get("groups") or "all"
        checks.update(CONTRACTS if groups == "all" else groups.split(","))
        if not checks <= CONTRACTS:
            raise ValueError("Choose contract groups core,remote,bindings,operations or all")
    elif selected_mode == "native":
        checks.update(native_platforms.checks(scope, boolean(inputs.get("intel_macos"))))
        if scope in native_platforms.GATE:
            checks.add("clients")
    elif selected_mode == "browser-artifacts":
        checks.add("archives")
    elif selected_mode == "gpu":
        if gpu_scope != "dx12":
            checks.update({"source", "gpu"})
        if gpu_scope == "portable":
            checks.add("gpu_metal")
        if windows or gpu_scope == "dx12":
            checks.add("gpu_dx12")
        if hardware:
            checks.add("gpu_hardware_metal")
    elif selected_mode == "browser":
        browser_scope = inputs.get("scope") or "all"
        if browser_scope not in ("all", "wasm", "host"):
            raise ValueError("Browser scope must be all, wasm or host")
        checks.update(BROWSER_SCOPES if browser_scope == "all" else {browser_scope})
    return checks, {"native_scope": scope if selected_mode == "native" else "",
                    "native_pinned": bool(pinned), "release_sha": pinned,
                    "apple_runner": "github" if payload.get("repository", {}).get("fork") else provider,
                    "hardware": hardware, "archive_release": selected_mode == "release" or boolean(inputs.get("archive_release")),
                    "glibc": glibc}


def evidence_products(selected_mode, products):
    """Return the products whose hosted workers must execute in this dispatch.

    hosted_release.py requires these jobs for platform and release evidence, so an earlier
    receipt cannot replace them. The shared VT stays reusable.
    """
    if selected_mode not in ("platform", "full", "release"):
        return set()
    required = {name for name in native_platforms.CHECKS if name.startswith("native_")} | {"gpu_metal"}
    if selected_mode == "release":
        required |= CONTRACTS | {"source", "gpu", "clients"}
    return required & set(products)


def workflow_checks(paths):
    return any(path.startswith(POLICY_PATHS) for path in paths)


def worker_plan(products, declarations):
    """Group executable products by their declared capability requirements, including dependencies."""
    closure = set()

    def visit(name):
        if name in closure:
            return
        if name not in declarations:
            raise ValueError(f"Unknown validation product: {name}")
        closure.add(name)
        for dependency in declarations[name].get("dependencies", ()):
            visit(dependency)

    for name in products:
        visit(name)
    workers = {}
    for name in sorted(closure):
        capabilities = tuple(sorted(set(declarations[name].get("requires") or ("any",))))
        workers.setdefault(capabilities, []).append(name)
    return [{"capabilities": list(capabilities), "products": names} for capabilities, names in sorted(workers.items())]


def native_matrices(products, provider="blacksmith"):
    """Use the same exact scheduled leaves for all native workflow consumers."""
    native, node = [], []
    for name in sorted(set(products) & native_platforms.CHECKS.keys()):
        target = native_platforms.CHECKS[name]
        row = {"target": target, "check": name, "worker": name.replace("_", "-")}
        row["runner"] = (APPLE_RUNNERS[provider] if name.endswith("macos_arm64") else
                         "macos-15-intel" if name.endswith("macos_x64") else
                         "ubuntu-24.04-arm" if name.endswith(("linux_arm64", "musl_arm64")) else "ubuntu-24.04")
        if name.startswith("node_"):
            node.append(row)
        elif name != "native_musl_x64":
            native.append(row)
    return {"native_matrix": {"include": native}, "node_matrix": {"include": node}}
