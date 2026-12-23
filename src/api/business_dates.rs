// The `businessDateFrom` and `businessDateTo` filters of a list: both days are included. The
// shifts and the stock ledger read them the same way.

use axum::response::Response;
use sea_orm::{
    ColumnTrait, ExprTrait, QueryFilter,
    prelude::TimeDate,
    sea_query::{Alias, Expr, SimpleExpr},
};

use super::error::{ApiError, invalid_field, invalid_query};

/// The most days one list or report call covers between `businessDateFrom` and `businessDateTo`,
/// both included.
pub(super) const MAX_RANGE_DAYS: i64 = 93;

// A date with no zone, in the one shape the contract writes. PostgreSQL's cast also takes words such
// as `today` and other forms of a date.
fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

// The day number of a date that is written `YYYY-MM-DD` and is a day that exists, or what is wrong
// with it. The check is in the code, not the database, so each bound names itself.
fn parse_date(text: &str, field: &str) -> Result<i64, String> {
    if !is_date(text) {
        return Err(format!(
            "`{field}` is a date written `YYYY-MM-DD`, such as `2026-12-20`."
        ));
    }
    day_number(text).ok_or_else(|| format!("`{field}` is a day that exists, such as `2026-12-20`."))
}

/// A date parameter that is written `YYYY-MM-DD` and is a day that exists. Returns the day number
/// of `day_number`.
pub(super) fn check_date(text: &str, field: &'static str) -> Result<i64, Response> {
    parse_date(text, field).map_err(|message| invalid_query(field, message))
}

// The Julian day of 0000-03-01, where `day_number` starts.
const DAY_ZERO_JULIAN: i64 = 1_721_120;

/// `check_date` for a date in a body, which returns the date itself.
pub(super) fn body_date(text: &str, field: &'static str) -> Result<TimeDate, Response> {
    let days = parse_date(text, field).map_err(|message| invalid_field(field, message))?;
    i32::try_from(days + DAY_ZERO_JULIAN)
        .ok()
        .and_then(|julian| TimeDate::from_julian_day(julian).ok())
        .ok_or_else(|| {
            tracing::error!(text, "a date that exists has no Julian day");
            ApiError::Internal.into()
        })
}

/// A `from` after the `to`. Two dates in the contract shape compare as text.
pub(super) fn check_order(from: &str, to: &str) -> Result<(), Response> {
    if is_date(from) && is_date(to) && from > to {
        return Err(invalid_query(
            "businessDateFrom",
            "`businessDateFrom` is after `businessDateTo`.".to_owned(),
        ));
    }
    Ok(())
}

// The number of days from 0000-03-01 to a date written `YYYY-MM-DD`, or none when no such day
// exists. Dates are compared and counted in the code, so a range that is refused costs no round
// trip. PostgreSQL has no year 0, so year 0 is no day either. It is written out because `time`,
// which has this, is not a direct dependency of the crate. It matches PostgreSQL for every
// four-digit year, so it must grow with `is_date` if that ever takes more digits.
fn day_number(text: &str) -> Option<i64> {
    let year: i64 = text.get(0..4)?.parse().ok()?;
    let month: i64 = text.get(5..7)?.parse().ok()?;
    let day: i64 = text.get(8..10)?.parse().ok()?;
    if year == 0 || !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return None;
    }
    // The year starts in March, so the leap day is the last day of the year.
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    Some(
        shifted_year * 365 + shifted_year / 4 - shifted_year / 100
            + shifted_year / 400
            + day_of_year,
    )
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// The date of a query parameter as SQL.
pub(super) fn date_bound(text: &str, field: &'static str) -> Result<SimpleExpr, Response> {
    check_date(text, field)?;
    Ok(Expr::value(text.to_owned()).cast_as(Alias::new("date")))
}

/// `select` limited to the days from `from` to `to` of `column`, each bound being optional. A bound
/// that is not written `YYYY-MM-DD` or is a day that does not exist, or a `from` after the `to`,
/// answers `E-100008`. `instant` is the time that `column` was worked out from, the one the list is
/// ordered by.
pub(super) fn filter_range<S: QueryFilter, C: ColumnTrait>(
    select: S,
    column: C,
    instant: C,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<S, Response> {
    if let (Some(from), Some(to)) = (from, to) {
        check_order(from, to)?;
    }
    let mut select = select;
    // `business_date` is in no index that gives the order of a list, so a range far in the past
    // would walk the index of `instant` from today. The bound on `instant` stops that. The three
    // outlet zones are UTC+7 to UTC+9 and a cut-off is under a day, so a business date starts at 9
    // hours before its UTC midnight at the earliest and ends 7 hours before the UTC midnight 2 days
    // later at the latest.
    if let Some(from) = from {
        let from = date_bound(from, "businessDateFrom")?;
        let start = Expr::cust_with_expr("($1 - 1)::timestamp at time zone 'UTC'", from.clone());
        select = select
            .filter(Expr::col(column).gte(from))
            .filter(Expr::col(instant).gte(start));
    }
    if let Some(to) = to {
        let to = date_bound(to, "businessDateTo")?;
        let end = Expr::cust_with_expr("($1 + 2)::timestamp at time zone 'UTC'", to.clone());
        select = select
            .filter(Expr::col(column).lte(to))
            .filter(Expr::col(instant).lt(end));
    }
    Ok(select)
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

    #[test]
    fn consecutive_days_are_one_apart_across_months_years_and_leap_days() {
        for (earlier, later) in [
            ("2026-12-20", "2026-12-21"),
            ("2026-12-31", "2027-01-01"),
            ("2026-02-28", "2026-03-01"),
            ("2028-02-28", "2028-02-29"),
            ("2028-02-29", "2028-03-01"),
            ("2100-02-28", "2100-03-01"),
            ("2000-02-29", "2000-03-01"),
            ("0001-01-01", "0001-01-02"),
        ] {
            assert_eq!(
                day_number(later).unwrap() - day_number(earlier).unwrap(),
                1,
                "{earlier} {later}"
            );
        }
    }

    #[test]
    fn a_day_that_no_calendar_has_is_none() {
        for text in [
            "2026-02-29",
            "2026-02-30",
            "2026-04-31",
            "2026-13-01",
            "2026-00-10",
            "2026-12-00",
            "0000-01-01",
            "2100-02-29",
        ] {
            assert_eq!(day_number(text), None, "{text}");
        }
        assert!(day_number("2028-02-29").is_some());
        assert!(day_number("2000-02-29").is_some());
    }

    #[tokio::test]
    async fn a_date_that_does_not_exist_is_refused_and_names_its_field() {
        assert!(check_date("2026-12-20", "businessDateTo").is_ok());
        for text in ["2026-02-30", "0000-01-01"] {
            let response = check_date(text, "businessDateTo").unwrap_err();
            assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["errors"][0]["code"], "E-100008", "{text}");
            assert_eq!(body["errors"][0]["field"], "businessDateTo", "{text}");
        }
    }
}
