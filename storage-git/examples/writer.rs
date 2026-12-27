//! Local writer example: generates a fresh two-Group dataset through the
//! production `Storage` API (canonical `events/<type>/<id>.json` layout plus
//! the root `borrowchecker.json` manifest in a bare puregit repository), then
//! independently rereads it through a fresh adapter and through the git CLI
//! plumbing, verifying exact canonical bytes and IDs.
//!
//! Run: `cargo run -p borrowchecker-storage-git --example writer -- <output-dir>`
//!
//! This writes only to the local directory given on the command line. It
//! performs no remote publication.

use std::path::{Path, PathBuf};

use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Storage};
use borrowchecker_storage_git::{GitConfig, GitStorage, open};
use uuid::Uuid;

fn main() {
    let out = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("borrowchecker-writer-example"));
    let repo_dir = out.join("dataset.git");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).expect("create output dir");

    // ---- Write: two Groups through the production Storage API ----
    let writer = open_writer(&repo_dir);
    let creator_ana = Uuid::new_v4();
    let creator_bo = Uuid::new_v4();
    let group_trip = Uuid::new_v4();
    let group_flat = Uuid::new_v4();

    // Group 1: creation (group.created + creator member.added as one atomic
    // change), then an expense.
    let create_trip = testing::create_group_change(Uuid::new_v4(), group_trip, creator_ana, 0);
    let v1 = writer
        .commit(&create_trip)
        .expect("commit group 1 creation");
    let mut expense = testing::entry(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_trip,
        "expense.created",
    );
    expense.payload = serde_json::json!({
        "amount": "12.5",
        "currency": "CHF",
        "description": "Dinner",
        "expense_id": Uuid::new_v4().to_string(),
        "paid_by": creator_ana.to_string(),
    });
    expense.at = "2026-12-27T10:15:30Z".to_string();
    let expense_change = testing::change(expense.change_id, v1, vec![expense]);
    let v2 = writer.commit(&expense_change).expect("commit expense");

    // Group 2: creation, then a member addition.
    let create_flat = testing::create_group_change(Uuid::new_v4(), group_flat, creator_bo, v2);
    let v3 = writer
        .commit(&create_flat)
        .expect("commit group 2 creation");
    let mut member = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group_flat, "member.added");
    member.payload = serde_json::json!({
        "display_name": "Charlie",
        "member_id": Uuid::new_v4().to_string(),
    });
    member.at = "2026-12-27T10:15:31Z".to_string();
    let member_change = testing::change(member.change_id, v3, vec![member]);
    let v4 = writer.commit(&member_change).expect("commit member");

    let written = writer.load().unwrap().expect("written state");
    println!(
        "wrote dataset {}",
        written.manifest.as_ref().unwrap().dataset_id
    );
    println!("version {v4}, events {}", written.state["events"]);
    let expected_events = create_trip.events.len()
        + expense_change.events.len()
        + create_flat.events.len()
        + member_change.events.len();
    assert_eq!(written.state["events"], expected_events as u64);
    let written_bytes = canonical_set(&writer);
    drop(writer);

    // ---- Independent reread 1: a fresh adapter over the same repository ----
    let reader = open_writer(&repo_dir);
    let reread = reader.load().unwrap().expect("reread state");
    assert_eq!(
        reread.manifest, written.manifest,
        "manifest identity stable"
    );
    assert_eq!(reread.state["events"], expected_events as u64);
    assert_eq!(
        reader
            .read_history(HistoryScope::Group(group_trip))
            .unwrap()
            .len(),
        create_trip.events.len() + expense_change.events.len()
    );
    assert_eq!(
        reader
            .read_history(HistoryScope::Group(group_flat))
            .unwrap()
            .len(),
        create_flat.events.len() + member_change.events.len()
    );
    assert_eq!(
        canonical_set(&reader),
        written_bytes,
        "exact canonical bytes"
    );
    // Idempotent retry through the fresh adapter.
    assert_eq!(reader.commit(&create_trip).unwrap(), v4, "retry is a no-op");
    println!("reread through fresh adapter: OK ({expected_events} events, exact bytes)");

    // ---- Independent reread 2: git CLI plumbing ----
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(&repo_dir)
            .args(args)
            .output()
            .expect("git binary");
        assert!(
            out.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let ls = git(&["ls-tree", "-r", "--name-only", "refs/borrow-checker/log"]);
    assert!(ls.contains("borrowchecker.json"));
    for entry in writer_history(&reader) {
        let path = format!("events/{}/{}.json", entry.event_type(), entry.id());
        assert!(ls.contains(&path), "missing {path}");
        let blob = git(&["show", &format!("refs/borrow-checker/log:{path}")]);
        assert_eq!(
            blob.as_bytes(),
            entry.canonical_bytes(),
            "exact bytes via git"
        );
    }
    git(&["fsck", "--strict"]);
    println!("reread through git CLI: OK (fsck clean, exact canonical bytes)");
    println!("dataset written to {}", repo_dir.display());
}

fn open_writer(repo_dir: &Path) -> GitStorage {
    open(
        GitConfig {
            repo_dir: repo_dir.to_path_buf(),
            remote_url: None,
            credentials: Default::default(),
            home_dir: None,
        },
        testing::dummy_reducer(),
    )
    .expect("open writer")
}

fn canonical_set(storage: &GitStorage) -> std::collections::BTreeSet<Vec<u8>> {
    storage
        .read_history(HistoryScope::All)
        .unwrap()
        .iter()
        .map(|e| e.canonical_bytes().to_vec())
        .collect()
}

fn writer_history(storage: &GitStorage) -> Vec<borrowchecker_storage::Envelope> {
    storage.read_history(HistoryScope::All).unwrap()
}
