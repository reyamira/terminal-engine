use super::*;
use crate::execution::transport::testing::{Peer, operation};
use std::sync::atomic::Ordering;

#[tokio::test]
async fn execution_group_keeps_host_order_and_isolates_errors() {
    let first = Peer::start(&[("echo", operation("printf first"))]).await;
    let second = Peer::start(&[("echo", operation("printf second"))]).await;
    let reports = Coordinator::new(2)
        .unwrap()
        .run(
            vec![
                HostPlan {
                    client: first.client.clone(),
                    commands: vec![Command::new("echo", 1), Command::new("echo", 2)],
                },
                HostPlan {
                    client: second.client.clone(),
                    commands: vec![Command::new("denied", 1), Command::new("echo", 2)],
                },
            ],
            Instant::now() + Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(reports[0].peer, first.host.id());
    assert_eq!(reports[1].peer, second.host.id());
    for command in &reports[0].commands {
        let CommandOutcome::Completed { task, result } = &command.outcome else {
            panic!("{command:?}")
        };
        assert_eq!(task.sequence, command.command.sequence);
        assert_eq!(result.status, Status::Succeeded);
        assert_eq!(result.stdout.bytes, b"first");
    }
    assert!(matches!(
        &reports[1].commands[0].outcome,
        CommandOutcome::Failed {
            task: None,
            error: Error::Denied
        }
    ));
    assert!(matches!(
        &reports[1].commands[1].outcome,
        CommandOutcome::NotSubmitted
    ));
    assert_eq!(first.client.last_sequence().await.unwrap(), 2);
    assert_eq!(second.client.last_sequence().await.unwrap(), 0);
    first.shutdown().await;
    second.shutdown().await;
}

#[tokio::test]
async fn execution_group_cancellation_stops_active_and_queued_hosts() {
    let mut first = Peer::start_bounded(&[("hold", operation("exec /bin/sleep 30"))], 1).await;
    let second = Peer::start(&[("echo", operation("printf unexpected"))]).await;
    let command = Command::new("hold", 1);
    let id = command.id;
    let cancel = CancellationToken::new();
    let runner = {
        let cancel = cancel.clone();
        let plans = vec![
            HostPlan {
                client: first.client.clone(),
                commands: vec![command, Command::new("hold", 2)],
            },
            HostPlan {
                client: second.client.clone(),
                commands: vec![Command::new("echo", 1)],
            },
        ];
        tokio::spawn(async move {
            Coordinator::new(1)
                .unwrap()
                .run(plans, Instant::now() + Duration::from_secs(2), cancel)
                .await
                .unwrap()
        })
    };
    assert_eq!(first.waits.recv().await.unwrap(), id);
    cancel.cancel();
    let reports = tokio::time::timeout(Duration::from_secs(1), runner)
        .await
        .expect("group cancellation retained the only request slot")
        .unwrap();
    assert!(matches!(
        &reports[0].commands[0].outcome,
        CommandOutcome::Stopped {
            reason: StopReason::Cancelled,
            cancellation: Ok(_),
            ..
        }
    ));
    assert!(matches!(
        &reports[0].commands[1].outcome,
        CommandOutcome::NotSubmitted
    ));
    assert!(matches!(
        &reports[1].commands[0].outcome,
        CommandOutcome::NotSubmitted
    ));
    assert_eq!(
        first
            .client
            .wait(id, Duration::from_secs(1))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    assert_eq!(second.client.last_sequence().await.unwrap(), 0);
    first.shutdown().await;
    second.shutdown().await;
}

#[tokio::test]
async fn execution_group_deadline_preserves_remote_uncertainty() {
    let mut peer = Peer::start(&[("hold", operation("exec /bin/sleep 30"))]).await;
    let command = Command::new("hold", 1);
    let id = command.id;
    let client = peer.client.clone();
    let runner = tokio::spawn(async move {
        Coordinator::new(1)
            .unwrap()
            .run(
                vec![HostPlan {
                    client,
                    commands: vec![command, Command::new("hold", 2)],
                }],
                Instant::now() + Duration::from_millis(200),
                CancellationToken::new(),
            )
            .await
            .unwrap()
    });
    assert_eq!(peer.submissions.recv().await.unwrap(), id);
    let reports = runner.await.unwrap();
    assert!(matches!(
        &reports[0].commands[0].outcome,
        CommandOutcome::Stopped {
            reason: StopReason::Deadline,
            cancellation: Err(_),
            ..
        }
    ));
    assert!(matches!(
        &reports[0].commands[1].outcome,
        CommandOutcome::NotSubmitted
    ));
    // The coordinator cannot claim remote cancellation once its deadline expires.
    peer.client.cancel(id).await.unwrap();
    assert_eq!(
        peer.client
            .wait(id, Duration::from_secs(1))
            .await
            .unwrap()
            .status,
        Status::Cancelled
    );
    assert_eq!(peer.client.last_sequence().await.unwrap(), 1);
    peer.shutdown().await;
}

#[tokio::test]
async fn execution_group_never_resubmits_after_a_lost_reply() {
    let peer = Peer::start(&[("echo", operation("printf once"))]).await;
    peer.behavior.store(3, Ordering::SeqCst);
    let command = Command::new("echo", 1);
    let id = command.id;
    let reports = Coordinator::new(1)
        .unwrap()
        .run(
            vec![HostPlan {
                client: peer.client.clone(),
                commands: vec![command, Command::new("echo", 2)],
            }],
            Instant::now() + Duration::from_secs(2),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert!(matches!(
        &reports[0].commands[0].outcome,
        CommandOutcome::Failed {
            task: None,
            error: Error::Uncertain(_)
        }
    ));
    assert!(matches!(
        &reports[0].commands[1].outcome,
        CommandOutcome::NotSubmitted
    ));
    peer.behavior.store(0, Ordering::SeqCst);
    let client = peer.reconnect().await;
    assert_eq!(client.last_sequence().await.unwrap(), 1);
    assert_eq!(
        client
            .wait(id, Duration::from_secs(1))
            .await
            .unwrap()
            .status,
        Status::Succeeded
    );
    peer.shutdown().await;
}

#[tokio::test]
async fn execution_group_rejects_invalid_plans_before_any_submission() {
    let peer = Peer::start(&[("echo", operation("printf unused"))]).await;
    let coordinator = Coordinator::new(1).unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    assert!(
        coordinator
            .run(
                vec![HostPlan {
                    client: peer.client.clone(),
                    commands: vec![Command::new("echo", 2), Command::new("echo", 1)]
                }],
                deadline,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert!(
        coordinator
            .run(
                vec![
                    HostPlan {
                        client: peer.client.clone(),
                        commands: vec![Command::new("echo", 1)]
                    },
                    HostPlan {
                        client: peer.client.clone(),
                        commands: vec![Command::new("echo", 2)]
                    }
                ],
                deadline,
                CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert_eq!(peer.client.last_sequence().await.unwrap(), 0);
    peer.shutdown().await;
}

#[tokio::test]
async fn owner_group_limits_admit_larger_plans_and_reject_before_submission() {
    let peer = Peer::start(&[("echo", operation("printf unused"))]).await;
    let mut limits = CoordinatorLimits::default();
    limits.parallel_hosts = 33;
    limits.hosts = 65;
    limits.commands = 257;
    let coordinator = Coordinator::with_limits(limits.clone()).unwrap();
    assert_eq!(coordinator.limits(), &limits);
    let commands: Vec<_> = (1..=257)
        .map(|sequence| Command::new("echo", sequence))
        .collect();
    let plan = HostPlan::new(peer.client.clone(), commands);
    validate(std::slice::from_ref(&plan), coordinator.limits()).unwrap();
    let mut denied = limits;
    denied.commands = 256;
    let coordinator = Coordinator::with_limits(denied).unwrap();
    assert!(matches!(
        coordinator
            .run(
                vec![plan],
                Instant::now() + Duration::from_secs(1),
                CancellationToken::new(),
            )
            .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(peer.client.last_sequence().await.unwrap(), 0);
    peer.shutdown().await;
}
