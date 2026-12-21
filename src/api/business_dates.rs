// The `businessDateFrom` and `businessDateTo` filters of a list: both days are included. The
// shifts and the stock ledger read them the same way.

use axum::response::Response;
use sea_orm::{
    ColumnTrait, DbErr, ExprTrait, QueryFilter,
    sea_query::{Alias, Expr, SimpleExpr},
};

use super::error::{database_error, invalid_query, sqlstate};

/// The most days one list or report call covers between `businessDateFrom` and `businessDateTo`,
/// both included.
pub(super) const MAX_RANGE_DAYS: i64 = 93;

// A date with no zone, in the one shape the contract writes. PostgreSQL's cast also takes words such
// as `today` and other forms of a date, and a date that does not exist fails there.
fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// A date parameter that is written `YYYY-MM-DD`. Whether the day exists is for the database.
pub(super) fn check_date(text: &str, field: &str) -> Result<(), Response> {
    if is_date(text) {
        Ok(())
    } else {
        Err(invalid_query(format!(
            "`{field}` is a date written `YYYY-MM-DD`, such as `2026-12-20`."
        )))
    }
}

/// A `from` after the `to`. Two dates in the contract shape compare as text.
pub(super) fn check_order(from: &str, to: &str) -> Result<(), Response> {
    if is_date(from) && is_date(to) && from > to {
        return Err(invalid_query(
            "`businessDateFrom` is after `businessDateTo`.".to_owned(),
        ));
    }
    Ok(())
}

fn date_bound(text: &str, field: &str) -> Result<SimpleExpr, Response> {
    check_date(text, field)?;
    Ok(Expr::value(text.to_owned()).cast_as(Alias::new("date")))
}

/// `select` limited to the days from `from` to `to` of `column`, each bound being optional. A bound
/// that is not written `YYYY-MM-DD`, or a `from` after the `to`, answers `E-100008`. A day that
/// does not exist passes here and fails in the database, which `date_error` answers.
pub(super) fn filter_range<S: QueryFilter>(
    select: S,
    column: impl ColumnTrait,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<S, Response> {
    if let (Some(from), Some(to)) = (from, to) {
        check_order(from, to)?;
    }
    let mut select = select;
    if let Some(from) = from {
        select = select.filter(Expr::col(column).gte(date_bound(from, "businessDateFrom")?));
    }
    if let Some(to) = to {
        select = select.filter(Expr::col(column).lte(date_bound(to, "businessDateTo")?));
    }
    Ok(select)
}

/// The answer to an error of a query that `filter_range` limited. A date of the right shape that
/// no day has, such as the 30th of February, is an error of the class 22, data exception.
pub(super) fn date_error(error: DbErr) -> Response {
    if sqlstate(&error).is_some_and(|code| code.starts_with("22")) {
        invalid_query(
            "`businessDateFrom` and `businessDateTo` are days that exist, such as `2026-12-20`."
                .to_owned(),
        )
    } else {
        database_error(error).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_date_in_the_contract_shape_is_a_date() {
        for text in ["2026-12-20", "0001-01-01", "2026-02-30"] {
            assert!(is_date(text), "{text}");
        }
        for text in [
            "",
            "today",
            "2026-1-20",
            "2026/12/20",
            "20261220",
            "2026-12-20T00:00:00Z",
            "2026-12-2",
            "２026-12-20",
            "+2026-12-20",
        ] {
            assert!(!is_date(text), "{text}");
        }
    }
}
