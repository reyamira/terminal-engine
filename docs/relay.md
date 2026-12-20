# Self-hosted private relays

The optional `relay-server` feature uses Iroh 1.7 and TLS-only relay admission.
Relay admission does not grant terminal access.
The existing [device relay commands](device.md#optional-private-infrastructure) remain available.

`scripts/relay/manage.py` adds deployment control around those commands.
It supports private configuration snapshots, external ACME renewal, health probes, rollback, and coordinated relay changes.
It does not obtain certificates, change DNS, change firewall rules, or deploy to external hosts automatically.

## Requirements

Use Linux, Python 3.10 or later, and a `terminal-engine-device` binary built with `relay-server`.
The systemd template uses a dedicated `terminal-engine-relay` account.
Install the binary at `/usr/local/bin/terminal-engine-device`.
Install `scripts/relay/` at `/opt/terminal-engine/scripts/relay/`.
Keep the installed scripts owned by an administrator.

Use a separate state directory for each relay instance.
The relay user must own that directory with mode `0700`.
Run deployment commands as that user.
The private control socket has mode `0600`.
Do not expose it through a network listener.

The supplied service has no capabilities.
Use unprivileged listener ports, such as `8080` and `8443`.
If clients require port `443`, configure forwarding separately.
The HTTP listener serves the captive-portal probe, not plaintext relay traffic.

## Prepare an instance

Prepare a configuration with fixed, reachable listener addresses:

```json
{
  "enabled": true,
  "http_bind": "0.0.0.0:8080",
  "https_bind": "0.0.0.0:8443",
  "certificate": "fullchain.pem",
  "private_key": "privkey.pem",
  "approved": []
}
```

Add the approved endpoint IDs before use.
An empty `approved` list admits nobody.
Protect the source private key with mode `0600`.
Relative PEM paths resolve beside the source configuration.

Create the service account and state directory through your normal host administration process.
For this example, use `/var/lib/terminal-engine-relay/east` as the state directory.
Stage the configuration as the relay user:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py stage \
  /var/lib/terminal-engine-relay/east /srv/relay/east/relay.json \
  --probe-url https://east.example.net:8443/healthz
```

Staging runs the existing offline relay check.
It snapshots the configuration, certificate chain, and private key into a new release directory.
It does not open relay listeners or contact the probe URL.
The output contains the release ID.
Keep that ID for deployment and rollback.

For a private certificate authority, add `--ca-file /srv/relay/ca.crt`.
The tool snapshots that trust file with the release.
It never disables certificate verification.

Use the release ID to select the initial configuration:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py bootstrap \
  /var/lib/terminal-engine-relay/east RELEASE_ID
```

Install `scripts/relay/terminal-engine-relay@.service` in the systemd unit directory.
Load the unit, then start `terminal-engine-relay@east.service` through your normal service administration process.
For a foreground instance, run this command as the relay user:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py serve \
  /var/lib/terminal-engine-relay/east
```

The supervisor owns the relay child and waits for its startup report.
It verifies network health before accepting deployment requests.
Only the supervisor may send reload or health signals to its child.
Use the management commands instead of sending signals directly.

## Health probes

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py health \
  /var/lib/terminal-engine-relay/east
```

A successful check requires both an acknowledged live generation and HTTPS `GET /healthz`.
The HTTPS probe verifies the hostname, trust chain, certificate validity, HTTP status, and JSON status.
It also compares the served leaf certificate with the selected release.
A stale certificate cannot confirm a renewal.

Use a node-specific hostname and port for each probe URL.
Do not probe through a load balancer that can select another relay.
If relays share certificates, the certificate comparison alone cannot distinguish their nodes.

Probes run from the supervisor host.
They do not prove reachability from another network, relay admission, or terminal authorization.
Use a separate external monitor for those checks.
Each management wait has a deadline.
Idle supervision waits for socket or process events, not recurring probes.

## Deploy and roll back

Stage each complete configuration before applying it.
Then apply its release ID:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py apply \
  /var/lib/terminal-engine-relay/east NEW_RELEASE_ID
```

The supervisor atomically changes the release pointer and sends `SIGHUP`.
It requires the next acknowledged generation and the matching HTTPS health probe.
A successful command stores the previous release ID.
Listener changes require a separate instance and an explicit traffic change.

If TLS rotation or an allowlist addition fails, the supervisor restores the previous configuration and checks its health.
If restoration fails, it stops the relay.
A deployment that removes admission never restores the removed permissions automatically.
If that deployment fails after it starts, the supervisor stops the relay and preserves a recovery record.

To restore the previous release, use:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py rollback \
  /var/lib/terminal-engine-relay/east
```

Add a release ID to select another retained release.
Rollback rejects any release that would restore revoked endpoint admission.
For an intentional permission increase, stage and apply an explicit policy change instead.

Configuration snapshots retain private keys.
Keep the state directory private and include it only in protected backups.
Remove unused release directories only when no current, previous, or pending record refers to them.
Do not edit a staged release or its control records manually.

## External ACME renewal

Use an external ACME client for issuance and challenge handling.
Do not send ACME HTTP challenges to the relay's captive-portal listener.
DNS challenges avoid that listener conflict.
The supplied hook does not install or configure an ACME client.

For Certbot, configure this deploy hook for the certificate used by the instance:

```sh
/opt/terminal-engine/scripts/relay/acme-renew.sh /var/lib/terminal-engine-relay/east
```

Certbot supplies `RENEWED_LINEAGE`.
The hook reads `fullchain.pem` and `privkey.pem` from that directory.
When run as root, it copies the PEM files into a private temporary directory before granting the relay user access.
It removes those temporary copies when the command ends.
Set `RELAY_USER` if the service uses another account.
Set `TERMINAL_ENGINE_DEVICE` if the binary has another installed path.

For another ACME client, pass its PEM directory as the second hook argument.
Run the hook only after the client has committed a matching certificate and key.
Renewal keeps the current listeners, trust roots, and approved endpoint IDs.
It snapshots both PEM files and validates their TLS identity before activation.
Validation checks the matching key, trust chain, certificate validity, and probe hostname without opening listeners.
Online renewal then uses the normal acknowledged deployment and rollback path.
A malformed, expired, untrusted, or unreachable replacement cannot report a successful online renewal.

### Expired certificate at startup

An expired active certificate can prevent the supervisor from completing its startup health probe.
The online hook cannot reach the management socket in that state.
It never switches to offline renewal automatically.

Stop the instance through your normal service administration process.
Then renew as the relay user:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py renew \
  /var/lib/terminal-engine-relay/east --offline \
  --certificate /srv/relay/east/fullchain.pem \
  --private-key /srv/relay/east/privkey.pem
```

Alternatively, run the supplied hook with `RELAY_OFFLINE=1`.
Its default remains online renewal.
Offline renewal requires exclusive ownership of the state lock.
It rejects a running supervisor and any pending recovery record.
Complete interrupted recovery before attempting renewal.

Offline renewal preserves the current listeners, approved endpoint IDs, probe URL, and trust roots.
It validates the replacement through Python's OpenSSL-backed TLS implementation before changing the active release.
Validation opens no network listeners and makes no network requests.
The command records the previous release and reports `offline`, not live health.
An interruption during activation retains the pending recovery record.

Restart the instance, then run `health` to verify the live generation and HTTPS endpoint.

## Multiple relay coordination

Stage each candidate in its own local instance before starting a coordinated change.
Use the same approved endpoint set for all candidates.
Use distinct node-specific probe URLs.
Clients must receive the complete approved relay URL list through their existing configuration or discovery process.
The tool does not publish that list or replicate client connections between relays.

A local fleet manifest identifies staged releases:

```json
[
  {
    "state": "/var/lib/terminal-engine-relay/east",
    "release": "00000000000000000000000000000000"
  },
  {
    "state": "/var/lib/terminal-engine-relay/west",
    "release": "11111111111111111111111111111111"
  }
]
```

Replace the example IDs with actual staged release IDs.
Run the coordinator as the account that owns these local instances:

```sh
python3 scripts/relay/manage.py fleet /srv/relay/fleet.json
```

The coordinator checks every active instance and candidate before changing an instance.
It then applies candidates one at a time and verifies each generation and network probe.
Each apply checks the expected active release to detect concurrent operator changes.
Do not run overlapping fleet changes or edit the manifest during deployment.

For a rotation or admission addition, a failed rollout requests rollback on changed or unconfirmed instances.
For a revocation, confirmed instances retain the new policy.
The coordinator stops stale instances and selects their candidate for offline recovery.
It never restores revoked admission to keep the fleet available.

This is local coordinated deployment, not a distributed transaction.
Use your existing deployment system for cross-host delivery, ordering, isolation, and rollback decisions.
For remote liveness, probe each relay's existing HTTPS `/healthz` endpoint with certificate verification.
Do not expose the local management socket or add a remote shell endpoint.

If the command reports an unconfirmed instance, isolate it through your infrastructure controls before allowing traffic.

## Interrupted changes and offline recovery

The tool records a pending change before changing the active release pointer.
After an interrupted change, startup refuses service until an operator completes recovery.
Stop the service before running recovery:

```sh
python3 /opt/terminal-engine/scripts/relay/manage.py recover \
  /var/lib/terminal-engine-relay/east CANDIDATE_RELEASE_ID
```

Recovery validates the selected release and rejects permission increases relative to the interrupted candidate.
It clears the pending record without opening listeners.
Restart the service, then run `health`.
The systemd unit limits automatic restart attempts.
Do not remove the recovery record to bypass a failed revocation.

## Targeted eviction boundary

Iroh 1.7 exposes `Server::relay_service`, `RelayService::clients`, and `Clients::disconnect`.
However, `disconnect` only finds registered connections and returns before their shutdown completes.
The admission hook runs before registration.
An admitted handshake can therefore register after a targeted disconnect.
Upgraded handshake tasks also run outside the upstream HTTP supervisor.

These APIs do not provide an atomic admission fence and completed targeted eviction.
The relay therefore keeps its fail-closed whole-generation drain for any allowlist removal.
It joins the old runtime before publishing the new policy.
All relay clients reconnect, including clients that remain approved.
TLS rotation and allowlist additions do not require that drain.
No public 1.2 relay API changes are required.

A drain closes relay connections, not host PTYs.
See [device relay recovery](device.md#optional-private-infrastructure) for terminal attachment and writer-lease recovery.

## Focused checks

These checks use temporary files and test fixtures. They do not deploy an external relay.

```sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts/relay -p 'test_*.py'
bash -n scripts/relay/acme-renew.sh
cargo test -p terminal-engine-remote --features relay-server --lib \
  device::relay::tests::live_relay_reload_rotates_tls_revokes_admission_and_preserves_invalid_changes -- --exact
```

The Python checks cover private snapshots, strict probes, offline renewal locks, rollback permissions, interrupted recovery, and fleet failure handling.
The Rust check covers TLS rotation, rejected reloads, revoked admission, empty admission, and detached handshake teardown.
