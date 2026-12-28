//! Sync orchestration: recovery, the fetch → core gate → integrate → push
//! attempt loop with bounded restarts, the same-connection expected-old push
//! (the library's `client::push` rediscovers and takes the old value from its
//! own advertisement, so the update is built here on the connection whose
//! advertisement was compared with the expected tip), push reconciliation,
//! and the explicit dataset initializer.

use std::path::Path;

use borrowchecker_storage::adapter_ops;
use borrowchecker_storage::validate;
use borrowchecker_storage::{DatasetManifest, Reducer, StorageError, SyncReport};
use puregit::client;
use puregit::error::Error as GitError;
use puregit::object::ObjectType;
use puregit::odb::ObjectDatabase as _;
use puregit::pack::PackWriter;
use puregit::protocol::pktline;
use puregit::protocol::{PushRequest, RefAdvertisement, RefUpdateCommand, ReportStatus};
use puregit::transport::{Service, Transport};
use puregit::{ObjectId, Repository};

use crate::creds::RemoteCredentials;
use crate::journal::{self, InitializeJournal, IntegrateJournal, PushJournal, SaveJournal};
use crate::repo::{self, RefUpdate};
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

/// Classifies an advertisement. Zero IDs and the empty-repository
/// `capabilities^{}` dummy are not branches. A successfully parsed
/// advertisement is authoritative evidence; a parse failure never reaches
/// here (it is mapped to `InvalidData` by the caller).
fn classify_advertisement(advert: &RefAdvertisement) -> Observation {
    let mut main = None;
    let mut has_other_branches = false;
    for r in &advert.refs {
        if r.id.is_zero() || r.name == "capabilities^{}" {
            continue;
        }
        if r.name == repo::MAIN_REF {
            main = Some(r.id);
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
    let algo = ctx.repo.algo();
    transport::with_transport(remote, ctx.creds, ctx.home, algo, |t| {
        // Retry the advertisement probe on the SAME connection: some servers
        // (observed: GitHub) answer the first smart-HTTP request on a fresh
        // connection with a transient failure and the immediate retry with
        // success, while a new connection is challenged again. Discovery is
        // read-only, so retrying is always safe. Auth and host-key refusals
        // are deterministic and classified by `map_discovery` at once, so
        // they are never retried; only Network and ambiguous-discovery
        // InvalidData are.
        const ATTEMPTS: usize = 5;
        let mut last: Option<StorageError> = None;
        for attempt in 0..ATTEMPTS {
            match t.discover(Service::UploadPack) {
                Ok(advert) => return Ok(classify_advertisement(&advert)),
                Err(e) => {
                    let mapped = transport::map_discovery(e);
                    let retryable = match &mapped {
                        StorageError::Network(_) => true,
                        StorageError::InvalidData(msg) => {
                            msg.starts_with("ambiguous remote discovery")
                        }
                        _ => false,
                    };
                    if !retryable || attempt + 1 == ATTEMPTS {
                        return Err(mapped);
                    }
                    last = Some(mapped);
                    std::thread::sleep(std::time::Duration::from_millis(
                        100 * (attempt as u64 + 1),
                    ));
                }
            }
        }
        Err(last.expect("at least one attempt ran"))
    })
}

/// Downloads the objects of the remote's advertised tips into the local
/// repository and returns the branch observation the download actually saw.
fn download(ctx: &mut SyncCtx) -> Result<Observation, StorageError> {
    let remote = ctx.remote.ok_or_else(|| invalid("no remote is bound"))?;
    let algo = ctx.repo.algo();
    let repo = &mut *ctx.repo;
    transport::with_transport(remote, ctx.creds, ctx.home, algo, |t| {
        let outcome = client::fetch(repo, t).map_err(repo::transport_error)?;
        let advert = RefAdvertisement {
            refs: outcome.refs,
            capabilities: puregit::protocol::Capabilities::new(),
            object_format: algo,
        };
        Ok(classify_advertisement(&advert))
    })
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
    let algo = ctx.repo.algo();
    let parse = |hex: &Option<String>, what: &str| -> Result<Option<ObjectId>, StorageError> {
        match hex {
            None => Ok(None),
            Some(hex) => ObjectId::from_hex(algo, hex).map(Some).map_err(|_| {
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
        old_tip: old_tip.map(|id| id.to_hex()),
        new_tip: new_tip.map(|id| id.to_hex()),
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
        let new_is_commit = ctx
            .repo
            .objects()
            .read_typed(&entry.new_tip, ObjectType::Commit)
            .is_ok();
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

/// Why a sent update failed, split at the send boundary.
enum SendUpdateError {
    BeforeSend(GitError),
    AfterSend(GitError),
}

/// Parses exactly the report-status-v1 evidence needed for one requested
/// update, rejecting missing, duplicate, contradictory or unknown evidence.
fn parse_report_status_v1(
    packets: &[pktline::Packet],
    destination: &str,
) -> Result<ReportStatus, GitError> {
    use puregit::protocol::RefStatus;

    if !matches!(packets.last(), Some(pktline::Packet::Flush)) {
        return Err(GitError::Protocol(
            "report-status: missing final flush".into(),
        ));
    }
    let mut unpack: Option<Result<(), String>> = None;
    let mut ref_result: Option<Result<(), String>> = None;
    for packet in &packets[..packets.len() - 1] {
        let pktline::Packet::Data(data) = packet else {
            return Err(GitError::Protocol(
                "report-status: unexpected control packet".into(),
            ));
        };
        let line = data.strip_suffix(b"\n").unwrap_or(data);
        let text = std::str::from_utf8(line)
            .map_err(|_| GitError::Protocol("report-status: non-utf8".into()))?;
        if text.bytes().any(|b| b == b'\n' || b == b'\r') {
            return Err(GitError::Protocol(
                "report-status: multiple lines in one packet".into(),
            ));
        }
        if let Some(rest) = text.strip_prefix("unpack ") {
            if unpack.is_some() {
                return Err(GitError::Protocol(
                    "report-status: duplicate unpack status".into(),
                ));
            }
            if ref_result.is_some() {
                return Err(GitError::Protocol(
                    "report-status: unpack status after ref status".into(),
                ));
            }
            if rest.is_empty() {
                return Err(GitError::Protocol(
                    "report-status: empty unpack status".into(),
                ));
            }
            unpack = Some(if rest == "ok" {
                Ok(())
            } else {
                Err(rest.to_string())
            });
        } else if let Some(name) = text.strip_prefix("ok ") {
            if name != destination {
                return Err(GitError::Protocol(format!(
                    "report-status: unexpected ref status for {name:?}"
                )));
            }
            if ref_result.is_some() {
                return Err(GitError::Protocol(
                    "report-status: duplicate or contradictory ref status".into(),
                ));
            }
            ref_result = Some(Ok(()));
        } else if let Some(rest) = text.strip_prefix("ng ") {
            let (name, reason) = rest
                .split_once(' ')
                .ok_or_else(|| GitError::Protocol("report-status: malformed ng status".into()))?;
            if name != destination {
                return Err(GitError::Protocol(format!(
                    "report-status: unexpected ref status for {name:?}"
                )));
            }
            if reason.is_empty() {
                return Err(GitError::Protocol("report-status: empty ng reason".into()));
            }
            if ref_result.is_some() {
                return Err(GitError::Protocol(
                    "report-status: duplicate or contradictory ref status".into(),
                ));
            }
            ref_result = Some(Err(reason.to_string()));
        } else {
            return Err(GitError::Protocol(format!(
                "report-status: unknown status line {text:?}"
            )));
        }
    }
    let unpack =
        unpack.ok_or_else(|| GitError::Protocol("report-status: missing unpack status".into()))?;
    let ref_result = ref_result.ok_or_else(|| {
        GitError::Protocol(format!("report-status: missing status for {destination:?}"))
    })?;
    if unpack.is_err() && ref_result.is_ok() {
        return Err(GitError::Protocol(
            "report-status: failed unpack contradicts ok ref status".into(),
        ));
    }
    Ok(ReportStatus {
        unpack,
        refs: vec![RefStatus::new(destination.into(), ref_result)],
    })
}

/// Sends one update on the connection whose advertisement was already read
/// and compared with the expected tip. The old value is the advertised tip
/// from that same advertisement.
fn send_update(
    repo: &Repository,
    transport: &mut dyn Transport,
    advert: &RefAdvertisement,
    new: ObjectId,
    destination: &str,
) -> Result<ReportStatus, SendUpdateError> {
    let old = advert
        .refs
        .iter()
        .find(|r| r.name == destination)
        .map(|r| r.id)
        .unwrap_or_else(|| ObjectId::zero(repo.algo()));
    if !advert.capabilities.has("report-status") {
        return Err(SendUpdateError::BeforeSend(GitError::Protocol(
            "server did not advertise report-status".into(),
        )));
    }
    let bytes = (|| -> Result<Vec<u8>, GitError> {
        let remote_haves: Vec<ObjectId> = advert
            .refs
            .iter()
            .filter(|r| !r.id.is_zero())
            .map(|r| r.id)
            .collect();
        let to_send = puregit::walk::objects_to_send(repo.objects(), &[new], &remote_haves)?;
        let mut writer = PackWriter::new(repo.algo());
        for id in &to_send {
            let (ty, payload) = repo.objects().read(id)?;
            writer.add(ty, &payload);
        }
        let pack = writer.finish()?;
        let mut request = PushRequest {
            commands: vec![RefUpdateCommand {
                old,
                new,
                name: destination.into(),
            }],
            ..Default::default()
        };
        request.capabilities = advert
            .capabilities
            .negotiate_flags(&["report-status", "ofs-delta"]);
        request
            .capabilities
            .add_value("object-format", repo.algo().name());
        let mut bytes = request.encode()?;
        bytes.extend_from_slice(&pack.pack);
        Ok(bytes)
    })()
    .map_err(SendUpdateError::BeforeSend)?;

    let response = transport
        .exchange(Service::ReceivePack, &bytes)
        .map_err(SendUpdateError::AfterSend)?;
    let packets = pktline::decode_all_bounded(&response, pktline::MAX_PACKETS)
        .map_err(SendUpdateError::AfterSend)?;
    parse_report_status_v1(&packets, destination).map_err(SendUpdateError::AfterSend)
}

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
    let algo = ctx.repo.algo();
    let repo = &*ctx.repo;
    let outcome = transport::with_transport(remote, ctx.creds, ctx.home, algo, |t| {
        // Authoritative push advertisement on this connection.
        let advert = t
            .discover(Service::ReceivePack)
            .map_err(transport::map_discovery)?;
        let observation = classify_advertisement(&advert);
        // Branch eligibility: no main but other branches is Unsupported,
        // before anything is sent.
        if observation.main.is_none() && observation.has_other_branches {
            return Ok(PushOutcome::Unsupported(
                "remote has no main branch but advertises other branches".to_string(),
            ));
        }
        // The advertised tip must be exactly the expected one.
        if observation.main != expected {
            return Ok(PushOutcome::Moved);
        }
        // The pushed tip must descend from the expected tip.
        if let Some(expected) = expected
            && !repo::is_ancestor_of(repo, &expected, &pushed)?
        {
            return Ok(PushOutcome::Rejected(
                "the pushed tip does not descend from the expected remote tip".to_string(),
            ));
        }
        match send_update(repo, t, &advert, pushed, repo::MAIN_REF) {
            Ok(status) => {
                let ref_result = match status.refs.as_slice() {
                    [r] if r.name == repo::MAIN_REF => r.result.clone(),
                    _ => {
                        return Ok(PushOutcome::Uncertain);
                    }
                };
                Ok(match (status.unpack, ref_result) {
                    (Ok(()), Ok(())) => PushOutcome::Confirmed,
                    (Err(message), Ok(())) => {
                        let _ = message;
                        PushOutcome::Uncertain
                    }
                    (_, Err(message)) => PushOutcome::Rejected(message),
                })
            }
            Err(SendUpdateError::BeforeSend(e)) => {
                Ok(PushOutcome::PreSend(repo::transport_error(e)))
            }
            Err(SendUpdateError::AfterSend(e)) => {
                // The update bytes were sent; the outcome is unknown. The
                // reason is preserved for diagnostics; reconciliation settles
                // delivery by observation.
                let _reason = e.to_string();
                Ok(PushOutcome::Uncertain)
            }
        }
    });
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(e) => {
            // Setup or discovery failure: definite pre-send (no update bytes
            // were sent), so the fresh journal is removed.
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
            puregit::object::FileMode::Regular,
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
            entries.push((path, puregit::object::FileMode::Regular, blob));
        }
        let tree = repo::build_tree(ctx.repo, entries)?;
        let local_tip = view
            .tip
            .ok_or_else(|| io_message("integration commit requires a local log tip"))?;
        let message = format!("sync {}\n", fetched_tip.to_hex());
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
