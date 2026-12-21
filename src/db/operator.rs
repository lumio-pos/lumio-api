// The commands of Lumio staff, which run outside the API and its tenant transactions. Each one is a
// SECURITY DEFINER function that lumio_operator may execute and nothing else, so a leaked operator
// password reaches those functions and no table.

use std::ops::RangeInclusive;

use sea_orm::prelude::Uuid;
use sqlx::{Connection, PgConnection, Row};
use thiserror::Error;

use super::{DatabaseUrl, refuse_rls_bypass};
use crate::display_name;

const OPERATOR_ROLE: &str = "lumio_operator";

// How `pg_stat_activity` names the command, so an operator finds it.
const APPLICATION_NAME: &str = "lumio-admin";

const NUMBER_LEN: RangeInclusive<usize> = 1..=32;
const STAFF_LEN: RangeInclusive<usize> = 1..=100;
const REFERENCE_LEN: RangeInclusive<usize> = 1..=64;

/// The input of `lumio-admin mark-invoice-paid`, checked without a connection. A failure names the
/// field and never repeats the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkInvoicePaid {
    number: String,
    paid_on: String,
    staff: String,
    reference: Option<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidInput {
    #[error("the invoice number must be 1 to 32 printable characters")]
    Number,
    #[error("the transfer date must be a real date written YYYY-MM-DD")]
    PaidOn,
    #[error("the staff name must be 1 to 100 printable characters")]
    Staff,
    #[error("the reference must be 1 to 64 printable characters")]
    Reference,
}

impl MarkInvoicePaid {
    /// `number` is the invoice number, `paid_on` the date the transfer was received as a WIB date,
    /// `staff` the person who runs the command and `reference` the bank's reference, if any. The
    /// text fields follow the `display_name` rules: no blank at either end and no control character.
    pub fn new(
        number: &str,
        paid_on: &str,
        staff: &str,
        reference: Option<&str>,
    ) -> Result<Self, InvalidInput> {
        let printable = |text: &str, len: RangeInclusive<usize>| display_name::is_valid(text, len);
        if !printable(number, NUMBER_LEN) {
            return Err(InvalidInput::Number);
        }
        if !is_calendar_date(paid_on) {
            return Err(InvalidInput::PaidOn);
        }
        if !printable(staff, STAFF_LEN) {
            return Err(InvalidInput::Staff);
        }
        if reference.is_some_and(|reference| !printable(reference, REFERENCE_LEN)) {
            return Err(InvalidInput::Reference);
        }
        Ok(Self {
            number: number.to_owned(),
            paid_on: paid_on.to_owned(),
            staff: staff.to_owned(),
            reference: reference.map(str::to_owned),
        })
    }
}

// Exactly `YYYY-MM-DD` with a day that exists, leap years included. PostgreSQL would take other
// spellings of a date, such as `2026-2-3`, and the operator should write the one form.
fn is_calendar_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(position, byte)| {
            if position == 4 || position == 7 {
                *byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        });
    if !shaped {
        return false;
    }
    // Ten ASCII bytes, so the slices below sit on character boundaries.
    let (Ok(year), Ok(month), Ok(day)) = (
        text[0..4].parse::<u32>(),
        text[5..7].parse::<u32>(),
        text[8..10].parse::<u32>(),
    ) else {
        return false;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    year >= 1 && (1..=days).contains(&day)
}

/// What a payment gave the tenant: the period it now has paid, as the API writes a time (UTC, with
/// milliseconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkedPaid {
    pub tenant_id: Uuid,
    pub period_start: String,
    pub period_end: String,
}

#[derive(Debug, Error)]
pub enum MarkPaidError {
    #[error("invoice not found")]
    NotFound,
    #[error("invoice is already paid")]
    NotOpen,
    #[error("the transfer date is after today in WIB")]
    PaidOnInFuture,
    #[error("the transfer date is before the invoice was issued")]
    PaidOnBeforeIssue,
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// Marks the open invoice with the number paid and starts the paid period, in one transaction.
/// `url` is the URL of `lumio_operator`: a URL for a role that can bypass row-level security is
/// refused before anything is called.
pub async fn mark_invoice_paid(
    url: &DatabaseUrl,
    request: &MarkInvoicePaid,
) -> Result<MarkedPaid, MarkPaidError> {
    let options = url
        .0
        .clone()
        .application_name(APPLICATION_NAME)
        .options([("statement_timeout", "5s")]);
    let mut connection = PgConnection::connect_with(&options).await?;
    let marked = call(&mut connection, request).await?;
    connection.close().await?;
    Ok(marked)
}

async fn call(
    connection: &mut PgConnection,
    request: &MarkInvoicePaid,
) -> Result<MarkedPaid, MarkPaidError> {
    refuse_rls_bypass(connection, OPERATOR_ROLE).await?;
    let row = sqlx::query(
        "select outcome, tenant, period_from, period_to
         from operator_mark_invoice_paid($1, $2::date, $3, $4)",
    )
    .bind(&request.number)
    .bind(&request.paid_on)
    .bind(&request.reference)
    .bind(&request.staff)
    .fetch_one(connection)
    .await?;
    let outcome: String = row.try_get("outcome")?;
    match outcome.as_str() {
        "paid" => Ok(MarkedPaid {
            tenant_id: row.try_get("tenant")?,
            period_start: row.try_get("period_from")?,
            period_end: row.try_get("period_to")?,
        }),
        "not_found" => Err(MarkPaidError::NotFound),
        "not_open" => Err(MarkPaidError::NotOpen),
        "paid_on_in_future" => Err(MarkPaidError::PaidOnInFuture),
        "paid_on_before_issue" => Err(MarkPaidError::PaidOnBeforeIssue),
        other => Err(sqlx::Error::Configuration(
            format!("operator_mark_invoice_paid answered the unknown outcome {other}").into(),
        )
        .into()),
    }
}
