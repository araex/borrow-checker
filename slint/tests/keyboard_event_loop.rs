#![cfg(debug_assertions)]

use std::cell::{Cell, RefCell};
use std::future::poll_fn;
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::Duration;

use borrowchecker_core::domain::Screen;
use borrowchecker_core::{Event, Model};
use borrowchecker_slint::{AppWindow, FormContext, SharedCore, SharedStorage, testing};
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
    storage: SharedStorage,
    second: Uuid,
    bo: Uuid,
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
        // Group "Second" with creator Ana and staged member Bo, created
        // through the core's atomic creation flow.
        for event in [
            Event::SetNewGroupName("Second".to_string()),
            Event::SetCreatorName("Ana".to_string()),
            Event::StageNewPerson {
                name: "Bo".to_string(),
            },
            Event::CreateGroup,
        ] {
            testing::dispatch(&app, &core, &storage, event, context.as_ref());
        }
        let second = core.borrow().view().groups.last().unwrap().id;
        let bo = core
            .borrow()
            .view()
            .members
            .iter()
            .find(|member| member.display_name == "Bo")
            .unwrap()
            .id;
        testing::wire(&app, &core, &storage, &context);
        testing::dispatch(
            &app,
            &core,
            &storage,
            Event::Navigate(Screen::GroupSettings),
            context.as_ref(),
        );
        Self {
            app,
            core,
            context,
            storage,
            second,
            bo,
        }
    }

    fn dispatch(&self, event: Event) {
        testing::dispatch(
            &self.app,
            &self.core,
            &self.storage,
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
        // "Add member" opens the name dialog directly — no intermediate step.
        assert_eq!(management.app.get_sheet(), "add-member");
        assert!(management.app.get_add_person_editor_open());
        // Add a new group-local member through the settings add-person flow.
        management.app.invoke_add_person_name_changed("Cy".into());
        management.app.invoke_add_person_submitted("Cy".into());
        wait(50).await;
        let cy = management
            .core
            .borrow()
            .view()
            .members
            .iter()
            .find(|member| member.display_name == "Cy")
            .unwrap()
            .id;
        assert_eq!(management.app.get_focus_target(), cy.to_string());
        key(&management.app);
        wait(50).await;
        assert_eq!(management.app.get_sheet(), "member");
        assert_eq!(management.app.get_selected_member().id, cy.to_string());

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
        management.dispatch(Event::Navigate(Screen::GroupNew));
        management.dispatch(Event::SetNewGroupName(String::new()));
        management.dispatch(Event::SetCreatorName(String::new()));
        wait(50).await;
        management.app.invoke_request_focus("group-name".into());
        management.app.invoke_request_focus("create-group".into());
        key(&management.app);
        // Return submits the focused group-name field; with an empty name the
        // validation error must surface, not be swallowed.
        assert_eq!(
            management.app.get_new_group_name_error(),
            "Enter a group name.",
            "empty group name must surface the validation error"
        );
        // The Create group button is disabled while the name is empty.
        assert_eq!(
            button(&management.app, "Create group").accessible_enabled(),
            Some(false),
            "Create group must be disabled while the name is empty"
        );
        assert_label(&management.app, "Enter a group name.");

        management.dispatch(Event::Navigate(Screen::GroupSettings));
        click(&button(&management.app, "Rename"));
        management.app.invoke_rename_value_changed("".into());
        wait(50).await;
        management.app.invoke_request_focus("rename-name".into());
        management.app.invoke_request_focus("rename-save".into());
        key(&management.app);
        assert_eq!(management.app.get_sheet(), "");
        assert!(management.app.get_rename_editor_open());
        // Return on the disabled Save button submits nothing: no validation
        // error has surfaced yet.
        assert_eq!(
            management.app.get_settings_rename_error(),
            "",
            "Return on the disabled Save button must not submit the rename"
        );
        // The Save button itself is disabled while the value is empty.
        assert_eq!(
            button(&management.app, "Save").accessible_enabled(),
            Some(false),
            "Save must be disabled while the rename value is empty"
        );
        // Direct submission always surfaces the required error.
        management
            .app
            .invoke_rename_submitted(management.second.to_string().into(), "".into());
        assert_eq!(
            management.app.get_settings_rename_error(),
            "Enter a group name.",
            "direct submission of an empty rename must surface the error"
        );
        assert_label(&management.app, "Enter a group name.");
        slint::quit_event_loop().unwrap();
    })
    .unwrap();
    slint::run_event_loop().unwrap();
}
