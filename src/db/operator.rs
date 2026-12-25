// What Lumio staff do with the data of a tenant, outside the transactions of that tenant. Each
// action is a SECURITY DEFINER function that lumio_operator may execute. Of the tables the role
// reaches only the platform_* ones (`src/platform.rs`), so a leaked operator password opens those
// and the functions, and no table of a tenant.

use std::ops::RangeInclusive;

use sea_orm::prelude::Uuid;
use sqlx::{Connection, PgConnection, Row};
use thiserror::Error;

use super::{DatabaseUrl, refuse_rls_bypass};
use crate::display_name;

pub(super) const OPERATOR_ROLE: &str = "lumio_operator";

// How `pg_stat_activity` names the command, so an operator finds it.
pub(crate) const APPLICATION_NAME: &str = "lumio-admin";

const NUMBER_LEN: RangeInclusive<usize> = 1..=32;
const STAFF_LEN: RangeInclusive<usize> = 1..=100;
pub(crate) const REFERENCE_LEN: RangeInclusive<usize> = 1..=64;

/// The input of `lumio-admin mark-invoice-paid`, checked without a connection. A failure names the
/// field and never repeats the value.
#[derive(Debug, PartialEq)]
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
    #[error("the transfer date must be written YYYY-MM-DD")]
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
        if !display_name::is_valid(number, NUMBER_LEN) {
            return Err(InvalidInput::Number);
        }
        if !is_date_shape(paid_on) {
            return Err(InvalidInput::PaidOn);
        }
        if !display_name::is_valid(staff, STAFF_LEN) {
            return Err(InvalidInput::Staff);
        }
        if reference.is_some_and(|reference| !display_name::is_valid(reference, REFERENCE_LEN)) {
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

// The one shape `YYYY-MM-DD`: PostgreSQL's cast also takes words such as `today` and other forms
// of a date. Whether the day exists is for the database, which refuses `2026-02-30` with a class
// 22 error (`MarkPaidError::PaidOnNotADay`), as the API's date filters do.
fn is_date_shape(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// What a payment gave the tenant: the period it now has paid, as the API writes a time (UTC, with
/// milliseconds).
#[derive(Debug)]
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
    #[error("the total of the invoice has changed")]
    TotalChanged,
    #[error("the transfer date is after today in WIB")]
    PaidOnInFuture,
    #[error("the transfer date is before the invoice was issued")]
    PaidOnBeforeIssue,
    #[error("the transfer date is not a day that exists")]
    PaidOnNotADay,
    #[error("the transfer date gives a period that has already ended")]
    PeriodOver,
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
    // The payment waits for the lock of the subscription while the hourly job holds it, which is
    // a moment. 5 s is far above that and still fails fast for an operator at a terminal.
    let options = url
        .0
        .clone()
        .application_name(APPLICATION_NAME)
        .options([("statement_timeout", "5s")]);
    let mut connection = PgConnection::connect_with(&options).await?;
    let marked = call(&mut connection, request).await?;
    // Not closed: the payment is committed by now, and a failure to close must not turn it into
    // an error that makes the operator run it again.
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
    .await
    .map_err(|error| {
        let class_22 = error
            .as_database_error()
            .and_then(|error| error.code())
            .is_some_and(|code| code.starts_with("22"));
        if class_22 {
            MarkPaidError::PaidOnNotADay
        } else {
            error.into()
        }
    })?;
    let outcome: String = row.try_get("outcome")?;
    check_outcome(&outcome)?;
    Ok(MarkedPaid {
        tenant_id: row.try_get("tenant")?,
        period_start: row.try_get("period_from")?,
        period_end: row.try_get("period_to")?,
    })
}

/// What the outcome of `operator_mark_invoice_paid` means, for the command and for the console.
pub(crate) fn check_outcome(outcome: &str) -> Result<(), MarkPaidError> {
    match outcome {
        "paid" => Ok(()),
        "not_found" => Err(MarkPaidError::NotFound),
        "not_open" => Err(MarkPaidError::NotOpen),
        "total_changed" => Err(MarkPaidError::TotalChanged),
        "paid_on_in_future" => Err(MarkPaidError::PaidOnInFuture),
        "paid_on_before_issue" => Err(MarkPaidError::PaidOnBeforeIssue),
        "period_over" => Err(MarkPaidError::PeriodOver),
        other => Err(sqlx::Error::Configuration(
            format!("operator_mark_invoice_paid answered the unknown outcome {other}").into(),
        )
        .into()),
    }
}
