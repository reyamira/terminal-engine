"""Protect artifact privacy without treating public SDK data as credentials."""

import base64
import unittest
from unittest.mock import patch

from artifact_sensitive import environment_values, scan_content, scan_name


VALUE = "vF9z2aT7Kq4M8xP1r6N0"


class SensitiveArtifacts(unittest.TestCase):
    def test_environment_capture_is_explicit_bounded_and_value_free(self):
        environment = environment_values({"SERVICE_TOKEN": VALUE, "API_KEY": VALUE})
        self.assertEqual(len(environment), 3)
        with patch.dict("os.environ", {"SERVICE_TOKEN": VALUE}, clear=True):
            self.assertEqual(scan_content(VALUE.encode()), [])
        for encoding in ("utf-8", "utf-16-le", "utf-16-be"):
            data = ("[" + VALUE + "]").encode(encoding)
            findings = scan_content(data, environment=environment)
            self.assertEqual(findings, [("secret", "build-environment-credential")])
            self.assertNotIn(VALUE, repr(findings))
            self.assertNotIn("SERVICE_TOKEN", repr(findings))
            self.assertEqual(scan_content(("prefix" + VALUE + "suffix").encode(encoding), environment=environment), [])

    def test_environment_ignores_identifiers_references_and_placeholders(self):
        self.assertEqual(environment_values({
            "TOKENIZER_MODEL": VALUE,
            "SECRET_TOKEN_FILE": VALUE,
            "API_KEY_URL": VALUE,
            "PUBLIC_MESSAGE": VALUE,
            "PASSWORD": "short",
            "SERVICE_TOKEN": "your-service-token-goes-here",
            "API_TOKEN": "a" * 40,
            "CLIENT_SECRET": "x" * 4097,
        }), ())
        with self.assertRaisesRegex(ValueError, "^too many sensitive environment values for artifact inspection$"):
            environment_values({f"SERVICE_TOKEN_{i}": f"vF9z2aT7Kq4M8xP1r6N0{i}" for i in range(257)})

    def test_credentials_need_complete_key_and_value_boundaries(self):
        for data in (
            f'{{"client_secret": "{VALUE}"}}',
            f"PASSWORD='{VALUE}'",
            f"registry:_authToken={VALUE}",
        ):
            self.assertIn(("secret", "credential-assignment"), scan_content(data.encode()))
        for data in (
            f"password_length={VALUE}",
            f"myclient_secret={VALUE}",
            "password=your-password-placeholder",
            "api_key=${SERVICE_TOKEN}",
            'password="process.env.SERVICE_TOKEN"',
            "password=" + VALUE * 205,
            'api_key="public"',
            "password=credentials.password",
            "password=generate_password()",
            "api_key=AWS_SECRET_ACCESS_KEY",
            "access_token=generated_access_token",
            'password="unterminated-secret-value',
        ):
            self.assertEqual(scan_content(data.encode()), [])

    def test_every_named_credential_survives_candidate_filtering(self):
        names = ("password", "passwd", "api_key", "client_secret", "access_token", "refresh_token", "auth_token",
                 "github_token", "gh_token", "npm_token", "aws_secret_access_key", "aws_session_token", "_authToken")
        for name in names:
            for spelling in (name, name.upper(), name.title(), name[0] + name[1:].replace("_", "-")):
                for text in (f"{spelling}={VALUE}", f'"{spelling}" : "{VALUE}"'):
                    with self.subTest(text=text):
                        self.assertEqual(scan_content(text.encode()), [("secret", "credential-assignment")])

    def test_provider_formats_exclude_partial_and_documented_example_tokens(self):
        body = "aB7q9" * 7 + "a"
        token = "ghp_" + body[:36]
        self.assertEqual(scan_content(token.encode()), [("secret", "github-token")])
        for candidate in ("prefix" + token, token + "suffix", "ghp_" + "a" * 36,
                          "AKIA" + "IOSFODNN7EXAMPLE", "npm_" + "x" * 36):
            self.assertEqual(scan_content(candidate.encode()), [])
        self.assertEqual(scan_content(("AKIA" + "7B9K2Q8M4V6Z0T3N").encode()), [("secret", "aws-access-key")])

    def test_credential_urls_require_a_plausible_password(self):
        self.assertEqual(scan_content(f"postgresql://service:{VALUE}@db.internal/app".encode()),
                         [("secret", "credential-url")])
        for data in ("https://docs.example.com/path", "https://user@example.com",
                     "postgres://user:password@localhost/db", "redis://user:your-password-placeholder@host"):
            self.assertEqual(scan_content(data.encode()), [])

    def test_private_key_material_not_public_certificates_or_header_literals(self):
        payload = base64.b64encode(b"\x30" + bytes(range(1, 64)))
        block = b"-----BEGIN PRIVATE KEY-----\n" + payload + b"\n-----END PRIVATE KEY-----"
        self.assertEqual(scan_content(block), [("secret", "private-key")])
        ssh = base64.b64encode(b"openssh-key-v1\x00" + bytes(range(32)))
        self.assertEqual(scan_content(b"-----BEGIN OPENSSH PRIVATE KEY-----\n" + ssh
                                      + b"\n-----END OPENSSH PRIVATE KEY-----"), [("secret", "private-key")])
        encrypted = (b"-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n"
                     b"DEK-Info: AES-256-CBC,0123456789ABCDEF0123456789ABCDEF\n\n"
                     + base64.b64encode(bytes(range(64)))
                     + b"\n-----END RSA PRIVATE KEY-----")
        self.assertEqual(scan_content(encrypted), [("secret", "private-key")])
        for data in (b"-----BEGIN PRIVATE KEY-----", block.replace(b"PRIVATE KEY", b"CERTIFICATE"),
                     block.replace(b"END PRIVATE", b"END RSA PRIVATE"),
                     b"ssh-ed25519 " + payload + b" public@example.com",
                     block.replace(payload, b"!" * 80)):
            self.assertEqual(scan_content(data), [])

    def test_machine_configuration_requires_named_identity_or_password_database(self):
        identity = b"83b7f24d2a0c4e7b9f61d5086c3a29e4"
        self.assertEqual(scan_content(b'{"machine_id":"' + identity + b'"}'),
                         [("machine-config", "machine-identity")])
        self.assertEqual(scan_content(b"product_uuid=83b7f24d-2a0c-4e7b-9f61-d5086c3a29e4"),
                         [("machine-config", "machine-identity")])
        shadow = b"root:$6$rounds=5000$" + VALUE.encode() + b":19999:0:99999:7:::\n"
        self.assertEqual(scan_content(shadow), [("machine-config", "password-database")])
        for data in (identity, b"machine-id=" + b"0" * 32,
                     b"hostname=build-server", b"machine_identifier=" + identity,
                     b"root:x:0:0:root:/root:/bin/bash"):
            self.assertEqual(scan_content(data), [])

    def test_sensitive_names_are_exact_and_public_examples_still_scan_content(self):
        for name in (".env", "config/.env.production", ".netrc", "config/_netrc", ".npmrc",
                     "certs/client.pfx", "certs/keystore.p12", "id_ed25519", ".ssh/identity",
                     "host/.ssh/config", r"host\.aws\credentials", "host/etc/shadow", "machine-id",
                     ".gitconfig", "private/.zsh_history"):
            with self.subTest(name=name):
                self.assertTrue(scan_name(name))
        for name in ("public.pem", "server.key", "identity", "id_rsa.pub", "public.p12.example",
                     ".env.example", ".env.production.template", ".environment", "mynetrc",
                     "a.worker/config", "etcetera/hosts", "aws/config", ".ssh/config.example"):
            with self.subTest(name=name):
                self.assertEqual(scan_name(name), [])
        self.assertEqual(scan_name(".env.example"), [])
        self.assertIn(("secret", "credential-assignment"), scan_content(f"PASSWORD={VALUE}".encode()))


if __name__ == "__main__":
    unittest.main()
