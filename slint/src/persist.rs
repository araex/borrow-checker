//! Glue between the Crux core and the storage backends.
//!
//! The core stays storage-agnostic: it hands the shell a [`PersistOperation`]
//! and this module translates it into a storage [`Change`] (events only — the
//! event-sourced document carries no state snapshot). State is materialized by
//! the adapter from the history through [`reducer`], which folds events into a
//! [`Model`] via the core's single apply path.

use std::path::PathBuf;
use std::sync::Arc;

use borrowchecker_core::domain::{DomainEvent, EventEnvelope};
use borrowchecker_core::{LedgerData, Model, PersistOperation, SaveFailure};
use borrowchecker_storage::{
    Change, HistoryEntry, HistoryScope, LookupOutcome, Reducer, Storage, StorageError,
    VersionedState,
};
use borrowchecker_storage_json::JsonFile;
#[cfg(test)]
use uuid::Uuid;

/// The reducer every adapter uses to materialize state from the event log:
/// fold the history through the core's `apply_envelopes` (the same apply path
/// live events use, so replay cannot drift from live processing).
pub fn reducer() -> Reducer {
    Arc::new(|state, entries| {
        let mut model: Model = if state.is_null() {
            Model::default()
        } else {
            serde_json::from_value(state).map_err(|e| e.to_string())?
        };
        let envelopes = entries
            .iter()
            .map(envelope_from_entry)
            .collect::<Result<Vec<_>, _>>()?;
        borrowchecker_core::apply_envelopes(&mut model, &envelopes);
        serde_json::to_value(model).map_err(|e| e.to_string())
    })
}

/// Map a storage history entry back into a core envelope.
pub fn envelope_from_entry(e: &HistoryEntry) -> Result<EventEnvelope, String> {
    Ok(EventEnvelope {
        id: e.id,
        event_type: e.event_type.clone(),
        payload: serde_json::from_value::<DomainEvent>(e.payload.clone())
            .map_err(|err| err.to_string())?,
        at: chrono::DateTime::parse_from_rfc3339(&e.at)
            .map_err(|err| err.to_string())?
            .with_timezone(&chrono::Utc),
        by: e.by,
        previous: e.previous.clone(),
        corrects: None,
    })
}

/// The default local backend used by the app: a [`JsonFile`] in
/// `$XDG_RUNTIME_DIR/borrowchecker/state.json` (falls back to the system temp
/// dir when `XDG_RUNTIME_DIR` is unset).
pub fn storage() -> JsonFile {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    JsonFile::open(base.join("borrowchecker").join("state.json"), reducer())
}

/// Load the full persisted model from the backend (lenient: any problem → `None`).
fn load_full(storage: &dyn Storage) -> Option<Model> {
    let VersionedState { version, state, .. } = storage.load().ok()??;
    serde_json::from_value(state).ok().map(|mut model: Model| {
        model.set_authoritative_version(version);
        model
    })
}

/// Like `load_full`, but reports corruption instead of silently treating the
/// document as absent — a commit must never overwrite a damaged document.
fn load_full_strict(storage: &dyn Storage) -> Result<Option<Model>, StorageError> {
    match storage.load()? {
        Some(VersionedState { version, state, .. }) => serde_json::from_value(state)
            .map(|mut model: Model| {
                model.set_authoritative_version(version);
                Some(model)
            })
            .map_err(|e| StorageError::Corrupt(e.to_string())),
        None => Ok(None),
    }
}

/// Load the complete persisted model for reconciliation. The core restricts
/// records after it has preserved the live selection and editable intent.
pub fn load_reconciliation(storage: &dyn Storage) -> Result<Option<Model>, StorageError> {
    load_full_strict(storage)
}

/// Load the persisted model, keeping only the current ledger's records in
/// memory — the rest stays on disk and is loaded on demand. Corruption and I/O
/// failures are returned so the shell can expose a typed Retry state.
pub fn load_strict(storage: &dyn Storage) -> Result<Option<Model>, StorageError> {
    let Some(mut model) = load_reconciliation(storage)? else {
        return Ok(None);
    };
    model.restrict_to_current_ledger();
    Ok(Some(model))
}

/// UI copy for load failures; raw storage errors stay in logs, never in the
/// view model.
pub fn load_error_message(error: &StorageError) -> &'static str {
    match error {
        StorageError::UnsupportedFormatVersion { .. } => {
            "This data was saved by a different app version and can't be opened here."
        }
        StorageError::Corrupt(_) => "This history can't be read — the saved data looks damaged.",
        _ => "Something went wrong. Try again.",
    }
}

/// Read one ledger's expenses/settlements from storage (on-demand load).
pub fn read_ledger(storage: &dyn Storage, ledger_id: uuid::Uuid) -> Option<LedgerData> {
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

/// Translate an exact, prepared operation into the storage change. The change
/// carries only its events — the event-sourced document has no state snapshot;
/// state is re-derived from the log on every load through [`reducer`], so no
/// disk merge is needed here.
fn change_from_prepared(operation: &PersistOperation) -> Result<Change, StorageError> {
    if !operation.model.session.storage_snapshot_complete {
        return Err(StorageError::Corrupt(
            "save operation was not prepared by the shell".to_string(),
        ));
    }
    let entries: Result<Vec<HistoryEntry>, StorageError> = operation
        .events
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
                change_id: operation.change_id,
            })
        })
        .collect();
    Ok(Change {
        change_id: operation.change_id,
        expected_version: operation.expected_version,
        events: entries?,
        session: Some(
            serde_json::to_value(&operation.model.session)
                .map_err(|err| StorageError::Corrupt(err.to_string()))?,
        ),
    })
}

/// Freeze the exact operation for commit, lookup and identical retry. Errors
/// here happen before the storage commit and are confirmed failures. The
/// change carries events only — no disk merge is needed because the
/// event-sourced document derives state from the log on every load.
pub fn prepare_operation(
    storage: &dyn Storage,
    operation: &PersistOperation,
) -> Result<PersistOperation, StorageError> {
    // Fail fast on unreadable/corrupt storage: a commit must never proceed
    // against a damaged document (it would report unknown instead of failed).
    storage.current_version()?;
    let mut prepared = operation.clone();
    prepared.model.session.storage_snapshot_complete = true;
    Ok(prepared)
}

/// Commit an already frozen operation and return the authoritative version.
pub fn commit_prepared(
    storage: &dyn Storage,
    operation: &PersistOperation,
) -> Result<u64, StorageError> {
    storage.commit(&change_from_prepared(operation)?)
}

/// Look up the exact frozen content and read the authoritative version.
pub fn lookup_change(
    storage: &dyn Storage,
    operation: &PersistOperation,
) -> Result<(Option<LookupOutcome>, u64), StorageError> {
    let outcome = storage.lookup_change(&change_from_prepared(operation)?)?;
    let version = storage.current_version()?;
    Ok((outcome, version))
}

/// Commit state + new history entries through the storage backend.
#[cfg(test)]
pub fn commit(
    storage: &dyn Storage,
    change_id: Uuid,
    expected_version: u64,
    model: &Model,
    events: &[EventEnvelope],
) -> Result<u64, StorageError> {
    let operation = PersistOperation {
        change_id,
        attempt_id: 0,
        staging: borrowchecker_core::SaveStaging::LegacyOptimistic,
        expected_version,
        model: model.clone(),
        events: events.to_vec(),
    };
    let prepared = prepare_operation(storage, &operation)?;
    commit_prepared(storage, &prepared)
}

/// Map storage failures to core's typed, non-raw error contract.
pub fn save_failure(error: &StorageError) -> SaveFailure {
    match error {
        StorageError::Io(_) => SaveFailure::Io,
        StorageError::Corrupt(_) => SaveFailure::Corrupt,
        StorageError::VersionMismatch { expected, actual } => SaveFailure::VersionMismatch {
            expected: *expected,
            actual: *actual,
        },
        StorageError::DuplicateChange {
            change_id,
            differing_content: true,
        } => SaveFailure::IntegrityError {
            change_id: *change_id,
        },
        StorageError::DuplicateChange {
            change_id,
            differing_content: false,
        } => SaveFailure::DuplicateChange {
            change_id: *change_id,
            differing_content: false,
        },
        StorageError::UnsupportedFormatVersion { found } => {
            SaveFailure::UnsupportedFormatVersion { found: *found }
        }
        // Sync/transport failures cannot surface on commit for local backends;
        // they arrive through the pull/push effects. Map defensively to Io.
        StorageError::PushRejected | StorageError::Auth | StorageError::Network(_) | StorageError::Clone(_) => {
            SaveFailure::Io
        }
    }
}

/// Read the event history from storage, mapped into core envelopes.
/// Loaded on demand — the core does not keep the log in memory.
pub fn read_history(storage: &dyn Storage) -> Result<Vec<EventEnvelope>, StorageError> {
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
    use borrowchecker_core::domain::{CustomShareDraft, ExpenseDraft};
    use borrowchecker_core::{
        BorrowChecker, Effect, Event, RecoveryAction, SaveOutcome, SaveState,
    };
    use crux_core::Core;

    #[derive(Default)]
    struct DriveOptions {
        fail_next_persist: bool,
        lose_next_ack: bool,
        advance_before_lookup: bool,
        different_next_lookup: bool,
        missing_next_reload: bool,
        fail_ledger_reads: bool,
        persist_calls: usize,
        lookup_calls: usize,
    }

    /// Drive a core exactly like the shell does: persist results and read
    /// responses are fed back as events. Options inject failures at the same
    /// boundary as the production shell.
    fn drive(core: &mut Core<BorrowChecker>, storage: &dyn Storage, event: Event) {
        drive_with_options(core, storage, event, &mut DriveOptions::default());
    }

    fn drive_with_options(
        core: &mut Core<BorrowChecker>,
        storage: &dyn Storage,
        event: Event,
        options: &mut DriveOptions,
    ) {
        for effect in core.process_event(event) {
            match effect {
                Effect::Persist(request) => {
                    let original = request.operation;
                    if options.fail_next_persist {
                        options.fail_next_persist = false;
                        let attempt_id = original.attempt_id;
                        drive_with_options(
                            core,
                            storage,
                            Event::SaveFailed {
                                attempt_id,
                                operation: original,
                                failure: SaveFailure::Corrupt,
                            },
                            options,
                        );
                        continue;
                    }
                    let op = match prepare_operation(storage, &original) {
                        Ok(op) => op,
                        Err(error) => {
                            let attempt_id = original.attempt_id;
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveFailed {
                                    attempt_id,
                                    operation: original,
                                    failure: save_failure(&error),
                                },
                                options,
                            );
                            continue;
                        }
                    };
                    options.persist_calls += 1;
                    match commit_prepared(storage, &op) {
                        Ok(_) if options.lose_next_ack => {
                            options.lose_next_ack = false;
                            let change_id = op.change_id;
                            let attempt_id = op.attempt_id;
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveUnknown {
                                    operation: op,
                                    attempt_id,
                                },
                                options,
                            );
                            drive_with_options(
                                core,
                                storage,
                                Event::CheckSaveOutcome { change_id },
                                options,
                            );
                        }
                        Ok(version) => drive_with_options(
                            core,
                            storage,
                            Event::SaveSucceeded {
                                change_id: op.change_id,
                                version,
                                attempt_id: op.attempt_id,
                            },
                            options,
                        ),
                        Err(StorageError::Io(_)) => {
                            let change_id = op.change_id;
                            let attempt_id = op.attempt_id;
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveUnknown {
                                    operation: op,
                                    attempt_id,
                                },
                                options,
                            );
                            drive_with_options(
                                core,
                                storage,
                                Event::CheckSaveOutcome { change_id },
                                options,
                            );
                        }
                        Err(error) => drive_with_options(
                            core,
                            storage,
                            Event::SaveFailed {
                                attempt_id: op.attempt_id,
                                operation: op,
                                failure: save_failure(&error),
                            },
                            options,
                        ),
                    }
                }
                Effect::LookupChange(request) => {
                    options.lookup_calls += 1;
                    if options.advance_before_lookup {
                        options.advance_before_lookup = false;
                        let VersionedState { version, .. } =
                            storage.load().unwrap().expect("committed state");
                        // Advance the authoritative version with a session-only
                        // change (empty event list), as a concurrent device would.
                        storage
                            .commit(&Change {
                                change_id: Uuid::new_v4(),
                                expected_version: version,
                                events: Vec::new(),
                                session: None,
                            })
                            .unwrap();
                    }
                    let op = request.operation;
                    let change_id = op.change_id;
                    let attempt_id = op.attempt_id;
                    if options.different_next_lookup {
                        options.different_next_lookup = false;
                        let mut document = storage.export().unwrap();
                        let change_id_text = change_id.to_string();
                        let committed = document["changes"]
                            .as_array_mut()
                            .unwrap()
                            .iter_mut()
                            .find(|change| {
                                change["change_id"].as_str() == Some(change_id_text.as_str())
                            })
                            .unwrap();
                        let content_hash = committed["content_hash"].as_u64().unwrap();
                        committed["content_hash"] = serde_json::json!(content_hash ^ 1);
                        storage.import(document).unwrap();
                    }
                    match lookup_change(storage, &op.operation) {
                        Ok((Some(LookupOutcome::CommittedIdentical), storage_version)) => {
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveOutcomeChecked {
                                    change_id,
                                    outcome: SaveOutcome::Committed,
                                    storage_version,
                                    attempt_id,
                                },
                                options,
                            );
                        }
                        Ok((None, storage_version)) => drive_with_options(
                            core,
                            storage,
                            Event::SaveOutcomeChecked {
                                change_id,
                                outcome: SaveOutcome::Absent,
                                storage_version,
                                attempt_id,
                            },
                            options,
                        ),
                        Ok((Some(LookupOutcome::CommittedDifferent), _)) => {
                            eprintln!(
                                "save integrity error: change {change_id} was committed with different content"
                            );
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveFailed {
                                    attempt_id,
                                    operation: op.operation,
                                    failure: SaveFailure::IntegrityError { change_id },
                                },
                                options,
                            );
                        }
                        Err(_) => drive_with_options(
                            core,
                            storage,
                            Event::SaveOutcomeCheckFailed {
                                change_id,
                                attempt_id,
                            },
                            options,
                        ),
                    }
                }
                Effect::ReloadModel(request) => {
                    let change_id = request.operation.change_id;
                    let attempt_id = request.operation.attempt_id;
                    let allow_empty = request.operation.allow_empty;
                    if options.missing_next_reload {
                        options.missing_next_reload = false;
                        storage.clear().unwrap();
                    }
                    match load_reconciliation(storage) {
                        Ok(Some(model)) => drive_with_options(
                            core,
                            storage,
                            Event::Reconciled(Box::new(model), attempt_id),
                            options,
                        ),
                        Ok(None) if allow_empty => drive_with_options(
                            core,
                            storage,
                            Event::Reconciled(Box::default(), attempt_id),
                            options,
                        ),
                        Ok(None) => drive_with_options(
                            core,
                            storage,
                            Event::ReconcileFailed {
                                change_id,
                                attempt_id,
                            },
                            options,
                        ),
                        Err(_) => drive_with_options(
                            core,
                            storage,
                            Event::ReconcileFailed {
                                change_id,
                                attempt_id,
                            },
                            options,
                        ),
                    }
                }
                Effect::ReadLedger(op) => {
                    let ledger_id = op.operation.ledger_id;
                    let generation = op.operation.generation;
                    let data = if options.fail_ledger_reads {
                        None
                    } else {
                        read_ledger(storage, ledger_id)
                    };
                    if let Some(data) = data {
                        drive_with_options(
                            core,
                            storage,
                            Event::LedgerLoaded {
                                ledger_id,
                                generation,
                                data,
                            },
                            options,
                        );
                    } else {
                        drive_with_options(
                            core,
                            storage,
                            Event::LedgerLoadFailed {
                                ledger_id,
                                generation,
                            },
                            options,
                        );
                    }
                }
                Effect::ReadHistory(op) => {
                    let entries = read_history(storage).unwrap();
                    drive_with_options(
                        core,
                        storage,
                        Event::HistoryLoaded {
                            generation: op.operation.generation,
                            entries,
                        },
                        options,
                    );
                }
                Effect::Render(_) | Effect::Notify(_) => {}
                // Sync/backend effects are driven by the shell, not these tests.
                Effect::SyncPull(_) | Effect::SyncPush(_) | Effect::OpenBackend(_) => {}
            }
        }
    }

    fn disk_model(storage: &dyn Storage) -> Model {
        let vs = storage.load().unwrap().expect("document exists");
        let mut model: Model = serde_json::from_value(vs.state).unwrap();
        model.set_authoritative_version(vs.version);
        model
    }

    fn create_ledger(core: &mut Core<BorrowChecker>, storage: &dyn Storage, name: &str) -> Uuid {
        let entity_id = core.view().selected_entity.unwrap();
        drive(core, storage, Event::SetNewLedgerName(name.to_string()));
        drive(
            core,
            storage,
            Event::ToggleNewLedgerParticipant {
                id: entity_id,
                checked: true,
            },
        );
        drive(core, storage, Event::CreateLedger);
        core.view()
            .ledgers
            .iter()
            .find(|ledger| ledger.display_name == name)
            .unwrap()
            .id
    }

    fn edited_draft(core: &Core<BorrowChecker>, description: &str, amount: &str) -> ExpenseDraft {
        let editor = core.view().editor;
        ExpenseDraft {
            description: description.to_string(),
            amount_text: amount.to_string(),
            currency: editor.currency,
            datetime_text: editor.datetime_text,
            paid_by: editor.paid_by,
            split_mode: editor.split_mode,
            split_among: editor
                .equal_participants
                .iter()
                .filter(|participant| participant.checked)
                .map(|participant| participant.id)
                .collect(),
            custom: editor
                .custom_shares
                .iter()
                .map(|share| CustomShareDraft {
                    entity_id: share.entity_id,
                    input: share.input.clone(),
                })
                .collect(),
            error: None,
        }
    }

    fn add_expense(
        core: &mut Core<BorrowChecker>,
        storage: &dyn Storage,
        description: &str,
        amount: &str,
    ) {
        drive(core, storage, Event::OpenExpenseForm(None));
        let draft = edited_draft(core, description, amount);
        drive(core, storage, Event::UpdateDraft(draft));
        drive(core, storage, Event::SubmitExpense);
    }

    #[test]
    fn switching_ledgers_never_drops_other_ledgers_records() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-switch-test-{}", Uuid::new_v4()));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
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
                ..ExpenseDraft::default()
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
                ..ExpenseDraft::default()
            }),
        );
        drive(&mut core, &storage, Event::SubmitExpense);

        assert_eq!(disk_model(&storage).expenses.len(), 2);

        // Restart: memory is restricted to the current ledger (B)...
        let mut core = Core::new_with(BorrowChecker, load_strict(&storage).unwrap().unwrap());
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
        let exp_a = core.view().group.as_ref().unwrap().expenses[0].id;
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
                ..ExpenseDraft::default()
            }),
        );
        drive(&mut core, &storage, Event::SubmitExpense);
        drive(&mut core, &storage, Event::SwitchLedger(ledger_b));
        let exp_b = core.view().group.as_ref().unwrap().expenses[0].id;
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
        let storage = JsonFile::open(dir.join("state.json"), reducer());

        let core = Core::<BorrowChecker>::new();
        // Run both persist effects through the storage adapter, in order.
        for name in ["Ana", "Bo"] {
            let effects = core.process_event(Event::AddEntity {
                display_name: name.to_string(),
            });
            for effect in effects {
                if let borrowchecker_core::Effect::Persist(op) = effect {
                    let op = op.operation;
                    let version = commit(
                        &storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    )
                    .unwrap();
                    core.process_event(Event::SaveSucceeded {
                        change_id: op.change_id,
                        version,
                        attempt_id: op.attempt_id,
                    });
                }
            }
        }

        let loaded = load_strict(&storage).unwrap().expect("state should load");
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
        let storage = JsonFile::open(dir.join("state.json"), reducer());

        let core = Core::<BorrowChecker>::new();
        // Process an event and commit every persist effect it produces, in order.
        let run = |core: &Core<BorrowChecker>, storage: &dyn Storage, event: Event| {
            for effect in core.process_event(event) {
                if let borrowchecker_core::Effect::Persist(op) = effect {
                    let op = op.operation;
                    let version = commit(
                        storage,
                        op.change_id,
                        op.expected_version,
                        &op.model,
                        &op.events,
                    )
                    .unwrap();
                    core.process_event(Event::SaveSucceeded {
                        change_id: op.change_id,
                        version,
                        attempt_id: op.attempt_id,
                    });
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
                ..ExpenseDraft::default()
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
        let restricted = load_strict(&storage).unwrap().unwrap();
        assert!(restricted.expenses.is_empty());
        assert_eq!(restricted.session.current_ledger, Some(ledger_b));

        // read_ledger pulls ledger A's records on demand.
        let data = read_ledger(&storage, ledger_a).unwrap();
        assert_eq!(data.expenses.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_lost_ack_lookup_publishes_without_a_second_write() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-lost-ack-test-{}", Uuid::new_v4()));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
            &mut options,
        );
        assert_eq!(options.persist_calls, 1);

        // The JSON commit succeeds, but its acknowledgment is lost. The shell
        // must look up the frozen change ID instead of writing it again.
        options.lose_next_ack = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Bo".into(),
            },
            &mut options,
        );
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().entities.len(), 2);
        assert_eq!(disk_model(&storage).entities.len(), 2);
        assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 2);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_lookup_after_newer_write_uses_frozen_content_and_reconciles() {
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-frozen-lookup-test-{}",
            Uuid::new_v4()
        ));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
            &mut options,
        );

        options.lose_next_ack = true;
        options.advance_before_lookup = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Bo".into(),
            },
            &mut options,
        );

        // Ana=v1, Bo=v2, and the injected newer session-only write=v3. The
        // original Bo lookup must still match its frozen v2 content, then
        // reload v3 before publishing rather than hashing a fresh v3 merge.
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);
        assert_eq!(storage.current_version().unwrap(), 3);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().entities.len(), 2);
        assert_eq!(disk_model(&storage).version, 3);
        assert_eq!(disk_model(&storage).entities.len(), 2);
        assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 2);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2);
        assert_eq!(storage.current_version().unwrap(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_hydrates_envelope_version_and_next_submission_succeeds() {
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-envelope-version-test-{}",
            Uuid::new_v4()
        ));
        let path = dir.join("state.json");
        let storage = JsonFile::open(&path, reducer());
        storage
            .commit(&Change {
                change_id: Uuid::new_v4(),
                expected_version: 0,
                events: Vec::new(),
                                session: None,
            })
            .unwrap();

        // The envelope version is authoritative: another writer advanced it.
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["version"] = serde_json::json!(5);
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();

        let loaded = load_strict(&storage).unwrap().expect("stored model");
        assert_eq!(loaded.version, 5);
        let mut core = Core::new_with(BorrowChecker, loaded);
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
            &mut options,
        );
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(storage.current_version().unwrap(), 6);
        assert_eq!(disk_model(&storage).entities.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_missing_reload_document_fails_without_empty_publish_or_write_retry() {
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-missing-reload-test-{}",
            Uuid::new_v4()
        ));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
            &mut options,
        );

        // Bo commits at v2, another write advances storage to v3, and the
        // document disappears before the required publish reconciliation.
        options.lose_next_ack = true;
        options.advance_before_lookup = true;
        options.missing_next_reload = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Bo".into(),
            },
            &mut options,
        );

        let change_id = core.view().save_state.change_id().unwrap();
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some("Couldn't refresh saved data. Try again.")
        );
        assert_eq!(
            core.view().recovery_action,
            Some(RecoveryAction::ReloadModel)
        );
        assert_eq!(core.view().save_attempt_id, None);
        assert_eq!(core.view().entities.len(), 2, "last good view is retained");
        assert!(storage.load().unwrap().is_none());
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2, "retry never replays the write");
        assert_eq!(options.lookup_calls, 1, "retry is a reload, not a lookup");
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });
        assert_eq!(core.view().entities.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_committed_different_uses_integrity_recovery_without_blind_retry() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-integrity-test-{}", Uuid::new_v4()));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
            &mut options,
        );

        options.lose_next_ack = true;
        options.different_next_lookup = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Bo".into(),
            },
            &mut options,
        );

        let change_id = core.view().save_state.change_id().unwrap();
        assert_eq!(
            core.view().save_state,
            SaveState::IntegrityError { change_id }
        );
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some("Saved data doesn't match this change. Refresh saved data and try again.")
        );
        assert_eq!(
            core.view().recovery_action,
            Some(RecoveryAction::ReloadModel)
        );
        assert!(!core.view().can_cancel_save);
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2, "integrity retry never rewrites");
        assert_eq!(storage.current_version().unwrap(), 2);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(
            core.view().recovery_message.as_deref(),
            Some("Saved data doesn't match this change. Refresh saved data and try again.")
        );
        assert_eq!(core.view().recovery_action, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_first_ever_staged_cancel_hydrates_legitimate_empty_document() {
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-empty-cancel-test-{}",
            Uuid::new_v4()
        ));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let entity = borrowchecker_core::domain::Entity {
            id: Uuid::new_v4(),
            display_name: "Ana".into(),
            removed: false,
        };
        let entity_id = entity.id;
        let mut model = Model::default();
        model.entities.push(entity);
        model.session.selected_entity = Some(entity_id);
        model.set_authoritative_version(0);
        let mut core = Core::new_with(BorrowChecker, model);
        let mut options = DriveOptions::default();
        drive(&mut core, &storage, Event::SetNewLedgerName("First".into()));
        drive(
            &mut core,
            &storage,
            Event::ToggleNewLedgerParticipant {
                id: entity_id,
                checked: true,
            },
        );

        options.fail_next_persist = true;
        drive_with_options(&mut core, &storage, Event::CreateLedger, &mut options);
        assert!(core.view().can_cancel_save);
        options.missing_next_reload = true;
        drive_with_options(&mut core, &storage, Event::CancelSave, &mut options);

        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.recovery_message, None);
        assert!(vm.ledgers.is_empty());
        assert_eq!(vm.new_ledger.name, "First");
        assert!(
            vm.new_ledger
                .participants
                .iter()
                .any(|participant| { participant.id == entity_id && participant.checked })
        );
        assert_eq!(options.persist_calls, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_save_failure_preserves_editor_then_retry_recovers() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-retry-test-{}", Uuid::new_v4()));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
            &mut options,
        );
        create_ledger(&mut core, &storage, "Group");
        drive(&mut core, &storage, Event::OpenExpenseForm(None));
        let draft = edited_draft(&core, "Lunch", "12");
        drive(&mut core, &storage, Event::UpdateDraft(draft));

        options.fail_next_persist = true;
        drive_with_options(&mut core, &storage, Event::SubmitExpense, &mut options);
        let vm = core.view();
        assert_eq!(vm.screen, borrowchecker_core::domain::Screen::Editor);
        assert_eq!(vm.editor.amount_text, "12");
        assert_eq!(vm.editor.description, "Lunch");
        assert_eq!(
            vm.recovery_message.as_deref(),
            Some("Couldn't save locally — the change wasn't saved. Try again.")
        );
        assert!(disk_model(&storage).expenses.is_empty());

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        let vm = core.view();
        assert_eq!(vm.screen, borrowchecker_core::domain::Screen::GroupDetail);
        assert_eq!(vm.editor.amount_text, "");
        assert_eq!(vm.recovery_message, None);
        assert_eq!(disk_model(&storage).expenses.len(), 1);
        let restarted = load_strict(&storage).unwrap().unwrap();
        assert_eq!(
            restarted.session.screen,
            borrowchecker_core::domain::Screen::GroupDetail
        );
        assert!(restarted.session.draft.amount_text.is_empty());

        // Once the matching ack arrives, a new command can persist normally.
        add_expense(&mut core, &storage, "Dinner", "13");
        assert_eq!(disk_model(&storage).expenses.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_failed_switch_preserves_destination_records_on_later_commit() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-atomic-test-{}", Uuid::new_v4()));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        drive(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
        );
        let ledger_a = create_ledger(&mut core, &storage, "A");
        add_expense(&mut core, &storage, "in A", "10");
        let ledger_b = create_ledger(&mut core, &storage, "B");
        add_expense(&mut core, &storage, "in B", "20");
        assert_eq!(disk_model(&storage).expenses.len(), 2);

        let mut options = DriveOptions {
            fail_ledger_reads: true,
            ..DriveOptions::default()
        };
        drive_with_options(
            &mut core,
            &storage,
            Event::SwitchLedger(ledger_a),
            &mut options,
        );
        let vm = core.view();
        assert_eq!(
            vm.ledgers
                .iter()
                .find(|ledger| ledger.is_current)
                .unwrap()
                .id,
            ledger_b
        );
        assert_eq!(vm.group.unwrap().expenses[0].description, "in B");
        assert_eq!(vm.ledger_load_error.unwrap().ledger_id, ledger_a);
        assert!(!vm.loading_ledger);

        options.fail_ledger_reads = false;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Bo".into(),
            },
            &mut options,
        );
        let full = disk_model(&storage);
        assert_eq!(full.expenses.len(), 2);
        assert!(
            full.expenses
                .iter()
                .any(|expense| { expense.ledger_id == ledger_a && expense.description == "in A" })
        );
        assert!(
            full.expenses
                .iter()
                .any(|expense| { expense.ledger_id == ledger_b && expense.description == "in B" })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_load_rejects_a_future_storage_format_with_spec_copy() {
        let dir =
            std::env::temp_dir().join(format!("borrowchecker-format-test-{}", Uuid::new_v4()));
        let path = dir.join("state.json");
        let storage = JsonFile::open(&path, reducer());
        let mut core = Core::<BorrowChecker>::new();
        drive(
            &mut core,
            &storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
        );
        let mut document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        document["format_version"] = serde_json::json!(99);
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();

        let error = load_strict(&storage).unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 99 }
        ));
        assert_eq!(
            load_error_message(&error),
            "This data was saved by a different app version and can't be opened here."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn management_core_with_group(storage: &dyn Storage) -> (Core<BorrowChecker>, Uuid, Uuid) {
        let mut core = Core::<BorrowChecker>::new();
        drive(
            &mut core,
            storage,
            Event::AddEntity {
                display_name: "Ana".into(),
            },
        );
        let ana = core.view().selected_entity.unwrap();
        let ledger_id = create_ledger(&mut core, storage, "Old");
        (core, ana, ledger_id)
    }

    #[test]
    fn group_creation_batch_commits_atomically_with_lost_ack_restart_and_rename_link() {
        use std::collections::BTreeSet;

        let dir =
            std::env::temp_dir().join(format!("borrowchecker-group-batch-test-{}", Uuid::new_v4()));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        for name in ["Ana", "Bo"] {
            drive_with_options(
                &mut core,
                &storage,
                Event::AddEntity {
                    display_name: name.into(),
                },
                &mut options,
            );
        }
        let old_ledger = create_ledger(&mut core, &storage, "Old");
        add_expense(&mut core, &storage, "keep old record", "10");
        let version_before = storage.current_version().unwrap();
        let history_before = read_history(&storage).unwrap().len();
        let commits_before = options.persist_calls;

        drive(
            &mut core,
            &storage,
            Event::Navigate(borrowchecker_core::domain::Screen::GroupNew),
        );
        drive(&mut core, &storage, Event::SetNewGroupName("New".into()));
        drive(
            &mut core,
            &storage,
            Event::StageNewPerson { name: "Cy".into() },
        );
        drive(
            &mut core,
            &storage,
            Event::StageNewPerson { name: "Dee".into() },
        );
        let temp_ids: Vec<Uuid> = core
            .view()
            .group_new
            .staged_people
            .iter()
            .map(|person| person.temp_id)
            .collect();

        options.lose_next_ack = true;
        drive_with_options(&mut core, &storage, Event::CreateGroup, &mut options);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(options.lookup_calls, 1);
        assert_eq!(options.persist_calls, commits_before + 1);
        assert_eq!(storage.current_version().unwrap(), version_before + 1);
        let new_ledger = core.view().group.unwrap().id;
        assert!(core.view().group.unwrap().expenses.is_empty());

        let history = read_history(&storage).unwrap();
        assert_eq!(history.len(), history_before + 3);
        let batch = &history[history.len() - 3..];
        assert_eq!(batch[0].event_type, "entity.added");
        assert_eq!(batch[1].event_type, "entity.added");
        assert_eq!(batch[2].event_type, "ledger.created");
        assert_eq!(
            batch
                .iter()
                .map(|event| event.id)
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        assert!(batch.iter().all(|event| event.previous.is_empty()));
        let creation_envelope_id = batch[2].id;
        let full = disk_model(&storage);
        assert_eq!(full.expenses.len(), 1);
        assert_eq!(full.expenses[0].ledger_id, old_ledger);
        assert_eq!(full.expenses[0].description, "keep old record");
        assert!(
            full.expenses
                .iter()
                .all(|expense| expense.ledger_id != new_ledger)
        );
        for envelope in &batch[..2] {
            let DomainEvent::EntityAdded { entity } = &envelope.payload else {
                panic!("expected entity.added");
            };
            assert_eq!(full.last_event[&entity.id], envelope.id);
            assert!(!temp_ids.contains(&entity.id));
        }
        let DomainEvent::LedgerCreated { ledger } = &batch[2].payload else {
            panic!("expected ledger.created");
        };
        assert_eq!(ledger.id, new_ledger);
        assert_eq!(full.last_event[&new_ledger], creation_envelope_id);
        let document = storage.export().unwrap();
        let state = document["state"].to_string();
        assert!(!state.contains("\"new_ledger\""));
        for temp_id in temp_ids {
            assert!(!state.contains(&temp_id.to_string()));
        }

        let commits_after_create = options.persist_calls;
        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, commits_after_create);
        assert_eq!(options.lookup_calls, 1);
        assert_eq!(storage.current_version().unwrap(), version_before + 1);
        assert_eq!(read_history(&storage).unwrap().len(), history_before + 3);

        drive(
            &mut core,
            &storage,
            Event::RenameLedger {
                ledger_id: new_ledger,
                new_display_name: "Renamed".into(),
            },
        );
        assert_eq!(storage.current_version().unwrap(), version_before + 2);
        let history = read_history(&storage).unwrap();
        let renamed = history.last().unwrap();
        assert_eq!(renamed.event_type, "ledger.renamed");
        assert_eq!(renamed.previous, vec![creation_envelope_id]);

        let restored = load_strict(&storage).unwrap().unwrap();
        assert_eq!(restored.session.current_ledger, Some(new_ledger));
        assert!(restored.expenses.is_empty());
        assert!(restored.settlements.is_empty());
        assert_eq!(restored.entities.len(), 4);
        assert_eq!(restored.ledgers.len(), 2);
        assert!(restored.session.new_ledger.staged_people.is_empty());
        assert_eq!(read_ledger(&storage, new_ledger).unwrap().expenses.len(), 0);
        let old_records = read_ledger(&storage, old_ledger).unwrap();
        assert_eq!(old_records.expenses.len(), 1);
        assert_eq!(old_records.expenses[0].description, "keep old record");
        assert_eq!(disk_model(&storage).expenses.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_person_batch_rolls_back_atomically_on_version_mismatch() {
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-settings-rollback-test-{}",
            Uuid::new_v4()
        ));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let (core, _ana, ledger_id) = management_core_with_group(&storage);
        let effects = core.process_event(Event::AddPersonToGroup {
            ledger_id,
            name: "Cy".into(),
        });
        let original = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let prepared = prepare_operation(&storage, &original).unwrap();
        assert_eq!(prepared.events.len(), 2);

        // A newer authoritative write wins; neither half of the stale batch may land.
        // The concurrent write is a real event so it survives replay.
        let current = storage.current_version().unwrap();
        let newer_entity = borrowchecker_core::domain::Entity {
            id: Uuid::new_v4(),
            display_name: "Newer".into(),
            removed: false,
        };
        let newer_entry = HistoryEntry {
            id: Uuid::new_v4(),
            event_type: "entity.added".to_string(),
            at: chrono::Utc::now().to_rfc3339(),
            by: Uuid::new_v4(),
            previous: Vec::new(),
            payload: serde_json::to_value(DomainEvent::EntityAdded {
                entity: newer_entity,
            })
            .unwrap(),
            change_id: Uuid::nil(),
        };
        storage
            .commit(&Change {
                change_id: Uuid::new_v4(),
                expected_version: current,
                events: vec![newer_entry],
                session: None,
            })
            .unwrap();
        let before_failed_batch = storage.export().unwrap();
        let history_before = read_history(&storage).unwrap().len();
        let error = commit_prepared(&storage, &prepared).unwrap_err();
        assert!(matches!(
            error,
            StorageError::VersionMismatch { expected, actual }
                if expected == prepared.expected_version && actual == current + 1
        ));
        assert_eq!(storage.export().unwrap(), before_failed_batch);
        assert_eq!(read_history(&storage).unwrap().len(), history_before);
        let full = disk_model(&storage);
        assert!(
            full.entities
                .iter()
                .any(|entity| entity.display_name == "Newer")
        );
        assert!(
            !full
                .entities
                .iter()
                .any(|entity| entity.display_name == "Cy")
        );
        assert_eq!(full.ledgers[0].participants.len(), 1);
        assert_eq!(
            core.view().entities.len(),
            1,
            "staged live state is unchanged"
        );
        assert_eq!(core.view().group.unwrap().participants.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_person_batch_commit_is_ordered_linked_and_idempotent() {
        use std::collections::BTreeSet;

        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-settings-batch-test-{}",
            Uuid::new_v4()
        ));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let (core, _ana, ledger_id) = management_core_with_group(&storage);
        let version_before = storage.current_version().unwrap();
        let history_before = read_history(&storage).unwrap();
        let prior_group_event = history_before.last().unwrap().id;
        let effects = core.process_event(Event::AddPersonToGroup {
            ledger_id,
            name: "Cy".into(),
        });
        let original = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let prepared = prepare_operation(&storage, &original).unwrap();
        let version = commit_prepared(&storage, &prepared).unwrap();
        assert_eq!(version, version_before + 1);
        core.process_event(Event::SaveSucceeded {
            change_id: prepared.change_id,
            version,
            attempt_id: prepared.attempt_id,
        });

        let history = read_history(&storage).unwrap();
        assert_eq!(history.len(), history_before.len() + 2);
        let batch = &history[history.len() - 2..];
        assert_eq!(batch[0].event_type, "entity.added");
        assert_eq!(batch[1].event_type, "ledger.participant_added");
        assert_eq!(
            batch
                .iter()
                .map(|event| event.id)
                .collect::<BTreeSet<_>>()
                .len(),
            2
        );
        assert!(batch[0].previous.is_empty());
        assert_eq!(batch[1].previous, vec![prior_group_event]);
        let DomainEvent::EntityAdded { entity } = &batch[0].payload else {
            panic!("expected entity.added");
        };
        let full = disk_model(&storage);
        assert_eq!(full.last_event[&entity.id], batch[0].id);
        assert_eq!(full.last_event[&ledger_id], batch[1].id);
        assert!(full.ledgers[0].participants.contains(&entity.id));
        assert!(
            core.view()
                .group
                .unwrap()
                .participants
                .iter()
                .any(|member| member.id == entity.id)
        );

        // Identical retry is a no-op, including after a restart.
        assert_eq!(commit_prepared(&storage, &prepared).unwrap(), version);
        assert_eq!(storage.current_version().unwrap(), version);
        assert_eq!(read_history(&storage).unwrap().len(), history.len());
        let restarted = JsonFile::open(dir.join("state.json"), reducer());
        assert_eq!(commit_prepared(&restarted, &prepared).unwrap(), version);
        let restored = load_strict(&restarted).unwrap().unwrap();
        assert!(restored.ledgers[0].participants.contains(&entity.id));
        assert!(
            restored
                .entities
                .iter()
                .any(|candidate| candidate.id == entity.id)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reconcile_create_group_preserves_new_group_records_from_another_writer() {
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-reconcile-cross-group-test-{}",
            Uuid::new_v4()
        ));
        let storage = JsonFile::open(dir.join("state.json"), reducer());
        let (mut core, ana, _ledger_a) = management_core_with_group(&storage);
        drive(
            &mut core,
            &storage,
            Event::Navigate(borrowchecker_core::domain::Screen::GroupNew),
        );
        drive(&mut core, &storage, Event::SetNewGroupName("B".to_string()));
        let original = core
            .process_event(Event::CreateGroup)
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let prepared = prepare_operation(&storage, &original).unwrap();
        let ledger_b = prepared.model.session.current_ledger.unwrap();
        let version_b = commit_prepared(&storage, &prepared).unwrap();
        core.process_event(Event::SaveUnknown {
            operation: prepared.clone(),
            attempt_id: prepared.attempt_id,
        });

        // Another writer commits an expense in B before the lost ack is resolved.
        let expense = borrowchecker_core::domain::Expense {
            id: Uuid::new_v4(),
            ledger_id: ledger_b,
            description: "B written elsewhere".to_string(),
            paid_by: ana,
            amount: "12".parse().unwrap(),
            currency: "EUR".to_string(),
            datetime: chrono::Utc::now(),
            splits: vec![borrowchecker_core::domain::Split {
                entity_id: ana,
                kind: borrowchecker_core::domain::SplitKind::Ratio(
                    borrowchecker_core::domain::Ratio::equal_share(1).unwrap(),
                ),
            }],
            split_mode: borrowchecker_core::domain::SplitMode::Equal,
        };
        let envelope = EventEnvelope {
            id: Uuid::new_v4(),
            event_type: "expense.created".to_string(),
            payload: DomainEvent::ExpenseCreated {
                expense: expense.clone(),
            },
            at: chrono::Utc::now(),
            by: ana,
            previous: Vec::new(),
            corrects: None,
        };
        let mut authoritative = disk_model(&storage);
        authoritative.version = version_b + 1;
        authoritative.expenses.push(expense.clone());
        authoritative.last_event.insert(expense.id, envelope.id);
        let newer_version = commit(
            &storage,
            Uuid::new_v4(),
            version_b,
            &authoritative,
            &[envelope],
        )
        .unwrap();
        assert_eq!(newer_version, version_b + 1);

        let lookup = core
            .process_event(Event::CheckSaveOutcome {
                change_id: prepared.change_id,
            })
            .into_iter()
            .find_map(|effect| match effect {
                Effect::LookupChange(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let (outcome, storage_version) = lookup_change(&storage, &lookup.operation).unwrap();
        assert_eq!(outcome, Some(LookupOutcome::CommittedIdentical));
        assert_eq!(storage_version, newer_version);
        let effects = core.process_event(Event::SaveOutcomeChecked {
            change_id: prepared.change_id,
            outcome: SaveOutcome::Committed,
            storage_version,
            attempt_id: lookup.attempt_id,
        });
        let reload = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::ReloadModel(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let authoritative = load_reconciliation(&storage).unwrap().unwrap();
        assert_eq!(authoritative.expenses.len(), 1);
        core.process_event(Event::Reconciled(
            Box::new(authoritative),
            reload.attempt_id,
        ));
        assert_eq!(core.view().group.unwrap().id, ledger_b);
        assert_eq!(core.view().group.unwrap().expenses.len(), 1);

        // The next commit must merge B's loaded records, not an empty restriction.
        drive(
            &mut core,
            &storage,
            Event::RenameLedger {
                ledger_id: ledger_b,
                new_display_name: "B renamed".to_string(),
            },
        );
        let full = disk_model(&storage);
        assert!(
            full.expenses
                .iter()
                .any(|candidate| candidate.id == expense.id
                    && candidate.ledger_id == ledger_b
                    && candidate.description == "B written elsewhere")
        );
        let reloaded = load_strict(&storage).unwrap().unwrap();
        assert_eq!(reloaded.session.current_ledger, Some(ledger_b));
        assert_eq!(reloaded.expenses.len(), 1);
        assert_eq!(reloaded.expenses[0].id, expense.id);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
