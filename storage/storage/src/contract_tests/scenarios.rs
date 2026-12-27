//! Reusable scenario bodies. These functions name only [`Fixture`], never a
//! concrete store or remote implementation.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;

use crate::{Envelope, ErrorKind, StorageError, SyncFailure, SyncResult};

use super::domain::{
    self, event, group_created, EVENT_A, EVENT_B, EVENT_C, EVENT_D, EVENT_E, EVENT_F,
};
use super::{
    assert_pushed, assert_same_bytes, assert_storage, byte_map, raw_bytes, Fixture, LocalState,
    WriteGate,
};

fn remote_events<F: Fixture>(fixture: &F, remote: &F::Remote) -> Vec<Envelope> {
    fixture
        .inspect_remote(remote)
        .unwrap()
        .expect("remote state must be present")
        .envelopes()
        .unwrap()
}

fn assert_converged<F: Fixture>(
    fixture: &F,
    stores: &[F::Store],
    remote: &F::Remote,
    expected: &[Envelope],
) {
    let expected = byte_map(expected);
    for store in stores {
        let local = fixture.inspect_local(store).unwrap();
        assert_eq!(byte_map(&local.snapshot.events), expected);
        assert!(local.snapshot.pending_ids.is_empty());
    }
    assert_eq!(byte_map(&remote_events(fixture, remote)), expected);
}

pub fn case_20<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let a = fixture.bind(&remote);
    let b = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    fixture.append(&a, std::slice::from_ref(&created));
    fixture.append(&b, &[created.clone(), event(EVENT_B, "entity.added", &[])]);

    for result in [
        fixture.sync_accept(&a),
        fixture.sync_accept(&b),
        fixture.sync_accept(&a),
    ] {
        assert_pushed(&result);
    }
    let expected = [created, event(EVENT_B, "entity.added", &[])];
    assert_converged(fixture, &[a, b], &remote, &expected);
}

pub fn case_36<F: Fixture>(fixture: &F) -> SyncResult<String> {
    let store = fixture.unbound();
    fixture.append(&store, &[group_created(EVENT_A)]);
    let before = fixture.inspect_local(&store).unwrap();
    let result = fixture.sync_accept(&store);
    let after = fixture.inspect_local(&store).unwrap();
    assert_eq!(before.snapshot, after.snapshot);
    assert_eq!(before.snapshot.pending_ids, after.snapshot.pending_ids);
    assert_eq!(before.counters, after.counters, "unbound sync made contact");
    result
}

pub fn case_83<F: Fixture>(fixture: &F) {
    for present in [false, true] {
        let remote = fixture.new_remote();
        if present {
            fixture.seed(&remote, &[]).unwrap();
        }
        let store = fixture.bind(&remote);
        let result = fixture.sync_accept(&store);
        assert_storage(&result, ErrorKind::NotFound);
        assert!(matches!(result.failure, Some(SyncFailure::Storage(_))));
    }
}

pub fn case_21<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let created = group_created(EVENT_A);
    fixture
        .seed(&remote, std::slice::from_ref(&created))
        .unwrap();
    let a = fixture.bind(&remote);
    let b = fixture.bind(&remote);
    fixture.append(&a, std::slice::from_ref(&created));
    fixture.append(&b, std::slice::from_ref(&created));

    for store in [&a, &b, &a, &b] {
        let result = fixture.sync_accept(store);
        assert_pushed(&result);
        assert_eq!(result.integrated, 0);
        let local = fixture.inspect_local(store).unwrap();
        assert_eq!(local.snapshot.events.len(), 1);
        assert!(local.snapshot.pending_ids.is_empty());
    }
    assert_eq!(remote_events(fixture, &remote).len(), 1);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);
}

pub fn case_22<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let local = domain::envelope(
        domain::ACTOR,
        domain::AT,
        EVENT_B,
        "expense.updated",
        domain::object(vec![("x", domain::string("local"))]),
        &[],
        None,
    );
    let remote_conflict = domain::envelope(
        domain::ACTOR,
        domain::AT,
        EVENT_B,
        "expense.updated",
        domain::object(vec![("x", domain::string("remote"))]),
        &[],
        None,
    );
    fixture.append(&store, &[created.clone(), local.clone()]);
    fixture
        .seed(&remote, &[created.clone(), remote_conflict])
        .unwrap();
    let before = fixture.inspect_local(&store).unwrap();
    let calls = AtomicUsize::new(0);

    let result = fixture.sync(&store, &mut |snapshot| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert!(snapshot.delta().is_empty());
        Ok(())
    });
    assert_storage(&result, ErrorKind::IdConflict);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let after = fixture.inspect_local(&store).unwrap();
    assert_eq!(after.snapshot, before.snapshot);
    assert!(after.accepted.is_none());
    assert!(after.unsettled.is_none());
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);

    let control_remote = fixture.new_remote();
    let control = fixture.bind(&control_remote);
    fixture.append(&control, &[created.clone(), local]);
    fixture
        .seed(
            &control_remote,
            &[created, event(EVENT_C, "expense.updated", &[])],
        )
        .unwrap();
    let control_result = fixture.sync_accept(&control);
    assert_pushed(&control_result);
    assert_eq!(control_result.integrated, 1);
}

pub fn case_24<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    fixture.append(&store, &[group_created(EVENT_A)]);
    fixture
        .seed(
            &remote,
            &[group_created(EVENT_B), event(EVENT_C, "entity.added", &[])],
        )
        .unwrap();
    let before = fixture.inspect_local(&store).unwrap();
    let calls = AtomicUsize::new(0);
    let result = fixture.sync(&store, &mut |snapshot| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(snapshot.delta().len(), 2);
        Ok(())
    });
    assert_storage(&result, ErrorKind::InvalidData);
    assert_ne!(
        result.storage_error().map(|error| error.kind()),
        Some(ErrorKind::IdConflict)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let after = fixture.inspect_local(&store).unwrap();
    assert_eq!(after.snapshot, before.snapshot);
    assert!(after.accepted.is_none());
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);
}

pub fn case_35<F: Fixture>(fixture: &F) {
    for present_empty in [false, true] {
        let remote = fixture.new_remote();
        let store = fixture.bind(&remote);
        let created = group_created(EVENT_A);
        fixture.append(&store, std::slice::from_ref(&created));
        if present_empty {
            fixture.seed(&remote, &[]).unwrap();
        }
        let before = fixture.inspect_local(&store).unwrap();
        let calls = AtomicUsize::new(0);
        let result = fixture.sync(&store, &mut |snapshot| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert!(snapshot.delta().is_empty());
            Err("core says no".to_owned())
        });
        assert_eq!(
            result.core_refusal().map(String::as_str),
            Some("core says no")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let after = fixture.inspect_local(&store).unwrap();
        assert_eq!(after.snapshot, before.snapshot);
        assert!(after.accepted.is_none());
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);
        assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);

        let control = fixture.sync_accept(&store);
        assert_pushed(&control);
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 1);
    }

    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let extra = event(EVENT_B, "entity.added", &[]);
    fixture.append(&store, std::slice::from_ref(&created));
    fixture.seed(&remote, &[created, extra.clone()]).unwrap();
    let result = fixture.sync(&store, &mut |snapshot| {
        assert_eq!(snapshot.delta(), std::slice::from_ref(&extra));
        Err("refused fetched delta".to_owned())
    });
    assert_eq!(
        result.core_refusal().map(String::as_str),
        Some("refused fetched delta")
    );
    assert_eq!(
        fixture.inspect_local(&store).unwrap().snapshot.events.len(),
        1
    );
    assert!(fixture.inspect_local(&store).unwrap().accepted.is_none());
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);
}

pub fn case_37<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let events = [group_created(EVENT_A), event(EVENT_B, "entity.added", &[])];
    fixture.seed(&remote, &events).unwrap();
    let store = fixture.bind(&remote);
    fixture.append(&store, &events);
    let result = fixture.sync_accept(&store);
    assert_pushed(&result);
    assert_eq!(result.integrated, 0);
    let local = fixture.inspect_local(&store).unwrap();
    assert!(local.snapshot.pending_ids.is_empty());
    assert!(local.unsettled.is_none());
    assert_eq!(fixture.remote_counters(&remote).unwrap().observations, 1);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);
}

pub fn case_38<F: Fixture>(fixture: &F, reject: bool) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let local = event(EVENT_B, "entity.added", &[]);
    let remote_one = event(EVENT_C, "entity.added", &[]);
    let remote_two = event(EVENT_D, "entity.added", &[]);
    fixture.append(&store, &[created.clone(), local]);
    fixture
        .seed(&remote, &[created, remote_one, remote_two])
        .unwrap();
    // Capture the expected accepted token and exact bytes before injecting the
    // rejection or running any stage.
    let initial = fixture.inspect_remote(&remote).unwrap().unwrap();
    if reject {
        fixture
            .reject_next_write(
                &remote,
                StorageError::new(ErrorKind::Rejected, "injected rejection"),
            )
            .unwrap();
    }
    let result = fixture.sync_accept(&store);
    if !reject {
        assert_pushed(&result);
        assert_eq!(result.integrated, 2);
        let local = fixture.inspect_local(&store).unwrap();
        assert!(local.snapshot.pending_ids.is_empty());
        assert!(local.unsettled.is_none());
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 1);
        assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);
        return;
    }

    assert_eq!(result.integrated, 2);
    assert!(!result.pushed);
    assert_storage(&result, ErrorKind::Rejected);
    assert_eq!(
        result.storage_error().unwrap().message(),
        "injected rejection"
    );
    let inspection = fixture.inspect_local(&store).unwrap();
    assert_eq!(inspection.snapshot.events.len(), 4);
    assert_eq!(inspection.snapshot.pending_ids, vec![EVENT_B]);
    let accepted = inspection.accepted.unwrap();
    assert_eq!(accepted.token, initial.token);
    assert_eq!(raw_bytes(&accepted.baseline), initial.event_bytes);
    assert!(inspection.unsettled.is_none());
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 1);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);

    let retry = fixture.sync_accept(&store);
    assert_pushed(&retry);
    assert_eq!(retry.integrated, 0);
    // Inspect normal push cleanup before any subsequent load.
    let confirmed = fixture.inspect_remote(&remote).unwrap().unwrap();
    let local = fixture.inspect_local(&store).unwrap();
    assert!(local.unsettled.is_none());
    assert!(local.snapshot.pending_ids.is_empty());
    let accepted = local.accepted.unwrap();
    assert_eq!(accepted.token, confirmed.token);
    assert_eq!(raw_bytes(&accepted.baseline), confirmed.event_bytes);
    assert_eq!(local.snapshot.events.len(), 4);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 2);
}

pub fn case_39<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let local = event(EVENT_B, "entity.added", &[]);
    let first_remote = event(EVENT_C, "entity.added", &[]);
    let later_remote = event(EVENT_D, "entity.added", &[]);
    fixture.append(&store, &[created.clone(), local.clone()]);
    fixture
        .seed(&remote, &[created.clone(), first_remote.clone()])
        .unwrap();
    let initial_token = fixture.inspect_remote(&remote).unwrap().unwrap().token;
    fixture
        .move_before_next_write(
            &remote,
            raw_bytes(&[created, first_remote, later_remote.clone()]),
        )
        .unwrap();
    let calls = AtomicUsize::new(0);

    let result = fixture.sync(&store, &mut |snapshot| {
        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call == 2 {
            assert_eq!(snapshot.delta(), std::slice::from_ref(&later_remote));
            Err("later refusal".to_owned())
        } else {
            Ok(())
        }
    });
    assert_eq!(result.integrated, 1);
    assert_eq!(
        result.core_refusal().map(String::as_str),
        Some("later refusal")
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let inspection = fixture.inspect_local(&store).unwrap();
    assert_eq!(inspection.snapshot.events.len(), 3);
    assert!(inspection
        .snapshot
        .events
        .iter()
        .any(|event| event.id() == EVENT_C));
    assert!(!inspection
        .snapshot
        .events
        .iter()
        .any(|event| event.id() == EVENT_D));
    assert_eq!(inspection.snapshot.pending_ids, vec![EVENT_B]);
    assert_eq!(inspection.accepted.unwrap().token, initial_token);
    assert!(inspection.unsettled.is_none());
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 1);

    let retry = fixture.sync_accept(&store);
    assert_pushed(&retry);
    assert_eq!(retry.integrated, 1);
    assert_converged(
        fixture,
        &[store],
        &remote,
        &[
            group_created(EVENT_A),
            local,
            event(EVENT_C, "entity.added", &[]),
            later_remote,
        ],
    );
}

pub fn case_82<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let events = [
        group_created(EVENT_A),
        event(EVENT_B, "entity.added", &[]),
        event(EVENT_C, "expense.created", &[EVENT_B]),
    ];
    fixture.seed(&remote, &events).unwrap();
    let store = fixture.bind(&remote);
    let calls = AtomicUsize::new(0);
    let result = fixture.sync(&store, &mut |snapshot| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(snapshot.delta(), &events);
        Ok(())
    });
    assert_pushed(&result);
    assert_eq!(result.integrated, 3);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_converged(fixture, &[store], &remote, &events);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 0);
}

pub fn case_25<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let local = event(EVENT_B, "entity.added", &[]);
    let remote_addition = event(EVENT_C, "entity.added", &[]);
    fixture.append(&store, &[created.clone(), local.clone()]);
    fixture
        .seed(&remote, std::slice::from_ref(&created))
        .unwrap();
    fixture
        .move_before_next_write(
            &remote,
            raw_bytes(&[created.clone(), remote_addition.clone()]),
        )
        .unwrap();
    let calls = AtomicUsize::new(0);

    let result = fixture.sync(&store, &mut |snapshot| {
        let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call == 2 {
            assert_eq!(snapshot.delta(), std::slice::from_ref(&remote_addition));
        }
        Ok(())
    });
    assert_pushed(&result);
    assert_eq!(result.integrated, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 1);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 2);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);
    assert_converged(
        fixture,
        &[store],
        &remote,
        &[created, local, remote_addition],
    );
}

pub fn case_26<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let local = event(EVENT_F, "entity.added", &[]);
    let additions = [
        event(EVENT_B, "entity.added", &[]),
        event(EVENT_C, "entity.added", &[]),
        event(EVENT_D, "entity.added", &[]),
        event(EVENT_E, "entity.added", &[]),
    ];
    fixture.append(&store, &[created.clone(), local.clone()]);
    for end in 1..=additions.len() {
        let mut state = vec![created.clone()];
        state.extend(additions[..end].iter().cloned());
        fixture
            .move_before_next_write(&remote, raw_bytes(&state))
            .unwrap();
    }
    let calls = AtomicUsize::new(0);
    let result = fixture.sync(&store, &mut |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });

    assert_eq!(result.integrated, 3);
    assert!(!result.pushed);
    assert_storage(&result, ErrorKind::RemoteBusy);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 4);
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 4);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);
    let inspection = fixture.inspect_local(&store).unwrap();
    assert_eq!(inspection.counters.movements, 4);
    assert!(inspection.unsettled.is_none());
    assert_eq!(inspection.snapshot.events.len(), 5);
    assert_eq!(inspection.snapshot.pending_ids, vec![EVENT_F]);
    for id in [EVENT_B, EVENT_C, EVENT_D] {
        assert!(inspection
            .snapshot
            .events
            .iter()
            .any(|event| event.id() == id));
    }
    assert!(!inspection
        .snapshot
        .events
        .iter()
        .any(|event| event.id() == EVENT_E));

    let retry = fixture.sync_accept(&store);
    assert_pushed(&retry);
    assert_eq!(retry.integrated, 1);
    let mut expected = vec![created, local];
    expected.extend(additions);
    assert_converged(fixture, &[store], &remote, &expected);
}

pub struct RaceOutcome<F: Fixture> {
    pub a: F::Store,
    pub b: F::Store,
    pub remote: F::Remote,
    pub remote_events: Vec<Envelope>,
    pub a_state: LocalState<F::Revision, F::Token>,
    pub b_state: LocalState<F::Revision, F::Token>,
    pub a_delta_log: Vec<Vec<String>>,
    pub b_delta_log: Vec<Vec<String>>,
    pub a_calls: usize,
    pub b_calls: usize,
}

fn race_events() -> [Envelope; 3] {
    [
        group_created(EVENT_A),
        domain::entity_added(domain::ACTOR, domain::AT, EVENT_B, domain::ACTOR, "Ana"),
        domain::entity_added(domain::ACTOR_B, domain::AT, EVENT_C, domain::ACTOR_B, "Bo"),
    ]
}

fn race_fixture<F: Fixture>(fixture: &F, absent: bool, kind: WriteGate) -> RaceOutcome<F> {
    let remote = fixture.new_remote();
    let events = race_events();
    if !absent {
        fixture
            .seed(&remote, std::slice::from_ref(&events[0]))
            .unwrap();
    }
    let a = fixture.bind(&remote);
    let b = fixture.bind(&remote);
    fixture.append(&a, &[events[0].clone(), events[1].clone()]);
    fixture.append(&b, &[events[0].clone(), events[2].clone()]);

    let start_barrier = Arc::new(Barrier::new(3));
    let write_barrier = Arc::new(Barrier::new(2));
    fixture
        .gate_next_writes(&remote, Arc::clone(&write_barrier), 2, kind)
        .unwrap();
    let a_calls = Arc::new(AtomicUsize::new(0));
    let b_calls = Arc::new(AtomicUsize::new(0));
    let a_deltas = Arc::new(Mutex::new(Vec::new()));
    let b_deltas = Arc::new(Mutex::new(Vec::new()));
    let (first, second) = thread::scope(|scope| {
        let mut handles = Vec::new();
        for (store, calls, deltas) in [(&a, &a_calls, &a_deltas), (&b, &b_calls, &b_deltas)] {
            let store = store.clone();
            let calls = Arc::clone(calls);
            let deltas = Arc::clone(deltas);
            let start_barrier = Arc::clone(&start_barrier);
            handles.push(scope.spawn(move || {
                start_barrier.wait();
                fixture.sync(&store, &mut |snapshot| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    deltas.lock().unwrap().push(
                        snapshot
                            .delta()
                            .iter()
                            .map(|event| event.id().to_owned())
                            .collect(),
                    );
                    Ok(())
                })
            }));
        }
        start_barrier.wait();
        (
            handles.remove(0).join().unwrap(),
            handles.remove(0).join().unwrap(),
        )
    });
    assert_pushed(&first);
    assert_pushed(&second);
    // Capture all race evidence before any additional sync or load.
    let remote_events = remote_events(fixture, &remote);
    let a_state = fixture.inspect_local(&a).unwrap();
    let b_state = fixture.inspect_local(&b).unwrap();
    let a_delta_log = a_deltas.lock().unwrap().clone();
    let b_delta_log = b_deltas.lock().unwrap().clone();
    RaceOutcome {
        a,
        b,
        remote,
        remote_events,
        a_state,
        b_state,
        a_delta_log,
        b_delta_log,
        a_calls: a_calls.load(Ordering::SeqCst),
        b_calls: b_calls.load(Ordering::SeqCst),
    }
}

pub fn cross_device_cas<F: Fixture>(fixture: &F, absent: bool) {
    let outcome = race_fixture(fixture, absent, WriteGate::Atomic);
    let RaceOutcome {
        a,
        b,
        remote,
        remote_events,
        a_state,
        b_state,
        a_delta_log,
        b_delta_log,
        a_calls,
        b_calls,
    } = outcome;
    // The shared remote must already hold the exact union when both racers
    // return, before either device performs another sync.
    assert_same_bytes(&remote_events, &race_events());
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 3);
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 1);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);

    let a_movements = a_state.counters.movements;
    let b_movements = b_state.counters.movements;
    assert_eq!(a_movements + b_movements, 1, "loser must receive movement");
    let (loser_state, loser_deltas, incoming_id, winner_state, winner_deltas) = if a_movements == 1
    {
        (&a_state, &a_delta_log, EVENT_C, &b_state, &b_delta_log)
    } else {
        assert_eq!(b_movements, 1);
        (&b_state, &b_delta_log, EVENT_B, &a_state, &a_delta_log)
    };
    assert_eq!(
        loser_state.counters.loads, 2,
        "loser did not freshly reload"
    );
    assert_eq!(
        loser_state.counters.fetches, 2,
        "loser did not freshly fetch"
    );
    assert_eq!(loser_deltas.len(), 2, "loser did not revalidate");
    assert!(loser_deltas[0].is_empty());
    assert_eq!(
        loser_deltas[1],
        vec![incoming_id.to_owned()],
        "second validation missed the winner's event"
    );
    assert_eq!(winner_state.counters.loads, 1);
    assert_eq!(winner_state.counters.fetches, 1);
    assert_eq!(winner_deltas.len(), 1);
    assert!(winner_deltas[0].is_empty());

    let mut validations = [a_calls, b_calls];
    validations.sort_unstable();
    assert_eq!(validations, [1, 2], "aggregate validation counts changed");
    assert_eq!(a_calls, a_delta_log.len());
    assert_eq!(b_calls, b_delta_log.len());

    for store in [&a, &b] {
        assert_pushed(&fixture.sync_accept(store));
    }
    assert_converged(fixture, &[a, b], &remote, &race_events());
}

pub fn non_atomic_race<F: Fixture>(fixture: &F, absent: bool) {
    let outcome = race_fixture(fixture, absent, WriteGate::NonAtomic);
    let RaceOutcome {
        a_state,
        b_state,
        remote,
        remote_events,
        a_calls,
        b_calls,
        ..
    } = outcome;
    assert_eq!(a_calls, 1);
    assert_eq!(b_calls, 1);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 2);
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 0);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);

    let expected = byte_map(&race_events());
    let remote = byte_map(&remote_events);
    let a_local = byte_map(&a_state.snapshot.events);
    let b_local = byte_map(&b_state.snapshot.events);
    assert_ne!(remote, expected, "broken fixture must lose one update");
    assert!(remote == a_local || remote == b_local);
    assert_eq!(remote.len(), expected.len() - 1);
}

pub fn serial_race_control<F: Fixture>(fixture: &F, absent: bool) {
    let remote = fixture.new_remote();
    let events = race_events();
    if !absent {
        fixture
            .seed(&remote, std::slice::from_ref(&events[0]))
            .unwrap();
    }
    let a = fixture.bind(&remote);
    let b = fixture.bind(&remote);
    fixture.append(&a, &[events[0].clone(), events[1].clone()]);
    fixture.append(&b, &[events[0].clone(), events[2].clone()]);
    for result in [
        fixture.sync_accept(&a),
        fixture.sync_accept(&b),
        fixture.sync_accept(&a),
    ] {
        assert_pushed(&result);
    }
    assert_converged(fixture, &[a, b], &remote, &events);
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 0);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 2);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);
}

pub struct DuplicateNameScenario {
    pub created: Envelope,
    pub first: Envelope,
    pub second: Envelope,
}

fn entity_parts(event: &Envelope) -> (String, String) {
    let payload = event.value().view().get("payload").unwrap();
    let entity = payload.get("entity").expect("nested entity object");
    (
        entity
            .get("id")
            .and_then(|value| value.as_str())
            .unwrap()
            .to_owned(),
        entity
            .get("display_name")
            .and_then(|value| value.as_str())
            .unwrap()
            .to_owned(),
    )
}

pub fn case_105<F: Fixture>(fixture: &F, scenario: &DuplicateNameScenario) {
    let (first_id, first_name) = entity_parts(&scenario.first);
    let (second_id, second_name) = entity_parts(&scenario.second);
    assert_ne!(first_id, second_id);
    assert_eq!(first_name, second_name);
    assert!(domain::previous_ids(&scenario.first).is_empty());
    assert!(domain::previous_ids(&scenario.second).is_empty());
    domain::validate_history(&[
        scenario.created.clone(),
        scenario.first.clone(),
        scenario.second.clone(),
    ]);

    let remote = fixture.new_remote();
    let a = fixture.bind(&remote);
    let b = fixture.bind(&remote);
    fixture.append(&a, &[scenario.created.clone(), scenario.first.clone()]);
    fixture.append(&b, &[scenario.created.clone(), scenario.second.clone()]);
    for result in [
        fixture.sync_accept(&a),
        fixture.sync_accept(&b),
        fixture.sync_accept(&a),
    ] {
        assert_pushed(&result);
    }
    let expected = [
        scenario.created.clone(),
        scenario.first.clone(),
        scenario.second.clone(),
    ];
    assert_converged(fixture, &[a.clone(), b.clone()], &remote, &expected);
    let writes = fixture.remote_counters(&remote).unwrap().writes;
    for store in [&a, &b] {
        let repeated = fixture.sync_accept(store);
        assert_pushed(&repeated);
        assert_eq!(repeated.integrated, 0);
        assert_eq!(
            fixture.inspect_local(store).unwrap().snapshot.events.len(),
            expected.len()
        );
    }
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, writes);
}

pub struct EarlyResolutionScenario {
    pub common: Vec<Envelope>,
    pub early: Envelope,
    pub later: Vec<Envelope>,
    pub reviewed_heads: Vec<String>,
}

impl EarlyResolutionScenario {
    fn expected(&self) -> Vec<Envelope> {
        let mut events = self.common.clone();
        events.push(self.early.clone());
        events.extend(self.later.clone());
        events
    }

    fn validate(&self) {
        let expected = self.expected();
        domain::validate_history(&expected);
        let heads: Vec<&str> = self.reviewed_heads.iter().map(String::as_str).collect();
        domain::assert_reviewed_heads(&self.early, &heads);
        let later_ids: std::collections::BTreeSet<&str> =
            self.later.iter().map(|event| event.id()).collect();
        let head_ids: std::collections::BTreeSet<&str> =
            self.reviewed_heads.iter().map(String::as_str).collect();
        assert_eq!(
            later_ids, head_ids,
            "later deliveries must be the reviewed heads"
        );
        assert!(!self
            .common
            .iter()
            .any(|event| event.id() == self.early.id()));
        assert!(self
            .common
            .iter()
            .all(|event| !self.reviewed_heads.iter().any(|id| id == event.id())));
    }
}

pub fn case_106<F: Fixture>(fixture: &F, scenario: &EarlyResolutionScenario) {
    scenario.validate();
    let remote = fixture.new_remote();
    let a = fixture.bind(&remote);
    let b = fixture.bind(&remote);
    let mut a_initial = scenario.common.clone();
    a_initial.push(scenario.early.clone());
    let mut b_initial = scenario.common.clone();
    b_initial.extend(scenario.later.clone());
    fixture.append(&a, &a_initial);
    fixture.append(&b, &b_initial);

    let first = fixture.sync(&a, &mut |snapshot| {
        assert!(snapshot
            .local_events()
            .iter()
            .any(|event| event.id() == scenario.early.id()));
        assert!(snapshot.fetched().is_absent());
        Ok(())
    });
    assert_pushed(&first);
    let after_early = remote_events(fixture, &remote);
    assert!(after_early
        .iter()
        .any(|event| event.id() == scenario.early.id()));
    assert!(after_early
        .iter()
        .all(|event| !scenario.reviewed_heads.iter().any(|id| id == event.id())));

    let second = fixture.sync(&b, &mut |snapshot| {
        assert!(snapshot
            .delta()
            .iter()
            .any(|event| event.id() == scenario.early.id()));
        Ok(())
    });
    assert_pushed(&second);
    let after_versions = remote_events(fixture, &remote);
    for id in &scenario.reviewed_heads {
        assert!(
            after_versions.iter().any(|event| event.id() == id),
            "version {id} arrived late"
        );
    }

    let third = fixture.sync(&a, &mut |snapshot| {
        let delta: std::collections::BTreeSet<&str> =
            snapshot.delta().iter().map(|event| event.id()).collect();
        let expected: std::collections::BTreeSet<&str> =
            scenario.reviewed_heads.iter().map(String::as_str).collect();
        assert_eq!(
            delta, expected,
            "fresh fetch must deliver the later versions"
        );
        Ok(())
    });
    assert_pushed(&third);
    assert_eq!(third.integrated, scenario.later.len());
    let expected = scenario.expected();
    assert_converged(fixture, &[a.clone(), b.clone()], &remote, &expected);

    let writes = fixture.remote_counters(&remote).unwrap().writes;
    for store in [&a, &b] {
        let repeated = fixture.sync_accept(store);
        assert_pushed(&repeated);
        assert_eq!(repeated.integrated, 0);
        assert_eq!(
            fixture.inspect_local(store).unwrap().snapshot.events.len(),
            expected.len()
        );
    }
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, writes);
}

#[derive(Clone, Debug)]
pub struct ResolutionExpectation {
    pub event_id: String,
    pub reviewed_heads: Vec<String>,
}

pub struct HistoryScenario {
    pub initial: [Vec<Envelope>; 2],
    pub intermediate: Vec<Envelope>,
    pub later: [Vec<Envelope>; 2],
    pub expected: Vec<Envelope>,
    pub resolutions: Vec<ResolutionExpectation>,
}

impl HistoryScenario {
    fn validate(&self) {
        domain::validate_history(&self.expected);
        let mut initial = self.initial[0].clone();
        initial.extend(self.initial[1].clone());
        assert_eq!(byte_map(&initial), byte_map(&self.intermediate));
        let mut expected = self.intermediate.clone();
        expected.extend(self.later[0].clone());
        expected.extend(self.later[1].clone());
        assert_eq!(byte_map(&expected), byte_map(&self.expected));
        assert_eq!(expected.len(), self.expected.len());
        for resolution in &self.resolutions {
            let event = self
                .expected
                .iter()
                .find(|event| event.id() == resolution.event_id)
                .unwrap();
            let heads: Vec<&str> = resolution
                .reviewed_heads
                .iter()
                .map(String::as_str)
                .collect();
            domain::assert_reviewed_heads(event, &heads);
            assert!(heads
                .iter()
                .all(|id| self.intermediate.iter().any(|event| event.id() == *id)));
        }
    }
}

pub struct HistoryOutcome {
    pub a: std::collections::BTreeMap<String, Vec<u8>>,
    pub b: std::collections::BTreeMap<String, Vec<u8>>,
    pub remote: std::collections::BTreeMap<String, Vec<u8>>,
    pub a_len: usize,
    pub b_len: usize,
}

pub fn run_history<F: Fixture>(
    fixture: &F,
    scenario: &HistoryScenario,
    initial_order: [usize; 3],
    final_order: [usize; 3],
) -> HistoryOutcome {
    scenario.validate();
    let remote = fixture.new_remote();
    let stores = [fixture.bind(&remote), fixture.bind(&remote)];
    for index in 0..2 {
        fixture.append(&stores[index], &scenario.initial[index]);
    }
    for index in initial_order {
        assert_pushed(&fixture.sync_accept(&stores[index]));
    }
    assert_converged(fixture, &stores, &remote, &scenario.intermediate);

    // Resolutions are appended only after every reviewed head is present on
    // both devices. This establishes real independent post-review histories.
    for index in 0..2 {
        fixture.append(&stores[index], &scenario.later[index]);
    }
    for index in final_order {
        assert_pushed(&fixture.sync_accept(&stores[index]));
    }
    assert_converged(fixture, &stores, &remote, &scenario.expected);

    let writes = fixture.remote_counters(&remote).unwrap().writes;
    for store in &stores {
        let repeated = fixture.sync_accept(store);
        assert_pushed(&repeated);
        assert_eq!(repeated.integrated, 0);
    }
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, writes);
    let a = fixture.inspect_local(&stores[0]).unwrap().snapshot.events;
    let b = fixture.inspect_local(&stores[1]).unwrap().snapshot.events;
    let remote = remote_events(fixture, &remote);
    HistoryOutcome {
        a: byte_map(&a),
        b: byte_map(&b),
        remote: byte_map(&remote),
        a_len: a.len(),
        b_len: b.len(),
    }
}

pub fn history_both_orders<F: Fixture>(fixture: &F, scenario: &HistoryScenario) {
    assert_eq!(
        scenario.resolutions.len(),
        2,
        "independent resolutions required"
    );
    let first_heads: std::collections::BTreeSet<&str> = scenario.resolutions[0]
        .reviewed_heads
        .iter()
        .map(String::as_str)
        .collect();
    let second_heads: std::collections::BTreeSet<&str> = scenario.resolutions[1]
        .reviewed_heads
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(
        first_heads, second_heads,
        "resolutions must review the same heads"
    );

    let forward = run_history(fixture, scenario, [0, 1, 0], [0, 1, 0]);
    let reverse = run_history(fixture, scenario, [1, 0, 1], [1, 0, 1]);
    let expected = byte_map(&scenario.expected);
    for outcome in [&forward, &reverse] {
        assert_eq!(outcome.a, expected);
        assert_eq!(outcome.b, expected);
        assert_eq!(outcome.remote, expected);
        assert_eq!(outcome.a_len, scenario.expected.len());
        assert_eq!(outcome.b_len, scenario.expected.len());
    }
    assert_eq!(forward.a, reverse.a);
    assert_eq!(forward.b, reverse.b);
    assert_eq!(forward.remote, reverse.remote);
}

pub fn mixed_budget_exhaustion<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let created = group_created(EVENT_A);
    let local = event(EVENT_F, "entity.added", &[]);
    let additions = [
        event(EVENT_B, "entity.added", &[]),
        event(EVENT_C, "entity.added", &[]),
        event(EVENT_D, "entity.added", &[]),
        event(EVENT_E, "entity.added", &[]),
    ];
    fixture.append(&store, &[created.clone(), local.clone()]);
    let state = |end: usize| {
        let mut events = vec![created.clone()];
        events.extend(additions[..end].iter().cloned());
        raw_bytes(&events)
    };
    // DidNotHold, CAS movement, DidNotHold, CAS movement: four outcomes share
    // one budget and must exhaust it without discarding earlier integrations.
    fixture.lose_next_write_reply_to(&remote, state(1)).unwrap();
    fixture.move_before_next_write(&remote, state(2)).unwrap();
    fixture.lose_next_write_reply_to(&remote, state(3)).unwrap();
    fixture.move_before_next_write(&remote, state(4)).unwrap();
    let calls = AtomicUsize::new(0);
    let result = fixture.sync(&store, &mut |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    });
    assert_storage(&result, ErrorKind::RemoteBusy);
    assert_eq!(result.integrated, 3);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 4);
    assert_eq!(fixture.remote_counters(&remote).unwrap().movements, 2);
    assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);
    let local_state = fixture.inspect_local(&store).unwrap();
    assert_eq!(local_state.counters.movements, 4);
    assert_eq!(local_state.snapshot.pending_ids, vec![EVENT_F]);
    assert!(local_state.unsettled.is_none());
    for id in [EVENT_B, EVENT_C, EVENT_D] {
        assert!(local_state
            .snapshot
            .events
            .iter()
            .any(|event| event.id() == id));
    }
    assert!(!local_state
        .snapshot
        .events
        .iter()
        .any(|event| event.id() == EVENT_E));

    let retry = fixture.sync_accept(&store);
    assert_pushed(&retry);
    assert_eq!(retry.integrated, 1);
    let mut expected = vec![created, local];
    expected.extend(additions);
    assert_converged(fixture, &[store], &remote, &expected);
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum FirstRecovery {
    PlainLoad,
    Sync,
}

fn deferred_confirmation_path<F: Fixture>(fixture: &F, first_recovery: FirstRecovery) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let older = group_created(EVENT_A);
    let newer = event(EVENT_B, "entity.added", &[]);
    fixture.append(&store, std::slice::from_ref(&older));
    fixture.lose_next_write_reply(&remote, Vec::new()).unwrap();
    let first_cause = StorageError::new(ErrorKind::Network, "older reply observation");
    fixture
        .fail_observation_after_successes(&remote, 1, first_cause.clone())
        .unwrap();
    let first = fixture.sync_accept(&store);
    assert_eq!(first.storage_error(), Some(&first_cause));
    let unsettled = fixture.inspect_local(&store).unwrap();
    assert_eq!(
        unsettled.unsettled.as_ref().unwrap().outgoing,
        vec![older.clone()]
    );

    // Append newer work while the older outcome is still unconfirmed. The
    // append's own recovery observation fails, but local work must survive.
    let second_cause = StorageError::new(ErrorKind::Auth, "append observation");
    fixture
        .fail_observation_after_successes(&remote, 0, second_cause)
        .unwrap();
    let revision = unsettled.snapshot.revision;
    fixture
        .append_at(&store, &revision, std::slice::from_ref(&newer))
        .unwrap();
    let pending = fixture.inspect_local(&store).unwrap();
    assert!(pending.unsettled.is_some());
    assert_eq!(pending.snapshot.pending_ids, vec![EVENT_A, EVENT_B]);

    if first_recovery == FirstRecovery::PlainLoad {
        // A plain load runs recovery only. It confirms the older pushed bytes
        // and must not fetch, integrate, or confirm the newer append.
        let loaded = fixture.load(&store).unwrap();
        assert_eq!(loaded.pending_ids, vec![EVENT_B]);
        let recovered = fixture.inspect_local(&store).unwrap();
        assert!(recovered.unsettled.is_none());
        assert_eq!(
            recovered.accepted.as_ref().unwrap().baseline,
            vec![older.clone()]
        );
        assert_eq!(recovered.snapshot.pending_ids, vec![EVENT_B]);
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 1);
        assert_eq!(remote_events(fixture, &remote), vec![older.clone()]);

        let before = recovered.counters;
        let calls = AtomicUsize::new(0);
        let synced = fixture.sync(&store, &mut |snapshot| {
            calls.fetch_add(1, Ordering::SeqCst);
            assert!(snapshot
                .local_events()
                .iter()
                .any(|event| event.id() == EVENT_B));
            assert!(snapshot
                .fetched()
                .events()
                .iter()
                .all(|event| event.id() != EVENT_B));
            assert!(snapshot.delta().is_empty());
            Ok(())
        });
        assert_pushed(&synced);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let after = fixture.inspect_local(&store).unwrap();
        assert_eq!(after.counters.loads, before.loads + 1);
        assert_eq!(after.counters.fetches, before.fetches + 1);
        assert!(after.snapshot.pending_ids.is_empty());
        assert!(after.unsettled.is_none());
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 2);
        assert_converged(fixture, &[store], &remote, &[older, newer]);
        return;
    }

    // Sync itself is the first successful recovery operation: there is no
    // plain load in this path. Stop its first push after fresh recovery, load,
    // fetch, and validation so the pre-confirmation state can be inspected only
    // after the exclusive session has ended.
    let before = pending.counters;
    let writes_before = fixture.remote_counters(&remote).unwrap().writes;
    let rejection = StorageError::new(ErrorKind::Rejected, "deferred confirmation gate");
    fixture
        .reject_next_write(&remote, rejection.clone())
        .unwrap();
    let calls = AtomicUsize::new(0);
    let attempted = fixture.sync(&store, &mut |snapshot| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert!(snapshot
            .local_events()
            .iter()
            .any(|event| event.id() == EVENT_B));
        assert_eq!(snapshot.pending_ids(), vec![EVENT_B.to_owned()]);
        assert!(snapshot
            .fetched()
            .events()
            .iter()
            .all(|event| event.id() != EVENT_B));
        assert!(snapshot.delta().is_empty());
        Ok(())
    });
    assert_storage(&attempted, ErrorKind::Rejected);
    assert_eq!(attempted.storage_error(), Some(&rejection));
    assert!(!attempted.pushed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let stopped = fixture.inspect_local(&store).unwrap();
    assert_eq!(stopped.counters.loads, before.loads + 1);
    assert_eq!(stopped.counters.fetches, before.fetches + 1);
    assert_eq!(stopped.counters.pushes, before.pushes + 1);
    assert_eq!(stopped.snapshot.pending_ids, vec![EVENT_B]);
    assert_eq!(
        stopped.accepted.as_ref().unwrap().baseline,
        vec![older.clone()]
    );
    assert!(stopped.unsettled.is_none());
    assert_eq!(
        fixture.remote_counters(&remote).unwrap().writes,
        writes_before + 1
    );
    assert_eq!(remote_events(fixture, &remote), vec![older.clone()]);

    // Only the later successful fetch/validation/push can confirm the newer
    // append. Callback assertions use snapshots only, never store inspection.
    let retry = fixture.sync(&store, &mut |snapshot| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(snapshot.pending_ids(), vec![EVENT_B.to_owned()]);
        assert!(snapshot
            .fetched()
            .events()
            .iter()
            .all(|event| event.id() != EVENT_B));
        assert!(snapshot.delta().is_empty());
        Ok(())
    });
    assert_pushed(&retry);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let after = fixture.inspect_local(&store).unwrap();
    assert_eq!(after.counters.loads, before.loads + 2);
    assert_eq!(after.counters.fetches, before.fetches + 2);
    assert_eq!(after.counters.pushes, before.pushes + 2);
    assert!(after.snapshot.pending_ids.is_empty());
    assert!(after.unsettled.is_none());
    assert_eq!(
        fixture.remote_counters(&remote).unwrap().writes,
        writes_before + 2
    );
    assert_converged(fixture, &[store], &remote, &[older, newer]);
}

pub fn deferred_confirmation<F: Fixture>(fixture: &F) {
    deferred_confirmation_path(fixture, FirstRecovery::PlainLoad);
    deferred_confirmation_path(fixture, FirstRecovery::Sync);
}

pub fn attachment_routes<F: Fixture>(fixture: &F) {
    for absent in [true, false] {
        let remote = fixture.new_remote();
        let initial = if absent {
            None
        } else {
            Some(fixture.seed(&remote, &[]).unwrap())
        };
        let store = fixture.bind(&remote);
        let created = group_created(EVENT_A);
        fixture.append(&store, std::slice::from_ref(&created));
        let result = fixture.sync(&store, &mut |snapshot| {
            match (absent, snapshot.fetched().expected()) {
                (true, crate::ExpectedRemote::Absent) => {}
                (false, crate::ExpectedRemote::Present(token)) => {
                    assert_eq!(token, initial.as_ref().unwrap())
                }
                _ => panic!("wrong expected remote state"),
            }
            assert!(snapshot.delta().is_empty());
            Ok(())
        });
        assert_pushed(&result);
        // Inspect the successful transition before any subsequent load.
        let local = fixture.inspect_local(&store).unwrap();
        if absent {
            assert_eq!(local.counters.publications, 1);
            assert_eq!(local.counters.integrations, 0);
        } else {
            assert_eq!(local.counters.publications, 0);
            assert_eq!(local.counters.integrations, 1);
        }
        assert_eq!(local.counters.pushes, 1);
        assert!(local.unsettled.is_none());
        assert!(local.snapshot.pending_ids.is_empty());
        let confirmed = fixture.inspect_remote(&remote).unwrap().unwrap();
        let accepted = local.accepted.unwrap();
        assert_eq!(accepted.token, confirmed.token);
        assert_eq!(raw_bytes(&accepted.baseline), confirmed.event_bytes);
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 1);
    }
}

pub fn attachment_attempt_state<F: Fixture>(fixture: &F) {
    for absent in [true, false] {
        let remote = fixture.new_remote();
        let initial = if absent {
            None
        } else {
            Some(fixture.seed(&remote, &[]).unwrap())
        };
        let store = fixture.bind(&remote);
        let created = group_created(EVENT_A);
        fixture.append(&store, std::slice::from_ref(&created));
        fixture.lose_next_write_reply(&remote, Vec::new()).unwrap();
        let cause = StorageError::new(ErrorKind::Network, "attachment reconciliation");
        fixture
            .fail_observation_after_successes(&remote, 1, cause.clone())
            .unwrap();
        let result = fixture.sync_accept(&store);
        assert_eq!(result.storage_error(), Some(&cause));
        let local = fixture.inspect_local(&store).unwrap();
        if absent {
            assert_eq!(local.counters.publications, 1);
            assert_eq!(local.counters.integrations, 0);
            assert!(local.accepted.is_none());
        } else {
            assert_eq!(local.counters.publications, 0);
            assert_eq!(local.counters.integrations, 1);
            assert_eq!(
                local.accepted.as_ref().unwrap().token,
                *initial.as_ref().unwrap()
            );
            assert!(local.accepted.as_ref().unwrap().baseline.is_empty());
        }
        let attempt = local.unsettled.unwrap();
        match (absent, attempt.expected) {
            (true, crate::ExpectedRemote::Absent) => {}
            (false, crate::ExpectedRemote::Present(token)) => {
                assert_eq!(token, *initial.as_ref().unwrap())
            }
            _ => panic!("wrong pinned publication/integration expectation"),
        }
        assert_eq!(attempt.outgoing, vec![created]);
        assert_eq!(fixture.remote_counters(&remote).unwrap().writes, 1);
        assert_eq!(fixture.pending_faults(&remote).unwrap(), 0);
    }
}

pub fn successful_push_cleanup<F: Fixture>(fixture: &F) {
    let remote = fixture.new_remote();
    let store = fixture.bind(&remote);
    let events = [group_created(EVENT_A), event(EVENT_B, "entity.added", &[])];
    fixture.append(&store, &events);
    assert_pushed(&fixture.sync_accept(&store));
    // No load is allowed between push returning and these assertions.
    let local = fixture.inspect_local(&store).unwrap();
    assert!(local.unsettled.is_none());
    assert!(local.snapshot.pending_ids.is_empty());
    assert_eq!(local.counters.pushes, 1);
    let confirmed = fixture.inspect_remote(&remote).unwrap().unwrap();
    let accepted = local.accepted.unwrap();
    assert_eq!(accepted.token, confirmed.token);
    assert_eq!(raw_bytes(&accepted.baseline), confirmed.event_bytes);
    assert_eq!(raw_bytes(&accepted.baseline), raw_bytes(&events));
}
