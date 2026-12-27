#![cfg(feature = "test-controls")]

use storage::contract_tests::domain::{
    entity_added, expense_correction, expense_created, expense_deleted,
    expense_resolution_deletion, expense_resolution_replacement, expense_updated, group_created,
    ledger_created, Expense, ACTOR, ACTOR_B, ACTOR_C, AT, EVENT_A, EVENT_B, EVENT_C, EVENT_D,
    EVENT_E, EVENT_F, EVENT_G, EVENT_H, EVENT_I, EVENT_J, EVENT_K, EVENT_L, LEDGER,
};
use storage::contract_tests::memory::MemoryFixture;
use storage::contract_tests::scenarios::{
    self, DuplicateNameScenario, EarlyResolutionScenario, HistoryScenario, ResolutionExpectation,
};

fn fixture() -> MemoryFixture {
    MemoryFixture
}

#[test]
fn case_20_two_devices_converge() {
    scenarios::case_20(&fixture());
}

#[test]
fn case_36_unbound_sync_is_a_no_contact_noop() {
    let result = scenarios::case_36(&fixture());
    assert_eq!(result.integrated, 0);
    assert!(!result.pushed);
    assert!(result.failure.is_none());
}

#[test]
fn case_83_empty_empty_is_not_found_for_absent_and_present_empty() {
    scenarios::case_83(&fixture());
}

#[test]
fn case_21_equal_events_are_not_duplicated_on_repeated_sync() {
    scenarios::case_21(&fixture());
}

#[test]
fn case_22_full_snapshot_detects_id_conflict_after_core_acceptance() {
    scenarios::case_22(&fixture());
}

#[test]
fn case_24_two_creation_ids_have_a_distinct_invalid_data_error() {
    scenarios::case_24(&fixture());
}

#[test]
fn case_35_core_refusal_preserves_local_and_accepted_state() {
    scenarios::case_35(&fixture());
}

#[test]
fn case_37_covered_outgoing_set_has_zero_writes() {
    scenarios::case_37(&fixture());
}

#[test]
fn case_38_failed_write_preserves_actual_integration_and_retry_does_not_recount() {
    scenarios::case_38(&fixture(), true);
}

#[test]
fn case_38_fault_free_control() {
    scenarios::case_38(&fixture(), false);
}

#[test]
fn case_39_later_core_refusal_preserves_first_integration() {
    scenarios::case_39(&fixture());
}

#[test]
fn case_82_remote_only_adopts_after_validation_without_a_write() {
    scenarios::case_82(&fixture());
}

#[test]
fn case_25_remote_movement_restarts_with_fresh_fetch_and_validation() {
    scenarios::case_25(&fixture());
}

#[test]
fn case_26_four_movements_exhaust_budget_and_preserve_progress() {
    scenarios::case_26(&fixture());
}

#[test]
fn case_105_core_allowed_duplicate_names_sync_without_storage_interference() {
    let scenario = DuplicateNameScenario {
        created: group_created(EVENT_A),
        first: entity_added(ACTOR, AT, EVENT_B, ACTOR, "same display name"),
        second: entity_added(
            ACTOR_B,
            "2026-12-27T10:15:31Z",
            EVENT_C,
            ACTOR_B,
            "same display name",
        ),
    };
    scenarios::case_105(&fixture(), &scenario);
}

fn common_expense_history() -> (Vec<storage::Envelope>, Expense) {
    let expense = Expense::new();
    let common = vec![
        group_created(EVENT_A),
        entity_added(ACTOR, AT, EVENT_B, ACTOR, "Ana"),
        entity_added(ACTOR_B, AT, EVENT_C, ACTOR_B, "Bo"),
        entity_added(ACTOR_C, AT, EVENT_L, ACTOR_C, "Charlie"),
        ledger_created(ACTOR, AT, EVENT_D, LEDGER, "Trip", &[ACTOR, ACTOR_B]),
        expense_created(ACTOR_B, "2026-12-27T10:15:31Z", EVENT_E, &expense),
    ];
    (common, expense)
}

#[test]
fn case_106_early_resolution_and_link_order_survive_repeated_sync() {
    let (common, expense) = common_expense_history();
    let version_one = expense_updated(
        ACTOR,
        "2026-12-27T10:15:32Z",
        EVENT_F,
        &expense.with_amount("15"),
        EVENT_E,
    );
    let version_two = expense_updated(
        ACTOR_B,
        "2026-12-27T10:15:33Z",
        EVENT_G,
        &expense.with_amount("18"),
        EVENT_E,
    );
    let early = expense_resolution_replacement(
        ACTOR_C,
        "2026-12-27T10:15:34Z",
        EVENT_H,
        &expense
            .with_amount("18")
            .with_description("Reviewed replacement"),
        &[EVENT_F, EVENT_G],
    );
    let scenario = EarlyResolutionScenario {
        common,
        early,
        later: vec![version_one, version_two],
        reviewed_heads: vec![EVENT_F.to_owned(), EVENT_G.to_owned()],
    };
    scenarios::case_106(&fixture(), &scenario);
}

#[test]
fn cross_device_cas_excludes_present_and_expected_absence_races() {
    for absent in [false, true] {
        scenarios::cross_device_cas(&fixture(), absent);
    }
}

#[test]
fn deliberately_non_atomic_read_then_write_fails_under_the_same_barrier() {
    for absent in [false, true] {
        scenarios::non_atomic_race(&fixture(), absent);
    }
}

#[test]
fn cross_device_serial_fault_free_control_converges() {
    for absent in [false, true] {
        scenarios::serial_race_control(&fixture(), absent);
    }
}

fn history_scenario() -> HistoryScenario {
    let (common, expense) = common_expense_history();
    let edit_a = expense_updated(
        ACTOR,
        "2026-12-27T10:15:32Z",
        EVENT_F,
        &expense.with_amount("15"),
        EVENT_E,
    );
    let correction = expense_correction(
        ACTOR_C,
        "2026-12-27T10:15:33Z",
        EVENT_G,
        &expense.with_amount("16").with_description("Corrected"),
        EVENT_F,
        EVENT_F,
    );
    let edit_b = expense_updated(
        ACTOR_B,
        "2026-12-27T10:15:34Z",
        EVENT_H,
        &expense.with_amount("18"),
        EVENT_E,
    );
    let deletion = expense_deleted(
        ACTOR_C,
        "2026-12-27T10:15:35Z",
        EVENT_I,
        expense.id,
        EVENT_E,
    );

    let mut initial_a = common.clone();
    initial_a.extend([edit_a.clone(), correction.clone()]);
    let mut initial_b = common.clone();
    initial_b.extend([edit_b.clone(), deletion.clone()]);
    let mut intermediate = common;
    intermediate.extend([edit_a, correction, edit_b, deletion]);

    // G supersedes F; G, H, and I are exactly the three reviewed heads.
    let replacement = expense_resolution_replacement(
        ACTOR,
        "2026-12-27T10:15:36Z",
        EVENT_J,
        &expense
            .with_amount("18")
            .with_description("Bo's reviewed version"),
        &[EVENT_G, EVENT_H, EVENT_I],
    );
    let independent_deletion = expense_resolution_deletion(
        ACTOR_B,
        "2026-12-27T10:15:37Z",
        EVENT_K,
        expense.id,
        &[EVENT_I, EVENT_H, EVENT_G],
    );
    let mut expected = intermediate.clone();
    expected.extend([replacement.clone(), independent_deletion.clone()]);

    HistoryScenario {
        initial: [initial_a, initial_b],
        intermediate,
        later: [vec![replacement], vec![independent_deletion]],
        expected,
        resolutions: vec![
            ResolutionExpectation {
                event_id: EVENT_J.to_owned(),
                reviewed_heads: vec![EVENT_G.to_owned(), EVENT_H.to_owned(), EVENT_I.to_owned()],
            },
            ResolutionExpectation {
                event_id: EVENT_K.to_owned(),
                reviewed_heads: vec![EVENT_I.to_owned(), EVENT_H.to_owned(), EVENT_G.to_owned()],
            },
        ],
    }
}

#[test]
fn history_bytes_and_link_order_survive_both_sync_orders_without_duplicates() {
    scenarios::history_both_orders(&fixture(), &history_scenario());
}

#[test]
fn mixed_did_not_hold_and_cas_movement_share_one_exhaustion_budget() {
    scenarios::mixed_budget_exhaustion(&fixture());
}

#[test]
fn recovery_of_older_push_does_not_confirm_a_newer_append() {
    scenarios::deferred_confirmation(&fixture());
}

#[test]
fn absent_publication_and_present_empty_integration_have_distinct_routes() {
    scenarios::attachment_routes(&fixture());
    scenarios::attachment_attempt_state(&fixture());
}

#[test]
fn successful_push_cleans_up_before_any_subsequent_load() {
    scenarios::successful_push_cleanup(&fixture());
}
