#![cfg(debug_assertions)]

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::Duration;

use borrowchecker_core::{Event, Model};
use borrowchecker_slint::{AppWindow, FormContext, SharedCore, testing};
use borrowchecker_storage_json::JsonFile;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::ComponentHandle as _;
use slint::platform::PointerEventButton;
use uuid::Uuid;

fn wait(ms: u64) -> impl std::future::Future<Output = ()> {
    let fired = Rc::new(Cell::new(false));
    let waker = Rc::new(RefCell::new(None::<Waker>));
    let timer_fired = fired.clone();
    let timer_waker = waker.clone();
    slint::Timer::single_shot(Duration::from_millis(ms), move || {
        timer_fired.set(true);
        if let Some(waker) = timer_waker.borrow_mut().take() {
            waker.wake();
        }
    });
    poll_fn(move |context| {
        if fired.get() {
            Poll::Ready(())
        } else {
            *waker.borrow_mut() = Some(context.waker().clone());
            Poll::Pending
        }
    })
}

fn button(app: &AppWindow, label: &str) -> ElementHandle {
    ElementHandle::find_by_accessible_label(app, label)
        .find(|element| element.accessible_role() == Some(AccessibleRole::Button))
        .unwrap_or_else(|| panic!("missing button {label:?}"))
}

fn click(element: &ElementHandle) {
    element.mock_single_click(PointerEventButton::Left);
}

fn key(app: &AppWindow) {
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: "\n".into() });
    app.window()
        .dispatch_event(slint::platform::WindowEvent::KeyReleased { text: "\n".into() });
}

fn assert_label(app: &AppWindow, label: &str) {
    assert!(
        ElementHandle::find_by_accessible_label(app, label)
            .next()
            .is_some(),
        "missing accessible label {label:?}"
    );
}

struct ManagementApp {
    app: AppWindow,
    core: SharedCore,
    context: Rc<RefCell<FormContext>>,
    _storage: JsonFile,
    second: Uuid,
    bo: Uuid,
    cy: Uuid,
}

impl ManagementApp {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("borrowchecker-keyboard-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let storage = testing::storage(root.join("state.json"));
        let app = AppWindow::new().unwrap();
        app.show().unwrap();
        let core = testing::core_with(Model::default());
        let context = testing::form_context();
        for name in ["Ana", "Bo", "Cy", "Dee"] {
            testing::dispatch(
                &app,
                &core,
                &storage,
                Event::AddEntity {
                    display_name: name.to_string(),
                },
                context.as_ref(),
            );
        }
        let entity_id = |name: &str| {
            core.borrow()
                .view()
                .entities
                .iter()
                .find(|entity| entity.display_name == name)
                .unwrap()
                .id
        };
        let ana = entity_id("Ana");
        let bo = entity_id("Bo");
        let cy = entity_id("Cy");
        testing::dispatch(
            &app,
            &core,
            &storage,
            Event::SetNewLedgerName("Second".to_string()),
            context.as_ref(),
        );
        for id in [ana, bo] {
            testing::dispatch(
                &app,
                &core,
                &storage,
                Event::ToggleNewLedgerParticipant { id, checked: true },
                context.as_ref(),
            );
        }
        testing::dispatch(&app, &core, &storage, Event::CreateLedger, context.as_ref());
        let second = core.borrow().view().ledgers.last().unwrap().id;
        testing::wire(&app, &core, &storage, &context);
        testing::dispatch(
            &app,
            &core,
            &storage,
            Event::Navigate(borrowchecker_core::domain::Screen::GroupSettings),
            context.as_ref(),
        );
        Self {
            app,
            core,
            context,
            _storage: storage,
            second,
            bo,
            cy,
        }
    }

    fn dispatch(&self, event: Event) {
        testing::dispatch(
            &self.app,
            &self.core,
            &self._storage,
            event,
            self.context.as_ref(),
        );
    }
}

#[test]
fn keyboard_geometry_focus_and_startup() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    slint::spawn_local(async move {
        // Loading remains visible until the first render/fallback frame.
        let loading = AppWindow::new().unwrap();
        loading.set_initial_loading(true);
        loading.set_page("home".into());
        loading.show().unwrap();
        testing::clear_loading_after_first_render(&loading);
        assert!(loading.get_initial_loading());
        assert_label(&loading, "Loading…");
        wait(50).await;
        assert!(!loading.get_initial_loading());

        // Keyboard inset geometry still scrolls the field and its error.
        let app = AppWindow::new().unwrap();
        app.set_page("group-new".into());
        app.set_new_group_name("Lisbon".into());
        app.set_new_group_person_editor_open(true);
        app.set_new_group_person_draft_active(true);
        app.set_new_group_person_name("Cy".into());
        app.set_new_group_person_error("Enter a name.".into());
        app.set_save_pending(true);
        app.window().set_size(slint::LogicalSize::new(420.0, 790.0));
        app.show().unwrap();
        app.set_spinner_started(true);
        let name = ElementHandle::find_by_accessible_label(&app, "Name")
            .next()
            .unwrap();
        let error = ElementHandle::find_by_accessible_label(&app, "Enter a name.")
            .next()
            .unwrap();
        let scroller = ElementHandle::find_by_element_type_name(&app, "Flickable")
            .next()
            .unwrap();
        app.window().set_size(slint::LogicalSize::new(420.0, 500.0));
        app.set_keyboard_height(300.0);
        wait(50).await;
        let viewport_bottom = scroller.absolute_position().y + scroller.size().height;
        for (label, element) in [("Name", name), ("Enter a name.", error)] {
            assert!(
                element.absolute_position().y + element.size().height <= viewport_bottom + 1.0,
                "{label} must remain above the IME"
            );
        }

        // Return on the focused added row opens its member sheet. Removal then
        // focuses the next valid row, which also opens with Return.
        let management = ManagementApp::new();
        management.app.invoke_show_add_member();
        click(&button(&management.app, "Add Cy to Second"));
        wait(50).await;
        assert_eq!(management.app.get_focus_target(), management.cy.to_string());
        key(&management.app);
        wait(50).await;
        assert_eq!(management.app.get_sheet(), "member");
        assert_eq!(
            management.app.get_selected_member().id,
            management.cy.to_string()
        );

        click(&button(&management.app, "Remove Cy from Second"));
        wait(50).await;
        assert_eq!(management.app.get_focus_target(), management.bo.to_string());
        key(&management.app);
        wait(50).await;
        assert_eq!(management.app.get_sheet(), "member");
        assert_eq!(
            management.app.get_selected_member().id,
            management.bo.to_string()
        );

        // Disabled blank actions are either unreachable or surface validation;
        // direct submission always surfaces the required error.
        management.app.invoke_close_sheet();
        management.dispatch(Event::Navigate(
            borrowchecker_core::domain::Screen::GroupNew,
        ));
        management.dispatch(Event::SetNewGroupName(String::new()));
        wait(50).await;
        management.app.invoke_request_focus("group-name".into());
        management.app.invoke_request_focus("create-group".into());
        key(&management.app);
        if management.app.get_new_group_name_error().is_empty() {
            assert_eq!(
                button(&management.app, "Create group").accessible_enabled(),
                Some(false)
            );
            management.app.invoke_create_group_clicked();
        }
        assert_label(&management.app, "Enter a group name.");

        management.dispatch(Event::Navigate(
            borrowchecker_core::domain::Screen::GroupSettings,
        ));
        click(&button(&management.app, "Rename"));
        management.app.invoke_rename_value_changed("".into());
        wait(50).await;
        management.app.invoke_request_focus("rename-name".into());
        management.app.invoke_request_focus("rename-save".into());
        key(&management.app);
        assert_eq!(management.app.get_sheet(), "");
        assert!(management.app.get_rename_editor_open());
        if management.app.get_settings_rename_error().is_empty() {
            assert_eq!(
                button(&management.app, "Save").accessible_enabled(),
                Some(false)
            );
            management
                .app
                .invoke_rename_submitted(management.second.to_string().into(), "".into());
        }
        assert_label(&management.app, "Enter a group name.");
        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    slint::run_event_loop().unwrap();
}
