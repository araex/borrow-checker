use std::collections::BTreeSet;

use bigdecimal::BigDecimal;
use chrono::Utc;
use crux_core::Core;
use uuid::Uuid;

use crate::domain::{
    Dispute, DomainEvent, EventEnvelope, Expense, Group, Member, MoneySplit, NavTab, Ratio,
    Settlement, Split, SplitKind, SplitMode,
};
use crate::{
    BorrowChecker, DeferredNavigation, DraftImpactField, Effect, Event, GroupData,
    ManagementOperationKind, Model, PersistOperation, RemoveBlockReason, SaveFailure, SaveOutcome,
    SaveStaging, SaveState, Screen, ViewModel, remove_block_reason, remove_block_reason_copy,
};

struct Harness(Core<BorrowChecker>);

impl Harness {
    fn new() -> Self {
        Self(Core::new())
    }

    fn view(&self) -> ViewModel {
        self.0.view()
    }

    fn raw(&self, event: Event) -> Vec<Effect> {
        self.0.process_event(event)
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
    vm.members
        .iter()
        .find(|member| member.display_name == name)
        .unwrap_or_else(|| panic!("missing member {name}"))
        .id
}

/// Select the local identity in the current group (test plumbing).
fn select(harness: &Harness, member_id: Uuid) -> Event {
    let vm = harness.view();
    let group_id = vm
        .groups
        .iter()
        .find(|group| group.is_current)
        .or_else(|| vm.groups.first())
        .expect("a group exists")
        .id;
    Event::SelectIdentity {
        group_id,
        member_id,
    }
}

/// Create the "Lisbon" group with the first name as creator and the rest as
/// staged members.
fn setup_group(names: &[&str]) -> Harness {
    let harness = Harness::new();
    assert!(!names.is_empty(), "setup_group needs a creator name");
    harness.ok(Event::SetNewGroupName("Lisbon".to_string()));
    harness.ok(Event::SetCreatorName(names[0].to_string()));
    for name in &names[1..] {
        harness.ok(Event::StageNewPerson {
            name: (*name).to_string(),
        });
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

fn expense(group_id: Uuid, payer: Uuid, split_ids: &[Uuid]) -> Expense {
    let ratio = Ratio::equal_share(split_ids.len().max(1)).unwrap();
    Expense {
        id: Uuid::new_v4(),
        group_id,
        description: "reference".to_string(),
        paid_by: payer,
        currency: "EUR".to_string(),
        datetime: Utc::now(),
        money: MoneySplit {
            amount: BigDecimal::from(0),
            splits: split_ids
                .iter()
                .map(|entity_id| Split {
                    member_id: *entity_id,
                    kind: SplitKind::Ratio(ratio.clone()),
                })
                .collect(),
            split_mode: SplitMode::Equal,
            exchange_rate: None,
            converted_amount: None,
            converted_currency: None,
        },
    }
}

fn settlement(group_id: Uuid, from: Uuid, to: Uuid) -> Settlement {
    Settlement::same_currency(
        Uuid::new_v4(),
        group_id,
        from,
        to,
        BigDecimal::from(0),
        "EUR".to_string(),
        Utc::now(),
    )
}

fn pure_model() -> (Model, Uuid, Uuid, Uuid, Uuid, Uuid) {
    let ana = Uuid::new_v4();
    let bo = Uuid::new_v4();
    let cy = Uuid::new_v4();
    let group_id = Uuid::new_v4();
    let other_group_id = Uuid::new_v4();
    let mut model = Model {
        groups: vec![
            Group {
                id: group_id,
                display_name: "Lisbon".to_string(),
                home_currency: None,
                members: vec![
                    Member {
                        id: ana,
                        display_name: "Ana".to_string(),
                        removed: false,
                    },
                    Member {
                        id: bo,
                        display_name: "Bo".to_string(),
                        removed: false,
                    },
                ],
            },
            Group {
                id: other_group_id,
                display_name: "Other".to_string(),
                home_currency: None,
                members: vec![Member {
                    id: cy,
                    display_name: "Cy".to_string(),
                    removed: false,
                }],
            },
        ],
        ..Model::default()
    };
    model.session.identities.insert(group_id, ana);
    model.session.current_group = Some(group_id);
    model.session.records_loaded_for = Some(group_id);
    (model, ana, bo, cy, group_id, other_group_id)
}

#[test]
fn group_management_screens_stay_in_groups_nav() {
    let harness = setup_group(&["Ana"]);
    harness.ok(Event::Navigate(Screen::GroupNew));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupNew);
    assert_eq!(vm.nav, Some(NavTab::Groups));
    // A fresh draft has no creator yet, so creation is gated.
    assert_eq!(vm.group_new.creator_name, "");
    assert!(!vm.group_new.can_create);

    harness.ok(Event::Navigate(Screen::GroupSettings));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupSettings);
    assert_eq!(vm.nav, Some(NavTab::Groups));
}

#[test]
fn new_group_draft_is_transient_editable_and_resumable() {
    let harness = setup_group(&["Ana", "Bo"]);
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("  Weekend  ".to_string()));
    harness.ok(Event::SetCreatorName(" Ana ".to_string()));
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

    let vm = harness.view();
    assert_eq!(vm.group_new.name, "  Weekend  ");
    assert_eq!(vm.group_new.creator_name, " Ana ");
    assert!(!vm.group_new.staged_people[0].checked);
    assert!(vm.group_new.staged_people[1].checked);
    assert_eq!(vm.group_new.staged_people[1].temp_id, dee);
    assert_eq!(vm.group_new.staged_people[1].display_name, "Dee Edited");
    assert!(vm.group_new.has_meaningful_draft);
    assert_eq!(vm.group_new.action_label, "Resume new group");
    assert_eq!(
        vm.group_new.staged_people[1].edit_label,
        "Edit name for Dee Edited"
    );

    // An unrelated session save contains neither the draft nor its temp IDs.
    let ana = entity_id(&harness.view(), "Ana");
    let unrelated = harness.operation(select(&harness, ana));
    let json = serde_json::to_string(&unrelated.model).unwrap();
    assert!(!json.contains("\"new_group\""));
    assert!(!json.contains("Weekend"));
    assert!(!json.contains("Dee Edited"));
    assert!(!json.contains(&cy.to_string()));
    assert!(!json.contains(&dee.to_string()));
    let restored: Model = serde_json::from_str(&json).unwrap();
    assert!(restored.session.new_group.staged_people.is_empty());
    assert!(restored.session.new_group.creator_name.is_empty());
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
    assert!(vm.group_new.creator_name.is_empty());
    assert!(vm.group_new.staged_people.is_empty());
    assert!(!vm.group_new.has_meaningful_draft);
    assert_eq!(vm.group_new.action_label, "New group");
}

#[test]
fn creation_builds_one_ordered_batch_and_publishes_only_on_matching_ack() {
    let harness = setup_group(&["Ana", "Bo"]);
    add_expense(&harness, "Old group expense", "12");
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("New group".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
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
    assert_eq!(vm.groups.len(), 1);
    assert_eq!(vm.members.len(), 2);
    assert_eq!(vm.group_new.staged_people.len(), 2);
    assert_eq!(operation.staging, SaveStaging::Staged);
    // One atomic change: group.created + creator member.added + staged members.
    assert_eq!(operation.events.len(), 4);
    assert_eq!(operation.events[0].event_type, "group.created");
    for event in &operation.events[1..] {
        assert_eq!(event.event_type, "member.added");
    }
    let envelope_ids: BTreeSet<Uuid> = operation.events.iter().map(|event| event.id).collect();
    assert_eq!(envelope_ids.len(), 4);
    assert!(
        operation
            .events
            .iter()
            .all(|event| event.previous.is_empty() && event.basis.is_empty())
    );
    // The whole creation change is self-authored by the creator member.
    let creator_id = match &operation.events[1].payload {
        crate::domain::DomainEvent::MemberAdded { member_id, .. } => *member_id,
        other => panic!("unexpected creator event: {other:?}"),
    };
    assert!(
        operation
            .events
            .iter()
            .all(|event| event.by == creator_id.to_string())
    );
    assert!(
        operation
            .events
            .iter()
            .all(|event| event.change_id == operation.change_id)
    );

    let created_id = match &operation.events[0].payload {
        crate::domain::DomainEvent::GroupCreated { group_id, .. } => *group_id,
        other => panic!("unexpected final event: {other:?}"),
    };
    let new_people: Vec<(Uuid, String)> = operation.events[1..]
        .iter()
        .map(|event| match &event.payload {
            crate::domain::DomainEvent::MemberAdded {
                member_id,
                display_name,
            } => (*member_id, display_name.clone()),
            other => panic!("unexpected creation event: {other:?}"),
        })
        .collect();
    assert_eq!(new_people[0].1, "Ana");
    assert_eq!(new_people[1].1, "Cy");
    assert_eq!(new_people[2].1, "Dee");
    assert!(new_people.iter().all(|(id, _)| !temp_ids.contains(id)));
    let created = operation
        .model
        .groups
        .iter()
        .find(|group| group.id == created_id)
        .expect("candidate model contains the new group")
        .clone();
    assert_eq!(created.members.len(), 3);
    for (index, (member_id, _)) in new_people.iter().enumerate() {
        assert!(created.members.iter().any(|member| member.id == *member_id));
        assert_eq!(
            operation.model.record_heads.get(member_id),
            Some(&BTreeSet::from([operation.events[index + 1].id]))
        );
    }
    assert_eq!(
        operation.model.record_heads.get(&created_id),
        Some(&BTreeSet::from([operation.events[0].id]))
    );
    assert_eq!(operation.model.session.current_group, Some(created_id));
    assert_eq!(
        operation.model.session.identities.get(&created_id),
        Some(&creator_id)
    );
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
    assert_eq!(vm.groups.len(), 1);
    assert_eq!(vm.members.len(), 2);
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
    assert_eq!(vm.groups.len(), 2);
    assert_eq!(vm.members.len(), 3);
    let group = vm.group.unwrap();
    assert_eq!(group.id, created_id);
    assert!(group.expenses.is_empty());
    assert!(vm.group_new.staged_people.is_empty());
    assert_eq!(vm.management_operation, None);

    let duplicate_effects = harness.ack(&retry);
    assert!(notice_messages(duplicate_effects).is_empty());
    assert_eq!(harness.view().members.len(), 3);
    assert_eq!(harness.view().groups.len(), 2);
}

#[test]
fn one_person_creation_succeeds_and_creator_is_always_included() {
    let harness = Harness::new();
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("Solo".to_string()));
    // Without a creator name the creation is gated: the creator is always a
    // member of the new group, there is no deselect.
    let effects = harness.raw(Event::CreateGroup);
    assert!(persist_operations(effects).is_empty());
    assert!(!harness.view().group_new.can_create);

    harness.ok(Event::SetCreatorName("Ana".to_string()));
    let operation = harness.operation(Event::CreateGroup);
    assert_eq!(operation.events.len(), 2);
    assert_eq!(operation.events[0].event_type, "group.created");
    assert_eq!(operation.events[1].event_type, "member.added");
    harness.ack(&operation);
    let vm = harness.view();
    assert_eq!(vm.members.len(), 1);
    assert_eq!(vm.members[0].display_name, "Ana");
    assert_eq!(vm.selected_member, Some(vm.members[0].id));

    // Duplicate names are allowed: membership is scoped to the group UUID and
    // identity is the member UUID, not the display name.
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("Another".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Ana".to_string(),
    });
    let operation = harness.operation(Event::CreateGroup);
    assert_eq!(operation.events.len(), 3);
    harness.ack(&operation);
    let vm = harness.view();
    assert_eq!(vm.groups.len(), 2);
    assert_eq!(vm.members.len(), 2);
    let names: Vec<&str> = vm
        .members
        .iter()
        .map(|member| member.display_name.as_str())
        .collect();
    assert_eq!(names, vec!["Ana", "Ana"]);
}

#[test]
fn staged_names_are_trimmed_and_duplicates_are_allowed() {
    use crate::validation::validate_person_name;

    // The validator itself: blank is refused, surrounding whitespace is
    // trimmed, and case-distinct names stay distinct.
    assert_eq!(
        validate_person_name("  ").unwrap_err(),
        "Enter a name.".to_string()
    );
    assert_eq!(validate_person_name(" Ana ").unwrap(), "Ana");
    assert_eq!(validate_person_name("ana").unwrap(), "ana");

    // The real event flow trims too: the creator is registered under the
    // trimmed name, both in the persisted event and in the acknowledged
    // view.
    let harness = Harness::new();
    harness.ok(Event::SetNewGroupName("Lisbon".to_string()));
    harness.ok(Event::SetCreatorName(" Ana ".to_string()));
    let operation = harness.operation(Event::CreateGroup);
    assert_eq!(operation.events.len(), 2);
    let creator_id = match &operation.events[1].payload {
        crate::domain::DomainEvent::MemberAdded {
            member_id,
            display_name,
        } => {
            assert_eq!(
                display_name, "Ana",
                "the created member's name is trimmed in the event"
            );
            *member_id
        }
        other => panic!("unexpected event: {other:?}"),
    };
    harness.ack(&operation);
    let vm = harness.view();
    assert_eq!(vm.members.len(), 1);
    assert_eq!(vm.members[0].id, creator_id);
    assert_eq!(vm.members[0].display_name, "Ana");

    // A second member with the same trimmed name is allowed through the real
    // add-member flow: duplicate names are allowed because identity is the
    // member UUID, never the display name.
    let group_id = vm.groups[0].id;
    let add = harness.operation(Event::AddMember {
        group_id,
        name: " Ana ".to_string(),
    });
    let second_id = match &add.events[0].payload {
        crate::domain::DomainEvent::MemberAdded {
            member_id,
            display_name,
        } => {
            assert_eq!(display_name, "Ana", "the added member's name is trimmed");
            *member_id
        }
        other => panic!("unexpected event: {other:?}"),
    };
    assert_ne!(second_id, creator_id, "same name, distinct member identity");
    harness.ack(&add);
    let vm = harness.view();
    assert_eq!(vm.members.len(), 2);
    let names: Vec<&str> = vm
        .members
        .iter()
        .map(|member| member.display_name.as_str())
        .collect();
    assert_eq!(names, vec!["Ana", "Ana"]);
}

#[test]
fn identity_pick_waits_for_ack_and_retains_input() {
    let harness = setup_group(&["Ana", "Bo"]);
    let group_id = harness.view().groups[0].id;
    let ana = entity_id(&harness.view(), "Ana");
    let bo = entity_id(&harness.view(), "Bo");
    // The creator is selected automatically by the atomic creation.
    assert_eq!(harness.view().selected_member, Some(ana));

    // Switching identity is ack-gated: the live view keeps the old selection
    // until the matching acknowledgment arrives.
    let selected = harness.operation(select(&harness, bo));
    assert_eq!(harness.view().selected_member, Some(ana));
    assert!(harness.view().identity_save_pending);
    harness.fail(&selected);
    assert_eq!(harness.view().selected_member, Some(ana));
    assert!(harness.view().identity_save_pending);
    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &selected);
    harness.ack(&retry);
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert_eq!(vm.selected_member, Some(bo));
    assert!(!vm.identity_save_pending);

    // ResetIdentity is session-only and immediate; the identity gate returns
    // to onboarding for this group until a new identity is acknowledged.
    harness.ok(Event::ResetIdentity { group_id });
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Onboarding);
    assert_eq!(vm.selected_member, None);

    let selected = harness.operation(select(&harness, ana));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Onboarding);
    assert_eq!(vm.selected_member, None);
    assert!(vm.identity_save_pending);
    harness.fail(&selected);
    assert_eq!(harness.view().screen, Screen::Onboarding);
    let retry = harness.operation(Event::RetrySave);
    harness.ack(&retry);
    assert_eq!(harness.view().screen, Screen::GroupDetail);
    assert_eq!(harness.view().selected_member, Some(ana));
    assert!(!harness.view().identity_save_pending);
}

#[test]
fn join_group_as_new_member_on_the_gate_adds_and_selects_the_member() {
    let harness = setup_group(&["Ana"]);
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::ResetIdentity { group_id });
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Onboarding);
    assert_eq!(vm.selected_member, None);

    // The join is one atomic, self-authored change (the new member authors it,
    // like CreateGroup's creator) and stays pending until the ack.
    let join = harness.operation(Event::JoinGroupAsNewMember {
        group_id,
        name: "Bo".to_string(),
    });
    let bo = match &join.events[0].payload {
        DomainEvent::MemberAdded { member_id, .. } => *member_id,
        other => panic!("unexpected event: {other:?}"),
    };
    assert_eq!(join.events[0].by, bo.to_string());
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::Onboarding);
    assert_eq!(vm.selected_member, None);
    assert!(vm.identity_save_pending);

    let effects = harness.ack(&join);
    assert!(notice_messages(effects).contains(&"Bo joined Lisbon.".to_string()));
    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert_eq!(vm.selected_member, Some(bo));
    assert!(!vm.identity_save_pending);
    assert_eq!(
        vm.members
            .iter()
            .find(|member| member.id == bo)
            .map(|member| member.display_name.as_str()),
        Some("Bo")
    );
}

#[test]
fn join_group_as_new_member_with_an_identity_is_a_plain_add() {
    let harness = setup_group(&["Ana", "Bo"]);
    let group_id = harness.view().groups[0].id;
    let ana = entity_id(&harness.view(), "Ana");
    // With a selected identity the join event behaves like AddMember: authored
    // by the current identity, no identity change on ack.
    let join = harness.operation(Event::JoinGroupAsNewMember {
        group_id,
        name: "Cleo".to_string(),
    });
    let cleo = match &join.events[0].payload {
        DomainEvent::MemberAdded { member_id, .. } => *member_id,
        other => panic!("unexpected event: {other:?}"),
    };
    assert_eq!(join.events[0].by, ana.to_string());
    let effects = harness.ack(&join);
    assert!(notice_messages(effects).contains(&"Cleo was added to Lisbon.".to_string()));
    let vm = harness.view();
    assert_eq!(vm.selected_member, Some(ana));
    assert!(vm.members.iter().any(|member| member.id == cleo));
}

#[test]
fn join_group_as_new_member_validates_name_and_group() {
    let harness = setup_group(&["Ana"]);
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::ResetIdentity { group_id });
    harness.raw(Event::JoinGroupAsNewMember {
        group_id,
        name: "   ".to_string(),
    });
    let vm = harness.view();
    assert_eq!(vm.error.as_deref(), Some("Enter a name."));
    assert_eq!(vm.screen, Screen::Onboarding);
    assert_eq!(vm.members.len(), 1);

    harness.raw(Event::JoinGroupAsNewMember {
        group_id: Uuid::new_v4(),
        name: "Bo".to_string(),
    });
    assert_eq!(
        harness.view().error.as_deref(),
        Some("This group is no longer available. Choose another group.")
    );
}

#[test]
fn rename_add_and_remove_are_ack_gated_and_preserve_inputs_on_failure() {
    let harness = setup_group(&["Ana", "Bo"]);
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::Navigate(Screen::GroupSettings));

    let rename = harness.operation(Event::RenameGroup {
        group_id,
        new_display_name: "  Renamed  ".to_string(),
    });
    assert_eq!(harness.view().groups[0].display_name, "Lisbon");
    assert_eq!(harness.view().group_settings.rename_value, "  Renamed  ");
    harness.fail(&rename);
    assert_eq!(harness.view().groups[0].display_name, "Lisbon");
    assert_eq!(harness.view().group_settings.rename_value, "  Renamed  ");
    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &rename);
    let effects = harness.ack(&retry);
    assert!(notice_messages(effects).contains(&"Group renamed to Renamed.".to_string()));
    assert_eq!(harness.view().groups[0].display_name, "Renamed");
    assert_eq!(harness.view().group_settings.rename_value, "Renamed");

    let add = harness.operation(Event::AddMember {
        group_id,
        name: "Cleo".to_string(),
    });
    let cleo = match &add.events[0].payload {
        crate::domain::DomainEvent::MemberAdded { member_id, .. } => *member_id,
        other => panic!("unexpected event: {other:?}"),
    };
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

    let remove = harness.operation(Event::RemoveMember {
        group_id,
        member_id: cleo,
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
    // Removed members stay visible as past members of this group only.
    assert!(
        vm.group_settings
            .past_members
            .iter()
            .any(|member| member.id == cleo)
    );
}

#[test]
fn add_person_to_group_is_atomic_and_consumes_its_continuation_once() {
    let harness = setup_group(&["Ana", "Bo"]);
    let ana = entity_id(&harness.view(), "Ana");
    let group_id = harness.view().groups[0].id;
    let before = harness.operation(select(&harness, ana));
    let prior_group_heads = before.model.heads[&group_id].clone();
    harness.ack(&before);
    harness.ok(Event::Navigate(Screen::GroupSettings));

    let operation = harness.operation(Event::AddMember {
        group_id,
        name: " Cy ".to_string(),
    });
    // One atomic group-local member record; no global person directory.
    assert_eq!(operation.events.len(), 1);
    assert_eq!(operation.events[0].event_type, "member.added");
    assert!(operation.events[0].previous.is_empty());
    assert_eq!(
        operation.events[0].basis,
        prior_group_heads.iter().copied().collect::<Vec<_>>()
    );
    assert_eq!(operation.events[0].by, ana.to_string());
    let member_id = match &operation.events[0].payload {
        crate::domain::DomainEvent::MemberAdded { member_id, .. } => *member_id,
        other => panic!("unexpected event: {other:?}"),
    };
    assert_eq!(
        operation.model.record_heads[&member_id],
        BTreeSet::from([operation.events[0].id])
    );
    let pending = harness.view().management_operation.unwrap();
    assert_eq!(pending.kind, ManagementOperationKind::AddMember);
    assert_eq!(pending.target_id, group_id);
    assert_eq!(pending.created_member_ids, vec![member_id]);
    assert!(pending.draft_revision > 0);
    assert_eq!(harness.view().members.len(), 2);
    assert_eq!(harness.view().group_settings.new_person_name, " Cy ");
    assert_eq!(
        harness.view().group_settings.new_person_consequence,
        "This adds Cy to Lisbon. Membership is local to this group."
    );

    harness.fail(&operation);
    assert_eq!(harness.view().members.len(), 2);
    assert_eq!(harness.view().group_settings.new_person_name, " Cy ");
    let retry = harness.operation(Event::RetrySave);
    assert_same_frozen_change(&retry, &operation);
    let effects = harness.ack(&retry);
    assert!(notice_messages(effects).contains(&"Cy was added to Lisbon.".to_string()));
    let vm = harness.view();
    assert_eq!(vm.members.len(), 3);
    assert!(
        vm.group_settings
            .members
            .iter()
            .any(|member| member.id == member_id)
    );
    assert!(vm.group_settings.new_person_name.is_empty());
    assert_eq!(vm.management_operation, None);

    let duplicate_effects = harness.ack(&retry);
    assert!(notice_messages(duplicate_effects).is_empty());
    assert_eq!(harness.view().members.len(), 3);
    assert_eq!(
        harness
            .view()
            .group_settings
            .members
            .iter()
            .filter(|member| member.id == member_id)
            .count(),
        1
    );
}

#[test]
fn removal_predicate_orders_reasons_and_ignores_other_group_records() {
    let (mut model, ana, bo, _cy, group_id, other_group_id) = pure_model();
    assert_eq!(
        remove_block_reason(&model, other_group_id, bo),
        Some(RemoveBlockReason::GroupNotLoaded)
    );
    assert_eq!(
        remove_block_reason(&model, group_id, Uuid::new_v4()),
        Some(RemoveBlockReason::NotActiveMember)
    );
    assert_eq!(
        remove_block_reason(&model, group_id, ana),
        Some(RemoveBlockReason::SelfMember)
    );

    model.groups[0]
        .members
        .iter_mut()
        .find(|member| member.id == ana)
        .unwrap()
        .removed = true;
    assert_eq!(
        remove_block_reason(&model, group_id, bo),
        Some(RemoveBlockReason::LastActiveMember),
        "active members, not raw record counts, are counted"
    );
    model.groups[0]
        .members
        .iter_mut()
        .find(|member| member.id == ana)
        .unwrap()
        .removed = false;
    model.expenses.push(expense(group_id, bo, &[bo]));
    model.session.fixture_disputes.push(Dispute {
        expense_id: Uuid::new_v4(),
        group_id,
        choices: Vec::new(),
        picked: None,
    });
    assert_eq!(
        remove_block_reason(&model, group_id, bo),
        Some(RemoveBlockReason::OpenDispute)
    );
    model.session.fixture_disputes.clear();
    assert_eq!(
        remove_block_reason(&model, group_id, bo),
        Some(RemoveBlockReason::ExpenseReference),
        "payer references block even at zero balance"
    );
    model.expenses = vec![expense(group_id, ana, &[bo])];
    assert_eq!(
        remove_block_reason(&model, group_id, bo),
        Some(RemoveBlockReason::ExpenseReference),
        "default/equal split references block"
    );
    model.expenses.clear();
    model.settlements.push(settlement(group_id, ana, bo));
    assert_eq!(
        remove_block_reason(&model, group_id, bo),
        Some(RemoveBlockReason::SettlementReference)
    );

    model.settlements = vec![settlement(other_group_id, ana, bo)];
    model.expenses = vec![expense(other_group_id, bo, &[bo])];
    assert_eq!(
        remove_block_reason(&model, group_id, bo),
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
    let group_id = harness.view().groups[0].id;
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

    let effects = harness.raw(Event::RemoveMember {
        group_id,
        member_id: bo,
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

    let effects = harness.raw(Event::RemoveMember {
        group_id,
        member_id: ana,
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
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftPayer(Some(bo)));
    harness.ok(Event::SetDraftDescription("Keep me".to_string()));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::Navigate(Screen::GroupSettings));

    let removal = harness.operation(Event::RemoveMember {
        group_id,
        member_id: bo,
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
            && impact.member_id == bo
            && impact.message == "Bo is no longer in this group. Choose another payer."
    }));
    assert!(vm.editor.draft_impacts.iter().any(|impact| {
        impact.field == DraftImpactField::EqualSelection
            && impact.member_id == bo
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
    // Only the equal-choice row impact remains: the advanced choices were
    // never visited, so they hold no stale rows.
    assert_eq!(harness.view().editor.draft_impacts.len(), 1);
    assert!(
        harness
            .view()
            .editor
            .draft_impacts
            .iter()
            .any(|impact| impact.field == DraftImpactField::EqualSelection)
    );
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().editor.error.as_deref(),
        Some("Bo is no longer in this group. Review the split before saving.")
    );

    // Unchecking the stale member is NOT a repair: the row — and its UUID —
    // stays in the choice's memory, so the impact persists and save stays
    // blocked.
    harness.ok(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    assert_eq!(
        harness.view().editor.draft_impacts.len(),
        1,
        "unchecking never repairs stale membership"
    );
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().editor.error.as_deref(),
        Some("Bo is no longer in this group. Review the split before saving.")
    );

    // Only the explicit removal repairs every choice at once.
    harness.ok(Event::RemoveDraftCustomRow { member_id: bo });
    assert!(
        harness.view().editor.draft_impacts.is_empty(),
        "explicit row removal repairs all choices"
    );
    let submitted = harness.operation(Event::SubmitExpense);
    let saved = submitted.model.expenses.last().unwrap();
    assert_eq!(saved.paid_by, ana);
    assert_eq!(saved.description, "Keep me");
    assert_eq!(saved.money.amount, BigDecimal::from(12));
    assert_eq!(saved.money.splits.len(), 2);
    assert!(saved.money.splits.iter().all(|split| split.member_id != bo));
    assert!(saved.money.splits.iter().all(|split| {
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
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftSplitMode(SplitMode::Custom));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::SetCustomShare {
        member_id: ana,
        input: "6".to_string(),
    });
    harness.ok(Event::SetCustomShare {
        member_id: bo,
        input: "6".to_string(),
    });
    // Exclusion happens via the checkbox, not a blanked input: a checked
    // blank is an error, not a silent exclusion.
    harness.ok(Event::ToggleDraftParticipant {
        id: cy,
        checked: false,
    });
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let removal = harness.operation(Event::RemoveMember {
        group_id,
        member_id: bo,
    });
    harness.ack(&removal);

    let vm = harness.view();
    assert_eq!(vm.editor.draft_impacts.len(), 2);
    assert!(vm.editor.draft_impacts.iter().any(|impact| {
        impact.field == DraftImpactField::EqualSelection && impact.member_id == bo
    }));
    assert!(
        vm.editor.draft_impacts.iter().any(|impact| {
            impact.field == DraftImpactField::CustomShare && impact.member_id == bo
        })
    );
    let stale = vm
        .editor
        .custom_shares
        .iter()
        .find(|share| share.member_id == bo)
        .unwrap();
    assert_eq!(stale.input, "6");
    assert!(!stale.valid);
    assert!(!vm.editor.can_save);

    // Blanking is not silent row removal and cannot bypass membership validation.
    harness.ok(Event::SetCustomShare {
        member_id: bo,
        input: String::new(),
    });
    assert_eq!(harness.view().editor.draft_impacts.len(), 2);
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    harness.ok(Event::RemoveDraftCustomRow { member_id: bo });
    assert!(
        harness.view().editor.draft_impacts.is_empty(),
        "explicit row removal repairs every visited choice"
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
    // Rechecking Cy restores his suspended input; then the share review
    // completes the split.
    harness.ok(Event::ToggleDraftParticipant {
        id: cy,
        checked: true,
    });
    harness.ok(Event::SetCustomShare {
        member_id: cy,
        input: "6".to_string(),
    });
    let submitted = harness.operation(Event::SubmitExpense);
    let saved = submitted.model.expenses.last().unwrap();
    assert_eq!(saved.money.splits.len(), 2);
    assert!(
        saved
            .money
            .splits
            .iter()
            .any(|split| split.member_id == ana)
    );
    assert!(saved.money.splits.iter().any(|split| split.member_id == cy));
    assert!(saved.money.splits.iter().all(|split| split.member_id != bo));
    harness.ack(&submitted);
}

#[test]
fn meaningful_inactive_custom_rows_block_equal_submission() {
    let harness = setup_group(&["Ana", "Bo", "Cy"]);
    let bo = entity_id(&harness.view(), "Bo");
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    // SetCustomShare is a no-op in Equal mode: set the share while the
    // advanced choice is active, then switch back to Equal.
    harness.ok(Event::SetDraftSplitMode(SplitMode::Custom));
    harness.ok(Event::SetCustomShare {
        member_id: bo,
        input: "6".to_string(),
    });
    harness.ok(Event::SetDraftSplitMode(SplitMode::Equal));
    assert_eq!(harness.view().editor.split_mode, SplitMode::Equal);
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let removal = harness.operation(Event::RemoveMember {
        group_id,
        member_id: bo,
    });
    harness.ack(&removal);

    let vm = harness.view();
    // Bo's row in the INACTIVE custom choice still blocks Equal-mode submit:
    // memory checks every visited choice in any inclusion state.
    assert_eq!(vm.editor.draft_impacts.len(), 2);
    assert!(vm.editor.draft_impacts.iter().any(|impact| {
        impact.field == DraftImpactField::EqualSelection && impact.member_id == bo
    }));
    assert!(
        vm.editor.draft_impacts.iter().any(|impact| {
            impact.field == DraftImpactField::CustomShare && impact.member_id == bo
        }),
        "the stale row in the inactive custom choice still blocks"
    );
    assert!(!vm.editor.can_save);
    let effects = harness.raw(Event::SubmitExpense);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().editor.error.as_deref(),
        Some("Bo is no longer in this group. Review the split before saving.")
    );

    harness.ok(Event::RemoveDraftCustomRow { member_id: bo });
    assert!(harness.view().editor.draft_impacts.is_empty());
    let submitted = harness.operation(Event::SubmitExpense);
    let saved = submitted.model.expenses.last().unwrap();
    assert_eq!(saved.money.split_mode, SplitMode::Equal);
    assert!(saved.money.splits.iter().all(|split| split.member_id != bo));
    harness.ack(&submitted);
}

#[test]
fn draft_impacts_are_scoped_to_the_matching_group() {
    let (mut model, _ana, bo, _cy, group_id, other_group_id) = pure_model();
    // Bo is not a member of the current group.
    model.groups[0].members.retain(|member| member.id != bo);
    model.session.draft_open = Some(None);
    model.session.draft_group = Some(other_group_id);
    model.session.draft.paid_by = Some(bo);
    model.session.draft.split_among = vec![bo];
    model.session.current_group = Some(group_id);
    let vm = crate::view::build(&model);
    assert!(
        vm.editor.draft_impacts.is_empty(),
        "a draft open for another group shows no impacts here"
    );

    // The same stale references are flagged once the draft belongs to the
    // current group.
    model.session.draft_group = Some(group_id);
    let vm = crate::view::build(&model);
    assert_eq!(vm.editor.draft_impacts.len(), 2);
}

#[test]
fn dispute_blocks_removal_but_rename_and_add_remain_available() {
    let harness = setup_group(&["Ana", "Bo"]);
    let bo = entity_id(&harness.view(), "Bo");
    let group_id = harness.view().groups[0].id;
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
    let effects = harness.raw(Event::RemoveMember {
        group_id,
        member_id: bo,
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

    let rename = harness.operation(Event::RenameGroup {
        group_id,
        new_display_name: "Still editable".to_string(),
    });
    harness.ack(&rename);
    assert_eq!(harness.view().groups[0].display_name, "Still editable");
    let add = harness.operation(Event::AddMember {
        group_id,
        name: "Cleo".to_string(),
    });
    let cleo = match &add.events[0].payload {
        crate::domain::DomainEvent::MemberAdded { member_id, .. } => *member_id,
        other => panic!("unexpected event: {other:?}"),
    };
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
fn management_vm_projects_group_members_past_members_and_copy() {
    let (mut model, ana, bo, _cy, group_id, _other) = pure_model();
    // Bo was removed from this group; the tombstone stays group-local.
    model.groups[0]
        .members
        .iter_mut()
        .find(|member| member.id == bo)
        .unwrap()
        .removed = true;
    model.session.current_group = Some(group_id);
    let vm = crate::view::build(&model);
    assert_eq!(vm.group_chooser_label, "Choose group: Lisbon");
    assert_eq!(vm.group_settings_label, "Group settings for Lisbon. Ana.");
    assert_eq!(vm.groups_sheet_title, "Groups");
    assert_eq!(vm.loading_group_label, "Loading group…");
    assert_eq!(vm.retry_group_load_label, "Retry group load");
    assert_eq!(vm.groups[0].accessible_label, "Current group: Lisbon");
    assert_eq!(vm.groups[0].detail_label, "Lisbon. Ana.");
    assert_eq!(vm.group_settings.members.len(), 1);
    assert!(vm.group_settings.can_rename);
    assert!(!vm.group_settings.can_save_rename);
    assert!(vm.group_settings.members[0].is_self);
    assert_eq!(vm.group_settings.members[0].id, ana);
    // Removed members remain visible as past members of this group only.
    assert_eq!(vm.group_settings.past_members.len(), 1);
    assert_eq!(vm.group_settings.past_members[0].id, bo);
    assert!(vm.group_settings.past_members[0].removed);
}

#[test]
fn duplicate_group_names_are_refused_and_never_block_creation() {
    let harness = setup_group(&["Ana"]);
    let existing = harness.view().groups[0].id;
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("  Lisbon  ".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
    let vm = harness.view();
    let duplicate = vm.group_new.duplicate_group.unwrap();
    assert_eq!(duplicate.message, "A group named Lisbon already exists.");
    assert_eq!(duplicate.open_existing_group, Some(existing));
    assert_eq!(duplicate.matches.len(), 1);
    assert!(!vm.group_new.can_create, "duplicate names block creation");

    // Core backstop: the duplicate create is refused — no persist operation,
    // no new group, and the warning stays visible with the draft intact.
    let effects = harness.raw(Event::CreateGroup);
    assert!(
        persist_operations(effects).is_empty(),
        "duplicate create must not produce a persist operation"
    );
    let vm = harness.view();
    assert_eq!(vm.groups.len(), 1, "no duplicate group created");
    assert_eq!(vm.groups[0].id, existing);
    assert_eq!(
        vm.group_new.duplicate_group.unwrap().message,
        "A group named Lisbon already exists."
    );

    // A uniquely named group still creates fine.
    harness.ok(Event::SetNewGroupName("Porto".to_string()));
    assert!(harness.view().group_new.can_create);
    harness.ok(Event::CreateGroup);
    assert_eq!(harness.view().groups.len(), 2);

    // Renaming onto another group's name is refused the same way.
    let porto = harness
        .view()
        .groups
        .iter()
        .find(|group| group.display_name == "Porto")
        .unwrap()
        .id;
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let effects = harness.raw(Event::RenameGroup {
        group_id: porto,
        new_display_name: "  Lisbon  ".to_string(),
    });
    assert!(
        persist_operations(effects).is_empty(),
        "duplicate rename must not produce a persist operation"
    );
    let vm = harness.view();
    assert_eq!(
        vm.groups
            .iter()
            .find(|group| group.id == porto)
            .unwrap()
            .display_name,
        "Porto",
        "duplicate rename refused"
    );
    assert_eq!(
        vm.group_settings.rename_error.as_deref(),
        Some("A group named Lisbon already exists.")
    );
    assert!(
        !vm.group_settings.can_save_rename,
        "duplicate names block the rename save"
    );
    assert_eq!(
        vm.group_settings.duplicate_group.unwrap().message,
        "A group named Lisbon already exists."
    );
}

#[test]
fn verified_creation_with_newer_version_reconciles_before_publication() {
    let harness = setup_group(&["Ana", "Bo"]);
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("Candidate".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    let operation = harness.operation(Event::CreateGroup);
    let created_id = operation.model.session.current_group.unwrap();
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
        .groups
        .iter_mut()
        .find(|ledger| ledger.id == created_id)
        .unwrap()
        .display_name = "Authoritative name".to_string();
    let newer_member = Member {
        id: Uuid::new_v4(),
        display_name: "Newer".to_string(),
        removed: false,
    };
    loaded
        .groups
        .iter_mut()
        .find(|group| group.id == created_id)
        .unwrap()
        .members
        .push(newer_member.clone());
    harness.raw(Event::Reconciled(Box::new(loaded), reload.attempt_id));

    let vm = harness.view();
    assert_eq!(vm.save_state, SaveState::Idle);
    assert_eq!(vm.screen, Screen::GroupDetail);
    assert_eq!(vm.group.unwrap().id, created_id);
    assert_eq!(
        vm.groups
            .iter()
            .find(|ledger| ledger.id == created_id)
            .unwrap()
            .display_name,
        "Authoritative name"
    );
    assert!(vm.members.iter().any(|member| member.id == newer_member.id));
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
        let group_id = harness.view().groups[0].id;
        harness.ok(Event::OpenExpenseForm(None));
        harness.ok(Event::SetDraftAmount("12".to_string()));
        // Visit Custom first so both choices hold their own memory, then
        // switch to the initial mode.
        harness.ok(Event::SetDraftSplitMode(SplitMode::Custom));
        harness.ok(Event::SetCustomShare {
            member_id: ana,
            input: "6".to_string(),
        });
        harness.ok(Event::SetCustomShare {
            member_id: bo,
            input: "6".to_string(),
        });
        if initial_mode == SplitMode::Equal {
            harness.ok(Event::SetDraftSplitMode(SplitMode::Equal));
        }
        harness.ok(Event::Navigate(Screen::GroupSettings));
        let removal = harness.operation(Event::RemoveMember {
            group_id,
            member_id: bo,
        });
        harness.ack(&removal);
        let before = harness.view().editor.clone();
        assert!(!before.draft_impacts.is_empty());
        // The payer is the still-active Ana, so every impact comes from
        // Bo's stale split rows.
        assert_eq!(before.paid_by, Some(ana));

        // Switching while impacted is allowed; save stays blocked because
        // memory checks every visited choice, so the impacts are identical
        // across the switch.
        let destination = if initial_mode == SplitMode::Custom {
            SplitMode::Equal
        } else {
            SplitMode::Custom
        };
        harness.ok(Event::SetDraftSplitMode(destination));
        let switched = harness.view().editor;
        assert_eq!(switched.split_mode, destination);
        assert_eq!(switched.paid_by, before.paid_by);
        assert_eq!(switched.draft_impacts, before.draft_impacts);
        assert!(!switched.can_save);

        // Switching back restores the original choice's memory exactly.
        harness.ok(Event::SetDraftSplitMode(initial_mode));
        let back = harness.view().editor;
        assert_eq!(back.split_mode, initial_mode);
        assert_eq!(back.custom_shares, before.custom_shares);
        assert_eq!(back.equal_participants, before.equal_participants);
        assert_eq!(back.draft_impacts, before.draft_impacts);
        assert!(!back.can_save);

        // Only the explicit repair unblocks save, in either mode.
        harness.ok(Event::RemoveDraftCustomRow { member_id: bo });
        assert!(harness.view().editor.draft_impacts.is_empty());
        harness.ok(Event::SetDraftSplitMode(destination));
        assert_eq!(harness.view().editor.split_mode, destination);
    }
}

#[test]
fn submit_rejects_a_draft_from_another_group_without_mutating_it() {
    let harness = setup_group(&["Ana", "Bo"]);
    let first = harness.view().groups[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftDescription("Draft A".to_string()));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    let before = harness.view().editor.clone();
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("B".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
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
    // The editor projection now lists the current group's members; the draft
    // itself is proven untouched by the resume assertions below.
    assert!(vm.group.unwrap().expenses.is_empty());

    // Returning to A resumes the exact preserved draft.
    let effects = harness.raw(Event::SwitchGroup(first));
    let generation = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReadGroup(operation) => Some(operation.operation.generation),
            _ => None,
        })
        .unwrap();
    let effects = harness.raw(Event::GroupLoaded {
        group_id: first,
        generation,
        data: GroupData {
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
    let group_id = harness.view().groups[0].id;
    let stale_generation = harness
        .raw(Event::LoadHistory)
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReadHistory(operation) => Some(operation.operation.generation),
            _ => None,
        })
        .unwrap();
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let effects = harness.raw(Event::AddMember {
        group_id,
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
    add_expense(&harness, "Expense A", "10");
    harness.ok(Event::InjectTestDispute);
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("B".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
    harness.ok(Event::CreateGroup);
    let group_b = harness.view().group.unwrap().id;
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
    assert_eq!(
        resolution.model.session.fixture_disputes.len(),
        1,
        "A's fixture remains open; B's is resolved out of the candidate"
    );
    harness.ack(&resolution);

    let vm = harness.view();
    assert_eq!(vm.screen, Screen::GroupSettings);
    assert_eq!(vm.group.unwrap().id, group_b);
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
    harness.ok(Event::SetCreatorName("Ana".to_string()));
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
        clear_new_group: true,
        draft_revision: 0,
        settle_revision: 0,
        new_group_revision: 1,
    });
    model.session.screen = Screen::GroupNew;
    model.session.new_group.name = "Newer draft".to_string();
    model.session.new_group_revision = 2;
    crate::acknowledge_save(&mut model, change_id, 1, true).unwrap();
    assert_eq!(model.session.screen, Screen::GroupNew);
    assert_eq!(model.session.new_group.name, "Newer draft");
    assert_eq!(model.session.new_group_revision, 2);
    assert_eq!(model.session.pending_nav, None);
}

#[test]
fn duplicate_names_are_allowed_and_name_errors_recompute_inline() {
    let harness = setup_group(&["Ana"]);
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::Navigate(Screen::GroupNew));
    harness.ok(Event::SetNewGroupName("New".to_string()));
    harness.ok(Event::SetCreatorName("Ana".to_string()));
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    let temp_id = harness.view().group_new.staged_people[0].temp_id;

    // Duplicate names are allowed: identity is the member UUID, and the new
    // group draft is independent of the current group's members.
    let addition = harness.operation(Event::AddMember {
        group_id,
        name: "Cy".to_string(),
    });
    harness.ack(&addition);
    assert_eq!(harness.view().members.len(), 2);
    harness.ok(Event::StageNewPerson {
        name: "Cy".to_string(),
    });
    assert_eq!(harness.view().group_new.staged_people.len(), 2);
    assert_eq!(harness.view().group_new.person_error, None);

    // An empty name is rejected inline without touching the staged chip.
    harness.raw(Event::StageNewPerson {
        name: "  ".to_string(),
    });
    assert_eq!(
        harness.view().group_new.person_error.as_deref(),
        Some("Enter a name.")
    );
    assert_eq!(harness.view().group_new.staged_people.len(), 2);
    harness.raw(Event::EditStagedPerson {
        temp_id,
        name: "  ".to_string(),
    });
    assert_eq!(
        harness.view().group_new.person_error.as_deref(),
        Some("Enter a name.")
    );
    assert_eq!(harness.view().group_new.staged_people[0].display_name, "Cy");

    // Any recompute or an explicit cancel clears the stale error.
    harness.ok(Event::ToggleStagedPerson {
        temp_id,
        checked: false,
    });
    assert_eq!(harness.view().group_new.person_error, None);
    harness.ok(Event::ToggleStagedPerson {
        temp_id,
        checked: true,
    });
    harness.raw(Event::EditStagedPerson {
        temp_id,
        name: "  ".to_string(),
    });
    assert!(harness.view().group_new.person_error.is_some());
    harness.ok(Event::CancelInlineEditor);
    let vm = harness.view();
    assert_eq!(vm.group_new.person_error, None);
    assert_eq!(vm.group_new.staged_people.len(), 2);
    assert_eq!(vm.group_new.staged_people[0].temp_id, temp_id);
    assert_eq!(vm.group_new.staged_people[0].display_name, "Cy");
    assert!(vm.group_new.staged_people[0].checked);
    assert!(vm.group_new.can_create);
}

#[test]
fn identity_selection_recovery_cancels_and_clears_the_intent() {
    let harness = setup_group(&["Ana", "Bo"]);
    let group_id = harness.view().groups[0].id;
    let ana = entity_id(&harness.view(), "Ana");
    let bo = entity_id(&harness.view(), "Bo");

    // A pending identity selection locks further identity input.
    let selection = harness.operation(select(&harness, bo));
    assert!(harness.view().identity_save_pending);
    assert_eq!(harness.view().selected_member, Some(ana));
    let effects = harness.raw(select(&harness, ana));
    assert!(persist_operations(effects).is_empty());
    assert_eq!(harness.view().selected_member, Some(ana));

    harness.fail(&selection);
    assert!(harness.view().identity_save_pending);
    assert!(harness.view().can_cancel_save);
    let effects = harness.raw(Event::CancelSave);
    let attempt_id = effects
        .into_iter()
        .find_map(|effect| match effect {
            Effect::ReloadModel(operation) => Some(operation.operation.attempt_id),
            _ => None,
        })
        .unwrap();
    // The authoritative model never contained the selection.
    let mut loaded = selection.model.clone();
    loaded.version = selection.expected_version;
    loaded.session.identities.insert(group_id, ana);
    harness.raw(Event::Reconciled(Box::new(loaded), attempt_id));
    let vm = harness.view();
    assert_eq!(vm.save_state, SaveState::Idle);
    assert!(!vm.identity_save_pending);
    assert_eq!(vm.selected_member, Some(ana));
}

#[test]
fn duplicate_secondary_details_cover_creation_and_identical_timestamps() {
    let (mut model, ana, _bo, _cy, first, second) = pure_model();
    model.groups[0].display_name = "Same".to_string();
    model.groups[1].display_name = "Same".to_string();
    let at = Utc::now();
    model.session.history = [first, second]
        .iter()
        .map(|group_id| EventEnvelope {
            id: Uuid::new_v4(),
            change_id: Uuid::new_v4(),
            group_id: *group_id,
            event_type: "group.created".to_string(),
            payload: DomainEvent::GroupCreated {
                group_id: *group_id,
                display_name: "Same".to_string(),
            },
            at,
            by: ana.to_string(),
            previous: Vec::new(),
            basis: Vec::new(),
            corrects: None,
        })
        .collect();
    let vm = crate::view::build(&model);
    let first_detail = &vm.groups[0].secondary_detail;
    let second_detail = &vm.groups[1].secondary_detail;
    assert!(first_detail.contains("Ana, Bo"));
    assert!(second_detail.contains("Cy"));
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
    let group_id = harness.view().groups[0].id;
    harness.ok(Event::OpenExpenseForm(None));
    harness.ok(Event::SetDraftAmount("12".to_string()));
    harness.ok(Event::ToggleDraftParticipant {
        id: bo,
        checked: false,
    });
    harness.ok(Event::SetCustomShare {
        member_id: bo,
        input: "6".to_string(),
    });
    harness.ok(Event::Navigate(Screen::GroupSettings));
    let removal = harness.operation(Event::RemoveMember {
        group_id,
        member_id: bo,
    });
    harness.ack(&removal);
    let vm = harness.view();
    let stale = vm
        .editor
        .custom_shares
        .iter()
        .find(|share| share.member_id == bo)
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

    harness.ok(Event::RemoveDraftCustomRow { member_id: bo });
    assert!(harness.view().editor.draft_impacts.is_empty());
    let submitted = harness.operation(Event::SubmitExpense);
    assert!(
        submitted
            .model
            .expenses
            .last()
            .unwrap()
            .money
            .splits
            .iter()
            .all(|split| split.member_id != bo)
    );
    harness.ack(&submitted);
}
// ---------------------------------------------------------------------------
// Splitwise CSV import: prepare (parse + stage + name-prefill), map columns to
// members, then ImportSplitwiseCsv lands one atomic change in the group.
// ---------------------------------------------------------------------------

use crate::ManagementOutcome;
use crate::replay::validate_candidate;
use crate::splitwise::SAMPLE_CSV;

/// The sample export's five people, in column order.
const SAMPLE_PEOPLE: [&str; 5] = [
    "serafin",
    "Nicholas Wright",
    "Thomas Fitze",
    "lukas.beyeler",
    "Colin Berner",
];

/// Create the "Lisbon" group whose members are exactly the sample's people,
/// in order; returns the harness and the creation operation (for replay).
fn setup_group_with_sample_people() -> (Harness, PersistOperation) {
    let harness = Harness::new();
    harness.ok(Event::SetNewGroupName("Lisbon".to_string()));
    harness.ok(Event::SetCreatorName(SAMPLE_PEOPLE[0].to_string()));
    for name in &SAMPLE_PEOPLE[1..] {
        harness.ok(Event::StageNewPerson {
            name: (*name).to_string(),
        });
    }
    let creation = harness.operation(Event::CreateGroup);
    harness.ack(&creation);
    (harness, creation)
}

fn prepare(harness: &Harness, csv: &str) -> Vec<Effect> {
    let group_id = harness.view().groups[0].id;
    harness.raw(Event::PrepareSplitwiseImport {
        group_id,
        csv: csv.to_string(),
    })
}

fn confirm_import(harness: &Harness) -> PersistOperation {
    let group_id = harness.view().groups[0].id;
    let effects = harness.raw(Event::ImportSplitwiseCsv { group_id });
    let mut operations = persist_operations(effects);
    assert_eq!(
        operations.len(),
        1,
        "expected exactly one persist operation, import_error: {:?}",
        harness.view().import_error
    );
    operations.pop().unwrap()
}

#[test]
fn splitwise_prepare_stages_export_and_prefills_mapping_by_name() {
    let (harness, _creation) = setup_group_with_sample_people();
    let effects = prepare(&harness, SAMPLE_CSV);
    assert!(
        persist_operations(effects).is_empty(),
        "prepare must not persist anything"
    );
    assert_eq!(harness.view().import_error, None);
    let preview = harness.view().import_preview.expect("preview is staged");
    assert_eq!(preview.expense_count, 13);
    assert_eq!(preview.currency, "EUR");
    assert_eq!(preview.rows.len(), 5);
    // Member names equal the sample people, so every row is pre-filled and
    // the pre-fill is the identity mapping (column i → member i).
    for (i, row) in preview.rows.iter().enumerate() {
        assert_eq!(row.column, i + 1);
        assert_eq!(row.csv_name, SAMPLE_PEOPLE[i]);
        assert!(row.assigned, "row {} should be pre-filled", i + 1);
        assert_eq!(row.member_name, SAMPLE_PEOPLE[i]);
    }
}

#[test]
fn splitwise_import_adds_all_expense_rows_to_the_existing_group() {
    let (harness, creation) = setup_group_with_sample_people();
    prepare(&harness, SAMPLE_CSV);
    let operation = confirm_import(&harness);

    // One change with exactly the 13 ExpenseCreated events, a non-empty basis
    // (the group creation head) and the local identity as actor.
    let change_id = operation.change_id;
    assert_eq!(operation.events.len(), 13);
    assert!(operation.events.iter().all(|e| e.change_id == change_id));
    assert!(!operation.events[0].basis.is_empty());
    let group_id = operation.events[0].group_id;
    assert_eq!(group_id, harness.view().groups[0].id);
    let by = Uuid::parse_str(&operation.events[0].by).unwrap();
    assert_eq!(
        by,
        entity_id(&harness.view(), "serafin"),
        "authored by the local identity"
    );

    // The pre-filled identity mapping: column 1 (serafin) is the payer of the
    // first row, and the split participants follow the member order.
    let first = match &operation.events[0].payload {
        DomainEvent::ExpenseCreated { expense } => expense.clone(),
        other => panic!("expected expense.created, got {other:?}"),
    };
    assert_eq!(first.description, "🚇");
    assert_eq!(first.paid_by, entity_id(&harness.view(), "serafin"));
    let split_members: Vec<Uuid> = first.money.splits.iter().map(|s| s.member_id).collect();
    let member_order: Vec<Uuid> = harness
        .view()
        .members
        .iter()
        .map(|member| member.id)
        .collect();
    assert_eq!(
        split_members, member_order,
        "columns map to members in order"
    );

    // The full history (creation + import) passes full-candidate validation.
    let mut history = creation.events.clone();
    history.extend(operation.events.clone());
    let model = validate_candidate(&history).expect("import candidate validates");
    assert_eq!(model.groups.len(), 1);
    assert_eq!(model.expenses.len(), 13);
    assert!(model.expenses.iter().all(|e| e.group_id == group_id));

    // Ack: the expenses land in the open group, the preview is cleared and
    // the import is announced.
    harness.ack(&operation);
    let vm = harness.view();
    let group = vm.group.expect("the group is open");
    assert_eq!(group.display_name, "Lisbon");
    assert_eq!(group.expenses.len(), 13);
    assert_eq!(vm.import_preview, None);
    let outcome = vm.management_outcome.expect("import outcome recorded");
    assert_eq!(outcome.kind, ManagementOperationKind::ImportSplitwise);
    assert_eq!(outcome.outcome, ManagementOutcome::Published);
}

#[test]
fn splitwise_mapping_selection_reassigns_a_column_and_allows_duplicates() {
    let (harness, _creation) = setup_group_with_sample_people();
    prepare(&harness, SAMPLE_CSV);

    // Reassign column 1 (serafin) to "Colin Berner". Colin Berner is already
    // assigned to column 5 and stays there: the same member may be mapped to
    // several columns.
    let colin = entity_id(&harness.view(), "Colin Berner");
    harness.raw(Event::ImportMapRowTapped { row: 0 });
    assert_eq!(
        harness.view().import_preview.as_ref().unwrap().editing_row,
        Some(0)
    );
    harness.raw(Event::ImportMappingSelected { member_id: colin });
    let preview = harness.view().import_preview.clone().unwrap();
    assert_eq!(preview.editing_row, None);
    assert_eq!(preview.rows[0].member_id, Some(colin));
    assert!(
        preview.rows[4].assigned,
        "Colin Berner's other column keeps its mapping"
    );

    // Complete the mapping: column 5 gets serafin.
    let serafin = entity_id(&harness.view(), "serafin");
    harness.raw(Event::ImportMapRowTapped { row: 4 });
    harness.raw(Event::ImportMappingSelected { member_id: serafin });
    assert!(
        harness
            .view()
            .import_preview
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .all(|r| r.assigned)
    );

    let operation = confirm_import(&harness);
    let first = match &operation.events[0].payload {
        DomainEvent::ExpenseCreated { expense } => expense.clone(),
        other => panic!("expected expense.created, got {other:?}"),
    };
    assert_eq!(
        first.paid_by, colin,
        "the 🚇 row's payer follows the remapped column 1"
    );
    harness.ack(&operation);
    assert_eq!(harness.view().group.unwrap().expenses.len(), 13);
}

#[test]
fn splitwise_mapping_can_assign_the_same_member_to_several_columns() {
    let (harness, _creation) = setup_group_with_sample_people();
    // Three export people whose names match no member, so nothing is pre-filled.
    let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,anna,bert,cy\n\
               2026-12-26,Dinner,Allgemein,10.00,EUR,8.00,-2.00,-6.00\n";
    prepare(&harness, csv);
    let serafin = entity_id(&harness.view(), "serafin");
    let nicholas = entity_id(&harness.view(), "Nicholas Wright");

    // Column 0 (anna) -> serafin.
    harness.raw(Event::ImportMapRowTapped { row: 0 });
    harness.raw(Event::ImportMappingSelected { member_id: serafin });
    // Column 1 (bert) -> serafin as well: column 0 keeps its mapping.
    harness.raw(Event::ImportMapRowTapped { row: 1 });
    harness.raw(Event::ImportMappingSelected { member_id: serafin });
    let preview = harness.view().import_preview.clone().unwrap();
    assert_eq!(preview.rows[0].member_id, Some(serafin));
    assert_eq!(preview.rows[1].member_id, Some(serafin));
    // Column 2 (cy) -> Nicholas Wright.
    harness.raw(Event::ImportMapRowTapped { row: 2 });
    harness.raw(Event::ImportMappingSelected {
        member_id: nicholas,
    });

    // The import succeeds and the two columns' shares combine into one split
    // entry for serafin: shares anna=2, bert=2, cy=6 -> serafin 4, nicholas 6.
    let operation = confirm_import(&harness);
    assert_eq!(operation.events.len(), 1);
    let expense = match &operation.events[0].payload {
        DomainEvent::ExpenseCreated { expense } => expense.clone(),
        other => panic!("expected expense.created, got {other:?}"),
    };
    assert_eq!(expense.paid_by, serafin, "the payer column maps to serafin");
    assert_eq!(expense.money.split_mode, SplitMode::Custom);
    assert_eq!(expense.money.splits.len(), 2, "one split entry per member");
    let serafin_split = expense
        .money
        .splits
        .iter()
        .find(|s| s.member_id == serafin)
        .expect("serafin is a participant");
    assert!(
        matches!(&serafin_split.kind, SplitKind::Fixed(amount) if amount == &BigDecimal::from(4))
    );
    let nicholas_split = expense
        .money
        .splits
        .iter()
        .find(|s| s.member_id == nicholas)
        .expect("nicholas is a participant");
    assert!(
        matches!(&nicholas_split.kind, SplitKind::Fixed(amount) if amount == &BigDecimal::from(6))
    );
    harness.ack(&operation);
    assert_eq!(harness.view().group.unwrap().expenses.len(), 1);
}

#[test]
fn splitwise_import_rejects_more_involved_people_than_members() {
    let (harness, _creation) = setup_group_with_sample_people();
    // Six people involved in expenses, but the group has only five members.
    let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,A,B,C,D,E,F\n\
               2026-01-02,D,Allgemein,12.00,EUR,2.00,2.00,2.00,2.00,2.00,2.00\n";
    let effects = prepare(&harness, csv);
    assert!(persist_operations(effects).is_empty());
    assert!(harness.view().import_preview.is_none());
    assert_eq!(
        harness.view().import_error.as_deref(),
        Some(
            "The export has 6 people involved in expenses, but this group has only 5 active members."
        )
    );
}

#[test]
fn splitwise_import_skips_people_not_involved_in_any_expense() {
    let (harness, _creation) = setup_group_with_sample_people();
    // Same five people as the sample, plus "Zoe" who has a zero net in
    // every row: she is not involved and needs no mapping. The group has
    // exactly five members, so only the involved columns must map.
    let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,serafin,Nicholas Wright,Thomas Fitze,lukas.beyeler,Colin Berner,Zoe\n\
               2026-12-26,Dinner,Allgemein,10.00,EUR,8.00,-2.00,-2.00,-2.00,-2.00,0.00\n";
    let effects = prepare(&harness, csv);
    assert!(persist_operations(effects).is_empty());
    let preview = harness.view().import_preview.clone().expect("staged");
    assert_eq!(preview.rows.len(), 6);
    assert!(!preview.rows[5].involved, "Zoe is uninvolved");
    assert!(
        !preview.rows[5].assigned,
        "uninvolved columns stay unmapped"
    );
    assert!(
        preview.rows[..5]
            .iter()
            .all(|row| row.involved && row.assigned),
        "involved columns are pre-filled by name: {:?}",
        preview.rows
    );

    // Confirming works with the uninvolved column unmapped.
    let operation = confirm_import(&harness);
    assert_eq!(operation.events.len(), 1);
    harness.ack(&operation);
    let vm = harness.view();
    assert_eq!(vm.group.unwrap().expenses.len(), 1);
    let zoe_absent = vm.members.iter().all(|m| m.display_name != "Zoe");
    assert!(zoe_absent, "no member is created for Zoe");
}

#[test]
fn splitwise_import_rejects_unassigned_mapping_without_persisting() {
    let (harness, _creation) = setup_group_with_sample_people();
    // Five involved people whose names match no member: prepare succeeds with
    // unassigned rows, and confirming fails without persisting.
    let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Xy1,Xy2,Xy3,Xy4,Xy5\n\
               2026-01-02,Dinner,Allgemein,10.00,EUR,2.00,2.00,2.00,2.00,2.00\n";
    prepare(&harness, csv);
    let preview = harness.view().import_preview.clone().expect("staged");
    assert!(preview.rows.iter().all(|row| row.involved && !row.assigned));
    let group_id = harness.view().groups[0].id;
    let effects = harness.raw(Event::ImportSplitwiseCsv { group_id });
    assert!(
        persist_operations(effects).is_empty(),
        "an incomplete mapping must not persist"
    );
    assert_eq!(
        harness.view().import_error.as_deref(),
        Some("Match every person involved in expenses to a member first.")
    );
}

#[test]
fn splitwise_import_requires_a_staged_export() {
    let (harness, _creation) = setup_group_with_sample_people();
    let group_id = harness.view().groups[0].id;
    let effects = harness.raw(Event::ImportSplitwiseCsv { group_id });
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().import_error.as_deref(),
        Some("The export is no longer loaded. Choose the file again.")
    );
}

#[test]
fn splitwise_import_rejects_invalid_csv_without_persisting() {
    let (harness, _creation) = setup_group_with_sample_people();
    let effects = prepare(&harness, "not,a,splitwise,file\n1,2,3,4\n");
    assert!(
        persist_operations(effects).is_empty(),
        "nothing is persisted on a parse error"
    );
    assert!(harness.view().import_preview.is_none());
    let vm = harness.view();
    assert!(
        vm.import_error
            .as_deref()
            .unwrap_or("")
            .contains("doesn't look like a Splitwise CSV export"),
        "unexpected import error: {:?}",
        vm.import_error
    );

    // Editing the input clears the error and the staged export again.
    harness.raw(Event::DismissImportError);
    assert_eq!(harness.view().import_error, None);
    assert_eq!(harness.view().import_preview, None);
}

#[test]
fn splitwise_import_rejects_an_export_without_expense_rows() {
    let (harness, _creation) = setup_group_with_sample_people();
    // Header and total row only — no expense rows.
    let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,serafin,Nicholas Wright,Thomas Fitze,lukas.beyeler,Colin Berner\n\
               \n\
               2026-12-28,Gesamtbilanz, , ,EUR,315.80,-339.55,307.95,-288.80,4.60\n";
    let effects = prepare(&harness, csv);
    assert!(persist_operations(effects).is_empty());
    assert_eq!(
        harness.view().import_error.as_deref(),
        Some("The export contains no expense rows to import.")
    );
    assert!(harness.view().import_preview.is_none());
}
