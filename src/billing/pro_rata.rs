// The amount of a pro rata line (`docs/contract/billing.md`, "Settled by the session on 21 December
// 2026 (LUM-75)"). PostgreSQL works out the days, because they are local dates in the zone of the
// outlet.

/// The price of `days` of a paid period of `period_days` days, half up in whole rupiah. `price` is
/// the price of the whole period.
pub(super) fn amount(price: i64, days: i64, period_days: i64) -> i64 {
    // A price is at most 1e9 (`PRICE_MAX`) and a period has at most 366 days, so the product stays
    // far below the limit of an i64. A line has at least one day, so `period_days` is positive.
    (2 * price * days + period_days) / (2 * period_days)
}

#[cfg(test)]
mod tests {
    use super::amount;

    #[test]
    fn a_whole_period_costs_exactly_the_price() {
        assert_eq!(amount(10_000, 31, 31), 10_000);
        assert_eq!(amount(7, 28, 28), 7);
    }

    #[test]
    fn half_a_rupiah_rounds_up_and_less_rounds_down() {
        assert_eq!(amount(1, 1, 2), 1);
        assert_eq!(amount(3, 1, 2), 2);
        assert_eq!(amount(1, 1, 3), 0);
        assert_eq!(amount(1, 2, 3), 1);
    }

    #[test]
    fn the_days_of_a_month_round_to_whole_rupiah() {
        assert_eq!(amount(10_000, 12, 31), 3_871);
        assert_eq!(amount(10_000, 2, 31), 645);
        assert_eq!(amount(10_000, 4, 31), 1_290);
    }

    #[test]
    fn the_largest_price_and_the_longest_year_do_not_overflow() {
        assert_eq!(amount(1_000_000_000, 366, 366), 1_000_000_000);
        assert_eq!(amount(1_000_000_000, 365, 366), 997_267_760);
    }
}
