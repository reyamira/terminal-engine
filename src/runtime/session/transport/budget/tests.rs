use super::*;

#[test]
fn concurrent_aggregate_reservations_never_overcommit_and_lowering_preserves_usage() {
    let budget = TransportBudget::new(TransportLimits {
        input_bytes: Some(3),
        ..Default::default()
    });
    let gate = Arc::new(std::sync::Barrier::new(3));
    let workers = (0..2)
        .map(|_| {
            let budget = budget.clone();
            let gate = gate.clone();
            std::thread::spawn(move || {
                gate.wait();
                budget.reserve(Kind::Input, 3)
            })
        })
        .collect::<Vec<_>>();
    gate.wait();
    let admitted = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        admitted,
        if admitted[0] {
            vec![true, false]
        } else {
            vec![false, true]
        }
    );
    assert_eq!(budget.diagnostics().input_bytes, 3);
    budget.set_limits(TransportLimits {
        input_bytes: Some(0),
        ..Default::default()
    });
    assert_eq!(budget.diagnostics().input_bytes, 3);
    assert!(!budget.reserve(Kind::Input, 1));
    budget.release(Kind::Input, 3);
    assert_eq!(budget.diagnostics().input_bytes, 0);
    assert!(!budget.reserve(Kind::Input, 1));
    budget.set_limits(TransportLimits {
        input_bytes: Some(1),
        ..Default::default()
    });
    assert!(budget.reserve(Kind::Input, 1));
}
