//! Full-candidate validation and replay — the storage-facing reducer.
//!
//! [`validate_candidate`] is the real pre-integration validator storage calls
//! on the complete candidate union (existing history plus incoming changes)
//! BEFORE any ref mutation, and on import/export replay. It validates the
//! causal DAG, group-scoped references, actors and financial semantics of the
//! whole candidate, independent of input order, and rejects without mutating
//! anything: the model is built from scratch and only returned on success.
//!
//! Invariants enforced (delivery contract):
//! - Dataset-wide unique event IDs; one group per change ID; all events of a
//!   change share `group_id`, `by`, `at` and `basis`.
//! - Exactly one `group.created` per Group; its change has an empty basis and
//!   registers the creator (`member.added` with `member_id == by`,
//!   self-authored). Every other change has a non-empty same-Group basis.
//! - The basis graph is acyclic; `corrects` names a strict causal ancestor
//!   change of the same Group; `previous` links are same-record, same-Group
//!   and inside the causal context (basis closure or the same change).
//! - Actors of new changes are members active in the basis closure; the
//!   literal "unknown" is accepted only as imported history (core commands
//!   never emit it). The creation change is self-authored by the creator.
//! - Member and financial references resolve within the event's Group and
//!   its basis causal context; removed members stay resolvable for history,
//!   but new writes require active members in the basis. The atomic Group
//!   creation change is the single exception: its same-change creator
//!   registration satisfies references to the creator. Concurrent
//!   expense/removal history stays valid because each event is checked
//!   against its own context, never against the final state.
//! - Money is exact: positive decimal strings within limits, whole payment
//!   units where required, reduced fraction ratios, split totals matching the
//!   amount exactly, and settlements whose converted obligation matches
//!   `amount * exchange_rate` exactly (same currency implies rate one).
//! - Expense records with more than one causal head are open disputes;
//!   resolution events (full replacement or deletion whose `previous` covers
//!   every head) merge them back to one head.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::str::FromStr;

use bigdecimal::BigDecimal;
use num_bigint::BigInt;
use uuid::Uuid;

use crate::accounting::{Exact, MAX_DECIMAL_SCALE, exact_decimal};
use crate::domain::{
    Dispute, DisputeChoice, DomainEvent, EventEnvelope, Expense, Group, Member, Ratio,
    ResolutionOutcome, Settlement, SplitKind,
};
use crate::wire;
use crate::{Model, apply_envelope};

/// Largest accepted amount in currency units (matches command validation).
const MAX_AMOUNT: &str = "1000000000000.00";

fn max_amount() -> BigDecimal {
    BigDecimal::from_str(MAX_AMOUNT).expect("valid maximum amount")
}

fn check_amount(amount: &BigDecimal, what: &str) -> Result<(), String> {
    if amount <= &BigDecimal::from(0) {
        return Err(format!("{what} must be positive"));
    }
    let (_, scale) = amount.as_bigint_and_scale();
    if !(-MAX_DECIMAL_SCALE..=MAX_DECIMAL_SCALE).contains(&scale) {
        return Err(format!("{what} has an out-of-range decimal scale"));
    }
    if amount > &max_amount() {
        return Err(format!("{what} is too large"));
    }
    Ok(())
}

fn is_whole_payment_unit(amount: &BigDecimal) -> bool {
    let cents = exact_decimal(amount) * BigInt::from(100);
    cents.denom() == &BigInt::from(1)
}

fn check_currency(currency: &str, what: &str) -> Result<(), String> {
    if currency.trim().is_empty() || currency.trim() != currency {
        return Err(format!("{what} currency is empty or not trimmed"));
    }
    Ok(())
}

/// Exact financial validation of one expense payload.
fn validate_expense_money(expense: &Expense) -> Result<(), String> {
    check_amount(&expense.money.amount, "expense amount")?;
    check_currency(&expense.currency, "expense")?;
    // Optional manual conversion (fx-multi-currency design): all three fields
    // together or none; exact frozen math; distinct currencies; splits then
    // cover the CONVERTED amount in the converted currency. The trio lives in
    // the money unit.
    let tracking_amount = match (
        &expense.money.exchange_rate,
        &expense.money.converted_amount,
        &expense.money.converted_currency,
    ) {
        (Some(rate), Some(converted), Some(converted_currency)) => {
            if !rate.is_reduced() {
                return Err(format!("expense exchange rate {rate} is not reduced"));
            }
            check_currency(converted_currency, "expense converted currency")?;
            if converted_currency == &expense.currency {
                return Err(
                    "expense conversion currency must differ from the expense currency".to_string(),
                );
            }
            check_amount(converted, "expense converted amount")?;
            if !is_whole_payment_unit(converted) {
                return Err("expense converted amount is not a whole payment unit".to_string());
            }
            let expected = crate::accounting::round_to_payment_unit(
                &(exact_decimal(&expense.money.amount) * rate.rational()),
            );
            if exact_decimal(&expected) != exact_decimal(converted) {
                return Err(format!(
                    "expense converted amount {converted} does not match amount {} at rate {rate}",
                    expense.money.amount
                ));
            }
            converted.clone()
        }
        (None, None, None) => expense.money.amount.clone(),
        _ => return Err("expense conversion fields must be all present or all absent".to_string()),
    };
    if expense.money.splits.is_empty() {
        return Err("expense has no splits".to_string());
    }
    let mut seen = BTreeSet::new();
    if expense
        .money
        .splits
        .iter()
        .any(|split| !seen.insert(split.member_id))
    {
        return Err("duplicate member in the split".to_string());
    }
    let mut fixed_sum = BigDecimal::from(0);
    let mut ratio_sum = Exact::from_integer(BigInt::from(0));
    let mut has_ratio = false;
    for split in &expense.money.splits {
        match &split.kind {
            SplitKind::Fixed(amount) => {
                check_amount(amount, "fixed share")?;
                if !is_whole_payment_unit(amount) {
                    return Err("fixed share is not a whole payment unit".to_string());
                }
                fixed_sum += amount;
            }
            SplitKind::Ratio(ratio) => {
                if !ratio.is_reduced() {
                    return Err(format!("ratio {ratio} is not reduced"));
                }
                has_ratio = true;
                ratio_sum += ratio.rational();
            }
        }
    }
    if has_ratio {
        if fixed_sum >= tracking_amount {
            return Err("fixed shares already cover the total".to_string());
        }
        if ratio_sum != Exact::from_integer(BigInt::from(1)) {
            return Err("split ratios do not total 1".to_string());
        }
    } else if fixed_sum != tracking_amount {
        return Err("fixed shares do not total the amount".to_string());
    }
    Ok(())
}

/// Exact financial validation of one settlement payload, including the
/// converted obligation and rate.
fn validate_settlement_money(settlement: &Settlement) -> Result<(), String> {
    if settlement.from == settlement.to {
        return Err("settlement payer and receiver must differ".to_string());
    }
    check_amount(&settlement.amount, "settlement amount")?;
    if !is_whole_payment_unit(&settlement.amount) {
        return Err("settlement amount is not a whole payment unit".to_string());
    }
    check_currency(&settlement.currency, "settlement")?;
    check_amount(&settlement.obligation_amount, "settlement obligation")?;
    if !is_whole_payment_unit(&settlement.obligation_amount) {
        return Err("settlement obligation is not a whole payment unit".to_string());
    }
    check_currency(&settlement.obligation_currency, "settlement obligation")?;
    let rate = &settlement.exchange_rate;
    if !rate.is_reduced() {
        return Err(format!("exchange rate {rate} is not reduced"));
    }
    let converted = exact_decimal(&settlement.amount) * rate.rational();
    if converted != exact_decimal(&settlement.obligation_amount) {
        return Err(format!(
            "settlement obligation {} {} does not equal {} {} converted at {rate}",
            settlement.obligation_amount,
            settlement.obligation_currency,
            settlement.amount,
            settlement.currency,
        ));
    }
    if settlement.currency == settlement.obligation_currency && *rate != Ratio::one() {
        return Err("same-currency settlement must use a rate of 1/1".to_string());
    }
    Ok(())
}

/// Kind rank used to order independent events inside one change so that
/// creation always applies before the records that reference it.
fn kind_rank(payload: &DomainEvent) -> u8 {
    match payload {
        DomainEvent::GroupCreated { .. } => 0,
        DomainEvent::MemberAdded { .. } => 1,
        DomainEvent::MemberRenamed { .. } => 2,
        DomainEvent::MemberRemoved { .. } => 3,
        DomainEvent::GroupRenamed { .. } => 4,
        DomainEvent::GroupHomeCurrencySet { .. } => 4,
        DomainEvent::ExpenseCreated { .. } => 5,
        DomainEvent::ExpenseUpdated { .. } => 6,
        DomainEvent::ExpenseDeleted { .. } => 7,
        DomainEvent::ExpenseResolved { outcome, .. } => match outcome {
            ResolutionOutcome::Replacement { .. } => 6,
            ResolutionOutcome::Deletion => 7,
        },
        DomainEvent::SettlementRecorded { .. } => 8,
    }
}

/// The indexed candidate under validation.
struct Candidate<'a> {
    envelopes: &'a [EventEnvelope],
    by_id: HashMap<Uuid, usize>,
    /// change ID → event indices, in input order.
    change_events: BTreeMap<Uuid, Vec<usize>>,
    change_group: BTreeMap<Uuid, Uuid>,
    /// change ID → position in the topological order.
    topo_pos: HashMap<Uuid, usize>,
    /// change ID → events in application order (indices into `envelopes`).
    change_order: HashMap<Uuid, Vec<usize>>,
    /// change ID → strict ancestors (basis closure, not including itself).
    ancestors: HashMap<Uuid, BTreeSet<Uuid>>,
}

impl<'a> Candidate<'a> {
    fn envelope(&self, index: usize) -> &'a EventEnvelope {
        &self.envelopes[index]
    }

    fn build(envelopes: &'a [EventEnvelope]) -> Result<Candidate<'a>, String> {
        let mut by_id = HashMap::new();
        let mut change_events: BTreeMap<Uuid, Vec<usize>> = BTreeMap::new();
        let mut change_group: BTreeMap<Uuid, Uuid> = BTreeMap::new();
        for (index, envelope) in envelopes.iter().enumerate() {
            if by_id.insert(envelope.id, index).is_some() {
                return Err(format!("duplicate event ID {}", envelope.id));
            }
            if envelope.event_type != envelope.payload.event_type() {
                return Err(format!(
                    "event {} type '{}' does not match its payload",
                    envelope.id, envelope.event_type
                ));
            }
            let events = change_events.entry(envelope.change_id).or_default();
            if let Some(&first) = events.first() {
                let head = &envelopes[first];
                if head.group_id != envelope.group_id
                    || head.by != envelope.by
                    || head.at != envelope.at
                    || head.basis != envelope.basis
                {
                    return Err(format!(
                        "change {} events do not share group_id, by, at and basis",
                        envelope.change_id
                    ));
                }
            }
            events.push(index);
            if let Some(previous_group) = change_group.insert(envelope.change_id, envelope.group_id)
                && previous_group != envelope.group_id
            {
                return Err(format!(
                    "change {} spans groups {previous_group} and {}",
                    envelope.change_id, envelope.group_id
                ));
            }
        }
        for (change_id, events) in &change_events {
            let basis = &envelopes[events[0]].basis;
            let mut sorted = basis.clone();
            sorted.sort();
            sorted.dedup();
            if sorted != *basis {
                return Err(format!(
                    "change {change_id} basis is not sorted and distinct"
                ));
            }
            if basis.contains(change_id) {
                return Err(format!("change {change_id} lists itself in its basis"));
            }
        }
        Ok(Candidate {
            envelopes,
            by_id,
            change_events,
            change_group,
            topo_pos: HashMap::new(),
            change_order: HashMap::new(),
            ancestors: HashMap::new(),
        })
    }

    /// Structural Group rules: exactly one creation per represented Group,
    /// atomic creator registration, empty creation basis, non-empty basis for
    /// every other change, fresh record IDs.
    fn validate_structure(&self) -> Result<(), String> {
        let mut creations: HashMap<Uuid, usize> = HashMap::new();
        let mut member_adds: HashMap<Uuid, usize> = HashMap::new();
        let mut expense_creates: HashMap<Uuid, usize> = HashMap::new();
        let mut record_events: HashMap<Uuid, usize> = HashMap::new();
        for envelope in self.envelopes {
            match &envelope.payload {
                DomainEvent::GroupCreated { group_id, .. } => {
                    if *group_id != envelope.group_id {
                        return Err(format!(
                            "group.created payload group_id {group_id} does not match envelope group {}",
                            envelope.group_id
                        ));
                    }
                    *creations.entry(*group_id).or_default() += 1;
                }
                DomainEvent::MemberAdded { member_id, .. } => {
                    *member_adds.entry(*member_id).or_default() += 1;
                }
                DomainEvent::ExpenseCreated { expense } => {
                    *expense_creates.entry(expense.id).or_default() += 1;
                }
                _ => {}
            }
            *record_events.entry(envelope.record_id()).or_default() += 1;
        }
        for (group_id, count) in &creations {
            if *count != 1 {
                return Err(format!(
                    "group {group_id} has {count} creations, expected exactly one"
                ));
            }
        }
        for envelope in self.envelopes {
            if !creations.contains_key(&envelope.group_id) {
                return Err(format!(
                    "event {} references group {} without a creation",
                    envelope.id, envelope.group_id
                ));
            }
        }
        for (member_id, count) in &member_adds {
            if *count != 1 {
                return Err(format!("member {member_id} is added {count} times"));
            }
        }
        // One creation per record: an expense or settlement record may only
        // ever be introduced once (updates/deletes reference it afterwards).
        for (expense_id, count) in &expense_creates {
            if *count != 1 {
                return Err(format!("expense {expense_id} is created {count} times"));
            }
        }
        for envelope in self.envelopes {
            if let DomainEvent::SettlementRecorded { settlement } = &envelope.payload
                && record_events.get(&settlement.id) != Some(&1)
            {
                return Err(format!(
                    "settlement {} has more than one event",
                    settlement.id
                ));
            }
        }
        // Per-change creation rules.
        for (change_id, events) in &self.change_events {
            let first = self.envelope(events[0]);
            let is_creation = events
                .iter()
                .any(|&i| matches!(self.envelope(i).payload, DomainEvent::GroupCreated { .. }));
            if is_creation {
                if !first.basis.is_empty() {
                    return Err(format!(
                        "creation change {change_id} must have an empty basis"
                    ));
                }
                let by = first
                    .by_uuid()
                    .ok_or_else(|| format!("creation change {change_id} is not self-authored"))?;
                let creator_registered = events.iter().any(|&i| {
                    matches!(
                        &self.envelope(i).payload,
                        DomainEvent::MemberAdded { member_id, .. } if *member_id == by
                    )
                });
                if !creator_registered {
                    return Err(format!(
                        "creation change {change_id} does not register its creator {by}"
                    ));
                }
            } else if first.basis.is_empty() {
                return Err(format!(
                    "change {change_id} of an existing group must have a non-empty basis"
                ));
            }
        }
        Ok(())
    }

    /// Causal graph: basis references, acyclicity, topological orders and
    /// ancestor closures.
    fn build_causal(&mut self) -> Result<(), String> {
        // Basis references must exist and stay inside the change's Group.
        for (change_id, events) in &self.change_events {
            let group_id = self.change_group[change_id];
            for basis_id in &self.envelope(events[0]).basis {
                match self.change_group.get(basis_id) {
                    None => {
                        return Err(format!(
                            "change {change_id} basis references unknown change {basis_id}"
                        ));
                    }
                    Some(&basis_group) if basis_group != group_id => {
                        return Err(format!(
                            "change {change_id} basis references cross-group change {basis_id}"
                        ));
                    }
                    _ => {}
                }
            }
        }
        // Kahn topological sort over basis edges (basis change → dependent).
        // Independent changes apply in input order so a storage-ordered
        // history replays in emission order.
        let first_index = |id: &Uuid| self.change_events[id].iter().min().copied().unwrap_or(0);
        let mut indegree: HashMap<Uuid, usize> =
            self.change_events.keys().map(|id| (*id, 0)).collect();
        let mut dependents: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for (change_id, events) in &self.change_events {
            for basis_id in &self.envelope(events[0]).basis {
                *indegree.get_mut(change_id).expect("change indexed") += 1;
                dependents.entry(*basis_id).or_default().push(*change_id);
            }
        }
        let mut available: BTreeSet<(usize, Uuid)> = indegree
            .iter()
            .filter(|(_, degree)| **degree == 0)
            .map(|(id, _)| (first_index(id), *id))
            .collect();
        let mut order = Vec::with_capacity(self.change_events.len());
        while let Some((_, change_id)) = available.pop_first() {
            order.push(change_id);
            if let Some(next) = dependents.get(&change_id) {
                for dependent in next {
                    let degree = indegree.get_mut(dependent).expect("change indexed");
                    *degree -= 1;
                    if *degree == 0 {
                        available.insert((first_index(dependent), *dependent));
                    }
                }
            }
        }
        if order.len() != self.change_events.len() {
            return Err("causal cycle detected in change basis graph".to_string());
        }
        for (position, change_id) in order.iter().enumerate() {
            self.topo_pos.insert(*change_id, position);
        }
        // Ancestor closures (strict): memoized DFS over basis edges.
        fn closure(
            change_id: Uuid,
            basis_of: &HashMap<Uuid, Vec<Uuid>>,
            memo: &mut HashMap<Uuid, BTreeSet<Uuid>>,
            visiting: &mut BTreeSet<Uuid>,
        ) -> Result<BTreeSet<Uuid>, String> {
            if let Some(cached) = memo.get(&change_id) {
                return Ok(cached.clone());
            }
            if !visiting.insert(change_id) {
                return Err("causal cycle detected in change basis graph".to_string());
            }
            let mut result = BTreeSet::new();
            if let Some(basis) = basis_of.get(&change_id) {
                for basis_id in basis {
                    result.insert(*basis_id);
                    result.extend(closure(*basis_id, basis_of, memo, visiting)?);
                }
            }
            visiting.remove(&change_id);
            memo.insert(change_id, result.clone());
            Ok(result)
        }
        let basis_of: HashMap<Uuid, Vec<Uuid>> = self
            .change_events
            .iter()
            .map(|(id, events)| (*id, self.envelope(events[0]).basis.clone()))
            .collect();
        let mut memo = HashMap::new();
        for change_id in self.change_events.keys() {
            let ancestors = closure(*change_id, &basis_of, &mut memo, &mut BTreeSet::new())?;
            self.ancestors.insert(*change_id, ancestors);
        }
        // Intra-change application order: topological over `previous` edges
        // inside the change, ties broken by (kind rank, input position) so
        // creation applies before the records that reference it and a
        // storage-ordered history replays in emission order.
        for (change_id, events) in &self.change_events {
            let in_change: BTreeSet<Uuid> = events.iter().map(|&i| self.envelope(i).id).collect();
            let mut indegree: HashMap<Uuid, usize> = in_change.iter().map(|id| (*id, 0)).collect();
            let mut dependents: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
            for &index in events {
                let envelope = self.envelope(index);
                for previous in &envelope.previous {
                    if in_change.contains(previous) {
                        *indegree.get_mut(&envelope.id).expect("event indexed") += 1;
                        dependents.entry(*previous).or_default().push(envelope.id);
                    }
                }
            }
            let rank_of = |id: &Uuid| {
                let index = self.by_id[id];
                (kind_rank(&self.envelope(index).payload), index)
            };
            let mut available: BTreeSet<(u8, usize)> = indegree
                .iter()
                .filter(|(_, degree)| **degree == 0)
                .map(|(id, _)| rank_of(id))
                .collect();
            let mut ordered = Vec::with_capacity(events.len());
            while let Some((_, index)) = available.pop_first() {
                ordered.push(index);
                let event_id = self.envelope(index).id;
                if let Some(next) = dependents.get(&event_id) {
                    for dependent in next {
                        let degree = indegree.get_mut(dependent).expect("event indexed");
                        *degree -= 1;
                        if *degree == 0 {
                            available.insert(rank_of(dependent));
                        }
                    }
                }
            }
            if ordered.len() != events.len() {
                return Err(format!(
                    "causal cycle detected inside change {change_id} previous links"
                ));
            }
            self.change_order.insert(*change_id, ordered);
        }
        Ok(())
    }

    /// `previous` and `corrects` link validation.
    fn validate_links(&self) -> Result<(), String> {
        for (change_id, events) in &self.change_events {
            let ancestors = &self.ancestors[change_id];
            let order = &self.change_order[change_id];
            let position_of: HashMap<Uuid, usize> = order
                .iter()
                .enumerate()
                .map(|(position, &index)| (self.envelope(index).id, position))
                .collect();
            for &index in events {
                let envelope = self.envelope(index);
                for previous in &envelope.previous {
                    let Some(&previous_index) = self.by_id.get(previous) else {
                        return Err(format!(
                            "event {} previous references unknown event {previous}",
                            envelope.id
                        ));
                    };
                    let prior = self.envelope(previous_index);
                    if prior.group_id != envelope.group_id {
                        return Err(format!(
                            "event {} previous references cross-group event {previous}",
                            envelope.id
                        ));
                    }
                    if prior.record_id() != envelope.record_id() {
                        return Err(format!(
                            "event {} previous references a different record",
                            envelope.id
                        ));
                    }
                    let prior_change = prior.change_id;
                    if prior_change == *change_id {
                        if position_of[previous] >= position_of[&envelope.id] {
                            return Err(format!(
                                "event {} previous must point to an earlier event of the same change",
                                envelope.id
                            ));
                        }
                    } else if !ancestors.contains(&prior_change) {
                        return Err(format!(
                            "event {} previous references event {previous} outside its causal context",
                            envelope.id
                        ));
                    }
                }
                if let Some(corrects) = envelope.corrects {
                    if corrects == *change_id {
                        return Err(format!("event {} corrects its own change", envelope.id));
                    }
                    match self.change_group.get(&corrects) {
                        None => {
                            return Err(format!(
                                "event {} corrects unknown change {corrects}",
                                envelope.id
                            ));
                        }
                        Some(&group) if group != envelope.group_id => {
                            return Err(format!(
                                "event {} corrects cross-group change {corrects}",
                                envelope.id
                            ));
                        }
                        _ => {}
                    }
                    if !ancestors.contains(&corrects) {
                        return Err(format!(
                            "event {} corrects change {corrects} outside its causal context",
                            envelope.id
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// Member activity in a change's basis causal context (strict ancestors
    /// only): actors and member references must be active in the basis, never
    /// in the change's own events.
    fn member_states(&self, change_id: Uuid) -> HashMap<Uuid, bool> {
        let group_id = self.change_group[&change_id];
        let context: BTreeSet<Uuid> = self.ancestors[&change_id].clone();
        let mut events: Vec<usize> = Vec::new();
        for context_change in &context {
            if self.change_group[context_change] != group_id {
                continue;
            }
            if let Some(order) = self.change_order.get(context_change) {
                events.extend(order.iter().copied());
            }
        }
        events.sort_by_key(|&index| {
            let envelope = self.envelope(index);
            (
                self.topo_pos[&envelope.change_id],
                self.change_order[&envelope.change_id]
                    .iter()
                    .position(|&i| i == index)
                    .unwrap_or(0),
            )
        });
        let mut states: HashMap<Uuid, bool> = HashMap::new();
        for index in events {
            let envelope = self.envelope(index);
            match &envelope.payload {
                DomainEvent::MemberAdded { member_id, .. }
                | DomainEvent::MemberRenamed { member_id, .. } => {
                    states.insert(*member_id, true);
                }
                DomainEvent::MemberRemoved { member_id } => {
                    states.insert(*member_id, false);
                }
                _ => {}
            }
        }
        states
    }

    /// Semantic validation of every event against its own causal context.
    fn validate_semantics(&self) -> Result<(), String> {
        // Dataset-wide record creation map for existence checks.
        for (change_id, events) in &self.change_events {
            let first = self.envelope(events[0]);
            let is_creation = events
                .iter()
                .any(|&i| matches!(self.envelope(i).payload, DomainEvent::GroupCreated { .. }));
            // Actor check (per change; all events share `by`).
            if is_creation {
                // Self-authorship was verified in validate_structure.
            } else if !first.is_unknown_actor() {
                let actor = first.by_uuid().ok_or_else(|| {
                    format!("change {change_id} actor is not a UUID or 'unknown'")
                })?;
                let states = self.member_states(*change_id);
                if states.get(&actor) != Some(&true) {
                    return Err(format!(
                        "change {change_id} actor {actor} is not an active member of group {} in its basis",
                        first.group_id
                    ));
                }
            }
            let basis_states = self.member_states(*change_id);
            let active_in_basis = |member_id: &Uuid| basis_states.get(member_id) == Some(&true);
            // Member references in expenses and settlements resolve against
            // the basis causal context only — never the change's own events.
            // The single approved exception is the atomic Group creation
            // change, whose same-change creator registration satisfies
            // references to the creator inside that change.
            let creator = if is_creation { first.by_uuid() } else { None };
            let active = |member_id: &Uuid| {
                active_in_basis(member_id) || creator.as_ref() == Some(member_id)
            };
            // Records introduced in this change's context (for existence
            // checks of updates/deletes).
            let mut context_records: BTreeSet<Uuid> = BTreeSet::new();
            for ancestor in self.ancestors[change_id]
                .iter()
                .chain(std::iter::once(change_id))
            {
                if let Some(order) = self.change_order.get(ancestor) {
                    for &index in order {
                        context_records.insert(self.envelope(index).record_id());
                    }
                }
            }
            for &index in events {
                let envelope = self.envelope(index);
                let group_id = envelope.group_id;
                match &envelope.payload {
                    DomainEvent::GroupCreated { display_name, .. } => {
                        if display_name.trim().is_empty() {
                            return Err(format!("event {} has an empty group name", envelope.id));
                        }
                    }
                    DomainEvent::GroupRenamed { display_name } => {
                        if display_name.trim().is_empty() {
                            return Err(format!("event {} has an empty group name", envelope.id));
                        }
                        if !context_records.contains(&group_id) {
                            return Err(format!(
                                "event {} renames group {group_id} outside its causal context",
                                envelope.id
                            ));
                        }
                    }
                    DomainEvent::GroupHomeCurrencySet { home_currency } => {
                        if home_currency.trim().is_empty() {
                            return Err(format!(
                                "event {} has an empty home currency",
                                envelope.id
                            ));
                        }
                        if !context_records.contains(&group_id) {
                            return Err(format!(
                                "event {} sets home currency of group {group_id} outside its causal context",
                                envelope.id
                            ));
                        }
                    }
                    DomainEvent::MemberAdded {
                        member_id: _,
                        display_name,
                    } => {
                        if display_name.trim().is_empty() {
                            return Err(format!("event {} has an empty member name", envelope.id));
                        }
                    }
                    DomainEvent::MemberRenamed {
                        member_id,
                        display_name,
                    } => {
                        if display_name.trim().is_empty() {
                            return Err(format!("event {} has an empty member name", envelope.id));
                        }
                        if !active_in_basis(member_id) {
                            return Err(format!(
                                "event {} renames member {member_id} who is not active in group {group_id} context",
                                envelope.id
                            ));
                        }
                    }
                    DomainEvent::MemberRemoved { member_id } => {
                        if !active_in_basis(member_id) {
                            return Err(format!(
                                "event {} removes member {member_id} who is not active in group {group_id} context",
                                envelope.id
                            ));
                        }
                    }
                    DomainEvent::ExpenseCreated { expense } => {
                        self.validate_expense_refs(envelope, expense, &active)?;
                    }
                    DomainEvent::ExpenseUpdated {
                        expense_id,
                        expense,
                    } => {
                        if expense.id != *expense_id {
                            return Err(format!(
                                "event {} updates expense {expense_id} with payload id {}",
                                envelope.id, expense.id
                            ));
                        }
                        if !context_records.contains(expense_id) {
                            return Err(format!(
                                "event {} updates unknown expense {expense_id}",
                                envelope.id
                            ));
                        }
                        self.validate_expense_refs(envelope, expense, &active)?;
                    }
                    DomainEvent::ExpenseDeleted { expense_id } => {
                        if !context_records.contains(expense_id) {
                            return Err(format!(
                                "event {} deletes unknown expense {expense_id}",
                                envelope.id
                            ));
                        }
                    }
                    DomainEvent::ExpenseResolved {
                        expense_id,
                        outcome,
                    } => {
                        if !context_records.contains(expense_id) {
                            return Err(format!(
                                "event {} resolves unknown expense {expense_id}",
                                envelope.id
                            ));
                        }
                        if let ResolutionOutcome::Replacement { expense } = outcome {
                            if expense.id != *expense_id {
                                return Err(format!(
                                    "event {} resolves expense {expense_id} with payload id {}",
                                    envelope.id, expense.id
                                ));
                            }
                            self.validate_expense_refs(envelope, expense, &active)?;
                        }
                    }
                    DomainEvent::SettlementRecorded { settlement } => {
                        if settlement.group_id != group_id {
                            return Err(format!(
                                "event {} settlement group {} does not match envelope group {group_id}",
                                envelope.id, settlement.group_id
                            ));
                        }
                        for member_id in [settlement.from, settlement.to] {
                            if !active(&member_id) {
                                return Err(format!(
                                    "event {} references member {member_id} who is not active in group {group_id} context",
                                    envelope.id
                                ));
                            }
                        }
                        validate_settlement_money(settlement)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_expense_refs(
        &self,
        envelope: &EventEnvelope,
        expense: &Expense,
        active: &dyn Fn(&Uuid) -> bool,
    ) -> Result<(), String> {
        let group_id = envelope.group_id;
        if expense.group_id != group_id {
            return Err(format!(
                "event {} expense group {} does not match envelope group {group_id}",
                envelope.id, expense.group_id
            ));
        }
        if !active(&expense.paid_by) {
            return Err(format!(
                "event {} payer {} is not an active member of group {group_id} context",
                envelope.id, expense.paid_by
            ));
        }
        for split in &expense.money.splits {
            if !active(&split.member_id) {
                return Err(format!(
                    "event {} split member {} is not an active member of group {group_id} context",
                    envelope.id, split.member_id
                ));
            }
        }
        validate_expense_money(expense)
    }

    /// Changes in application order (topological; ties broken by first input
    /// position so a storage-ordered history replays in emission order).
    fn application_order(&self) -> Vec<Uuid> {
        let mut changes: Vec<Uuid> = self.change_events.keys().copied().collect();
        changes.sort_by_key(|id| {
            (
                self.topo_pos[id],
                self.change_events[id].iter().min().copied().unwrap_or(0),
            )
        });
        changes
    }
}

/// The record-level value carried by an envelope: `None` for non-expense
/// events, `Deleted` for deletions, `Expense(e)` for create/update and
/// resolution replacements (updates are full replacements).
// Cold replay path; the FX conversion trio grew Expense past clippy's
// large-enum threshold (see ResolutionOutcome).
#[allow(clippy::large_enum_variant)]
enum RecordValue {
    Expense(Expense),
    Deleted,
}

fn record_event_expense(envelope: &EventEnvelope) -> Option<RecordValue> {
    match &envelope.payload {
        DomainEvent::ExpenseCreated { expense } | DomainEvent::ExpenseUpdated { expense, .. } => {
            Some(RecordValue::Expense(expense.clone()))
        }
        DomainEvent::ExpenseDeleted { .. } => Some(RecordValue::Deleted),
        DomainEvent::ExpenseResolved { outcome, .. } => match outcome {
            ResolutionOutcome::Replacement { expense } => {
                Some(RecordValue::Expense(expense.clone()))
            }
            ResolutionOutcome::Deletion => Some(RecordValue::Deleted),
        },
        _ => None,
    }
}

/// Strict event-level ancestors of `id`, following `previous` links.
fn event_ancestors(candidate: &Candidate, id: Uuid) -> BTreeSet<Uuid> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![id];
    while let Some(current) = stack.pop() {
        if !seen.insert(current) {
            continue;
        }
        if let Some(&index) = candidate.by_id.get(&current) {
            stack.extend(candidate.envelope(index).previous.iter().copied());
        }
    }
    seen.remove(&id);
    seen
}

/// Application rank of every event: (topo position of its change, index
/// within the change's application order). Computed once per replay.
fn event_rank(candidate: &Candidate) -> HashMap<Uuid, (usize, usize)> {
    let mut rank = HashMap::new();
    for (change_id, order) in &candidate.change_order {
        let pos = candidate.topo_pos.get(change_id).copied().unwrap_or(0);
        for (i, &index) in order.iter().enumerate() {
            rank.insert(candidate.envelope(index).id, (pos, i));
        }
    }
    rank
}

/// The expense version of `record_id` at the common ancestor of the given
/// head events (the merge base), if such a record event exists there.
fn common_base_expense(
    candidate: &Candidate,
    rank: &HashMap<Uuid, (usize, usize)>,
    heads: &BTreeSet<Uuid>,
    record_id: Uuid,
) -> Option<RecordValue> {
    let mut common: Option<BTreeSet<Uuid>> = None;
    for head in heads {
        let ancestors = event_ancestors(candidate, *head);
        common = Some(match common {
            None => ancestors,
            Some(c) => c.intersection(&ancestors).copied().collect(),
        });
    }
    let mut best: Option<((usize, usize), RecordValue)> = None;
    for id in common.unwrap_or_default() {
        let Some(&index) = candidate.by_id.get(&id) else {
            continue;
        };
        let envelope = candidate.envelope(index);
        if envelope.record_id() != record_id {
            continue;
        }
        let Some(value) = record_event_expense(envelope) else {
            continue;
        };
        let r = rank.get(&id).copied().unwrap_or((0, 0));
        if best.as_ref().map(|(b, _)| r >= *b).unwrap_or(true) {
            best = Some((r, value));
        }
    }
    best.map(|(_, value)| value)
}

/// Result of attempting a deterministic field-group auto-merge of one
/// expense record's head versions.
// Cold auto-merge path; the FX conversion trio grew Expense past clippy's
// large-enum threshold (see ResolutionOutcome).
#[allow(clippy::large_enum_variant)]
enum AutoMerge {
    /// All groups resolved; the merged whole expense.
    Merged(Expense),
    /// All heads are deletions: the record is gone, no dispute.
    Deleted,
    /// Some group has conflicting changes (or a deletion is mixed with
    /// edits, or there is no common base): human review needed.
    Conflict,
}

/// Three-way merge of one field group: if all head values agree, take that
/// value; otherwise, if there is a base and exactly one distinct head value
/// differs from it, take that value; otherwise the group conflicts.
fn merge_group<T: PartialEq + Clone>(base: Option<&T>, values: &[&T]) -> Option<T> {
    let first = values[0];
    if values.iter().all(|v| *v == first) {
        return Some(first.clone());
    }
    let base = base?;
    let mut differing: Option<T> = None;
    for v in values {
        if **v != *base {
            match &differing {
                None => differing = Some((*v).clone()),
                Some(d) if *d == **v => {}
                Some(_) => return None,
            }
        }
    }
    differing
}

/// Auto-merge expense head versions STRUCTURE-DRIVEN: the record is serialized
/// and each TOP-LEVEL field is one merge unit, compared as a whole value.
/// Nested objects (like `money`) are therefore atomic by construction — the
/// type's nesting defines the couplings, no field names are hardcoded here.
/// The result is a pure function of the head set, so every device derives
/// the same merged value.
fn automerge_expense(base: Option<RecordValue>, heads: &[RecordValue]) -> AutoMerge {
    if heads.iter().all(|h| matches!(h, RecordValue::Deleted)) {
        return AutoMerge::Deleted;
    }
    if heads.iter().any(|h| matches!(h, RecordValue::Deleted)) {
        return AutoMerge::Conflict;
    }
    let versions: Vec<&Expense> = heads
        .iter()
        .map(|h| match h {
            RecordValue::Expense(expense) => expense,
            RecordValue::Deleted => unreachable!("deletions are handled above"),
        })
        .collect();
    let head_vals: Vec<serde_json::Value> = versions
        .iter()
        .map(|v| serde_json::to_value(v).expect("expense serializes"))
        .collect();
    let base_val = match base {
        Some(RecordValue::Expense(expense)) => serde_json::to_value(expense).ok(),
        _ => None,
    };
    // Union of top-level keys across all head versions. Identity fields merge
    // like any other key: they agree on every head by construction, and a
    // divergence would fail closed into a conflict.
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for value in &head_vals {
        if let Some(object) = value.as_object() {
            keys.extend(object.keys().cloned());
        }
    }
    let mut merged = head_vals[0].clone();
    for key in keys {
        let base_key = base_val.as_ref().and_then(|b| b.get(&key));
        let values: Vec<&serde_json::Value> = head_vals
            .iter()
            .map(|v| v.get(&key).unwrap_or(&serde_json::Value::Null))
            .collect();
        match merge_group(base_key, &values) {
            Some(merged_value) => {
                merged
                    .as_object_mut()
                    .expect("expense serializes to an object")
                    .insert(key, merged_value);
            }
            None => return AutoMerge::Conflict,
        }
    }
    match serde_json::from_value::<Expense>(merged) {
        Ok(expense) => AutoMerge::Merged(expense),
        Err(_) => AutoMerge::Conflict,
    }
}

/// Derive open disputes from the replayed record heads: an expense record
/// with more than one causal head is an open conflict — unless a
/// deterministic field-group auto-merge resolves it (validated before it
/// replaces the record value). Choice state comes directly from each head
/// event's payload (updates are full replacements).
fn derive_disputes(candidate: &Candidate, model: &mut Model) -> Vec<Dispute> {
    let mut disputes = Vec::new();
    let rank = event_rank(candidate);
    let multi_heads: Vec<(Uuid, BTreeSet<Uuid>)> = model
        .record_heads
        .iter()
        .filter(|(_, heads)| heads.len() > 1)
        .map(|(id, heads)| (*id, heads.clone()))
        .collect();
    for (record_id, heads) in multi_heads {
        let mut choices = Vec::new();
        let mut head_values = Vec::new();
        let mut group_id = None;
        let mut is_expense = true;
        for head_id in &heads {
            let Some(&index) = candidate.by_id.get(head_id) else {
                is_expense = false;
                break;
            };
            let envelope = candidate.envelope(index);
            let Some(value) = record_event_expense(envelope) else {
                is_expense = false;
                break;
            };
            group_id = Some(envelope.group_id);
            let expense = match &value {
                RecordValue::Expense(expense) => Some(expense.clone()),
                RecordValue::Deleted => None,
            };
            head_values.push(value);
            choices.push(DisputeChoice {
                version_id: envelope.id,
                change_id: Some(envelope.change_id),
                author: envelope.by.clone(),
                at: envelope.at,
                expense,
            });
        }
        if !is_expense {
            continue;
        }
        // Try an auto-merge first; only unresolved records become disputes.
        let base = common_base_expense(candidate, &rank, &heads, record_id);
        let merged = match automerge_expense(base, &head_values) {
            AutoMerge::Merged(merged)
                if validate_expense_money(&merged).is_ok()
                    && crate::validation::validate_expense(model, &merged).is_ok() =>
            {
                Some(merged)
            }
            AutoMerge::Deleted => {
                model.expenses.retain(|e| e.id != record_id);
                continue;
            }
            _ => None,
        };
        if let Some(merged) = merged
            && let Some(slot) = model.expenses.iter_mut().find(|e| e.id == record_id)
        {
            *slot = merged;
            continue;
        }
        // Fail closed: a merged value with no live record still needs review.
        choices.sort_by_key(|choice| choice.version_id);
        disputes.push(Dispute {
            expense_id: record_id,
            group_id: group_id.expect("heads present"),
            choices,
            picked: None,
        });
    }
    disputes.sort_by_key(|dispute| dispute.expense_id);
    disputes
}

/// Validate the complete candidate history and replay it into a fresh
/// [`Model`]. Input order does not matter: changes apply in causal
/// (topological) order. On any violation an error is returned and nothing is
/// mutated — the candidate is rejected whole.
pub fn validate_candidate(envelopes: &[EventEnvelope]) -> Result<Model, String> {
    let mut candidate = Candidate::build(envelopes)?;
    candidate.validate_structure()?;
    candidate.build_causal()?;
    candidate.validate_links()?;
    candidate.validate_semantics()?;
    let mut model = Model::default();
    for change_id in candidate.application_order() {
        for &index in &candidate.change_order[&change_id] {
            apply_envelope(&mut model, candidate.envelope(index));
        }
    }
    model.disputes = derive_disputes(&candidate, &mut model);
    Ok(model)
}

/// The reducer entry point for shells: parse canonical wire envelopes, run
/// the full-candidate validation and return the materialized model JSON.
///
/// The input `state` is deliberately ignored: the reducer always rebuilds
/// from the complete candidate, so a rejected candidate cannot partially
/// mutate prior state and replay is independent of input order. Storage calls
/// this with the complete candidate union before any ref mutation.
/// Returns the materialized state plus the number of open record conflicts the
/// domain derived from the candidate — the input storage uses to gate
/// publication (resolve-before-push).
pub fn reducer_json(
    _state: serde_json::Value,
    entries: &[serde_json::Value],
) -> Result<(serde_json::Value, usize), String> {
    let envelopes = entries
        .iter()
        .map(wire::envelope_from_value)
        .collect::<Result<Vec<_>, _>>()?;
    let model = validate_candidate(&envelopes)?;
    let open_conflicts = model.disputes.len();
    let mut value = serde_json::to_value(&model).map_err(|e| e.to_string())?;
    // The replay-derived session is always the device-local default; storage
    // overlays the document's stored session on load. Never emit a
    // replay-derived "session" key for that overlay to clobber.
    if let Some(object) = value.as_object_mut() {
        object.remove("session");
    }
    Ok((value, open_conflicts))
}

/// Causal index over a history for historical name resolution in views.
///
/// Lenient by construction (unresolvable references are skipped): this is a
/// display aid over already-validated history, not a validator. Historical
/// names come from the causally maximal `member.added`/`member.renamed` in
/// the context closure; incomparable candidates break ties by the
/// lexicographically greatest event UUID; missing attribution falls back to
/// the stable actor string, never to later names.
pub struct CausalIndex {
    by_id: HashMap<Uuid, EventEnvelope>,
    /// change ID → strict ancestors (basis closure).
    ancestors: HashMap<Uuid, BTreeSet<Uuid>>,
    event_change: HashMap<Uuid, Uuid>,
}

impl CausalIndex {
    pub fn new(envelopes: &[EventEnvelope]) -> CausalIndex {
        let mut by_id = HashMap::new();
        let mut event_change = HashMap::new();
        let mut basis_of: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for envelope in envelopes {
            by_id.insert(envelope.id, envelope.clone());
            event_change.insert(envelope.id, envelope.change_id);
            basis_of
                .entry(envelope.change_id)
                .or_insert_with(|| envelope.basis.clone());
        }
        let mut ancestors: HashMap<Uuid, BTreeSet<Uuid>> = HashMap::new();
        fn closure(
            change_id: Uuid,
            basis_of: &HashMap<Uuid, Vec<Uuid>>,
            memo: &mut HashMap<Uuid, BTreeSet<Uuid>>,
        ) -> BTreeSet<Uuid> {
            if let Some(cached) = memo.get(&change_id) {
                return cached.clone();
            }
            let mut result = BTreeSet::new();
            if let Some(basis) = basis_of.get(&change_id) {
                for basis_id in basis {
                    result.insert(*basis_id);
                    result.extend(closure(*basis_id, basis_of, memo));
                }
            }
            memo.insert(change_id, result.clone());
            result
        }
        let mut memo = HashMap::new();
        for change_id in basis_of.keys() {
            let resolved = closure(*change_id, &basis_of, &mut memo);
            ancestors.insert(*change_id, resolved);
        }
        CausalIndex {
            by_id,
            ancestors,
            event_change,
        }
    }

    /// Changes in the causal context of `change_id`: its strict ancestors
    /// plus the change itself.
    fn context(&self, change_id: Uuid) -> BTreeSet<Uuid> {
        let mut context = self.ancestors.get(&change_id).cloned().unwrap_or_default();
        context.insert(change_id);
        context
    }

    fn strictly_before(&self, earlier: Uuid, later: Uuid) -> bool {
        earlier != later
            && self
                .ancestors
                .get(&later)
                .is_some_and(|ancestors| ancestors.contains(&earlier))
    }

    /// The recorded name of `member_id` in group `group_id` as of the context
    /// of `context_change`: the causally maximal creation/rename in the
    /// context closure, ties between incomparable candidates broken by the
    /// lexicographically greatest event UUID.
    pub fn historical_member_name(
        &self,
        group_id: Uuid,
        member_id: Uuid,
        context_change: Uuid,
    ) -> Option<String> {
        let context = self.context(context_change);
        let mut candidates: Vec<&EventEnvelope> = self
            .by_id
            .values()
            .filter(|envelope| {
                envelope.group_id == group_id
                    && self
                        .event_change
                        .get(&envelope.id)
                        .is_some_and(|change| context.contains(change))
                    && matches!(
                        &envelope.payload,
                        DomainEvent::MemberAdded { member_id: id, .. }
                        | DomainEvent::MemberRenamed { member_id: id, .. } if *id == member_id
                    )
            })
            .collect();
        // Keep only causally maximal candidates.
        let changes: Vec<Uuid> = candidates
            .iter()
            .map(|envelope| envelope.change_id)
            .collect();
        candidates.retain(|envelope| {
            let own = envelope.change_id;
            !changes
                .iter()
                .any(|other| self.strictly_before(own, *other))
        });
        candidates.sort_by_key(|envelope| envelope.id);
        candidates.last().map(|envelope| match &envelope.payload {
            DomainEvent::MemberAdded { display_name, .. }
            | DomainEvent::MemberRenamed { display_name, .. } => display_name.clone(),
            _ => unreachable!("filtered above"),
        })
    }

    /// The actor name recorded in an envelope's own context, with the stable
    /// actor string as fallback (never a later name).
    pub fn actor_name(&self, envelope: &EventEnvelope) -> String {
        match envelope.by_uuid() {
            Some(actor) => self
                .historical_member_name(envelope.group_id, actor, envelope.change_id)
                .unwrap_or_else(|| envelope.by.clone()),
            None => envelope.by.clone(),
        }
    }

    /// The recorded name of any member reference in an envelope's context.
    pub fn member_name(&self, envelope: &EventEnvelope, member_id: Uuid) -> String {
        self.historical_member_name(envelope.group_id, member_id, envelope.change_id)
            .unwrap_or_else(|| member_id.to_string())
    }
}

/// Helper for tests and shells: build a same-currency rate-one settlement.
pub fn rate_one_settlement(
    id: Uuid,
    group_id: Uuid,
    from: Uuid,
    to: Uuid,
    amount: BigDecimal,
    currency: &str,
    datetime: chrono::DateTime<chrono::Utc>,
) -> Settlement {
    Settlement::same_currency(
        id,
        group_id,
        from,
        to,
        amount,
        currency.to_string(),
        datetime,
    )
}

/// Helper for tests and shells: the group a member belongs to in a model.
pub fn group_of_member(model: &Model, member_id: Uuid) -> Option<&Group> {
    model
        .groups
        .iter()
        .find(|group| group.members.iter().any(|member| member.id == member_id))
}

/// Helper for tests and shells: a member record within a group.
pub fn member_of(group: &Group, member_id: Uuid) -> Option<&Member> {
    group.member(member_id)
}
