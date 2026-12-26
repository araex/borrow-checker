//! Glue between the Crux core and the `borrowchecker-storage` backend.
//!
//! The MVP backend is a [`JsonFile`] in `$XDG_RUNTIME_DIR/borrowchecker/state.json`
//! (falls back to the system temp dir when `XDG_RUNTIME_DIR` is unset).
//! The core stays storage-agnostic: it hands the shell a [`PersistOperation`]
//! and this module translates it into a storage [`Change`].

use std::path::PathBuf;

use borrowchecker_core::domain::{DomainEvent, EventEnvelope};
use borrowchecker_core::{LedgerData, Model};
use borrowchecker_storage::{
    Change, HistoryEntry, HistoryScope, JsonFile, Storage, StorageError, VersionedState,
};
use uuid::Uuid;

/// The JSON-file backend used by the app.
pub fn storage() -> JsonFile {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    JsonFile::new(base.join("borrowchecker").join("state.json"))
}

/// Load the full persisted model from disk (lenient: any problem → `None`).
fn load_full(storage: &JsonFile) -> Option<Model> {
    let VersionedState { state, .. } = storage.load().ok()??;
    serde_json::from_value(state).ok()
}

/// Like `load_full`, but reports corruption instead of silently treating the
/// document as absent — a commit must never overwrite a damaged document.
fn load_full_strict(storage: &JsonFile) -> Result<Option<Model>, StorageError> {
    match storage.load()? {
        Some(VersionedState { state, .. }) => serde_json::from_value(state)
            .map(Some)
            .map_err(|e| StorageError::Corrupt(e.to_string())),
        None => Ok(None),
    }
}

/// Load the persisted model, keeping only the current ledger's records in
/// memory — the rest stays on disk and is loaded on demand.
pub fn load(storage: &JsonFile) -> Option<Model> {
    let mut model = load_full(storage)?;
    model.restrict_to_current_ledger();
    Some(model)
}

/// Read one ledger's expenses/settlements from storage (on-demand load).
pub fn read_ledger(storage: &JsonFile, ledger_id: uuid::Uuid) -> Option<LedgerData> {
    let full = load_full(storage)?;
    Some(LedgerData {
        expenses: full
            .expenses
            .into_iter()
            .filter(|e| e.ledger_id == ledger_id)
            .collect(),
        settlements: full
            .settlements
            .into_iter()
            .filter(|s| s.ledger_id == ledger_id)
            .collect(),
    })
}

/// Merge the partial in-memory model into the full disk document.
///
/// In memory only the *current* ledger's expenses/settlements are held
/// (`Model::restrict_to_current_ledger`); everything else lives on disk.
/// A wholesale replace would drop the other ledgers' records, so commits
/// merge: records of ledgers other than the current one come from disk, the
/// current ledger's records come from the in-memory model. All group-level
/// state (entities, ledgers, event index, session, version) is always complete
/// in memory and is taken from the new model.
fn merge_with_disk(disk: Model, partial: Model) -> Model {
    let current = partial.session.current_ledger;
    let mut merged = partial;
    merged.expenses = disk
        .expenses
        .into_iter()
        .filter(|e| Some(e.ledger_id) != current)
        .chain(
            merged
                .expenses
                .into_iter()
                .filter(|e| Some(e.ledger_id) == current),
        )
        .collect();
    merged.settlements = disk
        .settlements
        .into_iter()
        .filter(|s| Some(s.ledger_id) != current)
        .chain(
            merged
                .settlements
                .into_iter()
                .filter(|s| Some(s.ledger_id) == current),
        )
        .collect();
    merged
}

/// Commit state + new history entries through the storage backend.
pub fn commit(
    storage: &JsonFile,
    change_id: Uuid,
    expected_version: u64,
    model: &Model,
    events: &[EventEnvelope],
) -> Result<u64, StorageError> {
    // Merge with the full document on disk first: the in-memory model only
    // holds the current ledger's records (see `merge_with_disk`). A corrupt
    // disk document must fail the commit, never be overwritten.
    let model = match load_full_strict(storage)? {
        Some(disk) => merge_with_disk(disk, model.clone()),
        None => model.clone(),
    };
    let entries: Result<Vec<HistoryEntry>, StorageError> = events
        .iter()
        .map(|e| {
            Ok(HistoryEntry {
                id: e.id,
                event_type: e.event_type.clone(),
                at: e.at.to_rfc3339(),
                by: e.by,
                previous: e.previous.clone(),
                payload: serde_json::to_value(&e.payload)
                    .map_err(|err| StorageError::Corrupt(err.to_string()))?,
            })
        })
        .collect();
    let change = Change {
        change_id,
        expected_version,
        state: serde_json::to_value(&model)
            .map_err(|err| StorageError::Corrupt(err.to_string()))?,
        events: entries?,
    };
    storage.commit(&change)
}

/// Read the event history from storage, mapped into core envelopes.
/// Loaded on demand — the core does not keep the log in memory.
pub fn read_history(storage: &JsonFile) -> Result<Vec<EventEnvelope>, StorageError> {
    let entries = storage.read_history(HistoryScope::All)?;
    entries
        .into_iter()
        .map(|e| {
            Ok(EventEnvelope {
                id: e.id,
                event_type: e.event_type,
                payload: serde_json::from_value::<DomainEvent>(e.payload)
                    .map_err(|err| StorageError::Corrupt(err.to_string()))?,
                at: chrono::DateTime::parse_from_rfc3339(&e.at)
                    .map_err(|err| StorageError::Corrupt(err.to_string()))?
                    .with_timezone(&chrono::Utc),
                by: e.by,
                previous: e.previous,
                corrects: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use borrowchecker_core::domain::ExpenseDraft;
    use borrowchecker_core::{BorrowChecker, Effect, Event};
    use crux_core::Core;

    /// Drive a core exactly like the shell does: persist effects are
    /// committed, read requests are answered from storage and fed back.
    fn drive(core: &mut Core<BorrowChecker>, storage: &JsonFile, event: Event) {
        for effect in core.process_event(event) {
            match effect {
                Effect::Persist(op) => {
                    let op = op.operation;
                    commit(
                        storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    )
                    .unwrap();
                }
                Effect::ReadLedger(op) => {
                    let ledger_id = op.operation.ledger_id;
                    let data = read_ledger(storage, ledger_id).unwrap();
                    drive(core, storage, Event::LedgerLoaded { ledger_id, data });
                }
                Effect::ReadHistory(_) => {
                    let entries = read_history(storage).unwrap();
                    drive(core, storage, Event::HistoryLoaded(entries));
                }
                Effect::Render(_) | Effect::Notify(_) => {}
            }
        }
    }

    fn disk_model(storage: &JsonFile) -> Model {
        let vs = storage.load().unwrap().expect("document exists");
        serde_json::from_value(vs.state).unwrap()
    }

    #[test]
    fn switching_ledgers_never_drops_other_ledgers_records() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-switch-test-{}", Uuid::new_v4()));
        let storage = JsonFile::new(dir.join("state.json"));
        let mut core = Core::<BorrowChecker>::new();

        drive(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
        );
        let ana = core.view().entities[0].id;

        // Ledger A with one expense.
        drive(&mut core, &storage, Event::SetNewLedgerName("A".into()));
        drive(
            &mut core,
            &storage,
            Event::ToggleNewLedgerParticipant {
                id: ana,
                checked: true,
            },
        );
        drive(&mut core, &storage, Event::CreateLedger);
        let ledger_a = core.view().ledgers[0].id;
        drive(&mut core, &storage, Event::OpenExpenseForm(None));
        drive(
            &mut core,
            &storage,
            Event::UpdateDraft(ExpenseDraft {
                description: "in A".into(),
                amount_text: "10".into(),
                paid_by: Some(ana),
                split_among: vec![ana],
                error: None,
            }),
        );
        drive(&mut core, &storage, Event::SubmitExpense);

        // Ledger B with one expense (B becomes current).
        drive(&mut core, &storage, Event::SetNewLedgerName("B".into()));
        drive(
            &mut core,
            &storage,
            Event::ToggleNewLedgerParticipant {
                id: ana,
                checked: true,
            },
        );
        drive(&mut core, &storage, Event::CreateLedger);
        let ledger_b = core.view().ledgers[1].id;
        drive(&mut core, &storage, Event::OpenExpenseForm(None));
        drive(
            &mut core,
            &storage,
            Event::UpdateDraft(ExpenseDraft {
                description: "in B".into(),
                amount_text: "20".into(),
                paid_by: Some(ana),
                split_among: vec![ana],
                error: None,
            }),
        );
        drive(&mut core, &storage, Event::SubmitExpense);

        assert_eq!(disk_model(&storage).expenses.len(), 2);

        // Restart: memory is restricted to the current ledger (B)...
        let mut core = Core::new_with(BorrowChecker, load(&storage).unwrap());
        // ...switch to A and back to B, committing at each step as the shell does.
        drive(&mut core, &storage, Event::SwitchLedger(ledger_a));
        drive(&mut core, &storage, Event::SwitchLedger(ledger_b));
        assert_eq!(
            disk_model(&storage).expenses.len(),
            2,
            "switching ledgers must not drop the other ledger's records"
        );

        // Edit A's expense after the switches, then delete B's: the disk
        // document must keep exactly A's updated expense.
        drive(&mut core, &storage, Event::SwitchLedger(ledger_a));
        let exp_a = core.view().current_ledger.as_ref().unwrap().expenses[0].id;
        drive(&mut core, &storage, Event::OpenExpenseForm(Some(exp_a)));
        drive(
            &mut core,
            &storage,
            Event::UpdateDraft(ExpenseDraft {
                description: "in A edited".into(),
                amount_text: "11".into(),
                paid_by: Some(ana),
                split_among: vec![ana],
                error: None,
            }),
        );
        drive(&mut core, &storage, Event::SubmitExpense);
        drive(&mut core, &storage, Event::SwitchLedger(ledger_b));
        let exp_b = core.view().current_ledger.as_ref().unwrap().expenses[0].id;
        drive(&mut core, &storage, Event::DeleteExpense(exp_b));

        let full = disk_model(&storage);
        assert_eq!(full.expenses.len(), 1);
        assert_eq!(full.expenses[0].ledger_id, ledger_a);
        assert_eq!(full.expenses[0].description, "in A edited");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_survives_a_storage_roundtrip() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-shell-test-{}", Uuid::new_v4()));
        let storage = JsonFile::new(dir.join("state.json"));

        let core = Core::<BorrowChecker>::new();
        // Run both persist effects through the storage adapter, in order.
        for name in ["Ana", "Bo"] {
            let effects = core.process_event(Event::AddEntity {
                display_name: name.to_string(),
            });
            for effect in effects {
                if let borrowchecker_core::Effect::Persist(op) = effect {
                    let op = op.operation;
                    commit(
                        &storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    )
                    .unwrap();
                }
            }
        }

        let loaded = load(&storage).expect("state should load");
        assert_eq!(loaded.entities.len(), 2);
        // The event log lives in storage, not in the model.
        assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_merges_current_ledger_and_load_restricts_memory() {
        use borrowchecker_core::domain::ExpenseDraft;
        use borrowchecker_core::{BorrowChecker, Model};
        use crux_core::Core;

        let dir = std::env::temp_dir().join(format!("borrowchecker-merge-test-{}", Uuid::new_v4()));
        let storage = JsonFile::new(dir.join("state.json"));

        let core = Core::<BorrowChecker>::new();
        // Process an event and commit every persist effect it produces, in order.
        let run = |core: &Core<BorrowChecker>, storage: &JsonFile, event: Event| {
            for effect in core.process_event(event) {
                if let borrowchecker_core::Effect::Persist(op) = effect {
                    let op = op.operation;
                    commit(
                        storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    )
                    .unwrap();
                }
            }
        };

        run(
            &core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
        );
        let ana = core.view().entities[0].id;
        run(&core, &storage, Event::SetNewLedgerName("A".into()));
        run(
            &core,
            &storage,
            Event::ToggleNewLedgerParticipant {
                id: ana,
                checked: true,
            },
        );
        run(&core, &storage, Event::CreateLedger);
        let ledger_a = core.view().ledgers[0].id;
        run(&core, &storage, Event::OpenExpenseForm(None));
        run(
            &core,
            &storage,
            Event::UpdateDraft(ExpenseDraft {
                description: "in A".into(),
                amount_text: "10".into(),
                paid_by: Some(ana),
                split_among: vec![ana],
                error: None,
            }),
        );
        run(&core, &storage, Event::SubmitExpense);
        // Second ledger becomes current (its records are what stays in memory).
        run(&core, &storage, Event::SetNewLedgerName("B".into()));
        run(
            &core,
            &storage,
            Event::ToggleNewLedgerParticipant {
                id: ana,
                checked: true,
            },
        );
        run(&core, &storage, Event::CreateLedger);
        let ledger_b = core.view().ledgers[1].id;
        run(&core, &storage, Event::SelectEntity(ana));

        // The full document on disk holds ledger A's expense.
        let vs = storage.load().unwrap().unwrap();
        let full: Model = serde_json::from_value(vs.state).unwrap();
        assert_eq!(full.expenses.len(), 1);
        assert_eq!(full.expenses[0].ledger_id, ledger_a);

        // In-memory load restricts to the current ledger (B): no expenses.
        let restricted = load(&storage).unwrap();
        assert!(restricted.expenses.is_empty());
        assert_eq!(restricted.session.current_ledger, Some(ledger_b));

        // read_ledger pulls ledger A's records on demand.
        let data = read_ledger(&storage, ledger_a).unwrap();
        assert_eq!(data.expenses.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
