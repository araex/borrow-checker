//! Core business logic: input validation, exact accounting, conflict-aware
//! ledger projection and link-ordered history. Pure over a loaded snapshot;
//! the host performs effects through `perform` (wired to a real crux_core
//! `Command` so persist/sync exercise the capability pipeline).
use bc_api::*;
use crux_core::capability::Operation;
use crux_core::Command;
use num_bigint::BigInt;
use num_rational::BigRational;
use num_traits::{One, Signed, ToPrimitive, Zero};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Serde wrapper so a `bc_api::Effect` can travel through a crux_core Command.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Op(Effect);

impl Operation for Op {
    type Output = Completion;
}

/// Run one effect through a real crux_core Command: request the operation from
/// the shell, resolve it with the performed completion, take the event.
fn run_effect(effect: Effect, perform: impl FnOnce(Effect) -> Completion) -> Completion {
    let mut cmd: Command<crux_core::Request<Op>, Completion> =
        Command::request_from_shell(Op(effect)).then_send(|c| c);
    let failure = Completion {
        result: Err(Error::Storage),
    };
    let Some(request) = cmd.effects().next() else {
        return failure;
    };
    let (op, mut handle) = request.split();
    if handle.resolve(perform(op.0)).is_err() {
        return failure;
    }
    let completion = cmd.events().next();
    completion.unwrap_or(failure)
}

/// Run against a loaded snapshot. Invoke perform once on valid writes/sync only.
pub fn execute(
    snapshot: &Snapshot,
    request: Request,
    perform: impl FnOnce(Effect) -> Completion,
) -> Answer {
    let order = topo_order(snapshot)?;
    match request {
        Request::GetLedger => Ok(Reply::Ledger(ledger(snapshot, &order))),
        Request::ReadHistory => Ok(Reply::History(history(snapshot, &order))),
        Request::Save(event) => {
            if let Some(existing) = snapshot.events.get(&event.id) {
                return if *existing == event {
                    Ok(Reply::Saved(event.id))
                } else {
                    Err(Error::DuplicateId)
                };
            }
            validate(snapshot, &event)?;
            let id = event.id;
            run_effect(Effect::Commit(event), perform).result?;
            Ok(Reply::Saved(id))
        }
        Request::Sync => match run_effect(Effect::Sync, perform).result {
            Ok(()) => Ok(Reply::Synced),
            Err(e) => Err(e),
        },
    }
}

/// Deterministic topological order over `previous` links (Kahn, ties by event
/// id) so bad device clocks never decide history. Rejects malformed history.
fn topo_order(snapshot: &Snapshot) -> Result<Vec<Id>, Error> {
    let mut children: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    let mut indegree: BTreeMap<Id, usize> = BTreeMap::new();
    for (&id, e) in &snapshot.events {
        if e.id != id || validate_payload(e).is_err() || !valid_links(snapshot, e) {
            return Err(Error::Corrupt);
        }
        for p in &e.previous {
            if snapshot.events.get(p).map(|parent| parent.expense_id) != Some(e.expense_id) {
                return Err(Error::Corrupt);
            }
            children.entry(*p).or_default().push(e.id);
        }
        indegree.insert(e.id, e.previous.len());
    }
    let mut ready: BTreeSet<Id> = indegree
        .iter()
        .filter(|(_, &d)| d == 0)
        .map(|(&id, _)| id)
        .collect();
    let mut order = Vec::with_capacity(snapshot.events.len());
    while let Some(id) = ready.pop_first() {
        order.push(id);
        if let Some(chs) = children.get(&id) {
            for c in chs {
                let d = indegree.get_mut(c).expect("child known");
                *d -= 1;
                if *d == 0 {
                    ready.insert(*c);
                }
            }
        }
    }
    if order.len() != snapshot.events.len() {
        return Err(Error::Corrupt); // cycle
    }
    Ok(order)
}

/// Structural input validation first, then the previous-heads check.
fn validate(snapshot: &Snapshot, e: &Event) -> Result<(), Error> {
    validate_payload(e)?;
    if !valid_links(snapshot, e)
        || e.previous.iter().copied().collect::<BTreeSet<_>>() != heads(snapshot, e.expense_id)
    {
        return Err(Error::Stale);
    }
    Ok(())
}

// A branch may have been authored before other branches arrived. During
// replay verify its shape only. New writes additionally require all heads.
fn valid_links(snapshot: &Snapshot, e: &Event) -> bool {
    match (e.kind, e.previous.as_slice()) {
        (Kind::Create, []) => true,
        (Kind::Update | Kind::Delete, [id]) => {
            snapshot.events.get(id).is_some_and(|p| p.value.is_some())
        }
        (Kind::Resolve, [_, _, ..]) => true,
        _ => false,
    }
}

fn validate_payload(e: &Event) -> Result<(), Error> {
    let invalid = Error::Invalid;
    if chrono::DateTime::parse_from_rfc3339(&e.at).is_err() {
        return Err(invalid);
    }
    if !PEOPLE.iter().any(|(id, _)| *id == e.by) {
        return Err(invalid);
    }
    let previous: BTreeSet<Id> = e.previous.iter().copied().collect();
    if previous.len() != e.previous.len() {
        return Err(invalid);
    }
    match (e.kind, &e.value) {
        (Kind::Create | Kind::Update | Kind::Resolve, Some(v)) => {
            if v.id != e.expense_id {
                return Err(invalid);
            }
            validate_expense(v)?;
        }
        (Kind::Delete, None) | (Kind::Resolve, None) => {}
        (Kind::Delete, Some(_)) | (Kind::Create, None) | (Kind::Update, None) => {
            return Err(invalid)
        }
    }
    Ok(())
}

/// Single CHF trip: positive exact amount, known people, shares covering the
/// total exactly (fixed-only) or ratios summing to one over a positive rest.
fn validate_expense(v: &Expense) -> Result<(), Error> {
    let invalid = Error::Invalid;
    if v.ledger_id != TRIP
        || v.currency != "CHF"
        || chrono::DateTime::parse_from_rfc3339(&v.datetime).is_err()
    {
        return Err(invalid);
    }
    if !PEOPLE.iter().any(|(id, _)| *id == v.paid_by) {
        return Err(invalid);
    }
    let amount = decimal(&v.amount)
        .filter(|a| a.is_positive())
        .ok_or(invalid)?;
    let mut fixed = BigRational::zero();
    let mut ratio_sum = BigRational::zero();
    let mut entities = BTreeSet::new();
    for split in &v.splits {
        if !PEOPLE.iter().any(|(id, _)| *id == split.entity_id) || !entities.insert(split.entity_id)
        {
            return Err(invalid);
        }
        match &split.share {
            Share::Fixed(s) => {
                fixed += decimal(s).filter(|x| x.is_positive()).ok_or(invalid)?;
            }
            Share::Ratio(f) => {
                ratio_sum += ratio(f).filter(|x| x.is_positive()).ok_or(invalid)?;
            }
        }
    }
    let has_ratio = v.splits.iter().any(|s| matches!(s.share, Share::Ratio(_)));
    if has_ratio {
        if ratio_sum != BigRational::one() || amount - &fixed <= BigRational::zero() {
            return Err(invalid);
        }
    } else if fixed != amount {
        return Err(invalid);
    }
    Ok(())
}

/// Exact decimal string (digits, optional sign and fraction) to BigRational.
fn decimal(s: &str) -> Option<BigRational> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let mut parts = body.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next().unwrap_or("");
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits(int) || !digits(frac) {
        return None;
    }
    let n = format!("{int}{frac}").parse::<BigInt>().ok()?;
    let scale = BigInt::from(10).pow(frac.len() as u32);
    let r = BigRational::new(n, scale);
    Some(if neg { -r } else { r })
}

fn ratio(f: &Fraction) -> Option<BigRational> {
    let n = f.numerator.parse::<BigInt>().ok()?;
    let d = f.denominator.parse::<BigInt>().ok()?;
    if !n.is_positive() || !d.is_positive() {
        return None;
    }
    Some(BigRational::new(n, d))
}

fn history(snapshot: &Snapshot, order: &[Id]) -> Vec<HistoryEntry> {
    order
        .iter()
        .map(|id| {
            let e = &snapshot.events[id];
            HistoryEntry {
                event: e.clone(),
                before: e
                    .previous
                    .iter()
                    .map(|p| snapshot.events[p].value.clone())
                    .collect(),
            }
        })
        .collect()
}

/// Live undisputed heads become expenses; every multi-head expense (deletion
/// heads included) is retained as a dispute and pauses balances.
fn ledger(snapshot: &Snapshot, order: &[Id]) -> Ledger {
    let replaced: BTreeSet<_> = snapshot
        .events
        .values()
        .flat_map(|e| e.previous.iter().copied())
        .collect();
    let mut groups: BTreeMap<Id, Vec<Id>> = BTreeMap::new();
    for id in order.iter().filter(|id| !replaced.contains(*id)) {
        groups
            .entry(snapshot.events[id].expense_id)
            .or_default()
            .push(*id);
    }
    let mut expenses = Vec::new();
    let mut disputes = BTreeMap::new();
    let mut live = Vec::new();
    for (expense_id, h) in groups {
        if h.len() > 1 {
            disputes.insert(
                expense_id,
                h.iter().map(|id| snapshot.events[id].clone()).collect(),
            );
        } else if let Some(id) = h.first() {
            let e = &snapshot.events[id];
            if e.kind != Kind::Delete && e.value.is_some() {
                expenses.push(e.clone());
                live.push(e);
            }
        }
    }
    let balances = if disputes.is_empty() {
        Some(balances(&live))
    } else {
        None
    };
    Ledger {
        expenses,
        disputes,
        balances,
        pending: snapshot.pending.len(),
    }
}

/// Exact balance = paid - own share, per person in PEOPLE order. Payable units:
/// floor exact balance in cents, then hand one cent each to the largest
/// fractional remainders (ties by ascending entity id) until the sum is zero.
fn balances(live: &[&Event]) -> Vec<Balance> {
    let mut exact: BTreeMap<Id, BigRational> = PEOPLE
        .iter()
        .map(|(id, _)| (*id, BigRational::zero()))
        .collect();
    for e in live {
        let v = e.value.as_ref().expect("live events carry a value");
        let amount = decimal(&v.amount).expect("validated");
        let mut fixed = BigRational::zero();
        for split in &v.splits {
            if let Share::Fixed(s) = &split.share {
                fixed += decimal(s).expect("validated");
            }
        }
        let remainder = &amount - &fixed;
        for split in &v.splits {
            let share = match &split.share {
                Share::Fixed(s) => decimal(s).expect("validated"),
                Share::Ratio(f) => &remainder * ratio(f).expect("validated"),
            };
            *exact.get_mut(&split.entity_id).expect("member") -= &share;
        }
        *exact.get_mut(&v.paid_by).expect("member") += &amount;
    }
    struct Row {
        id: Id,
        exact: BigRational,
        frac: BigRational,
        units: BigInt,
    }
    let hundred = BigRational::from_integer(BigInt::from(100));
    let mut rows: Vec<Row> = PEOPLE
        .iter()
        .map(|(id, _)| {
            let units = exact[id].clone() * &hundred;
            let floor = units.floor().to_integer();
            let frac = &units - &BigRational::from_integer(floor.clone());
            Row {
                id: *id,
                exact: exact[id].clone(),
                frac,
                units: floor,
            }
        })
        .collect();
    let deficit: BigInt = rows.iter().map(|r| -&r.units).sum();
    let mut by_frac: Vec<usize> = (0..rows.len()).collect();
    by_frac.sort_by(|&a, &b| {
        rows[b]
            .frac
            .cmp(&rows[a].frac)
            .then_with(|| rows[a].id.cmp(&rows[b].id))
    });
    for &i in by_frac.iter().take(deficit.to_usize().unwrap_or(0)) {
        rows[i].units += BigInt::one();
    }
    rows.into_iter()
        .map(|r| Balance {
            entity_id: r.id,
            exact: Fraction {
                numerator: r.exact.numer().to_string(),
                denominator: r.exact.denom().to_string(),
            },
            payable: format_units(&r.units),
        })
        .collect()
}

fn to_rational(f: &Fraction) -> BigRational {
    BigRational::new(
        f.numerator.parse().expect("validated"),
        f.denominator.parse().expect("validated"),
    )
}

fn from_rational(r: BigRational) -> Fraction {
    Fraction {
        numerator: r.numer().to_string(),
        denominator: r.denom().to_string(),
    }
}

/// Exact share of `entity` in expense `v`; zero when not a participant.
pub fn share_of(v: &Expense, entity: Id) -> Fraction {
    let amount = decimal(&v.amount).expect("validated");
    let mut fixed = BigRational::zero();
    for split in &v.splits {
        if let Share::Fixed(s) = &split.share {
            fixed += decimal(s).expect("validated");
        }
    }
    let remainder = &amount - &fixed;
    let mut share = BigRational::zero();
    for split in &v.splits {
        if split.entity_id != entity {
            continue;
        }
        share = match &split.share {
            Share::Fixed(s) => decimal(s).expect("validated"),
            Share::Ratio(f) => &remainder * ratio(f).expect("validated"),
        };
    }
    from_rational(share)
}

/// Exact viewer position on an expense: `(lent, amount)`. The payer lent the
/// total minus their own share (they may be excluded from the split); everyone
/// else owes their own share (zero when not a participant).
pub fn position(v: &Expense, viewer: Id) -> (bool, Fraction) {
    let amount = decimal(&v.amount).expect("validated");
    let share = to_rational(&share_of(v, viewer));
    let lent = v.paid_by == viewer;
    let exact = if lent { &amount - &share } else { share };
    (lent, from_rational(exact))
}

/// Nearest-cent display rounding of an exact fraction, ties to even. Returns
/// the two-decimal string and whether rounding changed the exact value.
pub fn round_display(f: &Fraction) -> (String, bool) {
    let units = to_rational(f) * BigRational::from_integer(BigInt::from(100));
    let floor = units.floor();
    let frac = &units - &floor;
    let half = BigRational::new(BigInt::from(1), BigInt::from(2));
    let one = BigRational::one();
    let rounded = if frac > half {
        &floor + &one
    } else if frac < half {
        floor.clone()
    } else {
        let fi = floor.to_integer();
        if (&fi % BigInt::from(2)) == BigInt::zero() {
            floor.clone()
        } else {
            &floor + &one
        }
    };
    let approximate = rounded != units;
    (format_units(&rounded.to_integer()), approximate)
}

fn format_units(units: &BigInt) -> String {
    let sign = if units.is_negative() { "-" } else { "" };
    let abs = units.abs();
    let hundred = BigInt::from(100);
    let whole = &abs / &hundred;
    let frac = (&abs % &hundred).to_string();
    format!("{sign}{whole}.{frac:0>2}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn ratio(n: &str, d: &str) -> Share {
        Share::Ratio(Fraction {
            numerator: n.into(),
            denominator: d.into(),
        })
    }

    fn lunch() -> Event {
        Event {
            id: Id::from_u128(0x10),
            kind: Kind::Create,
            at: "2026-12-24T12:00:00Z".into(),
            by: ANA,
            previous: vec![],
            expense_id: Id::from_u128(9),
            value: Some(Expense {
                id: Id::from_u128(9),
                ledger_id: TRIP,
                description: "Lunch".into(),
                paid_by: ANA,
                amount: "12".into(),
                currency: "CHF".into(),
                datetime: "2026-12-24T12:00:00Z".into(),
                splits: vec![
                    Split {
                        entity_id: ANA,
                        share: ratio("1", "2"),
                    },
                    Split {
                        entity_id: BO,
                        share: ratio("1", "2"),
                    },
                ],
            }),
        }
    }

    fn edit(prev: &Event, amount: &str, by: Id) -> Event {
        let mut e = prev.clone();
        e.id = Id::new_v4();
        e.kind = Kind::Update;
        e.by = by;
        e.previous = vec![prev.id];
        e.value.as_mut().unwrap().amount = amount.into();
        e
    }

    fn snap(events: Vec<Event>) -> Snapshot {
        Snapshot {
            events: events.into_iter().map(|e| (e.id, e)).collect(),
            pending: BTreeSet::new(),
        }
    }

    fn ok() -> impl FnOnce(Effect) -> Completion {
        |_| Completion { result: Ok(()) }
    }

    fn recorded<'a>(log: &'a RefCell<Vec<Effect>>) -> impl FnOnce(Effect) -> Completion + 'a {
        move |e| {
            log.borrow_mut().push(e);
            Completion { result: Ok(()) }
        }
    }

    fn get_ledger(s: &Snapshot) -> Ledger {
        match execute(s, Request::GetLedger, ok()) {
            Ok(Reply::Ledger(l)) => l,
            other => panic!("{other:?}"),
        }
    }

    fn get_history(s: &Snapshot) -> Vec<HistoryEntry> {
        match execute(s, Request::ReadHistory, ok()) {
            Ok(Reply::History(h)) => h,
            other => panic!("{other:?}"),
        }
    }

    fn payables(l: &Ledger) -> Vec<String> {
        l.balances
            .clone()
            .unwrap()
            .into_iter()
            .map(|b| b.payable)
            .collect()
    }

    #[test]
    fn create_then_ledger_and_history() {
        let create = lunch();
        let log = RefCell::new(vec![]);
        let empty = Snapshot::default();
        assert_eq!(
            execute(&empty, Request::Save(create.clone()), recorded(&log)),
            Ok(Reply::Saved(create.id))
        );
        assert_eq!(log.into_inner(), vec![Effect::Commit(create.clone())]);

        let mut s1 = snap(vec![create.clone()]);
        s1.pending.insert(create.id);
        let log = RefCell::new(vec![]);
        let l = match execute(&s1, Request::GetLedger, recorded(&log)) {
            Ok(Reply::Ledger(l)) => l,
            other => panic!("{other:?}"),
        };
        assert!(log.borrow().is_empty(), "queries never perform effects");
        assert_eq!(l.expenses, vec![create.clone()]);
        assert!(l.disputes.is_empty());
        assert_eq!(payables(&l), ["6.00", "-6.00", "0.00"]);
        assert_eq!(l.balances.as_ref().unwrap()[0].exact.numerator, "6");
        assert_eq!(l.pending, 1);
        let h = get_history(&s1);
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].event, create);
        assert!(h[0].before.is_empty());
    }

    #[test]
    fn immutable_retries_and_duplicate_ids() {
        let create = lunch();
        let s = snap(vec![create.clone()]);
        let log = RefCell::new(vec![]);
        assert_eq!(
            execute(&s, Request::Save(create.clone()), recorded(&log)),
            Ok(Reply::Saved(create.id))
        );
        assert!(log.borrow().is_empty(), "exact retry is a no-op");
        let mut changed = create.clone();
        changed.value.as_mut().unwrap().amount = "20".into();
        assert_eq!(
            execute(&s, Request::Save(changed), ok()),
            Err(Error::DuplicateId)
        );
    }

    #[test]
    fn stale_previous_and_resolution() {
        let create = lunch();
        let left = edit(&create, "15", ANA);
        let right = edit(&create, "18", BO);
        let s = snap(vec![create.clone(), left.clone(), right.clone()]);
        assert_eq!(
            execute(&s, Request::Save(edit(&left, "21", ANA)), ok()),
            Err(Error::Stale)
        );
        let mut plain = edit(&left, "21", ANA);
        plain.previous = vec![left.id, right.id];
        assert_eq!(
            execute(&s, Request::Save(plain), ok()),
            Err(Error::Stale),
            "edits pause while disputed"
        );
        let mut decision = edit(&right, "18", ANA);
        decision.kind = Kind::Resolve;
        assert_eq!(
            execute(&s, Request::Save(decision.clone()), ok()),
            Err(Error::Stale)
        );
        decision.previous.push(left.id);
        assert_eq!(
            execute(&s, Request::Save(decision.clone()), ok()),
            Ok(Reply::Saved(decision.id))
        );
        let s2 = snap(vec![create, left, right, decision]);
        let l = get_ledger(&s2);
        assert!(l.disputes.is_empty());
        assert_eq!(payables(&l), ["9.00", "-9.00", "0.00"]);
        let h = get_history(&s2);
        assert_eq!(h.len(), 4);
        assert_eq!(h[3].before.len(), 2);
    }

    #[test]
    fn conflict_withholds_balances_and_keeps_all_versions() {
        let create = lunch();
        let left = edit(&create, "15", ANA);
        let right = edit(&create, "18", BO);
        let mut deleted = edit(&create, "12", ANA);
        deleted.kind = Kind::Delete;
        deleted.value = None;
        let s = snap(vec![create, left, right, deleted]);
        let l = get_ledger(&s);
        assert!(l.balances.is_none());
        assert!(l.expenses.is_empty());
        assert_eq!(
            l.disputes[&Id::from_u128(9)].len(),
            3,
            "edits and deletion head retained"
        );
        assert_eq!(get_history(&s).len(), 4);
    }

    #[test]
    fn exact_thirds_rounding() {
        let mut e = lunch();
        let v = e.value.as_mut().unwrap();
        v.amount = "100".into();
        for s in &mut v.splits {
            s.share = ratio("1", "3");
        }
        v.splits.push(Split {
            entity_id: CY,
            share: ratio("1", "3"),
        });
        let l = get_ledger(&snap(vec![e]));
        assert_eq!(payables(&l), ["66.67", "-33.33", "-33.34"]);
        assert_eq!(
            l.balances.unwrap()[0].exact,
            Fraction {
                numerator: "200".into(),
                denominator: "3".into()
            }
        );
    }

    #[test]
    fn fixed_then_ratio_of_remainder() {
        let mut e = lunch();
        let v = e.value.as_mut().unwrap();
        v.amount = "100".into();
        v.splits[0].share = Share::Fixed("20".into());
        v.splits.push(Split {
            entity_id: CY,
            share: ratio("1", "2"),
        });
        assert_eq!(
            payables(&get_ledger(&snap(vec![e]))),
            ["80.00", "-40.00", "-40.00"]
        );
    }

    #[test]
    fn ten_units_over_three_tie_breaks_by_id() {
        let mut e = lunch();
        let v = e.value.as_mut().unwrap();
        v.amount = "0.10".into();
        for s in &mut v.splits {
            s.share = ratio("1", "3");
        }
        v.splits.push(Split {
            entity_id: CY,
            share: ratio("1", "3"),
        });
        assert_eq!(
            payables(&get_ledger(&snap(vec![e]))),
            ["0.07", "-0.03", "-0.04"]
        );
    }

    #[test]
    fn invalid_inputs_rejected_without_perform() {
        let create = lunch();
        let empty = Snapshot::default();
        let log = RefCell::new(vec![]);
        let save = |e: Event| execute(&empty, Request::Save(e), recorded(&log));
        let mut bad = create.clone();
        bad.value.as_mut().unwrap().splits[1].share = ratio("1", "3");
        assert_eq!(save(bad), Err(Error::Invalid), "ratios must sum to one");
        assert_eq!(
            save(edit(&create, "-5", ANA)),
            Err(Error::Invalid),
            "amount must be positive"
        );
        let mut fixed_only = create.clone();
        let v = fixed_only.value.as_mut().unwrap();
        v.amount = "100".into();
        v.splits = vec![
            Split {
                entity_id: ANA,
                share: Share::Fixed("20".into()),
            },
            Split {
                entity_id: BO,
                share: Share::Fixed("79".into()),
            },
        ];
        assert_eq!(
            save(fixed_only),
            Err(Error::Invalid),
            "fixed-only must cover exactly"
        );
        let mut no_remainder = create.clone();
        let v = no_remainder.value.as_mut().unwrap();
        v.amount = "10".into();
        v.splits = vec![
            Split {
                entity_id: ANA,
                share: Share::Fixed("10".into()),
            },
            Split {
                entity_id: BO,
                share: ratio("1", "1"),
            },
        ];
        assert_eq!(
            save(no_remainder),
            Err(Error::Invalid),
            "nothing left to share"
        );
        let mut eur = create.clone();
        eur.value.as_mut().unwrap().currency = "EUR".into();
        assert_eq!(save(eur), Err(Error::Invalid), "single CHF trip only");
        let mut stranger = create.clone();
        stranger.by = Id::new_v4();
        assert_eq!(save(stranger), Err(Error::Invalid), "unknown actor");
        let mut bad_time = create.clone();
        bad_time.at = "not a time".into();
        assert_eq!(save(bad_time), Err(Error::Invalid), "bad clock format");
        let mut dup = create.clone();
        dup.value.as_mut().unwrap().splits.push(Split {
            entity_id: ANA,
            share: ratio("1", "2"),
        });
        assert_eq!(save(dup), Err(Error::Invalid), "duplicate split entity");
        let mut del = create.clone();
        del.kind = Kind::Delete;
        assert_eq!(save(del), Err(Error::Invalid), "delete carries no value");
        let mut upd = create.clone();
        upd.value = None;
        assert_eq!(save(upd), Err(Error::Invalid), "create carries a value");
        assert!(log.borrow().is_empty(), "invalid saves never perform");
    }

    #[test]
    fn malformed_history_is_corrupt() {
        let mut missing = lunch();
        missing.previous = vec![Id::new_v4()];
        assert_eq!(
            execute(&snap(vec![missing]), Request::GetLedger, ok()),
            Err(Error::Corrupt)
        );
        let create = lunch();
        let mut dup = edit(&create, "5", BO);
        dup.previous = vec![create.id, create.id];
        assert_eq!(
            execute(&snap(vec![create, dup]), Request::ReadHistory, ok()),
            Err(Error::Corrupt)
        );
        let mut a = lunch();
        let mut b = lunch();
        b.id = Id::new_v4();
        a.previous = vec![b.id];
        b.previous = vec![a.id];
        assert_eq!(
            execute(&snap(vec![a, b]), Request::GetLedger, ok()),
            Err(Error::Corrupt)
        );
    }

    #[test]
    fn history_follows_links_not_clocks() {
        let create = lunch();
        let mut late = edit(&create, "15", ANA);
        late.at = "2020-01-01T00:00:00Z".into();
        let s = snap(vec![late.clone(), create.clone()]);
        let h = get_history(&s);
        assert_eq!(h[0].event.id, create.id);
        assert_eq!(h[1].event.id, late.id);
        assert_eq!(h[1].before, vec![create.value]);
    }

    #[test]
    fn sync_and_persist_go_through_crux_command() {
        let log = RefCell::new(vec![]);
        assert_eq!(
            execute(&Snapshot::default(), Request::Sync, recorded(&log)),
            Ok(Reply::Synced)
        );
        assert_eq!(log.into_inner(), vec![Effect::Sync]);

        // direct round-trip on the real crux_core 0.17 Command
        let mut cmd: Command<crux_core::Request<Op>, Completion> =
            Command::request_from_shell(Op(Effect::Sync)).then_send(|c| c);
        let mut request = cmd.effects().next().expect("one effect");
        assert!(matches!(&request.operation.0, Effect::Sync));
        request.resolve(Completion { result: Ok(()) }).unwrap();
        let event = cmd.events().next();
        assert!(matches!(event, Some(Completion { result: Ok(()) })));
    }

    #[test]
    fn failed_completion_propagates() {
        let empty = Snapshot::default();
        assert_eq!(
            execute(&empty, Request::Save(lunch()), |_| Completion {
                result: Err(Error::Storage)
            }),
            Err(Error::Storage)
        );
        assert_eq!(
            execute(&empty, Request::Sync, |_| Completion {
                result: Err(Error::Storage)
            }),
            Err(Error::Storage)
        );
    }

    #[test]
    fn position_and_display_rounding() {
        let v = lunch().value.unwrap();
        assert_eq!(
            position(&v, ANA),
            (
                true,
                Fraction {
                    numerator: "6".into(),
                    denominator: "1".into()
                }
            )
        );
        assert_eq!(
            position(&v, BO),
            (
                false,
                Fraction {
                    numerator: "6".into(),
                    denominator: "1".into()
                }
            )
        );
        assert_eq!(
            position(&v, CY),
            (
                false,
                Fraction {
                    numerator: "0".into(),
                    denominator: "1".into()
                }
            )
        );
        // Payer excluded from the split lents the whole total.
        let mut solo = v.clone();
        solo.amount = "10".into();
        solo.splits = vec![Split {
            entity_id: BO,
            share: ratio("1", "1"),
        }];
        assert_eq!(position(&solo, ANA).0, true);
        assert_eq!(
            position(&solo, ANA).1,
            Fraction {
                numerator: "10".into(),
                denominator: "1".into()
            }
        );
        assert_eq!(share_of(&solo, ANA).numerator, "0");
        // Thirds: 100/3 each, rounded half-even to cents.
        let mut thirds = v.clone();
        thirds.amount = "100".into();
        thirds.splits = PEOPLE
            .iter()
            .map(|&(id, _)| Split {
                entity_id: id,
                share: ratio("1", "3"),
            })
            .collect();
        let (lent, exact) = position(&thirds, ANA);
        assert!(lent);
        assert_eq!(
            exact,
            Fraction {
                numerator: "200".into(),
                denominator: "3".into()
            }
        );
        assert_eq!(round_display(&exact), ("66.67".to_string(), true));
        assert_eq!(
            round_display(&share_of(&thirds, BO)),
            ("33.33".to_string(), true)
        );
        // Exact halves stay exact; ties to even: 0.125 -> 0.12, 0.375 -> 0.38.
        assert_eq!(
            round_display(&Fraction {
                numerator: "1".into(),
                denominator: "2".into()
            }),
            ("0.50".to_string(), false)
        );
        assert_eq!(
            round_display(&Fraction {
                numerator: "1".into(),
                denominator: "8".into()
            }),
            ("0.12".to_string(), true)
        );
        assert_eq!(
            round_display(&Fraction {
                numerator: "3".into(),
                denominator: "8".into()
            }),
            ("0.38".to_string(), true)
        );
        assert_eq!(
            round_display(&Fraction {
                numerator: "6".into(),
                denominator: "1".into()
            }),
            ("6.00".to_string(), false)
        );
    }

    #[test]
    fn reject_forged_history_and_writes() {
        let base = lunch();
        let s = snap(vec![base.clone()]);
        let mut review = edit(&base, "15", ANA);
        review.kind = Kind::Resolve;
        assert_eq!(execute(&s, Request::Save(review), ok()), Err(Error::Stale));
        let mut malformed = edit(&base, "15", ANA);
        malformed.value.as_mut().unwrap().ledger_id = Id::new_v4();
        assert_eq!(
            execute(&s, Request::Save(malformed.clone()), ok()),
            Err(Error::Invalid)
        );
        let replay = snap(vec![base.clone(), malformed]);
        assert_eq!(
            execute(&replay, Request::GetLedger, ok()),
            Err(Error::Corrupt)
        );
        let mut deleted = edit(&base, "15", ANA);
        deleted.kind = Kind::Delete;
        deleted.value = None;
        let mut resurrect = edit(&base, "15", ANA);
        resurrect.previous = vec![deleted.id];
        assert_eq!(
            execute(&snap(vec![base, deleted]), Request::Save(resurrect), ok()),
            Err(Error::Stale)
        );
    }
}
