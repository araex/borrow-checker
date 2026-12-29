#![cfg(debug_assertions)]

//! Shell-level sync test: git backend over a local bare remote, driven through
//! the same dispatch path as the UI (Persist effects + Event::Sync).

use borrowchecker_core::Event;
use borrowchecker_core::domain::ExpenseDraft;
use borrowchecker_slint::{AppWindow, SharedStorage, testing};
use borrowchecker_storage::Storage;
use borrowchecker_storage_git::{GitConfig, GitStorage};
use i_slint_backend_testing::init_no_event_loop;
use uuid::Uuid;

fn git_storage(repo_dir: &std::path::Path, remote: &std::path::Path) -> SharedStorage {
    let git = GitStorage::open(
        GitConfig {
            repo_dir: repo_dir.to_path_buf(),
            remote_url: Some(remote.to_string_lossy().to_string()),
            credentials: Default::default(),
            home_dir: None,
        },
        testing::reducer(),
    )
    .unwrap();
    // A bound store needs an explicit dataset initialization before the
    // first commit; a fresh remote gets the manifest published here.
    git.initialize_dataset().unwrap();
    std::rc::Rc::new(std::cell::RefCell::new(Some(std::sync::Arc::from(git))))
}

#[test]
fn shell_sync_pushes_local_changes_to_remote() {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("borrowchecker-shell-sync-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();
    let storage = git_storage(&dir.join("device"), &remote);

    let app = AppWindow::new().unwrap();
    // Hydrate the core from the store exactly like run() does at startup:
    // initialize_dataset already advanced the store to v1.
    let core = {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        let model = testing::hydrate_model(loaded.version, loaded.state).unwrap();
        testing::core_with(model)
    };
    let context = testing::form_context();

    // Create a group with its creator, then an expense, through the real
    // dispatch path.
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetNewGroupName("Trip".into()),
        context.as_ref(),
    );
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetCreatorName("Ana".into()),
        context.as_ref(),
    );
    testing::dispatch(&app, &core, &storage, Event::CreateGroup, context.as_ref());
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::OpenExpenseForm(None),
        context.as_ref(),
    );
    let ana = core.borrow().view().selected_member.unwrap();
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::UpdateDraft(ExpenseDraft {
            amount_text: "12".to_string(),
            description: "Lunch".to_string(),
            paid_by: Some(ana),
            split_among: vec![ana],
            ..Default::default()
        }),
        context.as_ref(),
    );
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SubmitExpense,
        context.as_ref(),
    );

    // Local commits exist, nothing pushed yet.
    {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        assert!(loaded.version >= 2, "version {}", loaded.version);
        assert!(!loaded.pending.is_empty(), "local commits are pending");
    }

    // Sync via the same event the sync button sends. The sync computes on a
    // worker thread: the UI flag flips on immediately (the arrow would be
    // spinning) and clears once the report is pumped back in.
    testing::dispatch(&app, &core, &storage, Event::Sync, context.as_ref());
    assert!(app.get_syncing(), "sync is in flight after Event::Sync");
    testing::wait_for_sync(&app, &core, &storage, context.as_ref());
    assert!(!app.get_syncing(), "the report cleared the in-flight flag");

    // The remote now has main with the manifest and the event files.
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(&remote)
        .args(["ls-tree", "-r", "--name-only", "main"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "remote has no main branch: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let tree = String::from_utf8(out.stdout).unwrap();
    assert!(tree.contains("borrowchecker.json"), "remote tree: {tree}");
    assert!(tree.contains("events/"), "remote tree: {tree}");

    // After sync, nothing is pending anymore.
    let backend = storage.borrow().clone().unwrap();
    assert!(backend.load().unwrap().unwrap().pending.is_empty());
    assert_eq!(core.borrow().view().pending, 0);

    let _ = std::fs::remove_dir_all(&dir);
}
