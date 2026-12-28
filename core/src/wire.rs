//! Explicit wire DTO conversion for the canonical event JSON.
//!
//! The canonical envelope (delivery contract, storage protocol §2/§12) is:
//!
//! ```json
//! {
//!   "id": "<uuid>", "change_id": "<uuid>", "group_id": "<uuid>",
//!   "type": "expense.created", "payload": { ... }, "at": "<rfc3339>",
//!   "by": "<member uuid or unknown>",
//!   "previous": ["<uuid>"], "basis": ["<uuid>"], "corrects": "<uuid>"
//! }
//! ```
//!
//! `corrects` is omitted when absent; unknown fields are retained by storage
//! in the envelope arena. There are no numbers or nulls in canonical event
//! JSON: amounts are decimal strings, ratios are reduced numerator/denominator
//! strings, IDs and timestamps are strings. Conversion here is explicit and
//! validating — it never relies on serde's generic number handling as
//! canonical proof.
//!
//! Payload parsing reads only the known domain fields of each event type
//! (protocol §12) and ignores unrelated unknown members, which stay
//! byte-exact in the storage arena. Shells projecting a storage payload into
//! the JSON value this codec parses use [`payload_schema`] to walk only the
//! known fields, so unknown members are never traversed. Split amounts use
//! the flat tagged form `{"kind": "fixed", "amount": …}` /
//! `{"kind": "ratio", "fraction": {…}}`, and dispute resolutions use
//! `expense.resolved` with a tagged `outcome` (`replacement` / `deletion`).

use std::collections::BTreeMap;
use std::str::FromStr;

use bigdecimal::BigDecimal;
use chrono::{DateTime, Utc};
use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::{
    DomainEvent, EventEnvelope, Expense, MoneySplit, Ratio, ResolutionOutcome, Settlement, Split,
    SplitKind, SplitMode, UNKNOWN_ACTOR,
};

/// The canonical wire shape of one envelope. Field names match the shared
/// storage `HistoryEntry` (`event_type` maps to the wire key `type`), so a
/// shell can serialize a storage entry to JSON and hand it straight to
/// [`envelope_from_value`]. `previous` and `basis` are required keys
/// (protocol §2); unknown fields are retained, never dropped or
/// reinterpreted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireEnvelope {
    pub id: Uuid,
    pub change_id: Uuid,
    pub group_id: Uuid,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: serde_json::Value,
    pub at: String,
    pub by: String,
    pub previous: Vec<Uuid>,
    pub basis: Vec<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corrects: Option<Uuid>,
    /// Unknown fields are retained, never dropped or reinterpreted.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// One known payload position the wire codec reads, published so shells can
/// project a storage payload into the JSON value the codec parses without
/// traversing unknown members (which live on in the storage arena).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadField {
    /// A string or boolean scalar, projected as-is.
    Scalar,
    /// An object; only the listed known members are projected. Unknown
    /// members are skipped without being traversed.
    Object(&'static [(&'static str, PayloadField)]),
    /// An array; every element is projected with the element schema.
    Array(&'static PayloadField),
}

static FRACTION_SCHEMA: PayloadField = PayloadField::Object(&[
    ("denominator", PayloadField::Scalar),
    ("numerator", PayloadField::Scalar),
]);
static SPLIT_SCHEMA: PayloadField = PayloadField::Object(&[
    ("amount", PayloadField::Scalar),
    ("fraction", FRACTION_SCHEMA),
    ("kind", PayloadField::Scalar),
    ("member_id", PayloadField::Scalar),
]);
static MONEY_SCHEMA: PayloadField = PayloadField::Object(&[
    ("amount", PayloadField::Scalar),
    ("converted_amount", PayloadField::Scalar),
    ("converted_currency", PayloadField::Scalar),
    ("exchange_rate", FRACTION_SCHEMA),
    ("split_mode", PayloadField::Scalar),
    ("splits", PayloadField::Array(&SPLIT_SCHEMA)),
]);
static EXPENSE_SCHEMA: PayloadField = PayloadField::Object(&[
    ("currency", PayloadField::Scalar),
    ("datetime", PayloadField::Scalar),
    ("description", PayloadField::Scalar),
    ("group_id", PayloadField::Scalar),
    ("id", PayloadField::Scalar),
    ("money", MONEY_SCHEMA),
    ("paid_by", PayloadField::Scalar),
]);
static OUTCOME_SCHEMA: PayloadField =
    PayloadField::Object(&[("expense", EXPENSE_SCHEMA), ("kind", PayloadField::Scalar)]);
static SETTLEMENT_SCHEMA: PayloadField = PayloadField::Object(&[
    ("amount", PayloadField::Scalar),
    ("currency", PayloadField::Scalar),
    ("datetime", PayloadField::Scalar),
    ("exchange_rate", FRACTION_SCHEMA),
    ("from", PayloadField::Scalar),
    ("group_id", PayloadField::Scalar),
    ("id", PayloadField::Scalar),
    ("obligation_amount", PayloadField::Scalar),
    ("obligation_currency", PayloadField::Scalar),
    ("to", PayloadField::Scalar),
]);
static GROUP_CREATED_SCHEMA: PayloadField = PayloadField::Object(&[
    ("display_name", PayloadField::Scalar),
    ("group_id", PayloadField::Scalar),
]);
static DISPLAY_NAME_SCHEMA: PayloadField =
    PayloadField::Object(&[("display_name", PayloadField::Scalar)]);
static HOME_CURRENCY_SCHEMA: PayloadField =
    PayloadField::Object(&[("home_currency", PayloadField::Scalar)]);
static MEMBER_NAME_SCHEMA: PayloadField = PayloadField::Object(&[
    ("display_name", PayloadField::Scalar),
    ("member_id", PayloadField::Scalar),
]);
static MEMBER_ID_SCHEMA: PayloadField =
    PayloadField::Object(&[("member_id", PayloadField::Scalar)]);
static EXPENSE_CREATED_SCHEMA: PayloadField = PayloadField::Object(&[("expense", EXPENSE_SCHEMA)]);
static EXPENSE_UPDATED_SCHEMA: PayloadField = PayloadField::Object(&[
    ("expense", EXPENSE_SCHEMA),
    ("expense_id", PayloadField::Scalar),
]);
static EXPENSE_ID_SCHEMA: PayloadField =
    PayloadField::Object(&[("expense_id", PayloadField::Scalar)]);
static EXPENSE_RESOLVED_SCHEMA: PayloadField = PayloadField::Object(&[
    ("expense_id", PayloadField::Scalar),
    ("outcome", OUTCOME_SCHEMA),
]);
static SETTLEMENT_RECORDED_SCHEMA: PayloadField =
    PayloadField::Object(&[("settlement", SETTLEMENT_SCHEMA)]);

/// The known payload schema of each shared event type (protocol §12), or
/// `None` for event types the core does not parse.
pub fn payload_schema(event_type: &str) -> Option<PayloadField> {
    Some(match event_type {
        "group.created" => GROUP_CREATED_SCHEMA,
        "group.renamed" => DISPLAY_NAME_SCHEMA,
        "group.home_currency_set" => HOME_CURRENCY_SCHEMA,
        "member.added" | "member.renamed" => MEMBER_NAME_SCHEMA,
        "member.removed" => MEMBER_ID_SCHEMA,
        "expense.created" => EXPENSE_CREATED_SCHEMA,
        "expense.updated" => EXPENSE_UPDATED_SCHEMA,
        "expense.deleted" => EXPENSE_ID_SCHEMA,
        "expense.resolved" => EXPENSE_RESOLVED_SCHEMA,
        "settlement.recorded" => SETTLEMENT_RECORDED_SCHEMA,
        _ => return None,
    })
}

fn uuid_str(id: Uuid) -> String {
    id.to_string()
}

fn parse_uuid(field: &str, value: &str) -> Result<Uuid, String> {
    Uuid::parse_str(value).map_err(|_| format!("{field} is not a valid UUID: '{value}'"))
}

fn as_object<'a>(
    value: &'a serde_json::Value,
    what: &str,
) -> Result<&'a serde_json::Map<String, serde_json::Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))
}

fn member_value<'a>(
    object: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
    what: &str,
) -> Result<&'a serde_json::Value, String> {
    object
        .get(key)
        .ok_or_else(|| format!("{what} is missing '{key}'"))
}

fn member_string(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    what: &str,
) -> Result<String, String> {
    member_value(object, key, what)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("{what} field '{key}' is not a string"))
}

/// Parse a canonical decimal string (protocol §12). Exponent notation is not
/// canonical and is rejected. BigDecimal's Display preserves scale, so a
/// plain round-trip would accept trailing zeros ("12.50" displays as
/// "12.50"); the canonical form is the NORMALIZED display, which strips
/// them ("12.5"). Non-canonical spellings are rejected on the wire, never
/// silently rewritten.
fn parse_decimal(field: &str, value: &str) -> Result<BigDecimal, String> {
    if value.contains('e') || value.contains('E') {
        return Err(format!(
            "{field} is not a canonical decimal string: '{value}'"
        ));
    }
    let parsed = BigDecimal::from_str(value)
        .map_err(|_| format!("{field} is not a valid decimal string: '{value}'"))?;
    if parsed.normalized().to_string() != value {
        return Err(format!(
            "{field} is not a canonical decimal string: '{value}'"
        ));
    }
    Ok(parsed)
}

fn decimal_str(value: &BigDecimal) -> String {
    value.to_string()
}

/// Parse a canonical base-10 ASCII integer (protocol §12): no plus sign, no
/// leading zeroes, no whitespace, no decimal point or exponent; the value
/// must round-trip through BigInt's Display.
fn parse_canonical_integer(field: &str, value: &str) -> Result<BigInt, String> {
    let parsed =
        BigInt::from_str(value).map_err(|_| format!("{field} is not an integer: '{value}'"))?;
    if parsed.to_string() != value {
        return Err(format!("{field} is not a canonical integer: '{value}'"));
    }
    Ok(parsed)
}

/// Parse a canonical fraction object (protocol §12): `numerator` and
/// `denominator` are canonical integer strings, the fraction is reduced, and
/// the domain requires it positive. Unknown members are ignored.
fn parse_ratio(field: &str, value: &serde_json::Value) -> Result<Ratio, String> {
    let object = as_object(value, field)?;
    let numerator = parse_canonical_integer(
        &format!("{field} numerator"),
        &member_string(object, "numerator", field)?,
    )?;
    let denominator = parse_canonical_integer(
        &format!("{field} denominator"),
        &member_string(object, "denominator", field)?,
    )?;
    // Build without normalizing so the reduced-form check sees the raw wire
    // values; canonical fractions must already be reduced.
    let raw = Ratio {
        numerator,
        denominator,
    };
    if raw.numerator <= BigInt::from(0) || raw.denominator <= BigInt::from(0) {
        return Err(format!("{field} must be positive"));
    }
    if !raw.is_reduced() {
        return Err(format!("{field} is not a reduced fraction: {raw}"));
    }
    Ok(raw)
}

fn ratio_to_value(ratio: &Ratio) -> serde_json::Value {
    serde_json::json!({
        "denominator": ratio.denominator.to_string(),
        "numerator": ratio.numerator.to_string(),
    })
}

fn parse_datetime(field: &str, value: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(value)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| format!("{field} is not an RFC 3339 timestamp: '{value}'"))
}

fn datetime_str(value: &DateTime<Utc>) -> String {
    // Exact roundtrip for payload datetimes: UTC "Z" suffix with fractional
    // seconds only when non-zero.
    value.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true)
}

/// Parse the envelope timestamp in the canonical UTC profile
/// (YYYY-MM-DDTHH:MM:SSZ): fixed widths, uppercase `T`/`Z`, whole seconds, no
/// numeric offsets or fractional seconds. Second `60` is accepted only at
/// 23:59:60 (chrono's leap-second representation); the pinned leap-date table
/// remains storage's structural check — protocol §2 assigns `at` validation
/// to storage, so the core does not duplicate that table.
fn parse_envelope_at(value: &str) -> Result<DateTime<Utc>, String> {
    let invalid = || format!("envelope at is not in the canonical UTC profile: '{value}'");
    let bytes = value.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
        || !bytes.iter().enumerate().all(|(index, byte)| {
            matches!(index, 4 | 7 | 10 | 13 | 16 | 19) || byte.is_ascii_digit()
        })
    {
        return Err(invalid());
    }
    let number = |range: std::ops::Range<usize>| -> u32 {
        value[range].parse().expect("ASCII digits checked above")
    };
    let (year, month, day) = (number(0..4), number(5..7), number(8..10));
    let (hour, minute, second) = (number(11..13), number(14..16), number(17..19));
    if hour > 23 || minute > 59 || second > 60 || (second == 60 && (hour != 23 || minute != 59)) {
        return Err(invalid());
    }
    let date = match chrono::NaiveDate::from_ymd_opt(year as i32, month, day) {
        Some(date) => date,
        None => return Err(invalid()),
    };
    let time = if second == 60 {
        match chrono::NaiveTime::from_hms_nano_opt(23, 59, 59, 1_000_000_000) {
            Some(time) => time,
            None => return Err(invalid()),
        }
    } else {
        match chrono::NaiveTime::from_hms_opt(hour, minute, second) {
            Some(time) => time,
            None => return Err(invalid()),
        }
    };
    Ok(date.and_time(time).and_utc())
}

fn envelope_at_str(value: &DateTime<Utc>) -> String {
    // The storage canonical profile for the envelope timestamp: whole
    // seconds, UTC "Z" suffix (YYYY-MM-DDTHH:MM:SSZ). Core truncates the
    // captured timestamp to whole seconds, so this never loses precision.
    value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Parse one split in the flat tagged form (protocol §12): `kind` is exactly
/// `fixed` (with `amount`, without `fraction`) or `ratio` (with `fraction`,
/// without `amount`). Mixed, missing or unknown variant fields are refused;
/// unrelated unknown members are ignored.
fn parse_split(value: &serde_json::Value) -> Result<Split, String> {
    let object = as_object(value, "split")?;
    let member_id = parse_uuid(
        "split member_id",
        &member_string(object, "member_id", "split")?,
    )?;
    let kind = member_string(object, "kind", "split")?;
    let amount = object.get("amount");
    let fraction = object.get("fraction");
    match kind.as_str() {
        "fixed" => {
            if fraction.is_some() {
                return Err("fixed split must not carry a fraction".to_string());
            }
            let amount = member_string(object, "amount", "fixed split")?;
            Ok(Split {
                member_id,
                kind: SplitKind::Fixed(parse_decimal("split fixed amount", &amount)?),
            })
        }
        "ratio" => {
            if amount.is_some() {
                return Err("ratio split must not carry an amount".to_string());
            }
            let fraction = member_value(object, "fraction", "ratio split")?;
            Ok(Split {
                member_id,
                kind: SplitKind::Ratio(parse_ratio("split ratio", fraction)?),
            })
        }
        other => Err(format!("split kind is not valid: '{other}'")),
    }
}

fn split_to_value(split: &Split) -> serde_json::Value {
    match &split.kind {
        SplitKind::Fixed(amount) => serde_json::json!({
            "amount": decimal_str(amount),
            "kind": "fixed",
            "member_id": uuid_str(split.member_id),
        }),
        SplitKind::Ratio(ratio) => serde_json::json!({
            "fraction": ratio_to_value(ratio),
            "kind": "ratio",
            "member_id": uuid_str(split.member_id),
        }),
    }
}

fn parse_expense(value: &serde_json::Value) -> Result<Expense, String> {
    let object = as_object(value, "expense")?;
    let money_object = as_object(member_value(object, "money", "expense")?, "expense money")?;
    let split_mode = match member_string(money_object, "split_mode", "expense money")?.as_str() {
        "equal" => SplitMode::Equal,
        "custom" => SplitMode::Custom,
        "remainder" => SplitMode::Remainder,
        other => return Err(format!("expense split_mode is not valid: '{other}'")),
    };
    let splits = member_value(money_object, "splits", "expense money")?
        .as_array()
        .ok_or_else(|| "expense splits is not an array".to_string())?
        .iter()
        .map(parse_split)
        .collect::<Result<Vec<_>, _>>()?;
    // Optional manual conversion: all three fields present together or all
    // absent (financial validation of the conversion happens on replay).
    // The trio lives in the money object (one consistency unit with amount
    // and splits).
    let rated = money_object.contains_key("exchange_rate")
        || money_object.contains_key("converted_amount")
        || money_object.contains_key("converted_currency");
    let (exchange_rate, converted_amount, converted_currency) = if rated {
        (
            Some(parse_ratio(
                "expense exchange_rate",
                member_value(money_object, "exchange_rate", "expense money")?,
            )?),
            Some(parse_decimal(
                "expense converted_amount",
                &member_string(money_object, "converted_amount", "expense money")?,
            )?),
            Some(member_string(
                money_object,
                "converted_currency",
                "expense money",
            )?),
        )
    } else {
        (None, None, None)
    };
    Ok(Expense {
        id: parse_uuid("expense id", &member_string(object, "id", "expense")?)?,
        group_id: parse_uuid(
            "expense group_id",
            &member_string(object, "group_id", "expense")?,
        )?,
        description: member_string(object, "description", "expense")?,
        paid_by: parse_uuid(
            "expense paid_by",
            &member_string(object, "paid_by", "expense")?,
        )?,
        currency: member_string(object, "currency", "expense")?,
        datetime: parse_datetime(
            "expense datetime",
            &member_string(object, "datetime", "expense")?,
        )?,
        money: MoneySplit {
            amount: parse_decimal(
                "expense amount",
                &member_string(money_object, "amount", "expense money")?,
            )?,
            split_mode,
            splits,
            exchange_rate,
            converted_amount,
            converted_currency,
        },
    })
}

fn expense_to_value(expense: &Expense) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": uuid_str(expense.id),
        "group_id": uuid_str(expense.group_id),
        "description": expense.description,
        "paid_by": uuid_str(expense.paid_by),
        "currency": expense.currency,
        "datetime": datetime_str(&expense.datetime),
        "money": {
            "amount": decimal_str(&expense.money.amount),
            "split_mode": match expense.money.split_mode {
                SplitMode::Equal => "equal",
                SplitMode::Custom => "custom",
                SplitMode::Remainder => "remainder",
            },
            "splits": expense.money.splits.iter().map(split_to_value).collect::<Vec<_>>(),
        },
    });
    // The conversion trio rides inside the money object (one consistency
    // unit with amount and splits).
    if let (Some(rate), Some(amount), Some(currency)) = (
        &expense.money.exchange_rate,
        &expense.money.converted_amount,
        &expense.money.converted_currency,
    ) {
        value["money"]["exchange_rate"] = ratio_to_value(rate);
        value["money"]["converted_amount"] = serde_json::Value::String(decimal_str(amount));
        value["money"]["converted_currency"] = serde_json::Value::String(currency.clone());
    }
    value
}

fn parse_settlement(value: &serde_json::Value) -> Result<Settlement, String> {
    let object = as_object(value, "settlement")?;
    Ok(Settlement {
        id: parse_uuid("settlement id", &member_string(object, "id", "settlement")?)?,
        group_id: parse_uuid(
            "settlement group_id",
            &member_string(object, "group_id", "settlement")?,
        )?,
        from: parse_uuid(
            "settlement from",
            &member_string(object, "from", "settlement")?,
        )?,
        to: parse_uuid("settlement to", &member_string(object, "to", "settlement")?)?,
        amount: parse_decimal(
            "settlement amount",
            &member_string(object, "amount", "settlement")?,
        )?,
        currency: member_string(object, "currency", "settlement")?,
        obligation_amount: parse_decimal(
            "settlement obligation_amount",
            &member_string(object, "obligation_amount", "settlement")?,
        )?,
        obligation_currency: member_string(object, "obligation_currency", "settlement")?,
        exchange_rate: parse_ratio(
            "settlement exchange_rate",
            member_value(object, "exchange_rate", "settlement")?,
        )?,
        datetime: parse_datetime(
            "settlement datetime",
            &member_string(object, "datetime", "settlement")?,
        )?,
    })
}

fn settlement_to_value(settlement: &Settlement) -> serde_json::Value {
    serde_json::json!({
        "id": uuid_str(settlement.id),
        "group_id": uuid_str(settlement.group_id),
        "from": uuid_str(settlement.from),
        "to": uuid_str(settlement.to),
        "amount": decimal_str(&settlement.amount),
        "currency": settlement.currency,
        "obligation_amount": decimal_str(&settlement.obligation_amount),
        "obligation_currency": settlement.obligation_currency,
        "exchange_rate": ratio_to_value(&settlement.exchange_rate),
        "datetime": datetime_str(&settlement.datetime),
    })
}

/// Parse the tagged `outcome` of an `expense.resolved` payload (protocol
/// §12): `replacement` requires a full `expense`, `deletion` forbids one.
/// Unrelated unknown members are ignored.
fn parse_outcome(value: &serde_json::Value) -> Result<ResolutionOutcome, String> {
    let what = "expense.resolved outcome";
    let object = as_object(value, what)?;
    let kind = member_string(object, "kind", what)?;
    match kind.as_str() {
        "replacement" => Ok(ResolutionOutcome::Replacement {
            expense: parse_expense(member_value(object, "expense", what)?)?,
        }),
        "deletion" => {
            if object.contains_key("expense") {
                return Err("deletion outcome must not carry an expense".to_string());
            }
            Ok(ResolutionOutcome::Deletion)
        }
        other => Err(format!("{what} kind is not valid: '{other}'")),
    }
}

fn outcome_to_value(outcome: &ResolutionOutcome) -> serde_json::Value {
    match outcome {
        ResolutionOutcome::Replacement { expense } => serde_json::json!({
            "expense": expense_to_value(expense),
            "kind": "replacement",
        }),
        ResolutionOutcome::Deletion => serde_json::json!({
            "kind": "deletion",
        }),
    }
}

/// Convert a domain event payload to its canonical wire JSON value.
pub fn payload_to_wire(event: &DomainEvent) -> serde_json::Value {
    match event {
        DomainEvent::GroupCreated {
            group_id,
            display_name,
        } => serde_json::json!({
            "group_id": uuid_str(*group_id),
            "display_name": display_name,
        }),
        DomainEvent::GroupRenamed { display_name } => serde_json::json!({
            "display_name": display_name,
        }),
        DomainEvent::GroupHomeCurrencySet { home_currency } => serde_json::json!({
            "home_currency": home_currency,
        }),
        DomainEvent::MemberAdded {
            member_id,
            display_name,
        } => serde_json::json!({
            "member_id": uuid_str(*member_id),
            "display_name": display_name,
        }),
        DomainEvent::MemberRenamed {
            member_id,
            display_name,
        } => serde_json::json!({
            "member_id": uuid_str(*member_id),
            "display_name": display_name,
        }),
        DomainEvent::MemberRemoved { member_id } => serde_json::json!({
            "member_id": uuid_str(*member_id),
        }),
        DomainEvent::ExpenseCreated { expense } => serde_json::json!({
            "expense": expense_to_value(expense),
        }),
        DomainEvent::ExpenseUpdated {
            expense_id,
            expense,
        } => serde_json::json!({
            "expense_id": uuid_str(*expense_id),
            "expense": expense_to_value(expense),
        }),
        DomainEvent::ExpenseDeleted { expense_id } => serde_json::json!({
            "expense_id": uuid_str(*expense_id),
        }),
        DomainEvent::ExpenseResolved {
            expense_id,
            outcome,
        } => serde_json::json!({
            "expense_id": uuid_str(*expense_id),
            "outcome": outcome_to_value(outcome),
        }),
        DomainEvent::SettlementRecorded { settlement } => serde_json::json!({
            "settlement": settlement_to_value(settlement),
        }),
    }
}

/// Parse a wire payload value into a domain event, validating the canonical
/// string forms. Only the known domain fields of each event type are read;
/// unrelated unknown members are ignored (they stay byte-exact in the storage
/// arena). `event_type` is the envelope's wire `type` tag.
pub fn payload_from_wire(
    event_type: &str,
    payload: &serde_json::Value,
) -> Result<DomainEvent, String> {
    let what = format!("payload of '{event_type}'");
    let object = payload
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))?;
    match event_type {
        "group.created" => Ok(DomainEvent::GroupCreated {
            group_id: parse_uuid("group_id", &member_string(object, "group_id", &what)?)?,
            display_name: member_string(object, "display_name", &what)?,
        }),
        "group.renamed" => Ok(DomainEvent::GroupRenamed {
            display_name: member_string(object, "display_name", &what)?,
        }),
        "group.home_currency_set" => Ok(DomainEvent::GroupHomeCurrencySet {
            home_currency: member_string(object, "home_currency", &what)?,
        }),
        "member.added" => Ok(DomainEvent::MemberAdded {
            member_id: parse_uuid("member_id", &member_string(object, "member_id", &what)?)?,
            display_name: member_string(object, "display_name", &what)?,
        }),
        "member.renamed" => Ok(DomainEvent::MemberRenamed {
            member_id: parse_uuid("member_id", &member_string(object, "member_id", &what)?)?,
            display_name: member_string(object, "display_name", &what)?,
        }),
        "member.removed" => Ok(DomainEvent::MemberRemoved {
            member_id: parse_uuid("member_id", &member_string(object, "member_id", &what)?)?,
        }),
        "expense.created" => Ok(DomainEvent::ExpenseCreated {
            expense: parse_expense(member_value(object, "expense", &what)?)?,
        }),
        "expense.updated" => Ok(DomainEvent::ExpenseUpdated {
            expense_id: parse_uuid("expense_id", &member_string(object, "expense_id", &what)?)?,
            expense: parse_expense(member_value(object, "expense", &what)?)?,
        }),
        "expense.deleted" => Ok(DomainEvent::ExpenseDeleted {
            expense_id: parse_uuid("expense_id", &member_string(object, "expense_id", &what)?)?,
        }),
        "expense.resolved" => Ok(DomainEvent::ExpenseResolved {
            expense_id: parse_uuid("expense_id", &member_string(object, "expense_id", &what)?)?,
            outcome: parse_outcome(member_value(object, "outcome", &what)?)?,
        }),
        "settlement.recorded" => Ok(DomainEvent::SettlementRecorded {
            settlement: parse_settlement(member_value(object, "settlement", &what)?)?,
        }),
        other => Err(format!("unknown event type '{other}'")),
    }
}

/// Convert a typed envelope to its canonical wire JSON value.
pub fn envelope_to_value(envelope: &EventEnvelope) -> serde_json::Value {
    let wire = WireEnvelope {
        id: envelope.id,
        change_id: envelope.change_id,
        group_id: envelope.group_id,
        event_type: envelope.event_type.clone(),
        payload: payload_to_wire(&envelope.payload),
        at: envelope_at_str(&envelope.at),
        by: envelope.by.clone(),
        previous: envelope.previous.clone(),
        basis: envelope.basis.clone(),
        corrects: envelope.corrects,
        extra: BTreeMap::new(),
    };
    serde_json::to_value(wire).expect("wire envelope serialization is infallible")
}

/// Parse a canonical wire JSON value into a typed envelope, validating every
/// field. Unknown envelope fields are retained in `extra` on the wire struct
/// but do not affect the typed envelope.
pub fn envelope_from_value(value: &serde_json::Value) -> Result<EventEnvelope, String> {
    let wire: WireEnvelope =
        serde_json::from_value(value.clone()).map_err(|e| format!("invalid envelope: {e}"))?;
    envelope_from_wire(&wire)
}

/// Typed conversion from the wire struct (used by storage adapters that
/// deserialize [`WireEnvelope`] directly).
pub fn envelope_from_wire(wire: &WireEnvelope) -> Result<EventEnvelope, String> {
    if wire.event_type.is_empty() {
        return Err("envelope type is empty".to_string());
    }
    let payload = payload_from_wire(&wire.event_type, &wire.payload)?;
    if payload.event_type() != wire.event_type {
        return Err(format!(
            "envelope type '{}' does not match its payload",
            wire.event_type
        ));
    }
    if wire.by.is_empty() {
        return Err("envelope by is empty".to_string());
    }
    if wire.by != UNKNOWN_ACTOR && Uuid::parse_str(&wire.by).is_err() {
        return Err(format!(
            "envelope by is not a UUID or 'unknown': '{}'",
            wire.by
        ));
    }
    let at = parse_envelope_at(&wire.at)?;
    let mut basis = wire.basis.clone();
    let sorted_distinct = {
        let mut sorted = basis.clone();
        sorted.sort();
        sorted.dedup();
        sorted == basis
    };
    if !sorted_distinct {
        return Err("envelope basis is not sorted and distinct".to_string());
    }
    basis.shrink_to_fit();
    let mut previous = wire.previous.clone();
    {
        let mut seen = std::collections::BTreeSet::new();
        if previous.iter().any(|id| !seen.insert(*id)) {
            return Err("envelope previous contains duplicates".to_string());
        }
    }
    previous.shrink_to_fit();
    Ok(EventEnvelope {
        id: wire.id,
        change_id: wire.change_id,
        group_id: wire.group_id,
        event_type: wire.event_type.clone(),
        payload,
        at,
        by: wire.by.clone(),
        previous,
        basis,
        corrects: wire.corrects,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{
        DomainEvent, Expense, MoneySplit, Ratio, ResolutionOutcome, Split, SplitKind, SplitMode,
    };

    fn sample_expense() -> Expense {
        Expense {
            id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            description: "Dinner".to_string(),
            paid_by: Uuid::new_v4(),
            currency: "CHF".to_string(),
            datetime: DateTime::from_timestamp(1_700_000_000, 0).expect("timestamp"),
            money: MoneySplit {
                amount: BigDecimal::from_str("120").expect("decimal"),
                splits: vec![
                    Split {
                        member_id: Uuid::new_v4(),
                        kind: SplitKind::Fixed(BigDecimal::from_str("20").expect("decimal")),
                    },
                    Split {
                        member_id: Uuid::new_v4(),
                        kind: SplitKind::Ratio(Ratio {
                            numerator: BigInt::from(1),
                            denominator: BigInt::from(2),
                        }),
                    },
                ],
                split_mode: SplitMode::Custom,
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        }
    }

    fn expense_payload(splits: serde_json::Value) -> serde_json::Value {
        let expense = sample_expense();
        let mut value = expense_to_value(&expense);
        value["money"]["splits"] = splits;
        serde_json::json!({ "expense": value })
    }

    fn sample_envelope() -> EventEnvelope {
        EventEnvelope {
            id: Uuid::new_v4(),
            change_id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            event_type: "member.removed".to_string(),
            payload: DomainEvent::MemberRemoved {
                member_id: Uuid::new_v4(),
            },
            at: DateTime::from_timestamp(1_700_000_000, 0).expect("timestamp"),
            by: Uuid::new_v4().to_string(),
            previous: vec![],
            basis: vec![],
            corrects: None,
        }
    }

    #[test]
    fn splits_use_the_flat_tagged_wire_form() {
        let expense = sample_expense();
        let value = payload_to_wire(&DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        });
        let splits = value["expense"]["money"]["splits"]
            .as_array()
            .expect("splits array");
        // Flat tag: kind sits beside the amount fields, not around them.
        assert_eq!(
            splits[0],
            serde_json::json!({
                "amount": "20",
                "kind": "fixed",
                "member_id": expense.money.splits[0].member_id.to_string(),
            })
        );
        assert_eq!(
            splits[1],
            serde_json::json!({
                "fraction": { "denominator": "2", "numerator": "1" },
                "kind": "ratio",
                "member_id": expense.money.splits[1].member_id.to_string(),
            })
        );
        let parsed = payload_from_wire("expense.created", &value).expect("wire parse");
        assert_eq!(parsed, DomainEvent::ExpenseCreated { expense });
    }

    #[test]
    fn split_variant_fields_are_refused_when_mixed_missing_or_unknown() {
        let member = Uuid::new_v4().to_string();
        let fixed = serde_json::json!({ "amount": "20", "kind": "fixed", "member_id": member });
        let ratio = serde_json::json!({
            "fraction": { "denominator": "2", "numerator": "1" },
            "kind": "ratio",
            "member_id": member,
        });
        for splits in [
            // fixed carrying a fraction
            serde_json::json!([{ "amount": "20", "fraction": { "denominator": "2", "numerator": "1" }, "kind": "fixed", "member_id": member }]),
            // ratio carrying an amount
            serde_json::json!([{ "amount": "20", "fraction": { "denominator": "2", "numerator": "1" }, "kind": "ratio", "member_id": member }]),
            // unknown kind
            serde_json::json!([{ "amount": "20", "kind": "percent", "member_id": member }]),
            // fixed missing amount
            serde_json::json!([{ "kind": "fixed", "member_id": member }]),
            // ratio missing fraction
            serde_json::json!([{ "kind": "ratio", "member_id": member }]),
        ] {
            assert!(
                payload_from_wire("expense.created", &expense_payload(splits)).is_err(),
                "mixed/missing/unknown variant fields must be refused"
            );
        }
        // The clean forms parse.
        assert!(
            payload_from_wire(
                "expense.created",
                &expense_payload(serde_json::json!([fixed, ratio]))
            )
            .is_ok()
        );
    }

    #[test]
    fn decimal_amounts_must_be_canonical_no_trailing_zeros() {
        // bigdecimal's Display preserves scale, so the plain round-trip
        // accepts "12.50"; the canonical form is the normalized display
        // (protocol §12). Non-canonical spellings are refused on the wire.
        let member = Uuid::new_v4().to_string();
        let expense_with_amount = |amount: &str| {
            let mut value = expense_payload(serde_json::json!([]));
            value["expense"]["money"]["amount"] = serde_json::json!(amount);
            value
        };
        for amount in [
            "12.50",  // trailing zero
            "0.10",   // trailing zero
            "10.0",   // trailing zero
            "100.00", // trailing zeros
            "1.230",  // trailing zero
            "-12.50", // negative trailing zero
            "0.0",    // zero with fraction
            "12.",    // bare decimal point
            ".5",     // missing integer part
            "+12.5",  // plus sign
            "012.5",  // leading zero
            "1e2",    // exponent
        ] {
            assert!(
                payload_from_wire("expense.created", &expense_with_amount(amount)).is_err(),
                "non-canonical amount {amount:?} must be refused"
            );
        }
        for amount in ["12.5", "0.1", "10", "100", "1.23", "0", "0.05", "-12.5"] {
            assert!(
                payload_from_wire("expense.created", &expense_with_amount(amount)).is_ok(),
                "canonical amount {amount:?} must parse"
            );
        }

        // Fixed split amounts go through the same parser.
        let split_with_amount = |amount: &str| {
            expense_payload(serde_json::json!([{
                "amount": amount,
                "kind": "fixed",
                "member_id": member,
            }]))
        };
        assert!(
            payload_from_wire("expense.created", &split_with_amount("20.50")).is_err(),
            "non-canonical fixed split amount must be refused"
        );
        assert!(
            payload_from_wire("expense.created", &split_with_amount("20.5")).is_ok(),
            "canonical fixed split amount must parse"
        );

        // Settlement amounts and obligation amounts go through it too.
        let settlement = |amount: &str, obligation: &str| crate::domain::Settlement {
            id: Uuid::new_v4(),
            group_id: Uuid::new_v4(),
            from: Uuid::new_v4(),
            to: Uuid::new_v4(),
            amount: BigDecimal::from_str(amount).expect("decimal"),
            currency: "EUR".to_string(),
            obligation_amount: BigDecimal::from_str(obligation).expect("decimal"),
            obligation_currency: "EUR".to_string(),
            exchange_rate: Ratio::one(),
            datetime: DateTime::from_timestamp(1_700_000_000, 0).expect("timestamp"),
        };
        let mut value = payload_to_wire(&DomainEvent::SettlementRecorded {
            settlement: settlement("12.5", "12.5"),
        });
        value["settlement"]["amount"] = serde_json::json!("12.50");
        assert!(
            payload_from_wire("settlement.recorded", &value).is_err(),
            "non-canonical settlement amount must be refused"
        );
        let mut value = payload_to_wire(&DomainEvent::SettlementRecorded {
            settlement: settlement("12.5", "12.5"),
        });
        value["settlement"]["obligation_amount"] = serde_json::json!("12.50");
        assert!(
            payload_from_wire("settlement.recorded", &value).is_err(),
            "non-canonical obligation amount must be refused"
        );
        assert!(
            payload_from_wire(
                "settlement.recorded",
                &payload_to_wire(&DomainEvent::SettlementRecorded {
                    settlement: settlement("12.5", "12.5")
                })
            )
            .is_ok(),
            "canonical settlement amounts must parse"
        );
    }

    #[test]
    fn ratio_spelling_must_be_canonical() {
        let member = Uuid::new_v4().to_string();
        let split_with = |numerator: &str, denominator: &str| {
            expense_payload(serde_json::json!([{
                "fraction": { "denominator": denominator, "numerator": numerator },
                "kind": "ratio",
                "member_id": member,
            }]))
        };
        for (numerator, denominator) in [
            ("+1", "2"),  // plus sign
            ("01", "2"),  // leading zero
            (" 1", "2"),  // leading whitespace
            ("1 ", "2"),  // trailing whitespace
            ("-0", "2"),  // negative zero
            ("1.0", "2"), // decimal point
            ("1e2", "2"), // exponent
            ("2", "4"),   // not reduced
            ("1", "0"),   // zero denominator
            ("-1", "2"),  // domain positivity
            ("1", "-2"),  // domain positivity
        ] {
            assert!(
                payload_from_wire("expense.created", &split_with(numerator, denominator)).is_err(),
                "non-canonical fraction {numerator}/{denominator} must be refused"
            );
        }
        assert!(
            payload_from_wire("expense.created", &split_with("1", "2")).is_ok(),
            "canonical reduced fraction parses"
        );
    }

    #[test]
    fn expense_resolved_carries_a_tagged_outcome() {
        let expense = sample_expense();
        let expense_id = expense.id;

        let replacement = DomainEvent::ExpenseResolved {
            expense_id,
            outcome: ResolutionOutcome::Replacement {
                expense: expense.clone(),
            },
        };
        let value = payload_to_wire(&replacement);
        assert_eq!(
            value["expense_id"],
            serde_json::json!(expense_id.to_string())
        );
        assert_eq!(value["outcome"]["kind"], serde_json::json!("replacement"));
        assert_eq!(
            value["outcome"]["expense"]["id"],
            serde_json::json!(expense_id.to_string())
        );
        assert_eq!(
            payload_from_wire("expense.resolved", &value).expect("replacement parses"),
            replacement
        );

        let deletion = DomainEvent::ExpenseResolved {
            expense_id,
            outcome: ResolutionOutcome::Deletion,
        };
        let value = payload_to_wire(&deletion);
        assert_eq!(value["outcome"], serde_json::json!({ "kind": "deletion" }));
        assert_eq!(
            payload_from_wire("expense.resolved", &value).expect("deletion parses"),
            deletion
        );

        // A deletion forbids an expense; a replacement requires one; an
        // unknown outcome kind is refused.
        let mut bad = payload_to_wire(&deletion);
        bad["outcome"]["expense"] = expense_to_value(&expense);
        assert!(payload_from_wire("expense.resolved", &bad).is_err());
        let mut bad = payload_to_wire(&replacement);
        bad["outcome"]
            .as_object_mut()
            .expect("outcome object")
            .remove("expense");
        assert!(payload_from_wire("expense.resolved", &bad).is_err());
        let mut bad = payload_to_wire(&deletion);
        bad["outcome"]["kind"] = serde_json::json!("merge");
        assert!(payload_from_wire("expense.resolved", &bad).is_err());
    }

    #[test]
    fn unrelated_unknown_payload_members_are_ignored() {
        let expense = sample_expense();
        let clean = payload_to_wire(&DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        });
        let mut extended = clean.clone();
        extended["x_future"] = serde_json::json!({ "nested": [true, { "deep": "value" }] });
        extended["expense"]["x_future"] = serde_json::json!("kept in the arena");
        extended["expense"]["money"]["splits"][0]["x_future"] = serde_json::json!(42);
        extended["expense"]["money"]["splits"][1]["fraction"]["x_future"] = serde_json::json!(null);
        assert_eq!(
            payload_from_wire("expense.created", &extended).expect("unknown members tolerated"),
            payload_from_wire("expense.created", &clean).expect("clean parse")
        );

        // Unknown members inside the resolved outcome are ignored as well.
        let resolved = DomainEvent::ExpenseResolved {
            expense_id: expense.id,
            outcome: ResolutionOutcome::Replacement {
                expense: expense.clone(),
            },
        };
        let mut value = payload_to_wire(&resolved);
        value["outcome"]["x_future"] = serde_json::json!({ "anything": true });
        assert_eq!(
            payload_from_wire("expense.resolved", &value)
                .expect("unknown outcome members tolerated"),
            resolved
        );
    }

    #[test]
    fn rated_expense_round_trips_with_frozen_conversion() {
        let mut expense = sample_expense();
        expense.money.exchange_rate =
            Some(Ratio::new(BigInt::from(119), BigInt::from(125)).unwrap());
        expense.money.converted_amount = Some(BigDecimal::from_str("95.2").unwrap());
        expense.money.converted_currency = Some("EUR".to_string());
        let value = payload_to_wire(&DomainEvent::ExpenseCreated {
            expense: expense.clone(),
        });
        assert_eq!(
            value["expense"]["money"]["converted_amount"],
            serde_json::json!("95.2")
        );
        assert_eq!(
            value["expense"]["money"]["exchange_rate"],
            serde_json::json!({ "denominator": "125", "numerator": "119" })
        );
        let parsed = payload_from_wire("expense.created", &value).expect("wire parse");
        assert_eq!(parsed, DomainEvent::ExpenseCreated { expense });
    }

    #[test]
    fn rated_expense_fields_are_all_or_nothing() {
        let expense = sample_expense();
        let mut value = expense_to_value(&expense);
        value["money"]["exchange_rate"] =
            serde_json::json!({ "denominator": "125", "numerator": "119" });
        // Only the rate present: the trio is incomplete and must be refused.
        assert!(
            payload_from_wire("expense.created", &serde_json::json!({ "expense": value })).is_err()
        );
    }

    #[test]
    fn home_currency_event_round_trips() {
        let event = DomainEvent::GroupHomeCurrencySet {
            home_currency: "CHF".to_string(),
        };
        let value = payload_to_wire(&event);
        assert_eq!(value, serde_json::json!({ "home_currency": "CHF" }));
        assert_eq!(
            payload_from_wire("group.home_currency_set", &value).expect("wire parse"),
            event
        );
        assert_eq!(
            payload_schema("group.home_currency_set"),
            Some(HOME_CURRENCY_SCHEMA)
        );
    }

    #[test]
    fn envelope_wire_fields_are_strict() {
        let value = envelope_to_value(&sample_envelope());

        // previous and basis are required keys (protocol §2).
        for key in ["previous", "basis"] {
            let mut missing = value.clone();
            missing
                .as_object_mut()
                .expect("envelope object")
                .remove(key);
            assert!(
                envelope_from_value(&missing).is_err(),
                "missing {key} must be refused"
            );
        }

        // The envelope timestamp must be in the canonical UTC profile.
        for at in [
            "2026-12-27T10:15:30+02:00", // numeric offset
            "2026-12-27T10:15:30.5Z",    // fractional seconds
            "2026-12-27 10:15:30Z",      // space separator
            "2026-12-27T10:15:30z",      // lowercase z
            "2026-02-30T10:15:30Z",      // invalid calendar day
            "2026-12-27T24:00:00Z",      // hour 24
            "2026-12-27T10:60:00Z",      // minute 60
            "2026-12-27T12:34:60Z",      // leap second outside 23:59
            "2026-12-27T10:15:30",       // missing Z
        ] {
            let mut bad = value.clone();
            bad["at"] = serde_json::json!(at);
            assert!(
                envelope_from_value(&bad).is_err(),
                "non-canonical at '{at}' must be refused"
            );
        }
        // A pinned-profile leap second at 23:59:60 parses (the pinned-date
        // table itself is storage's structural check).
        let mut leap = value.clone();
        leap["at"] = serde_json::json!("1983-06-30T23:59:60Z");
        assert!(envelope_from_value(&leap).is_ok());
        // The canonical form round-trips.
        assert!(envelope_from_value(&value).is_ok());
    }
}
