// The two business dates of a report call, and the rules of the range between them.

use axum::response::Response;

use crate::api::{
    business_dates::{MAX_RANGE_DAYS, check_date},
    error::{ApiError, invalid_query},
};

/// A range the server accepts. The two dates are the texts of the request, which the database
/// reads as dates because `parse` checked that each day exists.
pub(super) struct DateRange {
    pub(super) from: String,
    pub(super) to: String,
}

impl DateRange {
    /// Both dates must be written `YYYY-MM-DD` and exist, which is `E-100008` otherwise. Then a
    /// first date after the last is `E-600001`, and a range of more than `MAX_RANGE_DAYS` is
    /// `E-600002`.
    pub(super) fn parse(from: String, to: String) -> Result<Self, Response> {
        check_date(&from, "businessDateFrom")?;
        check_date(&to, "businessDateTo")?;
        let first = day_number(&from).ok_or_else(|| not_a_day("businessDateFrom"))?;
        let last = day_number(&to).ok_or_else(|| not_a_day("businessDateTo"))?;
        if first > last {
            return Err(ApiError::ReportRangeReversed.into());
        }
        if last - first + 1 > MAX_RANGE_DAYS {
            return Err(ApiError::ReportRangeTooLong.into());
        }
        Ok(Self { from, to })
    }
}

fn not_a_day(field: &str) -> Response {
    invalid_query(format!(
        "`{field}` is a day that exists, such as `2026-12-20`."
    ))
}

// The number of days from 0000-03-01 to a date written `YYYY-MM-DD`, or none when no such day
// exists. Dates are compared and counted in the code, so a range that is refused costs no round
// trip. PostgreSQL has no year 0, so year 0 is no day either. It is written out because `time`,
// which has this, is not a direct dependency of the crate.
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

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::*;

    fn parse(from: &str, to: &str) -> Result<DateRange, StatusCode> {
        DateRange::parse(from.to_owned(), to.to_owned()).map_err(|response| response.status())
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

    #[test]
    fn a_range_of_93_days_is_the_longest() {
        assert!(parse("2026-12-20", "2026-12-20").is_ok());
        // 1 October to 31 December is 92 days, and 1 October to 1 January is 93.
        assert!(parse("2026-10-01", "2027-01-01").is_ok());
        assert_eq!(
            parse("2026-10-01", "2027-01-02").err(),
            Some(StatusCode::BAD_REQUEST)
        );
    }
}
