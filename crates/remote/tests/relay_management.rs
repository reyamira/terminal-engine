#![cfg(all(feature = "relay-server", unix))]

#[path = "relay_management/support.rs"]
mod support;

use std::{fs, os::unix::fs::PermissionsExt};

use serde_json::json;
use support::{Fixture, Pem, Running, command, endpoint, failure, read_json, success};

#[tokio::test]
async fn expired_startup_requires_explicit_offline_renewal_and_authenticates_replacements() {
    let mut fixture = Fixture::new();
    let expired = fixture.certificate("127.0.0.1", true);
    let approved = vec![endpoint(1), endpoint(2)];
    let original = fixture.stage(&expired, &approved).await;
    fixture.bootstrap(&original).await;
    fixture.release_ports();

    failure(&mut fixture.command("serve")).await;
    assert_eq!(fixture.current(), original);
    assert!(!fixture.state.join("control.sock").exists());

    let replacement = fixture.certificate("127.0.0.1", false);
    failure(&mut fixture.renew(&replacement, false)).await;
    assert_eq!(
        fixture.current(),
        original,
        "online renewal must not fall back offline"
    );

    let stranger = Fixture::new();
    let invalid = [
        fixture.certificate("other.invalid", false),
        stranger.certificate("127.0.0.1", false),
        fixture.certificate("127.0.0.1", true),
        Pem {
            certificate: "not a certificate".into(),
            key: replacement.key.clone(),
        },
        Pem {
            certificate: replacement.certificate.clone(),
            key: expired.key.clone(),
        },
    ];
    for pem in invalid {
        failure(&mut fixture.renew(&pem, true)).await;
        assert_eq!(fixture.current(), original);
        assert!(!fixture.state.join("pending.json").exists());
        assert!(!fixture.state.join("previous.json").exists());
    }

    let old_metadata = read_json(fixture.release(&original).join("deployment.json"));
    let old_config = read_json(fixture.release(&original).join("relay.json"));
    let renewed = success(&mut fixture.renew(&replacement, true)).await;
    assert_eq!(renewed["offline"], true);
    assert!(
        renewed.get("healthy").is_none(),
        "offline activation is not live health"
    );
    let active = renewed["release"].as_str().unwrap();
    assert_ne!(active, original);
    assert_eq!(fixture.current(), active);
    assert_eq!(
        read_json(fixture.state.join("previous.json")),
        json!({"release": original})
    );
    assert_eq!(
        read_json(fixture.release(active).join("relay.json")),
        old_config
    );
    let metadata = read_json(fixture.release(active).join("deployment.json"));
    assert_eq!(metadata["probe_url"], old_metadata["probe_url"]);
    assert_eq!(metadata["custom_ca"], true);
    assert_ne!(
        metadata["certificate_sha256"],
        old_metadata["certificate_sha256"]
    );
    assert_eq!(
        fs::read(fixture.release(active).join("ca.crt")).unwrap(),
        fs::read(fixture.release(&original).join("ca.crt")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(fixture.release(active).join("relay.crt")).unwrap(),
        replacement.certificate
    );
    for (path, mode) in [
        (fixture.state.clone(), 0o700),
        (fixture.release(active), 0o700),
        (fixture.release(active).join("relay.key"), 0o600),
    ] {
        assert_eq!(
            fs::metadata(path).unwrap().permissions().mode() & 0o777,
            mode
        );
    }
    assert!(!fixture.state.join("pending.json").exists());

    let active = active.to_owned();
    let running = Running::start(&mut fixture).await;
    fixture.health(&active, 2).await;
    assert_eq!(
        fs::metadata(fixture.state.join("control.sock"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    running.stop().await;
}

#[tokio::test]
async fn interrupted_revocation_requires_recovery_without_restoring_admission() {
    let mut fixture = Fixture::new();
    let certificate = fixture.certificate("127.0.0.1", false);
    let old = fixture
        .stage(&certificate, &[endpoint(1), endpoint(2)])
        .await;
    fixture.bootstrap(&old).await;
    let target = fixture.stage(&certificate, &[endpoint(1)]).await;
    fixture.pending(&old, &target);

    failure(&mut fixture.command("serve")).await;
    failure(&mut fixture.renew(&certificate, true)).await;
    failure(fixture.command("recover").arg(&old)).await;
    assert_eq!(fixture.current(), old);
    assert_eq!(
        read_json(fixture.state.join("pending.json")),
        json!({"old": old, "new": target})
    );

    let recovered = success(fixture.command("recover").arg(&target)).await;
    assert_eq!(recovered, json!({"release": target, "offline": true}));
    assert_eq!(fixture.current(), target);
    assert!(!fixture.state.join("pending.json").exists());
    failure(fixture.command("recover").arg(&target)).await;
    let running = Running::start(&mut fixture).await;
    fixture.health(&target, 1).await;
    running.stop().await;
}

#[tokio::test]
async fn online_rotation_restores_failed_tls_but_never_restores_revoked_admission() {
    let mut fixture = Fixture::new();
    let certificate = fixture.certificate("127.0.0.1", false);
    let approved = vec![endpoint(1), endpoint(2)];
    let initial = fixture.stage(&certificate, &approved).await;
    fixture.bootstrap(&initial).await;
    let mut running = Running::start(&mut fixture).await;
    let first = fixture.health(&initial, 2).await;

    let replacement = fixture.certificate("127.0.0.1", false);
    failure(&mut fixture.renew(&replacement, true)).await;
    failure(fixture.command("bootstrap").arg(&initial)).await;
    failure(fixture.command("recover").arg(&initial)).await;
    assert_eq!(
        fixture.current(),
        initial,
        "live supervisor must hold the offline lock"
    );

    let renewed = success(&mut fixture.acme_or_renew(&replacement, false)).await;
    assert_eq!(renewed["healthy"], true);
    assert!(renewed["generation"].as_u64().unwrap() > first["generation"].as_u64().unwrap());
    let rotated = renewed["release"].as_str().unwrap();
    fixture.health(rotated, 2).await;
    let restored = success(&mut fixture.command("rollback")).await;
    assert_eq!(restored["release"], initial);
    fixture.health(&initial, 2).await;

    let wrong_hostname = fixture.certificate("other.invalid", false);
    let broken_rotation = fixture.stage(&wrong_hostname, &approved).await;
    failure(fixture.command("apply").arg(&broken_rotation)).await;
    assert_eq!(fixture.current(), initial);
    assert!(!fixture.state.join("pending.json").exists());
    fixture.health(&initial, 2).await;

    // Existing newline-delimited Unix control clients still observe the live release.
    let legacy = fixture.control(json!({"op": "status"})).await;
    assert_eq!(legacy["release"], initial);
    assert_eq!(legacy["healthy"], true);
    let stale = fixture
        .control(json!({"op": "apply", "release": broken_rotation, "expected": rotated}))
        .await;
    assert!(stale.get("error").is_some());
    assert_eq!(fixture.current(), initial);

    let revoked = fixture.stage(&certificate, &[endpoint(1)]).await;
    let report = success(fixture.command("apply").arg(&revoked)).await;
    assert_eq!(report["reconnect_required"], true);
    failure(fixture.command("rollback").arg(&initial)).await;
    fixture.health(&revoked, 1).await;

    let failed_revocation = fixture.stage(&wrong_hostname, &[]).await;
    failure(fixture.command("apply").arg(&failed_revocation)).await;
    running.exited().await;
    assert_eq!(fixture.current(), failed_revocation);
    assert_eq!(
        read_json(fixture.state.join("pending.json")),
        json!({"old": revoked, "new": failed_revocation})
    );
    assert!(!fixture.state.join("control.sock").exists());
    failure(fixture.command("recover").arg(&revoked)).await;
    assert_eq!(fixture.current(), failed_revocation);
    success(fixture.command("recover").arg(&failed_revocation)).await;
    let renewed = success(&mut fixture.renew(&replacement, true)).await;
    let final_release = renewed["release"].as_str().unwrap();
    assert_eq!(
        read_json(fixture.release(final_release).join("relay.json"))["approved"],
        json!([])
    );
    let running = Running::start(&mut fixture).await;
    fixture.health(final_release, 0).await;
    running.stop().await;
}

#[tokio::test]
async fn fleet_rotation_restores_already_changed_nodes_when_a_later_probe_fails() {
    let mut east = Fixture::new();
    let mut west = Fixture::new();
    let approved = vec![endpoint(1)];
    let east_cert = east.certificate("127.0.0.1", false);
    let west_cert = west.certificate("127.0.0.1", false);
    let east_old = east.stage(&east_cert, &approved).await;
    let west_old = west.stage(&west_cert, &approved).await;
    east.bootstrap(&east_old).await;
    west.bootstrap(&west_old).await;
    let mut east_running = Running::start(&mut east).await;
    let mut west_running = Running::start(&mut west).await;

    let east_new = east
        .stage(&east.certificate("127.0.0.1", false), &approved)
        .await;
    let west_new = west
        .stage(&west.certificate("other.invalid", false), &approved)
        .await;
    let manifest = east.root.path().join("fleet.json");
    support::write_json(
        &manifest,
        json!([
            {"state": east.state, "release": east_new},
            {"state": west.state, "release": west_new},
        ]),
    );
    failure(command("fleet").arg(&manifest)).await;
    assert_eq!(east.current(), east_old);
    assert_eq!(west.current(), west_old);
    assert!(!east.state.join("pending.json").exists());
    assert!(!west.state.join("pending.json").exists());
    east.health(&east_old, 1).await;
    west.health(&west_old, 1).await;

    let west_new = west
        .stage(&west.certificate("127.0.0.1", false), &approved)
        .await;
    support::write_json(
        &manifest,
        json!([
            {"state": east.state, "release": east_new},
            {"state": west.state, "release": west_new},
        ]),
    );
    assert_eq!(
        success(command("fleet").arg(&manifest)).await,
        json!({"healthy": true, "relays": 2})
    );
    east.health(&east_new, 1).await;
    west.health(&west_new, 1).await;
    // Failure on the first node leaves the second unattempted. Quarantine must
    // select its candidate and stop it instead of retaining revoked admission.
    let east_revoked = east
        .stage(&east.certificate("other.invalid", false), &[])
        .await;
    let west_revoked = west.stage(&west.certificate("127.0.0.1", false), &[]).await;
    support::write_json(
        &manifest,
        json!([
            {"state": east.state, "release": east_revoked},
            {"state": west.state, "release": west_revoked},
        ]),
    );
    failure(command("fleet").arg(&manifest)).await;
    east_running.exited().await;
    west_running.exited().await;
    for (fixture, old, target) in [
        (&east, &east_new, &east_revoked),
        (&west, &west_new, &west_revoked),
    ] {
        assert_eq!(fixture.current(), *target);
        assert_eq!(
            read_json(fixture.state.join("pending.json")),
            json!({"old": old, "new": target})
        );
        assert!(!fixture.state.join("control.sock").exists());
        failure(fixture.command("recover").arg(old)).await;
        success(fixture.command("recover").arg(target)).await;
        assert_eq!(
            read_json(fixture.release(target).join("relay.json"))["approved"],
            json!([])
        );
    }
}
