#![cfg(debug_assertions)]

//! Cold-start onboarding: the real desktop startup path (`run()`) never
//! dispatches `Event::ModelLoaded` — it builds the core from
//! `persist::load_strict` and dispatches only `Event::LoadHistory`. A fresh
//! device adopting a primed remote must therefore get its current group
//! auto-selected inside the load funnel itself, so the identity gate lists
//! the group's members instead of an empty "No members yet" list.
//!
//! This test mimics `run()` exactly (load_strict → core_with →
//! Event::LoadHistory); the ModelLoaded-based test in
//! `second_device_onboarding.rs` covers the RetryLoad path only.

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
            credentials: Default::default(),
            home_dir: None,
        },
        testing::reducer(),
    )
    .unwrap();
    git.initialize_dataset().unwrap();
    std::rc::Rc::new(std::cell::RefCell::new(Some(std::sync::Arc::from(git))))
}

#[test]
fn cold_start_adopts_primed_remote_and_lists_members_on_gate() {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("bc-cold-start-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();

    // Device A: create group "Trip" with creator Ana, push to the remote.
    let storage_a = git_storage(&dir.join("deviceA"), &remote);
    let app = AppWindow::new().unwrap();
    let core_a = {
        let b = storage_a.borrow().clone().unwrap();
        let loaded = b.load().unwrap().unwrap();
        testing::core_with(testing::hydrate_model(loaded.version, loaded.state).unwrap())
    };
    let ctx = testing::form_context();
    testing::dispatch(
        &app,
        &core_a,
        &storage_a,
        Event::SetNewGroupName("Trip".into()),
        ctx.as_ref(),
    );
    testing::dispatch(
        &app,
        &core_a,
        &storage_a,
        Event::SetCreatorName("Ana".into()),
        ctx.as_ref(),
    );
    testing::dispatch(&app, &core_a, &storage_a, Event::CreateGroup, ctx.as_ref());
    testing::dispatch(&app, &core_a, &storage_a, Event::Sync, ctx.as_ref());
    testing::wait_for_sync(&app, &core_a, &storage_a, ctx.as_ref());
    {
        let b = storage_a.borrow().clone().unwrap();
        assert!(
            b.load().unwrap().unwrap().pending.is_empty(),
            "A pushed everything"
        );
    }

    // Device B: fresh repo dir, same remote — open adopts the primed dataset.
    // Then EXACTLY what run() does on cold start: persist::load_strict,
    // Core::new_with(BorrowChecker, model), dispatch Event::LoadHistory.
    // (run() never dispatches Event::ModelLoaded.)
    let storage_b = git_storage(&dir.join("deviceB"), &remote);
    let core_b = {
        let b = storage_b.borrow().clone().unwrap();
        let loaded = testing::load_strict(&*b).unwrap().expect("B loads");
        testing::core_with(loaded)
    };
    testing::dispatch(&app, &core_b, &storage_b, Event::LoadHistory, ctx.as_ref());

    let vm = core_b.borrow().view();
    assert_eq!(vm.screen, borrowchecker_core::domain::Screen::Onboarding);
    assert!(
        vm.groups.iter().any(|g| g.is_current),
        "a group is current after cold start"
    );
    assert_eq!(
        vm.members.len(),
        1,
        "the gate lists the primed group's members"
    );
    assert_eq!(vm.members[0].display_name, "Ana");

    let _ = std::fs::remove_dir_all(&dir);
}
