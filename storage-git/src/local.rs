//! In-process loopback transport for `file://` and plain-path remotes.
//!
//! libgit2's local transport may execute `git-upload-pack` and
//! `git-receive-pack`. That would make the Git CLI a runtime dependency and
//! would not work on Android. This module instead copies reachable objects
//! directly between two libgit2 object databases and uses the adapter's
//! conditional ref protocol for pushes.

use std::collections::BTreeSet;
use std::path::Path;

use borrowchecker_storage::StorageError;
use git2::{ObjectType, ReferenceType};

use crate::repo::{self, ObjectId, RefUpdate, Repository};

/// The classified result of one loopback push.
#[derive(Debug)]
pub enum LocalPushOutcome {
    Confirmed,
    Moved,
    Unsupported(String),
    Rejected(String),
    PreSend(StorageError),
    Uncertain,
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}

fn open_remote(path: &Path) -> Result<Repository, StorageError> {
    Repository::open(path).map_err(repo::local_error)
}

/// Returns direct `refs/*` advertisements in deterministic order. Symbolic
/// refs such as HEAD are not branches and are deliberately excluded.
fn ref_snapshot(repo: &Repository) -> Result<Vec<(String, ObjectId)>, StorageError> {
    let references = repo.references().map_err(repo::local_error)?;
    let mut refs = Vec::new();
    for reference in references {
        let reference = reference.map_err(repo::local_error)?;
        if reference.kind() != Some(ReferenceType::Direct) {
            continue;
        }
        let Some(id) = reference.target() else {
            continue;
        };
        if id.is_zero() {
            continue;
        }
        let name = reference.name_bytes();
        if !name.starts_with(b"refs/") {
            continue;
        }
        let name = std::str::from_utf8(name)
            .map_err(|_| invalid("local remote has a non-UTF-8 ref name"))?
            .to_string();
        refs.push((name, id));
    }
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(refs)
}

/// Observes a loopback remote without contacting any external process.
pub fn observe(path: &Path) -> Result<Vec<(String, ObjectId)>, StorageError> {
    ref_snapshot(&open_remote(path)?)
}

fn ensure_same_format(source: &Repository, destination: &Repository) -> Result<(), StorageError> {
    if repo::object_format(source) != repo::object_format(destination) {
        return Err(invalid(format!(
            "local remote object format {} does not match local repository format {}",
            repo::object_format(source),
            repo::object_format(destination)
        )));
    }
    Ok(())
}

/// Copies one object and everything reachable from it. The destination write
/// must reproduce the source OID exactly; otherwise the repositories use
/// incompatible object formats or the source is corrupt.
fn copy_object(
    source: &Repository,
    destination: &Repository,
    id: ObjectId,
    visited: &mut BTreeSet<ObjectId>,
) -> Result<(), StorageError> {
    if !visited.insert(id) {
        return Ok(());
    }

    let (kind, payload) = {
        let odb = source.odb().map_err(repo::local_error)?;
        let object = odb.read(id).map_err(repo::local_error)?;
        (object.kind(), object.data().to_vec())
    };
    let written = destination
        .odb()
        .map_err(repo::local_error)?
        .write(kind, &payload)
        .map_err(repo::local_error)?;
    if written != id {
        return Err(invalid(format!(
            "object {id} was written as {written}; refusing a corrupt or format-mismatched copy"
        )));
    }

    match kind {
        ObjectType::Commit => {
            let commit = source.find_commit(id).map_err(repo::local_error)?;
            let tree = commit.tree_id();
            let parents = (0..commit.parent_count())
                .map(|index| commit.parent_id(index).map_err(repo::local_error))
                .collect::<Result<Vec<_>, _>>()?;
            copy_object(source, destination, tree, visited)?;
            for parent in parents {
                copy_object(source, destination, parent, visited)?;
            }
        }
        ObjectType::Tree => {
            let entries = source
                .find_tree(id)
                .map_err(repo::local_error)?
                .iter()
                .map(|entry| (entry.id(), entry.filemode_raw()))
                .collect::<Vec<_>>();
            for (child, mode) in entries {
                // A gitlink names a commit in another repository, not an
                // object expected in this object database.
                if mode as u32 != 0o160000 {
                    copy_object(source, destination, child, visited)?;
                }
            }
        }
        ObjectType::Tag => {
            let target = source.find_tag(id).map_err(repo::local_error)?.target_id();
            copy_object(source, destination, target, visited)?;
        }
        ObjectType::Blob => {}
        _ => {
            return Err(invalid(format!(
                "local remote object {id} has unsupported type {kind:?}"
            )));
        }
    }
    Ok(())
}

fn copy_reachable(
    source: &Repository,
    destination: &Repository,
    tips: impl IntoIterator<Item = ObjectId>,
) -> Result<(), StorageError> {
    ensure_same_format(source, destination)?;
    let mut visited = BTreeSet::new();
    for tip in tips {
        if !tip.is_zero() {
            copy_object(source, destination, tip, &mut visited)?;
        }
    }
    Ok(())
}

/// Downloads every object reachable from the remote's direct refs and returns
/// a fresh post-copy advertisement so callers can detect a concurrent move.
pub fn download(
    local_repo: &Repository,
    path: &Path,
) -> Result<Vec<(String, ObjectId)>, StorageError> {
    let remote = open_remote(path)?;
    let before = ref_snapshot(&remote)?;
    copy_reachable(&remote, local_repo, before.iter().map(|(_, id)| *id))?;
    ref_snapshot(&remote)
}

fn observation(refs: &[(String, ObjectId)]) -> (Option<ObjectId>, bool) {
    let mut main = None;
    let mut has_other_branches = false;
    for (name, id) in refs {
        if *name == repo::MAIN_REF {
            main = Some(*id);
        } else {
            has_other_branches = true;
        }
    }
    (main, has_other_branches)
}

/// Pushes `pushed` to the loopback remote's main branch with an expected-old
/// check. Object-copy and preflight failures happen before the ref update;
/// any error from the conditional update itself is treated as uncertain
/// because the rename may already have completed.
pub fn push(
    local_repo: &Repository,
    path: &Path,
    pushed: ObjectId,
    expected: Option<ObjectId>,
) -> Result<LocalPushOutcome, StorageError> {
    let remote = open_remote(path)?;
    let refs = ref_snapshot(&remote)?;
    let (main, has_other_branches) = observation(&refs);
    if main.is_none() && has_other_branches {
        return Ok(LocalPushOutcome::Unsupported(
            "remote has no main branch but advertises other branches".to_string(),
        ));
    }
    if main != expected {
        return Ok(LocalPushOutcome::Moved);
    }
    if let Some(expected) = expected
        && !repo::is_ancestor_of(local_repo, &expected, &pushed)?
    {
        return Ok(LocalPushOutcome::Rejected(
            "the pushed tip does not descend from the expected remote tip".to_string(),
        ));
    }

    if let Err(error) = copy_reachable(local_repo, &remote, [pushed]) {
        return Ok(LocalPushOutcome::PreSend(error));
    }

    match repo::conditional_ref(path, repo::MAIN_REF, Some(pushed), expected) {
        Ok(RefUpdate::NotAtExpected) => Ok(LocalPushOutcome::Moved),
        Ok(RefUpdate::Done) => {
            let Ok(refs) = ref_snapshot(&remote) else {
                return Ok(LocalPushOutcome::Uncertain);
            };
            if observation(&refs).0 == Some(pushed) {
                Ok(LocalPushOutcome::Confirmed)
            } else {
                Ok(LocalPushOutcome::Uncertain)
            }
        }
        Err(_) => Ok(LocalPushOutcome::Uncertain),
    }
}
