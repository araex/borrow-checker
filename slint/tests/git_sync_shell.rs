//! Shell-level sync test: git backend over a local bare remote, driven through
//! the same dispatch path as the UI (Persist effects + Event::Sync).

use std::path::PathBuf;

use borrowchecker_core::Event;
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
            branch: "main".to_string(),
            author_name: "Test".to_string(),
            author_email: "test@localhost".to_string(),
            credentials: Default::default(),
        },
        testing::reducer(),
    )
    .unwrap();
    std::rc::Rc::new(std::cell::RefCell::new(Some(std::sync::Arc::from(
        git,
    ))))
}

#[test]
fn shell_sync_pushes_local_changes_to_remote() {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("borrowchecker-shell-sync-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();
    let storage = git_storage(&dir.join("device"), &remote);

    let app = AppWindow::new().unwrap();
    let core = testing::core();
    let context = testing::form_context();

    // Create identity + group + expense through the real dispatch path.
    testing::dispatch(&app, &core, &storage, Event::AddEntity { display_name: "Ana".into() }, context.as_ref());
    let ana = core.borrow().view().entities[0].id;
    testing::dispatch(&app, &core, &storage, Event::SelectEntity(ana), context.as_ref());
    testing::dispatch(&app, &core, &storage, Event::SetNewLedgerName("Trip".into()), context.as_ref());
    testing::dispatch(&app, &core, &storage, Event::ToggleNewLedgerParticipant { id: ana, checked: true }, context.as_ref());
    testing::dispatch(&app, &core, &storage, Event::CreateLedger, context.as_ref());
    testing::dispatch(&app, &core, &storage, Event::OpenExpenseForm(None), context.as_ref());
    let mut draft = borrowchecker_core::domain::ExpenseDraft::default();
    draft.amount_text = "12".to_string();
    draft.description = "Lunch".to_string();
    testing::dispatch(&app, &core, &storage, Event::UpdateDraft(draft), context.as_ref());
    testing::dispatch(&app, &core, &storage, Event::SubmitExpense, context.as_ref());

    // Local commit exists, nothing pushed yet.
    {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        assert!(loaded.version >= 2, "version {}", loaded.version);
        assert!(!loaded.pending.is_empty(), "local commits are pending");
    }

    // Sync via the same event the sync button sends.
    testing::dispatch(&app, &core, &storage, Event::Sync, context.as_ref());

    // The remote now has the branch with the change files.
    let out = std::process::Command::new("git")
        .arg("-C").arg(&remote)
        .args(["ls-tree", "-r", "--name-only", "main"])
        .output()
        .unwrap();
    assert!(out.status.success(), "remote has no main branch: {}", String::from_utf8_lossy(&out.stderr));
    let tree = String::from_utf8(out.stdout).unwrap();
    assert!(tree.contains("changes/"), "remote tree: {tree}");

    // After sync, nothing is pending anymore.
    let backend = storage.borrow().clone().unwrap();
    assert!(backend.load().unwrap().unwrap().pending.is_empty());
    assert_eq!(core.borrow().view().pending, 0);

    let _ = std::fs::remove_dir_all(&dir);
}
