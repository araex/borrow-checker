//! Dev-only demo seeder: builds a git-backend dataset with a REAL two-head
//! conflict on one expense (two concurrent `expense.updated` events, exactly
//! what two offline devices produce), plus the app-state file that points the
//! desktop app at it. Nothing is pushed to the remote, so the dispute is
//! derived from the local log on load and the resolve-before-push gate engages
//! on the first sync — until the conflict is resolved in the review UI.
//!
//! Run:
//!   cargo run -p borrowchecker-slint --example seed_conflict -- [demo-dir]
//!   DEMO_CONFLICT_MODE=fields ...   # Ana edits the title, Bo edits the amount
//! then open the app against the demo state:
//!   BORROWCHECKER_CONFIG=<demo-dir>/config.json cargo run -p borrowchecker-slint
//!
//! In the app: open the group "Lisbon trip" → "1 expense needs review" banner →
//! "Review conflict" → pick a version → Keep / Revise / Delete → Sync.
//! Sync before resolving reports the open conflict and does not push; after
//! resolving, sync pushes the resolution.

use std::path::PathBuf;

use borrowchecker_core::domain::{
    DomainEvent, Expense, MoneySplit, Ratio, Split, SplitKind, SplitMode,
};
use borrowchecker_core::replay::reducer_json;
use borrowchecker_core::wire::payload_to_wire;
use borrowchecker_storage::testing;
use borrowchecker_storage::{Reducer, Storage};
use borrowchecker_storage_git::{GitConfig, open};
use uuid::Uuid;

/// The application reducer: project each storage envelope through the core
/// wire codec and run full-candidate replay, exactly like the shell.
fn app_reducer() -> Reducer {
    std::sync::Arc::new(|state, envelopes| {
        let entries: Vec<serde_json::Value> = envelopes
            .iter()
            .map(|e| serde_json::from_slice(e.canonical_bytes()).expect("canonical bytes are JSON"))
            .collect();
        reducer_json(state, &entries).map(|(state, open_conflicts)| borrowchecker_storage::Fold {
            state,
            open_conflicts,
        })
    })
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("borrowchecker-demo-conflict"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create demo dir");

    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).expect("init bare remote");
    let device = dir.join("device");
    let storage = open(
        GitConfig {
            repo_dir: device.clone(),
            remote_url: Some(remote.to_string_lossy().to_string()),
            credentials: Default::default(),
            home_dir: None,
        },
        app_reducer(),
    )
    .expect("open demo store");
    storage.initialize_dataset().expect("initialize dataset");

    let group = Uuid::new_v4();
    let ana = Uuid::new_v4();
    let bo = Uuid::new_v4();

    // Group "Lisbon trip" with creator Ana (atomic group.created + member.added).
    let cid0 = Uuid::new_v4();
    let mut created = testing::entry(Uuid::new_v4(), cid0, group, "group.created");
    created.payload = payload_to_wire(&DomainEvent::GroupCreated {
        group_id: group,
        display_name: "Lisbon trip".into(),
    });
    created.at = "2026-12-27T10:00:00Z".to_string();
    created.by = ana.to_string();
    let mut creator = testing::entry(Uuid::new_v4(), cid0, group, "member.added");
    creator.payload = payload_to_wire(&DomainEvent::MemberAdded {
        member_id: ana,
        display_name: "Ana".into(),
    });
    creator.at = created.at.clone();
    creator.by = ana.to_string();
    storage
        .commit(&testing::change(
            cid0,
            storage.current_version().unwrap(),
            vec![created, creator],
        ))
        .expect("commit group creation");

    // Add Bo.
    let cid1 = Uuid::new_v4();
    let mut member = testing::entry(Uuid::new_v4(), cid1, group, "member.added");
    member.payload = payload_to_wire(&DomainEvent::MemberAdded {
        member_id: bo,
        display_name: "Bo".into(),
    });
    member.at = "2026-12-27T10:01:00Z".to_string();
    member.by = ana.to_string();
    member.basis = vec![cid0];
    storage
        .commit(&testing::change(
            cid1,
            storage.current_version().unwrap(),
            vec![member],
        ))
        .expect("commit member");

    // One shared expense: "Dinner", paid by Ana, split equally between both.
    let ratio = Ratio::equal_share(2).expect("positive share count");
    let expense = Expense {
        id: Uuid::new_v4(),
        group_id: group,
        description: "Dinner".into(),
        paid_by: ana,
        currency: "EUR".into(),
        datetime: chrono::DateTime::parse_from_rfc3339("2026-12-27T20:15:30Z")
            .expect("timestamp")
            .to_utc(),
        money: MoneySplit {
            amount: "42.5".parse().expect("decimal"),
            splits: [ana, bo]
                .into_iter()
                .map(|member_id| Split {
                    member_id,
                    kind: SplitKind::Ratio(ratio.clone()),
                })
                .collect(),
            split_mode: SplitMode::Equal,
            exchange_rate: None,
            converted_amount: None,
            converted_currency: None,
        },
    };
    let cid2 = Uuid::new_v4();
    let create_event_id = Uuid::new_v4();
    let mut created_exp = testing::entry(create_event_id, cid2, group, "expense.created");
    created_exp.payload = payload_to_wire(&DomainEvent::ExpenseCreated {
        expense: expense.clone(),
    });
    created_exp.at = "2026-12-27T20:15:30Z".to_string();
    created_exp.by = ana.to_string();
    created_exp.basis = vec![cid1];
    storage
        .commit(&testing::change(
            cid2,
            storage.current_version().unwrap(),
            vec![created_exp],
        ))
        .expect("commit expense");

    // The artificial conflict: both devices edit the same expense offline, so
    // both updates cite the creation event as their only causal predecessor —
    // two heads on one record. DEMO_CONFLICT_MODE=fields makes the two edits
    // touch different fields (Ana: title, Bo: amount) instead of the same one.
    let fields_mode = std::env::var("DEMO_CONFLICT_MODE").as_deref() == Ok("fields");
    let mut version_a = expense.clone();
    let mut version_b = expense.clone();
    if fields_mode {
        version_a.description = "Dinner (Ana's title edit)".into();
        version_b.money.amount = "99.9".parse().expect("decimal");
    } else {
        version_a.description = "Dinner (Ana's edit)".into();
        version_b.description = "Dinner (Bo's edit)".into();
    }
    let mut update_a = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group, "expense.updated");
    update_a.payload = payload_to_wire(&DomainEvent::ExpenseUpdated {
        expense_id: expense.id,
        expense: version_a,
    });
    update_a.at = "2026-12-28T09:00:00Z".to_string();
    update_a.by = ana.to_string();
    update_a.basis = vec![cid2];
    update_a.previous = vec![create_event_id];
    storage
        .commit(&testing::change(
            update_a.change_id,
            storage.current_version().unwrap(),
            vec![update_a],
        ))
        .expect("commit update A");

    let mut update_b = testing::entry(Uuid::new_v4(), Uuid::new_v4(), group, "expense.updated");
    update_b.payload = payload_to_wire(&DomainEvent::ExpenseUpdated {
        expense_id: expense.id,
        expense: version_b,
    });
    update_b.at = "2026-12-28T09:05:00Z".to_string();
    update_b.by = bo.to_string();
    update_b.basis = vec![cid2];
    update_b.previous = vec![create_event_id];
    storage
        .commit(&testing::change(
            update_b.change_id,
            storage.current_version().unwrap(),
            vec![update_b],
        ))
        .expect("commit update B");
    drop(storage);

    // Verify through the app load path: a fresh adapter over the same repo.
    let reader = open(
        GitConfig {
            repo_dir: device.clone(),
            remote_url: Some(remote.to_string_lossy().to_string()),
            credentials: Default::default(),
            home_dir: None,
        },
        app_reducer(),
    )
    .expect("reopen demo store");
    let loaded = reader.load().expect("load").expect("dataset present");
    let model = borrowchecker_slint::testing::hydrate_model(loaded.version, loaded.state)
        .expect("hydrate model");
    if fields_mode {
        // Disjoint field groups (title vs amount) auto-merge: no dispute, the
        // record carries both edits, and the push gate is open.
        assert!(
            model.disputes.is_empty(),
            "disjoint field edits must auto-merge"
        );
        let merged = model
            .expenses
            .iter()
            .find(|e| e.id == expense.id)
            .expect("expense present");
        assert_eq!(merged.description, "Dinner (Ana's title edit)");
        assert_eq!(merged.money.amount.to_string(), "99.9");
        println!(
            "auto-merged expense {}: description={:?} amount={} (no dispute)",
            expense.id, merged.description, merged.money.amount
        );
    } else {
        assert_eq!(
            model.disputes.len(),
            1,
            "seeded history derives exactly one dispute"
        );
        let dispute = &model.disputes[0];
        assert_eq!(dispute.expense_id, expense.id);
        assert_eq!(dispute.choices.len(), 2);
        println!(
            "seeded conflict on expense {} ({}): {} choices",
            expense.id,
            expense.description,
            dispute.choices.len()
        );
        for choice in &dispute.choices {
            let e = choice.expense.as_ref().expect("both versions present");
            println!(
                "  choice {} by {}: description={:?} amount={}",
                choice.version_id, choice.author, e.description, e.money.amount
            );
        }
    }

    // The resolve-before-push gate: syncing with an open conflict must NOT
    // push the conflicting branch; an auto-merged conflict pushes cleanly.
    let report = reader.sync().expect("sync");
    if fields_mode {
        assert!(
            report.pushed && report.conflicts == 0,
            "auto-merged conflict must push: pushed={} conflicts={}",
            report.pushed,
            report.conflicts
        );
        println!(
            "sync: pushed={} conflicts=0 (auto-merged, nothing to review)",
            report.pushed
        );
    } else {
        assert!(
            !report.pushed && report.conflicts == 1,
            "push must be gated while the conflict is open: pushed={} conflicts={}",
            report.pushed,
            report.conflicts
        );
        println!(
            "sync gate: pushed={} conflicts={} (push blocked until resolved in the UI)",
            report.pushed, report.conflicts
        );
    }

    // App-state pointing the desktop app at this demo store. home_dir is left
    // empty on purpose: open_storage fills it from BORROWCHECKER_CONFIG.
    let config_path = dir.join("config.json");
    borrowchecker_slint::config::write_app_state_to(
        &config_path,
        &borrowchecker_slint::config::BackendConfig::Git(Box::new(GitConfig {
            repo_dir: device,
            remote_url: Some(remote.to_string_lossy().to_string()),
            credentials: Default::default(),
            home_dir: None,
        })),
    )
    .expect("write app-state");

    println!("demo state written to {}", dir.display());
    println!("run the app against it with:");
    println!(
        "  BORROWCHECKER_CONFIG={} cargo run -p borrowchecker-slint",
        config_path.display()
    );
}
