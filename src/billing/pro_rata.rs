// The days and the amount of a pro rata line (`docs/contract/billing.md`, "Settled by the session on
// 21 December 2026 (LUM-75)"). The dates are local dates in the time zone of the outlet, which
// PostgreSQL works out, so this module does no zone arithmetic.

use sea_orm::prelude::TimeDate;

/// What an outlet owes for the part of a paid period it was open in.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Days {
    pub(super) days: i64,
    pub(super) period_days: i64,
    pub(super) amount: i64,
}

/// The days from the day the outlet was added to the day it was archived, both inside the period
/// that runs from `starts_on` to `ends_on`, and the price for them, or `None` when no whole day is
/// left. The creation day counts. The archive day and `ends_on` do not, so the period is end
/// exclusive and a day is never billed in two periods. `price` is the price of the whole period.
pub(super) fn pro_rata(
    created_on: TimeDate,
    archived_on: Option<TimeDate>,
    starts_on: TimeDate,
    ends_on: TimeDate,
    price: i64,
) -> Option<Days> {
    let from = created_on.max(starts_on);
    let to = archived_on.map_or(ends_on, |archived| archived.min(ends_on));
    let days = (to - from).whole_days();
    let period_days = (ends_on - starts_on).whole_days();
    if days <= 0 || period_days <= 0 {
        return None;
    }
    // Half up in whole integers. A price is at most 1e9 and a period has at most 366 days, so the
    // product stays far below the limit of an i64.
    let amount = (2 * price * days + period_days) / (2 * period_days);
    Some(Days {
        days,
        period_days,
        amount,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Day 1 of 2027 is the first day of a period.
    fn day(number: i64) -> TimeDate {
        let first = TimeDate::from_ordinal_date(2027, 1).unwrap();
        let julian = i64::from(first.to_julian_day()) + number - 1;
        TimeDate::from_julian_day(i32::try_from(julian).unwrap()).unwrap()
    }

    fn amount(created: i64, archived: Option<i64>, length: i64, price: i64) -> Option<i64> {
        pro_rata(
            day(created),
            archived.map(day),
            day(1),
            day(1 + length),
            price,
        )
        .map(|days| days.amount)
    }

    #[test]
    fn a_whole_period_costs_exactly_the_price() {
        let days = pro_rata(day(1), None, day(1), day(32), 10_000).unwrap();
        assert_eq!(
            days,
            Days {
                days: 31,
                period_days: 31,
                amount: 10_000
            }
        );
    }

    #[test]
    fn half_a_rupiah_rounds_up_and_less_rounds_down() {
        assert_eq!(amount(2, None, 2, 1), Some(1));
        assert_eq!(amount(2, None, 2, 3), Some(2));
        assert_eq!(amount(3, None, 3, 1), Some(0));
        assert_eq!(amount(2, None, 3, 1), Some(1));
    }

    #[test]
    fn an_outlet_added_in_the_middle_pays_the_days_from_its_creation_day() {
        let days = pro_rata(day(20), None, day(1), day(32), 10_000).unwrap();
        assert_eq!((days.days, days.period_days, days.amount), (12, 31, 3_871));
        let last_days = pro_rata(day(30), None, day(1), day(32), 10_000).unwrap();
        assert_eq!((last_days.days, last_days.amount), (2, 645));
    }

    #[test]
    fn an_outlet_added_before_the_period_counts_from_its_start() {
        let days = pro_rata(day(-40), None, day(1), day(32), 10_000).unwrap();
        assert_eq!((days.days, days.amount), (31, 10_000));
    }

    #[test]
    fn the_archive_day_does_not_count() {
        let days = pro_rata(day(20), Some(day(24)), day(1), day(32), 10_000).unwrap();
        assert_eq!((days.days, days.amount), (4, 1_290));
    }

    #[test]
    fn an_outlet_archived_on_its_creation_day_owes_nothing() {
        assert_eq!(
            pro_rata(day(20), Some(day(20)), day(1), day(32), 10_000),
            None
        );
    }

    #[test]
    fn an_archive_after_the_period_is_capped_at_its_end() {
        let days = pro_rata(day(20), Some(day(90)), day(1), day(32), 10_000).unwrap();
        assert_eq!(days.days, 12);
    }

    #[test]
    fn an_outlet_added_on_the_end_date_or_later_owes_nothing() {
        assert_eq!(pro_rata(day(32), None, day(1), day(32), 10_000), None);
        assert_eq!(pro_rata(day(40), None, day(1), day(32), 10_000), None);
    }

    #[test]
    fn the_largest_price_and_the_longest_year_do_not_overflow() {
        let days = pro_rata(day(1), None, day(1), day(367), 1_000_000_000).unwrap();
        assert_eq!((days.days, days.amount), (366, 1_000_000_000));
        let part = pro_rata(day(2), None, day(1), day(367), 1_000_000_000).unwrap();
        assert_eq!(part.days, 365);
    }
}
