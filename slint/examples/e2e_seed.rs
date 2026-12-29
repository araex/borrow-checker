//! E2E seed generator and state dumper for the Android pixel acceptance run.
//!
//! The pixel harness (scripts/e2e-android.sh + scripts/e2e_pixels.py) predates
//! storage format v4: it seeded a format-1 document with a materialized
//! `state` snapshot, which the current event-sourced adapter rejects
//! (STORAGE_FORMAT_VERSION = 4, no state snapshot — state is derived by
//! replaying the envelope log on every load).
//!
//! This example replaces both sides of that contract, using only the real
//! code paths so the seed cannot drift from the adapter again:
//!
//! ```sh
//! # Build the seed document through the real Storage::commit path (fixed
//! # UUIDs matching scripts/e2e_pixels.py), then verify it by loading through
//! # the app's exact cold-start funnel and asserting the materialized model.
//! cargo run --example e2e_seed -- gen <output-state.json>
//!
//! # Print the hydrated Model JSON for a persisted document — what
//! # scripts/e2e_pixels.py reads instead of the retired doc["state"] snapshot.
//! cargo run --example e2e_seed -- dump <state.json>
//! ```
//!
//! Debug build only: the shell's `testing` hooks are debug-only.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use borrowchecker_core::Session;
use borrowchecker_core::domain::Screen;
use borrowchecker_slint::testing;
use borrowchecker_storage::{Change, HistoryEntry, Storage};
use borrowchecker_storage_json::JsonFile;
use serde_json::json;
use uuid::Uuid;

// Fixed UUIDs — scripts/e2e_pixels.py asserts against these constants.
const ANA: &str = "11111111-1111-4111-8111-111111111111";
const BO: &str = "22222222-2222-4222-8222-222222222222";
// Members are group-local records with dataset-wide unique UUIDs: the same
// human in another group is a separate member record (core/src/domain.rs).
const ANA_OTHER: &str = "33333333-3333-4333-8333-333333333333";
const BO_OTHER: &str = "44444444-4444-4444-8444-444444444444";
const TRIP: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const LUNCH: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const CH_TRIP: &str = "d1d1d1d1-d1d1-4d1d-8d1d-d1d1d1d1d1d1";
const CH_OTHER: &str = "d2d2d2d2-d2d2-4d2d-8d2d-d2d2d2d2d2d2";
const CH_LUNCH: &str = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
const EV_TRIP_GROUP: &str = "e1e1e1e1-e1e1-4e1e-8e1e-e1e1e1e1e1e1";
const EV_TRIP_ANA: &str = "e1e1e1e1-e1e1-4e1e-8e1e-e1e1e1e1e1e2";
const EV_TRIP_BO: &str = "e1e1e1e1-e1e1-4e1e-8e1e-e1e1e1e1e1e3";
const EV_OTHER_GROUP: &str = "e2e2e2e2-e2e2-4e2e-8e2e-e2e2e2e2e2e1";
const EV_OTHER_ANA: &str = "e2e2e2e2-e2e2-4e2e-8e2e-e2e2e2e2e2e2";
const EV_OTHER_BO: &str = "e2e2e2e2-e2e2-4e2e-8e2e-e2e2e2e2e2e3";
const EV_LUNCH: &str = "e3e3e3e3-e3e3-4e3e-8e3e-e3e3e3e3e3e3";

fn uuid(value: &str) -> Uuid {
    Uuid::parse_str(value).expect("valid fixed UUID")
}

/// One storage-level history entry in the core's wire payload format
/// (decimal/rational strings, never JSON numbers — see core/src/wire.rs).
#[allow(clippy::too_many_arguments)]
fn entry(
    id: &str,
    change_id: &str,
    group_id: &str,
    event_type: &str,
    payload: serde_json::Value,
    at: &str,
    by: &str,
    previous: Vec<Uuid>,
    basis: Vec<Uuid>,
) -> HistoryEntry {
    HistoryEntry {
        id: uuid(id),
        change_id: uuid(change_id),
        group_id: uuid(group_id),
        event_type: event_type.to_string(),
        payload,
        at: at.to_string(),
        by: by.to_string(),
        previous,
        basis,
        corrects: None,
        unknown: BTreeMap::new(),
    }
}

/// The device-local session the seeded device cold-starts with: Ana selected
/// in both groups, Trip open on the group detail screen. Built as a real
/// core `Session` so the persisted shape can never drift from the shell.
fn seed_session() -> serde_json::Value {
    let mut session = Session::default();
    session.screen = Screen::GroupDetail;
    session.current_group = Some(uuid(TRIP));
    session.identities.insert(uuid(TRIP), uuid(ANA));
    session.identities.insert(uuid(OTHER), uuid(ANA_OTHER));
    serde_json::to_value(&session).expect("session serializes")
}

/// The seed document: two groups (Trip, Other — Ana and Bo in each) and one
/// equal-split Lunch expense (12.00 EUR, Ana paid, Ana/Bo half each) in Trip,
/// committed through the real adapter so envelopes, canonical bytes, change
/// receipts and the dataset manifest are all produced by the real code.
fn build_seed(storage: &JsonFile) -> Result<(), String> {
    let group_created = |group: &str, name: &str| json!({"group_id": group, "display_name": name});
    let member_added =
        |member: &str, name: &str| json!({"member_id": member, "display_name": name});

    // Change 1 — create Trip with Ana (creator) and Bo, atomically.
    let change_trip = Change {
        change_id: uuid(CH_TRIP),
        expected_version: 0,
        events: vec![
            entry(
                EV_TRIP_GROUP,
                CH_TRIP,
                TRIP,
                "group.created",
                group_created(TRIP, "Trip"),
                "2026-12-25T12:00:00Z",
                ANA,
                vec![],
                vec![],
            ),
            entry(
                EV_TRIP_ANA,
                CH_TRIP,
                TRIP,
                "member.added",
                member_added(ANA, "Ana"),
                "2026-12-25T12:00:00Z",
                ANA,
                vec![],
                vec![],
            ),
            entry(
                EV_TRIP_BO,
                CH_TRIP,
                TRIP,
                "member.added",
                member_added(BO, "Bo"),
                "2026-12-25T12:00:00Z",
                ANA,
                vec![],
                vec![],
            ),
        ],
        session: None,
    };
    // Change 2 — create Other with its own Ana/Bo member records (basis empty:
    // Other has no prior heads).
    let change_other = Change {
        change_id: uuid(CH_OTHER),
        expected_version: 1,
        events: vec![
            entry(
                EV_OTHER_GROUP,
                CH_OTHER,
                OTHER,
                "group.created",
                group_created(OTHER, "Other"),
                "2026-12-25T12:01:00Z",
                ANA_OTHER,
                vec![],
                vec![],
            ),
            entry(
                EV_OTHER_ANA,
                CH_OTHER,
                OTHER,
                "member.added",
                member_added(ANA_OTHER, "Ana"),
                "2026-12-25T12:01:00Z",
                ANA_OTHER,
                vec![],
                vec![],
            ),
            entry(
                EV_OTHER_BO,
                CH_OTHER,
                OTHER,
                "member.added",
                member_added(BO_OTHER, "Bo"),
                "2026-12-25T12:01:00Z",
                ANA_OTHER,
                vec![],
                vec![],
            ),
        ],
        session: None,
    };
    // Change 3 — Lunch in Trip: 12.00 EUR paid by Ana, equal 1/2 + 1/2 split.
    // Basis is Trip's maximal causal head (change 1); the expense record is new.
    let lunch = json!({
        "expense": {
            "id": LUNCH,
            "group_id": TRIP,
            "description": "Lunch",
            "paid_by": ANA,
            "currency": "EUR",
            "datetime": "2026-12-25T12:53:00Z",
            "money": {
                "amount": "12",
                "split_mode": "equal",
                "splits": [
                    {"fraction": {"numerator": "1", "denominator": "2"}, "kind": "ratio", "member_id": ANA},
                    {"fraction": {"numerator": "1", "denominator": "2"}, "kind": "ratio", "member_id": BO},
                ],
            },
        }
    });
    let change_lunch = Change {
        change_id: uuid(CH_LUNCH),
        expected_version: 2,
        events: vec![entry(
            EV_LUNCH,
            CH_LUNCH,
            TRIP,
            "expense.created",
            lunch,
            "2026-12-25T12:53:00Z",
            ANA,
            vec![],
            vec![uuid(CH_TRIP)],
        )],
        session: Some(seed_session()),
    };

    for change in [&change_trip, &change_other, &change_lunch] {
        storage
            .commit(change)
            .map_err(|e| format!("commit {} failed: {e}", change.change_id))?;
    }
    Ok(())
}

/// Load through the app's exact cold-start funnel and assert the seed
/// materializes the model the pixel flow expects.
fn verify_seed(storage: &JsonFile) -> Result<(), String> {
    let model = testing::load_strict(storage)
        .map_err(|e| format!("cold-start load failed: {e}"))?
        .ok_or_else(|| "cold-start load returned no model".to_string())?;

    let names: Vec<&str> = model
        .groups
        .iter()
        .map(|g| g.display_name.as_str())
        .collect();
    if names != ["Trip", "Other"] {
        return Err(format!("groups expected [Trip, Other], got {names:?}"));
    }
    for group in &model.groups {
        let members: Vec<&str> = group
            .members
            .iter()
            .map(|m| m.display_name.as_str())
            .collect();
        if members != ["Ana", "Bo"] {
            return Err(format!(
                "{} members expected [Ana, Bo], got {members:?}",
                group.display_name
            ));
        }
    }
    if model.expenses.len() != 1 {
        return Err(format!("expected 1 expense, got {}", model.expenses.len()));
    }
    let lunch = &model.expenses[0];
    if lunch.description != "Lunch" || lunch.currency != "EUR" || lunch.money.splits.len() != 2 {
        return Err(format!("unexpected seeded expense: {lunch:?}"));
    }
    if model.session.current_group != Some(uuid(TRIP)) {
        return Err("session current_group expected Trip".to_string());
    }
    if model.session.identities.get(&uuid(TRIP)) != Some(&uuid(ANA)) {
        return Err("session identity in Trip expected Ana".to_string());
    }
    if model.session.identities.get(&uuid(OTHER)) != Some(&uuid(ANA_OTHER)) {
        return Err("session identity in Other expected Ana's Other member record".to_string());
    }
    if !model.disputes.is_empty() {
        return Err(format!(
            "seed must not contain disputes, got {}",
            model.disputes.len()
        ));
    }
    Ok(())
}

fn generate(output: &str) -> Result<(), String> {
    let path = PathBuf::from(output);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|e| format!("remove old seed: {e}"))?;
    }
    let storage = JsonFile::open(&path, testing::reducer());
    build_seed(&storage)?;
    verify_seed(&storage)?;
    let version = storage
        .current_version()
        .map_err(|e| format!("current_version: {e}"))?;
    println!(
        "SEED OK {output} (version {version}, 3 changes, 7 events) — verified via cold-start load"
    );
    Ok(())
}

fn dump(path: &str) -> Result<(), String> {
    let storage = JsonFile::open(PathBuf::from(path), testing::reducer());
    let model = testing::load_strict(&storage)
        .map_err(|e| format!("cold-start load failed: {e}"))?
        .ok_or_else(|| "no model: document absent or empty".to_string())?;
    println!(
        "{}",
        serde_json::to_string_pretty(&model).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let result = match args.get(1).map(String::as_str) {
        Some("gen") => args
            .get(2)
            .map(|p| generate(p))
            .unwrap_or_else(|| Err("usage: e2e_seed gen <output-state.json>".to_string())),
        Some("dump") => args
            .get(2)
            .map(|p| dump(p))
            .unwrap_or_else(|| Err("usage: e2e_seed dump <state.json>".to_string())),
        _ => Err("usage: e2e_seed <gen <output-state.json> | dump <state.json>>".to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("e2e_seed: {error}");
            ExitCode::FAILURE
        }
    }
}
