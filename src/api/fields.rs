use axum::response::Response;
use sea_orm::prelude::Uuid;

use super::error::{invalid_field, invalid_query};
use crate::display_name;

/// A name field of a body: 1 to `max` characters, with no blank at either end and no control
/// character, which is what the `display_name` domain accepts.
pub(super) fn display_text(
    raw: String,
    field: &'static str,
    max: usize,
) -> Result<String, Response> {
    if display_name::is_valid(&raw, 1..=max) {
        Ok(raw)
    } else {
        Err(invalid_field(
            field,
            format!(
                "`{field}` is 1 to {max} characters, with no blank at either end and no control character."
            ),
        ))
    }
}

/// An id field of a body, which is a UUID in its 36-character form.
pub(super) fn body_uuid(raw: &str, field: &'static str) -> Result<Uuid, Response> {
    uuid(raw).ok_or_else(|| invalid_field(field, format!("`{field}` is not a UUID.")))
}

/// An id in the path.
pub(super) fn path_uuid(raw: &str, name: &str) -> Result<Uuid, Response> {
    uuid(raw).ok_or_else(|| invalid_query(format!("`{name}` is not a UUID.")))
}

// parse_str also takes the simple, braced and URN forms, which no client sends.
pub(super) fn uuid(raw: &str) -> Option<Uuid> {
    if raw.len() == 36 {
        Uuid::parse_str(raw).ok()
    } else {
        None
    }
}
