//! Splitwise CSV export import.
//!
//! A Splitwise group export ("Download CSV") is a comma-separated file whose
//! header is localized — German `Datum,Beschreibung,Kategorie,Kosten,Währung`
//! or English `Date,Description,Category,Cost,Currency` — followed by one
//! column per group member. Each expense row carries the total cost and, per
//! member, the *net balance change* of that expense (positive = paid more
//! than their share, negative = owes). Rows without a positive cost (the
//! `Gesamtbilanz`/total row, zero-cost payment rows) are skipped.
//!
//! The import maps each row to one [`Expense`]: the single member with a
//! positive net is the payer, and every member's share is reconstructed as
//! `paid - net` (fixed amounts, so the split sums to the cost exactly). When
//! all shares are equal the expense is stored as an equal split, otherwise as
//! a custom fixed split. Parsing and mapping are pure; `lib.rs` turns the
//! result into one atomic batch of `expense.created` events in the existing
//! group.

use std::str::FromStr;

use bigdecimal::BigDecimal;
use chrono::NaiveDate;
use uuid::Uuid;

use crate::domain::{Expense, MoneySplit, Ratio, Split, SplitKind, SplitMode};
use crate::validation::{SUPPORTED_CURRENCIES, amount_too_large, is_whole_payment_unit};

/// One expense row of the export.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitwiseRow {
    /// Record number in the file (1-based, header = 1) for error messages.
    /// Quoted fields may span physical lines, so this can differ from the
    /// physical line number.
    pub line: usize,
    pub date: NaiveDate,
    pub description: String,
    pub cost: BigDecimal,
    pub currency: String,
    /// Net balance change per person column (aligned with
    /// [`SplitwiseExport::people`]).
    pub nets: Vec<BigDecimal>,
}

/// A parsed Splitwise group export.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitwiseExport {
    /// Member display names, one per amount column after the currency column.
    pub people: Vec<String>,
    pub rows: Vec<SplitwiseRow>,
}

/// German and English Splitwise export headers (first five columns).
const HEADERS: [&[&str]; 2] = [
    &["Datum", "Beschreibung", "Kategorie", "Kosten", "Währung"],
    &["Date", "Description", "Category", "Cost", "Currency"],
];

/// Split `text` into CSV records, honoring `"…"` quoting (`""` escapes a
/// quote; newlines inside quotes stay in the field). A leading UTF-8 BOM is
/// stripped. An unterminated quote is an error, not a silently swallowed file.
fn parse_records(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut records: Vec<Vec<String>> = Vec::new();
    let mut field = String::new();
    let mut record: Vec<String> = Vec::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            in_quotes = true;
        } else if c == ',' {
            record.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            record.push(std::mem::take(&mut field));
            records.push(std::mem::take(&mut record));
        } else {
            field.push(c);
        }
    }
    if in_quotes {
        return Err("The file ends inside a quoted field (unterminated '\"').".to_string());
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    Ok(records)
}

/// Accept only plain decimal numbers (`-12.50`) — no exponents, separators or
/// signs beyond a leading minus — so a financial import never silently
/// reinterprets surprising input.
fn is_plain_decimal(field: &str) -> bool {
    let digits = field.strip_prefix('-').unwrap_or(field);
    let mut parts = digits.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    match parts.next() {
        Some(frac) => {
            !int.is_empty()
                && int.bytes().all(|b| b.is_ascii_digit())
                && !frac.is_empty()
                && frac.bytes().all(|b| b.is_ascii_digit())
        }
        None => !int.is_empty() && int.bytes().all(|b| b.is_ascii_digit()),
    }
}

fn parse_amount(field: &str, line: usize, what: &str) -> Result<BigDecimal, String> {
    let trimmed = field.trim();
    if !is_plain_decimal(trimmed) {
        return Err(format!(
            "Row {line}: the {what} '{field}' is not a valid number."
        ));
    }
    BigDecimal::from_str(trimmed)
        .map_err(|_| format!("Row {line}: the {what} '{field}' is not a valid number."))
}

/// Parse a Splitwise group export. Rows with an empty cost (the total row)
/// and blank lines are skipped; everything else is validated.
pub fn parse(text: &str) -> Result<SplitwiseExport, String> {
    let records = parse_records(text)?;
    let Some(header) = records.first() else {
        return Err("The file is empty.".to_string());
    };
    let header: Vec<String> = header.iter().map(|f| f.trim().to_string()).collect();
    let is_splitwise = HEADERS
        .iter()
        .any(|expected| header.len() >= expected.len() && header[..expected.len()] == **expected);
    if !is_splitwise {
        return Err(
            "This doesn't look like a Splitwise CSV export (expected a 'Datum,…,Währung' or 'Date,…,Currency' header)."
                .to_string(),
        );
    }
    let people: Vec<String> = header[5..].to_vec();
    if people.is_empty() {
        return Err("The export has no person columns.".to_string());
    }
    for (index, name) in people.iter().enumerate() {
        if name.is_empty() {
            return Err(format!("Person column {} has no name.", index + 6));
        }
    }

    let mut rows: Vec<SplitwiseRow> = Vec::new();
    for (offset, record) in records.iter().enumerate().skip(1) {
        let line = offset + 1;
        if record.iter().all(|f| f.trim().is_empty()) {
            continue;
        }
        if record.len() != 5 + people.len() {
            return Err(format!(
                "Row {line}: expected {} columns, found {}.",
                5 + people.len(),
                record.len()
            ));
        }
        let cost_field = record[3].trim();
        if cost_field.is_empty() {
            // Total row ("Gesamtbilanz"): not an expense.
            continue;
        }
        let date = NaiveDate::parse_from_str(record[0].trim(), "%Y-%m-%d")
            .map_err(|_| format!("Row {line}: the date must look like 2026-12-26."))?;
        let cost = parse_amount(cost_field, line, "cost")?;
        if cost == 0 {
            // Zero-cost row (e.g. a recorded payment): not an expense.
            continue;
        }
        if cost < 0 {
            return Err(format!("Row {line}: the cost must be a positive number."));
        }
        if amount_too_large(&cost) {
            return Err(format!("Row {line}: the cost is too large."));
        }
        // The per-row support check also enforces one currency per export:
        // today only EUR is supported, so any other currency fails here.
        let row_currency = record[4].trim().to_string();
        if !SUPPORTED_CURRENCIES.contains(&row_currency.as_str()) {
            return Err(format!(
                "Row {line}: unsupported currency '{row_currency}'. Only {} is supported.",
                SUPPORTED_CURRENCIES.join(", ")
            ));
        }
        let mut nets = Vec::with_capacity(people.len());
        for (index, field) in record[5..].iter().enumerate() {
            nets.push(parse_amount(
                field,
                line,
                &format!("amount for {}", people[index]),
            )?);
        }
        rows.push(SplitwiseRow {
            line,
            date,
            description: record[1].trim().to_string(),
            cost,
            currency: row_currency,
            nets,
        });
    }
    Ok(SplitwiseExport { people, rows })
}

/// Suggest a column→member mapping by name similarity: one entry per person
/// column, `Some(member index)` when a member plausibly matches, else `None`.
/// Matching is done on normalized names (whitespace-collapsed, lowercase):
/// exact full-name match first, then first-token match (`Colin Berner` →
/// `Colin`), then containment in either direction. Each member is suggested at
/// most once — the first column that matches wins, later ones stay unassigned.
pub fn suggest_mapping(people: &[String], member_names: &[String]) -> Vec<Option<usize>> {
    fn normalize(text: &str) -> String {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }
    let people_n: Vec<String> = people.iter().map(|p| normalize(p)).collect();
    let members_n: Vec<String> = member_names.iter().map(|m| normalize(m)).collect();
    let mut used = vec![false; member_names.len()];
    let mut out: Vec<Option<usize>> = vec![None; people.len()];
    // Passes in decreasing confidence: exact full name, first token, containment.
    for pass in 0..3 {
        for (person, slot) in people_n.iter().zip(out.iter_mut()) {
            if slot.is_some() {
                continue;
            }
            let person_first = person.split(' ').next().unwrap_or("");
            for (i, member) in members_n.iter().enumerate() {
                if used[i] {
                    continue;
                }
                let matches = match pass {
                    0 => member == person,
                    1 => !person_first.is_empty() && member.split(' ').next() == Some(person_first),
                    _ => {
                        !person.is_empty()
                            && !member.is_empty()
                            && (member.contains(person.as_str())
                                || person.contains(member.as_str()))
                    }
                };
                if matches {
                    used[i] = true;
                    *slot = Some(i);
                    break;
                }
            }
        }
    }
    out
}

impl SplitwiseExport {
    /// Per person column: true when the person's net is non-zero in at least
    /// one expense row, i.e. they are involved in some transaction. Columns
    /// that are never involved don't need a member mapping.
    pub fn involved(&self) -> Vec<bool> {
        (0..self.people.len())
            .map(|c| self.rows.iter().any(|row| row.nets[c] != 0))
            .collect()
    }

    /// Build one expense per row. `column_member[c]` is the member ID for
    /// people column `c` (`None` for uninvolved columns, which never appear
    /// as payer or split participant) — a purely positional mapping (column 1 →
    /// `column_member[0]`, …), regardless of the column names.
    pub fn expenses(
        &self,
        group_id: Uuid,
        column_member: &[Option<Uuid>],
    ) -> Result<Vec<Expense>, String> {
        if column_member.len() != self.people.len() {
            return Err(format!(
                "The export lists {} people, but {} members were provided.",
                self.people.len(),
                column_member.len()
            ));
        }
        let mut expenses = Vec::with_capacity(self.rows.len());
        for row in &self.rows {
            expenses.push(self.expense(group_id, column_member, row)?);
        }
        Ok(expenses)
    }

    fn expense(
        &self,
        group_id: Uuid,
        column_member: &[Option<Uuid>],
        row: &SplitwiseRow,
    ) -> Result<Expense, String> {
        let label = if row.description.is_empty() {
            format!("Row {}", row.line)
        } else {
            format!("Row {} ('{}')", row.line, row.description)
        };
        // The payer is the single person whose balance went up.
        let payers: Vec<usize> = row
            .nets
            .iter()
            .enumerate()
            .filter(|(_, net)| **net > 0)
            .map(|(i, _)| i)
            .collect();
        let payer = match payers.as_slice() {
            [] => return Err(format!("{label}: no one is marked as paying this expense.")),
            [payer] => *payer,
            many => {
                let names = many
                    .iter()
                    .map(|&i| self.people[i].as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "{label}: several people paid ({names}); multi-payer rows are not supported."
                ));
            }
        };
        // share_i = paid_i - net_i; with a single payer paid_payer = cost.
        let mut shares: Vec<BigDecimal> = row
            .nets
            .iter()
            .enumerate()
            .map(|(i, net)| if i == payer { &row.cost - net } else { -net })
            .collect();
        // Splitwise nets sum to zero per row; absorb any rounding residual
        // into the payer's share so the shares sum to the cost exactly.
        let sum: BigDecimal = shares.iter().fold(BigDecimal::from(0), |a, b| a + b);
        let residual = &row.cost - sum;
        shares[payer] += &residual;
        // A negative share means the row is inconsistent (nets don't match the
        // cost): dropping it would make the stored splits sum to more than
        // the cost, which replay validation would reject later.
        if let Some((i, _)) = shares.iter().enumerate().find(|(_, s)| **s < 0) {
            return Err(format!(
                "{label}: the amount for {} is negative, so the row doesn't add up to the cost of {}.",
                self.people[i],
                row.cost.normalized()
            ));
        }
        // Aggregate shares per member: several export columns may map to the
        // same member (an explicit duplicate mapping); their shares combine so
        // each member appears at most once in the splits. Columns without a
        // mapping are uninvolved and always have a zero share.
        let mut share_by_member: Vec<(Uuid, BigDecimal)> = Vec::new();
        for (i, share) in shares.iter().enumerate() {
            let Some(member) = column_member[i] else {
                continue;
            };
            match share_by_member.iter_mut().find(|(m, _)| *m == member) {
                Some(entry) => entry.1 += share,
                None => share_by_member.push((member, share.clone())),
            }
        }
        // The payer may end up outside the split (share 0): the payer and
        // the split membership are independent in the domain model.
        let participants: Vec<usize> = share_by_member
            .iter()
            .enumerate()
            .filter(|(_, (_, share))| *share > 0)
            .map(|(i, _)| i)
            .collect();
        if participants.is_empty() {
            return Err(format!("{label}: no one has a share in this expense."));
        }
        for &i in &participants {
            if !is_whole_payment_unit(&share_by_member[i].1) {
                return Err(format!(
                    "{label}: the amounts are not whole {currency} cents, which can't be stored exactly.",
                    currency = row.currency
                ));
            }
        }
        // The payer is an involved column, so its mapping entry must be present.
        let payer_member = column_member[payer].ok_or_else(|| {
            format!(
                "{label}: {} is not matched to a member of the group.",
                self.people[payer]
            )
        })?;
        let n = participants.len();
        let first_share = share_by_member[participants[0]].1.clone().normalized();
        let (split_mode, splits) = if participants
            .iter()
            .all(|&i| share_by_member[i].1.normalized() == first_share)
            && &first_share * BigDecimal::from(n as i64) == row.cost.normalized()
        {
            // All shares equal: store as a plain equal split.
            let ratio = Ratio::equal_share(n).map_err(|error| format!("{label}: {error}"))?;
            (
                SplitMode::Equal,
                participants
                    .iter()
                    .map(|&i| Split {
                        member_id: share_by_member[i].0,
                        kind: SplitKind::Ratio(ratio.clone()),
                    })
                    .collect(),
            )
        } else {
            (
                SplitMode::Custom,
                participants
                    .iter()
                    .map(|&i| Split {
                        member_id: share_by_member[i].0,
                        kind: SplitKind::Fixed(share_by_member[i].1.clone().normalized()),
                    })
                    .collect(),
            )
        };
        let datetime = row
            .date
            .and_hms_opt(0, 0, 0)
            .expect("midnight is a valid time")
            .and_utc();
        Ok(Expense {
            id: Uuid::new_v4(),
            group_id,
            description: row.description.clone(),
            paid_by: payer_member,
            currency: row.currency.clone(),
            datetime,
            money: MoneySplit {
                amount: row.cost.clone().normalized(),
                split_mode,
                splits,
                // The export's currency is taken as-is; no FX conversion.
                exchange_rate: None,
                converted_amount: None,
                converted_currency: None,
            },
        })
    }
}

/// The example export from the feature request (40c3 trip, German header,
/// with a Gesamtbilanz total row), shared by the parser and event tests.
#[cfg(test)]
pub(crate) const SAMPLE_CSV: &str = "Datum,Beschreibung,Kategorie,Kosten,Währung,serafin,Nicholas Wright,Thomas Fitze,lukas.beyeler,Colin Berner\n\
\n\
2026-12-26,🚇,Allgemein,41.00,EUR,32.80,-8.20,-8.20,-8.20,-8.20\n\
2026-12-26,ticket ccc,Allgemein,460.00,EUR,230.00,0.00,0.00,-230.00,0.00\n\
2026-12-26,🎒🔐,Allgemein,8.00,EUR,-1.60,-1.60,6.40,-1.60,-1.60\n\
2026-12-26,☕ 🍎  🍰,Allgemein,33.00,EUR,-6.60,-6.60,-6.60,26.40,-6.60\n\
2026-12-26,max,Allgemein,210.00,EUR,-45.00,-45.00,165.00,-45.00,-30.00\n\
2026-12-26,💦 💦 🥛,Allgemein,5.88,EUR,0.00,-1.75,-1.75,0.00,3.50\n\
2026-12-26,🦌🦄,Allgemein,140.00,EUR,-35.30,-25.90,-32.90,-22.90,117.00\n\
2026-12-26,🎟️,Allgemein,220.00,EUR,0.00,-220.00,220.00,0.00,0.00\n\
2026-12-27,🥤,Allgemein,2.50,EUR,0.00,0.00,2.50,0.00,-2.50\n\
2026-12-27,💸,Allgemein,40.00,EUR,40.00,0.00,0.00,0.00,-40.00\n\
2026-12-28,🫖🥃🧊,Allgemein,26.00,EUR,-6.50,-6.50,-6.50,19.50,0.00\n\
2026-12-28,🧉,Allgemein,6.00,EUR,0.00,3.00,-3.00,0.00,0.00\n\
2026-12-28,pauli fish,Allgemein,135.00,EUR,108.00,-27.00,-27.00,-27.00,-27.00\n\
\n\
2026-12-28,Gesamtbilanz, , ,EUR,315.80,-339.55,307.95,-288.80,4.60\n\
";

#[cfg(test)]
mod tests {
    use super::SAMPLE_CSV as SAMPLE;
    use super::*;
    use crate::domain::DomainEvent;

    fn sample_export() -> SplitwiseExport {
        parse(SAMPLE).expect("sample parses")
    }

    /// Map the people columns to fixed member IDs.
    fn member_ids(export: &SplitwiseExport) -> Vec<Option<Uuid>> {
        export.people.iter().map(|_| Some(Uuid::new_v4())).collect()
    }

    #[test]
    fn parses_the_sample_export_and_skips_the_total_row() {
        let export = sample_export();
        assert_eq!(
            export.people,
            vec![
                "serafin",
                "Nicholas Wright",
                "Thomas Fitze",
                "lukas.beyeler",
                "Colin Berner"
            ]
        );
        assert_eq!(export.rows.len(), 13);
        let first = &export.rows[0];
        assert_eq!(first.date.to_string(), "2026-12-26");
        assert_eq!(first.description, "🚇");
        assert_eq!(first.cost.to_string(), "41.00");
        assert_eq!(first.currency, "EUR");
        assert_eq!(first.nets.len(), 5);
    }

    #[test]
    fn accepts_the_english_header_and_quoted_fields() {
        let csv = "Date,Description,Category,Cost,Currency,Ana,Bo\n\
                   \"2026-01-02\",\"Dinner, with comma\",General,12.00,EUR,6.00,-6.00\n";
        let export = parse(csv).expect("parses");
        assert_eq!(export.people, vec!["Ana", "Bo"]);
        assert_eq!(export.rows.len(), 1);
        assert_eq!(export.rows[0].description, "Dinner, with comma");
    }

    #[test]
    fn rejects_non_splitwise_files() {
        let err = parse("a,b,c\n1,2,3\n").expect_err("not splitwise");
        assert!(
            err.contains("doesn't look like a Splitwise CSV export"),
            "{err}"
        );
        assert!(parse("").expect_err("empty").contains("empty"));
    }

    #[test]
    fn rejects_bad_rows_with_the_row_number() {
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-13-99,Dinner,Allgemein,10.00,EUR,5.00,-5.00\n";
        let err = parse(csv).expect_err("bad date");
        assert!(err.contains("Row 2"), "{err}");
        assert!(err.contains("2026-12-26"), "{err}");

        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,5.00\n";
        let err = parse(csv).expect_err("column count");
        assert!(err.contains("expected 7 columns, found 6"), "{err}");

        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,Dinner,Allgemein,10.00,CHF,5.00,-5.00\n";
        let err = parse(csv).expect_err("currency");
        assert!(err.contains("unsupported currency 'CHF'"), "{err}");

        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,5.00,-5.00\n\
                   2026-01-03,Taxi,Allgemein,8.00,USD,4.00,-4.00\n";
        let err = parse(csv).expect_err("second currency");
        assert!(err.contains("unsupported currency 'USD'"), "{err}");
    }

    #[test]
    fn maps_rows_to_expenses_with_payer_and_exact_shares() {
        let export = sample_export();
        let members = member_ids(&export);
        let expenses = export
            .expenses(Uuid::new_v4(), &members)
            .expect("all rows map");
        assert_eq!(expenses.len(), 13);

        // 🚇 41.00 paid by serafin, split equally among all five.
        let e = &expenses[0];
        assert_eq!(e.paid_by, members[0].unwrap());
        assert_eq!(e.money.amount.to_string(), "41");
        assert_eq!(e.money.split_mode, SplitMode::Equal);
        assert_eq!(e.money.splits.len(), 5);
        assert!(
            e.money
                .splits
                .iter()
                .all(|s| matches!(&s.kind, SplitKind::Ratio(r) if r.to_string() == "1/5"))
        );
        assert_eq!(e.datetime.to_rfc3339(), "2026-12-26T00:00:00+00:00");

        // ticket ccc: serafin paid 460, split 230/230 between serafin and
        // lukas — equal shares, and the zero-net people are excluded.
        let e = &expenses[1];
        assert_eq!(e.paid_by, members[0].unwrap());
        assert_eq!(e.money.split_mode, SplitMode::Equal);
        assert_eq!(e.money.splits.len(), 2);
        assert_eq!(e.money.splits[0].member_id, members[0].unwrap());
        assert_eq!(e.money.splits[1].member_id, members[3].unwrap());
        assert!(
            e.money
                .splits
                .iter()
                .all(|s| matches!(&s.kind, SplitKind::Ratio(r) if r.to_string() == "1/2"))
        );

        // max: thomas paid 210; shares 45/45/45/45/30 — custom fixed split
        // summing exactly to the cost.
        let e = &expenses[4];
        assert_eq!(e.paid_by, members[2].unwrap());
        assert_eq!(e.money.split_mode, SplitMode::Custom);
        let sum: BigDecimal = e
            .money
            .splits
            .iter()
            .map(|s| match &s.kind {
                SplitKind::Fixed(a) => a.clone(),
                _ => panic!("expected fixed"),
            })
            .fold(BigDecimal::from(0), |a, b| a + b);
        assert_eq!(sum.normalized(), e.money.amount);
        assert_eq!(e.money.splits.len(), 5);

        // 🎟️ 220.00: thomas paid, nicholas owes the whole amount — the payer
        // is outside the split (allowed by the domain model).
        let e = &expenses[7];
        assert_eq!(e.paid_by, members[2].unwrap());
        assert_eq!(e.money.splits.len(), 1);
        assert_eq!(e.money.splits[0].member_id, members[1].unwrap());
        assert_eq!(e.money.split_mode, SplitMode::Equal);
        assert!(matches!(&e.money.splits[0].kind, SplitKind::Ratio(r) if r.to_string() == "1/1"));

        // 💸 40.00: serafin paid, colin owes the whole amount — a single
        // participant with the full cost as their share.
        let e = &expenses[9];
        assert_eq!(e.paid_by, members[0].unwrap());
        assert_eq!(e.money.splits.len(), 1);
        assert_eq!(e.money.splits[0].member_id, members[4].unwrap());
        assert_eq!(e.money.split_mode, SplitMode::Equal);
    }

    #[test]
    fn rejects_rows_whose_nets_do_not_add_up_to_the_cost() {
        // Nets sum to zero, but not against the cost: the payer's share would
        // go negative and the splits would no longer sum to the cost.
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Cy\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,15.00,-10.00,-5.00\n";
        let export = parse(csv).unwrap();
        let members = member_ids(&export);
        let err = export
            .expenses(Uuid::new_v4(), &members)
            .expect_err("inconsistent row");
        assert!(err.contains("doesn't add up to the cost"), "{err}");
        assert!(err.contains("Ana"), "{err}");
    }

    #[test]
    fn rejects_too_large_costs() {
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,Dinner,Allgemein,1000000000001.00,EUR,500000000000.50,-500000000000.50\n";
        let err = parse(csv).expect_err("too large");
        assert!(err.contains("Row 2") && err.contains("too large"), "{err}");
    }

    #[test]
    fn skips_zero_cost_rows_like_the_total_row() {
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,payment,Allgemein,0.00,EUR,5.00,-5.00\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,5.00,-5.00\n";
        let export = parse(csv).expect("parses");
        assert_eq!(export.rows.len(), 1);
        assert_eq!(export.rows[0].description, "Dinner");
    }

    #[test]
    fn rejects_surprising_amount_grammar() {
        for bad in ["1e2", "1_000", "+5", ".5", "5.", "0x10", "NaN"] {
            let csv = format!(
                "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n2026-01-02,D,Allgemein,{bad},EUR,5.00,-5.00\n"
            );
            let err = parse(&csv).expect_err("grammar should be rejected");
            assert!(err.contains("not a valid number"), "{bad}: {err}");
        }
        // Plain decimals, including negative nets, stay accepted.
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,D,Allgemein,10.00,EUR,-5.00,5.00\n";
        parse(csv).expect("plain decimals parse");
    }

    #[test]
    fn rejects_an_unterminated_quote() {
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo\n\
                   2026-01-02,\"unterminated,Allgemein,10.00,EUR,5.00,-5.00\n";
        let err = parse(csv).expect_err("unterminated quote");
        assert!(err.contains("unterminated"), "{err}");
    }

    #[test]
    fn expenses_rejects_a_mismatched_member_slice() {
        let export = sample_export();
        let err = export
            .expenses(Uuid::new_v4(), &[Some(Uuid::new_v4())])
            .expect_err("too few members");
        assert!(
            err.contains("5 people, but 1 members were provided"),
            "{err}"
        );
    }

    #[test]
    fn suggests_mappings_by_name_similarity() {
        let members = vec![
            "Colin".to_string(),
            "Lukas".to_string(),
            "Nicholas".to_string(),
        ];
        // Exact, first-token and containment matches; "N. Wright" only matches
        // by containment with "Nicholas" — wait, it does not contain it, so it
        // stays unassigned.
        let people = vec![
            "serafin".to_string(),       // no match at all
            "Colin Berner".to_string(),  // first token -> Colin
            "lukas.beyeler".to_string(), // containment? no — "lukas.beyeler" vs "lukas": member is contained in person
            "N. Wright".to_string(),     // no match
        ];
        let mapping = suggest_mapping(&people, &members);
        assert_eq!(mapping[0], None);
        assert_eq!(mapping[1], Some(0)); // Colin Berner -> Colin
        assert_eq!(mapping[2], Some(1)); // lukas.beyeler contains "lukas"
        assert_eq!(mapping[3], None);
    }

    #[test]
    fn suggest_mapping_uses_each_member_at_most_once() {
        let members = vec!["Ana".to_string(), "Bo".to_string()];
        let people = vec!["Ana".to_string(), "Ana".to_string(), "Bo".to_string()];
        let mapping = suggest_mapping(&people, &members);
        assert_eq!(mapping, vec![Some(0), None, Some(1)]);
    }

    #[test]
    fn suggest_mapping_prefers_exact_over_first_token() {
        let members = vec!["Bo B".to_string(), "Bo".to_string()];
        let people = vec!["bo".to_string()];
        // "bo" exactly matches member "Bo" (index 1), not "Bo B".
        assert_eq!(suggest_mapping(&people, &members), vec![Some(1)]);
    }

    #[test]
    fn involved_marks_only_columns_with_nonzero_nets() {
        // Zoe never appears in any expense (all nets zero).
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Zoe\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,5.00,-5.00,0.00\n\
                   2026-01-03,Taxi,Allgemein,8.00,EUR,-4.00,4.00,0.00\n";
        let export = parse(csv).unwrap();
        assert_eq!(export.involved(), vec![true, true, false]);

        // Uninvolved columns need no member mapping: they never are payer or
        // participant, so None is fine and the expenses build normally.
        let members: Vec<Option<Uuid>> = vec![Some(Uuid::new_v4()), Some(Uuid::new_v4()), None];
        let expenses = export.expenses(Uuid::new_v4(), &members).expect("builds");
        assert_eq!(expenses.len(), 2);
        for e in &expenses {
            assert!(
                e.money
                    .splits
                    .iter()
                    .all(|s| s.member_id != members[2].unwrap_or_default())
            );
        }
        // An involved column without a mapping is an error.
        let bad: Vec<Option<Uuid>> = vec![None, Some(Uuid::new_v4()), None];
        let err = export
            .expenses(Uuid::new_v4(), &bad)
            .expect_err("Ana unmapped");
        assert!(err.contains("Ana is not matched"), "{err}");
    }

    #[test]
    fn rejects_multi_payer_rows() {
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Cy\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,3.00,2.00,-5.00\n";
        let export = parse(csv).unwrap();
        let members = member_ids(&export);
        let err = export
            .expenses(Uuid::new_v4(), &members)
            .expect_err("multi-payer");
        assert!(err.contains("several people paid (Ana, Bo)"), "{err}");
    }

    #[test]
    fn absorbs_rounding_residuals_into_the_payer_share() {
        // Nets sum to 0.01 instead of 0 (Splitwise rounding): the payer's
        // share absorbs the residual so fixed shares still sum to the cost.
        let csv = "Datum,Beschreibung,Kategorie,Kosten,Währung,Ana,Bo,Cy\n\
                   2026-01-02,Dinner,Allgemein,10.00,EUR,6.67,-3.33,-3.35\n";
        let export = parse(csv).unwrap();
        let members = member_ids(&export);
        let expenses = export.expenses(Uuid::new_v4(), &members).unwrap();
        let e = &expenses[0];
        assert_eq!(e.paid_by, members[0].unwrap());
        let sum: BigDecimal = e
            .money
            .splits
            .iter()
            .map(|s| match &s.kind {
                SplitKind::Fixed(a) => a.clone(),
                SplitKind::Ratio(_) => BigDecimal::from(0),
            })
            .fold(BigDecimal::from(0), |a, b| a + b);
        if e.money.split_mode == SplitMode::Custom {
            assert_eq!(sum.normalized(), e.money.amount);
        }
    }

    #[test]
    fn imported_expenses_pass_the_wire_round_trip() {
        let export = sample_export();
        let members = member_ids(&export);
        let group_id = Uuid::new_v4();
        let expenses = export.expenses(group_id, &members).unwrap();
        for expense in &expenses {
            let payload = crate::wire::payload_to_wire(&DomainEvent::ExpenseCreated {
                expense: expense.clone(),
            });
            let parsed = crate::wire::payload_from_wire("expense.created", &payload)
                .expect("canonical emission parses");
            let DomainEvent::ExpenseCreated { expense: back } = parsed else {
                panic!("expected expense.created")
            };
            assert_eq!(back, *expense);
        }
    }
}
