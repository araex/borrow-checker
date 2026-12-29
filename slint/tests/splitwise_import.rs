#![cfg(debug_assertions)]

//! End-to-end Splitwise CSV import through the real UI: group settings'
//! "Import Splitwise CSV…" entry opens the import sheet, the shell reads the
//! export file, the core stages it and the sheet shows the name-mapping step
//! (pre-filled by name similarity, editable per row via a member picker), and
//! confirming lands the expenses in the current group — driven through the
//! real wired callbacks, core and git storage on Slint's headless testing
//! backend.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;

use borrowchecker_core::Event;
use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, testing};
use borrowchecker_storage::Storage;
use borrowchecker_storage_git::{GitConfig, GitStorage};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, init_no_event_loop};
use slint::ComponentHandle as _;
use uuid::Uuid;

/// Small German-locale Splitwise export (with the Gesamtbilanz total row),
/// two people in the same order as the test group's members.
const CSV: &str = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
2026-12-26,Dinner,Allgemein,12.50,EUR,6.25,-6.25\n\
2026-12-27,Taxi,Allgemein,20.00,EUR,-10.00,10.00\n\
\n\
2026-12-28,Gesamtbilanz, , ,EUR,-3.75,3.75\n";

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

/// Click the single button whose accessible label contains `needle`.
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

/// Click the single checkbox whose accessible label contains `needle`.
fn click_checkbox(app: &AppWindow, needle: &str) {
    let needle = needle.to_string();
    let in_closure = needle.clone();
    let found: Vec<ElementHandle> = ElementQuery::from_root(app)
        .match_predicate(move |e| {
            e.accessible_role() == Some(AccessibleRole::Checkbox)
                && e.accessible_label()
                    .map(|l| l.to_string().contains(in_closure.as_str()))
                    .unwrap_or(false)
        })
        .find_all();
    assert_eq!(
        found.len(),
        1,
        "expected exactly one element containing {needle:?}, found {}",
        found.len()
    );
    found[0].mock_single_click(slint::platform::PointerEventButton::Left);
}

/// Set up a device with one group "Base" (members Ana, Bo — in that order)
/// and the wired real UI.
fn setup() -> (
    std::path::PathBuf,
    SharedStorage,
    AppWindow,
    SharedCore,
    Rc<RefCell<FormContext>>,
) {
    setup_with_members(&["Ana", "Bo"])
}

/// Like `setup`, but with the given member names (first one is the creator).
fn setup_with_members(
    members: &[&str],
) -> (
    std::path::PathBuf,
    SharedStorage,
    AppWindow,
    SharedCore,
    Rc<RefCell<FormContext>>,
) {
    let dir = std::env::temp_dir().join(format!("bc-import-ui-{}", Uuid::new_v4()));
    let remote = dir.join("remote.git");
    borrowchecker_storage_git::repo::init_bare(&remote).unwrap();

    let storage = git_storage(&dir.join("deviceA"), &remote);
    let app = AppWindow::new().unwrap();
    app.show().unwrap();
    let core: SharedCore = {
        let backend = storage.borrow().clone().unwrap();
        let loaded = backend.load().unwrap().unwrap();
        let model = testing::hydrate_model(loaded.version, loaded.state).unwrap();
        testing::core_with(model)
    };
    let ctx = testing::form_context();
    testing::push(&app, &core.borrow().view(), ctx.as_ref());
    testing::wire(&app, &core, &storage, &ctx);

    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::SetNewGroupName("Base".into()),
    );
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::SetCreatorName(members[0].into()),
    );
    for name in &members[1..] {
        dispatch(
            &app,
            &core,
            &storage,
            ctx.as_ref(),
            Event::StageNewPerson {
                name: (*name).into(),
            },
        );
    }
    dispatch(&app, &core, &storage, ctx.as_ref(), Event::CreateGroup);
    assert_eq!(app.get_page(), "home");
    (dir, storage, app, core, ctx)
}

#[test]
fn splitwise_csv_import_through_the_real_ui_adds_expenses_to_the_current_group() {
    init_no_event_loop();
    let (dir, storage, app, core, ctx) = setup();

    // The export file, named like a Splitwise download.
    let csv_path = dir.join("40c3_2026-12-28_export.csv");
    fs::write(&csv_path, CSV).unwrap();

    // Home app bar → Groups sheet → Group settings → "Import Splitwise CSV…".
    let chooser = app.get_group_chooser_label();
    click_button(&app, &chooser);
    assert_eq!(app.get_sheet(), "ledger");
    click_button(&app, "Group settings");
    assert_eq!(app.get_page(), "group-settings");
    click_button(&app, "Import a Splitwise CSV export");
    assert_eq!(app.get_sheet(), "import");
    assert!(labels(&app).iter().any(|l| l == "Import Splitwise CSV"));

    // Enter the file path and submit: the export is parsed and staged, and
    // the sheet moves to the mapping step with name-prefilled rows.
    app.set_import_csv_path(csv_path.to_string_lossy().to_string().into());
    click_button(&app, "Import file");
    assert_eq!(app.get_sheet(), "import-map");
    let ls = labels(&app);
    assert!(ls.iter().any(|l| l == "Match people"), "heading: {ls:?}");
    assert!(
        ls.iter().any(|l| l == "Column 1: Ana is Ana"),
        "prefilled row: {ls:?}"
    );
    assert!(
        ls.iter().any(|l| l == "Column 2: Bo is Bo"),
        "prefilled row: {ls:?}"
    );

    // Remap: column 1 (Ana in the export) is actually Bo in the group.
    click_button(&app, "Column 1:");
    assert_eq!(app.get_sheet(), "import-pick");
    let ls = labels(&app);
    assert!(
        ls.iter().any(|l| l == "Match Ana to Bo"),
        "picker options: {ls:?}"
    );
    click_button(&app, "Match Ana to Bo");
    assert_eq!(app.get_sheet(), "import-map");
    // Bo moved to column 1, so column 2 is now unassigned and the confirm
    // button is disabled.
    let ls = labels(&app);
    assert!(
        ls.iter().any(|l| l == "Column 2: Bo — choose member"),
        "{ls:?}"
    );
    click_button(&app, "Column 2:");
    assert_eq!(app.get_sheet(), "import-pick");
    click_button(&app, "Match Bo to Ana");
    assert_eq!(app.get_sheet(), "import-map");

    // Confirm the mapping: the import lands in the current group.
    click_button(&app, "Import 2 expenses");
    assert_eq!(app.get_sheet(), "");
    let vm = core.borrow().view();
    let group = vm.group.expect("the current group is open");
    assert_eq!(group.display_name, "Base");
    assert_eq!(group.expenses.len(), 2);
    // The remapped column 1 (Ana → Bo) pays the Dinner expense.
    let dinner = group
        .expenses
        .iter()
        .find(|e| e.description == "Dinner")
        .expect("dinner imported");
    assert!(
        dinner.meta.contains("Bo"),
        "Dinner should be paid by Bo after the remap: {}",
        dinner.meta
    );
    let ls = labels(&app);
    assert!(
        ls.iter()
            .any(|l| l.contains("Imported 2 expenses into Base")),
        "import announcement toast: {ls:?}"
    );

    // Reopening the sheet starts with a cleared path and no stale error.
    click_button(&app, "Import a Splitwise CSV export");
    assert_eq!(app.get_sheet(), "import");
    assert_eq!(app.get_import_csv_path(), "");
    assert_eq!(app.get_import_error(), "");

    // The expenses render on home, and survive a cold start from storage.
    dispatch(
        &app,
        &core,
        &storage,
        ctx.as_ref(),
        Event::Navigate(borrowchecker_core::domain::Screen::GroupDetail),
    );
    assert_eq!(app.get_page(), "home");
    let ls = labels(&app);
    assert!(
        ls.iter().any(|l| l.contains("Dinner")),
        "home labels: {ls:?}"
    );
    assert!(ls.iter().any(|l| l.contains("Taxi")), "home labels: {ls:?}");

    let core_b: SharedCore = {
        let backend = storage.borrow().clone().unwrap();
        let loaded = testing::load_strict(&*backend)
            .unwrap()
            .expect("dataset loads");
        testing::core_with(loaded)
    };
    let vm_b = core_b.borrow().view();
    let base = vm_b
        .groups
        .iter()
        .find(|g| g.display_name == "Base")
        .expect("group survives a cold start");
    assert!(base.member_summary.contains("Ana") && base.member_summary.contains("Bo"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn splitwise_import_shows_inline_error_for_a_bad_file() {
    init_no_event_loop();
    let (dir, _storage, app, core, _ctx) = setup();

    // Home → Groups sheet → Group settings → import sheet.
    let chooser = app.get_group_chooser_label();
    click_button(&app, &chooser);
    click_button(&app, "Group settings");
    click_button(&app, "Import a Splitwise CSV export");
    assert_eq!(app.get_sheet(), "import");

    // A missing file: the shell-side read error shows inline in the sheet and
    // nothing is persisted.
    app.set_import_csv_path(dir.join("missing.csv").to_string_lossy().to_string().into());
    click_button(&app, "Import file");
    assert_eq!(app.get_sheet(), "import", "the sheet stays open on error");
    let err = app.get_import_error();
    assert!(err.contains("Couldn't read"), "unexpected error: {err}");
    assert_eq!(core.borrow().view().group.unwrap().expenses.len(), 0);

    // A readable but non-Splitwise file: the core's validation error shows.
    let bad = dir.join("not-splitwise.csv");
    fs::write(&bad, "a,b,c\n1,2,3\n").unwrap();
    app.set_import_csv_path(bad.to_string_lossy().to_string().into());
    click_button(&app, "Import file");
    let err = app.get_import_error();
    assert!(
        err.contains("doesn't look like a Splitwise CSV export"),
        "unexpected error: {err}"
    );
    assert_eq!(core.borrow().view().group.unwrap().expenses.len(), 0);

    // A Splitwise export with a different number of people than the group
    // (2 members) is rejected, too.
    // Three involved people, but the group has only two members.
    let three = dir.join("three.csv");
    fs::write(
        &three,
        "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Cy\n\
         2026-01-02,Dinner,Allgemein,10.00,EUR,3.34,3.33,-6.67\n",
    )
    .unwrap();
    app.set_import_csv_path(three.to_string_lossy().to_string().into());
    click_button(&app, "Import file");
    let err = app.get_import_error();
    assert!(
        err.contains(
            "The export has 3 people involved in expenses, but this group has only 2 active members"
        ),
        "unexpected error: {err}"
    );
    assert_eq!(app.get_sheet(), "import", "still on the path step");
    assert_eq!(core.borrow().view().group.unwrap().expenses.len(), 0);

    // A third person who is in no expense doesn't need a member: the mapping
    // step opens with Cy marked as skipped and the confirm button enabled.
    let with_idle = dir.join("with_idle.csv");
    fs::write(
        &with_idle,
        "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Cy\n\
         2026-01-02,Dinner,Allgemein,12.50,EUR,6.25,-6.25,0.00\n\
         2026-01-03,Taxi,Allgemein,20.00,EUR,-10.00,10.00,0.00\n",
    )
    .unwrap();
    app.set_import_csv_path(with_idle.to_string_lossy().to_string().into());
    click_button(&app, "Import file");
    assert_eq!(app.get_sheet(), "import-map");
    let ls = labels(&app);
    assert!(
        ls.iter().any(|l| l == "Column 1: Ana is Ana"),
        "prefilled: {ls:?}"
    );
    assert!(
        ls.iter()
            .any(|l| l == "Column 3: Cy — not in any expense, skipped"),
        "uninvolved row: {ls:?}"
    );
    click_button(&app, "Import 2 expenses");
    assert_eq!(app.get_sheet(), "");
    assert_eq!(core.borrow().view().group.unwrap().expenses.len(), 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn splitwise_import_can_assign_the_same_member_to_several_columns_via_the_opt_in_toggle() {
    init_no_event_loop();
    let (dir, _storage, app, core, _ctx) = setup_with_members(&["Ana", "Bo", "Cy"]);

    // One expense split three ways; all three export columns are involved
    // and pre-fill to the same-named members.
    let csv_path = dir.join("export.csv");
    fs::write(
        &csv_path,
        "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Cy\n\
         2026-01-02,Dinner,Allgemein,12.00,EUR,6.00,-3.00,-3.00\n",
    )
    .unwrap();

    let chooser = app.get_group_chooser_label();
    click_button(&app, &chooser);
    click_button(&app, "Group settings");
    click_button(&app, "Import a Splitwise CSV export");
    app.set_import_csv_path(csv_path.to_string_lossy().to_string().into());
    click_button(&app, "Import file");
    assert_eq!(app.get_sheet(), "import-map");
    let ls = labels(&app);
    assert!(ls.iter().any(|l| l == "Column 2: Bo is Bo"), "{ls:?}");

    // Open the picker for column 2. The duplicate opt-in is off by default.
    click_button(&app, "Column 2:");
    assert_eq!(app.get_sheet(), "import-pick");
    assert!(!app.get_import_allow_duplicates(), "off by default");

    // Without the toggle, picking Ana (already used by column 1) would move
    // her. Enable the exceptional opt-in instead, then pick Ana.
    click_checkbox(&app, "Allow the same member for several columns");
    assert!(app.get_import_allow_duplicates(), "toggle is on");
    click_button(&app, "Match Bo to Ana");
    assert_eq!(app.get_sheet(), "import-map");
    let ls = labels(&app);
    assert!(
        ls.iter().any(|l| l == "Column 1: Ana is Ana"),
        "column 1 keeps Ana: {ls:?}"
    );
    assert!(
        ls.iter().any(|l| l == "Column 2: Bo is Ana"),
        "column 2 duplicates Ana: {ls:?}"
    );

    // The toggle resets to off for the next pick.
    click_button(&app, "Column 3:");
    assert_eq!(app.get_sheet(), "import-pick");
    assert!(!app.get_import_allow_duplicates(), "reset to off per pick");
    click_button(&app, "Match Cy to Cy");
    assert_eq!(app.get_sheet(), "import-map");

    // All involved columns are assigned, so the import can be confirmed.
    click_button(&app, "Import 1 expense");
    assert_eq!(app.get_sheet(), "");
    let vm = core.borrow().view();
    let group = vm.group.expect("the current group is open");
    assert_eq!(group.expenses.len(), 1);
    let dinner = &group.expenses[0];
    assert_eq!(dinner.description, "Dinner");
    assert!(
        dinner.meta.contains("Ana"),
        "paid by Ana (the duplicated member): {}",
        dinner.meta
    );

    let _ = fs::remove_dir_all(&dir);
}
