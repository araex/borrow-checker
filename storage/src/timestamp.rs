//! UTC timestamp profile validation for canonical event envelopes.
//!
//! The only accepted form is exactly `YYYY-MM-DDTHH:MM:SSZ`. Leap seconds are
//! validated against a pinned table; storage deliberately does not consult a
//! host time-zone database.

use crate::StorageError;

/// The positive leap seconds pinned by storage protocol version 1. Storage
/// deliberately does not consult a host time-zone database.
const LEAP_SECONDS: [&str; 27] = [
    "1972-06-30T23:59:60Z",
    "1972-12-31T23:59:60Z",
    "1973-12-31T23:59:60Z",
    "1974-12-31T23:59:60Z",
    "1975-12-31T23:59:60Z",
    "1976-12-31T23:59:60Z",
    "1977-12-31T23:59:60Z",
    "1978-12-31T23:59:60Z",
    "1979-12-31T23:59:60Z",
    "1981-06-30T23:59:60Z",
    "1982-06-30T23:59:60Z",
    "1983-06-30T23:59:60Z",
    "1985-06-30T23:59:60Z",
    "1987-12-31T23:59:60Z",
    "1989-12-31T23:59:60Z",
    "1990-12-31T23:59:60Z",
    "1992-06-30T23:59:60Z",
    "1993-06-30T23:59:60Z",
    "1994-06-30T23:59:60Z",
    "1995-12-31T23:59:60Z",
    "1997-06-30T23:59:60Z",
    "1998-12-31T23:59:60Z",
    "2005-12-31T23:59:60Z",
    "2008-12-31T23:59:60Z",
    "2012-06-30T23:59:60Z",
    "2015-06-30T23:59:60Z",
    "2016-12-31T23:59:60Z",
];

/// Validates the exact `YYYY-MM-DDTHH:MM:SSZ` UTC profile.
pub fn validate(value: &str) -> Result<(), StorageError> {
    let bytes = value.as_bytes();
    if bytes.len() != 20
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[19] != b'Z'
    {
        return Err(invalid("timestamp must have the form YYYY-MM-DDTHH:MM:SSZ"));
    }
    for (index, byte) in bytes.iter().enumerate() {
        if !matches!(index, 4 | 7 | 10 | 13 | 16 | 19) && !byte.is_ascii_digit() {
            return Err(invalid("timestamp fields must contain ASCII digits"));
        }
    }

    let year = decimal(bytes, 0, 4)?;
    let month = decimal(bytes, 5, 2)?;
    let day = decimal(bytes, 8, 2)?;
    let hour = decimal(bytes, 11, 2)?;
    let minute = decimal(bytes, 14, 2)?;
    let second = decimal(bytes, 17, 2)?;

    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return Err(invalid(
            "timestamp is not a valid UTC calendar date and time",
        ));
    }
    if second == 60 && !LEAP_SECONDS.contains(&value) {
        return Err(invalid("leap second is not in the pinned protocol table"));
    }
    Ok(())
}

fn decimal(bytes: &[u8], start: usize, width: usize) -> Result<u32, StorageError> {
    let mut value = 0u32;
    for byte in &bytes[start..start + width] {
        if !byte.is_ascii_digit() {
            return Err(invalid("timestamp fields must contain ASCII digits"));
        }
        value = value * 10 + u32::from(byte - b'0');
    }
    Ok(value)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 400 == 0 || (year % 4 == 0 && year % 100 != 0) => 29,
        2 => 28,
        _ => 0,
    }
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::InvalidData(message.into())
}
