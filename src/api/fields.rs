use std::{borrow::Cow, ops::RangeInclusive};

use axum::response::Response;
use sea_orm::prelude::Uuid;
use serde::de::{
    DeserializeOwned,
    value::{Error, StrDeserializer},
};

use super::error::{ApiError, internal, invalid_field, invalid_query};
use crate::display_name;

/// A name field of a body: 1 to `max` characters, with no blank at either end and no control
/// character, which is what the `display_name` domain accepts.
pub(super) fn display_text(
    raw: String,
    field: impl Into<Cow<'static, str>>,
    max: usize,
) -> Result<String, Response> {
    if display_name::is_valid(&raw, 1..=max) {
        Ok(raw)
    } else {
        let field = field.into();
        let message = format!(
            "`{field}` is 1 to {max} characters, with no blank at either end and no control character."
        );
        Err(invalid_field(field, message))
    }
}

/// The last part of a path in a message, so `lines.0.quantity` says `quantity`.
pub(super) fn field_name(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or(path)
}

/// An amount field of a body, in whole rupiah inside `range`.
pub(super) fn rupiah(
    amount: i64,
    range: RangeInclusive<i64>,
    field: impl Into<Cow<'static, str>>,
) -> Result<i64, Response> {
    if range.contains(&amount) {
        Ok(amount)
    } else {
        let field = field.into();
        let message = format!(
            "`{}` is from {} to {}.",
            field_name(&field),
            range.start(),
            range.end()
        );
        Err(invalid_field(field, message))
    }
}

/// A text field of a body that may be absent or null, which is no text. Any other text is
/// `display_text`.
pub(super) fn optional_text(
    raw: Option<String>,
    field: impl Into<Cow<'static, str>>,
    max: usize,
) -> Result<Option<String>, Response> {
    raw.map(|text| display_text(text, field, max)).transpose()
}

/// An id field of a body, which is a UUID in its 36-character form.
pub(super) fn body_uuid(raw: &str, field: impl Into<Cow<'static, str>>) -> Result<Uuid, Response> {
    uuid(raw).ok_or_else(|| {
        let field = field.into();
        let message = format!("`{field}` is not a UUID.");
        invalid_field(field, message)
    })
}

/// The answer to a time field of a body that `is_utc_instant` refuses, or that names a date that does
/// not exist, which only the database sees.
pub(super) fn not_an_instant(field: &'static str) -> Response {
    let message = format!(
        "`{field}` must be an RFC 3339 instant in UTC, such as `2026-12-21T09:30:00.000Z`."
    );
    invalid_field(field, message)
}

/// An id in the path.
pub(super) fn path_uuid(raw: &str, name: &'static str) -> Result<Uuid, Response> {
    uuid(raw).ok_or_else(|| invalid_query(name, format!("`{name}` is not a UUID.")))
}

/// An optional id in the query.
pub(super) fn uuid_param(raw: Option<&str>, name: &'static str) -> Result<Option<Uuid>, Response> {
    raw.map(|raw| path_uuid(raw, name)).transpose()
}

/// A text filter of a query that may be absent. PostgreSQL cannot hold a NUL in a text, so one in a
/// filter would fail the statement in the database, as a server fault.
pub(super) fn text_param<'a>(
    raw: Option<&'a str>,
    name: &'static str,
) -> Result<Option<&'a str>, Response> {
    match raw {
        Some(text) if text.contains('\0') => Err(invalid_query(
            name,
            format!("`{name}` has no NUL character."),
        )),
        other => Ok(other),
    }
}

/// The value of an enum of the API that a column stores by its name.
pub(super) fn stored_name<T: DeserializeOwned>(what: &str, name: &str) -> Result<T, ApiError> {
    T::deserialize(StrDeserializer::<Error>::new(name)).map_err(|_| internal(what, name))
}

// parse_str also takes the simple, braced and URN forms, which no client sends.
pub(super) fn uuid(raw: &str) -> Option<Uuid> {
    if raw.len() == 36 {
        Uuid::parse_str(raw).ok()
    } else {
        None
    }
}
