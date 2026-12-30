#![cfg(debug_assertions)]

//! Identity-gate join: a device that opened an invited group (no local
//! identity yet) is prompted to set a name and become a new member, and can
//! alternatively join without creating a member by picking an existing one.
//! Drives the real AppWindow through the wired shell callbacks on Slint's
//! headless testing backend.

use borrowchecker_core::Event;
use borrowchecker_core::domain::Screen;
use borrowchecker_slint::{AppWindow, testing};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, init_no_event_loop};
use slint::ComponentHandle as _;

/// Every accessible label currently exposed by the UI tree (deduped).
fn labels(app: &AppWindow) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for el in ElementQuery::from_root(app).find_all() {
        if let Some(l) = el.accessible_label() {
            let l = l.to_string();
            if !l.is_empty() && !out.contains(&l) {
                out.push(l);
            }
        }
    }
    out
}

/// Find exactly one clickable (role=button) element whose accessible label
/// contains `needle`, and mock-click it.
fn click_button(app: &AppWindow, needle: &str) {
    let needle = needle.to_string();
    let in_closure = needle.clone();
    let found: Vec<ElementHandle> = ElementQuery::from_root(app)
        .match_predicate(move |e| {
            e.accessible_role() == Some(AccessibleRole::Button)
                && e.accessible_label()
                    .map(|l| l.to_string().contains(in_closure.as_str()))
                    .unwrap_or(false)
        })
        .find_all();
    assert_eq!(
        found.len(),
        1,
        "expected exactly one button containing {needle:?}, found {}",
        found.len()
    );
    found[0].mock_single_click(slint::platform::PointerEventButton::Left);
}

/// A fresh app on a JSON backend with group "Trip" (creator Ana) whose
/// identity was reset — exactly the state an invited device lands in.
fn gate_app() -> (
    AppWindow,
    borrowchecker_slint::SharedCore,
    borrowchecker_slint::SharedStorage,
    std::rc::Rc<std::cell::RefCell<borrowchecker_slint::FormContext>>,
    uuid::Uuid,
) {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("bc-gate-join-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let storage = testing::storage(dir.join("state.json"));
    let core = testing::core();
    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let ctx = testing::form_context();
    testing::wire(&app, &core, &storage, &ctx);
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetNewGroupName("Trip".into()),
        ctx.as_ref(),
    );
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::SetCreatorName("Ana".into()),
        ctx.as_ref(),
    );
    testing::dispatch(&app, &core, &storage, Event::CreateGroup, ctx.as_ref());
    let group_id = core.borrow().view().groups[0].id;
    testing::dispatch(
        &app,
        &core,
        &storage,
        Event::ResetIdentity { group_id },
        ctx.as_ref(),
    );
    (app, core, storage, ctx, group_id)
}

#[test]
fn gate_prompts_to_join_as_new_member_or_pick_existing() {
    let (app, _core, _storage, _ctx, _group_id) = gate_app();
    assert_eq!(app.get_page().as_str(), "onboarding");
    let ls = labels(&app);
    for expected in [
        "Join Trip",
        "Set your name to join as a new member, or pick your name below if you're already a member.",
        "Already a member of Trip? Pick your name:",
        "Display name",
        "Join as new member",
        "Ana",
    ] {
        assert!(
            ls.iter().any(|l| l == expected),
            "gate must show {expected:?}: {ls:?}"
        );
    }
}

#[test]
fn gate_join_as_new_member_adds_and_selects_the_member() {
    let (app, core, _storage, _ctx, _group_id) = gate_app();
    app.set_new_member_name("Bo".into());
    click_button(&app, "Join as new member");
    let vm = core.borrow().view();
    assert_eq!(vm.screen, Screen::GroupDetail);
    let bo = vm
        .members
        .iter()
        .find(|member| member.display_name == "Bo")
        .expect("Bo was added")
        .id;
    assert_eq!(vm.selected_member, Some(bo));
    assert_eq!(app.get_page().as_str(), "home");
    assert_eq!(app.get_toast().as_str(), "Bo joined Trip.");
}

#[test]
fn gate_picking_an_existing_member_joins_without_creating_one() {
    let (app, core, _storage, _ctx, _group_id) = gate_app();
    click_button(&app, "Ana");
    let vm = core.borrow().view();
    assert_eq!(vm.screen, Screen::GroupDetail);
    let ana = vm
        .members
        .iter()
        .find(|member| member.display_name == "Ana")
        .unwrap()
        .id;
    assert_eq!(vm.selected_member, Some(ana));
    assert_eq!(vm.members.len(), 1, "no new member record was created");
    assert_eq!(app.get_page().as_str(), "home");
}
