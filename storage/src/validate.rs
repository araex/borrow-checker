//! Structural validation for multi-group event sets.
//!
//! The pipeline follows the mandated precedence of storage protocol section
//! 9, in four phases:
//!
//! 1. **Source structure** ([`validate_change_consistency`], raw envelope
//!    validation at decode): every raw envelope is structurally valid and all
//!    events sharing a `change_id` within one source agree on `group_id`,
//!    `by`, `at` and `basis`. Failures are `InvalidData`.
//! 2. **Group invariant** ([`validate_snapshot_invariant`]): every Group
//!    represented in a snapshot or candidate union has exactly one distinct
//!    `group.created` event ID. Distinct creation IDs are counted once per
//!    Group over the RAW events — duplicates are not dropped and byte
//!    conflicts are not hidden. The same creation ID with different bytes
//!    counts once and becomes deferred identity evidence (phase 3), not a
//!    structural error. Failures are `InvalidData`.
//! 3. **Identity classification** ([`dedup_identities`],
//!    [`check_change_groups`]): same event ID with different canonical bytes,
//!    an event ID reassigned to another `change_id`, or one `change_id` with
//!    different complete event groups across sources is `IdConflict`. Only
//!    identical duplicates collapse.
//! 4. **Core**: the caller runs the [`Reducer`] over the deduplicated
//!    candidate (sync, import, restore). Append does not re-run core.
//!
//! [`union_candidate`] composes phases 1-3 over two sources (an existing log
//! and an incoming batch/file/snapshot); [`validate_snapshot`] runs them over
//! one source standing alone; [`validate_import_candidate`] is the shared
//! Group-import gate (protocol section 8 steps 1-3).

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

use crate::StorageError;
use crate::envelope::Envelope;

/// The domain event type for Group creation.
pub const GROUP_CREATED_TYPE: &str = "group.created";
/// The domain event type for member addition.
pub const MEMBER_ADDED_TYPE: &str = "member.added";

/// The deduplicated result of the candidate-union pipeline.
pub struct CandidateUnion {
    /// The deduplicated union: the existing events first, then the new
    /// incoming events in incoming order.
    pub union: Vec<Envelope>,
    /// The incoming events not already present in the existing source
    /// (identical duplicates collapsed), in incoming order.
    pub added: Vec<Envelope>,
}

/// Phase 1 — source metadata: validates that all events sharing a
/// `change_id` within one source agree on `group_id`, `by`, `at`, and `basis`
/// (complete-change consistency). Mixed metadata within one change is
/// `InvalidData`; the same `change_id` with different metadata ACROSS sources
/// is an identity conflict (phase 3), not a structural error.
pub fn validate_change_consistency(envelopes: &[Envelope]) -> Result<(), StorageError> {
    let mut first_of_change: BTreeMap<Uuid, &Envelope> = BTreeMap::new();
    for envelope in envelopes {
        match first_of_change.get(&envelope.change_id()) {
            Some(first) => {
                if first.group_id() != envelope.group_id() {
                    return Err(StorageError::InvalidData(format!(
                        "change {} mixes group {} and {}",
                        envelope.change_id(),
                        first.group_id(),
                        envelope.group_id()
                    )));
                }
                if first.header().by != envelope.header().by {
                    return Err(StorageError::InvalidData(format!(
                        "change {} mixes actors {:?} and {:?}",
                        envelope.change_id(),
                        first.header().by,
                        envelope.header().by
                    )));
                }
                if first.header().at != envelope.header().at {
                    return Err(StorageError::InvalidData(format!(
                        "change {} mixes timestamps {:?} and {:?}",
                        envelope.change_id(),
                        first.header().at,
                        envelope.header().at
                    )));
                }
                if first.header().basis != envelope.header().basis {
                    return Err(StorageError::InvalidData(format!(
                        "change {} mixes basis sets",
                        envelope.change_id()
                    )));
                }
            }
            None => {
                first_of_change.insert(envelope.change_id(), envelope);
            }
        }
    }
    Ok(())
}

/// Phase 2 — the per-Group creation invariant over one snapshot's RAW events
/// (duplicates not dropped, byte conflicts not hidden).
///
/// Distinct creation event IDs are counted once per Group regardless of byte
/// equality: the same creation ID with different bytes counts once and is
/// deferred to phase 3 as `IdConflict` evidence. Different creation IDs in
/// one Group, or a represented Group with no creation, are `InvalidData`.
pub fn validate_snapshot_invariant(envelopes: &[Envelope]) -> Result<(), StorageError> {
    let mut creations: BTreeMap<Uuid, BTreeSet<Uuid>> = BTreeMap::new();
    let mut represented: BTreeSet<Uuid> = BTreeSet::new();
    for envelope in envelopes {
        represented.insert(envelope.group_id());
        if envelope.event_type() == GROUP_CREATED_TYPE {
            creations
                .entry(envelope.group_id())
                .or_default()
                .insert(envelope.id());
        }
    }
    for group_id in &represented {
        let count = creations.get(group_id).map_or(0, BTreeSet::len);
        if count != 1 {
            return Err(StorageError::InvalidData(format!(
                "group {group_id} has {count} distinct creation event IDs in the snapshot, expected exactly one"
            )));
        }
    }
    Ok(())
}

/// Phase 3a — per-event identity classification over raw events (one source
/// or a raw union): the same event ID with different canonical bytes is
/// `IdConflict`; identical duplicates collapse. Returns the deduplicated
/// events (first occurrence wins, order preserved).
pub fn dedup_identities(envelopes: &[Envelope]) -> Result<Vec<Envelope>, StorageError> {
    let mut seen: BTreeMap<Uuid, &[u8]> = BTreeMap::new();
    let mut out: Vec<Envelope> = Vec::with_capacity(envelopes.len());
    for envelope in envelopes {
        match seen.get(&envelope.id()) {
            Some(bytes) => {
                if *bytes != envelope.canonical_bytes() {
                    return Err(StorageError::IdConflict(format!(
                        "event {} appears with different content",
                        envelope.id()
                    )));
                }
                // Identical duplicate: collapse.
            }
            None => {
                seen.insert(envelope.id(), envelope.canonical_bytes());
                out.push(envelope.clone());
            }
        }
    }
    Ok(out)
}

/// Phase 3b — complete-change-group identity across two sources: a
/// `change_id` present in both must have the same complete event group (same
/// event IDs with equal canonical bytes; event order is not part of
/// identity), and an event ID may not be reassigned to another `change_id`.
/// Different complete groups are `IdConflict`; a subset is not an identical
/// retry. Runs after phase 3a, so every event ID carries consistent bytes
/// everywhere and dropping identical duplicates cannot hide a conflict.
pub fn check_change_groups(
    incoming: &[Envelope],
    existing: &[Envelope],
) -> Result<(), StorageError> {
    fn groups(events: &[Envelope]) -> BTreeMap<Uuid, BTreeMap<Uuid, Vec<u8>>> {
        let mut map: BTreeMap<Uuid, BTreeMap<Uuid, Vec<u8>>> = BTreeMap::new();
        for e in events {
            map.entry(e.change_id())
                .or_default()
                .insert(e.id(), e.canonical_bytes().to_vec());
        }
        map
    }
    let incoming_groups = groups(incoming);
    let existing_groups = groups(existing);
    for (change_id, incoming_group) in &incoming_groups {
        if let Some(existing_group) = existing_groups.get(change_id)
            && existing_group != incoming_group
        {
            return Err(StorageError::IdConflict(format!(
                "change {change_id} has different complete event groups across sources"
            )));
        }
    }
    // Defense in depth: an event ID present in both sources under different
    // change_ids with equal bytes (impossible for canonical envelopes, since
    // change_id is part of the bytes).
    for e in incoming {
        if let Some(other) = existing.iter().find(|x| x.id() == e.id())
            && other.change_id() != e.change_id()
        {
            return Err(StorageError::IdConflict(format!(
                "event {} is assigned to different change IDs across sources",
                e.id()
            )));
        }
    }
    Ok(())
}

/// The full candidate-union pipeline over two raw sources with the mandated
/// precedence: source metadata `InvalidData`, then the candidate-union Group
/// invariant `InvalidData`, then identity classification `IdConflict`. Only
/// identical duplicates collapse. Returns the deduplicated union and the
/// incoming events that are new.
pub fn union_candidate(
    existing: &[Envelope],
    incoming: &[Envelope],
) -> Result<CandidateUnion, StorageError> {
    // Phase 1: source metadata of both sources.
    validate_change_consistency(existing)?;
    validate_change_consistency(incoming)?;
    // Phase 2: the union's per-Group invariant over the RAW union — no
    // duplicates dropped, no byte conflicts hidden (cases 24, 118, 119).
    let mut raw: Vec<Envelope> = Vec::with_capacity(existing.len() + incoming.len());
    raw.extend(existing.iter().cloned());
    raw.extend(incoming.iter().cloned());
    validate_snapshot_invariant(&raw)?;
    // Phase 3a: per-event identity over the raw union — same ID with
    // different bytes is IdConflict, within one source and across sources
    // (cases 16, 94, 130, 137). Only identical duplicates collapse.
    let union = dedup_identities(&raw)?;
    // Phase 3b: complete-change-group identity across sources, compared
    // before identical duplicates are dropped so a conflicting event cannot
    // be hidden (cases 19, 71, 101, 102). Phase 3a guarantees every event ID
    // carries consistent bytes, so collapsing identical duplicates cannot
    // hide a group difference.
    check_change_groups(incoming, existing)?;
    let existing_ids: BTreeSet<Uuid> = existing.iter().map(|e| e.id()).collect();
    let mut seen_incoming: BTreeSet<Uuid> = BTreeSet::new();
    let mut added: Vec<Envelope> = Vec::new();
    for envelope in incoming {
        if existing_ids.contains(&envelope.id()) || !seen_incoming.insert(envelope.id()) {
            continue;
        }
        added.push(envelope.clone());
    }
    Ok(CandidateUnion { union, added })
}

/// Full validation of one source standing alone (a transfer file, a restored
/// backup): source metadata, the snapshot's own Group invariant, then
/// identity classification. Returns the deduplicated events.
pub fn validate_snapshot(envelopes: &[Envelope]) -> Result<Vec<Envelope>, StorageError> {
    validate_change_consistency(envelopes)?;
    validate_snapshot_invariant(envelopes)?;
    dedup_identities(envelopes)
}

/// The shared Group-import gate (protocol section 8 steps 1-3) with the
/// section 9 import precedence: source-structure `InvalidData` — the file's
/// and the local log's own metadata and Group invariant, each standing alone
/// (cases 120, 140) — then the candidate-union invariant `InvalidData`
/// (case 119), then identity classification `IdConflict` (cases 94, 101,
/// 102, 104, 121, 130). All of it runs before the no-op return and before
/// core.
pub fn validate_import_candidate(
    local: &[Envelope],
    incoming: &[Envelope],
) -> Result<CandidateUnion, StorageError> {
    validate_change_consistency(incoming)?;
    validate_snapshot_invariant(incoming)?;
    validate_change_consistency(local)?;
    validate_snapshot_invariant(local)?;
    union_candidate(local, incoming)
}

/// Validates the same-Group scope of `basis` references for an append batch.
///
/// Only the scope check stays in storage: a basis change KNOWN to belong to
/// a different Group is `InvalidData`. A basis change absent from the local
/// log is not rejected here — causal closure is the core's domain, and the
/// referenced change may arrive in a later batch or fetch.
pub fn validate_basis_scope(
    envelopes: &[Envelope],
    existing: &[Envelope],
) -> Result<(), StorageError> {
    let mut change_group: BTreeMap<Uuid, Uuid> = BTreeMap::new();
    for envelope in existing {
        change_group
            .entry(envelope.change_id())
            .or_insert(envelope.group_id());
    }
    for envelope in envelopes {
        change_group
            .entry(envelope.change_id())
            .or_insert(envelope.group_id());
    }
    for envelope in envelopes {
        for basis_id in &envelope.header().basis {
            if let Some(group_id) = change_group.get(basis_id)
                && *group_id != envelope.group_id()
            {
                return Err(StorageError::InvalidData(format!(
                    "event {} basis change {} belongs to group {}, not {}",
                    envelope.id(),
                    basis_id,
                    group_id,
                    envelope.group_id()
                )));
            }
            // Unknown basis changes are deferred to the core's causal
            // closure check.
        }
    }
    Ok(())
}

/// Checks that every event ID in `required` appears in `container` with
/// identical canonical bytes.
pub fn contains_envelopes(container: &[Envelope], required: &[Envelope]) -> bool {
    required.iter().all(|event| {
        container.iter().any(|candidate| {
            candidate.id() == event.id() && candidate.canonical_bytes() == event.canonical_bytes()
        })
    })
}

/// Returns the events in `incoming` whose IDs are absent from `local`.
pub fn delta_against(local: &[Envelope], incoming: &[Envelope]) -> Vec<Envelope> {
    incoming
        .iter()
        .filter(|event| !local.iter().any(|item| item.id() == event.id()))
        .cloned()
        .collect()
}

/// Groups events by their `group_id`.
pub fn groups_of(envelopes: &[Envelope]) -> BTreeMap<Uuid, Vec<Envelope>> {
    let mut groups: BTreeMap<Uuid, Vec<Envelope>> = BTreeMap::new();
    for envelope in envelopes {
        groups
            .entry(envelope.group_id())
            .or_default()
            .push(envelope.clone());
    }
    groups
}
