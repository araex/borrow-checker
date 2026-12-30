#![cfg(debug_assertions)]

//! Hermetic end-to-end UI drive: proves that expenses seeded through the
//! real event flow RENDER in the real AppWindow UI, driven through the real
//! shell path (git storage → cold-start load funnel → core → wired
//! callbacks → dispatch → push_view) on Slint's headless testing backend.
//!
//! The fixture-driven ui_fixture suite sets view-model properties directly,
//! so it cannot catch integration regressions between real storage load and
//! real rendering (the V1/V6 bug class: test green, app broken). This test
//! seeds its own dataset in a temp dir — no external fixtures — on device
//! A, then cold-starts device B exactly like run() does and drives the UI
//! with mock clicks inside the headless window (no OS window, no synthetic
//! screen events). Evidence: accessibility-tree labels plus assertions.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use borrowchecker_core::Event;
use borrowchecker_core::domain::ExpenseDraft;
use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, testing};
use borrowchecker_storage::Storage;
use borrowchecker_storage_git::{GitConfig, GitStorage};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, init_no_event_loop};
use slint::ComponentHandle as _;
use uuid::Uuid;

fn git_storage(repo_dir: &Path, remote: &Path) -> SharedStorage {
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
    Rc::new(RefCell::new(Some(std::sync::Arc::from(git))))
}

fn dispatch(
    app: &AppWindow,
    core: &SharedCore,
    storage: &SharedStorage,
    ctx: &RefCell<FormContext>,
    event: Event,
) {
    testing::dispatch(app, core, storage, event, ctx);
}

fn member_id(core: &SharedCore, name: &str) -> Uuid {
    core.borrow()
        .view()
        .members
        .iter()
        .find(|member| member.display_name == name)
        .unwrap_or_else(|| panic!("no member {name:?} in the current group"))
        .id
}

/// Every accessible label currently exposed by the real UI tree (deduped,
/// document order).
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

fn dump(app: &AppWindow, tag: &str) -> Vec<String> {
    let ls = labels(app);
    println!(
        "=== DUMP {tag} | page={:?} tab={} sheet={:?} title={:?} ===",
        app.get_page(),
        app.get_tab(),
        app.get_sheet(),
        app.get_group_title()
    );
    for l in &ls {
        println!("  label: {l:?}");
    }
    ls
}

/// Find exactly one clickable (role=button) element whose accessible label
/// contains `needle`, and mock-click it through the real pointer path.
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

/// The seeded expectation per group: expense description, rendered total,
/// the payer's "you are owed" share, and the group's member names.
fn expected(group: &str) -> (&'static str, &'static str, &'static str, [&'static str; 2]) {
    match group {
        "Ski Trip" => ("Dinner", "12.50 EUR", "6.25 EUR", ["Ana", "Bo"]),
        "Conference" => ("Lunch", "56.00 EUR", "28.00 EUR", ["Ana", "Cy"]),
        other => panic!("unexpected group {other:?}"),
    }
}

#[test]
fn seeded_expenses_render_through_the_real_ui() {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("bc-ui-drive-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();

    // --- Device A: seed two groups with expenses through the real event flow ---
    let storage_a = git_storage(&dir.join("deviceA"), &remote);
    let app_a = AppWindow::new().unwrap();
    let core_a: SharedCore = {
        let backend = storage_a.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        let model = testing::hydrate_model(loaded.version, loaded.state).unwrap();
        testing::core_with(model)
    };
    let ctx_a = testing::form_context();

    // Group "Ski Trip": Ana (creator) + Bo; Dinner 12.50 EUR paid by Ana,
    // split equally between Ana and Bo.
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::SetNewGroupName("Ski Trip".into()),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::SetCreatorName("Ana".into()),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::StageNewPerson { name: "Bo".into() },
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::CreateGroup,
    );
    let ana1 = member_id(&core_a, "Ana");
    let bo1 = member_id(&core_a, "Bo");
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::OpenExpenseForm(None),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::UpdateDraft(ExpenseDraft {
            amount_text: "12.50".into(),
            description: "Dinner".into(),
            paid_by: Some(ana1),
            split_among: vec![ana1, bo1],
            ..Default::default()
        }),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::SubmitExpense,
    );

    // Group "Conference": Ana (creator) + Cy; Lunch 56.00 EUR paid by Ana,
    // split equally between Ana and Cy.
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::SetNewGroupName("Conference".into()),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::SetCreatorName("Ana".into()),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::StageNewPerson { name: "Cy".into() },
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::CreateGroup,
    );
    let ana2 = member_id(&core_a, "Ana");
    let cy2 = member_id(&core_a, "Cy");
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::OpenExpenseForm(None),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::UpdateDraft(ExpenseDraft {
            amount_text: "56".into(),
            description: "Lunch".into(),
            paid_by: Some(ana2),
            split_among: vec![ana2, cy2],
            ..Default::default()
        }),
    );
    dispatch(
        &app_a,
        &core_a,
        &storage_a,
        ctx_a.as_ref(),
        Event::SubmitExpense,
    );

    dispatch(&app_a, &core_a, &storage_a, ctx_a.as_ref(), Event::Sync);
    testing::wait_for_sync(&app_a, &core_a, &storage_a, ctx_a.as_ref());
    {
        let backend = storage_a.borrow().clone().unwrap();
        assert!(
            backend.load().unwrap().unwrap().pending.is_empty(),
            "device A pushed everything"
        );
    }

    // --- Device B: fresh repo dir, same remote; cold start exactly like run() ---
    let storage_b = git_storage(&dir.join("deviceB"), &remote);
    let core_b: SharedCore = {
        let backend = storage_b.borrow().clone().unwrap();
        let loaded = testing::load_strict(&*backend)
            .unwrap()
            .expect("device B adopts the primed dataset through the load funnel");
        testing::core_with(loaded)
    };
    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let ctx = testing::form_context();
    testing::push(&app, &core_b.borrow().view(), ctx.as_ref());
    testing::wire(&app, &core_b, &storage_b, &ctx);
    dispatch(&app, &core_b, &storage_b, ctx.as_ref(), Event::LoadHistory);

    // Whichever group the funnel auto-selected, and the other one.
    let vm = core_b.borrow().view();
    let current_name = vm
        .groups
        .iter()
        .find(|g| g.is_current)
        .expect("a group is current after cold start")
        .display_name
        .clone();
    let other_name = vm
        .groups
        .iter()
        .find(|g| !g.is_current)
        .expect("two groups seeded")
        .display_name
        .clone();
    assert_ne!(current_name, other_name);
    let (desc1, total1, owed1, members1) = expected(&current_name);
    let (desc2, total2, owed2, members2) = expected(&other_name);
    println!("auto-selected group: {current_name:?}; other: {other_name:?}");

    // --- Step 1: cold start lands on the identity gate, members listed ---
    assert_eq!(app.get_page().as_str(), "onboarding");
    let l1 = dump(&app, "1-onboarding");
    assert!(
        l1.iter().any(|l| l == &format!("Join {current_name}")),
        "gate heading prompts to join the group: {l1:?}"
    );
    assert!(
        l1.iter().any(|l| l == "Join as new member"),
        "gate offers joining as a new member: {l1:?}"
    );
    assert!(
        l1.iter()
            .any(|l| l == &format!("Already a member of {current_name}? Pick your name:")),
        "gate offers picking an existing member (join without creating one): {l1:?}"
    );
    for m in members1 {
        assert!(l1.iter().any(|l| l == m), "gate lists {m:?}: {l1:?}");
    }
    assert!(
        !l1.iter().any(|l| l == members2[1]),
        "gate does not list the other group's member: {l1:?}"
    );

    // --- Step 2: pick the creator → home renders the group's expense ---
    click_button(&app, members1[0]);
    assert_eq!(app.get_page().as_str(), "home");
    assert_eq!(app.get_group_title().as_str(), current_name);
    let l2 = dump(&app, "2-home-expenses");
    assert!(
        l2.iter()
            .any(|l| l.contains(desc1) && l.contains(total1) && l.contains("paid")),
        "seeded expense renders in the Expenses tab: {l2:?}"
    );
    assert!(
        l2.iter().any(|l| l == &format!("You are owed {owed1}")),
        "balance header shows the payer's share: {l2:?}"
    );
    assert!(
        l2.iter()
            .any(|l| l.contains("You lent") && l.contains(owed1)),
        "your-share line shows the payer's share: {l2:?}"
    );

    // --- Step 3: Balances tab renders both sides, in sections ---
    click_button(&app, "Balances");
    assert_eq!(app.get_tab(), 1);
    // Tall window: the a11y tree only exposes rows inside the viewport.
    app.window()
        .set_size(slint::LogicalSize::new(420.0, 1600.0));
    let l3 = dump(&app, "3-balances");
    assert!(
        l3.iter().any(|l| l == &format!("+{owed1}"))
            && l3.iter().any(|l| l == &format!("-{owed1}")),
        "balances tab renders both sides of the seeded split: {l3:?}"
    );
    assert!(
        l3.iter().any(|l| l == "Member balances") && l3.iter().any(|l| l == "Who owes whom"),
        "balances tab shows the Member balances and Who owes whom sections: {l3:?}"
    );
    // Selecting the tab proposed a plan through the wired callback: one
    // transfer, the other member owes the viewer.
    let transfer_label = format!("Record payment: {} owes you {owed1}", members1[1]);
    assert!(
        l3.iter().any(|l| l == &transfer_label),
        "who-owes-whom lists the proposed transfer: {l3:?}"
    );

    // --- Step 3b: record the payment end-to-end through the sheet ---
    click_button(&app, &transfer_label);
    assert_eq!(app.get_sheet().as_str(), "record-payment");
    // The draft is prefilled with the full open amount, parties fixed.
    let number_only = owed1.trim_end_matches(" EUR");
    assert_eq!(app.get_settle_amount_text(), number_only);
    assert_eq!(app.get_settle_payer_name(), members1[1]);
    assert_eq!(app.get_settle_receiver_name(), members1[0]);
    let l3b = dump(&app, "3b-record-payment-sheet");
    assert!(
        l3b.iter()
            .any(|l| l == "This updates the group balance. No money is sent."),
        "the sheet shows the no-money-sent disclaimer: {l3b:?}"
    );
    click_button(&app, "Record payment");
    assert_eq!(app.get_sheet().as_str(), "", "the ack closed the sheet");
    let l3c = dump(&app, "3c-after-payment");
    assert!(
        l3c.iter()
            .any(|l| l == &format!("{} paid {} {owed1}", members1[1], members1[0])),
        "the Recorded section lists the payment: {l3c:?}"
    );
    assert!(
        l3c.iter()
            .any(|l| l == &format!("Nobody in {current_name} owes anything.")),
        "the re-proposed plan is all-settled: {l3c:?}"
    );

    // --- Step 4: Activity tab renders the seeded history ---
    click_button(&app, "Activity");
    assert_eq!(app.get_tab(), 2);
    let l4 = dump(&app, "4-activity");
    assert!(
        l4.iter().any(|l| l.contains(desc1)),
        "activity list mentions the seeded expense: {l4:?}"
    );

    // --- Step 5: group chooser lists both seeded groups ---
    click_button(&app, "Expenses");
    assert_eq!(app.get_tab(), 0);
    click_button(&app, "Choose group");
    assert_eq!(app.get_sheet().as_str(), "ledger");
    let l5 = dump(&app, "5-ledger-sheet");
    assert!(
        l5.iter().any(|l| l.contains(&current_name)) && l5.iter().any(|l| l.contains(&other_name)),
        "ledger sheet lists both groups: {l5:?}"
    );

    // --- Step 6: switching groups shows that group's identity gate ---
    click_button(&app, &other_name);
    assert_eq!(
        app.get_page().as_str(),
        "onboarding",
        "a group with no selected identity shows its gate (view.rs build)"
    );
    assert_eq!(app.get_group_title().as_str(), other_name);
    let l6 = dump(&app, "6-gate-other");
    for m in members2 {
        assert!(l6.iter().any(|l| l == m), "gate lists {m:?}: {l6:?}");
    }
    assert!(
        !l6.iter().any(|l| l == members1[1]),
        "gate does not list the previous group's member: {l6:?}"
    );

    // --- Step 7: pick the creator there → the other group's expense renders ---
    click_button(&app, members2[0]);
    assert_eq!(app.get_page().as_str(), "home");
    assert_eq!(app.get_group_title().as_str(), other_name);
    let l7 = dump(&app, "7-home-other");
    assert!(
        l7.iter()
            .any(|l| l.contains(desc2) && l.contains(total2) && l.contains("paid")),
        "the other group's seeded expense renders: {l7:?}"
    );
    assert!(
        l7.iter().any(|l| l == &format!("You are owed {owed2}")),
        "balance header updated for the new group: {l7:?}"
    );
    assert!(
        !l7.iter().any(|l| l.contains(desc1)),
        "the previous group's expense is gone after the switch: {l7:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn editor_payer_label_says_you_only_for_the_selected_identity() {
    init_no_event_loop();
    let dir = std::env::temp_dir().join(format!("bc-ui-drive-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();

    let storage = git_storage(&dir.join("deviceA"), &remote);
    let app = AppWindow::new().unwrap();
    let core: SharedCore = {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        let model = testing::hydrate_model(loaded.version, loaded.state).unwrap();
        testing::core_with(model)
    };
    let ctx = testing::form_context();

    // Group "Ski Trip": Ana (creator, hence the selected identity) + Bo.
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::SetNewGroupName("Ski Trip".into()),
    );
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::SetCreatorName("Ana".into()),
    );
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::StageNewPerson { name: "Bo".into() },
    );
    dispatch(&app, &core, &storage, ctx.as_ref(), Event::CreateGroup);
    let ana = member_id(&core, "Ana");
    let bo = member_id(&core, "Bo");

    // The default payer is the selected identity: the sentence says "You".
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::OpenExpenseForm(None),
    );
    assert_eq!(app.get_payer_button_label(), "Paid by You");
    assert_eq!(app.get_payer_display(), "You");
    assert_eq!(
        app.get_editor_split_accessible_label(),
        "Paid by You and split equally"
    );

    // Changing the payer to Bo drops "You" and keeps split membership.
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::SetDraftPayer(Some(bo)),
    );
    assert_eq!(app.get_payer_button_label(), "Paid by Bo");
    assert_eq!(app.get_payer_display(), "Bo");
    assert_eq!(
        app.get_editor_split_accessible_label(),
        "Paid by Bo and split equally"
    );
    {
        let core_ref = core.borrow();
        let vm = core_ref.view();
        assert!(
            vm.editor.equal_participants.iter().all(|p| p.checked),
            "split membership is independent of the payer change"
        );
    }

    // Back to the selected identity: "You" returns.
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::SetDraftPayer(Some(ana)),
    );
    assert_eq!(app.get_payer_button_label(), "Paid by You");
    assert_eq!(app.get_payer_display(), "You");

    let _ = std::fs::remove_dir_all(&dir);
}
