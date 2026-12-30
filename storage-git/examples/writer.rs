//! Local writer example: generates a fresh two-Group dataset through the
//! production `Storage` API (canonical `events/<type>/<id>.json` layout plus
//! the root `borrowchecker.json` manifest in a bare git2/libgit2 repository), then
//! independently rereads it through a fresh adapter and through the git CLI
//! plumbing, verifying exact canonical bytes and IDs.
//!
//! The dataset is written with the SAME reducer the app uses (full-candidate
//! core validation on load), so everything this example writes loads back
//! through the application path — the published test data must satisfy this.
//!
//! Run: `cargo run -p borrowchecker-storage-git --example writer -- <output-dir>`
//!
//! This writes only to the local directory given on the command line. It
//! performs no remote publication.

use std::path::{Path, PathBuf};

use borrowchecker_core::domain::{DomainEvent, Expense, Ratio, Split, SplitKind, SplitMode};
use borrowchecker_core::wire::payload_to_wire;
use borrowchecker_storage::testing;
use borrowchecker_storage::{HistoryScope, Reducer, Storage};
use borrowchecker_storage_git::{GitConfig, GitStorage, open};
use uuid::Uuid;

/// The application reducer: project each storage envelope through the core
/// wire codec and run the full-candidate validation, exactly like the shell.
fn app_reducer() -> Reducer {
    std::sync::Arc::new(|state, envelopes| {
        let entries: Vec<serde_json::Value> = envelopes
            .iter()
            .map(|e| serde_json::from_slice(e.canonical_bytes()).expect("canonical bytes are JSON"))
            .collect();
        borrowchecker_core::replay::reducer_json(state, &entries).map(|(state, open_conflicts)| {
            borrowchecker_storage::Fold {
                state,
                open_conflicts,
            }
        })
    })
}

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
    // change), then an expense. The expense payload is built through the core
    // wire codec and the change carries the group's causal basis, so the
    // dataset passes the app's full-candidate validation on load.
    let create_trip = testing::create_group_change(Uuid::new_v4(), group_trip, creator_ana, 0);
    let v1 = writer
        .commit(&create_trip)
        .expect("commit group 1 creation");
    let expense_record = Expense {
        id: Uuid::new_v4(),
        group_id: group_trip,
        description: "Dinner".into(),
        paid_by: creator_ana,
        currency: "CHF".into(),
        datetime: chrono::DateTime::parse_from_rfc3339("2026-12-27T10:15:30Z")
            .expect("timestamp")
            .to_utc(),
        money: borrowchecker_core::domain::MoneySplit {
            amount: "12.5".parse().expect("decimal"),
            splits: vec![Split {
                member_id: creator_ana,
                kind: SplitKind::Ratio(Ratio::equal_share(1).expect("ratio")),
            }],
            split_mode: SplitMode::Equal,
            exchange_rate: None,
            converted_amount: None,
            converted_currency: None,
        },
    };
    let mut expense = testing::entry(
        Uuid::new_v4(),
        Uuid::new_v4(),
        group_trip,
        "expense.created",
    );
    expense.payload = payload_to_wire(&DomainEvent::ExpenseCreated {
        expense: expense_record.clone(),
    });
    expense.at = "2026-12-27T10:15:30Z".to_string();
    expense.by = creator_ana.to_string();
    // A change to an existing group must cite the group's current head.
    expense.basis = vec![create_trip.change_id];
    let expense_change = testing::change(expense.change_id, v1, vec![expense]);
    let v2 = writer.commit(&expense_change).expect("commit expense");

    // Group 2: creation, then a member addition.
    let create_flat = testing::create_group_change(Uuid::new_v4(), group_flat, creator_bo, v2);
    let v3 = writer
        .commit(&create_flat)
        .expect("commit group 2 creation");
    let member_id = Uuid::new_v4();
    let mut member = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group_flat, "member.added");
    member.payload = payload_to_wire(&DomainEvent::MemberAdded {
        member_id,
        display_name: "Charlie".into(),
    });
    member.at = "2026-12-27T10:15:31Z".to_string();
    member.by = creator_bo.to_string();
    member.basis = vec![create_flat.change_id];
    let member_change = testing::change(member.change_id, v3, vec![member]);
    let v4 = writer.commit(&member_change).expect("commit member");

    let expected_events = create_trip.events.len()
        + expense_change.events.len()
        + create_flat.events.len()
        + member_change.events.len();
    // Load runs the app reducer over the whole candidate: this is the load
    // path a device takes after syncing this dataset from a remote.
    let written = writer
        .load()
        .expect("load with the app reducer")
        .expect("written state");
    println!(
        "wrote dataset {}",
        written.manifest.as_ref().unwrap().dataset_id
    );
    println!("version {v4}, events {expected_events}");
    assert_eq!(
        writer.read_history(HistoryScope::All).unwrap().len(),
        expected_events
    );
    let written_bytes = canonical_set(&writer);
    drop(writer);

    // ---- Independent reread 1: a fresh adapter over the same repository ----
    let reader = open_writer(&repo_dir);
    let reread = reader
        .load()
        .expect("reread loads through the app reducer")
        .expect("reread state");
    assert_eq!(
        reread.manifest, written.manifest,
        "manifest identity stable"
    );
    assert_eq!(
        reader.read_history(HistoryScope::All).unwrap().len(),
        expected_events
    );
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
        app_reducer(),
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
