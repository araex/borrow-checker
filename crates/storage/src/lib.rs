//! Storage adapters behind the shared [`Storage`] contract.
//!
//! [`Memory`] keeps device state in process memory and shares a remote through
//! a cloned [`MemoryRemote`] handle. [`Git`] keeps device state in a private
//! local commit (one JSON per event plus a pending manifest, updated
//! atomically) and publishes clean events-only commits to a real bare remote
//! using compare-and-swap on the shared ref. No credentials are used: commits
//! carry an explicit signature and the remote is accessed as a local path.

use bc_api::*;
use fs2::FileExt;
use git2::{FileMode, Oid, Repository, Signature};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Local-only ref holding the device log: `events/<uuid>.json` plus `pending.json`.
const LOCAL_REF: &str = "refs/heads/bc/local";
/// Shared ref on the bare remote: `events/<uuid>.json` only.
const REMOTE_REF: &str = "refs/heads/main";
const MAX_ATTEMPTS: usize = 16;

/// Union-merge `src` into `dst`; a changed payload under an existing ID is rejected.
fn merge(dst: &mut BTreeMap<Id, Event>, src: &BTreeMap<Id, Event>) -> StoreResult<()> {
    for (id, event) in src {
        match dst.get(id) {
            Some(existing) if existing != event => return Err(Error::DuplicateId),
            None => {
                dst.insert(*id, event.clone());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Write rules shared by both adapters: an exact retry is a no-op, a changed
/// payload under an existing ID is rejected, and `previous` must equal the
/// current heads of the expense. Returns `Ok(true)` for an exact retry.
fn check(snapshot: &Snapshot, event: &Event) -> StoreResult<bool> {
    if let Some(existing) = snapshot.events.get(&event.id) {
        return if *existing == *event {
            Ok(true)
        } else {
            Err(Error::DuplicateId)
        };
    }
    let previous: BTreeSet<Id> = event.previous.iter().copied().collect();
    if previous.len() != event.previous.len() || heads(snapshot, event.expense_id) != previous {
        return Err(Error::Stale);
    }
    Ok(false)
}

fn validate_import(snapshot: &Snapshot) -> StoreResult<()> {
    if snapshot.events.iter().any(|(id, e)| *id != e.id)
        || snapshot
            .pending
            .iter()
            .any(|id| !snapshot.events.contains_key(id))
    {
        return Err(Error::Corrupt);
    }
    Ok(())
}

/// Shared in-memory remote. Clones share the same state.
#[derive(Default, Clone)]
pub struct MemoryRemote {
    events: Arc<Mutex<BTreeMap<Id, Event>>>,
}

/// Device-local view over a [`MemoryRemote`].
pub struct Memory {
    remote: MemoryRemote,
    events: BTreeMap<Id, Event>,
    pending: BTreeSet<Id>,
}

impl Memory {
    pub fn new(remote: MemoryRemote) -> Self {
        Self {
            remote,
            events: BTreeMap::new(),
            pending: BTreeSet::new(),
        }
    }
}

impl Storage for Memory {
    fn load(&self) -> StoreResult<Snapshot> {
        Ok(Snapshot {
            events: self.events.clone(),
            pending: self.pending.clone(),
        })
    }
    fn commit(&mut self, event: &Event) -> StoreResult<()> {
        if check(&self.load()?, event)? {
            return Ok(());
        }
        self.events.insert(event.id, event.clone());
        self.pending.insert(event.id);
        Ok(())
    }
    fn sync(&mut self) -> StoreResult<()> {
        let mut remote = self.remote.events.lock().map_err(|_| Error::Storage)?;
        let mut union = self.events.clone();
        merge(&mut union, &remote)?;
        *remote = union.clone();
        self.events = union;
        self.pending.clear();
        Ok(())
    }
    fn import(&mut self, snapshot: &Snapshot) -> StoreResult<()> {
        validate_import(snapshot)?;
        if !self.events.is_empty() {
            return Err(Error::Storage);
        }
        self.events = snapshot.events.clone();
        self.pending = snapshot.pending.clone();
        Ok(())
    }
}

/// Git-backed storage: a local repo per device and one real bare remote.
pub struct Git {
    local: PathBuf,
    remote: PathBuf,
}

impl Git {
    /// Create the bare remote if missing, or use an existing one. Opening an existing local must work offline.
    pub fn open(local: &Path, remote: &Path) -> StoreResult<Self> {
        if !local.exists() {
            if !remote.exists() {
                let bare = Repository::init_bare(remote).map_err(|_| Error::Storage)?;
                bare.set_head(REMOTE_REF).map_err(|_| Error::Storage)?;
            }
            Repository::open_bare(remote).map_err(|_| Error::Storage)?;
            // A bare local clone has no working tree to reconcile. Keep the device
            // ref separate from main so opening it never acknowledges local events.
            let source = remote.canonicalize().map_err(|_| Error::Storage)?;
            git2::build::RepoBuilder::new()
                .bare(true)
                .clone(source.to_str().ok_or(Error::Storage)?, local)
                .map_err(|_| Error::Storage)?;
        } else {
            Repository::open_bare(local).map_err(|_| Error::Storage)?;
        }
        Ok(Self {
            local: local.to_path_buf(),
            remote: remote.to_path_buf(),
        })
    }
}

fn ref_target(repo: &Repository, name: &str) -> StoreResult<Option<Oid>> {
    match repo.find_reference(name) {
        Ok(r) => r.target().map(Some).ok_or(Error::Corrupt),
        Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
        Err(_) => Err(Error::Storage),
    }
}

/// Read a snapshot from a ref: `events/<uuid>.json` files plus optional `pending.json`.
fn load_ref(repo: &Repository, name: &str) -> StoreResult<Snapshot> {
    let Some(head) = ref_target(repo, name)? else {
        return Ok(Snapshot::default());
    };
    let commit = repo.find_commit(head).map_err(|_| Error::Corrupt)?;
    let tree = commit.tree().map_err(|_| Error::Corrupt)?;
    // Refuse unrelated Git histories. Rebuilding the root must never drop files.
    if tree.get_name("events").is_none()
        || tree.len() != if name == LOCAL_REF { 2 } else { 1 }
        || (name == LOCAL_REF && tree.get_name("pending.json").is_none())
    {
        return Err(Error::Corrupt);
    }
    let mut events = BTreeMap::new();
    if let Some(entry) = tree.get_name("events") {
        let dir = repo.find_tree(entry.id()).map_err(|_| Error::Corrupt)?;
        for entry in dir.iter() {
            let blob = repo.find_blob(entry.id()).map_err(|_| Error::Corrupt)?;
            let event: Event =
                serde_json::from_slice(blob.content()).map_err(|_| Error::Corrupt)?;
            if entry.name() != Some(format!("{}.json", event.id).as_str())
                || events.insert(event.id, event).is_some()
            {
                return Err(Error::Corrupt);
            }
        }
    }
    let mut pending = BTreeSet::new();
    if let Some(entry) = tree.get_name("pending.json") {
        let blob = repo.find_blob(entry.id()).map_err(|_| Error::Corrupt)?;
        pending = serde_json::from_slice(blob.content()).map_err(|_| Error::Corrupt)?;
    }
    if pending.iter().any(|id| !events.contains_key(id)) {
        return Err(Error::Corrupt);
    }
    Ok(Snapshot { events, pending })
}

/// The caller has already merged the complete event set. Git reuses identical blobs.
fn build_tree(
    repo: &Repository,
    events: &BTreeMap<Id, Event>,
    pending: Option<&BTreeSet<Id>>,
) -> StoreResult<Oid> {
    let mut dir = repo.treebuilder(None).map_err(|_| Error::Storage)?;
    for (id, event) in events {
        let json = serde_json::to_string_pretty(event).map_err(|_| Error::Storage)?;
        let blob = repo.blob(json.as_bytes()).map_err(|_| Error::Storage)?;
        dir.insert(format!("{id}.json"), blob, FileMode::Blob.into())
            .map_err(|_| Error::Storage)?;
    }
    let events_oid = dir.write().map_err(|_| Error::Storage)?;
    let mut root = repo.treebuilder(None).map_err(|_| Error::Storage)?;
    root.insert("events", events_oid, FileMode::Tree.into())
        .map_err(|_| Error::Storage)?;
    if let Some(pending) = pending {
        let json = serde_json::to_string(pending).map_err(|_| Error::Storage)?;
        let blob = repo.blob(json.as_bytes()).map_err(|_| Error::Storage)?;
        root.insert("pending.json", blob, FileMode::Blob.into())
            .map_err(|_| Error::Storage)?;
    }
    root.write().map_err(|_| Error::Storage)
}

fn new_commit(
    repo: &Repository,
    head: Option<Oid>,
    tree_oid: Oid,
    message: &str,
) -> StoreResult<Oid> {
    let sig = Signature::now("BorrowChecker", "storage@borrow-checker.local")
        .map_err(|_| Error::Storage)?;
    let tree = repo.find_tree(tree_oid).map_err(|_| Error::Storage)?;
    let parents: Vec<git2::Commit> = match head {
        Some(oid) => vec![repo.find_commit(oid).map_err(|_| Error::Storage)?],
        None => Vec::new(),
    };
    let parent_refs: Vec<&git2::Commit> = parents.iter().collect();
    repo.commit(None, &sig, &sig, message, &tree, &parent_refs)
        .map_err(|_| Error::Storage)
}

/// Commit and move `name` forward only if it still points at `head` (compare-and-swap).
fn update_ref(
    repo: &Repository,
    name: &str,
    head: Option<Oid>,
    tree_oid: Oid,
    message: &str,
) -> StoreResult<bool> {
    let oid = new_commit(repo, head, tree_oid, message)?;
    let result = match head {
        None => repo.reference(name, oid, false, message),
        Some(old) => repo.reference_matching(name, oid, true, old, message),
    };
    match result {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.code(),
                git2::ErrorCode::Exists | git2::ErrorCode::Modified | git2::ErrorCode::Locked
            ) =>
        {
            Ok(false)
        }
        Err(_) => Err(Error::Storage),
    }
}

/// The caller holds the exclusive local lock. Never retry a stale snapshot.
fn write_local(
    repo: &Repository,
    events: &BTreeMap<Id, Event>,
    pending: &BTreeSet<Id>,
) -> StoreResult<()> {
    let head = ref_target(repo, LOCAL_REF)?;
    let tree = build_tree(repo, events, Some(pending))?;
    if update_ref(repo, LOCAL_REF, head, tree, "Save local trip")? {
        Ok(())
    } else {
        Err(Error::Stale)
    }
}

/// Publish all `events` missing from the bare remote as one clean events-only
/// commit, retrying on ref races.
fn push_remote(bare: &Repository, events: &BTreeMap<Id, Event>) -> StoreResult<()> {
    for _ in 0..MAX_ATTEMPTS {
        let head = ref_target(bare, REMOTE_REF)?;
        let current = load_ref(bare, REMOTE_REF)?;
        let mut union = current.events.clone();
        merge(&mut union, events)?;
        if union.len() == current.events.len() {
            return Ok(());
        }
        let message = format!("bc sync: {} events", union.len());
        let tree_oid = build_tree(bare, &union, None)?;
        if update_ref(bare, REMOTE_REF, head, tree_oid, &message)? {
            return Ok(());
        }
    }
    Err(Error::Storage)
}

/// Cross-process advisory lock on the local repo, held for every read-modify-write.
struct Lock {
    file: std::fs::File,
}

impl Lock {
    fn acquire(repo: &Repository, exclusive: bool) -> StoreResult<Self> {
        let path = repo.path().join("bc.lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|_| Error::Storage)?;
        // Rust 1.95 File::lock_shared is unsupported on Android. Use fs2 for all locks.
        let result = if exclusive {
            FileExt::lock_exclusive(&file)
        } else {
            FileExt::lock_shared(&file)
        };
        result.map_err(|_| Error::Storage)?;
        Ok(Self { file })
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

impl Storage for Git {
    fn load(&self) -> StoreResult<Snapshot> {
        let repo = Repository::open_bare(&self.local).map_err(|_| Error::Storage)?;
        let _guard = Lock::acquire(&repo, false)?;
        load_ref(&repo, LOCAL_REF)
    }
    fn commit(&mut self, event: &Event) -> StoreResult<()> {
        let repo = Repository::open_bare(&self.local).map_err(|_| Error::Storage)?;
        let _guard = Lock::acquire(&repo, true)?;
        let snapshot = load_ref(&repo, LOCAL_REF)?;
        if check(&snapshot, event)? {
            return Ok(());
        }
        let mut events = snapshot.events.clone();
        events.insert(event.id, event.clone());
        let mut pending = snapshot.pending.clone();
        pending.insert(event.id);
        write_local(&repo, &events, &pending)
    }
    fn sync(&mut self) -> StoreResult<()> {
        let repo = Repository::open_bare(&self.local).map_err(|_| Error::Storage)?;
        let _guard = Lock::acquire(&repo, true)?;
        let bare = Repository::open_bare(&self.remote).map_err(|_| Error::Storage)?;
        let snapshot = load_ref(&repo, LOCAL_REF)?;
        let mut merged = snapshot.events.clone();
        merge(&mut merged, &load_ref(&bare, REMOTE_REF)?.events)?;
        push_remote(&bare, &merged)?;
        let remote = load_ref(&bare, REMOTE_REF)?;
        merge(&mut merged, &remote.events)?;
        let mut pending = snapshot.pending.clone();
        pending.retain(|id| !remote.events.contains_key(id));
        if merged != snapshot.events || pending != snapshot.pending {
            write_local(&repo, &merged, &pending)?;
        }
        Ok(())
    }
    fn import(&mut self, snapshot: &Snapshot) -> StoreResult<()> {
        validate_import(snapshot)?;
        let repo = Repository::open_bare(&self.local).map_err(|_| Error::Storage)?;
        let _guard = Lock::acquire(&repo, true)?;
        if !load_ref(&repo, LOCAL_REF)?.events.is_empty() {
            return Err(Error::Storage);
        }
        if snapshot.events.is_empty() {
            return Ok(());
        }
        write_local(&repo, &snapshot.events, &snapshot.pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn half() -> Share {
        Share::Ratio(Fraction {
            numerator: "1".into(),
            denominator: "2".into(),
        })
    }
    fn expense(id: Id, amount: &str) -> Expense {
        Expense {
            id,
            ledger_id: TRIP,
            description: "Lunch".into(),
            paid_by: ANA,
            amount: amount.into(),
            currency: "CHF".into(),
            datetime: "2026-12-24T12:00:00Z".into(),
            splits: vec![
                Split {
                    entity_id: ANA,
                    share: half(),
                },
                Split {
                    entity_id: BO,
                    share: half(),
                },
            ],
        }
    }
    fn ev(n: u128, kind: Kind, expense_n: u128, previous: Vec<Id>, amount: &str) -> Event {
        Event {
            id: Id::from_u128(n),
            kind,
            at: "2026-12-24T12:00:00Z".into(),
            by: ANA,
            previous,
            expense_id: Id::from_u128(expense_n),
            value: if let Kind::Delete = kind {
                None
            } else {
                Some(expense(Id::from_u128(expense_n), amount))
            },
        }
    }
    fn create() -> Event {
        ev(10, Kind::Create, 9, vec![], "12")
    }

    #[test]
    fn memory_commit_sync_import() {
        let remote = MemoryRemote::default();
        let mut a = Memory::new(remote.clone());
        let mut b = Memory::new(remote);
        let e = create();
        a.commit(&e).ok().unwrap();
        a.commit(&e).ok().unwrap(); // exact retry is a no-op
        let mut forged = e.clone();
        forged.value.as_mut().unwrap().amount = "99".into();
        assert!(matches!(a.commit(&forged), Err(Error::DuplicateId)));
        assert_eq!(a.load().ok().unwrap().events.len(), 1);
        assert_eq!(a.load().ok().unwrap().pending.len(), 1);
        let next = ev(11, Kind::Update, 9, vec![e.id], "15");
        a.commit(&next).ok().unwrap();
        let stale = ev(12, Kind::Update, 9, vec![e.id], "16");
        assert!(matches!(a.commit(&stale), Err(Error::Stale)));
        a.sync().ok().unwrap();
        a.sync().ok().unwrap();
        b.sync().ok().unwrap();
        assert_eq!(a.load().ok().unwrap(), b.load().ok().unwrap());
        assert!(a.load().ok().unwrap().pending.is_empty());
        let mut fresh = Memory::new(MemoryRemote::default());
        fresh.import(&a.load().ok().unwrap()).ok().unwrap();
        assert_eq!(fresh.load().ok().unwrap(), a.load().ok().unwrap());
        assert!(matches!(
            fresh.import(&Snapshot::default()),
            Err(Error::Storage)
        ));
    }

    #[test]
    fn memory_sync_rejects_same_id_different_payload() {
        let remote = MemoryRemote::default();
        let mut a = Memory::new(remote.clone());
        let mut b = Memory::new(remote);
        a.commit(&create()).ok().unwrap();
        a.sync().ok().unwrap();
        let mut forged = create();
        forged.value.as_mut().unwrap().amount = "55".into();
        b.commit(&forged).ok().unwrap();
        assert!(matches!(b.sync(), Err(Error::DuplicateId)));
        assert_eq!(b.load().ok().unwrap().events.len(), 1);
    }

    #[test]
    fn git_commit_reopen_sync_union() {
        let tmp = TempDir::new().ok().unwrap();
        let root = tmp.path();
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        let mut b = Git::open(&root.join("b"), &root.join("remote.git"))
            .ok()
            .unwrap();
        let e = create();
        a.commit(&e).ok().unwrap();
        a.commit(&e).ok().unwrap();
        assert_eq!(a.load().ok().unwrap().pending.len(), 1);
        drop(a);
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        assert_eq!(a.load().ok().unwrap().pending.len(), 1); // durable across restart
        a.sync().ok().unwrap();
        a.sync().ok().unwrap(); // idempotent
        b.sync().ok().unwrap();
        assert_eq!(a.load().ok().unwrap(), b.load().ok().unwrap());
        assert!(a.load().ok().unwrap().pending.is_empty());
        let l = ev(20, Kind::Update, 9, vec![e.id], "15");
        let r = ev(21, Kind::Update, 9, vec![e.id], "18");
        a.commit(&l).ok().unwrap();
        b.commit(&r).ok().unwrap();
        a.sync().ok().unwrap();
        b.sync().ok().unwrap();
        a.sync().ok().unwrap();
        assert_eq!(a.load().ok().unwrap(), b.load().ok().unwrap());
        assert_eq!(a.load().ok().unwrap().events.len(), 3);
        assert!(matches!(
            a.commit(&ev(22, Kind::Update, 9, vec![e.id], "1")),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn git_opens_offline_and_rejects_changed_payload() {
        let tmp = TempDir::new().ok().unwrap();
        let root = tmp.path();
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        a.commit(&create()).ok().unwrap();
        a.sync().ok().unwrap();
        drop(a);
        // Remote path replaced by a non-repo: the existing clone still opens and loads.
        std::fs::remove_dir_all(root.join("remote.git"))
            .ok()
            .unwrap();
        std::fs::write(root.join("remote.git"), b"not a repo")
            .ok()
            .unwrap();
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        assert_eq!(a.load().ok().unwrap().events.len(), 1);
        assert!(matches!(a.sync(), Err(Error::Storage)));
        let mut forged = create();
        forged.value.as_mut().unwrap().amount = "77".into();
        assert!(matches!(a.commit(&forged), Err(Error::DuplicateId)));
    }

    #[test]
    fn git_sync_rejects_same_id_different_payload() {
        let tmp = TempDir::new().ok().unwrap();
        let root = tmp.path();
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        let mut b = Git::open(&root.join("b"), &root.join("remote.git"))
            .ok()
            .unwrap();
        a.commit(&create()).ok().unwrap();
        a.sync().ok().unwrap();
        let mut forged = create();
        forged.value.as_mut().unwrap().amount = "55".into();
        b.commit(&forged).ok().unwrap();
        assert!(matches!(b.sync(), Err(Error::DuplicateId)));
        assert_eq!(b.load().ok().unwrap().events.len(), 1);
    }

    #[test]
    fn git_two_handles_same_local_reload_under_lock() {
        let tmp = TempDir::new().ok().unwrap();
        let root = tmp.path();
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        let mut a2 = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        let e = create();
        a.commit(&e).ok().unwrap();
        a2.commit(&e).ok().unwrap(); // reloads under the lock: idempotent retry
        assert_eq!(a2.load().ok().unwrap().events.len(), 1);
        assert!(matches!(
            a2.commit(&ev(30, Kind::Update, 9, vec![], "1")),
            Err(Error::Stale)
        ));
    }

    #[test]
    fn git_import_into_empty_only_and_no_implicit_publish() {
        let tmp = TempDir::new().ok().unwrap();
        let root = tmp.path();
        let mut a = Git::open(&root.join("a"), &root.join("remote.git"))
            .ok()
            .unwrap();
        a.commit(&create()).ok().unwrap();
        let snapshot = a.load().ok().unwrap();
        let mut archive = Git::open(&root.join("archive"), &root.join("backup.git"))
            .ok()
            .unwrap();
        archive.import(&snapshot).ok().unwrap();
        assert_eq!(archive.load().ok().unwrap(), snapshot);
        assert!(matches!(archive.import(&snapshot), Err(Error::Storage)));
        let bare = Repository::open_bare(root.join("backup.git")).ok().unwrap();
        assert!(bare.find_reference(REMOTE_REF).is_err());
    }

    #[test]
    fn cross_adapter_transfer() {
        let tmp = TempDir::new().ok().unwrap();
        let mut g = Git::open(&tmp.path().join("a"), &tmp.path().join("r.git"))
            .ok()
            .unwrap();
        g.commit(&create()).ok().unwrap();
        let snapshot = g.load().ok().unwrap();
        let mut m = Memory::new(MemoryRemote::default());
        m.import(&snapshot).ok().unwrap();
        assert_eq!(m.load().ok().unwrap(), snapshot);
        let mut g2 = Git::open(&tmp.path().join("b"), &tmp.path().join("r2.git"))
            .ok()
            .unwrap();
        g2.import(&m.load().ok().unwrap()).ok().unwrap();
        assert_eq!(g2.load().ok().unwrap(), snapshot);
    }

    #[test]
    fn failed_ref_write_and_lost_ack_preserve_retry() {
        let tmp = TempDir::new().unwrap();
        let local = tmp.path().join("a");
        let remote = tmp.path().join("shared.git");
        let mut a = Git::open(&local, &remote).unwrap();
        let root = create();
        a.commit(&root).unwrap();
        let before = a.load().unwrap();
        // Simulate a concurrent Git lock. Writing blobs alone cannot publish a change.
        let lock = local.join(format!("{LOCAL_REF}.lock"));
        std::fs::write(&lock, b"locked").unwrap();
        assert!(a
            .commit(&ev(11, Kind::Update, 9, vec![root.id], "15"))
            .is_err());
        assert_eq!(a.load().unwrap(), before);
        assert!(a.sync().is_err());
        assert_eq!(a.load().unwrap(), before);
        let bare = Repository::open_bare(&remote).unwrap();
        let published = ref_target(&bare, REMOTE_REF).unwrap().unwrap();
        assert!(load_ref(&bare, REMOTE_REF).unwrap().pending.is_empty());
        std::fs::remove_file(&lock).unwrap();
        a.sync().unwrap();
        assert_eq!(ref_target(&bare, REMOTE_REF).unwrap(), Some(published));
        assert!(a.load().unwrap().pending.is_empty());
        assert_eq!(a.load().unwrap().events, before.events);
    }
}
