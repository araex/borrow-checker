//! Shared presentation boundary. IDs are opaque to UIs. All text inputs stay exact.
use serde::{Deserialize, Serialize};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Form {
    pub description: String,
    pub amount: String,
    pub payer: String,
    /// Empty = excluded. "20" = fixed. "1/2" = ratio of remainder.
    pub ana: String,
    pub bo: String,
    pub cy: String,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            description: "Lunch".into(),
            amount: "12".into(),
            payer: "Ana".into(),
            ana: "1/2".into(),
            bo: "1/2".into(),
            cy: String::new(),
        }
    }
}

/// Viewer's position on one expense row: `lent` (green) or `owe` (red).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Lent,
    Owe,
}

/// Sign of a balance row, derived from the signed amount.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BalanceDirection {
    Positive,
    Negative,
    Neutral,
}

/// Display-rounded share for the viewer: nearest cent, ties to even.
/// `approximate` is set when rounding changed the exact value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareView {
    pub direction: Direction,
    pub amount: String,
    pub approximate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpenseRow {
    pub version: String,
    /// Pre-formatted by the host, e.g. "Dec 24".
    pub date: String,
    pub payer: String,
    pub description: String,
    /// Exact total with currency, e.g. "12 CHF".
    pub total: String,
    pub participants: Vec<String>,
    pub your_share: ShareView,
    /// Raw editor prefill; wire format unchanged.
    pub form: Form,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BalanceRow {
    pub person: String,
    /// Signed amount with currency, e.g. "+6.00 CHF".
    pub amount: String,
    pub direction: BalanceDirection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRow {
    pub actor: String,
    pub verb: String,
    pub summary: String,
    /// Event id is in the snapshot's pending set.
    pub pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub version: String,
    pub author: String,
    /// Pre-formatted by the host, e.g. "Dec 24 12:00".
    pub time: String,
    /// Exact amount with currency; null on a deletion version.
    pub amount: Option<String>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dispute {
    pub choices: Vec<Choice>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Screen {
    pub device: String,
    pub pending: usize,
    pub expenses: Vec<ExpenseRow>,
    pub balances: Vec<BalanceRow>,
    pub history: Vec<ActivityRow>,
    pub disputes: Vec<Dispute>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action")]
pub enum Action {
    Refresh,
    Sync,
    Switch,
    Create {
        form: Form,
    },
    Update {
        version: String,
        form: Form,
    },
    Delete {
        version: String,
    },
    /// All versions displayed and the choice to keep. None = explicit deletion.
    Resolve {
        reviewed: Vec<String>,
        keep: Option<String>,
    },
}

pub fn desktop() -> Client {
    Client::open(
        std::env::var_os("BC_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir)
                    .join(".borrow-checker-poc")
            }),
    )
}
use crate::{api::*, dispatch, Git};
use std::path::PathBuf;

pub struct Client {
    root: PathBuf,
    actor: Id,
}

impl Client {
    pub fn open(root: PathBuf) -> Self {
        Self { root, actor: ANA }
    }

    pub fn send(&mut self, action: Action) -> Screen {
        if matches!(action, Action::Switch) {
            self.actor = if self.actor == ANA { BO } else { ANA };
        }
        let device = name(self.actor);
        let result = (|| {
            std::fs::create_dir_all(&self.root).map_err(|_| Error::Storage)?;
            let mut store = Git::open(&self.root.join(device), &self.root.join("shared.git"))?;
            let change = apply(&mut store, self.actor, action);
            let mut screen = render(&store.load()?, self.actor)?;
            screen.error = change.err().map(explain);
            Ok::<_, Error>(screen)
        })();
        Screen {
            device: device.into(),
            ..result.unwrap_or_else(|err| Screen {
                error: Some(explain(err)),
                ..Default::default()
            })
        }
    }

    /// JNI uses the same actions as native Rust, with a versioned JSON envelope.
    pub fn exchange(&mut self, device: &str, json: &str) -> String {
        self.actor = if device == "Bo" { BO } else { ANA };
        let response = match serde_json::from_str::<Envelope<Action>>(json) {
            Ok(input) if input.version == VERSION => self.send(input.body),
            other => Screen {
                device: name(self.actor).into(),
                error: Some(explain(if other.is_ok() {
                    Error::UnsupportedVersion
                } else {
                    Error::Invalid
                })),
                ..Default::default()
            },
        };
        serde_json::to_string(&Envelope {
            version: VERSION,
            body: response,
        })
        .expect("screen is JSON data")
    }
}

fn explain(err: Error) -> String {
    let message = match err {
        Error::Invalid => "The shares don't add up to the expense total. Adjust the amounts or ratios until they match the total exactly.",
        Error::Stale => "This expense changed since you opened it. Review the conflict, then try again.",
        Error::DuplicateId => "This change was already applied.",
        Error::Storage => "Couldn't save to local storage — the change wasn't saved. Try again.",
        Error::Corrupt => "This trip's history can't be read — the saved data appears damaged.",
        Error::UnsupportedVersion => "This trip was saved by a different app version and can't be opened here.",
    };
    message.into()
}

fn name(id: Id) -> &'static str {
    PEOPLE
        .iter()
        .find(|p| p.0 == id)
        .map(|p| p.1)
        .unwrap_or("Unknown")
}

fn split_text(e: &Expense, id: Id) -> String {
    e.splits
        .iter()
        .find(|s| s.entity_id == id)
        .map(|s| match &s.share {
            Share::Fixed(v) => v.clone(),
            Share::Ratio(r) => format!("{}/{}", r.numerator, r.denominator),
        })
        .unwrap_or_default()
}

impl From<&Expense> for Form {
    fn from(e: &Expense) -> Self {
        Self {
            description: e.description.clone(),
            amount: e.amount.clone(),
            payer: name(e.paid_by).into(),
            ana: split_text(e, ANA),
            bo: split_text(e, BO),
            cy: split_text(e, CY),
        }
    }
}

impl Form {
    /// In the equal editor a checked name contributes one part. Keep the
    /// existing wire format so old expenses and custom shares round-trip.
    pub fn participants(&self) -> [bool; 3] {
        [&self.ana, &self.bo, &self.cy].map(|s| !s.trim().is_empty())
    }

    pub fn with_equal_split(mut self, selected: [bool; 3]) -> Self {
        let count = selected.iter().filter(|&&yes| yes).count();
        [self.ana, self.bo, self.cy] = selected.map(|yes| {
            if yes {
                format!("1/{count}")
            } else {
                String::new()
            }
        });
        self
    }

    /// Fixed shares stay custom even if their amounts happen to match.
    pub fn is_equal_split(&self) -> bool {
        let selected = self.participants();
        selected.contains(&true) && self.clone().with_equal_split(selected) == *self
    }

    fn expense(self, id: Id, datetime: String) -> StoreResult<Expense> {
        let paid_by = PEOPLE
            .iter()
            .find(|p| p.1 == self.payer)
            .ok_or(Error::Invalid)?
            .0;
        let splits = [(ANA, self.ana), (BO, self.bo), (CY, self.cy)]
            .into_iter()
            .filter_map(|(entity_id, text)| {
                let text = text.trim();
                if text.is_empty() {
                    return None;
                }
                let share = match text.split_once('/') {
                    Some((n, d)) => Share::Ratio(Fraction {
                        numerator: n.trim().into(),
                        denominator: d.trim().into(),
                    }),
                    None => Share::Fixed(text.into()),
                };
                Some(Split { entity_id, share })
            })
            .collect();
        Ok(Expense {
            id,
            ledger_id: TRIP,
            datetime,
            description: self.description,
            paid_by,
            amount: self.amount.trim().into(),
            currency: "CHF".into(),
            splits,
        })
    }
}

fn parse_id(text: &str) -> StoreResult<Id> {
    text.parse().map_err(|_| Error::Invalid)
}

fn apply(store: &mut dyn Storage, by: Id, action: Action) -> StoreResult<()> {
    let at = chrono::Utc::now().to_rfc3339();
    let (kind, expense_id, previous, value) = match action {
        Action::Refresh | Action::Switch => return Ok(()),
        Action::Sync => return dispatch(store, Request::Sync).map(|_| ()),
        Action::Create { form } => {
            let id = Id::new_v4();
            (
                Kind::Create,
                id,
                vec![],
                Some(form.expense(id, at.clone())?),
            )
        }
        Action::Update { version, form } => {
            let prev = parse_id(&version)?;
            let snapshot = store.load()?;
            let old = snapshot
                .events
                .get(&prev)
                .and_then(|e| e.value.as_ref())
                .ok_or(Error::Stale)?;
            (
                Kind::Update,
                old.id,
                vec![prev],
                Some(form.expense(old.id, old.datetime.clone())?),
            )
        }
        Action::Delete { version } => {
            let prev = parse_id(&version)?;
            let id = store
                .load()?
                .events
                .get(&prev)
                .ok_or(Error::Stale)?
                .expense_id;
            (Kind::Delete, id, vec![prev], None)
        }
        Action::Resolve { reviewed, keep } => {
            let previous = reviewed
                .iter()
                .map(|s| parse_id(s))
                .collect::<StoreResult<Vec<_>>>()?;
            let snapshot = store.load()?;
            let find = |id: &Id| snapshot.events.get(id).ok_or(Error::Stale);
            let expense_id = find(previous.first().ok_or(Error::Stale)?)?.expense_id;
            let value = if let Some(version) = keep {
                let id = parse_id(&version)?;
                if !previous.contains(&id) {
                    return Err(Error::Stale);
                }
                find(&id)?.value.clone()
            } else {
                None
            };
            (Kind::Resolve, expense_id, previous, value)
        }
    };
    dispatch(
        store,
        Request::Save(Event {
            id: Id::new_v4(),
            by,
            at,
            kind,
            expense_id,
            previous,
            value,
        }),
    )
    .map(|_| ())
}

fn summary(e: &Expense) -> String {
    let splits = PEOPLE
        .iter()
        .filter_map(|&(id, n)| {
            let text = split_text(e, id);
            (!text.is_empty()).then(|| format!("{n} {text}"))
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "{} · CHF {} · {} paid · {}",
        e.description,
        e.amount,
        name(e.paid_by),
        splits
    )
}

/// Sentence-case display verb for the activity row; the wire format keeps `Kind`'s
/// `Debug` spelling, only the rendered row changes.
fn verb(kind: Kind) -> &'static str {
    match kind {
        Kind::Create => "added",
        Kind::Update => "updated",
        Kind::Delete => "deleted",
        Kind::Resolve => "resolved",
    }
}

fn outcome(value: &Option<Expense>) -> String {
    value
        .as_ref()
        .map(summary)
        .unwrap_or_else(|| "Deleted".into())
}

/// Host-formatted labels keep frontends parse-free.
fn date_label(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|d| d.format("%b %-d").to_string())
        .unwrap_or_else(|_| at.to_string())
}

fn time_label(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|d| d.format("%b %-d %H:%M").to_string())
        .unwrap_or_else(|_| at.to_string())
}

fn money(amount: &str, currency: &str) -> String {
    format!("{amount} {currency}")
}

fn render(snapshot: &Snapshot, viewer: Id) -> StoreResult<Screen> {
    let query = |request| bc_core::execute(snapshot, request, |_| unreachable!("read-only query"));
    let Reply::Ledger(l) = query(Request::GetLedger)? else {
        return Err(Error::Corrupt);
    };
    let Reply::History(h) = query(Request::ReadHistory)? else {
        return Err(Error::Corrupt);
    };
    let expenses = l
        .expenses
        .iter()
        .map(|e| {
            let v = e.value.as_ref().ok_or(Error::Corrupt)?;
            let (lent, exact) = bc_core::position(v, viewer);
            let (amount, approximate) = bc_core::round_display(&exact);
            Ok(ExpenseRow {
                version: e.id.to_string(),
                date: date_label(&v.datetime),
                payer: name(v.paid_by).into(),
                description: v.description.clone(),
                total: money(&v.amount, &v.currency),
                participants: v
                    .splits
                    .iter()
                    .filter_map(|s| {
                        PEOPLE
                            .iter()
                            .find(|(id, _)| *id == s.entity_id)
                            .map(|(_, n)| (*n).to_string())
                    })
                    .collect(),
                your_share: ShareView {
                    direction: if lent {
                        Direction::Lent
                    } else {
                        Direction::Owe
                    },
                    amount: format!("{amount} CHF"),
                    approximate,
                },
                form: v.into(),
            })
        })
        .collect::<StoreResult<Vec<_>>>()?;
    let balances = l
        .balances
        .unwrap_or_default()
        .into_iter()
        .map(|b| {
            let direction = if b.payable.starts_with('-') {
                BalanceDirection::Negative
            } else if b.payable == "0.00" {
                BalanceDirection::Neutral
            } else {
                BalanceDirection::Positive
            };
            let sign = match direction {
                BalanceDirection::Positive => "+",
                _ => "",
            };
            BalanceRow {
                person: name(b.entity_id).into(),
                amount: format!("{sign}{} CHF", b.payable),
                direction,
            }
        })
        .collect();
    let history = h
        .iter()
        .rev()
        .map(|entry| {
            let e = &entry.event;
            let mut values = entry.before.iter().map(outcome).collect::<Vec<_>>();
            values.push(outcome(&e.value));
            ActivityRow {
                actor: name(e.by).into(),
                verb: verb(e.kind).into(),
                summary: values.join(" → "),
                pending: snapshot.pending.contains(&e.id),
            }
        })
        .collect();
    let disputes = l
        .disputes
        .values()
        .map(|heads| Dispute {
            choices: heads
                .iter()
                .map(|e| Choice {
                    version: e.id.to_string(),
                    author: name(e.by).into(),
                    time: time_label(&e.at),
                    amount: e.value.as_ref().map(|v| money(&v.amount, &v.currency)),
                    summary: outcome(&e.value),
                })
                .collect(),
        })
        .collect();
    Ok(Screen {
        expenses,
        balances,
        history,
        disputes,
        pending: l.pending,
        ..Default::default()
    })
}
