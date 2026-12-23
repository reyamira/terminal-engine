"""High-confidence artifact secrets and host configuration rules.

Findings contain fixed labels only. Callers capture environment_values() once per
scan; no rule prints, returns, hashes, or otherwise discloses a matched value.
This is a bounded release guard, not a general-purpose secret scanner.
"""

import base64
import binascii
import os
import re


# Deliberately exclude generic identifiers, short passwords, arbitrary entropy,
# and URLs without credentials: these routinely occur in distributable SDKs.
_MIN_VALUE = 16
_MAX_VALUE = 4096
_MAX_ENVIRONMENT_VALUES = 256
_ENV_KEY = re.compile(
    r"(?:^|_)(?:TOKEN|PASSWORD|PASSWD|SECRET|PRIVATE_KEY|API_KEY|ACCESS_KEY|CREDENTIALS?)(?:_|$)",
    re.IGNORECASE,
)
_ENV_REFERENCE = re.compile(r"(?:^|_)(?:FILE|PATH|DIR|URL|URI|NAME|TYPE|LENGTH|COUNT)$", re.IGNORECASE)
_PLACEHOLDERS = frozenset({
    b"changeme", b"change-me", b"password", b"secret", b"token", b"redacted",
    b"placeholder", b"example", b"sample", b"dummy", b"testing", b"test",
})
_TOKEN_BYTE = frozenset(b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_-")

# Rules start with a literal where possible: the regex engine then skips to it
# instead of evaluating a boundary at every byte. A boundary lookbehind therefore
# follows its literal and repeats it.
_CREDENTIAL_NAMES = (
    b"password", b"passwd", b"api[_-]key", b"client[_-]secret", b"access[_-]token", b"refresh[_-]token",
    b"auth[_-]token", b"github[_-]token", b"gh[_-]token", b"npm[_-]token",
    b"aws[_-]secret[_-]access[_-]key", b"aws[_-]session[_-]token", b"_authToken",
)
_MACHINE_NAMES = (b"machine[_-]id", b"product_uuid")
_ASSIGN = rb"[\"']?[ \t]{0,8}[:=][ \t]{0,8}"


def _candidates(names, value):
    """Compile fast necessary conditions for a rule that assigns a value to a name.

    Every rule match contains a candidate match, so a payload without candidates
    cannot violate the rule. Candidates never decide a finding themselves.
    """
    words = {}
    for name in names:
        _, separator, word = name.rpartition(b"[_-]")
        if separator:
            leads = (b"_", b"-")
        else:
            leads, word = {name[:1].lower(), name[:1].upper()}, name[1:]
        for lead in leads:
            words.setdefault(lead, set()).add(word)
    return tuple(re.compile(re.escape(lead) + rb"(?i:(?:" + b"|".join(sorted(group)) + rb")"
                            + _ASSIGN + rb"[\"']?" + value + rb")")
                 for lead, group in sorted(words.items()))


_ASSIGNMENT = re.compile(
    rb"(?<![A-Za-z0-9_])(?:[\"']?)(?:" + b"|".join(_CREDENTIAL_NAMES) + rb")" + _ASSIGN
    + rb"(?P<quote>[\"']?)(?P<value>[^\s\x00\"'`{};,<>]{16,4096})(?![^\s\x00\"'`{};,<>])(?P=quote)",
    re.IGNORECASE,
)
_ASSIGNMENT_CANDIDATES = _candidates(_CREDENTIAL_NAMES, rb"[^\s\x00\"'`{};,<>]{16}")
_BARE_VALUE = re.compile(rb"[A-Za-z0-9_+./=:-]{16,4096}")
_BARE_REFERENCE = re.compile(
    rb"(?:[A-Z_][A-Z0-9_]*|[A-Za-z_$]+|"
    rb"[A-Za-z_$][A-Za-z0-9_$]*(?:\.[A-Za-z_$][A-Za-z0-9_$]*)+)"
)
_PROVIDER_TOKENS = (
    ("github-token", re.compile(rb"gh(?<![A-Za-z0-9_]gh)[opusr]_[A-Za-z0-9]{36}(?![A-Za-z0-9_])")),
    ("github-token", re.compile(
        rb"github_pat_(?<![A-Za-z0-9_]github_pat_)[A-Za-z0-9]{22}_[A-Za-z0-9]{59}(?![A-Za-z0-9_])")),
    ("npm-token", re.compile(rb"npm_(?<![A-Za-z0-9_]npm_)[A-Za-z0-9]{36}(?![A-Za-z0-9_])")),
    ("aws-access-key", re.compile(rb"AKIA(?<![A-Za-z0-9]AKIA)[A-Z0-9]{16}(?![A-Za-z0-9])")),
    ("aws-access-key", re.compile(rb"ASIA(?<![A-Za-z0-9]ASIA)[A-Z0-9]{16}(?![A-Za-z0-9])")),
    ("google-api-key", re.compile(rb"AIza(?<![A-Za-z0-9_-]AIza)[A-Za-z0-9_-]{35}(?![A-Za-z0-9_-])")),
    ("stripe-secret-key", re.compile(rb"sk_live_(?<![A-Za-z0-9_]sk_live_)[A-Za-z0-9]{24,128}(?![A-Za-z0-9_])")),
)
_PRIVATE_KEY = re.compile(
    rb"-----BEGIN (?P<kind>(?:RSA |DSA |EC |OPENSSH |ENCRYPTED )?PRIVATE KEY)-----[\r\n]{1,2}"
    rb"(?P<legacy>Proc-Type:[ \t]{0,4}4,ENCRYPTED\r?\n"
    rb"DEK-Info:[ \t]{0,4}[A-Z0-9-]{1,32},[0-9A-Fa-f]{16,64}\r?\n\r?\n)?"
    rb"(?P<body>[A-Za-z0-9+/=\r\n]{32,65536})"
    rb"-----END (?P=kind)-----"
)
_MACHINE_ID = re.compile(
    rb"(?<![A-Za-z0-9_])[\"']?(?:" + b"|".join(_MACHINE_NAMES) + rb")" + _ASSIGN + rb"[\"']?"
    rb"(?P<value>[0-9a-f]{32}|[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})(?![0-9a-f-])",
    re.IGNORECASE,
)
_MACHINE_ID_CANDIDATES = _candidates(_MACHINE_NAMES, rb"[0-9a-f]{8}")
# The literal-led parts of these two rules are also their candidates.
_SHADOW_HASH = rb":\$(?:[156]|2[aby]|y)\$[^:\r\n\x00]{16,256}:"
_SHADOW_CANDIDATES = (re.compile(_SHADOW_HASH),)
_SHADOW_ENTRY = re.compile(
    rb"(?:^|[\r\n\x00])(?:root|[a-z_][a-z0-9_-]{0,31})" + _SHADOW_HASH
    + rb"[0-9]{0,10}:[0-9]{0,10}:[0-9]{0,10}:[0-9]{0,10}:[0-9]{0,10}:[0-9]{0,10}:"
)
_URL_CREDENTIAL = rb"://[^\s/:@\x00]{1,128}:(?P<value>[^\s/@\x00]{16,4096})@"
_URL_CANDIDATES = (re.compile(_URL_CREDENTIAL),)
_CREDENTIAL_URL = re.compile(
    rb"(?:https?|socks5?|postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis)" + _URL_CREDENTIAL
    + rb"[A-Za-z0-9][A-Za-z0-9.:-]{0,252}",
    re.IGNORECASE,
)


def _matches(rule, candidates, data):
    """Apply the complete rule only to data that can satisfy it."""
    if any(candidate.search(data) for candidate in candidates):
        return rule.finditer(data)
    return ()


def _plausible_value(value):
    """Reject ordinary placeholders without weakening exact provider formats."""
    if not _MIN_VALUE <= len(value) <= _MAX_VALUE:
        return False
    lower = value.lower()
    if len(set(lower)) < 5:
        return False
    words = tuple(part for part in re.split(rb"[^a-z0-9]+", lower) if part)
    if not words or any(part in _PLACEHOLDERS and part not in (b"password", b"secret", b"token", b"test") for part in words):
        return False
    if lower.startswith((b"your_", b"your-", b"example", b"sample", b"${", b"$env", b"process.env", b"os.environ")):
        return False
    return True


def environment_values(environ=None):
    """Capture bounded exact credential values, including Windows encodings.

    The optional mapping makes isolated checks independent of the caller's host.
    Fail closed on an unexpectedly large selected environment, without values.
    """
    selected = []
    seen = set()
    for name, value in (os.environ if environ is None else environ).items():
        if not _ENV_KEY.search(name) or _ENV_REFERENCE.search(name):
            continue
        if not _MIN_VALUE <= len(value) <= _MAX_VALUE:
            continue
        encoded = value.encode("utf-8", errors="surrogateescape")
        if not _plausible_value(encoded) or encoded in seen:
            continue
        if len(seen) >= _MAX_ENVIRONMENT_VALUES:
            raise ValueError("too many sensitive environment values for artifact inspection")
        seen.add(encoded)
        selected.append(encoded)
        # ASCII tokens are common in native UTF-16 strings. Keep this work out
        # of the per-member scan and never decode an entire binary artifact.
        if encoded.isascii():
            selected.extend((value.encode("utf-16-le"), value.encode("utf-16-be")))
    return tuple(selected)


def _contains_value(data, value):
    start = 0
    while True:
        start = data.find(value, start)
        if start < 0:
            return False
        end = start + len(value)
        if b"\x00" in value:
            # Match UTF-16 code units, not the zero byte of a neighboring one.
            before = data[max(0, start - 2):start]
            after = data[end:end + 2]
            if value[0] == 0:
                previous = before[-1] if len(before) == 2 and before[0] == 0 else None
                following = after[-1] if len(after) == 2 and after[0] == 0 else None
            else:
                previous = before[0] if len(before) == 2 and before[1] == 0 else None
                following = after[0] if len(after) == 2 and after[1] == 0 else None
        else:
            previous = data[start - 1] if start else None
            following = data[end] if end < len(data) else None
        if previous not in _TOKEN_BYTE and following not in _TOKEN_BYTE:
            return True
        start += 1


def scan_content(data, *, environment=()):
    """Return deterministic, value-free (category, rule) findings for bytes."""
    findings = set()
    if any(_contains_value(data, value) for value in environment if _MIN_VALUE <= len(value) <= _MAX_VALUE * 2):
        findings.add(("secret", "build-environment-credential"))
    for rule, pattern in _PROVIDER_TOKENS:
        for match in pattern.finditer(data):
            token = match.group()
            payload = token.split(b"_", 1)[-1] if b"_" in token else token[4:]
            if token != b"AKIAIOSFODNN7EXAMPLE" and _plausible_value(payload):
                findings.add(("secret", rule))
                break
    if any(_plausible_value(match["value"])
           and (match["quote"] or (_BARE_VALUE.fullmatch(match["value"])
                                  and not _BARE_REFERENCE.fullmatch(match["value"])))
           for match in _matches(_ASSIGNMENT, _ASSIGNMENT_CANDIDATES, data)):
        findings.add(("secret", "credential-assignment"))
    if any(_plausible_value(match["value"]) for match in _matches(_CREDENTIAL_URL, _URL_CANDIDATES, data)):
        findings.add(("secret", "credential-url"))
    for match in _PRIVATE_KEY.finditer(data):
        try:
            decoded = base64.b64decode(re.sub(rb"\s", b"", match["body"]), validate=True)
        except (ValueError, binascii.Error):
            continue
        if (len(decoded) >= 32 and (decoded.startswith(b"\x30") or match["legacy"])
                or decoded.startswith(b"openssh-key-v1\x00")):
            findings.add(("secret", "private-key"))
            break
    if any(len(set(match["value"].lower().replace(b"-", b""))) >= 5
           for match in _matches(_MACHINE_ID, _MACHINE_ID_CANDIDATES, data)):
        findings.add(("machine-config", "machine-identity"))
    if any(_matches(_SHADOW_ENTRY, _SHADOW_CANDIDATES, data)):
        findings.add(("machine-config", "password-database"))
    return sorted(findings)


def scan_name(name):
    """Classify exact configuration names, never arbitrary substrings."""
    parts = name.replace("\\", "/").lower().split("/")
    leaf = parts[-1]
    findings = set()
    example = leaf.endswith((".example", ".sample", ".template"))
    if leaf in {".netrc", "_netrc", ".npmrc", ".pypirc", ".git-credentials"}:
        findings.add(("secret-file", "credential-configuration"))
    if not example and (leaf == ".env" or leaf.startswith(".env.")):
        findings.add(("secret-file", "environment-configuration"))
    if leaf in {"id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"}:
        findings.add(("secret-file", "private-key-name"))
    if leaf.endswith((".p12", ".pfx")):
        findings.add(("secret-file", "private-key-container"))
    if leaf in {"machine-id", ".envrc", ".gitconfig", ".bash_history", ".zsh_history",
                ".python_history", ".node_repl_history"}:
        findings.add(("machine-config", "host-configuration-name"))
    for index, part in enumerate(parts[:-1]):
        remaining = parts[index + 1:]
        if part == ".ssh" and remaining in (["config"], ["known_hosts"], ["authorized_keys"]):
            findings.add(("machine-config", "ssh-host-configuration"))
        if part == ".ssh" and remaining == ["identity"]:
            findings.add(("secret-file", "private-key-name"))
        if part == ".aws" and remaining in (["config"], ["credentials"]):
            findings.add(("secret-file", "cloud-configuration"))
        if part == ".docker" and remaining == ["config.json"]:
            findings.add(("secret-file", "container-registry-configuration"))
        if part == "etc" and remaining in (["passwd"], ["shadow"], ["hostname"], ["hosts"], ["resolv.conf"], ["ssh", "sshd_config"]):
            findings.add(("machine-config", "system-configuration"))
    return sorted(findings)
