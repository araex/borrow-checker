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
/// memory — the rest stays on disk and is loaded on demand. Corruption and I/O
/// failures are returned so the shell can expose a typed Retry state.
pub fn load_strict(storage: &JsonFile) -> Result<Option<Model>, StorageError> {
    let Some(mut model) = load_full_strict(storage)? else {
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
    use borrowchecker_core::domain::{CustomShareDraft, ExpenseDraft};
    use borrowchecker_core::{BorrowChecker, Effect, Event};
    use crux_core::Core;

    #[derive(Default)]
    struct DriveOptions {
        fail_next_persist: bool,
        fail_ledger_reads: bool,
    }

    /// Drive a core exactly like the shell does: persist results and read
    /// responses are fed back as events. Options inject failures at the same
    /// boundary as the production shell.
    fn drive(core: &mut Core<BorrowChecker>, storage: &JsonFile, event: Event) {
        drive_with_options(core, storage, event, &mut DriveOptions::default());
    }

    fn drive_with_options(
        core: &mut Core<BorrowChecker>,
        storage: &JsonFile,
        event: Event,
        options: &mut DriveOptions,
    ) {
        for effect in core.process_event(event) {
            match effect {
                Effect::Persist(op) => {
                    let op = op.operation;
                    let result = if options.fail_next_persist {
                        options.fail_next_persist = false;
                        Err(StorageError::Corrupt("injected save failure".to_string()))
                    } else {
                        commit(
                            storage,
                            op.change_id,
                            op.expected_version,
                            &op.model,
                            &op.events,
                        )
                    };
                    match result {
                        Ok(_) => drive_with_options(
                            core,
                            storage,
                            Event::SaveSucceeded(op.change_id),
                            options,
                        ),
                        Err(_) => drive_with_options(core, storage, Event::SaveFailed(op), options),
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
                Effect::ReadHistory(_) => {
                    let entries = read_history(storage).unwrap();
                    drive_with_options(core, storage, Event::HistoryLoaded(entries), options);
                }
                Effect::Render(_) | Effect::Notify(_) => {}
            }
        }
    }

    fn disk_model(storage: &JsonFile) -> Model {
        let vs = storage.load().unwrap().expect("document exists");
        serde_json::from_value(vs.state).unwrap()
    }

    fn create_ledger(core: &mut Core<BorrowChecker>, storage: &JsonFile, name: &str) -> Uuid {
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
        storage: &JsonFile,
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
                    core.process_event(Event::SaveSucceeded(op.change_id));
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
                    core.process_event(Event::SaveSucceeded(op.change_id));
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
    fn shell_save_failure_preserves_editor_then_retry_recovers() {
        let dir = std::env::temp_dir().join(format!("borrowchecker-retry-test-{}", Uuid::new_v4()));
        let storage = JsonFile::new(dir.join("state.json"));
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
        create_ledger(&mut core, &storage, "Trip");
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
            vm.error.as_deref(),
            Some("Couldn't save locally — the change wasn't saved. Try again.")
        );
        assert!(disk_model(&storage).expenses.is_empty());

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        let vm = core.view();
        assert_eq!(vm.screen, borrowchecker_core::domain::Screen::GroupDetail);
        assert_eq!(vm.editor.amount_text, "");
        assert_eq!(vm.error, None);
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
        let storage = JsonFile::new(dir.join("state.json"));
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
            fail_next_persist: false,
            fail_ledger_reads: true,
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
        assert_eq!(
            vm.error.as_deref(),
            Some("Something went wrong. Try again.")
        );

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
        let storage = JsonFile::new(&path);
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
        document["format_version"] = serde_json::json!(2);
        std::fs::write(&path, serde_json::to_vec(&document).unwrap()).unwrap();

        let error = load_strict(&storage).unwrap_err();
        assert!(matches!(
            error,
            StorageError::UnsupportedFormatVersion { found: 2 }
        ));
        assert_eq!(
            load_error_message(&error),
            "This data was saved by a different app version and can't be opened here."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
