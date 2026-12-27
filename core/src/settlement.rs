//! Proven-minimum debt settlement (the Debts' Clearing Problem).
//!
//! Ported from the `spikes/settlement` spike. Given one balance per member in
//! whole payment units (cents) summing to zero, finds the fewest transfers
//! that bring every balance to zero, each from a debtor to a creditor.
//!
//! Theory (Verhoeff 2004; Pătcaş 2009/2011): the minimum number of transfers
//! is `n - k`, where `n` is the number of nonzero balances and `k` is the
//! largest number of disjoint zero-sum groups that partition them. The exact
//! search looks for that partition and proves it maximal. When the exact
//! search cannot finish (time budget, too many members), the greedy matching
//! heuristic (Wu et al. 2025, Algorithm 1) produces a plan that is not
//! proven minimal; the caller marks it as unproven.
//!
//! Limits: at most 32 nonzero balances per currency, amounts must fit in
//! `i64` cents.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::time::{Duration, Instant};

use num_bigint::BigInt;
use num_traits::ToPrimitive;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// App-level API
// ---------------------------------------------------------------------------

/// One transfer in a proposed settlement plan, with entity IDs resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedTransfer {
    pub from: Uuid,
    pub to: Uuid,
    /// Amount in payment units (cents).
    pub amount_cents: i64,
}

/// A proposed settlement plan for one currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettlementPlan {
    pub currency: String,
    pub transfers: Vec<PlannedTransfer>,
    /// True when the exact search proved this is the fewest possible
    /// transfers. False when a heuristic fallback produced the plan.
    pub proven: bool,
    /// The input balances (nonzero, sorted by UUID) this plan was computed
    /// from. Used to detect stale plans before recording.
    pub input_balances: Vec<(Uuid, i64)>,
}

/// Why no plan could be produced for a currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// A balance exceeds what `i64` cents can hold.
    AmountOverflow,
    /// More nonzero balances than the solver supports (32).
    TooManyMembers(usize),
    /// Balances do not sum to zero after rounding (should not happen with
    /// `payable_balances`, which largest-remainder rounds to zero).
    SumNotZero,
}

impl PlanError {
    /// User-facing description of the error.
    pub fn message(&self, currency: &str) -> String {
        match self {
            PlanError::AmountOverflow => {
                format!("Amounts in {currency} are too large to compute a settlement plan.")
            }
            PlanError::TooManyMembers(n) => format!(
                "{currency} has {n} members with nonzero balances. Settlement plans support at most 32. Settle some balances manually first."
            ),
            PlanError::SumNotZero => format!(
                "Balances in {currency} do not sum to zero. This is a bug — please report it."
            ),
        }
    }
}

/// Default wall-clock budget for the exact search. Realistic groups (<10
/// nonzero balances) finish in well under a millisecond; this cap only
/// matters for pathological large groups.
pub const DEFAULT_EXACT_BUDGET: Duration = Duration::from_millis(500);

/// Default wall-clock budget for an entire plan proposal request across all
/// currencies. Prevents multi-currency ledgers from multiplying the wait.
pub const DEFAULT_REQUEST_BUDGET: Duration = Duration::from_millis(1000);

/// Budget for the greedy matching fallback. Smaller than the exact budget
/// since the fallback is a best-effort heuristic, not a proof.
pub const DEFAULT_HEURISTIC_BUDGET: Duration = Duration::from_millis(200);

/// Propose a settlement plan for one currency.
///
/// `balances` is the output of `accounting::payable_balances` for one
/// currency: `(entity_id, cents)` pairs. Zero balances are dropped.
///
/// Fallback chain, each with its own time budget:
/// 1. Exact proven-minimum search (`budget`)
/// 2. Greedy matching heuristic (`DEFAULT_HEURISTIC_BUDGET`)
/// 3. Plain greedy baseline (always terminates, O(n log n))
///
/// Returns `proven: true` only when the exact search succeeded. All
/// fallback paths return `proven: false`.
pub fn propose_plan(
    balances: &[(Uuid, BigInt)],
    currency: &str,
    budget: Duration,
) -> Result<SettlementPlan, PlanError> {
    // Sort by UUID for deterministic tie-breaking, matching the spike's
    // convention that ties go to the lower index.
    let mut sorted: Vec<(Uuid, BigInt)> = balances.to_vec();
    sorted.sort_by_key(|a| a.0);

    // Convert BigInt cents to i64, dropping zeros.
    let mut ids: Vec<Uuid> = Vec::new();
    let mut amounts: Vec<i64> = Vec::new();
    for (id, cents) in &sorted {
        if *cents == BigInt::from(0) {
            continue;
        }
        let Some(value) = cents.to_i64() else {
            return Err(PlanError::AmountOverflow);
        };
        ids.push(*id);
        amounts.push(value);
    }

    // Check member count early so we return the right error type.
    if amounts.len() > MAX_MEMBERS {
        return Err(PlanError::TooManyMembers(amounts.len()));
    }

    // Check sum before any search.
    let total: i128 = amounts.iter().map(|&b| i128::from(b)).sum();
    if total != 0 {
        return Err(PlanError::SumNotZero);
    }

    let input_balances: Vec<(Uuid, i64)> =
        ids.iter().copied().zip(amounts.iter().copied()).collect();

    if amounts.is_empty() {
        return Ok(SettlementPlan {
            currency: currency.to_string(),
            transfers: Vec::new(),
            proven: true,
            input_balances,
        });
    }

    // Step 1: exact search.
    let exact_deadline = Instant::now() + budget;
    let exact_budget = Budget {
        deadline: Some(exact_deadline),
        ..Budget::default()
    };

    if let Ok(transfers) = settle(&amounts, &exact_budget) {
        return Ok(SettlementPlan {
            currency: currency.to_string(),
            transfers: resolve_transfers(&ids, &transfers),
            proven: true,
            input_balances,
        });
    }

    // Step 2: greedy matching heuristic, with its own bounded budget.
    let heuristic_deadline = Instant::now() + DEFAULT_HEURISTIC_BUDGET;
    let heuristic_budget = Budget {
        deadline: Some(heuristic_deadline),
        max_steps: Some(1_000_000),
        ..Budget::default()
    };

    if let Ok(transfers) = greedy_matching_2025(&amounts, &heuristic_budget) {
        return Ok(SettlementPlan {
            currency: currency.to_string(),
            transfers: resolve_transfers(&ids, &transfers),
            proven: false,
            input_balances,
        });
    }

    // Step 3: plain greedy baseline. Always terminates in O(n log n).
    // prepare() already validated sum and member count above.
    let (bal, nonzero) = prepare(&amounts).map_err(|e| match e {
        Error::MagnitudeOverflow => PlanError::AmountOverflow,
        Error::TooManyMembers(n) => PlanError::TooManyMembers(n),
        _ => PlanError::SumNotZero,
    })?;
    let members: Vec<usize> = (0..bal.len()).collect();
    let transfers = restore(greedy_transfers(&bal, &members), &nonzero);
    Ok(SettlementPlan {
        currency: currency.to_string(),
        transfers: resolve_transfers(&ids, &transfers),
        proven: false,
        input_balances,
    })
}

fn resolve_transfers(ids: &[Uuid], transfers: &[Transfer]) -> Vec<PlannedTransfer> {
    transfers
        .iter()
        .map(|t| PlannedTransfer {
            from: ids[t.from],
            to: ids[t.to],
            amount_cents: t.amount,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Core solver types (ported from the spike)
// ---------------------------------------------------------------------------

/// A payment that is part of a settlement plan. `from` and `to` are indices
/// into the balance slice that produced the plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transfer {
    pub from: usize,
    pub to: usize,
    pub amount: i64,
}

/// Why a search stopped before it could prove a minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interrupted {
    Cancelled,
    StepBudget,
    MemoryBudget,
    TimeBudget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Balances do not add up to zero.
    SumNotZero,
    /// The absolute balances add up to more than `i64::MAX`.
    MagnitudeOverflow,
    /// More nonzero balances than supported (32).
    TooManyMembers(usize),
    Interrupted(Interrupted),
}

/// Optional limits for a search. A search that hits one returns
/// [`Error::Interrupted`] instead of a plan, so no partial plan escapes.
#[derive(Default)]
pub struct Budget {
    pub max_steps: Option<u64>,
    pub max_memo_entries: Option<usize>,
    pub deadline: Option<Instant>,
    /// Polled every 256 search steps.
    pub cancelled: Option<Box<dyn Fn() -> bool>>,
}

impl Budget {
    pub fn unbounded() -> Self {
        Self::default()
    }
}

const UNRESOLVED: u32 = u32::MAX;
const MAX_MEMBERS: usize = 32;

/// Proven-minimum settlement plan. Balances may contain zeros; they are
/// skipped and never appear in a transfer. Ties are broken by ascending
/// index, so pass members in ascending entity UUID order.
pub fn settle(balances: &[i64], budget: &Budget) -> Result<Vec<Transfer>, Error> {
    let (bal, nonzero) = prepare(balances)?;
    let mut solver = Solver {
        bal,
        memo: Memo::default(),
        steps: 0,
        budget,
    };
    let plan = solver.plan().map_err(Error::Interrupted)?;
    Ok(restore(plan, &nonzero))
}

/// Validates the balances and drops the zeros. Returns the nonzero balances
/// and, for each, its index in the input.
fn prepare(balances: &[i64]) -> Result<(Vec<i64>, Vec<usize>), Error> {
    let nonzero: Vec<usize> = (0..balances.len()).filter(|&i| balances[i] != 0).collect();
    let total: i128 = balances.iter().map(|&b| i128::from(b)).sum();
    if total != 0 {
        return Err(Error::SumNotZero);
    }
    let magnitude: i128 = nonzero.iter().map(|&i| i128::from(balances[i]).abs()).sum();
    if magnitude > i128::from(i64::MAX) {
        return Err(Error::MagnitudeOverflow);
    }
    if nonzero.len() > MAX_MEMBERS {
        return Err(Error::TooManyMembers(nonzero.len()));
    }
    let bal = nonzero.iter().map(|&i| balances[i]).collect();
    Ok((bal, nonzero))
}

/// Maps a plan computed on the prepared balances back to the input's indices.
fn restore(plan: Vec<Transfer>, nonzero: &[usize]) -> Vec<Transfer> {
    plan.into_iter()
        .map(|t| Transfer {
            from: nonzero[t.from],
            to: nonzero[t.to],
            amount: t.amount,
        })
        .collect()
}

/// Counts one search step and enforces the budget's step, cancellation and
/// time limits.
fn tick(steps: &mut u64, budget: &Budget) -> Result<(), Interrupted> {
    *steps += 1;
    if let Some(max) = budget.max_steps
        && *steps > max
    {
        return Err(Interrupted::StepBudget);
    }
    if *steps % 256 == 0 {
        if let Some(cancelled) = &budget.cancelled
            && cancelled()
        {
            return Err(Interrupted::Cancelled);
        }
        if let Some(deadline) = budget.deadline
            && Instant::now() >= deadline
        {
            return Err(Interrupted::TimeBudget);
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Exact search (ported from the spike's `own` solver)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Entry {
    /// Largest number of zero-sum groups that partition the mask.
    value: u8,
    /// The group that contains the lowest member of the mask, or UNRESOLVED
    /// when the value was proven without choosing one.
    choice: u32,
}

struct Solver<'a> {
    /// Nonzero balances only; mask bit `i` refers to `bal[i]`.
    bal: Vec<i64>,
    memo: Memo<Entry>,
    steps: u64,
    budget: &'a Budget,
}

struct SearchCtx {
    /// Best count known so far; candidates that cannot beat it are skipped.
    best: u8,
    choice: u32,
    /// Stop as soon as this count is reached.
    target: u8,
    done: bool,
}

impl<'a> Solver<'a> {
    fn plan(&mut self) -> Result<Vec<Transfer>, Interrupted> {
        let mut transfers = Vec::new();
        // `1 << len` would overflow at the limit of 32 members.
        let mut rest = match self.bal.len() {
            0 => return Ok(transfers),
            len => u32::MAX >> (MAX_MEMBERS - len),
        };

        // Matching pairs are fixed before any search. A member at +x and one
        // at -x can always form their own group: in any partition, merging
        // the two groups that hold them and splitting the pair back out
        // leaves the number of groups unchanged. Verhoeff 2004, Pătcaş 2011
        // and Yao 2017 all rely on this.
        for a in 0..self.bal.len() {
            if rest >> a & 1 == 0 || self.bal[a] <= 0 {
                continue;
            }
            for b in a + 1..self.bal.len() {
                if rest >> b & 1 == 1 && self.bal[b] == -self.bal[a] {
                    let pair = (1 << a) | (1 << b);
                    transfers.extend(greedy_transfers(&self.bal, &[a, b]));
                    rest ^= pair;
                    break;
                }
            }
        }

        while rest != 0 {
            let value = self.best(rest)?;
            let group = if value == 1 {
                rest
            } else {
                match self.memo[&rest].choice {
                    UNRESOLVED => self.search(rest, value - 1, value)?.1,
                    choice => choice,
                }
            };
            debug_assert!(
                group != 0 && group != rest || value == 1,
                "a partition of several groups must split {rest:b}"
            );
            debug_assert_eq!(
                members(group).map(|i| self.bal[i]).sum::<i64>(),
                0,
                "groups must sum to zero"
            );
            transfers.extend(greedy_transfers(
                &self.bal,
                &members(group).collect::<Vec<_>>(),
            ));
            rest ^= group;
        }
        Ok(transfers)
    }

    /// Largest number of zero-sum groups that partition `mask`, which must
    /// sum to zero. Exact: every return is either a partition that was found
    /// or a lower bound that met an upper bound.
    fn best(&mut self, mask: u32) -> Result<u8, Interrupted> {
        if mask == 0 {
            return Ok(0);
        }
        if let Some(entry) = self.memo.get(&mask) {
            return Ok(entry.value);
        }
        self.tick()?;

        // Every group needs a creditor and a debtor.
        let upper = self.sign_bound(mask);
        let lower = self.lower_bound(mask);
        if lower == upper {
            self.remember(
                mask,
                Entry {
                    value: lower,
                    choice: UNRESOLVED,
                },
            )?;
            return Ok(lower);
        }

        let (value, choice) = self.search(mask, 1, upper)?;
        self.remember(mask, Entry { value, choice })?;
        Ok(value)
    }

    /// Splits `mask` into the group containing its lowest member and the rest.
    /// Returns the best count found (at least `floor`, at most `target`) and
    /// the group that reached it.
    fn search(&mut self, mask: u32, floor: u8, target: u8) -> Result<(u8, u32), Interrupted> {
        let items: Vec<u8> = members(mask).map(|i| i as u8).collect();
        // Sums of the positive and negative balances from `items[i..]`.
        let mut positive = vec![0i64; items.len() + 1];
        let mut negative = vec![0i64; items.len() + 1];
        for i in (0..items.len()).rev() {
            let balance = self.bal[items[i] as usize];
            positive[i] = positive[i + 1] + balance.max(0);
            negative[i] = negative[i + 1] + balance.min(0);
        }
        let mut ctx = SearchCtx {
            best: floor,
            choice: mask,
            target,
            done: false,
        };
        // Pairs first: they are the smallest groups and often the best.
        let lowest = mask.trailing_zeros() as usize;
        let pair_bit = 1u32 << lowest;
        for other in members(mask).skip(1) {
            if self.bal[other] == -self.bal[lowest] {
                self.consider(mask, pair_bit | (1 << other), &mut ctx)?;
            }
        }
        self.walk(mask, &items, &positive, &negative, 0, 0, 0, &mut ctx)?;
        Ok((ctx.best, ctx.choice))
    }

    /// Counts the partition that starts with the zero-sum group `chosen` of
    /// `mask`, if it could beat the best count so far.
    fn consider(&mut self, mask: u32, chosen: u32, ctx: &mut SearchCtx) -> Result<(), Interrupted> {
        let rest = mask ^ chosen;
        if 1 + self.sign_bound(rest) > ctx.best {
            let value = 1 + self.best(rest)?;
            if value > ctx.best {
                ctx.best = value;
                ctx.choice = chosen;
                if value >= ctx.target {
                    ctx.done = true;
                }
            }
        }
        Ok(())
    }

    /// Depth-first over the subsets of `mask` that contain `items[0]`, the
    /// lowest member. Each partition is then counted exactly once, through the
    /// group that holds that member.
    #[allow(clippy::too_many_arguments)]
    fn walk(
        &mut self,
        mask: u32,
        items: &[u8],
        positive: &[i64],
        negative: &[i64],
        next: usize,
        sum: i64,
        chosen: u32,
        ctx: &mut SearchCtx,
    ) -> Result<(), Interrupted> {
        if ctx.done {
            return Ok(());
        }
        self.tick()?;
        if sum + negative[next] > 0 || sum + positive[next] < 0 {
            // Even the remaining members cannot bring the sum to zero.
            return Ok(());
        }
        if sum == 0 && chosen != 0 {
            // A zero-sum group. Any superset is dominated by this group plus
            // what the superset adds, so supersets are not visited.
            self.consider(mask, chosen, ctx)?;
            return Ok(());
        }
        if next == items.len() {
            return Ok(());
        }
        let item = items[next] as usize;
        let bit = 1 << item;
        self.walk(
            mask,
            items,
            positive,
            negative,
            next + 1,
            sum + self.bal[item],
            chosen | bit,
            ctx,
        )?;
        if next > 0 {
            self.walk(mask, items, positive, negative, next + 1, sum, chosen, ctx)?;
        }
        Ok(())
    }

    /// An upper bound on the groups in `mask`: each needs its own creditor
    /// and its own debtor.
    fn sign_bound(&self, mask: u32) -> u8 {
        let (mut creditors, mut debtors) = (0u8, 0u8);
        for i in members(mask) {
            if self.bal[i] > 0 {
                creditors += 1;
            } else {
                debtors += 1;
            }
        }
        creditors.min(debtors)
    }

    /// A lower bound on the groups in `mask`: the better of the greedy plan's
    /// parts and its matching pairs, each a group on its own.
    fn lower_bound(&self, mask: u32) -> u8 {
        let mut positives: Vec<i64> = Vec::new();
        let mut negatives: Vec<i64> = Vec::new();
        for i in members(mask) {
            if self.bal[i] > 0 {
                positives.push(self.bal[i]);
            } else {
                negatives.push(-self.bal[i]);
            }
        }
        positives.sort_unstable();
        negatives.sort_unstable();
        let (mut p, mut n, mut pairs) = (0usize, 0usize, 0u8);
        while p < positives.len() && n < negatives.len() {
            match positives[p].cmp(&negatives[n]) {
                Ordering::Equal => {
                    pairs += 1;
                    p += 1;
                    n += 1;
                }
                Ordering::Less => p += 1,
                Ordering::Greater => n += 1,
            }
        }
        let paired = pairs + u8::from(2 * usize::from(pairs) < positives.len() + negatives.len());
        self.greedy_groups(mask).max(paired)
    }

    /// A lower bound on the groups in `mask`: the connected parts of the
    /// greedy plan each sum to zero.
    fn greedy_groups(&self, mask: u32) -> u8 {
        let group: Vec<usize> = members(mask).collect();
        let transfers = greedy_transfers(&self.bal, &group);
        let mut root: Vec<usize> = (0..self.bal.len()).collect();
        for transfer in &transfers {
            let a = find(&mut root, transfer.from);
            let b = find(&mut root, transfer.to);
            root[a] = b;
        }
        let mut seen = 0u32;
        for i in &group {
            seen |= 1 << find(&mut root, *i);
        }
        seen.count_ones() as u8
    }

    fn remember(&mut self, mask: u32, entry: Entry) -> Result<(), Interrupted> {
        if let Some(max) = self.budget.max_memo_entries
            && self.memo.len() >= max
        {
            return Err(Interrupted::MemoryBudget);
        }
        self.memo.insert(mask, entry);
        Ok(())
    }

    fn tick(&mut self) -> Result<(), Interrupted> {
        tick(&mut self.steps, self.budget)
    }
}

fn find(root: &mut [usize], mut i: usize) -> usize {
    while root[i] != i {
        root[i] = root[root[i]];
        i = root[i];
    }
    i
}

fn members(mask: u32) -> impl Iterator<Item = usize> {
    (0..MAX_MEMBERS).filter(move |i| mask >> i & 1 == 1)
}

/// Settles one zero-sum set of members with `members.len() - 1` transfers:
/// the largest debtor pays the largest creditor until one of them is done.
/// Ties go to the lower index, so the result depends only on the balances.
fn greedy_transfers(bal: &[i64], group: &[usize]) -> Vec<Transfer> {
    let mut creditors: Vec<(i64, usize)> = group
        .iter()
        .filter(|&&i| bal[i] > 0)
        .map(|&i| (bal[i], i))
        .collect();
    let mut debtors: Vec<(i64, usize)> = group
        .iter()
        .filter(|&&i| bal[i] < 0)
        .map(|&i| (bal[i], i))
        .collect();
    creditors.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    debtors.sort_unstable_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

    let mut transfers = Vec::with_capacity(group.len().saturating_sub(1));
    let (mut c, mut d) = (0, 0);
    while c < creditors.len() && d < debtors.len() {
        let amount = creditors[c].0.min(-debtors[d].0);
        transfers.push(Transfer {
            from: debtors[d].1,
            to: creditors[c].1,
            amount,
        });
        creditors[c].0 -= amount;
        debtors[d].0 += amount;
        if creditors[c].0 == 0 {
            c += 1;
        }
        if debtors[d].0 == 0 {
            d += 1;
        }
    }
    transfers
}

/// Multiply-shift hash for the 32-bit masks. The standard hasher is slower
/// than the search itself here.
#[derive(Default)]
struct MixHasher(u64);

/// Memo table keyed by a 32-bit mask.
type Memo<T> = HashMap<u32, T, BuildHasherDefault<MixHasher>>;

impl Hasher for MixHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
    }

    fn write_u32(&mut self, value: u32) {
        let mixed = u64::from(value).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 29);
    }
}

// ---------------------------------------------------------------------------
// Greedy matching heuristic (Wu et al. 2025, Algorithm 1)
// ---------------------------------------------------------------------------

/// Fallback heuristic: repeatedly take the smallest zero-sum subset and
/// remove it. Not a proof of minimality, but close to optimal in practice
/// and always finishes.
fn greedy_matching_2025(balances: &[i64], budget: &Budget) -> Result<Vec<Transfer>, Error> {
    let (bal, nonzero) = prepare(balances)?;
    let n = bal.len();
    let Some(mut rest) = full_mask(n) else {
        return Ok(Vec::new());
    };
    let mut groups: Vec<u32> = Vec::new();
    let mut steps = 0u64;
    while let Some(set) =
        smallest_match(rest, &bal, &mut steps, budget).map_err(Error::Interrupted)?
    {
        groups.push(set);
        rest ^= set;
    }
    if rest != 0 {
        groups.push(rest);
    }
    let mut transfers = Vec::new();
    for &group in &groups {
        transfers.extend(greedy_transfers(&bal, &members(group).collect::<Vec<_>>()));
    }
    Ok(restore(transfers, &nonzero))
}

/// The mask of all `n` members, or `None` when there are none.
fn full_mask(n: usize) -> Option<u32> {
    match n {
        0 => None,
        len => Some(u32::MAX >> (MAX_MEMBERS - len)),
    }
}

/// The smallest zero-sum subset of `mask` with at least two members, or
/// `None` when `mask` has no such proper subset. No match needs more than
/// half the members: the rest of a larger one would be a smaller match.
fn smallest_match(
    mask: u32,
    bal: &[i64],
    steps: &mut u64,
    budget: &Budget,
) -> Result<Option<u32>, Interrupted> {
    let items: Vec<u8> = members(mask).map(|i| i as u8).collect();
    for wanted in 2..=(items.len() / 2) {
        let mut found = None;
        combinations(&items, bal, 0, 0, 0, 0, wanted, &mut found, steps, budget)?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

/// Looks for a zero-sum subset of exactly `wanted` members.
#[allow(clippy::too_many_arguments)]
fn combinations(
    items: &[u8],
    bal: &[i64],
    next: usize,
    size: usize,
    sum: i64,
    chosen: u32,
    wanted: usize,
    found: &mut Option<u32>,
    steps: &mut u64,
    budget: &Budget,
) -> Result<(), Interrupted> {
    if found.is_some() {
        return Ok(());
    }
    if size == wanted {
        if sum == 0 {
            *found = Some(chosen);
        }
        return Ok(());
    }
    if items.len() - next < wanted - size {
        return Ok(());
    }
    tick(steps, budget)?;
    let item = items[next] as usize;
    combinations(
        items,
        bal,
        next + 1,
        size + 1,
        sum + bal[item],
        chosen | (1 << item),
        wanted,
        found,
        steps,
        budget,
    )?;
    combinations(
        items,
        bal,
        next + 1,
        size,
        sum,
        chosen,
        wanted,
        found,
        steps,
        budget,
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn uuids(n: usize) -> Vec<Uuid> {
        (0..n).map(|_| Uuid::new_v4()).collect()
    }

    fn bigints(values: &[i64]) -> Vec<BigInt> {
        values.iter().map(|&v| BigInt::from(v)).collect()
    }

    #[test]
    fn empty_balances_produce_empty_proven_plan() {
        let plan = propose_plan(&[], "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        assert!(plan.transfers.is_empty());
        assert!(plan.proven);
        assert_eq!(plan.currency, "EUR");
    }

    #[test]
    fn all_zero_balances_produce_empty_proven_plan() {
        let ids = uuids(3);
        let balances: Vec<(Uuid, BigInt)> = ids.iter().map(|id| (*id, BigInt::from(0))).collect();
        let plan = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        assert!(plan.transfers.is_empty());
        assert!(plan.proven);
    }

    #[test]
    fn simple_two_person_debt_is_proven() {
        // Ana owes Bo 600 cents.
        let ids = uuids(2);
        let balances: Vec<(Uuid, BigInt)> =
            vec![(ids[0], BigInt::from(-600)), (ids[1], BigInt::from(600))];
        let plan = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        assert!(plan.proven);
        assert_eq!(plan.transfers.len(), 1);
        assert_eq!(plan.transfers[0].from, ids[0]);
        assert_eq!(plan.transfers[0].to, ids[1]);
        assert_eq!(plan.transfers[0].amount_cents, 600);
    }

    #[test]
    fn three_person_circle_finds_two_transfers() {
        // A owes 100, B owes 200, C is owed 300.
        // Optimal: A->C 100, B->C 200 (2 transfers, proven minimum).
        let ids = uuids(3);
        let balances: Vec<(Uuid, BigInt)> = vec![
            (ids[0], BigInt::from(-100)),
            (ids[1], BigInt::from(-200)),
            (ids[2], BigInt::from(300)),
        ];
        let plan = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        assert!(plan.proven);
        assert_eq!(plan.transfers.len(), 2);
        // Verify the plan zeroes all balances.
        let mut net: HashMap<Uuid, i64> = HashMap::new();
        for (id, cents) in &balances {
            net.insert(*id, cents.to_i64().unwrap());
        }
        for t in &plan.transfers {
            *net.get_mut(&t.from).unwrap() += t.amount_cents;
            *net.get_mut(&t.to).unwrap() -= t.amount_cents;
        }
        assert!(net.values().all(|&v| v == 0));
    }

    #[test]
    fn matching_pairs_are_fixed_first() {
        // Two independent pairs: A<->B (500) and C<->D (300).
        // Optimal is 2 transfers (one per pair).
        let ids = uuids(4);
        let balances: Vec<(Uuid, BigInt)> = vec![
            (ids[0], BigInt::from(-500)),
            (ids[1], BigInt::from(500)),
            (ids[2], BigInt::from(-300)),
            (ids[3], BigInt::from(300)),
        ];
        let plan = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        assert!(plan.proven);
        assert_eq!(plan.transfers.len(), 2);
    }

    #[test]
    fn amount_overflow_returns_error() {
        let ids = uuids(2);
        let huge = BigInt::from(i64::MAX) + BigInt::from(1);
        let balances: Vec<(Uuid, BigInt)> = vec![(ids[0], -huge.clone()), (ids[1], huge)];
        let result = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET);
        assert_eq!(result.unwrap_err(), PlanError::AmountOverflow);
    }

    #[test]
    fn fallback_to_heuristic_on_tight_budget() {
        // This instance needs >256 exact-search ticks (deadline checks happen
        // every 256 steps), so a zero-duration budget forces the exact search
        // to time out and the heuristic fallback to produce the plan.
        // Balances: [6, -5, 6, -5, 6, -5, 6, -5, 6, -10] — verified to need
        // ~673 exact-search ticks.
        let ids = uuids(10);
        let values = bigints(&[6, -5, 6, -5, 6, -5, 6, -5, 6, -10]);
        let balances: Vec<(Uuid, BigInt)> = ids
            .iter()
            .zip(values.iter())
            .map(|(id, v)| (*id, v.clone()))
            .collect();
        let plan = propose_plan(&balances, "EUR", Duration::from_nanos(0)).unwrap();
        // The fallback must have produced the plan (not proven).
        assert!(!plan.proven, "zero budget must trigger fallback");
        assert!(!plan.transfers.is_empty());
        // Verify the plan zeroes all balances.
        let mut net: HashMap<Uuid, i64> = HashMap::new();
        for (id, cents) in &balances {
            net.insert(*id, cents.to_i64().unwrap());
        }
        for t in &plan.transfers {
            *net.get_mut(&t.from).unwrap() += t.amount_cents;
            *net.get_mut(&t.to).unwrap() -= t.amount_cents;
        }
        assert!(net.values().all(|&v| v == 0));
    }

    #[test]
    fn too_many_members_returns_typed_error() {
        // 33 nonzero balances exceeds the 32-member limit. The error must be
        // TooManyMembers, not a generic SumNotZero.
        let ids = uuids(33);
        let mut balances: Vec<(Uuid, BigInt)> = ids
            .iter()
            .take(32)
            .map(|id| (*id, BigInt::from(-1)))
            .collect();
        balances.push((ids[32], BigInt::from(32)));
        let result = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET);
        assert_eq!(result.unwrap_err(), PlanError::TooManyMembers(33));
    }

    #[test]
    fn plan_includes_input_balances_snapshot() {
        let ids = uuids(3);
        let balances: Vec<(Uuid, BigInt)> = vec![
            (ids[0], BigInt::from(-100)),
            (ids[1], BigInt::from(-200)),
            (ids[2], BigInt::from(300)),
        ];
        let plan = propose_plan(&balances, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        // input_balances must be sorted by UUID and contain nonzero values.
        assert_eq!(plan.input_balances.len(), 3);
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();
        for (i, (id, amount)) in plan.input_balances.iter().enumerate() {
            assert_eq!(*id, sorted_ids[i]);
            assert_ne!(*amount, 0);
        }
    }

    #[test]
    fn greedy_baseline_terminates_on_adversarial_input() {
        // An input with no proper zero-sum subset forces the greedy matching
        // heuristic to enumerate exponentially many subsets. With a tiny
        // heuristic budget, it times out and the plain greedy baseline
        // produces the plan. This verifies the fallback chain always
        // terminates.
        // [17, -16] x 15 + [17, -32] — no proper zero-sum subset exists.
        let mut values = Vec::new();
        for _ in 0..15 {
            values.push(17i64);
            values.push(-16i64);
        }
        values.push(17);
        values.push(-32);
        let ids = uuids(values.len());
        let balances: Vec<(Uuid, BigInt)> = ids
            .iter()
            .zip(values.iter())
            .map(|(id, &v)| (*id, BigInt::from(v)))
            .collect();
        // Zero budget for exact, and the heuristic will also time out on this
        // adversarial input. The baseline must still produce a valid plan.
        let plan = propose_plan(&balances, "EUR", Duration::from_nanos(0)).unwrap();
        assert!(!plan.proven);
        assert!(!plan.transfers.is_empty());
        // Verify zeroing.
        let mut net: HashMap<Uuid, i64> = HashMap::new();
        for (id, cents) in &balances {
            net.insert(*id, cents.to_i64().unwrap());
        }
        for t in &plan.transfers {
            *net.get_mut(&t.from).unwrap() += t.amount_cents;
            *net.get_mut(&t.to).unwrap() -= t.amount_cents;
        }
        assert!(net.values().all(|&v| v == 0));
    }

    #[test]
    fn deterministic_ordering_by_uuid() {
        // Same balances, different input order — must produce the same plan
        // because we sort by UUID internally.
        let ids = uuids(3);
        let b1: Vec<(Uuid, BigInt)> = vec![
            (ids[0], BigInt::from(-100)),
            (ids[1], BigInt::from(-200)),
            (ids[2], BigInt::from(300)),
        ];
        let mut b2 = b1.clone();
        b2.reverse();
        let p1 = propose_plan(&b1, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        let p2 = propose_plan(&b2, "EUR", DEFAULT_EXACT_BUDGET).unwrap();
        assert_eq!(p1, p2);
    }

    #[test]
    fn exact_solver_matches_spike_behavior() {
        // Direct test of the ported settle() function.
        let balances = vec![-100, -200, 300];
        let transfers = settle(&balances, &Budget::unbounded()).unwrap();
        assert_eq!(transfers.len(), 2);
        // Verify zeroing.
        let mut state = balances.clone();
        for t in &transfers {
            state[t.from] += t.amount;
            state[t.to] -= t.amount;
        }
        assert!(state.iter().all(|&b| b == 0));
    }

    #[test]
    fn exact_solver_rejects_nonzero_sum() {
        let balances = vec![-100, 200];
        assert_eq!(
            settle(&balances, &Budget::unbounded()).unwrap_err(),
            Error::SumNotZero
        );
    }

    #[test]
    fn exact_solver_respects_step_budget() {
        let balances = vec![-500, -300, -200, 400, 350, 250];
        let budget = Budget {
            max_steps: Some(1),
            ..Budget::default()
        };
        assert!(matches!(
            settle(&balances, &budget),
            Err(Error::Interrupted(Interrupted::StepBudget))
        ));
    }
}
