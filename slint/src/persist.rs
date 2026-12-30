//! Glue between the Crux core and the storage backends.
//!
//! The core stays storage-agnostic: it hands the shell a [`PersistOperation`]
//! and this module translates it into a storage [`Change`] (events only — the
//! event-sourced document carries no state snapshot). State is materialized by
//! the adapter from the complete history through [`reducer`], which projects
//! each storage [`Envelope`]'s known fields into a core envelope and rebuilds
//! the [`Model`] through the core's full-candidate validator — the same apply
//! path live events use, so replay cannot drift from live processing.

use std::collections::BTreeMap;
use std::sync::Arc;

use borrowchecker_core::domain::EventEnvelope;
use borrowchecker_core::wire;
use borrowchecker_core::{GroupData, Model, PersistOperation, SaveFailure};
use borrowchecker_storage::canonical::CanonicalValueRef;
use borrowchecker_storage::{
    Change, Envelope, HistoryEntry, HistoryScope, LookupOutcome, Reducer, Storage, StorageError,
    VersionedState,
};
use uuid::Uuid;

/// The reducer every adapter uses to materialize state from the event log.
///
/// Storage always passes the complete candidate history; the input state is
/// deliberately ignored and the model is rebuilt from empty through
/// [`Model::replay`], so a rejected candidate can never partially mutate prior
/// state and replay is independent of input order. Only each envelope's known
/// fields are projected (header + known payload fields); unknown fields stay
/// byte-exact in the storage arena and are never reparsed here.
pub fn reducer() -> Reducer {
    Arc::new(|_state, envelopes| {
        let envelopes = envelopes
            .iter()
            .map(envelope_from_storage)
            .collect::<Result<Vec<_>, _>>()?;
        let model = Model::replay(&envelopes)?;
        // Replay derives open disputes from the record heads; storage gates
        // publication on that count (resolve-before-push).
        let open_conflicts = model.disputes.len();
        let mut value = serde_json::to_value(model).map_err(|e| e.to_string())?;
        // The replay-derived session is always the device-local default;
        // storage overlays the document's stored session under "local_session"
        // on load. Never emit a replay-derived "session" key, so replayed
        // model state can never be mistaken for the device-local session.
        if let Some(object) = value.as_object_mut() {
            object.remove("session");
        }
        Ok(borrowchecker_storage::Fold {
            state: value,
            open_conflicts,
        })
    })
}

/// Project one storage envelope into a core envelope: the typed header fields
/// plus the payload's KNOWN domain fields, converted through the core's
/// validating wire codec. Unknown envelope fields and unknown payload members
/// are deliberately not projected — they stay byte-exact in the storage arena.
pub fn envelope_from_storage(e: &Envelope) -> Result<EventEnvelope, String> {
    let header = e.header();
    let wire = wire::WireEnvelope {
        id: header.id,
        change_id: header.change_id,
        group_id: header.group_id,
        event_type: header.event_type.clone(),
        payload: project_payload(&header.event_type, e.payload())?,
        at: header.at.clone(),
        by: header.by.clone(),
        previous: header.previous.clone(),
        basis: header.basis.clone(),
        corrects: header.corrects,
        extra: BTreeMap::new(),
    };
    wire::envelope_from_wire(&wire)
}

/// Where a projected value lands while the iterative walk assembles
/// containers. A `Visit` frame's sink always refers to the assemble frame
/// directly below it on the stack.
enum ProjectionSink {
    Root,
    Member(String),
    Element,
}

/// One step of the iterative projection stack.
enum ProjectionFrame<'a> {
    /// Project `node` with `schema` into `sink`.
    Visit {
        node: CanonicalValueRef<'a>,
        schema: wire::PayloadField,
        sink: ProjectionSink,
    },
    /// Assemble an object from its projected known members, one child per
    /// step so each child's subtree completes before the next begins.
    Object {
        members: Vec<(String, CanonicalValueRef<'a>, wire::PayloadField)>,
        next: usize,
        collected: Vec<(String, serde_json::Value)>,
        sink: ProjectionSink,
    },
    /// Assemble an array from its projected elements.
    Array {
        elements: Vec<CanonicalValueRef<'a>>,
        next: usize,
        schema: &'static wire::PayloadField,
        collected: Vec<serde_json::Value>,
        sink: ProjectionSink,
    },
}

/// Deliver a completed value one level up the stack.
fn deliver_projected<'a>(
    value: serde_json::Value,
    sink: ProjectionSink,
    stack: &mut [ProjectionFrame<'a>],
    result: &mut Option<serde_json::Value>,
) {
    match sink {
        ProjectionSink::Root => *result = Some(value),
        ProjectionSink::Member(key) => match stack.last_mut() {
            Some(ProjectionFrame::Object { collected, .. }) => collected.push((key, value)),
            _ => unreachable!("a member sink always sits on its object frame"),
        },
        ProjectionSink::Element => match stack.last_mut() {
            Some(ProjectionFrame::Array { collected, .. }) => collected.push(value),
            _ => unreachable!("an element sink always sits on its array frame"),
        },
    }
}

/// Project the known payload fields of a storage envelope into the JSON value
/// the core wire codec parses.
///
/// The walk is iterative (an explicit stack, never call recursion) and driven
/// by the core's [`wire::payload_schema`]: only known domain fields are
/// read, and unknown members are skipped WITHOUT being traversed, so
/// arbitrarily deep unknown values never recurse through `serde_json::Value`
/// (parse, clone or drop). It fails closed when a known scalar field holds a
/// container, which cannot be copied without recursive traversal; a scalar
/// where a container is expected is passed through untouched and refused by
/// the core's own validation.
fn project_payload(
    event_type: &str,
    payload: CanonicalValueRef<'_>,
) -> Result<serde_json::Value, String> {
    let Some(schema) = wire::payload_schema(event_type) else {
        return Err(format!("unknown event type '{event_type}'"));
    };
    let mut stack = vec![ProjectionFrame::Visit {
        node: payload,
        schema,
        sink: ProjectionSink::Root,
    }];
    let mut result: Option<serde_json::Value> = None;
    while let Some(frame) = stack.pop() {
        match frame {
            ProjectionFrame::Visit { node, schema, sink } => match schema {
                wire::PayloadField::Scalar => {
                    let value = match node {
                        CanonicalValueRef::String(text) => {
                            serde_json::Value::String(text.to_string())
                        }
                        CanonicalValueRef::Bool(flag) => serde_json::Value::Bool(flag),
                        CanonicalValueRef::Object(_) | CanonicalValueRef::Array(_) => {
                            return Err(format!(
                                "payload of '{event_type}' holds a container where the wire codec needs a scalar field"
                            ));
                        }
                    };
                    deliver_projected(value, sink, &mut stack, &mut result);
                }
                wire::PayloadField::Object(fields) => match node {
                    CanonicalValueRef::Object(object) => {
                        let mut members = Vec::new();
                        for (key, child) in object.iter() {
                            if let Some((_, child_schema)) =
                                fields.iter().find(|(known, _)| *known == key)
                            {
                                members.push((key.to_string(), child, *child_schema));
                            }
                            // Unknown members are skipped without traversal.
                        }
                        stack.push(ProjectionFrame::Object {
                            members,
                            next: 0,
                            collected: Vec::new(),
                            sink,
                        });
                    }
                    CanonicalValueRef::String(text) => deliver_projected(
                        serde_json::Value::String(text.to_string()),
                        sink,
                        &mut stack,
                        &mut result,
                    ),
                    CanonicalValueRef::Bool(flag) => deliver_projected(
                        serde_json::Value::Bool(flag),
                        sink,
                        &mut stack,
                        &mut result,
                    ),
                    CanonicalValueRef::Array(_) => {
                        return Err(format!(
                            "payload of '{event_type}' holds an array where the wire codec needs an object field"
                        ));
                    }
                },
                wire::PayloadField::Array(element_schema) => match node {
                    CanonicalValueRef::Array(array) => {
                        stack.push(ProjectionFrame::Array {
                            elements: array.iter().collect(),
                            next: 0,
                            schema: element_schema,
                            collected: Vec::new(),
                            sink,
                        });
                    }
                    CanonicalValueRef::String(text) => deliver_projected(
                        serde_json::Value::String(text.to_string()),
                        sink,
                        &mut stack,
                        &mut result,
                    ),
                    CanonicalValueRef::Bool(flag) => deliver_projected(
                        serde_json::Value::Bool(flag),
                        sink,
                        &mut stack,
                        &mut result,
                    ),
                    CanonicalValueRef::Object(_) => {
                        return Err(format!(
                            "payload of '{event_type}' holds an object where the wire codec needs an array field"
                        ));
                    }
                },
            },
            ProjectionFrame::Object {
                members,
                next,
                collected,
                sink,
            } => {
                if next < members.len() {
                    let (key, child, child_schema) = &members[next];
                    let key = key.clone();
                    let child = *child;
                    let child_schema = *child_schema;
                    stack.push(ProjectionFrame::Object {
                        members,
                        next: next + 1,
                        collected,
                        sink,
                    });
                    stack.push(ProjectionFrame::Visit {
                        node: child,
                        schema: child_schema,
                        sink: ProjectionSink::Member(key),
                    });
                } else {
                    deliver_projected(
                        serde_json::Value::Object(collected.into_iter().collect()),
                        sink,
                        &mut stack,
                        &mut result,
                    );
                }
            }
            ProjectionFrame::Array {
                elements,
                next,
                schema,
                collected,
                sink,
            } => {
                if next < elements.len() {
                    let element = elements[next];
                    stack.push(ProjectionFrame::Array {
                        elements,
                        next: next + 1,
                        schema,
                        collected,
                        sink,
                    });
                    stack.push(ProjectionFrame::Visit {
                        node: element,
                        schema: *schema,
                        sink: ProjectionSink::Element,
                    });
                } else {
                    deliver_projected(
                        serde_json::Value::Array(collected),
                        sink,
                        &mut stack,
                        &mut result,
                    );
                }
            }
        }
    }
    result.ok_or_else(|| format!("payload of '{event_type}' produced no value"))
}

/// Hydrate a [`Model`] from materialized storage state.
///
/// The device-local session arrives under the `local_session` overlay key
/// (see `borrowchecker_storage::adapter_ops::materialize`); a `session` key
/// in the state is replayed model output, which reducer entry points must
/// never emit — it is discarded here so replay state can neither clobber nor
/// be clobbered by the session overlay. A state with no session field at all
/// hydrates the default session.
pub fn hydrate_model(version: u64, mut state: serde_json::Value) -> Result<Model, String> {
    let local_session = state
        .as_object_mut()
        .and_then(|object| object.remove("local_session"));
    if let Some(object) = state.as_object_mut() {
        object.remove("session");
    }
    let mut model: Model = serde_json::from_value(state).map_err(|e| e.to_string())?;
    if let Some(session) = local_session {
        model.session = serde_json::from_value(session).map_err(|e| e.to_string())?;
    }
    model.set_authoritative_version(version);
    Ok(model)
}

/// Load the full persisted model from the backend (lenient: any problem → `None`).
fn load_full(storage: &dyn Storage) -> Option<Model> {
    let VersionedState { version, state, .. } = storage.load().ok()??;
    hydrate_model(version, state).ok()
}

/// Like `load_full`, but reports corruption instead of silently treating the
/// document as absent — a commit must never overwrite a damaged document.
/// Also returns the storage-level pending list (event IDs committed locally
/// but not yet synced) so cold starts can seed the pending indication.
fn load_full_strict(storage: &dyn Storage) -> Result<(Option<Model>, Vec<Uuid>), StorageError> {
    match storage.load()? {
        Some(VersionedState {
            version,
            state,
            pending,
            ..
        }) => hydrate_model(version, state)
            .map(|model| (Some(model), pending))
            .map_err(StorageError::Corrupt),
        None => Ok((None, Vec::new())),
    }
}

/// Load the complete persisted model for reconciliation. The core restricts
/// records after it has preserved the live selection and editable intent.
pub fn load_reconciliation(storage: &dyn Storage) -> Result<Option<Model>, StorageError> {
    load_full_strict(storage).map(|(model, _)| model)
}

/// Load the persisted model, keeping only the current group's records in
/// memory — the rest stays on disk and is loaded on demand. Corruption and I/O
/// failures are returned so the shell can expose a typed Retry state.
pub fn load_strict(storage: &dyn Storage) -> Result<Option<Model>, StorageError> {
    load_strict_with_pending(storage).map(|(model, _)| model)
}

/// Like [`load_strict`], but also returns the storage-level pending list (event
/// IDs committed locally but not yet synced) so the shell can seed the pending
/// indication at cold start: the session's sync bookkeeping is `#[serde(skip)]`
/// and would otherwise reset on every relaunch.
pub fn load_strict_with_pending(
    storage: &dyn Storage,
) -> Result<(Option<Model>, Vec<Uuid>), StorageError> {
    let (model, pending) = load_full_strict(storage)?;
    let Some(mut model) = model else {
        return Ok((None, pending));
    };
    // Cold start (run()) and backend-switch build the core straight from this
    // funnel without dispatching ModelLoaded, so the fresh-device group
    // auto-select must happen here, before records are restricted.
    model.ensure_current_group();
    model.restrict_to_current_group();
    Ok((Some(model), pending))
}

/// UI copy for load failures; raw storage errors stay in logs, never in the
/// view model.
pub fn load_error_message(error: &StorageError) -> &'static str {
    match error {
        StorageError::UnsupportedFormatVersion { .. } => {
            "This data was saved by a different app version and can't be opened here."
        }
        StorageError::Corrupt(_) | StorageError::InvalidData(_) | StorageError::IdConflict(_) => {
            "This history can't be read. The saved data looks damaged."
        }
        StorageError::DatasetMismatch => {
            "This data belongs to a different dataset and can't be opened here."
        }
        StorageError::RemoteRewritten => {
            "The remote history was rewritten and can't be reconciled here."
        }
        _ => "Something went wrong. Try again.",
    }
}

/// UI copy for sync failures, mapped from the typed storage error.
pub fn sync_error_message(error: &StorageError) -> String {
    match error {
        StorageError::Auth => "Sign-in failed. Check your credentials and try again.".to_string(),
        StorageError::HostKeyChanged => {
            "The remote host key changed. Verify the server before syncing again.".to_string()
        }
        StorageError::Network(_) => {
            "Couldn't reach the remote. Check your connection and try again.".to_string()
        }
        StorageError::RemoteBusy => "The remote moved while syncing. Try again.".to_string(),
        StorageError::RemoteRewritten => {
            "The remote history was rewritten. Your local changes are kept; contact support before syncing again.".to_string()
        }
        StorageError::DatasetMismatch => {
            "This remote holds a different dataset. Your local data was not changed.".to_string()
        }
        StorageError::RemoteUninitialized => {
            "The remote has no dataset yet. Set it up before syncing.".to_string()
        }
        StorageError::Uncertain => {
            "The sync outcome is unknown. Check the remote before retrying.".to_string()
        }
        StorageError::Rejected(message) => message.clone(),
        StorageError::Corrupt(_) | StorageError::InvalidData(_) | StorageError::IdConflict(_) => {
            // Never leak the raw internal error (event IDs, hashes); same
            // copy as the load path.
            "This history can't be read. The saved data looks damaged.".to_string()
        }
        other => other.to_string(),
    }
}

/// Read one group's expenses/settlements from storage (on-demand load).
pub fn read_group(storage: &dyn Storage, group_id: Uuid) -> Option<GroupData> {
    let full = load_full(storage)?;
    Some(GroupData {
        expenses: full
            .expenses
            .into_iter()
            .filter(|e| e.group_id == group_id)
            .collect(),
        settlements: full
            .settlements
            .into_iter()
            .filter(|s| s.group_id == group_id)
            .collect(),
    })
}

/// Translate one core envelope into the storage-level entry. The payload goes
/// through the core's wire codec (decimal strings, reduced fraction strings —
/// never JSON numbers); `at` is stamped in the canonical timestamp profile.
fn entry_from_envelope(e: &EventEnvelope) -> Result<HistoryEntry, StorageError> {
    Ok(HistoryEntry {
        id: e.id,
        change_id: e.change_id,
        group_id: e.group_id,
        event_type: e.event_type.clone(),
        payload: wire::payload_to_wire(&e.payload),
        at: e.at.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        by: e.by.clone(),
        previous: e.previous.clone(),
        basis: e.basis.clone(),
        corrects: e.corrects,
        unknown: BTreeMap::new(),
    })
}

/// Translate an exact, prepared operation into the storage change. The change
/// carries only its events plus the device-local session — the event-sourced
/// document has no state snapshot; state is re-derived from the log on every
/// load through [`reducer`], so no disk merge is needed here.
fn change_from_prepared(operation: &PersistOperation) -> Result<Change, StorageError> {
    if !operation.model.session.storage_snapshot_complete {
        return Err(StorageError::Corrupt(
            "save operation was not prepared by the shell".to_string(),
        ));
    }
    let entries: Result<Vec<HistoryEntry>, StorageError> =
        operation.events.iter().map(entry_from_envelope).collect();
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

/// Whether a commit error leaves the outcome unknown: the change may have
/// reached durable storage before the error. The shell must look up the frozen
/// change ID instead of blindly retrying the write.
pub fn outcome_unknown(error: &StorageError) -> bool {
    matches!(
        error,
        StorageError::Io(_) | StorageError::Network(_) | StorageError::Uncertain
    )
}

/// Map storage failures to core's typed, non-raw error contract. Ambiguous
/// transport outcomes never reach this mapping on the commit path — the shell
/// routes them to `lookup_change` first (see [`outcome_unknown`]).
///
/// `change_id` is the frozen operation's ID: a commit-path `IdConflict` means
/// the change ID is already durably committed with different content, which
/// is an integrity failure (not a retryable rejection), so it maps to the
/// same integrity-error recovery the old `DuplicateChange` differing-content
/// case used. The core derives the ID from the operation itself; the parameter
/// keeps this mapping honest for direct calls.
pub fn save_failure(error: &StorageError, change_id: Uuid) -> SaveFailure {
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
        StorageError::IdConflict(_) => SaveFailure::IntegrityError { change_id },
        StorageError::UnsupportedFormatVersion { found } => {
            SaveFailure::UnsupportedFormatVersion { found: *found }
        }
        StorageError::InvalidData(message)
        | StorageError::Rejected(message)
        | StorageError::Unsupported(message)
        | StorageError::Clone(message) => SaveFailure::Rejected(message.clone()),
        StorageError::DatasetMismatch => {
            SaveFailure::Rejected("dataset identity mismatch".to_string())
        }
        StorageError::RemoteUninitialized => {
            SaveFailure::Rejected("the remote dataset is not initialized yet".to_string())
        }
        StorageError::RemoteRewritten => {
            SaveFailure::Rejected("remote history was rewritten".to_string())
        }
        StorageError::RemoteBusy => SaveFailure::Rejected("remote busy".to_string()),
        StorageError::HostKeyChanged => {
            SaveFailure::Rejected("remote host key changed".to_string())
        }
        StorageError::Auth => SaveFailure::Rejected("authentication failed".to_string()),
        // Defensive: ambiguous outcomes are intercepted before this mapping.
        StorageError::Network(_) | StorageError::Uncertain => SaveFailure::Io,
    }
}

/// Read the event history from storage, mapped into core envelopes.
/// Loaded on demand — the core does not keep the log in memory.
pub fn read_history(storage: &dyn Storage) -> Result<Vec<EventEnvelope>, StorageError> {
    let entries = storage.read_history(HistoryScope::All)?;
    entries
        .iter()
        .map(envelope_from_storage)
        .collect::<Result<Vec<_>, _>>()
        .map_err(StorageError::InvalidData)
}

#[cfg(test)]
mod tests {
    use super::*;
    use borrowchecker_core::domain::{CustomShareDraft, ExpenseDraft};
    use borrowchecker_core::{
        BorrowChecker, Effect, Event, RecoveryAction, SaveOutcome, SaveState,
    };
    use borrowchecker_storage_json::JsonFile;
    use crux_core::Core;
    use std::path::{Path, PathBuf};

    #[derive(Default)]
    struct DriveOptions {
        fail_next_persist: bool,
        lose_next_ack: bool,
        advance_before_lookup: bool,
        different_next_lookup: bool,
        /// Commit different content under the outgoing change ID before the
        /// core's own commit (commit-path identity conflict injection).
        conflict_next_commit: bool,
        missing_next_reload: bool,
        fail_group_reads: bool,
        /// Raw document path for tamper injection (JSON-file backend only).
        doc_path: Option<PathBuf>,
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
                            let change_id = original.change_id;
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveFailed {
                                    attempt_id,
                                    operation: original,
                                    failure: save_failure(&error, change_id),
                                },
                                options,
                            );
                            continue;
                        }
                    };
                    options.persist_calls += 1;
                    if options.conflict_next_commit {
                        options.conflict_next_commit = false;
                        // A concurrent writer durably committed DIFFERENT
                        // content under the same change ID (test plumbing at
                        // the same boundary as a real concurrent device).
                        let version = storage.current_version().unwrap();
                        storage
                            .commit(&Change {
                                change_id: op.change_id,
                                expected_version: version,
                                events: Vec::new(),
                                session: None,
                            })
                            .unwrap();
                    }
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
                        Err(error) if outcome_unknown(&error) => {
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
                        Err(error) => {
                            let change_id = op.change_id;
                            drive_with_options(
                                core,
                                storage,
                                Event::SaveFailed {
                                    attempt_id: op.attempt_id,
                                    operation: op,
                                    failure: save_failure(&error, change_id),
                                },
                                options,
                            );
                        }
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
                        let path = options.doc_path.clone().expect("doc path for tamper");
                        let mut document = read_document(&path);
                        let change_id_text = change_id.to_string();
                        let committed = document["changes"]
                            .as_array_mut()
                            .unwrap()
                            .iter_mut()
                            .find(|change| {
                                change["change_id"].as_str() == Some(change_id_text.as_str())
                            })
                            .unwrap();
                        let content_hash = committed["content_hash"].as_str().unwrap().to_string();
                        let flipped = match content_hash.strip_prefix('0') {
                            Some(rest) => format!("1{rest}"),
                            None => format!("0{}", &content_hash[1..]),
                        };
                        committed["content_hash"] = serde_json::json!(flipped);
                        write_document(&path, &document);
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
                Effect::ReadGroup(request) => {
                    let group_id = request.operation.group_id;
                    let generation = request.operation.generation;
                    let data = if options.fail_group_reads {
                        None
                    } else {
                        read_group(storage, group_id)
                    };
                    if let Some(data) = data {
                        drive_with_options(
                            core,
                            storage,
                            Event::GroupLoaded {
                                group_id,
                                generation,
                                data,
                            },
                            options,
                        );
                    } else {
                        drive_with_options(
                            core,
                            storage,
                            Event::GroupLoadFailed {
                                group_id,
                                generation,
                            },
                            options,
                        );
                    }
                }
                Effect::ReadHistory(request) => {
                    let entries = read_history(storage).unwrap();
                    drive_with_options(
                        core,
                        storage,
                        Event::HistoryLoaded {
                            generation: request.operation.generation,
                            entries,
                        },
                        options,
                    );
                }
                Effect::Render(_) | Effect::Notify(_) => {}
                // Sync/backend effects are driven by the shell, not these tests.
                Effect::Sync(_) | Effect::OpenBackend(_) => {}
                // FX fetches are driven by the shell; tests answer them
                // explicitly with Event::FxRatesLoaded when needed.
                Effect::FetchFxRates(_) => {}
            }
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("borrowchecker-{tag}-{}", Uuid::new_v4()))
    }

    fn json_storage(dir: &Path) -> JsonFile {
        JsonFile::open(dir.join("state.json"), reducer())
    }

    fn state_path(dir: &Path) -> PathBuf {
        dir.join("state.json")
    }

    /// The raw document file behind a JSON-file backend (test plumbing for
    /// tamper injection at the same boundary as a concurrent writer).
    fn read_document(path: &Path) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn write_document(path: &Path, document: &serde_json::Value) {
        std::fs::write(path, serde_json::to_vec(document).unwrap()).unwrap();
    }

    fn disk_model(storage: &dyn Storage) -> Model {
        let vs = storage.load().unwrap().expect("document exists");
        hydrate_model(vs.version, vs.state).unwrap()
    }

    /// Create a group with its creator through the core's atomic creation
    /// flow, driven like the shell drives it.
    fn create_group(
        core: &mut Core<BorrowChecker>,
        storage: &dyn Storage,
        name: &str,
        creator: &str,
        options: &mut DriveOptions,
    ) -> Uuid {
        drive_with_options(
            core,
            storage,
            Event::SetNewGroupName(name.to_string()),
            options,
        );
        drive_with_options(
            core,
            storage,
            Event::SetCreatorName(creator.to_string()),
            options,
        );
        drive_with_options(core, storage, Event::CreateGroup, options);
        core.view()
            .groups
            .iter()
            .find(|group| group.display_name == name)
            .unwrap()
            .id
    }

    fn add_member(
        core: &mut Core<BorrowChecker>,
        storage: &dyn Storage,
        group_id: Uuid,
        name: &str,
        options: &mut DriveOptions,
    ) -> Uuid {
        drive_with_options(
            core,
            storage,
            Event::AddMember {
                group_id,
                name: name.to_string(),
            },
            options,
        );
        core.view()
            .members
            .iter()
            .find(|member| member.display_name == name)
            .unwrap()
            .id
    }

    fn edited_draft(core: &Core<BorrowChecker>, description: &str, amount: &str) -> ExpenseDraft {
        let editor = core.view().editor;
        ExpenseDraft {
            description: description.to_string(),
            amount_text: amount.to_string(),
            currency: editor.currency,
            convert_currency: String::new(),
            rate_text: String::new(),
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
                    member_id: share.member_id,
                    input: share.input.clone(),
                })
                .collect(),
            split_choices: None,
            error: None,
        }
    }

    fn add_expense(
        core: &mut Core<BorrowChecker>,
        storage: &dyn Storage,
        description: &str,
        amount: &str,
        options: &mut DriveOptions,
    ) {
        drive_with_options(core, storage, Event::OpenExpenseForm(None), options);
        let draft = edited_draft(core, description, amount);
        drive_with_options(core, storage, Event::UpdateDraft(draft), options);
        drive_with_options(core, storage, Event::SubmitExpense, options);
    }

    #[test]
    fn switching_groups_never_drops_other_groups_records() {
        let dir = temp_dir("switch-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();

        let group_a = create_group(
            &mut core,
            &storage,
            "A",
            "Ana",
            &mut DriveOptions::default(),
        );
        let ana = core.view().selected_member.unwrap();
        add_expense(
            &mut core,
            &storage,
            "in A",
            "10",
            &mut DriveOptions::default(),
        );

        let group_b = create_group(
            &mut core,
            &storage,
            "B",
            "Ana",
            &mut DriveOptions::default(),
        );
        add_expense(
            &mut core,
            &storage,
            "in B",
            "20",
            &mut DriveOptions::default(),
        );

        assert_eq!(disk_model(&storage).expenses.len(), 2);

        // Restart: memory is restricted to the current group (B)...
        let mut core = Core::new_with(BorrowChecker, load_strict(&storage).unwrap().unwrap());
        // ...switch to A and back to B, committing at each step as the shell does.
        drive(&mut core, &storage, Event::SwitchGroup(group_a));
        drive(&mut core, &storage, Event::SwitchGroup(group_b));
        assert_eq!(
            disk_model(&storage).expenses.len(),
            2,
            "switching groups must not drop the other group's records"
        );

        // Edit A's expense after the switches, then delete B's: the disk
        // document must keep exactly A's updated expense.
        drive(&mut core, &storage, Event::SwitchGroup(group_a));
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
        drive(&mut core, &storage, Event::SwitchGroup(group_b));
        let exp_b = core.view().group.as_ref().unwrap().expenses[0].id;
        drive(&mut core, &storage, Event::DeleteExpense(exp_b));

        let full = disk_model(&storage);
        assert_eq!(full.expenses.len(), 1);
        assert_eq!(full.expenses[0].group_id, group_a);
        assert_eq!(full.expenses[0].description, "in A edited");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_survives_a_storage_roundtrip() {
        let dir = temp_dir("shell-test");
        let storage = json_storage(&dir);

        let mut core = Core::<BorrowChecker>::new();
        let group_id = create_group(
            &mut core,
            &storage,
            "Trip",
            "Ana",
            &mut DriveOptions::default(),
        );
        add_member(
            &mut core,
            &storage,
            group_id,
            "Bo",
            &mut DriveOptions::default(),
        );

        let loaded = load_strict(&storage).unwrap().expect("state should load");
        assert_eq!(loaded.groups.len(), 1);
        assert_eq!(loaded.groups[0].members.len(), 2);
        // The event log lives in storage, not in the model.
        assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_merges_current_group_and_load_restricts_memory() {
        let dir = temp_dir("merge-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();

        let group_a = create_group(
            &mut core,
            &storage,
            "A",
            "Ana",
            &mut DriveOptions::default(),
        );
        add_expense(
            &mut core,
            &storage,
            "in A",
            "10",
            &mut DriveOptions::default(),
        );
        // Second group becomes current (its records are what stays in memory).
        let group_b = create_group(
            &mut core,
            &storage,
            "B",
            "Ana",
            &mut DriveOptions::default(),
        );

        // The full document on disk holds group A's expense.
        let vs = storage.load().unwrap().unwrap();
        let full = hydrate_model(vs.version, vs.state).unwrap();
        assert_eq!(full.expenses.len(), 1);
        assert_eq!(full.expenses[0].group_id, group_a);

        // In-memory load restricts to the current group (B): no expenses.
        let restricted = load_strict(&storage).unwrap().unwrap();
        assert!(restricted.expenses.is_empty());
        assert_eq!(restricted.session.current_group, Some(group_b));

        // read_group pulls group A's records on demand.
        let data = read_group(&storage, group_a).unwrap();
        assert_eq!(data.expenses.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_lost_ack_lookup_publishes_without_a_second_write() {
        let dir = temp_dir("lost-ack-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        let group_id = create_group(&mut core, &storage, "Trip", "Ana", &mut options);
        assert_eq!(options.persist_calls, 1);

        // The JSON commit succeeds, but its acknowledgment is lost. The shell
        // must look up the frozen change ID instead of writing it again.
        options.lose_next_ack = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddMember {
                group_id,
                name: "Bo".into(),
            },
            &mut options,
        );
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().members.len(), 2);
        assert_eq!(disk_model(&storage).groups[0].members.len(), 2);
        assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 3);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_lookup_after_newer_write_uses_frozen_content_and_reconciles() {
        let dir = temp_dir("frozen-lookup-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        let group_id = create_group(&mut core, &storage, "Trip", "Ana", &mut options);

        options.lose_next_ack = true;
        options.advance_before_lookup = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddMember {
                group_id,
                name: "Bo".into(),
            },
            &mut options,
        );

        // Group=v1, Bo=v2, and the injected newer session-only write=v3. The
        // original Bo lookup must still match its frozen v2 content, then
        // reload v3 before publishing rather than hashing a fresh v3 merge.
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);
        assert_eq!(storage.current_version().unwrap(), 3);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(core.view().members.len(), 2);
        assert_eq!(disk_model(&storage).version, 3);
        assert_eq!(disk_model(&storage).groups[0].members.len(), 2);
        assert_eq!(storage.read_history(HistoryScope::All).unwrap().len(), 3);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2);
        assert_eq!(storage.current_version().unwrap(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_hydrates_envelope_version_and_next_submission_succeeds() {
        let dir = temp_dir("envelope-version-test");
        let storage = json_storage(&dir);
        storage
            .commit(&Change {
                change_id: Uuid::new_v4(),
                expected_version: 0,
                events: Vec::new(),
                session: None,
            })
            .unwrap();

        // The envelope version is authoritative: another writer advanced it.
        let path = state_path(&dir);
        let mut document = read_document(&path);
        document["version"] = serde_json::json!(5);
        write_document(&path, &document);

        let loaded = load_strict(&storage).unwrap().expect("stored model");
        assert_eq!(loaded.version, 5);
        let mut core = Core::new_with(BorrowChecker, loaded);
        let mut options = DriveOptions::default();
        drive_with_options(
            &mut core,
            &storage,
            Event::SetNewGroupName("Trip".into()),
            &mut options,
        );
        drive_with_options(
            &mut core,
            &storage,
            Event::SetCreatorName("Ana".into()),
            &mut options,
        );
        drive_with_options(&mut core, &storage, Event::CreateGroup, &mut options);
        assert_eq!(core.view().save_state, SaveState::Idle);
        assert_eq!(storage.current_version().unwrap(), 6);
        assert_eq!(disk_model(&storage).groups.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_missing_reload_document_fails_without_empty_publish_or_write_retry() {
        let dir = temp_dir("missing-reload-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        let group_id = create_group(&mut core, &storage, "Trip", "Ana", &mut options);

        // Bo commits at v2, another write advances storage to v3, and the
        // document disappears before the required publish reconciliation.
        options.lose_next_ack = true;
        options.advance_before_lookup = true;
        options.missing_next_reload = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddMember {
                group_id,
                name: "Bo".into(),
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
        // AddMember is a staged management operation: the member publishes
        // only on acknowledgment, so the retained last-good view still shows
        // just the creator — it must not collapse or show unacked state.
        assert_eq!(core.view().members.len(), 1, "last good view is retained");
        assert_eq!(core.view().groups.len(), 1);
        assert!(storage.load().unwrap().is_none());
        assert_eq!(options.persist_calls, 2);
        assert_eq!(options.lookup_calls, 1);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2, "retry never replays the write");
        assert_eq!(options.lookup_calls, 1, "retry is a reload, not a lookup");
        assert_eq!(core.view().save_state, SaveState::Reconciling { change_id });
        assert_eq!(core.view().members.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_committed_different_uses_integrity_recovery_without_blind_retry() {
        let dir = temp_dir("integrity-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions {
            doc_path: Some(state_path(&dir)),
            ..DriveOptions::default()
        };
        let group_id = create_group(&mut core, &storage, "Trip", "Ana", &mut options);

        options.lose_next_ack = true;
        options.different_next_lookup = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddMember {
                group_id,
                name: "Bo".into(),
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
    fn shell_commit_id_conflict_surfaces_integrity_error_not_retryable() {
        let dir = temp_dir("commit-conflict-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        let group_id = create_group(&mut core, &storage, "Trip", "Ana", &mut options);

        // A concurrent writer durably committed DIFFERENT content under the
        // same change ID the core is about to use. The commit-path
        // IdConflict must map to the integrity-error recovery, not to a
        // retryable Rejected.
        options.conflict_next_commit = true;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddMember {
                group_id,
                name: "Bo".into(),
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
        // The mapping itself: a commit-path IdConflict is an integrity
        // failure carrying the frozen operation's change ID.
        assert!(matches!(
            save_failure(&StorageError::IdConflict("conflict".to_string()), change_id),
            SaveFailure::IntegrityError { change_id: id } if id == change_id
        ));
        // The conflicting write never landed: only the group creation and
        // the injected conflicting receipt exist.
        assert_eq!(storage.current_version().unwrap(), 2);
        assert_eq!(disk_model(&storage).groups[0].members.len(), 1);

        drive_with_options(&mut core, &storage, Event::RetrySave, &mut options);
        assert_eq!(options.persist_calls, 2, "integrity retry never rewrites");
        assert_eq!(storage.current_version().unwrap(), 2);
        assert_eq!(core.view().save_state, SaveState::Idle);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_reads_local_session_overlay_without_clobbering_replay_state() {
        use borrowchecker_core::Session;
        use borrowchecker_core::domain::Screen;

        // A state value with no session field at all hydrates the default
        // session.
        let model = hydrate_model(7, serde_json::json!({ "groups": [] })).unwrap();
        assert_eq!(model.version, 7);
        assert_eq!(model.session.current_group, None);
        assert_eq!(model.session.screen, Screen::Onboarding);

        // A replayed "session" key (which reducer entry points must never
        // emit) is discarded, even when no overlay exists.
        let mut state = serde_json::to_value(Model::default()).unwrap();
        state["session"] = serde_json::json!({ "screen": "GroupDetail" });
        let model = hydrate_model(3, state).unwrap();
        assert_eq!(model.session.screen, Screen::Onboarding);
        assert_eq!(model.session.current_group, None);

        // The device-local session comes from the "local_session" overlay
        // only; a replayed "session" key cannot clobber it.
        let group_id = Uuid::new_v4();
        let mut state = serde_json::to_value(Model::default()).unwrap();
        state["session"] = serde_json::json!({ "screen": "GroupDetail" });
        let mut overlay = serde_json::to_value(Session::default()).unwrap();
        overlay["current_group"] = serde_json::json!(group_id);
        state["local_session"] = overlay;
        let model = hydrate_model(3, state).unwrap();
        assert_eq!(model.session.current_group, Some(group_id));
        assert_eq!(model.version, 3);

        // End to end: a committed session round-trips through the
        // local_session overlay while the replayed state stays intact.
        let dir = temp_dir("local-session-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let group_id = create_group(
            &mut core,
            &storage,
            "Trip",
            "Ana",
            &mut DriveOptions::default(),
        );
        let vs = storage.load().unwrap().unwrap();
        assert!(vs.state.get("local_session").is_some());
        assert!(
            vs.state.get("session").is_none(),
            "replayed state never emits a session key"
        );
        let loaded = load_strict(&storage).unwrap().unwrap();
        assert_eq!(loaded.session.current_group, Some(group_id));
        assert_eq!(loaded.groups.len(), 1);
        assert_eq!(loaded.groups[0].members.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_first_ever_staged_cancel_hydrates_legitimate_empty_document() {
        let dir = temp_dir("empty-cancel-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        drive(&mut core, &storage, Event::SetNewGroupName("First".into()));
        drive(&mut core, &storage, Event::SetCreatorName("Ana".into()));

        options.fail_next_persist = true;
        drive_with_options(&mut core, &storage, Event::CreateGroup, &mut options);
        assert!(core.view().can_cancel_save);
        options.missing_next_reload = true;
        drive_with_options(&mut core, &storage, Event::CancelSave, &mut options);

        let vm = core.view();
        assert_eq!(vm.save_state, SaveState::Idle);
        assert_eq!(vm.recovery_message, None);
        assert!(vm.groups.is_empty());
        assert_eq!(vm.group_new.name, "First");
        assert_eq!(vm.group_new.creator_name, "Ana");
        assert_eq!(options.persist_calls, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_save_failure_preserves_editor_then_retry_recovers() {
        let dir = temp_dir("retry-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        create_group(&mut core, &storage, "Trip", "Ana", &mut options);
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
            Some("Couldn't save locally. The change wasn't saved. Try again.")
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
        add_expense(&mut core, &storage, "Dinner", "13", &mut options);
        assert_eq!(disk_model(&storage).expenses.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_failed_switch_preserves_destination_records_on_later_commit() {
        let dir = temp_dir("atomic-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let group_a = create_group(
            &mut core,
            &storage,
            "A",
            "Ana",
            &mut DriveOptions::default(),
        );
        add_expense(
            &mut core,
            &storage,
            "in A",
            "10",
            &mut DriveOptions::default(),
        );
        let group_b = create_group(
            &mut core,
            &storage,
            "B",
            "Ana",
            &mut DriveOptions::default(),
        );
        add_expense(
            &mut core,
            &storage,
            "in B",
            "20",
            &mut DriveOptions::default(),
        );
        assert_eq!(disk_model(&storage).expenses.len(), 2);

        let mut options = DriveOptions {
            fail_group_reads: true,
            ..DriveOptions::default()
        };
        drive_with_options(
            &mut core,
            &storage,
            Event::SwitchGroup(group_a),
            &mut options,
        );
        let vm = core.view();
        assert_eq!(
            vm.groups.iter().find(|group| group.is_current).unwrap().id,
            group_b
        );
        assert_eq!(vm.group.unwrap().expenses[0].description, "in B");
        assert_eq!(vm.group_load_error.unwrap().group_id, group_a);
        assert!(!vm.loading_group);

        options.fail_group_reads = false;
        drive_with_options(
            &mut core,
            &storage,
            Event::AddMember {
                group_id: group_b,
                name: "Bo".into(),
            },
            &mut options,
        );
        let full = disk_model(&storage);
        assert_eq!(full.expenses.len(), 2);
        assert!(
            full.expenses
                .iter()
                .any(|expense| expense.group_id == group_a && expense.description == "in A")
        );
        assert!(
            full.expenses
                .iter()
                .any(|expense| expense.group_id == group_b && expense.description == "in B")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shell_load_rejects_a_future_storage_format_with_spec_copy() {
        let dir = temp_dir("format-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        create_group(
            &mut core,
            &storage,
            "Trip",
            "Ana",
            &mut DriveOptions::default(),
        );
        let path = state_path(&dir);
        let mut document = read_document(&path);
        document["format_version"] = serde_json::json!(99);
        write_document(&path, &document);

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

    #[test]
    fn group_creation_batch_commits_atomically_with_lost_ack_restart_and_rename_link() {
        use std::collections::BTreeSet;

        let dir = temp_dir("group-batch-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        let old_group = create_group(&mut core, &storage, "Old", "Ana", &mut options);
        add_expense(&mut core, &storage, "keep old record", "10", &mut options);
        let version_before = storage.current_version().unwrap();
        let history_before = read_history(&storage).unwrap().len();
        let commits_before = options.persist_calls;

        drive(
            &mut core,
            &storage,
            Event::Navigate(borrowchecker_core::domain::Screen::GroupNew),
        );
        drive(&mut core, &storage, Event::SetNewGroupName("New".into()));
        drive(&mut core, &storage, Event::SetCreatorName("Cy".into()));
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
        let new_group = core.view().group.unwrap().id;
        assert!(core.view().group.unwrap().expenses.is_empty());

        let history = read_history(&storage).unwrap();
        assert_eq!(history.len(), history_before + 3);
        let batch = &history[history.len() - 3..];
        assert_eq!(batch[0].event_type, "group.created");
        assert_eq!(batch[1].event_type, "member.added");
        assert_eq!(batch[2].event_type, "member.added");
        assert_eq!(
            batch
                .iter()
                .map(|event| event.id)
                .collect::<BTreeSet<_>>()
                .len(),
            3
        );
        assert!(batch.iter().all(|event| event.previous.is_empty()));
        assert!(batch.iter().all(|event| event.basis.is_empty()));
        let creation_envelope_id = batch[0].id;
        let full = disk_model(&storage);
        assert_eq!(full.expenses.len(), 1);
        assert_eq!(full.expenses[0].group_id, old_group);
        assert_eq!(full.expenses[0].description, "keep old record");
        assert!(
            full.expenses
                .iter()
                .all(|expense| expense.group_id != new_group)
        );
        // The causal index links each record to its creation event.
        assert!(full.record_heads[&new_group].contains(&creation_envelope_id));
        for envelope in &batch[1..] {
            let borrowchecker_core::domain::DomainEvent::MemberAdded { member_id, .. } =
                &envelope.payload
            else {
                panic!("expected member.added");
            };
            assert!(full.record_heads[member_id].contains(&envelope.id));
            assert!(!temp_ids.contains(member_id));
        }
        let path = state_path(&dir);
        let document = read_document(&path);
        let session = document["session"].to_string();
        for temp_id in temp_ids {
            assert!(!session.contains(&temp_id.to_string()));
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
            Event::RenameGroup {
                group_id: new_group,
                new_display_name: "Renamed".into(),
            },
        );
        assert_eq!(storage.current_version().unwrap(), version_before + 2);
        let history = read_history(&storage).unwrap();
        let renamed = history.last().unwrap();
        assert_eq!(renamed.event_type, "group.renamed");
        assert_eq!(renamed.previous, vec![creation_envelope_id]);

        let restored = load_strict(&storage).unwrap().unwrap();
        assert_eq!(restored.session.current_group, Some(new_group));
        assert!(restored.expenses.is_empty());
        assert!(restored.settlements.is_empty());
        assert_eq!(restored.groups.len(), 2);
        assert!(restored.session.new_group.staged_people.is_empty());
        assert_eq!(read_group(&storage, new_group).unwrap().expenses.len(), 0);
        let old_records = read_group(&storage, old_group).unwrap();
        assert_eq!(old_records.expenses.len(), 1);
        assert_eq!(old_records.expenses[0].description, "keep old record");
        assert_eq!(disk_model(&storage).expenses.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_member_batch_rolls_back_atomically_on_version_mismatch() {
        let dir = temp_dir("settings-rollback-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let group_id = create_group(
            &mut core,
            &storage,
            "Trip",
            "Ana",
            &mut DriveOptions::default(),
        );
        let effects = core.process_event(Event::AddMember {
            group_id,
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
        assert_eq!(prepared.events.len(), 1);

        // A newer authoritative write wins; the stale batch may not land.
        // The concurrent write is a real, core-valid group creation.
        let current = storage.current_version().unwrap();
        let newer = borrowchecker_storage::testing::create_group_change(
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            current,
        );
        storage.commit(&newer).unwrap();
        let path = state_path(&dir);
        let before_failed_batch = read_document(&path);
        let history_before = read_history(&storage).unwrap().len();
        let error = commit_prepared(&storage, &prepared).unwrap_err();
        assert!(matches!(
            error,
            StorageError::VersionMismatch { expected, actual }
                if expected == prepared.expected_version && actual == current + 1
        ));
        assert_eq!(read_document(&path), before_failed_batch);
        assert_eq!(read_history(&storage).unwrap().len(), history_before);
        let full = disk_model(&storage);
        assert_eq!(full.groups.len(), 2, "the concurrent group landed");
        assert!(
            !full
                .groups
                .iter()
                .any(|group| group.members.iter().any(|m| m.display_name == "Cy"))
        );
        assert_eq!(
            core.view().members.len(),
            1,
            "staged live state is unchanged"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_member_commit_is_linked_and_idempotent() {
        let dir = temp_dir("settings-batch-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let group_id = create_group(
            &mut core,
            &storage,
            "Trip",
            "Ana",
            &mut DriveOptions::default(),
        );
        let version_before = storage.current_version().unwrap();
        let history_before = read_history(&storage).unwrap().len();
        let creation_change_id = read_history(&storage).unwrap()[0].change_id;

        let effects = core.process_event(Event::AddMember {
            group_id,
            name: "Bo".into(),
        });
        let original = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Persist(operation) => Some(operation.operation),
                _ => None,
            })
            .unwrap();
        let prepared = prepare_operation(&storage, &original).unwrap();
        let first = commit_prepared(&storage, &prepared).unwrap();
        assert_eq!(first, version_before + 1);
        // An identical retry of the same frozen operation is a no-op.
        let second = commit_prepared(&storage, &prepared).unwrap();
        assert_eq!(second, first);

        let history = read_history(&storage).unwrap();
        assert_eq!(history.len(), history_before + 1);
        let added = history.last().unwrap();
        assert_eq!(added.event_type, "member.added");
        assert_eq!(added.group_id, group_id);
        // The new member's change builds on the group's causal head.
        assert_eq!(added.basis, vec![creation_change_id]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transfer_bytes_roundtrip_through_storage_calls() {
        let dir = temp_dir("transfer-test");
        let source = json_storage(&dir.join("source"));
        let mut core = Core::<BorrowChecker>::new();
        let group_id = create_group(
            &mut core,
            &source,
            "Trip",
            "Ana",
            &mut DriveOptions::default(),
        );
        add_expense(
            &mut core,
            &source,
            "Lunch",
            "12",
            &mut DriveOptions::default(),
        );

        // Group export → import into a fresh target preserves bytes and IDs.
        let bytes = source.export_group(group_id).unwrap();
        let target = json_storage(&dir.join("target"));
        let new_version = target.import_group(&bytes, 0).unwrap();
        assert_eq!(new_version, 1);
        let target_history = target.read_history(HistoryScope::All).unwrap();
        let source_history = source.read_history(HistoryScope::Group(group_id)).unwrap();
        assert_eq!(target_history.len(), source_history.len());
        // Import retains exact bytes and IDs; wrapper order (at, then id) may
        // differ from append order, so compare the byte sets.
        let target_bytes: std::collections::BTreeSet<&[u8]> =
            target_history.iter().map(|e| e.canonical_bytes()).collect();
        let source_bytes: std::collections::BTreeSet<&[u8]> =
            source_history.iter().map(|e| e.canonical_bytes()).collect();
        assert_eq!(target_bytes, source_bytes);
        // The imported group replays through the core reducer.
        let loaded = load_strict(&target).unwrap().expect("imported model");
        assert_eq!(loaded.groups.len(), 1);
        assert_eq!(loaded.groups[0].id, group_id);

        // Dataset backup → restore onto a pristine target preserves identity.
        let backup = source.backup_dataset().unwrap();
        let restored = json_storage(&dir.join("restored"));
        let restore_version = restored.restore_dataset(&backup, 0).unwrap();
        assert_eq!(restore_version, 1);
        let restored_loaded = restored.load().unwrap().unwrap();
        let source_loaded = source.load().unwrap().unwrap();
        assert_eq!(restored_loaded.manifest, source_loaded.manifest);

        // Restore onto a non-pristine target is refused.
        let err = restored.restore_dataset(&backup, 1).unwrap_err();
        assert!(matches!(err, StorageError::InvalidData(_)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deep_unknown_payload_members_survive_load_without_recursion() {
        let dir = temp_dir("deep-unknown-test");
        let storage = json_storage(&dir);
        let mut core = Core::<BorrowChecker>::new();
        let mut options = DriveOptions::default();
        let group_id = create_group(&mut core, &storage, "Trip", "Ana", &mut options);
        let creator = core.view().selected_member.expect("creator selected");
        let creation_change_id = read_history(&storage).unwrap()[0].change_id;

        // A member.added whose payload carries a 512-deep UNKNOWN member plus
        // an unknown envelope field. The storage->core projection must skip
        // both without traversing them, and the envelope must keep them
        // byte-exact.
        let mut deep = serde_json::Value::String("bottom".to_string());
        for _ in 0..512 {
            deep = serde_json::Value::Array(vec![deep]);
        }
        let new_member = Uuid::new_v4();
        let entry = HistoryEntry {
            id: Uuid::new_v4(),
            change_id: Uuid::new_v4(),
            group_id,
            event_type: "member.added".to_string(),
            payload: serde_json::json!({
                "display_name": "Bo",
                "member_id": new_member.to_string(),
                "x_deep": deep,
            }),
            at: "2026-12-27T10:15:30Z".to_string(),
            by: creator.to_string(),
            previous: vec![],
            basis: vec![creation_change_id],
            corrects: None,
            unknown: BTreeMap::from([("x_env".to_string(), serde_json::json!({ "nested": true }))]),
        };
        let entry_id = entry.id;
        let change_id = entry.change_id;
        let expected_bytes = Envelope::from_entry(&entry)
            .expect("entry encodes")
            .canonical_bytes()
            .to_vec();
        let version = storage.current_version().unwrap();
        storage
            .commit(&Change {
                change_id,
                expected_version: version,
                events: vec![entry],
                session: None,
            })
            .expect("deep unknown payload commits");

        // Load projects only the known fields: no stack overflow, correct
        // model.
        let loaded = load_strict(&storage)
            .unwrap()
            .expect("deep unknown payload loads");
        assert_eq!(loaded.groups.len(), 1);
        assert_eq!(loaded.groups[0].members.len(), 2);
        assert!(
            loaded.groups[0]
                .members
                .iter()
                .any(|member| member.id == new_member && member.display_name == "Bo")
        );

        // The unknown members remain in the envelope, byte-exact, on disk.
        let history = storage.read_history(HistoryScope::All).unwrap();
        let crafted = history
            .iter()
            .find(|envelope| envelope.id() == entry_id)
            .expect("crafted envelope persisted");
        assert_eq!(crafted.canonical_bytes(), expected_bytes.as_slice());
        let text = std::str::from_utf8(crafted.canonical_bytes()).expect("utf-8");
        assert!(text.contains("\"x_deep\"") && text.contains("\"x_env\""));
        let raw = serde_json::to_string(&read_document(&state_path(&dir))).unwrap();
        assert!(raw.contains("x_deep") && raw.contains("x_env"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projection_walks_known_fields_iteratively_and_fails_closed() {
        use borrowchecker_storage::canonical::CanonicalValue;

        // A deep unknown value built iteratively in the storage arena.
        let mut deep = CanonicalValue::string("bottom");
        for _ in 0..2048 {
            deep = CanonicalValue::array([deep]);
        }
        let member_id = Uuid::new_v4();

        // Unknown members are skipped without traversal, at the payload top
        // level and nested inside known objects and array elements.
        let split = CanonicalValue::object([
            ("amount", CanonicalValue::string("20")),
            ("kind", CanonicalValue::string("fixed")),
            ("member_id", CanonicalValue::string(member_id.to_string())),
            ("x_split_deep", deep.clone()),
        ])
        .unwrap();
        let expense = CanonicalValue::object([
            ("currency", CanonicalValue::string("EUR")),
            ("datetime", CanonicalValue::string("2026-12-27T09:00:00Z")),
            ("description", CanonicalValue::string("Lunch")),
            (
                "group_id",
                CanonicalValue::string(Uuid::new_v4().to_string()),
            ),
            ("id", CanonicalValue::string(Uuid::new_v4().to_string())),
            ("paid_by", CanonicalValue::string(member_id.to_string())),
            (
                "money",
                CanonicalValue::object([
                    ("amount", CanonicalValue::string("20")),
                    ("split_mode", CanonicalValue::string("custom")),
                    ("splits", CanonicalValue::array([split])),
                ])
                .unwrap(),
            ),
            ("x_expense_deep", deep.clone()),
        ])
        .unwrap();
        let payload =
            CanonicalValue::object([("expense", expense), ("x_payload_deep", deep.clone())])
                .unwrap();
        let projected =
            project_payload("expense.created", payload.view()).expect("projection succeeds");
        assert!(projected.get("x_payload_deep").is_none());
        assert!(projected["expense"].get("x_expense_deep").is_none());
        assert!(
            projected["expense"]["money"]["splits"][0]
                .get("x_split_deep")
                .is_none()
        );
        assert_eq!(
            projected["expense"]["money"]["splits"][0]["kind"],
            serde_json::json!("fixed")
        );
        assert_eq!(
            projected["expense"]["money"]["splits"][0]["amount"],
            serde_json::json!("20")
        );

        // Fail closed: a known scalar field holding a container cannot be
        // copied without recursive traversal.
        let bad_scalar = CanonicalValue::object([
            (
                "display_name",
                CanonicalValue::array([CanonicalValue::string("x")]),
            ),
            ("member_id", CanonicalValue::string(member_id.to_string())),
        ])
        .unwrap();
        assert!(project_payload("member.added", bad_scalar.view()).is_err());

        // Fail closed: a container where a scalar is expected at an array
        // position, and unknown event types.
        let bad_array = CanonicalValue::object([(
            "money",
            CanonicalValue::object([(
                "splits",
                CanonicalValue::array([CanonicalValue::array([CanonicalValue::string("x")])]),
            )])
            .unwrap(),
        )])
        .unwrap();
        let expense_payload = CanonicalValue::object([("expense", bad_array)]).unwrap();
        // "splits" holds an array whose element is an array: the split schema
        // expects an object, and copying the inner array would need recursion.
        assert!(project_payload("expense.created", expense_payload.view()).is_err());
        assert!(project_payload("future.event", payload.view()).is_err());
    }
}
