use std::collections::BTreeSet;

use bigdecimal::BigDecimal;
use chrono::Utc;
use crux_core::Core;
use uuid::Uuid;

use crate::domain::{
    Dispute, DomainEvent, EventEnvelope, Expense, Ledger, NavTab, Ratio, Settlement, Split,
    SplitKind, SplitMode, StagedPerson,
};
use crate::{
    BorrowChecker, DeferredNavigation, DraftImpactField, Effect, Entity, Event, LedgerData,
    ManagementOperationKind, Model, PersistOperation, RemoveBlockReason, SaveFailure, SaveOutcome,
    SaveStaging, SaveState, Screen, ViewModel, avatar_color_index, remove_block_reason,
    remove_block_reason_copy,
};

struct Harness(Core<BorrowChecker>);

impl Harness {
    fn new() -> Self {
        Self(Core::new())
    }

    fn with_model(model: Model) -> Self {
        Self(Core::new_with(BorrowChecker, model))
    }

    fn view(&self) -> ViewModel {
        self.0.view()
    }

    fn raw(&self, event: Event) -> Vec<Effect> {
        self.0.process_event(event)
    }

    fn history(&self, entries: Vec<crate::domain::EventEnvelope>) {
        let generation = self
            .raw(Event::LoadHistory)
            .into_iter()
            .find_map(|effect| match effect {
                Effect::ReadHistory(operation) => Some(operation.operation.generation),
                _ => None,
            })
            .expect("history read while idle");
        self.raw(Event::HistoryLoaded {
            generation,
            entries,
        });
    }

    fn ok(&self, event: Event) -> Vec<Effect> {
        let effects = self.raw(event);
        let acknowledgments: Vec<(Uuid, u64, u64)> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Persist(operation) => Some((
                    operation.operation.change_id,
                    operation.operation.model.version,
                    operation.operation.attempt_id,
                )),
                _ => None,
            })
            .collect();
        for (change_id, version, attempt_id) in acknowledgments {
            self.raw(Event::SaveSucceeded {
                change_id,
                version,
                attempt_id,
            });
        }
        effects
    }

    fn operation(&self, event: Event) -> PersistOperation {
        let operations = persist_operations(self.raw(event));
        assert_eq!(
            operations.len(),
            1,
            "expected exactly one persist operation"
        );
        operations.into_iter().next().unwrap()
    }

    fn ack(&self, operation: &PersistOperation) -> Vec<Effect> {
        let attempt_id = self.view().save_attempt_id.unwrap_or(operation.attempt_id);
        self.raw(Event::SaveSucceeded {
            change_id: operation.change_id,
            version: operation.model.version,
            attempt_id,
        })
    }

    fn fail(&self, operation: &PersistOperation) {
        let attempt_id = self.view().save_attempt_id.unwrap_or(operation.attempt_id);
        self.raw(Event::SaveFailed {
            operation: operation.clone(),
            failure: SaveFailure::Corrupt,
            attempt_id,
        });
    }
}

fn persist_operations(effects: Vec<Effect>) -> Vec<PersistOperation> {
    effects
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Persist(operation) => Some(operation.operation),
            _ => None,
        })
        .collect()
}

fn notice_messages(effects: Vec<Effect>) -> Vec<String> {
    effects
        .into_iter()
        .filter_map(|effect| match effect {
            Effect::Notify(operation) => Some(operation.operation.message),
            _ => None,
        })
        .collect()
}

fn entity_id(vm: &ViewModel, name: &str) -> Uuid {
    vm.entities
        .iter()
        .find(|entity| entity.display_name == name)
        .unwrap_or_else(|| panic!("missing entity {name}"))
        .id
}

fn setup_group(names: &[&str]) -> Harness {
    let harness = Harness::new();
    for name in names {
        harness.ok(Event::AddEntity {
            display_name: (*name).to_string(),
        });
    }
    let ids: Vec<Uuid> = names
        .iter()
        .map(|name| entity_id(&harness.view(), name))
        .collect();
    harness.ok(Event::SetNewGroupName("Lisbon".to_string()));
    for id in ids {
        harness.ok(Event::ToggleNewGroupMember { id, checked: true });
    }
    harness.ok(Event::CreateGroup);
    harness
}

fn add_expense(harness: &Harness, description: &str, amount: &str) {
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftDescription(description.to_string()));
    harness.ok(Event::SetDraftAmount(amount.to_string()));
    harness.ok(Event::SubmitExpense);
}

fn assert_same_frozen_change(actual: &PersistOperation, expected: &PersistOperation) {
    assert_eq!(actual.change_id, expected.change_id);
    assert_eq!(actual.expected_version, expected.expected_version);
    assert_eq!(actual.model, expected.model);
    assert_eq!(actual.events, expected.events);
    assert_eq!(actual.staging, expected.staging);
}

fn expense(ledger_id: Uuid, payer: Uuid, split_ids: &[Uuid]) -> Expense {
    let ratio = Ratio::equal_share(split_ids.len().max(1)).unwrap();
    Expense {
        id: Uuid::new_v4(),
        ledger_id,
        description: "reference".to_string(),
        paid_by: payer,
        amount: BigDecimal::from(0),
        currency: "EUR".to_string(),
        datetime: Utc::now(),
        splits: split_ids
            .iter()
            .map(|entity_id| Split {
                entity_id: *entity_id,
                kind: SplitKind::Ratio(ratio.clone()),
            })
            .collect(),
        split_mode: SplitMode::Equal,
    }
}

fn settlement(ledger_id: Uuid, from: Uuid, to: Uuid) -> Settlement {
    Settlement {
        id: Uuid::new_v4(),
        ledger_id,
        from,
        to,
        amount: BigDecimal::from(0),
        currency: "EUR".to_string(),
        datetime: Utc::now(),
    }
}

fn pure_model() -> (Model, Uuid, Uuid, Uuid, Uuid, Uuid) {
    let ana = Uuid::new_v4();
    let bo = Uuid::new_v4();
    let cy = Uuid::new_v4();
    let ledger_id = Uuid::new_v4();
    let other_ledger_id = Uuid::new_v4();
    let mut model = Model {
        entities: vec![
            Entity {
                id: ana,
                display_name: "Ana".to_string(),
                removed: false,
            },
            Entity {
                id: bo,
                display_name: "Bo".to_string(),
                removed: false,
            },
            Entity {
                id: cy,
                display_name: "Cy".to_string(),
                removed: false,
            },
        ],
        ledgers: vec![
            Ledger {
                id: ledger_id,
                display_name: "Lisbon".to_string(),
                participants: vec![ana, bo],
            },
            Ledger {
                id: other_ledger_id,
                display_name: "Other".to_string(),
                participants: vec![bo],
            },
        ],
        ..Model::default()
    };
    model.session.selected_entity = Some(ana);
    model.session.current_ledger = Some(ledger_id);
    model.session.records_loaded_for = Some(ledger_id);
    (model, ana, bo, cy, ledger_id, other_ledger_id)
}

#[test]
fn group_management_screens_stay_in_groups_nav() {
    let harness = setup_group(&["Ana"]);
    let ana = entity_id(&harness.view(), "Ana");
    harness.ok(Event::Navigate(Screen::GroupNew));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupNew);
    assert_eq!(vm.nav, Some(NavTab::Groups));
    let self_option = vm
        .group_new
        .participants
        .iter()
        .find(|participant| participant.id == ana)
        .unwrap();
    assert!(self_option.checked && self_option.locked && self_option.is_self);
    assert_eq!(self_option.label, "Ana (you)");
    assert_eq!(self_option.color_index, avatar_color_index("Ana"));

    harness.ok(Event::Navigate(Screen::GroupSettings));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupSettings);
    assert_eq!(vm.nav, Some(NavTab::Groups));
}

#[test]
fn new_group_draft_is_transient_self_locked_editable_and_resumable() {
    let harness = setup_group(&["Ana", "Bo"]);
    let ana = entity_id(&harness.view(), "Ana");
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("  Weekend  ".to_string()));
    harness.ok(Event::StageNewPerson {
        name: " Cy ".to_string(),
    });
    harness.ok(Event::StageNewPerson {
        name: "Dee".to_string(),
    });
    let staged = harness.view().group_new.staged_people.clone();
    let cy = staged[0].temp_id;
    let dee = staged[1].temp_id;
    harness.ok(Event::ToggleStagedPerson {
        temp_id: cy,
        checked: false,
    });
    harness.ok(Event::EditStagedPerson {
        temp_id: dee,
        name: "  Dee Edited  ".to_string(),
    });
    harness.ok(Event::ToggleNewGroupMember {
        id: ana,
        checked: false,
    });

    let vm = harness.view();
    assert_eq!(vm.group_new.name, "  Weekend  ");
    assert!(!vm.group_new.staged_people[0].checked);
    assert!(vm.group_new.staged_people[1].checked);
    assert_eq!(vm.group_new.staged_people[1].temp_id, dee);
    assert_eq!(vm.group_new.staged_people[1].display_name, "Dee Edited");
    assert!(vm.group_new.participants[0].checked);
    assert!(vm.group_new.participants[0].locked);
    assert!(vm.group_new.has_meaningful_draft);
    assert_eq!(vm.group_new.action_label, "Resume new group");
    assert_eq!(
        vm.group_new.staged_people[1].edit_label,
        "Edit name for Dee Edited"
    );

    // An unrelated session save contains neither the draft nor its temp IDs.
    let unrelated = harness.operation(Event::SelectEntity(ana));
    let json = serde_json::to_string(&unrelated.model).unwrap();
    assert!(!json.contains("\"new_ledger\""));
    assert!(!json.contains("Weekend"));
    assert!(!json.contains("Dee Edited"));
    assert!(!json.contains(&cy.to_string()));
    assert!(!json.contains(&dee.to_string()));
    let restored: Model = serde_json::from_str(&json).unwrap();
    assert!(restored.session.new_ledger.staged_people.is_empty());
    assert!(restored.session.new_ledger.participants.is_empty());
    harness.ack(&unrelated);

    harness.ok(Event::Navigate(Screen::GroupDetail));
    harness.ok(Event::ResumeGroupDraft);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupNew);
    assert_eq!(vm.group_new.name, "  Weekend  ");
    assert_eq!(vm.group_new.staged_people.len(), 2);
    assert!(!vm.group_new.staged_people[0].checked);

    harness.ok(Event::DiscardGroupDraft);
    let vm = harness.view();
    assert!(vm.group_new.name.is_empty());
    assert!(vm.group_new.staged_people.is_empty());
    assert!(!vm.group_new.has_meaningful_draft);
    assert_eq!(vm.group_new.action_label, "New group");
}

#[test]
fn creation_builds_one_ordered_batch_and_publishes_only_on_matching_ack() {
    let harness = setup_group(&["Ana", "Bo"]);
    add_expense(&harness, "Old group expense", "12");
    let ana = entity_id(&harness.view(), "Ana");
    let bo = entity_id(&harness.view(), "Bo");
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("New group".to_string()));
    harness.ok(Event::ToggleNewGroupMember {
        id: bo,
        checked: true,
    });
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    harness.ok(Event::StageNewPerson {
        name: "Dee".to_string(),
    });
    let temp_ids: Vec<Uuid> = harness
        .view()
        .group_new
        .staged_people
        .iter()
        .map(|person| person.temp_id)
        .collect();

    let operation = harness.operation(Event::CreateGroup);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupNew);
    assert_eq!(vm.ledgers.len(), 1);
    assert_eq!(vm.entities.len(), 2);
    assert_eq!(vm.group_new.staged_people.len(), 2);
    assert_eq!(operation.staging, SaveStaging::Staged);
    assert_eq!(operation.events.len(), 3);
    assert_eq!(operation.events[0].event_type, "entity.added");
    assert_eq!(operation.events[1].event_type, "entity.added");
    assert_eq!(operation.events[2].event_type, "ledger.created");
    let envelope_ids: BTreeSet<Uuid> = operation.events.iter().map(|event| event.id).collect();
    assert_eq!(envelope_ids.len(), 3);
    assert!(
        operation
            .events
            .iter()
            .all(|event| event.previous.is_empty())
    );

    let created = match &operation.events[2].payload {
        crate::domain::DomainEvent::LedgerCreated { ledger } => ledger.clone(),
        other => panic!("unexpected final event: {other:?}"),
    };
    let new_people: Vec<Entity> = operation.events[..2]
        .iter()
        .map(|event| match &event.payload {
            crate::domain::DomainEvent::EntityAdded { entity } => entity.clone(),
            other => panic!("unexpected creation event: {other:?}"),
        })
        .collect();
    assert_eq!(new_people[0].display_name, "Cy");
    assert_eq!(new_people[1].display_name, "Dee");
    assert!(
        new_people
            .iter()
            .all(|entity| !temp_ids.contains(&entity.id))
    );
    assert_eq!(created.participants.len(), 4);
    assert!(created.participants.contains(&ana));
    assert!(created.participants.contains(&bo));
    for (index, entity) in new_people.iter().enumerate() {
        assert!(created.participants.contains(&entity.id));
        assert_eq!(
            operation.model.last_event.get(&entity.id),
            Some(&operation.events[index].id)
        );
    }
    assert_eq!(
        operation.model.last_event.get(&created.id),
        Some(&operation.events[2].id)
    );
    assert_eq!(operation.model.session.current_ledger, Some(created.id));
    assert!(operation.model.expenses.is_empty());
    assert!(operation.model.settlements.is_empty());

    harness.fail(&operation);
    let vm = harness.view();
    assert_eq!(
        vm.save_state,
        SaveState::RetryRequired {
            change_id: operation.change_id,
        }
    );
    assert_eq!(vm.ledgers.len(), 1);
    assert_eq!(vm.entities.len(), 2);
    assert_eq!(vm.group_new.name, "New group");
    assert_eq!(vm.group_new.staged_people.len(), 2);

    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &operation);
    assert_ne!(retry.attempt_id, operation.attempt_id);
    let effects = harness.ack(&retry);
    let messages = notice_messages(effects);
    assert!(
        messages.contains(&"New group was created.".to_string()),
        "{messages:?}"
    );
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert_eq!(vm.ledgers.len(), 2);
    assert_eq!(vm.entities.len(), 4);
    let group = vm.group.unwrap();
    assert_eq!(group.id, created.id);
    assert!(group.expenses.is_empty());
    assert!(vm.group_new.staged_people.is_empty());
    assert_eq!(vm.management_operation, None);

    let duplicate_effects = harness.ack(&retry);
    assert!(notice_messages(duplicate_effects).is_empty());
    assert_eq!(harness.view().entities.len(), 4);
    assert_eq!(harness.view().ledgers.len(), 2);
}

#[test]
fn one_person_creation_succeeds_and_self_cannot_be_deselected() {
    let harness = Harness::new();
    harness.ok(Event::AddEntity {
        display_name: "Ana".to_string(),
    });
    let ana = entity_id(&harness.view(), "Ana");
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("Solo".to_string()));
    harness.ok(Event::ToggleNewGroupMember {
        id: ana,
        checked: false,
    });
    let operation = harness.operation(Event::CreateGroup);
    assert_eq!(operation.events.len(), 1);
    assert_eq!(operation.events[0].event_type, "ledger.created");
    harness.ack(&operation);
    let vm = harness.view();
    let group = vm.group.unwrap();
    assert_eq!(group.participants.len(), 1);
    assert_eq!(group.participants[0].id, ana);

    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("Another".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Ana".to_string(),
    });
    let effects = harness.raw(Event::CreateGroup);
    assert!(persist_operations(effects).is_empty());
    let vm = harness.view();
    assert_eq!(vm.ledgers.len(), 1);
    assert_eq!(
        vm.group_new.person_error.as_deref(),
        Some("Ana already exists. Choose them from the list.")
    );
    assert!(!vm.group_new.can_create);
}

#[test]
fn staged_names_are_trimmed_exact_unique_and_tombstone_aware() {
    let (mut model, ana, _bo, _cy, ledger_id, _other) = pure_model();
    let old = Uuid::new_v4();
    model.entities.push(Entity {
        id: old,
        display_name: "Old".to_string(),
        removed: true,
    });
    let temp_id = Uuid::new_v4();
    let staged = vec![StagedPerson {
        temp_id,
        name: "Staged".to_string(),
        selected: true,
    }];
    use crate::validation::{PersonNameError, validate_staged_person_name};

    assert_eq!(
        validate_staged_person_name(&model, None, &staged, "  ", None),
        Err(PersonNameError::Empty)
    );
    assert_eq!(
        validate_staged_person_name(&model, None, &staged, " Ana ", None)
            .unwrap_err()
            .copy(),
        "Ana already exists. Choose them from the list."
    );
    assert_eq!(
        validate_staged_person_name(&model, Some(ledger_id), &staged, "Ana", None)
            .unwrap_err()
            .copy(),
        "Ana is already in this group."
    );
    assert_eq!(
        validate_staged_person_name(&model, None, &staged, "Old", None)
            .unwrap_err()
            .copy(),
        "Old belonged to a removed person. Choose another name."
    );
    assert_eq!(
        validate_staged_person_name(&model, None, &staged, "Staged", None)
            .unwrap_err()
            .copy(),
        "Staged is already selected."
    );
    assert_eq!(
        validate_staged_person_name(&model, None, &staged, "Staged", Some(temp_id)).unwrap(),
        "Staged"
    );
    assert_eq!(
        validate_staged_person_name(&model, None, &staged, "ana", None).unwrap(),
        "ana",
        "case-distinct names are allowed"
    );
    assert!(model.entities.iter().any(|entity| entity.id == ana));
}

#[test]
fn onboarding_identity_pick_and_create_wait_for_ack_and_retain_input() {
    let harness = Harness::new();
    let created = harness.operation(Event::AddEntity {
        display_name: "Ana".to_string(),
    });
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Onboarding);
    assert!(vm.entities.is_empty());
    assert_eq!(vm.identity_name, "Ana");
    assert_eq!(
        vm.management_operation.unwrap().kind,
        ManagementOperationKind::CreateIdentity
    );
    harness.fail(&created);
    assert_eq!(harness.view().identity_name, "Ana");
    assert!(harness.view().entities.is_empty());
    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &created);
    harness.ack(&retry);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert_eq!(vm.entities.len(), 1);
    assert_eq!(vm.selected_entity, Some(vm.entities[0].id));
    assert!(vm.identity_name.is_empty());

    let ana = vm.entities[0].id;
    harness.ok(Event::ResetUser);
    let selected = harness.operation(Event::SelectEntity(ana));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Onboarding);
    assert_eq!(vm.selected_entity, None);
    assert_eq!(vm.identity_selection, Some(ana));
    harness.fail(&selected);
    assert_eq!(harness.view().identity_selection, Some(ana));
    assert_eq!(harness.view().screen, Screen::Onboarding);
    let retry = harness.operation(Event::RetrySave);
    harness.ack(&retry);
    assert_eq!(harness.view().screen, Screen::GroupDetail);
    assert_eq!(harness.view().selected_entity, Some(ana));
    assert_eq!(harness.view().identity_selection, None);
}

#[test]
fn rename_add_and_remove_are_ack_gated_and_preserve_inputs_on_failure() {
    let harness = setup_group(&["Ana", "Bo"]);
    harness.ok(Event::AddEntity {
        display_name: "Cleo".to_string(),
    });
    let ledger_id = harness.view().ledgers[0].id;
    let cleo = entity_id(&harness.view(), "Cleo");
    harness.ok(Event::Navigate(Screen::GroupSettings));

    let rename = harness.operation(Event::RenameLedger {
        ledger_id,
        new_display_name: "  Renamed  ".to_string(),
    });
    assert_eq!(harness.view().ledgers[0].display_name, "Lisbon");
    assert_eq!(harness.view().group_settings.rename_value, "  Renamed  ");
    harness.fail(&rename);
    assert_eq!(harness.view().ledgers[0].display_name, "Lisbon");
    assert_eq!(harness.view().group_settings.rename_value, "  Renamed  ");
    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &rename);
    let effects = harness.ack(&retry);
    assert!(notice_messages(effects).contains(&"Group renamed to Renamed.".to_string()));
    assert_eq!(harness.view().ledgers[0].display_name, "Renamed");
    assert_eq!(harness.view().group_settings.rename_value, "Renamed");

    let add = harness.operation(Event::AddLedgerParticipant {
        ledger_id,
        entity_id: cleo,
    });
    assert!(
        !harness
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );
    harness.fail(&add);
    assert!(
        !harness
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );
    let retry = harness.operation(Event::RetrySave);
    let effects = harness.ack(&retry);
    assert!(notice_messages(effects).contains(&"Cleo was added to Renamed.".to_string()));
    assert!(
        harness
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );

    let remove = harness.operation(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: cleo,
    });
    assert!(
        harness
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );
    harness.fail(&remove);
    assert!(
        harness
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );
    let retry = harness.operation(Event::RetrySave);
    let effects = harness.ack(&retry);
    assert!(notice_messages(effects).contains(&"Cleo was removed from Renamed.".to_string()));
    let vm = harness.view();
    assert!(
        !vm.group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );
    assert!(
        vm.group_settings
            .addable_people
            .iter()
            .any(|entity| entity.id == cleo)
    );
}

#[test]
fn add_person_to_group_is_atomic_and_consumes_its_continuation_once() {
    let harness = setup_group(&["Ana", "Bo"]);
    let ana = entity_id(&harness.view(), "Ana");
    let ledger_id = harness.view().ledgers[0].id;
    let before = harness.operation(Event::SelectEntity(ana));
    let prior_group_event = before.model.last_event[&ledger_id];
    harness.ack(&before);
    harness.ok(Event::Navigate(Screen::GroupSettings));

    let operation = harness.operation(Event::AddPersonToGroup {
        ledger_id,
        name: " Cy ".to_string(),
    });
    assert_eq!(operation.events.len(), 2);
    assert_eq!(operation.events[0].event_type, "entity.added");
    assert_eq!(operation.events[1].event_type, "ledger.participant_added");
    assert_ne!(operation.events[0].id, operation.events[1].id);
    assert!(operation.events[0].previous.is_empty());
    assert_eq!(operation.events[1].previous, vec![prior_group_event]);
    let entity_id = match &operation.events[0].payload {
        crate::domain::DomainEvent::EntityAdded { entity } => entity.id,
        other => panic!("unexpected event: {other:?}"),
    };
    assert_eq!(
        operation.model.last_event[&entity_id],
        operation.events[0].id
    );
    assert_eq!(
        operation.model.last_event[&ledger_id],
        operation.events[1].id
    );
    let pending = harness.view().management_operation.unwrap();
    assert_eq!(pending.kind, ManagementOperationKind::AddPersonToGroup);
    assert_eq!(pending.target_id, ledger_id);
    assert_eq!(pending.created_entity_ids, vec![entity_id]);
    assert!(pending.draft_revision > 0);
    assert_eq!(harness.view().entities.len(), 2);
    assert_eq!(harness.view().group_settings.new_person_name, " Cy ");
    assert_eq!(
        harness.view().group_settings.new_person_consequence,
        "This adds Cy to Lisbon. You can add them to other groups later."
    );

    harness.fail(&operation);
    assert_eq!(harness.view().entities.len(), 2);
    assert_eq!(harness.view().group_settings.new_person_name, " Cy ");
    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &operation);
    let effects = harness.ack(&retry);
    assert!(notice_messages(effects).contains(&"Cy was added to Lisbon.".to_string()));
    let vm = harness.view();
    assert_eq!(vm.entities.len(), 3);
    assert!(
        vm.group_settings
            .members
            .iter()
            .any(|member| member.id == entity_id)
    );
    assert!(vm.group_settings.new_person_name.is_empty());
    assert_eq!(vm.management_operation, None);

    let duplicate_effects = harness.ack(&retry);
    assert!(notice_messages(duplicate_effects).is_empty());
    assert_eq!(harness.view().entities.len(), 3);
    assert_eq!(
        harness
            .view()
            .group_settings
            .members
            .iter()
            .filter(|member| member.id == entity_id)
            .count(),
        1
    );
}

#[test]
fn removal_predicate_orders_reasons_and_ignores_other_group_records() {
    let (mut model, ana, bo, _cy, ledger_id, other_ledger_id) = pure_model();
    assert_eq!(
        remove_block_reason(&model, other_ledger_id, bo),
        Some(RemoveBlockReason::GroupNotLoaded)
    );
    assert_eq!(
        remove_block_reason(&model, ledger_id, Uuid::new_v4()),
        Some(RemoveBlockReason::NotActiveMember)
    );
    assert_eq!(
        remove_block_reason(&model, ledger_id, ana),
        Some(RemoveBlockReason::SelfMember)
    );

    model.ledgers[0].participants = vec![bo, bo];
    assert_eq!(
        remove_block_reason(&model, ledger_id, bo),
        Some(RemoveBlockReason::LastActiveMember),
        "active identities, not raw participant IDs, are counted"
    );
    model.ledgers[0].participants = vec![ana, bo];
    model.expenses.push(expense(ledger_id, bo, &[bo]));
    model.session.disputes.push(Dispute {
        expense_id: Uuid::new_v4(),
        ledger_id,
        choices: Vec::new(),
        picked: None,
    });
    assert_eq!(
        remove_block_reason(&model, ledger_id, bo),
        Some(RemoveBlockReason::OpenDispute)
    );
    model.session.disputes.clear();
    assert_eq!(
        remove_block_reason(&model, ledger_id, bo),
        Some(RemoveBlockReason::ExpenseReference),
        "payer references block even at zero balance"
    );
    model.expenses = vec![expense(ledger_id, ana, &[bo])];
    assert_eq!(
        remove_block_reason(&model, ledger_id, bo),
        Some(RemoveBlockReason::ExpenseReference),
        "default/equal split references block"
    );
    model.expenses.clear();
    model.settlements.push(settlement(ledger_id, ana, bo));
    assert_eq!(
        remove_block_reason(&model, ledger_id, bo),
        Some(RemoveBlockReason::SettlementReference)
    );

    model.settlements = vec![settlement(other_ledger_id, ana, bo)];
    model.expenses = vec![expense(other_ledger_id, bo, &[bo])];
    assert_eq!(
        remove_block_reason(&model, ledger_id, bo),
        None,
        "another group's records never block local removal"
    );
}

#[test]
fn removal_command_and_vm_share_typed_reasons_and_readable_copy() {
    let harness = setup_group(&["Ana", "Bo"]);
    add_expense(&harness, "Lunch", "12");
    let ana = entity_id(&harness.view(), "Ana");
    let bo = entity_id(&harness.view(), "Bo");
    let ledger_id = harness.view().ledgers[0].id;
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let vm = harness.view();
    let bo_vm = vm
        .group_settings
        .members
        .iter()
        .find(|member| member.id == bo)
        .unwrap();
    assert_eq!(
        bo_vm.removal_reason,
        Some(RemoveBlockReason::ExpenseReference)
    );
    assert_eq!(
        bo_vm.removal_reason_text.as_deref(),
        Some("Bo is included in an expense in this group.")
    );
    assert_eq!(bo_vm.removal_scope, "This removes Bo from Lisbon only.");
    assert_eq!(bo_vm.manage_label, "Manage Bo");
    assert_eq!(bo_vm.remove_label, "Remove Bo from Lisbon");
    assert!(!bo_vm.can_remove);
    let ana_vm = vm
        .group_settings
        .members
        .iter()
        .find(|member| member.id == ana)
        .unwrap();
    assert_eq!(ana_vm.removal_reason, Some(RemoveBlockReason::SelfMember));
    assert_eq!(
        ana_vm.removal_reason_text.as_deref(),
        Some("You can't remove yourself from this group.")
    );

    let effects = harness.raw(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: bo,
    });
    assert!(persist_operations(effects).is_empty());
    let vm = harness.view();
    assert_eq!(
        vm.remove_rejection.unwrap().reason,
        RemoveBlockReason::ExpenseReference
    );
    assert_eq!(
        vm.error.as_deref(),
        Some("Bo is included in an expense in this group.")
    );
    assert!(
        vm.group_settings
            .members
            .iter()
            .any(|member| member.id == bo)
    );

    let effects = harness.raw(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: ana,
    });
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().remove_rejection.unwrap().reason,
        RemoveBlockReason::SelfMember
    );
    assert_eq!(
        harness.view().error.as_deref(),
        Some("You can't remove yourself from this group.")
    );
    assert_eq!(
        remove_block_reason_copy(RemoveBlockReason::LastActiveMember, "Bo"),
        "A group needs at least one active member."
    );
}

#[test]
fn acknowledged_removal_projects_equal_and_blank_custom_impacts_until_explicit_repair() {
    let harness = setup_group(&["Ana", "Bo", "Cy"]);
    let ana = entity_id(&harness.view(), "Ana");
    let bo = entity_id(&harness.view(), "Bo");
    let ledger_id = harness.view().ledgers[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftPayer(Some(bo)));
    harness.ok(Event::SetDraftDescription("Keep me".to_string()));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::Navigate(Screen::GroupSettings));

    let removal = harness.operation(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: bo,
    });
    assert!(harness.view().editor.draft_impacts.is_empty());
    harness.fail(&removal);
    assert!(harness.view().editor.draft_impacts.is_empty());
    assert_eq!(harness.view().editor.paid_by, Some(bo));
    let retry = harness.operation(Event::RetrySave);
    harness.ack(&retry);

    let vm = harness.view();
    assert!(
        !vm.group_settings
            .members
            .iter()
            .any(|member| member.id == bo)
    );
    assert_eq!(vm.editor.description, "Keep me");
    assert_eq!(vm.editor.amount_text, "12");
    assert_eq!(vm.editor.split_mode, SplitMode::Equal);
    assert_eq!(vm.editor.paid_by, Some(bo));
    assert!(vm.editor.draft_impacts.iter().any(|impact| {
        impact.field == DraftImpactField::Payer
            && impact.entity_id == bo
            && impact.message == "Bo is no longer in this group. Choose another payer."
    }));
    assert!(vm.editor.draft_impacts.iter().any(|impact| {
        impact.field == DraftImpactField::EqualSelection
            && impact.entity_id == bo
            && impact.message == "Bo is no longer in this group. Review the split before saving."
    }));
    assert!(!vm.editor.can_save);
    assert!(
        vm.editor
            .payer_options
            .iter()
            .any(|option| option.id == bo && !option.valid)
    );
    assert!(
        vm.editor
            .equal_participants
            .iter()
            .any(|option| { option.id == bo && option.checked && !option.valid })
    );

    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().editor.error.as_deref(),
        Some("Bo is no longer in this group. Choose another payer.")
    );
    harness.ok(Event::SetDraftPayer(Some(ana)));
    assert_eq!(harness.view().editor.draft_impacts.len(), 2);
    assert!(
        harness
            .view()
            .editor
            .draft_impacts
            .iter()
            .any(|impact| impact.field == DraftImpactField::EqualSelection)
    );
    assert!(
        harness.view().editor.draft_impacts.iter().any(|impact| {
            impact.field == DraftImpactField::CustomShare && impact.entity_id == bo
        }),
        "blank custom rows remain projected in the inactive representation"
    );
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().editor.error.as_deref(),
        Some("Bo is no longer in this group. Review the split before saving.")
    );

    harness.ok(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    assert!(
        harness.view().editor.draft_impacts.is_empty(),
        "explicit deselection in Equal mode repairs both stale representations"
    );
    let submitted = harness.operation(Event::SubmitExpense);
    let saved = submitted.model.expenses.last().unwrap();
    assert_eq!(saved.paid_by, ana);
    assert_eq!(saved.description, "Keep me");
    assert_eq!(saved.amount, BigDecimal::from(12));
    assert_eq!(saved.splits.len(), 2);
    assert!(saved.splits.iter().all(|split| split.entity_id != bo));
    assert!(saved.splits.iter().all(|split| {
        matches!(&split.kind, SplitKind::Ratio(ratio) if ratio == &Ratio::equal_share(2).unwrap())
    }));
    harness.ack(&submitted);
}

#[test]
fn custom_draft_impact_requires_explicit_row_and_share_review() {
    let harness = setup_group(&["Ana", "Bo", "Cy"]);
    let ana = entity_id(&harness.view(), "Ana");
    let bo = entity_id(&harness.view(), "Bo");
    let cy = entity_id(&harness.view(), "Cy");
    let ledger_id = harness.view().ledgers[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftSplitMode(SplitMode::Custom));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::SetCustomShare {
        entity_id: ana,
        input: "6".to_string(),
    });
    harness.ok(Event::SetCustomShare {
        entity_id: bo,
        input: "6".to_string(),
    });
    harness.ok(Event::SetCustomShare {
        entity_id: cy,
        input: String::new(),
    });
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let removal = harness.operation(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: bo,
    });
    harness.ack(&removal);

    let vm = harness.view();
    assert_eq!(vm.editor.draft_impacts.len(), 2);
    assert!(vm.editor.draft_impacts.iter().any(|impact| {
        impact.field == DraftImpactField::EqualSelection && impact.entity_id == bo
    }));
    assert!(
        vm.editor.draft_impacts.iter().any(|impact| {
            impact.field == DraftImpactField::CustomShare && impact.entity_id == bo
        })
    );
    let stale = vm
        .editor
        .custom_shares
        .iter()
        .find(|share| share.entity_id == bo)
        .unwrap();
    assert_eq!(stale.input, "6");
    assert!(!stale.valid);
    assert!(!vm.editor.can_save);

    // Blanking is not silent row removal and cannot bypass membership validation.
    harness.ok(Event::SetCustomShare {
        entity_id: bo,
        input: String::new(),
    });
    assert_eq!(harness.view().editor.draft_impacts.len(), 2);
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    harness.ok(Event::RemoveDraftCustomRow { entity_id: bo });
    assert!(
        harness.view().editor.draft_impacts.is_empty(),
        "explicit row removal in Custom mode repairs both stale representations"
    );

    // The remaining fixed shares are not redistributed implicitly.
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert!(
        harness
            .view()
            .editor
            .error
            .unwrap()
            .contains("Fixed shares add up to 6.00 EUR")
    );
    harness.ok(Event::SetCustomShare {
        entity_id: cy,
        input: "6".to_string(),
    });
    let submitted = harness.operation(Event::SubmitExpense);
    let saved = submitted.model.expenses.last().unwrap();
    assert_eq!(saved.splits.len(), 2);
    assert!(saved.splits.iter().any(|split| split.entity_id == ana));
    assert!(saved.splits.iter().any(|split| split.entity_id == cy));
    assert!(saved.splits.iter().all(|split| split.entity_id != bo));
    harness.ack(&submitted);
}

#[test]
fn meaningful_inactive_custom_rows_block_equal_submission() {
    let harness = setup_group(&["Ana", "Bo", "Cy"]);
    let bo = entity_id(&harness.view(), "Bo");
    let ledger_id = harness.view().ledgers[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    harness.ok(Event::SetCustomShare {
        entity_id: bo,
        input: "6".to_string(),
    });
    assert_eq!(harness.view().editor.split_mode, SplitMode::Equal);
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let removal = harness.operation(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: bo,
    });
    harness.ack(&removal);

    let vm = harness.view();
    assert_eq!(vm.editor.draft_impacts.len(), 1);
    assert_eq!(
        vm.editor.draft_impacts[0].field,
        DraftImpactField::CustomShare
    );
    assert!(!vm.editor.can_save);
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().editor.error.as_deref(),
        Some("Bo is no longer in this group. Review the split before saving.")
    );

    harness.ok(Event::RemoveDraftCustomRow { entity_id: bo });
    assert!(harness.view().editor.draft_impacts.is_empty());
    let submitted = harness.operation(Event::SubmitExpense);
    let saved = submitted.model.expenses.last().unwrap();
    assert_eq!(saved.split_mode, SplitMode::Equal);
    assert!(saved.splits.iter().all(|split| split.entity_id != bo));
    harness.ack(&submitted);
}

#[test]
fn draft_impacts_are_scoped_to_the_matching_group() {
    let (mut model, _ana, bo, _cy, ledger_id, other_ledger_id) = pure_model();
    model.ledgers[0].participants.retain(|id| *id != bo);
    model.session.draft_ledger = Some(other_ledger_id);
    model.session.draft.paid_by = Some(bo);
    model.session.draft.split_among = vec![bo];
    model.session.current_ledger = Some(ledger_id);
    let vm = crate::view::build(&model);
    assert!(vm.editor.draft_impacts.is_empty());
}

#[test]
fn dispute_blocks_removal_but_rename_and_add_remain_available() {
    let harness = setup_group(&["Ana", "Bo"]);
    harness.ok(Event::AddEntity {
        display_name: "Cleo".to_string(),
    });
    let bo = entity_id(&harness.view(), "Bo");
    let cleo = entity_id(&harness.view(), "Cleo");
    let ledger_id = harness.view().ledgers[0].id;
    add_expense(&harness, "Lunch", "12");
    harness.ok(Event::InjectTestDispute);
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let vm = harness.view();
    assert_eq!(
        vm.group_settings
            .members
            .iter()
            .find(|member| member.id == bo)
            .unwrap()
            .removal_reason,
        Some(RemoveBlockReason::OpenDispute)
    );
    let effects = harness.raw(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: bo,
    });
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().remove_rejection.unwrap().reason,
        RemoveBlockReason::OpenDispute
    );
    assert_eq!(
        harness.view().error.as_deref(),
        Some("Resolve the open conflict before removing members.")
    );

    let rename = harness.operation(Event::RenameLedger {
        ledger_id,
        new_display_name: "Still editable".to_string(),
    });
    harness.ack(&rename);
    assert_eq!(harness.view().ledgers[0].display_name, "Still editable");
    let add = harness.operation(Event::AddLedgerParticipant {
        ledger_id,
        entity_id: cleo,
    });
    harness.ack(&add);
    assert!(
        harness
            .view()
            .group_settings
            .members
            .iter()
            .any(|member| member.id == cleo)
    );
    assert_eq!(harness.view().disputes.len(), 1);
}

#[test]
fn management_vm_projects_addable_past_members_and_group_copy() {
    let (mut model, ana, bo, _cy, ledger_id, _other) = pure_model();
    let old = Uuid::new_v4();
    model.entities.push(Entity {
        id: old,
        display_name: "Old".to_string(),
        removed: true,
    });
    model.ledgers[0].participants = vec![ana, old];
    model.session.current_ledger = Some(ledger_id);
    let vm = crate::view::build(&model);
    assert_eq!(vm.group_chooser_label, "Choose group: Lisbon");
    assert_eq!(vm.group_settings_label, "Group settings for Lisbon. Ana.");
    assert_eq!(vm.groups_sheet_title, "Groups");
    assert_eq!(vm.loading_group_label, "Loading group…");
    assert_eq!(vm.retry_group_load_label, "Retry group load");
    assert_eq!(vm.ledgers[0].accessible_label, "Current group: Lisbon");
    assert_eq!(vm.ledgers[0].detail_label, "Lisbon. Ana.");
    assert_eq!(vm.group_settings.members.len(), 1);
    assert!(vm.group_settings.can_rename);
    assert!(!vm.group_settings.can_save_rename);
    assert!(vm.group_settings.members[0].is_self);
    let addable = vm
        .group_settings
        .addable_people
        .iter()
        .find(|entity| entity.id == bo)
        .unwrap();
    assert_eq!(addable.action_label, "Add Bo to Lisbon");
    assert_eq!(vm.group_settings.past_members.len(), 1);
    assert_eq!(vm.group_settings.past_members[0].id, old);
    assert!(vm.group_settings.past_members[0].removed);
}

#[test]
fn duplicate_group_names_are_advisory_and_never_block_creation() {
    let harness = setup_group(&["Ana"]);
    let existing = harness.view().ledgers[0].id;
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("  Lisbon  ".to_string()));
    let vm = harness.view();
    let duplicate = vm.group_new.duplicate_group.unwrap();
    assert_eq!(duplicate.message, "A group named Lisbon already exists.");
    assert_eq!(duplicate.open_existing_group, Some(existing));
    assert_eq!(duplicate.matches.len(), 1);
    assert!(vm.group_new.can_create, "duplicate names are advisory only");

    let operation = harness.operation(Event::CreateGroup);
    harness.ack(&operation);
    let vm = harness.view();
    assert_eq!(vm.ledgers.len(), 2);
    assert!(
        vm.ledgers
            .iter()
            .all(|ledger| ledger.display_name == "Lisbon")
    );
    assert_ne!(vm.ledgers[0].id, vm.ledgers[1].id);
    assert!(
        vm.ledgers
            .iter()
            .all(|ledger| !ledger.member_summary.is_empty())
    );
    harness.history(operation.events.clone());
    let current = harness
        .view()
        .ledgers
        .into_iter()
        .find(|ledger| ledger.is_current)
        .unwrap();
    assert!(current.creation_detail.unwrap().ends_with(" UTC"));
}

#[test]
fn verified_creation_with_newer_version_reconciles_before_publication() {
    let harness = setup_group(&["Ana", "Bo"]);
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("Candidate".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    let operation = harness.operation(Event::CreateGroup);
    let created_id = operation.model.session.current_ledger.unwrap();
    let newer_version = operation.model.version + 1;
    let attempt_id = harness.view().save_attempt_id.unwrap();
    harness.raw(Event::SaveUnknown {
        operation: operation.clone(),
        attempt_id,
    });
    let lookup = harness
        .raw(Event::CheckSaveOutcome {
            change_id: operation.change_id,
        })
        .into_iter()
        .find_map(|effect| match effect {
            Effect::LookupChange(request) => Some(request.operation),
            _ => None,
        })
        .unwrap();
    let reload = harness
        .raw(Event::SaveOutcomeChecked {
            change_id: operation.change_id,
            outcome: SaveOutcome::Committed,
            storage_version: newer_version,
            attempt_id: lookup.attempt_id,
        })
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReloadModel(request) => Some(request.operation),
            _ => None,
        })
        .unwrap();

    let mut loaded = operation.model.clone();
    loaded.version = newer_version;
    loaded
        .ledgers
        .iter_mut()
        .find(|ledger| ledger.id == created_id)
        .unwrap()
        .display_name = "Authoritative name".to_string();
    let newer_entity = Entity {
        id: Uuid::new_v4(),
        display_name: "Newer".to_string(),
        removed: false,
    };
    loaded.entities.push(newer_entity.clone());
    harness.raw(Event::Reconciled(Box::new(loaded), reload.attempt_id));

    let vm = harness.view();
    assert_eq!(vm.save_state, SaveState::Idle);
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert_eq!(vm.group.unwrap().id, created_id);
    assert_eq!(
        vm.ledgers
            .iter()
            .find(|ledger| ledger.id == created_id)
            .unwrap()
            .display_name,
        "Authoritative name"
    );
    assert!(
        vm.entities
            .iter()
            .any(|entity| entity.id == newer_entity.id)
    );
    assert!(vm.group_new.staged_people.is_empty());
    assert_eq!(vm.management_operation, None);
}

#[test]
fn settings_review_back_and_acknowledged_resolution_restore_settings() {
    let harness = setup_group(&["Ana", "Bo"]);
    add_expense(&harness, "Lunch", "12");
    let expense_id = harness.view().group.unwrap().expenses[0].id;
    harness.ok(Event::Navigate(Screen::GroupSettings));
    harness.ok(Event::InjectTestDispute);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Dispute);
    assert_eq!(vm.dispute_return_screen, Some(Screen::GroupSettings));

    // Back leaves the dispute unresolved and restores the originating screen.
    harness.ok(Event::Navigate(Screen::GroupSettings));
    assert_eq!(harness.view().screen, Screen::GroupSettings);
    assert_eq!(harness.view().disputes.len(), 1);
    assert_eq!(harness.view().dispute_return_screen, None);

    harness.ok(Event::OpenDisputeReview(expense_id));
    let review = harness.view().dispute_review.unwrap();
    let version_id = review.choices[1].version_id;
    harness.ok(Event::PickDisputeVersion {
        expense_id,
        version_id,
    });
    let resolution = harness.operation(Event::ResolveKeepVersion {
        expense_id,
        version_id,
    });
    harness.ack(&resolution);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupSettings);
    assert!(vm.disputes.is_empty());
    assert_eq!(vm.dispute_return_screen, None);
}

#[test]
fn mode_switch_preserves_impacted_values_in_both_directions() {
    for initial_mode in [SplitMode::Custom, SplitMode::Equal] {
        let harness = setup_group(&["Ana", "Bo", "Cy"]);
        let ana = entity_id(&harness.view(), "Ana");
        let bo = entity_id(&harness.view(), "Bo");
        let ledger_id = harness.view().ledgers[0].id;
        harness.ok(Event::OpenExpenseForm(None));
        harness.ok(Event::SetDraftAmount("12".to_string()));
        if initial_mode == SplitMode::Custom {
            harness.ok(Event::SetDraftSplitMode(SplitMode::Custom));
        }
        harness.ok(Event::SetCustomShare {
            entity_id: ana,
            input: "6".to_string(),
        });
        harness.ok(Event::SetCustomShare {
            entity_id: bo,
            input: "6".to_string(),
        });
        harness.ok(Event::Navigate(Screen::GroupSettings));
        let removal = harness.operation(Event::RemoveLedgerParticipant {
            ledger_id,
            entity_id: bo,
        });
        harness.ack(&removal);
        let before = harness.view().editor.clone();
        assert!(!before.draft_impacts.is_empty());

        let destination = if initial_mode == SplitMode::Custom {
            SplitMode::Equal
        } else {
            SplitMode::Custom
        };
        harness.ok(Event::SetDraftSplitMode(destination));
        let switched = harness.view().editor;
        assert_eq!(switched.split_mode, destination);
        assert_eq!(switched.paid_by, before.paid_by);
        assert_eq!(switched.custom_shares, before.custom_shares);
        assert_eq!(switched.equal_participants, before.equal_participants);
        assert_eq!(switched.draft_impacts, before.draft_impacts);
        assert!(!switched.can_save);

        // Explicit repairs work in the active mode and only then conversion opens.
        harness.ok(Event::SetDraftPayer(Some(ana)));
        harness.ok(Event::ToggleDraftParticipant {
            id: bo,
            checked: false,
        });
        harness.ok(Event::RemoveDraftCustomRow { entity_id: bo });
        assert!(harness.view().editor.draft_impacts.is_empty());
        harness.ok(Event::SetDraftSplitMode(destination));
        assert_eq!(harness.view().editor.split_mode, destination);
    }
}

#[test]
fn submit_rejects_a_draft_from_another_group_without_mutating_it() {
    let harness = setup_group(&["Ana", "Bo"]);
    let first = harness.view().ledgers[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftDescription("Draft A".to_string()));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    let before = harness.view().editor.clone();
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("B".to_string()));
    harness.ok(Event::CreateGroup);
    let second = harness.view().group.unwrap().id;
    assert_ne!(first, second);

    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    let vm = harness.view();
    assert_eq!(
        vm.error.as_deref(),
        Some("This draft belongs to another group. Return to that group before saving.")
    );
    assert_eq!(vm.editor.description, before.description);
    assert_eq!(vm.editor.amount_text, before.amount_text);
    assert_eq!(vm.editor.paid_by, before.paid_by);
    assert_eq!(vm.editor.custom_shares, before.custom_shares);
    assert!(vm.group.unwrap().expenses.is_empty());

    // Returning to A resumes the exact preserved draft.
    let effects = harness.raw(Event::SwitchLedger(first));
    let generation = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReadLedger(operation) => Some(operation.operation.generation),
            _ => None,
        })
        .unwrap();
    let effects = harness.raw(Event::LedgerLoaded {
        ledger_id: first,
        generation,
        data: LedgerData {
            expenses: Vec::new(),
            settlements: Vec::new(),
        },
    });
    let selection_save = persist_operations(effects).remove(0);
    harness.ack(&selection_save);
    harness.ok(Event::ResumeDraft);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Editor);
    assert_eq!(vm.editor.description, before.description);
    assert_eq!(vm.editor.amount_text, before.amount_text);
    assert_eq!(vm.editor.paid_by, before.paid_by);
}

#[test]
fn history_refreshes_only_after_ack_and_rejects_stale_generations() {
    let harness = setup_group(&["Ana", "Bo"]);
    let ledger_id = harness.view().ledgers[0].id;
    let stale_generation = harness
        .raw(Event::LoadHistory)
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReadHistory(operation) => Some(operation.operation.generation),
            _ => None,
        })
        .unwrap();
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let effects = harness.raw(Event::AddPersonToGroup {
        ledger_id,
        name: "Cy".to_string(),
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ReadHistory(_))),
        "domain changes do not request history before acknowledgment"
    );
    let operation = persist_operations(effects).remove(0);
    assert!(
        !harness
            .raw(Event::LoadHistory)
            .iter()
            .any(|effect| matches!(effect, Effect::ReadHistory(_))),
        "history cannot be requested while a save is unresolved"
    );
    harness.raw(Event::HistoryLoaded {
        generation: stale_generation,
        entries: operation.events.clone(),
    });
    assert!(harness.view().group.unwrap().activity.is_empty());

    let effects = harness.ack(&operation);
    let fresh_generation = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReadHistory(operation) => Some(operation.operation.generation),
            _ => None,
        })
        .expect("acknowledgment refreshes history");
    assert!(fresh_generation > stale_generation);
    harness.raw(Event::HistoryLoaded {
        generation: stale_generation,
        entries: Vec::new(),
    });
    assert!(harness.view().group.unwrap().activity.is_empty());
    harness.raw(Event::HistoryLoaded {
        generation: fresh_generation,
        entries: operation.events.clone(),
    });
    let activity = &harness.view().group.unwrap().activity;
    assert_eq!(activity.len(), 1);
    assert_eq!(activity[0].verb, "member added");
    assert_eq!(activity[0].summary, "Cy");
    harness.raw(Event::HistoryLoaded {
        generation: stale_generation,
        entries: Vec::new(),
    });
    assert_eq!(
        harness.view().group.unwrap().activity.len(),
        1,
        "a delayed response cannot overwrite refreshed history"
    );
}

#[test]
fn resolving_last_dispute_in_b_returns_to_b_settings_with_a_pending() {
    let harness = setup_group(&["Ana", "Bo"]);
    let bo = entity_id(&harness.view(), "Bo");
    add_expense(&harness, "Expense A", "10");
    harness.ok(Event::InjectTestDispute);
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("B".to_string()));
    harness.ok(Event::ToggleNewGroupMember {
        id: bo,
        checked: true,
    });
    harness.ok(Event::CreateGroup);
    let ledger_b = harness.view().group.unwrap().id;
    add_expense(&harness, "Expense B", "12");
    let expense_b = harness.view().group.unwrap().expenses[0].id;
    harness.ok(Event::InjectTestDispute);
    harness.ok(Event::Navigate(Screen::GroupSettings));
    harness.ok(Event::OpenDisputeReview(expense_b));
    assert_eq!(
        harness.view().disputes.len(),
        1,
        "the VM is scoped to B; A remains outside this projection"
    );

    let review = harness.view().dispute_review.unwrap();
    let version_id = review.choices[1].version_id;
    harness.ok(Event::PickDisputeVersion {
        expense_id: expense_b,
        version_id,
    });
    let resolution = harness.operation(Event::ResolveKeepVersion {
        expense_id: expense_b,
        version_id,
    });
    assert_eq!(resolution.model.session.screen, Screen::GroupSettings);
    assert_eq!(resolution.model.session.reviewing_dispute, None);
    assert_eq!(resolution.model.session.disputes.len(), 1, "A remains open");
    harness.ack(&resolution);

    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupSettings);
    assert_eq!(vm.group.unwrap().id, ledger_b);
    assert!(
        vm.disputes.is_empty(),
        "B's projection has no remaining review"
    );
    assert_eq!(vm.dispute_review, None);
    assert_eq!(vm.dispute_return_screen, None);
}

#[test]
fn creation_edits_freeze_and_newer_revision_blocks_ack_navigation() {
    let harness = setup_group(&["Ana"]);
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("B".to_string()));
    let operation = harness.operation(Event::CreateGroup);
    assert!(!harness.view().group_new.can_create);
    harness.ok(Event::SetNewGroupName("Changed".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    harness.ok(Event::DiscardGroupDraft);
    assert_eq!(harness.view().group_new.name, "B");
    assert!(harness.view().group_new.staged_people.is_empty());
    harness.fail(&operation);
    assert!(!harness.view().group_new.can_create);
    harness.ok(Event::SetNewGroupName("Changed again".to_string()));
    assert_eq!(harness.view().group_new.name, "B");
    let retry = harness.operation(Event::RetrySave);
    harness.ack(&retry);
    assert_eq!(harness.view().screen, Screen::GroupDetail);

    // Directly exercise the revision guard at the acknowledgment boundary.
    let change_id = Uuid::new_v4();
    let candidate = Model {
        version: 1,
        ..Model::default()
    };
    let operation = PersistOperation {
        change_id,
        attempt_id: 1,
        staging: SaveStaging::Staged,
        expected_version: 0,
        model: candidate,
        events: Vec::new(),
    };
    let mut model = Model::default();
    model.session.active_save = Some(change_id);
    model.session.active_operation = Some(Box::new(operation));
    model.session.save_state = SaveState::Saving { change_id };
    model.session.pending_nav = Some(DeferredNavigation {
        change_id,
        screen: Screen::GroupDetail,
        clear_editor: false,
        clear_settle: false,
        clear_new_ledger: true,
        draft_revision: 0,
        settle_revision: 0,
        new_ledger_revision: 1,
    });
    model.session.screen = Screen::GroupNew;
    model.session.new_ledger.name = "Newer draft".to_string();
    model.session.new_ledger_revision = 2;
    crate::acknowledge_save(&mut model, change_id, 1, true).unwrap();
    assert_eq!(model.session.screen, Screen::GroupNew);
    assert_eq!(model.session.new_ledger.name, "Newer draft");
    assert_eq!(model.session.new_ledger_revision, 2);
    assert_eq!(model.session.pending_nav, None);
}

#[test]
fn name_checks_include_other_drafts_recompute_and_cancel_inline_editor() {
    let harness = setup_group(&["Ana"]);
    let ledger_id = harness.view().ledgers[0].id;
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("New".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    let temp_id = harness.view().group_new.staged_people[0].temp_id;

    let effects = harness.raw(Event::AddPersonToGroup {
        ledger_id,
        name: "Cy".to_string(),
    });
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().error.as_deref(),
        Some("Cy is already selected.")
    );
    assert_eq!(harness.view().group_settings.new_person_name, "Cy");
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    assert_eq!(harness.view().group_new.staged_people.len(), 1);

    harness.ok(Event::EditStagedPerson {
        temp_id,
        name: "Ana".to_string(),
    });
    assert!(harness.view().group_new.person_error.is_some());
    harness.ok(Event::ToggleStagedPerson {
        temp_id,
        checked: false,
    });
    assert_eq!(harness.view().group_new.person_error, None);
    harness.ok(Event::ToggleStagedPerson {
        temp_id,
        checked: true,
    });
    assert_eq!(
        harness.view().group_new.person_error.as_deref(),
        Some("Cy is already selected.")
    );

    // Clear the other draft through its own successful atomic operation.
    let addition = harness.operation(Event::AddPersonToGroup {
        ledger_id,
        name: "Dee".to_string(),
    });
    harness.ack(&addition);
    harness.ok(Event::EditStagedPerson {
        temp_id,
        name: "Ana".to_string(),
    });
    assert!(harness.view().group_new.person_error.is_some());
    harness.ok(Event::CancelInlineEditor);
    let vm = harness.view();
    assert_eq!(vm.group_new.person_error, None);
    assert_eq!(vm.group_new.staged_people.len(), 1);
    assert_eq!(vm.group_new.staged_people[0].temp_id, temp_id);
    assert_eq!(vm.group_new.staged_people[0].display_name, "Cy");
    assert!(vm.group_new.staged_people[0].checked);
    assert!(vm.group_new.can_create);
}

#[test]
fn onboarding_recovery_locks_cancels_and_clears_both_identity_intents() {
    let harness = Harness::new();
    let operation = harness.operation(Event::AddEntity {
        display_name: "Ana".to_string(),
    });
    assert!(harness.view().identity_inputs_locked);
    harness.ok(Event::AddEntity {
        display_name: "Bo".to_string(),
    });
    assert_eq!(harness.view().identity_name, "Ana");
    harness.fail(&operation);
    assert!(harness.view().identity_inputs_locked);
    assert!(harness.view().can_cancel_save);
    let effects = harness.raw(Event::CancelSave);
    let attempt_id = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReloadModel(operation) => Some(operation.operation.attempt_id),
            _ => None,
        })
        .unwrap();
    harness.raw(Event::Reconciled(Box::default(), attempt_id));
    let vm = harness.view();
    assert_eq!(vm.save_state, SaveState::Idle);
    assert!(!vm.identity_inputs_locked);
    assert_eq!(vm.identity_name, "Ana");
    assert_eq!(vm.screen, Screen::Onboarding);

    let (mut model, ana, _bo, _cy, _ledger, _other) = pure_model();
    model.session.selected_entity = None;
    model.session.screen = Screen::Onboarding;
    model.session.identity_name = "Typed name".to_string();
    let harness = Harness::with_model(model);
    let selection = harness.operation(Event::SelectEntity(ana));
    assert_eq!(harness.view().identity_name, "Typed name");
    assert_eq!(harness.view().identity_selection, Some(ana));
    harness.ack(&selection);
    assert_eq!(harness.view().identity_name, "");
    assert_eq!(harness.view().identity_selection, None);
}

#[test]
fn duplicate_secondary_details_cover_creation_and_identical_timestamps() {
    let (mut model, ana, bo, _cy, first, second) = pure_model();
    model.ledgers[0].display_name = "Same".to_string();
    model.ledgers[1].display_name = "Same".to_string();
    model.ledgers[0].participants = vec![ana, bo];
    model.ledgers[1].participants = vec![ana, bo];
    let at = Utc::now();
    model.session.history = [first, second]
        .iter()
        .map(|ledger_id| {
            let ledger = model
                .ledgers
                .iter()
                .find(|ledger| ledger.id == *ledger_id)
                .unwrap()
                .clone();
            EventEnvelope {
                id: Uuid::new_v4(),
                event_type: "ledger.created".to_string(),
                payload: DomainEvent::LedgerCreated { ledger },
                at,
                by: ana,
                previous: Vec::new(),
                corrects: None,
            }
        })
        .collect();
    let vm = crate::view::build(&model);
    let first_detail = &vm.ledgers[0].secondary_detail;
    let second_detail = &vm.ledgers[1].secondary_detail;
    assert!(first_detail.contains("Ana · Bo"));
    assert!(second_detail.contains("Ana · Bo"));
    assert!(first_detail.contains("UTC"));
    assert!(second_detail.contains("UTC"));
    assert!(first_detail.contains("Creation 1"));
    assert!(second_detail.contains("Creation 2"));
    assert_ne!(first_detail, second_detail);
}

#[test]
fn resume_group_draft_marks_open_editor_draft_before_navigation() {
    let harness = setup_group(&["Ana"]);
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftDescription("Keep".to_string()));
    harness.ok(Event::ResumeGroupDraft);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupNew);
    assert_eq!(vm.draft_open, Some(None));
    harness.ok(Event::Navigate(Screen::GroupDetail));
    harness.ok(Event::ResumeDraft);
    assert_eq!(harness.view().screen, Screen::Editor);
    assert_eq!(harness.view().editor.description, "Keep");
}

#[test]
fn remove_custom_row_exposes_guidance_and_allows_valid_submit() {
    let harness = setup_group(&["Ana", "Bo", "Cy"]);
    let bo = entity_id(&harness.view(), "Bo");
    let ledger_id = harness.view().ledgers[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    harness.ok(Event::SetCustomShare {
        entity_id: bo,
        input: "6".to_string(),
    });
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let removal = harness.operation(Event::RemoveLedgerParticipant {
        ledger_id,
        entity_id: bo,
    });
    harness.ack(&removal);
    let vm = harness.view();
    let stale = vm
        .editor
        .custom_shares
        .iter()
        .find(|share| share.entity_id == bo)
        .unwrap();
    assert!(!stale.valid);
    assert_eq!(stale.remove_label, "Remove Bo from the split.");
    assert_eq!(
        stale.impact.as_deref(),
        Some("Bo is no longer in this group. Review the split before saving.")
    );
    assert_eq!(
        vm.editor.custom_hint,
        "Remove stale rows and review the split before saving."
    );
    assert!(persist_operations(harness.raw(Event::SubmitExpense)).is_empty());

    harness.ok(Event::RemoveDraftCustomRow { entity_id: bo });
    assert!(harness.view().editor.draft_impacts.is_empty());
    let submitted = harness.operation(Event::SubmitExpense);
    assert!(
        submitted
            .model
            .expenses
            .last()
            .unwrap()
            .splits
            .iter()
            .all(|split| split.entity_id != bo)
    );
    harness.ack(&submitted);
}
