//! Pull/push against the remote. Pull fetches, updates the remote-tracking ref,
//! then fast-forwards or creates a union merge commit (the `changes/` filenames
//! are unique change IDs, so the union tree never conflicts). Push refuses
//! non-fast-forward updates with `PushRejected` — the caller pulls and retries.

use borrowchecker_storage::{PullResult, PushResult, StorageError};
use puregit::client;
use puregit::error::Result as GitResult;
use puregit::object::{Commit, FileMode, ObjectType, Signature};
use puregit::transport::Service;
use puregit::refs::Reference;
use puregit::tree_builder::write_tree_from_entries;
use puregit::odb::ObjectDatabase as _;
use puregit::walk::{flatten_tree, is_ancestor};
use puregit::Repository;

use crate::creds::RemoteCredentials;
use crate::repo::{branch_ref, head, rebuild_document, tracking_ref};
use crate::transport::{with_transport, Remote};

/// Pull remote changes into `branch`. Returns whether the remote had anything
/// new. After a pull the local branch contains the union of both sides' change
/// files.
pub fn pull(
    repo: &mut Repository,
    branch: &str,
    remote: &Remote,
    creds: &RemoteCredentials,
    author: &Signature,
) -> std::result::Result<PullResult, StorageError> {
    let algo = repo.algo();
    let remote_ref = branch_ref(branch);
    let track = tracking_ref(branch);
    let old_tracking = repo.refs().resolve(&track).ok();

    let outcome = with_transport(remote, creds, algo, |t| client::fetch(repo, t))
        .map_err(crate::repo::network_error)?;
    let Some(remote_tip) = outcome
        .refs
        .iter()
        .find(|r| r.name == remote_ref)
        .map(|r| r.id)
    else {
        // Remote has no such branch yet (fresh remote): nothing to pull.
        return Ok(PullResult {
            remote_changed: false,
        });
    };
    repo.refs()
        .update(&track, &Reference::Direct(remote_tip))
        .map_err(crate::repo::network_error)?;
    let remote_changed = old_tracking != Some(remote_tip);
    if !remote_changed {
        return Ok(PullResult { remote_changed });
    }

    let head_id = head(repo, branch);
    match head_id {
        // Fresh local branch: adopt the remote tip.
        None => {
            repo.refs()
                .update(&remote_ref, &Reference::Direct(remote_tip))
                .map_err(crate::repo::network_error)?;
        }
        Some(h) if h == remote_tip => {}
        // Local is strictly behind: fast-forward.
        Some(h) if is_ancestor(repo.objects(), &h, &remote_tip).map_err(crate::repo::network_error)? => {
            repo.refs()
                .update(&remote_ref, &Reference::Direct(remote_tip))
                .map_err(crate::repo::network_error)?;
        }
        // Diverged: union merge commit. Both sides only ever add uniquely-named
        // files, so the union tree is conflict-free by construction.
        Some(h) => {
            let mut entries: Vec<(Vec<u8>, FileMode, puregit::ObjectId)> = Vec::new();
            for tip in [h, remote_tip] {
                let payload = repo.objects().read(&tip).map_err(crate::repo::network_error)?.1;
                let commit = Commit::parse(repo.algo(), &payload).map_err(crate::repo::network_error)?;
                for (path, (mode, id)) in
                    flatten_tree(repo.objects(), &commit.tree).map_err(crate::repo::network_error)?
                {
                    entries.push((path, mode, id));
                }
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            entries.dedup_by(|a, b| a.0 == b.0);
            let tree = write_tree_from_entries(repo.objects(), entries)
                .map_err(crate::repo::network_error)?;
            let merge = Commit {
                tree,
                parents: vec![h, remote_tip],
                author: author.clone(),
                committer: author.clone(),
                extra_headers: Vec::new(),
                message: format!("merge remote {branch}\n").into_bytes(),
            };
            let merge_id = repo
                .write_object(ObjectType::Commit, &merge.serialize())
                .map_err(crate::repo::network_error)?;
            repo.refs()
                .update(&remote_ref, &Reference::Direct(merge_id))
                .map_err(crate::repo::network_error)?;
        }
    }
    Ok(PullResult { remote_changed })
}

/// Push `branch` to the remote. Non-fast-forward (remote moved since our last
/// pull) is reported as `StorageError::PushRejected`.
pub fn push(
    repo: &mut Repository,
    branch: &str,
    remote: &Remote,
    creds: &RemoteCredentials,
) -> std::result::Result<PushResult, StorageError> {
    let algo = repo.algo();
    let local_ref = branch_ref(branch);
    let Some(local_tip) = head(repo, branch) else {
        return Ok(PushResult { pushed: false });
    };

    // Pre-check fast-forward against the remote advertisement so a rejection
    // is a typed error rather than a failed report-status.
    let remote_tip = with_transport(remote, creds, algo, |t| {
        t.discover(Service::ReceivePack)
            .map(|advert| advert.refs.iter().find(|r| r.name == local_ref).map(|r| r.id))
    })
    .map_err(crate::repo::network_error)?;
    if let Some(remote_id) = remote_tip {
        if remote_id == local_tip {
            // Already up to date: nothing to push.
            return Ok(PushResult { pushed: false });
        }
        if !is_ancestor(repo.objects(), &remote_id, &local_tip).map_err(crate::repo::network_error)? {
            return Err(StorageError::PushRejected);
        }
    }

    let status = with_transport(remote, creds, algo, |t| {
        client::push(repo, t, &local_ref, &local_ref)
    })
    .map_err(crate::repo::network_error)?;
    if let Some(bad) = status.refs.iter().find(|r| r.result.is_err()) {
        let reason = bad.result.as_ref().unwrap_err();
        if reason.contains("non-fast-forward") || reason.contains("fetch first") || reason.contains("stale") {
            return Err(StorageError::PushRejected);
        }
        return Err(StorageError::Network(format!("push of {} failed: {reason}", bad.name)));
    }
    repo.refs()
        .update(&tracking_ref(branch), &Reference::Direct(local_tip))
        .map_err(crate::repo::network_error)?;
    Ok(PushResult { pushed: true })
}

/// Rebuild the document after a pull (helper for the adapter).
#[allow(dead_code)]
pub fn current_document(repo: &Repository, branch: &str) -> std::result::Result<borrowchecker_storage::Document, StorageError> {
    crate::repo::rebuild_document(repo, head(repo, branch)).map_err(crate::repo::network_error)
}
