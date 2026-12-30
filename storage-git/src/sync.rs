//! Sync orchestration: recovery, the fetch → core gate → integrate → push
//! attempt loop with bounded restarts, the same-connection expected-old push
//! (the advertisement and update share one authenticated git2 connection),
//! push reconciliation, and the explicit dataset initializer.

use std::path::Path;
use std::sync::{Arc, Mutex};

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::validate;
use borrowchecker_storage::{DatasetManifest, Reducer, StorageError, SyncReport};

use crate::creds::RemoteCredentials;
use crate::journal::{self, InitializeJournal, IntegrateJournal, PushJournal, SaveJournal};
use crate::local::{self, LocalPushOutcome};
use crate::repo::{self, ObjectId, RefUpdate, Repository};
use crate::state::{self, LocalState};
use crate::transport::{self, Remote};
use crate::{LogView, load_log, pending_ids, stage_change_commits};

/// The operation context shared by recovery, sync and initialization.
pub struct SyncCtx<'a> {
    pub repo: &'a mut Repository,
    pub repo_dir: &'a Path,
    pub remote: Option<&'a Remote>,
    pub creds: &'a RemoteCredentials,
    pub home: Option<&'a Path>,
    pub reducer: &'a Reducer,
}

/// Recovery tolerance for the network-dependent push reconciliation step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryMode {
    /// Load and append: a failed push reconciliation leaves the journal in
    /// place and does not fail the operation.
    Local,
    /// Sync: a failed push reconciliation fails the sync.
    Sync,
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}

fn io_message(message: impl Into<String>) -> StorageError {
    StorageError::Io(std::io::Error::other(message.into()))
}

/// Protocol section 7 step 1 (case 135): the LOCAL snapshot must pass the
/// full structural gate — source metadata, the snapshot's own Group
/// invariant, and identity classification over the local log — before any
/// publication or manifest commit, even though every raw envelope already
/// decoded at load. A raw-valid but structurally invalid local log (mixed
/// `by` within one change, a Group without its creation, …) is `InvalidData`
/// here, never published.
fn validate_local_snapshot(view: &LogView) -> Result<(), StorageError> {
    let _ = validate::validate_snapshot(&view.events)?;
    Ok(())
}

const MAX_RESTARTS: usize = 3;

// ---------- observation ----------

/// The authoritative branch discovery of one observation.
#[derive(Debug, Clone, Copy)]
pub struct Observation {
    pub main: Option<ObjectId>,
    pub has_other_branches: bool,
}

/// Classifies an advertised ref snapshot. Zero IDs and the empty-repository
/// `capabilities^{}` dummy are not branches. A successfully parsed
/// advertisement is authoritative evidence; a parse failure never reaches
/// here (it is mapped to `InvalidData` by the caller).
fn classify_refs<'a>(refs: impl IntoIterator<Item = (&'a str, ObjectId)>) -> Observation {
    let mut main = None;
    let mut has_other_branches = false;
    for (name, id) in refs {
        if id.is_zero() || name == "capabilities^{}" {
            continue;
        }
        if name == repo::MAIN_REF {
            main = Some(id);
        } else {
            has_other_branches = true;
        }
    }
    Observation {
        main,
        has_other_branches,
    }
}

/// Observes the remote's branches under the connection rules. Discovery
/// failures are classified by [`transport::map_discovery`]: ambiguous
/// discovery is `InvalidData`, never proof of absence.
///
/// Discovery is read-only, so ambiguous-discovery and network failures are
/// retried a bounded number of times with a short backoff: servers
/// intermittently fail the smart-HTTP advertisement probe in ways a plain
/// retry answers, and a single failed probe must not condemn an otherwise
/// healthy remote. Deterministic classifications (auth and host-key refusals,
/// which [`transport::map_discovery`] returns at once, plus unsupported
/// remote and configuration failures) are never retried.
pub fn observe(ctx: &SyncCtx) -> Result<Observation, StorageError> {
    let remote = ctx.remote.ok_or_else(|| invalid("no remote is bound"))?;
    match remote {
        Remote::Local(path) => {
            let refs = local::observe(path)?;
            Ok(classify_refs(
                refs.iter().map(|(name, id)| (name.as_str(), *id)),
            ))
        }
        Remote::Ssh(_) | Remote::Https(_) => observe_network(ctx, remote),
    }
}

fn observe_network(ctx: &SyncCtx, remote: &Remote) -> Result<Observation, StorageError> {
    let url = transport::network_url(remote)?;
    const ATTEMPTS: usize = 5;
    let mut last: Option<StorageError> = None;
    for attempt in 0..ATTEMPTS {
        // Delta from the previous transport: a failed libgit2 connection may
        // retain failed transport state, so every retry uses a fresh
        // anonymous remote and authenticated connection rather than reusing
        // the failed connection. Discovery remains read-only. Auth and
        // host-key refusals are deterministic and are never retried.
        let attempt_result: Result<Observation, StorageError> = (|| {
            let callbacks = transport::callbacks(remote, ctx.creds, ctx.home)?;
            let mut git_remote = ctx
                .repo
                .remote_anonymous(&url)
                .map_err(transport::map_discovery)?;
            let connection = git_remote
                .connect_auth(git2::Direction::Fetch, Some(callbacks), None)
                .map_err(transport::map_discovery)?;
            let heads = connection.list().map_err(transport::map_discovery)?;
            Ok(classify_refs(
                heads.iter().map(|head| (head.name(), head.oid())),
            ))
        })();
        match attempt_result {
            Ok(observation) => return Ok(observation),
            Err(mapped) => {
                let retryable = match &mapped {
                    StorageError::Network(_) => true,
                    StorageError::InvalidData(msg) => msg.starts_with("ambiguous remote discovery"),
                    _ => false,
                };
                if !retryable || attempt + 1 == ATTEMPTS {
                    return Err(mapped);
                }
                last = Some(mapped);
                std::thread::sleep(std::time::Duration::from_millis(100 * (attempt as u64 + 1)));
            }
        }
    }
    Err(last.expect("at least one attempt ran"))
}

/// Downloads the objects of the remote's advertised tips into the local
/// repository and returns the branch observation the download actually saw.
fn download(ctx: &mut SyncCtx) -> Result<Observation, StorageError> {
    let remote = ctx.remote.ok_or_else(|| invalid("no remote is bound"))?;
    match remote {
        Remote::Local(path) => {
            let refs = local::download(&*ctx.repo, path)?;
            Ok(classify_refs(
                refs.iter().map(|(name, id)| (name.as_str(), *id)),
            ))
        }
        Remote::Ssh(_) | Remote::Https(_) => download_network(ctx, remote),
    }
}

fn download_network(ctx: &mut SyncCtx, remote: &Remote) -> Result<Observation, StorageError> {
    let url = transport::network_url(remote)?;
    let callbacks = transport::callbacks(remote, ctx.creds, ctx.home)?;
    // This anonymous remote is detached from persisted remote configuration
    // but remains attached to the repository. libgit2 explicitly rejects a
    // truly detached `Remote::create_detached` for `Remote::download`.
    let mut git_remote = ctx
        .repo
        .remote_anonymous(&url)
        .map_err(transport::transport_error)?;
    let mut connection = git_remote
        .connect_auth(git2::Direction::Fetch, Some(callbacks), None)
        .map_err(transport::map_discovery)?;

    // The installed libgit2 2.0 refspec parser rejects the source-only
    // wildcard `refs/*`, so use one exact source-only refspec per advertised,
    // nonzero ref, with no `:destination`. Peeled `^{}` pseudo-refs are
    // excluded because their base refs download the same objects. The ignored
    // live HTTPS test below covers HEAD, annotated tags and the absence of
    // destination ref updates; no `fetch` or `update_tips` call is made here.
    let refspecs: Vec<String> = connection
        .list()
        .map_err(transport::map_discovery)?
        .iter()
        .filter(|head| {
            !head.oid().is_zero()
                && head.name() != "capabilities^{}"
                && !head.name().ends_with("^{}")
        })
        .map(|head| head.name().to_string())
        .collect();
    let mut options = git2::FetchOptions::new();
    options.remote_callbacks(transport::callbacks(remote, ctx.creds, ctx.home)?);
    options.update_fetchhead(false);
    // An empty array means "use the default HEAD" to libgit2, not "download
    // nothing". With no fetchable advertised refs there is no pack to fetch.
    if !refspecs.is_empty() {
        connection
            .remote()
            .download(&refspecs, Some(&mut options))
            .map_err(transport::transport_error)?;
    }
    let heads = connection
        .remote()
        .list()
        .map_err(transport::map_discovery)?;
    Ok(classify_refs(
        heads.iter().map(|head| (head.name(), head.oid())),
    ))
}

// ---------- accepted tip helpers ----------

/// Moves the accepted remote tip to `new`, conditionally on its current
/// value.
fn move_accepted(ctx: &SyncCtx, new: ObjectId) -> Result<(), StorageError> {
    let current = repo::read_ref(ctx.repo, repo::REMOTE_REF)?;
    match repo::conditional_ref(ctx.repo_dir, repo::REMOTE_REF, Some(new), current)? {
        RefUpdate::Done => Ok(()),
        RefUpdate::NotAtExpected => Err(io_message("accepted remote tip moved concurrently")),
    }
}

/// Deletes the accepted remote tip (binding step 4), conditionally on its
/// current value, retrying once on a concurrent move.
pub fn delete_accepted_tip(ctx: &SyncCtx) -> Result<(), StorageError> {
    for _ in 0..2 {
        let current = repo::read_ref(ctx.repo, repo::REMOTE_REF)?;
        let Some(current) = current else {
            return Ok(());
        };
        match repo::conditional_ref(ctx.repo_dir, repo::REMOTE_REF, None, Some(current))? {
            RefUpdate::Done => return Ok(()),
            RefUpdate::NotAtExpected => continue,
        }
    }
    Err(io_message(
        "accepted remote tip moved concurrently during deletion",
    ))
}

/// Blocks the remote with a reason in the repository config.
fn block_remote(ctx: &SyncCtx, reason: &str) -> Result<(), StorageError> {
    journal::config_set(ctx.repo_dir, journal::CONFIG_BLOCKED, Some(reason))
}

// ---------- recovery ----------

/// Runs recovery before a public operation. Steps per the protocol: log tip
/// readability, the durable save transaction, blocked-remote journal cleanup,
/// binding completion, integration completion, initializer reconciliation,
/// and push reconciliation (network; tolerance depends on [`RecoveryMode`]).
pub fn recovery(ctx: &mut SyncCtx, mode: RecoveryMode) -> Result<(), StorageError> {
    // 1. Log tip. Unreadable is Io, never absence.
    let log_tip = repo::read_ref(ctx.repo, repo::LOG_REF)?;
    // 1b. Durable local save transaction: complete it from its journal,
    // accepting only matching old/new states.
    recover_save_transaction(ctx)?;
    // 1c. A crashed network push may have left its temporary source ref.
    // Cleanup is best-effort; journals and remote observation, never this
    // ref, remain authoritative for delivery reconciliation.
    cleanup_temporary_push_ref(ctx, None);
    // 2. Blocked remote: remove its push and initialize journals.
    if journal::blocked(ctx.repo_dir)?.is_some() {
        journal::remove_push_journal(ctx.repo_dir)?;
        journal::remove_initialize_journal(ctx.repo_dir)?;
    }
    // 3. Binding journal: complete binding steps 4 to 6 (`-` completes an
    // unbind).
    if let Some(url) = journal::read_binding_journal(ctx.repo_dir)? {
        delete_accepted_tip(ctx)?;
        if url == journal::BINDING_UNBIND {
            journal::config_set(ctx.repo_dir, journal::CONFIG_REMOTE_URL, None)?;
        } else {
            journal::config_set(ctx.repo_dir, journal::CONFIG_REMOTE_URL, Some(&url))?;
        }
        journal::config_set(ctx.repo_dir, journal::CONFIG_BLOCKED, None)?;
        journal::remove_push_journal(ctx.repo_dir)?;
        journal::remove_initialize_journal(ctx.repo_dir)?;
        journal::remove_binding_journal(ctx.repo_dir)?;
    }
    // 4. Integration journal.
    if let Some(journal_entry) = journal::read_integrate_journal(ctx.repo_dir)? {
        let bound = journal::bound_url(ctx.repo_dir)?;
        if bound.as_deref() == Some(journal_entry.url.as_str()) {
            complete_integration(ctx, log_tip, &journal_entry)?;
        }
        // A journal of another URL is removed.
        journal::remove_integrate_journal(ctx.repo_dir)?;
    }
    // 4b. Initialize journal: settle the initialization delivery (network).
    // An unresolved journal blocks Group writes until reconciled.
    if let Some(entry) = journal::read_initialize_journal(ctx.repo_dir)? {
        let bound = journal::bound_url(ctx.repo_dir)?;
        if bound.as_deref() == Some(entry.url.as_str()) {
            match reconcile_initialize(ctx, &entry) {
                Ok(_) => {}
                Err(e) => {
                    if mode == RecoveryMode::Sync {
                        return Err(e);
                    }
                    // Local mode: the journal stays; load and append still
                    // work, but Group writes stay blocked.
                }
            }
        } else {
            // A journal of another URL is removed.
            journal::remove_initialize_journal(ctx.repo_dir)?;
        }
    }
    // 5. Push journal: settle delivery (needs the network).
    if let Some(push_journal) = journal::read_push_journal(ctx.repo_dir)? {
        let bound = journal::bound_url(ctx.repo_dir)?;
        if bound.as_deref() == Some(push_journal.url.as_str()) {
            match reconcile_push(ctx, &push_journal) {
                Ok(_) => {}
                Err(e) => {
                    if mode == RecoveryMode::Sync {
                        return Err(e);
                    }
                    // Local mode: the journal stays; load and append still work.
                }
            }
        } else {
            journal::remove_push_journal(ctx.repo_dir)?;
        }
    }
    Ok(())
}

/// Recovery of the durable local save transaction. The journal records the
/// old/new log tips, the old/new revisions, and the exact receipt and session
/// intent. Recovery accepts only matching old or new states and fails closed
/// on any mismatch.
fn recover_save_transaction(ctx: &SyncCtx) -> Result<(), StorageError> {
    let Some(entry) = journal::read_save_journal(ctx.repo_dir)? else {
        return Ok(());
    };
    let algo = repo::object_format(ctx.repo);
    let parse = |hex: &Option<String>, what: &str| -> Result<Option<ObjectId>, StorageError> {
        match hex {
            None => Ok(None),
            Some(hex) => repo::parse_oid(algo, hex).map(Some).map_err(|_| {
                StorageError::Corrupt(format!("save journal has an invalid {what} tip {hex:?}"))
            }),
        }
    };
    let old_tip = parse(&entry.old_tip, "old log")?;
    let new_tip = parse(&entry.new_tip, "new log")?;
    let tip = repo::read_ref(ctx.repo, repo::LOG_REF)?;
    let local = state::load(ctx.repo_dir)?;

    let receipt_matches = |local: &LocalState| match &entry.receipt {
        None => true,
        Some(receipt) => local
            .receipt(receipt.change_id)
            .is_some_and(|r| r.content_hash == receipt.content_hash),
    };
    let receipt_absent = |local: &LocalState| match &entry.receipt {
        None => true,
        Some(receipt) => local.receipt(receipt.change_id).is_none(),
    };

    // The new state fully applied: nothing left to do but drop the journal.
    if tip == new_tip
        && local.version == entry.new_version
        && receipt_matches(&local)
        && local.session == entry.new_session
    {
        journal::remove_save_journal(ctx.repo_dir)?;
        return Ok(());
    }
    let old_state_intact = local.version == entry.old_version && receipt_absent(&local);
    // The old state fully intact: complete the whole transaction (ref move,
    // then durable metadata).
    if tip == old_tip && old_state_intact {
        if new_tip != old_tip {
            match repo::conditional_ref(ctx.repo_dir, repo::LOG_REF, new_tip, old_tip)? {
                RefUpdate::Done => {}
                RefUpdate::NotAtExpected => {
                    return Err(io_message(
                        "log ref moved concurrently during save recovery",
                    ));
                }
            }
        }
        let mut new_local = local.clone();
        new_local.version = entry.new_version;
        if let Some(receipt) = &entry.receipt {
            new_local.receipts.push(receipt.clone());
        }
        new_local.session = entry.new_session.clone();
        state::save(ctx.repo_dir, &new_local)?;
        journal::remove_save_journal(ctx.repo_dir)?;
        return Ok(());
    }
    // The ref moved but the durable metadata did not (crash between the
    // conditional ref move and the sidecar save): complete the metadata only.
    if new_tip != old_tip && tip == new_tip && old_state_intact {
        let mut new_local = local.clone();
        new_local.version = entry.new_version;
        if let Some(receipt) = &entry.receipt {
            new_local.receipts.push(receipt.clone());
        }
        new_local.session = entry.new_session.clone();
        state::save(ctx.repo_dir, &new_local)?;
        journal::remove_save_journal(ctx.repo_dir)?;
        return Ok(());
    }
    // Neither the old nor the new state matches: fail closed.
    Err(io_message(
        "save journal matches neither the old nor the new state; manual inspection required",
    ))
}

/// Runs one durable local save transaction (review amendment): journal with
/// the old/new log OID, old/new revision and the exact receipt/session
/// intent, written BEFORE the conditional log ref move; then the ref move;
/// then the durable metadata (sidecar); then the journal removal. A
/// session-only save (`new_tip == old_tip`) updates the durable local
/// metadata atomically without a shared commit. Recovery
/// ([`recover_save_transaction`]) completes or fails closed on a crash.
#[allow(clippy::too_many_arguments)]
pub fn save_transaction(
    ctx: &SyncCtx,
    old_tip: Option<ObjectId>,
    new_tip: Option<ObjectId>,
    receipt: Option<state::Receipt>,
    new_session: Option<serde_json::Value>,
) -> Result<u64, StorageError> {
    let local = state::load(ctx.repo_dir)?;
    let entry = SaveJournal {
        old_tip: old_tip.map(|id| repo::oid_to_hex(&id)),
        new_tip: new_tip.map(|id| repo::oid_to_hex(&id)),
        old_version: local.version,
        new_version: local.version + 1,
        receipt,
        new_session,
    };
    journal::write_save_journal(ctx.repo_dir, &entry)?;
    if new_tip != old_tip {
        match repo::conditional_ref(ctx.repo_dir, repo::LOG_REF, new_tip, old_tip)? {
            RefUpdate::Done => {}
            RefUpdate::NotAtExpected => {
                return Err(io_message("log ref moved concurrently during commit"));
            }
        }
        // Read back: at the new tip the ref move counts as done.
        match repo::read_ref(ctx.repo, repo::LOG_REF)? {
            Some(tip) if Some(tip) == new_tip => {}
            _ => {
                return Err(io_message(
                    "log ref does not point at the staged commit after the move",
                ));
            }
        }
    }
    let mut new_local = local.clone();
    new_local.version = entry.new_version;
    if let Some(receipt) = &entry.receipt {
        new_local.receipts.push(receipt.clone());
    }
    new_local.session = entry.new_session.clone();
    state::save(ctx.repo_dir, &new_local)?;
    journal::remove_save_journal(ctx.repo_dir)?;
    Ok(new_local.version)
}

/// Recovery step 4: completes an integration from its journal, including
/// the journaled version transition so a crash cannot under-count the local
/// revision.
fn complete_integration(
    ctx: &SyncCtx,
    log_tip: Option<ObjectId>,
    entry: &IntegrateJournal,
) -> Result<(), StorageError> {
    // Complete the log ref move when it has not happened yet.
    let integrated = if log_tip == Some(entry.new_tip) {
        true
    } else if log_tip == entry.old_tip {
        let new_is_commit = ctx.repo.odb().ok().is_some_and(|odb| {
            odb.read(entry.new_tip)
                .ok()
                .is_some_and(|object| object.kind() == git2::ObjectType::Commit)
        });
        if new_is_commit {
            match repo::conditional_ref(
                ctx.repo_dir,
                repo::LOG_REF,
                Some(entry.new_tip),
                entry.old_tip,
            )? {
                RefUpdate::Done => true,
                RefUpdate::NotAtExpected => {
                    return Err(io_message(
                        "log ref moved concurrently during integration recovery",
                    ));
                }
            }
        } else {
            // The new log tip is not a commit: nothing moved.
            false
        }
    } else {
        return Err(io_message(
            "integration journal does not match the current log tip; manual inspection required",
        ));
    };
    if integrated {
        move_accepted(ctx, entry.fetched_tip)?;
        if let Some((old_version, new_version)) = entry.version {
            complete_version_transition(ctx, old_version, new_version)?;
        }
    }
    Ok(())
}

// ---------- push reconciliation ----------

/// The outcome of settling one push journal.
#[derive(Debug)]
pub enum ReconcileOutcome {
    /// Delivery confirmed; the accepted tip moved to the pushed tip.
    Confirmed,
    /// Delivery did not hold; the journal was removed.
    DidNotHold,
    /// Authoritative absence of `main`; the remote is blocked `uncertain`.
    BlockedUncertain,
    /// The remote was rewritten after the push; blocked `rewritten`.
    BlockedRewritten,
}

/// Settles one push journal: was the pushed tip delivered? Changes only the
/// accepted remote tip, the blocked key and the journal.
pub fn reconcile_push(
    ctx: &mut SyncCtx,
    push_journal: &PushJournal,
) -> Result<ReconcileOutcome, StorageError> {
    // 1. Observe. Any failure leaves the journal in place.
    let observation = observe(ctx)?;
    // 2. Authoritative absence of main.
    let Some(tip) = observation.main else {
        block_remote(ctx, journal::BLOCKED_UNCERTAIN)?;
        journal::remove_push_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::BlockedUncertain);
    };
    // 3. The remote tip is the pushed tip.
    if tip == push_journal.pushed {
        move_accepted(ctx, push_journal.pushed)?;
        journal::remove_push_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::Confirmed);
    }
    // 4. Descendant of the pushed tip: download and verify.
    let observed = download(ctx)?;
    if observed.main != Some(tip) {
        // The remote moved during reconciliation; delivery is unconfirmed.
        return Err(io_message("remote moved during push reconciliation"));
    }
    let descends = repo::is_ancestor_of(ctx.repo, &push_journal.pushed, &tip)?;
    if !descends {
        journal::remove_push_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::DidNotHold);
    }
    let pushed_snapshot = repo::read_snapshot(ctx.repo, &push_journal.pushed)?;
    let tip_snapshot = repo::read_snapshot(ctx.repo, &tip)?;
    let dataset_matches = match (&pushed_snapshot.manifest, &tip_snapshot.manifest) {
        (Some(pushed), Some(observed)) => pushed.dataset_id == observed.dataset_id,
        _ => false,
    };
    let events_held = validate::contains_envelopes(&tip_snapshot.events, &pushed_snapshot.events);
    if dataset_matches && events_held {
        move_accepted(ctx, push_journal.pushed)?;
        journal::remove_push_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::Confirmed);
    }
    block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
    journal::remove_push_journal(ctx.repo_dir)?;
    Ok(ReconcileOutcome::BlockedRewritten)
}

/// Settles one initialize journal: was the proposed manifest-only tip
/// delivered? Zero event equality cannot confirm a manifest publication, so
/// confirmation matches the proposed tip or a descendant retaining the exact
/// manifest. Changes only the accepted remote tip, the blocked key and the
/// journal; an observation failure leaves the journal in place (Group writes
/// stay blocked until reconciled).
pub fn reconcile_initialize(
    ctx: &mut SyncCtx,
    entry: &InitializeJournal,
) -> Result<ReconcileOutcome, StorageError> {
    // 1. Observe. Any failure leaves the journal in place.
    let observation = observe(ctx)?;
    // 2. Authoritative absence of main: the initialization definitely did
    // not land. The journal is removed; the caller may retry explicitly.
    let Some(tip) = observation.main else {
        journal::remove_initialize_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::DidNotHold);
    };
    // 3. The remote tip is the proposed tip: confirmed.
    if tip == entry.proposed {
        move_accepted(ctx, entry.proposed)?;
        journal::remove_initialize_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::Confirmed);
    }
    // 4. A descendant retaining the exact manifest also confirms publication.
    let downloaded = download(ctx)?;
    if downloaded.main != Some(tip) {
        // The remote moved during reconciliation; delivery is unconfirmed.
        return Err(io_message("remote moved during initialize reconciliation"));
    }
    if repo::is_ancestor_of(ctx.repo, &entry.proposed, &tip)? {
        let proposed_snapshot = repo::read_snapshot(ctx.repo, &entry.proposed)?;
        let tip_snapshot = repo::read_snapshot(ctx.repo, &tip)?;
        let manifest_retained = match (&proposed_snapshot.manifest, &tip_snapshot.manifest) {
            (Some(proposed), Some(observed)) => {
                proposed == observed && proposed.dataset_id == entry.dataset_id
            }
            _ => false,
        };
        if manifest_retained {
            move_accepted(ctx, entry.proposed)?;
            journal::remove_initialize_journal(ctx.repo_dir)?;
            return Ok(ReconcileOutcome::Confirmed);
        }
        // A descendant that lost or changed the manifest: rewritten.
        block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
        journal::remove_initialize_journal(ctx.repo_dir)?;
        return Ok(ReconcileOutcome::BlockedRewritten);
    }
    // 5. Not a descendant: another initializer won the race (or the branch
    // was rewritten). The journal is removed; the caller adopts the winner
    // only when its cache is fully pristine.
    journal::remove_initialize_journal(ctx.repo_dir)?;
    Ok(ReconcileOutcome::DidNotHold)
}

// ---------- the push update (same connection, expected old) ----------

/// The classified result of one conditional push attempt.
enum PushOutcome {
    /// Confirmed; the accepted tip was moved and the journal removed.
    Confirmed,
    /// The remote tip moved (or `main` now exists); nothing was sent, or the
    /// refusal was a moved tip. The fresh journal was removed.
    Moved,
    /// Refused for another reason than a moved tip. The journal was removed.
    Rejected(String),
    /// The advertisement has no `main` but other branches. Nothing was sent.
    Unsupported(String),
    /// A definite failure before any update bytes were sent. The fresh
    /// journal was removed.
    PreSend(StorageError),
    /// Ambiguity after update bytes were sent. The journal was kept.
    Uncertain,
}

/// Writes the fresh journal for one push attempt: the ordinary push journal,
/// or the initializer's distinct journal when `init_dataset` is given.
fn write_attempt_journal(
    ctx: &SyncCtx,
    bound_url: &str,
    pushed: ObjectId,
    expected: Option<ObjectId>,
    init_dataset: Option<uuid::Uuid>,
) -> Result<(), StorageError> {
    match init_dataset {
        Some(dataset_id) => journal::write_initialize_journal(
            ctx.repo_dir,
            &InitializeJournal {
                url: bound_url.to_string(),
                expected,
                proposed: pushed,
                dataset_id,
            },
        ),
        None => journal::write_push_journal(
            ctx.repo_dir,
            &PushJournal {
                url: bound_url.to_string(),
                expected,
                pushed,
            },
        ),
    }
}

/// Removes the fresh journal of one push attempt (the same kind that was
/// written). An ambiguous post-send outcome keeps it instead.
fn remove_attempt_journal(
    ctx: &SyncCtx,
    init_dataset: Option<uuid::Uuid>,
) -> Result<(), StorageError> {
    match init_dataset {
        Some(_) => journal::remove_initialize_journal(ctx.repo_dir),
        None => journal::remove_push_journal(ctx.repo_dir),
    }
}

const TEMPORARY_PUSH_REF: &str = "refs/borrow-checker/push";

/// Removes the temporary network-push source ref without allowing cleanup
/// failures to change the push outcome. When `only_if` is `Some`, a ref that
/// no longer has that exact value is preserved. `None` is the best-effort
/// crash-recovery sweep.
fn cleanup_temporary_push_ref(ctx: &SyncCtx, only_if: Option<ObjectId>) {
    let current = match repo::read_ref(ctx.repo, TEMPORARY_PUSH_REF) {
        Ok(current) => current,
        Err(_) => return,
    };
    if only_if.is_some() && current != only_if {
        return;
    }
    let Some(current) = current else {
        return;
    };
    let _ = repo::conditional_ref(ctx.repo_dir, TEMPORARY_PUSH_REF, None, Some(current));
}

/// Clears any stale ref left by a crash, then conditionally creates the
/// temporary source ref needed because an initializer's proposed OID is not
/// yet named by `LOG_REF`.
fn prepare_temporary_push_ref(ctx: &SyncCtx, pushed: ObjectId) -> Result<(), StorageError> {
    if let Some(current) = repo::read_ref(ctx.repo, TEMPORARY_PUSH_REF)? {
        // Best-effort crash cleanup. If it fails, the conditional creation
        // below fails closed rather than overwriting an unexpected ref.
        let _ = repo::conditional_ref(ctx.repo_dir, TEMPORARY_PUSH_REF, None, Some(current));
    }
    match repo::conditional_ref(ctx.repo_dir, TEMPORARY_PUSH_REF, Some(pushed), None)? {
        RefUpdate::Done => Ok(()),
        RefUpdate::NotAtExpected => Err(io_message("temporary push ref moved concurrently")),
    }
}

#[derive(Debug)]
enum PushCallbackFailure {
    Moved,
    Rejected(String),
    Invalid(String),
}

#[derive(Default)]
struct PushCallbackState {
    bytes_began: bool,
    negotiated: bool,
    failure: Option<PushCallbackFailure>,
    ref_status: Option<Result<(), String>>,
}

fn record_push_callback_failure(state: &mut PushCallbackState, failure: PushCallbackFailure) {
    let replace = matches!(
        (&state.failure, &failure),
        (None, _)
            | (
                Some(PushCallbackFailure::Invalid(_)),
                PushCallbackFailure::Moved | PushCallbackFailure::Rejected(_),
            )
    );
    if replace {
        state.failure = Some(failure);
    }
}

fn push_callback_error(
    state: &mut PushCallbackState,
    failure: PushCallbackFailure,
    message: impl Into<String>,
) -> git2::Error {
    let message = message.into();
    record_push_callback_failure(state, failure);
    git2::Error::from_str(&message)
}

fn map_local_push_outcome(outcome: LocalPushOutcome) -> PushOutcome {
    match outcome {
        LocalPushOutcome::Confirmed => PushOutcome::Confirmed,
        LocalPushOutcome::Moved => PushOutcome::Moved,
        LocalPushOutcome::Unsupported(reason) => PushOutcome::Unsupported(reason),
        LocalPushOutcome::Rejected(reason) => PushOutcome::Rejected(reason),
        LocalPushOutcome::PreSend(error) => PushOutcome::PreSend(error),
        LocalPushOutcome::Uncertain => PushOutcome::Uncertain,
    }
}

/// Runs the network advertisement and push on ONE authenticated connection.
/// The temporary ref is removed on every normal return; cleanup is
/// deliberately best-effort so it cannot turn a confirmed remote push into a
/// false failure.
fn push_network(
    ctx: &SyncCtx,
    remote: &Remote,
    pushed: ObjectId,
    expected: Option<ObjectId>,
) -> Result<PushOutcome, StorageError> {
    let outcome = push_network_connected(ctx, remote, pushed, expected);
    cleanup_temporary_push_ref(ctx, Some(pushed));
    outcome
}

fn push_network_connected(
    ctx: &SyncCtx,
    remote: &Remote,
    pushed: ObjectId,
    expected: Option<ObjectId>,
) -> Result<PushOutcome, StorageError> {
    let algo = repo::object_format(ctx.repo);
    let url = transport::network_url(remote)?;
    let connection_callbacks = transport::callbacks(remote, ctx.creds, ctx.home)?;
    let mut git_remote = ctx
        .repo
        .remote_anonymous(&url)
        .map_err(transport::map_discovery)?;
    let mut connection = git_remote
        .connect_auth(git2::Direction::Push, Some(connection_callbacks), None)
        .map_err(transport::map_discovery)?;

    // Own the advertisement before taking `connection.remote()` mutably for
    // the push. There is deliberately no reconnect between list and push.
    let advertised: Vec<(String, ObjectId)> = connection
        .list()
        .map_err(transport::map_discovery)?
        .iter()
        .map(|head| (head.name().to_string(), head.oid()))
        .collect();
    let observation = classify_refs(advertised.iter().map(|(name, id)| (name.as_str(), *id)));
    if observation.main.is_none() && observation.has_other_branches {
        return Ok(PushOutcome::Unsupported(
            "remote has no main branch but advertises other branches".to_string(),
        ));
    }
    if observation.main != expected {
        return Ok(PushOutcome::Moved);
    }
    if let Some(expected) = expected
        && !repo::is_ancestor_of(ctx.repo, &expected, &pushed)?
    {
        return Ok(PushOutcome::Rejected(
            "the pushed tip does not descend from the expected remote tip".to_string(),
        ));
    }

    // All push gates have passed; only now name the proposed OID for libgit2.
    prepare_temporary_push_ref(ctx, pushed)?;
    let state = Arc::new(Mutex::new(PushCallbackState::default()));
    let expected_oid = expected.unwrap_or_else(|| repo::zero_oid(algo));
    let mut callbacks = transport::callbacks(remote, ctx.creds, ctx.home)?;

    let negotiation_state = Arc::clone(&state);
    callbacks.push_negotiation(move |updates| {
        let mut state = negotiation_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.negotiated {
            return Err(push_callback_error(
                &mut state,
                PushCallbackFailure::Invalid("push negotiation ran more than once".to_string()),
                "push negotiation ran more than once",
            ));
        }
        if updates.len() != 1 {
            return Err(push_callback_error(
                &mut state,
                PushCallbackFailure::Invalid(format!(
                    "push negotiation produced {} updates instead of one",
                    updates.len()
                )),
                format!(
                    "push negotiation produced {} updates instead of one",
                    updates.len()
                ),
            ));
        }
        for update in updates {
            if update.dst_refname_bytes() != repo::MAIN_REF.as_bytes() {
                return Err(push_callback_error(
                    &mut state,
                    PushCallbackFailure::Invalid(format!(
                        "push update targeted {:?} instead of {:?}",
                        String::from_utf8_lossy(update.dst_refname_bytes()),
                        repo::MAIN_REF
                    )),
                    "push update targeted an unexpected destination ref",
                ));
            }
            if update.src_refname_bytes() != TEMPORARY_PUSH_REF.as_bytes() {
                return Err(push_callback_error(
                    &mut state,
                    PushCallbackFailure::Invalid(format!(
                        "push update used source {:?} instead of {:?}",
                        String::from_utf8_lossy(update.src_refname_bytes()),
                        TEMPORARY_PUSH_REF
                    )),
                    "push update used an unexpected source ref",
                ));
            }
            // libgit2 defines src as the current (advertised) remote target
            // and dst as the new local target. An old-OID mismatch is remote
            // movement; every other mismatch is a local/protocol error.
            if update.src() != expected_oid {
                return Err(push_callback_error(
                    &mut state,
                    PushCallbackFailure::Moved,
                    format!(
                        "push old OID {} does not match expected {}",
                        repo::oid_to_hex(&update.src()),
                        repo::oid_to_hex(&expected_oid)
                    ),
                ));
            }
            if update.dst() != pushed {
                return Err(push_callback_error(
                    &mut state,
                    PushCallbackFailure::Invalid(format!(
                        "push new OID {} does not match pushed {}",
                        repo::oid_to_hex(&update.dst()),
                        repo::oid_to_hex(&pushed)
                    )),
                    "push update contained an unexpected new OID",
                ));
            }
        }
        state.negotiated = true;
        Ok(())
    });

    let status_state = Arc::clone(&state);
    callbacks.push_update_reference(move |refname, status| {
        let mut state = status_state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if refname != repo::MAIN_REF {
            return Err(push_callback_error(
                &mut state,
                PushCallbackFailure::Invalid(format!(
                    "push status arrived for unexpected ref {refname:?}"
                )),
                "push status arrived for an unexpected ref",
            ));
        }
        if state.ref_status.is_some() {
            return Err(push_callback_error(
                &mut state,
                PushCallbackFailure::Invalid("duplicate per-ref push status".to_string()),
                "duplicate per-ref push status",
            ));
        }
        match status {
            Some(reason) => {
                let reason = reason.to_string();
                state.ref_status = Some(Err(reason.clone()));
                record_push_callback_failure(&mut state, PushCallbackFailure::Rejected(reason));
            }
            None => state.ref_status = Some(Ok(())),
        }
        Ok(())
    });

    let progress_state = Arc::clone(&state);
    callbacks.push_transfer_progress(move |_current, _total, bytes| {
        if bytes > 0 {
            progress_state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .bytes_began = true;
        }
    });

    let mut options = git2::PushOptions::new();
    options.remote_callbacks(callbacks);
    let refspec = format!("{TEMPORARY_PUSH_REF}:{}", repo::MAIN_REF);
    let push_result = connection.remote().push(&[refspec], Some(&mut options));
    let (bytes_began, negotiated, failure, ref_status) = {
        let mut state = state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        (
            state.bytes_began,
            state.negotiated,
            state.failure.take(),
            state.ref_status.take(),
        )
    };

    // Captured movement and rejection are authoritative classifications even
    // when libgit2 also returns the callback's cancelling error.
    if let Some(failure) = failure {
        return Ok(match failure {
            PushCallbackFailure::Moved => PushOutcome::Moved,
            PushCallbackFailure::Rejected(reason) => PushOutcome::Rejected(reason),
            PushCallbackFailure::Invalid(message) => {
                if bytes_began || ref_status.is_some() {
                    PushOutcome::Uncertain
                } else {
                    PushOutcome::PreSend(invalid(message))
                }
            }
        });
    }

    match push_result {
        Ok(()) => Ok(match ref_status {
            // Confirmation requires both the verified negotiation and an
            // explicit successful per-ref status. Ok without that evidence is
            // uncertain, never presumed delivered.
            Some(Ok(())) if negotiated => PushOutcome::Confirmed,
            Some(Ok(())) | None => PushOutcome::Uncertain,
            Some(Err(reason)) => PushOutcome::Rejected(reason),
        }),
        Err(error) => Ok(match ref_status {
            Some(Err(reason)) => PushOutcome::Rejected(reason),
            // A per-ref response also proves that the send boundary was
            // crossed even if no progress callback reported pack bytes.
            Some(Ok(())) => PushOutcome::Uncertain,
            None if bytes_began => PushOutcome::Uncertain,
            None => PushOutcome::PreSend(transport::transport_error(error)),
        }),
    }
}

/// One conditional push of `pushed` to `refs/heads/main` against `expected`
/// (expected absence when `None`), with the fresh journal written first.
/// `init_dataset` selects the initializer's distinct journal (expected
/// old/absence, proposed tip, manifest ID) instead of the ordinary push
/// journal.
fn push_cas(
    ctx: &mut SyncCtx,
    bound_url: &str,
    pushed: ObjectId,
    expected: Option<ObjectId>,
    init_dataset: Option<uuid::Uuid>,
) -> PushOutcome {
    if let Err(e) = write_attempt_journal(ctx, bound_url, pushed, expected, init_dataset) {
        return PushOutcome::PreSend(e);
    }
    let remote = match ctx.remote {
        Some(remote) => remote,
        None => {
            let _ = remove_attempt_journal(ctx, init_dataset);
            return PushOutcome::PreSend(invalid("no remote is bound"));
        }
    };
    let outcome: Result<PushOutcome, StorageError> = match remote {
        Remote::Local(path) => {
            local::push(&*ctx.repo, path, pushed, expected).map(map_local_push_outcome)
        }
        Remote::Ssh(_) | Remote::Https(_) => push_network(ctx, remote, pushed, expected),
    };
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(e) => {
            // Setup/discovery failures, and local errors outside the local
            // API's classified outcomes, are definite pre-send failures.
            let _ = remove_attempt_journal(ctx, init_dataset);
            return PushOutcome::PreSend(e);
        }
    };
    match outcome {
        PushOutcome::Confirmed => {
            if let Err(e) = move_accepted(ctx, pushed) {
                return PushOutcome::PreSend(e);
            }
            let _ = remove_attempt_journal(ctx, init_dataset);
            PushOutcome::Confirmed
        }
        PushOutcome::Moved | PushOutcome::Unsupported(_) => {
            let _ = remove_attempt_journal(ctx, init_dataset);
            outcome
        }
        PushOutcome::Rejected(reason) => {
            // Classify by re-reading the tip on a new connection, not by
            // parsing server text.
            match observe(ctx) {
                Ok(observation) if observation.main == expected => {
                    let _ = remove_attempt_journal(ctx, init_dataset);
                    PushOutcome::Rejected(reason)
                }
                Ok(_) => {
                    let _ = remove_attempt_journal(ctx, init_dataset);
                    PushOutcome::Moved
                }
                Err(e) => {
                    // The refusal was definitive for our update, but the tip
                    // cannot be re-read; keep the journal for reconciliation.
                    let _ = e;
                    PushOutcome::Uncertain
                }
            }
        }
        PushOutcome::PreSend(e) => {
            let _ = remove_attempt_journal(ctx, init_dataset);
            PushOutcome::PreSend(e)
        }
        PushOutcome::Uncertain => PushOutcome::Uncertain,
    }
}

/// Maps a push outcome inside a sync attempt: confirmed delivery, movement
/// (restart), or a failure.
fn settle_push(ctx: &mut SyncCtx, outcome: PushOutcome) -> Result<Attempt, StorageError> {
    match outcome {
        PushOutcome::Confirmed => Ok(Attempt::Synced),
        PushOutcome::Moved => Ok(Attempt::Moved),
        PushOutcome::Rejected(reason) => Ok(Attempt::Failed(StorageError::Rejected(reason))),
        PushOutcome::Unsupported(reason) => Ok(Attempt::Failed(StorageError::Unsupported(reason))),
        PushOutcome::PreSend(e) => Ok(Attempt::Failed(e)),
        PushOutcome::Uncertain => {
            // Reconcile the kept journal now.
            let push_journal = journal::read_push_journal(ctx.repo_dir)?
                .ok_or_else(|| io_message("push journal missing after uncertain push"))?;
            match reconcile_push(ctx, &push_journal)? {
                ReconcileOutcome::Confirmed => Ok(Attempt::Synced),
                ReconcileOutcome::DidNotHold => Ok(Attempt::Moved),
                ReconcileOutcome::BlockedUncertain => Ok(Attempt::Failed(StorageError::Uncertain)),
                ReconcileOutcome::BlockedRewritten => {
                    Ok(Attempt::Failed(StorageError::RemoteRewritten))
                }
            }
        }
    }
}

// ---------- the sync attempt ----------

/// One attempt's outcome.
enum Attempt {
    /// Delivery of every local event is confirmed.
    Synced,
    /// The remote is authoritatively uninitialized and the local dataset has
    /// no established identity: no publication follows.
    NoPublication,
    /// The integrated log has open record conflicts: integration is retained
    /// locally, but the push is gated (resolve-before-push) until they are
    /// resolved. The count is reported so the shell can surface it.
    ConflictBlocked(usize),
    /// The remote moved; restart with a fresh fetch and validation.
    Moved,
    /// A storage failure; partial integration is preserved.
    Failed(StorageError),
}

/// Runs one sync attempt. All stage failures are classified into the attempt
/// outcome; partial integration stays effective.
fn attempt(ctx: &mut SyncCtx, bound_url: &str, integrated: &mut usize) -> Attempt {
    match attempt_inner(ctx, bound_url, integrated) {
        Ok(attempt) => attempt,
        Err(e) => Attempt::Failed(e),
    }
}

fn attempt_inner(
    ctx: &mut SyncCtx,
    bound_url: &str,
    integrated: &mut usize,
) -> Result<Attempt, StorageError> {
    let view = load_log(ctx.repo, ctx.repo_dir)?;
    let observation = observe(ctx)?;
    let accepted = view.accepted_tip;

    // Discovery classification (fetch step 3).
    let remote_tip = match (observation.main, accepted) {
        (None, Some(_)) => {
            block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
            return Ok(Attempt::Failed(StorageError::RemoteRewritten));
        }
        (None, None) if observation.has_other_branches => {
            return Ok(Attempt::Failed(StorageError::Unsupported(
                "remote has no main branch but advertises other branches".to_string(),
            )));
        }
        (None, None) => None,
        (Some(tip), _) => Some(tip),
    };

    let Some(observed_tip) = remote_tip else {
        // Authoritatively empty remote. Ordinary sync NEVER initializes a
        // repository (protocol section 7): an established local dataset must
        // use the explicit initialize_dataset flow, which publishes the
        // manifest alone. A fully pristine cache has nothing to publish.
        // Step 1 of that flow (case 135): the local snapshot must pass the
        // full structural gate before any publication decision.
        validate_local_snapshot(&view)?;
        if view.tip.is_none()
            && view.events.is_empty()
            && view.manifest.is_none()
            && view.local.is_pristine()
        {
            return Ok(Attempt::NoPublication);
        }
        return Ok(Attempt::Failed(StorageError::RemoteUninitialized));
    };

    // Download the objects; the advertisement the download saw must still
    // show the observed tip, otherwise the remote moved.
    let downloaded = download(ctx)?;
    if downloaded.main != Some(observed_tip) {
        return Ok(Attempt::Moved);
    }
    let fetched_tip = observed_tip;
    let fetched = repo::read_snapshot(ctx.repo, &fetched_tip)?;

    // Source structure (protocol section 9 precedence): the raw envelopes
    // were validated by read_snapshot; here each snapshot's own metadata and
    // Group invariant, BEFORE accepted-history, dataset-binding and identity
    // classification (cases 115-117, 135, 139).
    validate::validate_change_consistency(&fetched.events)?;
    validate::validate_snapshot_invariant(&fetched.events)?;
    validate::validate_change_consistency(&view.events)?;
    validate::validate_snapshot_invariant(&view.events)?;

    // Accepted-history check (precedes dataset-mismatch and identity
    // classification).
    if let (Some(accepted_tip), Some(accepted_snapshot)) = (accepted, &view.accepted) {
        if !repo::is_ancestor_of(ctx.repo, &accepted_tip, &fetched_tip)? {
            block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
            return Ok(Attempt::Failed(StorageError::RemoteRewritten));
        }
        if !validate::contains_envelopes(&fetched.events, &accepted_snapshot.events) {
            block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
            return Ok(Attempt::Failed(StorageError::RemoteRewritten));
        }
        if let Some(accepted_manifest) = &accepted_snapshot.manifest {
            match &fetched.manifest {
                Some(fetched_manifest)
                    if fetched_manifest.dataset_id == accepted_manifest.dataset_id => {}
                _ => {
                    block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
                    return Ok(Attempt::Failed(StorageError::RemoteRewritten));
                }
            }
        }
    }

    // A manifest-less main with no accepted tip is an uninitialized remote:
    // ordinary sync never publishes on top of it (protocol section 7); the
    // explicit initializer extends it with the manifest alone. The local
    // snapshot's own metadata and Group invariant were validated above;
    // complete the gate with identity classification over the local log
    // (case 135) before the uninitialized return.
    if accepted.is_none() && fetched.manifest.is_none() {
        validate_local_snapshot(&view)?;
        return Ok(Attempt::Failed(StorageError::RemoteUninitialized));
    }

    // Dataset binding (even when there are no events).
    let mut adopt_manifest: Option<DatasetManifest> = None;
    if let Some(fetched_manifest) = &fetched.manifest {
        match &view.manifest {
            Some(local_manifest) => {
                if local_manifest.dataset_id != fetched_manifest.dataset_id {
                    block_remote(ctx, journal::BLOCKED_DATASET_MISMATCH)?;
                    return Ok(Attempt::Failed(StorageError::DatasetMismatch));
                }
            }
            None => {
                // Adoption is decided after the core gate accepts.
                adopt_manifest = Some(fetched_manifest.clone());
            }
        }
    }

    // Candidate union with the mandated precedence: source metadata, then
    // the union Group invariant (InvalidData), then identity classification
    // (IdConflict) — cases 24, 71, 118, 138.
    let candidate = validate::union_candidate(&view.events, &fetched.events)?;
    let union = candidate.union;
    let added = candidate.added.len();

    // Core gate on the complete candidate before any ref mutation. The fold
    // also carries the domain-derived open-conflict count used to gate the
    // push below.
    let fold = adapter_ops::validate_candidate(&union, ctx.reducer)?;

    // Integrate.
    let fetched_contains_local = validate::contains_envelopes(&fetched.events, &view.events);
    // Already integrated this exact remote tip (e.g. a restart after a failed
    // push): the log holds every fetched event, the accepted tip is the
    // fetched tip, and the log tip descends from it, so no new integration
    // commit is needed — push the current log tip again.
    let already_integrated = match view.tip {
        Some(tip) => {
            view.accepted_tip == Some(fetched_tip)
                && validate::contains_envelopes(&view.events, &fetched.events)
                && repo::is_ancestor_of(ctx.repo, &fetched_tip, &tip)?
        }
        None => false,
    };
    let new_log_tip = if already_integrated {
        view.tip.expect("checked above")
    } else if fetched_contains_local {
        fetched_tip
    } else {
        // Union tree: root files and manifest from the validated fetched
        // tree (or the local manifest when the remote is uninitialized),
        // plus every event of both sides.
        let mut entries = repo::leaf_entries(ctx.repo, &fetched_tip)?;
        entries.retain(|(path, _, _)| path != repo::MANIFEST_FILE.as_bytes());
        let manifest = fetched
            .manifest
            .clone()
            .or_else(|| view.manifest.clone())
            .ok_or_else(|| invalid("union has events but no dataset manifest"))?;
        let manifest_blob = repo::write_blob(ctx.repo, &repo::manifest_bytes(&manifest)?)?;
        entries.push((
            repo::MANIFEST_FILE.as_bytes().to_vec(),
            repo::FileMode::Regular,
            manifest_blob,
        ));
        // Local-only event files, reusing their local blob IDs.
        let local_entries = match &view.tip {
            Some(tip) => repo::leaf_entries(ctx.repo, tip)?,
            None => Vec::new(),
        };
        for envelope in &view.events {
            if fetched.events.iter().any(|f| f.id() == envelope.id()) {
                continue;
            }
            let path = repo::event_path(envelope);
            let blob = local_entries
                .iter()
                .find(|(p, _, _)| p == &path)
                .map(|(_, _, id)| *id)
                .ok_or_else(|| io_message("local event blob missing from the log tip tree"))?;
            entries.retain(|(p, _, _)| p != &path);
            entries.push((path, repo::FileMode::Regular, blob));
        }
        let tree = repo::build_tree(ctx.repo, entries)?;
        let local_tip = view
            .tip
            .ok_or_else(|| io_message("integration commit requires a local log tip"))?;
        let message = format!("sync {}\n", repo::oid_to_hex(&fetched_tip));
        let signature = repo::integration_signature(repo::now_seconds());
        repo::write_commit(
            ctx.repo,
            tree,
            vec![local_tip, fetched_tip],
            &signature,
            message.as_bytes(),
        )?
    };

    if Some(new_log_tip) != view.tip {
        // Journal (with the version transition intent), then the conditional
        // ref moves, then the durable metadata, then journal removal. The
        // version intent is written BEFORE the ref moves and completed
        // BEFORE the journal is removed, so a crash cannot under-count the
        // local revision.
        let bumps_version = added > 0 || adopt_manifest.is_some();
        let entry = IntegrateJournal {
            url: bound_url.to_string(),
            old_tip: view.tip,
            new_tip: new_log_tip,
            fetched_tip,
            version: bumps_version.then_some((view.local.version, view.local.version + 1)),
        };
        journal::write_integrate_journal(ctx.repo_dir, &entry)?;
        match repo::conditional_ref(ctx.repo_dir, repo::LOG_REF, Some(new_log_tip), view.tip)? {
            RefUpdate::Done => {}
            RefUpdate::NotAtExpected => {
                let _ = journal::remove_integrate_journal(ctx.repo_dir);
                return Err(io_message("log ref moved concurrently during integration"));
            }
        }
        move_accepted(ctx, fetched_tip)?;
        if let Some((old_version, new_version)) = entry.version {
            complete_version_transition(ctx, old_version, new_version)?;
        }
        journal::remove_integrate_journal(ctx.repo_dir)?;
        *integrated += added;
    } else if view.accepted_tip != Some(fetched_tip) {
        move_accepted(ctx, fetched_tip)?;
    }

    // Push stage.
    let pushed = new_log_tip;
    let expected = Some(fetched_tip);
    if pushed == fetched_tip {
        // The accepted tip's tree contains every event of the pushed tip:
        // nothing to push; delivery is confirmed.
        return Ok(Attempt::Synced);
    }
    // Resolve-before-push gate: the integrated log keeps the conflicting
    // branch locally (it was validated and integrated above), but nothing is
    // published until every conflict is resolved. Each attempt re-runs this
    // check after a fresh fetch, so conflicts that appear between resolving
    // and pushing abort the push instead of being synced.
    if fold.open_conflicts > 0 {
        return Ok(Attempt::ConflictBlocked(fold.open_conflicts));
    }
    let outcome = push_cas(ctx, bound_url, pushed, expected, None);
    settle_push(ctx, outcome)
}

/// Completes a journaled version transition: the sidecar must carry either
/// the old or the new version — the old is advanced to the new, the new is
/// already done, anything else fails closed. The intent is journaled before
/// the ref moves and completed before the journal is removed, so a crash
/// cannot under-count the local revision.
fn complete_version_transition(
    ctx: &SyncCtx,
    old_version: u64,
    new_version: u64,
) -> Result<(), StorageError> {
    let local = state::load(ctx.repo_dir)?;
    if local.version == new_version {
        return Ok(());
    }
    if local.version != old_version {
        return Err(io_message(
            "journaled version matches neither the old nor the new state; manual inspection required",
        ));
    }
    let mut updated = local.clone();
    updated.version = new_version;
    state::save(ctx.repo_dir, &updated)
}

/// Builds the sync report, recomputing pending event IDs at the end.
fn make_report(
    ctx: &mut SyncCtx,
    integrated: usize,
    pushed: bool,
    failure: Option<StorageError>,
    conflicts: usize,
) -> Result<SyncReport, StorageError> {
    let view = load_log(ctx.repo, ctx.repo_dir)?;
    let pending = pending_ids(&view, true);
    Ok(SyncReport {
        integrated,
        pushed,
        pending,
        failure,
        conflicts,
    })
}

/// Runs one coordinated sync: recovery, then bounded attempts of
/// fetch → core gate → integrate → push. Partial integration is preserved in
/// the report; a moved remote restarts the attempt at most three times.
pub fn run_sync(ctx: &mut SyncCtx) -> Result<SyncReport, StorageError> {
    if ctx.remote.is_none() {
        // Local-only storage: no contact, no progress.
        return Ok(adapter_ops::local_sync_report());
    }
    recovery(ctx, RecoveryMode::Sync)?;
    if let Some(reason) = journal::blocked(ctx.repo_dir)? {
        return Err(journal::blocked_error(&reason));
    }
    let bound_url = journal::bound_url(ctx.repo_dir)?
        .unwrap_or_else(|| ctx.remote.expect("remote present").sanitized());

    let mut integrated = 0usize;
    let mut restarts = 0usize;
    loop {
        match attempt(ctx, &bound_url, &mut integrated) {
            Attempt::Synced => return make_report(ctx, integrated, true, None, 0),
            Attempt::NoPublication => return make_report(ctx, integrated, false, None, 0),
            Attempt::ConflictBlocked(n) => return make_report(ctx, integrated, false, None, n),
            Attempt::Failed(e) => return make_report(ctx, integrated, false, Some(e), 0),
            Attempt::Moved => {
                if restarts >= MAX_RESTARTS {
                    return make_report(ctx, integrated, false, Some(StorageError::RemoteBusy), 0);
                }
                restarts += 1;
            }
        }
    }
}

// ---------- explicit dataset initialization ----------

/// The explicit dataset initializer (see [`crate::GitStorage::initialize_dataset`]).
pub fn initialize_dataset(ctx: &mut SyncCtx) -> Result<(), StorageError> {
    recovery(ctx, RecoveryMode::Local)?;
    if let Some(reason) = journal::blocked(ctx.repo_dir)? {
        return Err(journal::blocked_error(&reason));
    }
    // An unresolved initialize journal means a previous initialization
    // attempt's reply was unknown: it blocks until reconciled (recovery
    // above already tried; a remaining journal means reconciliation failed).
    if journal::read_initialize_journal(ctx.repo_dir)?.is_some() {
        return Err(StorageError::Uncertain);
    }
    let view = load_log(ctx.repo, ctx.repo_dir)?;
    // Protocol section 7 step 1 (case 135): the local snapshot must pass
    // the full structural gate before any publication or manifest commit —
    // the local-only manifest write, the manifest publication, and every
    // adoption path below.
    validate_local_snapshot(&view)?;

    let Some(remote) = ctx.remote else {
        // Local-only storage: write the manifest into the local log.
        if view.manifest.is_some() {
            return Ok(());
        }
        let manifest = DatasetManifest::new();
        ensure_local_manifest(ctx, &view, &manifest)?;
        return Ok(());
    };
    let bound_url = journal::bound_url(ctx.repo_dir)?.unwrap_or_else(|| remote.sanitized());

    let mut restarts = 0usize;
    loop {
        let observation = observe(ctx)?;
        // An existing accepted tip never enters initialization on
        // disappearance or rewrite.
        if view.accepted_tip.is_some() && observation.main.is_none() {
            block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
            return Err(StorageError::RemoteRewritten);
        }
        match observation.main {
            Some(observed_tip) => {
                let downloaded = download(ctx)?;
                if downloaded.main != Some(observed_tip) {
                    if restarts >= MAX_RESTARTS {
                        return Err(StorageError::RemoteBusy);
                    }
                    restarts += 1;
                    continue;
                }
                let snapshot = repo::read_snapshot(ctx.repo, &observed_tip)?;
                match &snapshot.manifest {
                    Some(manifest) => match &view.manifest {
                        Some(local) if local.dataset_id == manifest.dataset_id => {
                            // Already initialized with this identity.
                            ensure_local_manifest(ctx, &view, manifest)?;
                            return Ok(());
                        }
                        Some(_) => {
                            block_remote(ctx, journal::BLOCKED_DATASET_MISMATCH)?;
                            return Err(StorageError::DatasetMismatch);
                        }
                        None => {
                            // Only a fully pristine connection adopts the
                            // winner's manifest through the normal validation
                            // gate, never pinning its own proposed UUID.
                            if !cache_fully_pristine(&view) {
                                return Err(StorageError::DatasetMismatch);
                            }
                            return adopt_via_sync(ctx, &bound_url);
                        }
                    },
                    None => {
                        if !snapshot.events.is_empty() {
                            return Err(invalid(
                                "event-bearing remote tree has no valid dataset manifest",
                            ));
                        }
                        // Root-files-only main: publish the manifest alone on
                        // top of the observed tip, preserving root files. The
                        // candidate UUID is only generated now, at publish
                        // time; a lost race re-observes and adopts.
                        let candidate = view.manifest.clone().unwrap_or_else(DatasetManifest::new);
                        return publish_manifest(
                            ctx,
                            &bound_url,
                            &view,
                            candidate,
                            Some(observed_tip),
                        );
                    }
                }
            }
            None => {
                if observation.has_other_branches {
                    return Err(StorageError::Unsupported(
                        "remote has no main branch but advertises other branches".to_string(),
                    ));
                }
                if view.accepted_tip.is_some() {
                    block_remote(ctx, journal::BLOCKED_REWRITTEN)?;
                    return Err(StorageError::RemoteRewritten);
                }
                // Authoritative empty remote: conditional creation of main.
                let candidate = view.manifest.clone().unwrap_or_else(DatasetManifest::new);
                return publish_manifest(ctx, &bound_url, &view, candidate, None);
            }
        }
    }
}

/// Whether the local cache is fully pristine: no log, no events, no
/// manifest, no accepted tip, and no device-local state. Only a fully
/// pristine cache may adopt a remote dataset identity (review amendment: a
/// definite race loser adopts only if the cache is pristine).
pub(crate) fn cache_fully_pristine(view: &LogView) -> bool {
    view.tip.is_none()
        && view.events.is_empty()
        && view.manifest.is_none()
        && view.accepted_tip.is_none()
        && view.local.is_pristine()
}

/// Adopts a remote dataset identity through the normal sync validation gate
/// (used by a pristine connection that lost the initialization race).
fn adopt_via_sync(ctx: &mut SyncCtx, bound_url: &str) -> Result<(), StorageError> {
    let mut integrated = 0usize;
    for _ in 0..=MAX_RESTARTS {
        match attempt(ctx, bound_url, &mut integrated) {
            Attempt::Synced => return Ok(()),
            Attempt::NoPublication | Attempt::Moved => continue,
            // A pristine cache adopting the remote tip has nothing of its own
            // to push, so the conflict gate never fires here; treat it as a
            // failed adoption rather than publishing.
            Attempt::ConflictBlocked(_) => return Err(StorageError::RemoteBusy),
            Attempt::Failed(e) => return Err(e),
        }
    }
    Err(StorageError::RemoteBusy)
}

/// Adopts the winner of a lost initialization race. Only a fully pristine
/// cache may adopt; anything else fails closed rather than pinning a foreign
/// dataset identity onto local state.
fn adopt_after_lost_race(
    ctx: &mut SyncCtx,
    bound_url: &str,
    view: &LogView,
) -> Result<(), StorageError> {
    if !cache_fully_pristine(view) {
        return Err(StorageError::DatasetMismatch);
    }
    adopt_via_sync(ctx, bound_url)
}

/// Publishes a manifest-only commit to the remote with the push CAS and the
/// initializer's DISTINCT journal (expected old/absence, proposed tip,
/// manifest ID). An unknown reply retains the journal and blocks Group
/// writes until reconciled. On a lost race, a fully pristine cache adopts the
/// winner through the normal validation gate.
fn publish_manifest(
    ctx: &mut SyncCtx,
    bound_url: &str,
    view: &LogView,
    manifest: DatasetManifest,
    expected: Option<ObjectId>,
) -> Result<(), StorageError> {
    // Build the manifest-only commit on top of the expected tip (preserving
    // its allowed root files) or from scratch.
    let base_entries = match &expected {
        Some(tip) => repo::leaf_entries(ctx.repo, tip)?,
        None => Vec::new(),
    };
    let commit = stage_change_commits(ctx.repo, expected, base_entries, Some(&manifest), &[])?;
    let outcome = push_cas(ctx, bound_url, commit, expected, Some(manifest.dataset_id));
    match outcome {
        PushOutcome::Confirmed => adopt_published(ctx, view, &manifest, commit),
        PushOutcome::Moved => {
            // Another initializer won (or the remote moved). A fully pristine
            // cache adopts the winner before any event publication.
            adopt_after_lost_race(ctx, bound_url, view)
        }
        PushOutcome::Uncertain => {
            // The initialize journal was retained; reconcile it with the
            // initializer's own rules (tip or descendant retaining the exact
            // manifest — zero event equality cannot confirm publication).
            let entry = journal::read_initialize_journal(ctx.repo_dir)?.ok_or_else(|| {
                io_message("initialize journal missing after uncertain initialization")
            })?;
            match reconcile_initialize(ctx, &entry)? {
                ReconcileOutcome::Confirmed => adopt_published(ctx, view, &manifest, commit),
                ReconcileOutcome::BlockedRewritten => Err(StorageError::RemoteRewritten),
                ReconcileOutcome::DidNotHold => adopt_after_lost_race(ctx, bound_url, view),
                ReconcileOutcome::BlockedUncertain => Err(StorageError::Uncertain),
            }
        }
        PushOutcome::Rejected(reason) => Err(StorageError::Rejected(reason)),
        PushOutcome::Unsupported(reason) => Err(StorageError::Unsupported(reason)),
        PushOutcome::PreSend(e) => Err(e),
    }
}

/// Records a published manifest locally. A pristine local log adopts the
/// published commit itself as its tip (so later commits descend from the
/// remote main and push fast-forward); a log that already has history gets a
/// metadata commit on top (the next sync joins the histories through the
/// normal integration commit).
fn adopt_published(
    ctx: &mut SyncCtx,
    view: &LogView,
    manifest: &DatasetManifest,
    published: ObjectId,
) -> Result<(), StorageError> {
    if view.tip.is_none() && view.manifest.is_none() {
        save_transaction(ctx, None, Some(published), None, view.local.session.clone())?;
        return Ok(());
    }
    ensure_local_manifest(ctx, view, manifest)
}

/// Ensures the local log carries the given manifest: stages a metadata commit
/// on top of the current log tip when the local tree lacks it. The manifest
/// must match any existing local manifest (checked by the caller).
fn ensure_local_manifest(
    ctx: &mut SyncCtx,
    view: &LogView,
    manifest: &DatasetManifest,
) -> Result<(), StorageError> {
    if let Some(local) = &view.manifest {
        if local.dataset_id != manifest.dataset_id {
            return Err(StorageError::DatasetMismatch);
        }
        return Ok(());
    }
    let base_entries = match &view.tip {
        Some(tip) => repo::leaf_entries(ctx.repo, tip)?,
        None => Vec::new(),
    };
    let commit = stage_change_commits(ctx.repo, view.tip, base_entries, Some(manifest), &[])?;
    save_transaction(
        ctx,
        view.tip,
        Some(commit),
        None,
        view.local.session.clone(),
    )?;
    Ok(())
}

#[cfg(test)]
mod live_network_tests {
    use super::*;

    fn temp_repo_dir() -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "borrowchecker-git2-live-{}-{unique}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    #[ignore = "requires anonymous HTTPS access to github.com"]
    fn https_downloads_exact_refs_without_destination_updates() {
        let dir = temp_repo_dir();
        let mut repository = repo::open_or_init(&dir).unwrap();
        let remote = Remote::Https("https://github.com/git-fixtures/tags.git".to_string());
        let credentials = RemoteCredentials::default();
        let reducer = borrowchecker_storage::testing::dummy_reducer();
        let mut ctx = SyncCtx {
            repo: &mut repository,
            repo_dir: &dir,
            remote: Some(&remote),
            creds: &credentials,
            home: None,
            reducer: &reducer,
        };

        let observed = observe_network(&ctx, &remote).unwrap();
        assert!(observed.main.is_none());
        assert!(observed.has_other_branches);
        let downloaded = download_network(&mut ctx, &remote).unwrap();
        assert_eq!(downloaded.main, observed.main);
        assert_eq!(downloaded.has_other_branches, observed.has_other_branches);

        let format = repo::object_format(ctx.repo);
        let head = repo::parse_oid(format, "f7b877701fbf855b44c0a9e86f3fdce2c298b07f").unwrap();
        assert!(ctx.repo.find_commit(head).is_ok());

        let annotated =
            repo::parse_oid(format, "b742a2a9fa0afcfa9a6fad080980fbc26b007c69").unwrap();
        let tag = ctx.repo.find_tag(annotated).unwrap();
        assert_eq!(tag.target_id(), head);

        let blob_tag = repo::parse_oid(format, "fe6cb94756faa81e5ed9240f9191b833db5f40ae").unwrap();
        let blob_target = ctx.repo.find_tag(blob_tag).unwrap().target_id();
        assert_eq!(
            blob_target,
            repo::parse_oid(format, "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap()
        );
        assert!(ctx.repo.find_blob(blob_target).is_ok());

        let tree_tag = repo::parse_oid(format, "152175bf7e5580299fa1f0ba41ef6474cc043b70").unwrap();
        let tree_target = ctx.repo.find_tag(tree_tag).unwrap().target_id();
        assert!(ctx.repo.find_tree(tree_target).is_ok());

        assert!(
            repo::read_ref(ctx.repo, "refs/heads/master")
                .unwrap()
                .is_none()
        );
        assert!(
            repo::read_ref(ctx.repo, "refs/tags/annotated-tag")
                .unwrap()
                .is_none()
        );
        assert!(!dir.join("FETCH_HEAD").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
