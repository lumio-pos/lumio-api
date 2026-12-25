// The two business dates of a report call, and the rules of the range between them.

use axum::response::Response;

use crate::api::{
    business_dates::{MAX_RANGE_DAYS, check_date},
    error::ApiError,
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
        let first = check_date(&from, "businessDateFrom")?;
        let last = check_date(&to, "businessDateTo")?;
        if first > last {
            return Err(ApiError::ReportRangeReversed.into());
        }
        if (last - first).whole_days() + 1 > MAX_RANGE_DAYS {
            return Err(ApiError::ReportRangeTooLong.into());
        }
        Ok(Self { from, to })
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
