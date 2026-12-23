// What a refund pays back for a line of a sale, worked out from the quantity the client names
// (`docs/contract/sales-refunds.md`, "RefundLineCreate"). An amount that a till paid back already
// is kept as it is, and only compared with the rule.
//
// The amount of a line is a running total: after `k` of `Q` units are refunded the line has paid
// back `A(k)`, which is the line total times `k / Q` rounded half up, and a refund of `q` units pays
// `A(p + q) - A(p)`. The total only grows with `k` and `A(Q)` is the whole line, so however the
// quantity is split into refunds no amount is negative and all of them add up to the line total
// exactly. The tax follows the same way, from the running amount, so the tax of a refund line is
// never above its amount. Every sum runs in `i128`, which holds the product of two `i64` values.

use sea_orm::prelude::Uuid;

/// What a sale line holds that a refund needs.
pub(in crate::api) struct LineFacts {
    pub(super) id: Uuid,
    pub(super) position: i32,
    /// Units sold. A line of 0 or less has nothing to refund, so a caller never asks for its share.
    pub(super) quantity: i32,
    /// False when the item carried no tax at the time of sale.
    pub(super) is_taxed: bool,
    pub(super) net_amount: i64,
    pub(super) total_amount: i64,
}

/// What a refund pays back for one line, and the tax inside it.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Share {
    pub(super) amount: i64,
    pub(super) tax: i64,
}

/// `n * k / d` rounded half up, for `n >= 0`, `k >= 0` and `d > 0`. The one rounding rule of a
/// running total, for amounts, tax and stock.
pub(in crate::api) fn half_up(n: i128, k: i128, d: i128) -> i128 {
    (2 * n * k + d) / (2 * d)
}

/// What a line has paid back after `refunded` of its `quantity` units. A line that took a negative
/// amount counts as free, because a refund never takes money from the customer.
fn paid_back(total_amount: i64, quantity: i32, refunded: i32) -> i64 {
    let amount = half_up(
        i128::from(total_amount.max(0)),
        i128::from(refunded),
        i128::from(quantity),
    );
    // At most the line total, which is an `i64`.
    i64::try_from(amount).unwrap_or(i64::MAX)
}

// The tax that sits in the first `paid` rupiah of a line of `total` rupiah that holds `line_tax`.
fn tax_in(paid: i64, line_tax: i64, total: i64) -> i64 {
    if total <= 0 {
        return 0;
    }
    let tax = half_up(i128::from(paid), i128::from(line_tax), i128::from(total));
    // At most `line_tax`, which is an `i64`.
    i64::try_from(tax).unwrap_or(i64::MAX)
}

/// The share of a line that the next `quantity` units pay back, with `refunded` units refunded
/// before. `line_tax` is the tax inside the line total. The line sold 1 unit or more, and
/// `refunded + quantity` is at most that.
pub(super) fn share(line: &LineFacts, line_tax: i64, refunded: i32, quantity: i32) -> Share {
    let before = paid_back(line.total_amount, line.quantity, refunded);
    let after = paid_back(line.total_amount, line.quantity, refunded + quantity);
    let total = line.total_amount.max(0);
    Share {
        amount: after - before,
        tax: tax_in(after, line_tax, total) - tax_in(before, line_tax, total),
    }
}

/// Whether what a till paid back for `quantity` units is off the rule. A till that did not know of
/// another refund starts from 0 and not from the units refunded before, and that rounds up to a
/// rupiah apart.
pub(in crate::api) fn is_off_the_rule(
    paid: i64,
    total_amount: i64,
    sold: i32,
    quantity: i32,
) -> bool {
    let ruled = if sold > 0 {
        paid_back(total_amount, sold, quantity)
    } else {
        0
    };
    paid.abs_diff(ruled) > 1
}

/// The share of the cost of a line that the next `counted` units take back, with `refunded` units
/// refunded before. It rounds as the amount does, so the refunds of a line add up to its cost.
pub(super) fn cost_share(cost_e4: i64, sold: i32, refunded: i32, counted: i32) -> i64 {
    paid_back(cost_e4, sold, refunded + counted) - paid_back(cost_e4, sold, refunded)
}

/// The tax inside the total of each line, in the order of `lines`.
///
/// A bill that added the tax on top holds it in the line: total less net. A bill whose prices held
/// the tax has it only on the sale, so `sale_tax` is split over the taxed lines in proportion to
/// their net amount by the largest remainder, as the sale itself is
/// (`docs/contract/sync.md`, "Split across lines"): each line gets the floor of its share and the
/// leftover rupiah go one each to the largest fractions, ties to the lowest position and then the
/// lowest id. The tax of a line is never negative and never above its total, whatever a flagged sale
/// holds.
pub(in crate::api) fn line_taxes(
    lines: &[LineFacts],
    is_tax_inclusive: bool,
    sale_tax: i64,
) -> Vec<i64> {
    let mut taxes = if is_tax_inclusive {
        split_by_net(lines, sale_tax.max(0))
    } else {
        lines
            .iter()
            .map(|line| {
                if line.is_taxed {
                    line.total_amount - line.net_amount
                } else {
                    0
                }
            })
            .collect()
    };
    for (tax, line) in taxes.iter_mut().zip(lines) {
        *tax = (*tax).clamp(0, line.total_amount.max(0));
    }
    taxes
}

fn split_by_net(lines: &[LineFacts], tax: i64) -> Vec<i64> {
    let weight = |line: &LineFacts| {
        if line.is_taxed {
            i128::from(line.net_amount.max(0))
        } else {
            0
        }
    };
    let sum: i128 = lines.iter().map(weight).sum();
    if sum == 0 {
        return vec![0; lines.len()];
    }
    let exact: Vec<i128> = lines
        .iter()
        .map(|line| i128::from(tax) * weight(line))
        .collect();
    // The floors, and what is left of the tax after them.
    // Each is at most `tax`, which is an `i64`.
    let mut shares: Vec<i64> = exact
        .iter()
        .map(|exact| i64::try_from(exact / sum).unwrap_or(i64::MAX))
        .collect();
    let leftover = tax - shares.iter().sum::<i64>();
    let mut by_fraction: Vec<usize> = (0..lines.len()).collect();
    by_fraction.sort_by(|a, b| {
        (exact[*b] % sum)
            .cmp(&(exact[*a] % sum))
            .then(lines[*a].position.cmp(&lines[*b].position))
            .then(lines[*a].id.cmp(&lines[*b].id))
    });
    let extra = usize::try_from(leftover).unwrap_or(0);
    for index in by_fraction.into_iter().take(extra) {
        shares[index] += 1;
    }
    shares
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn line(position: i32, is_taxed: bool, net_amount: i64, total_amount: i64) -> LineFacts {
        LineFacts {
            id: Uuid::from_u128(position.try_into().unwrap()),
            position,
            quantity: 1,
            is_taxed,
            net_amount,
            total_amount,
        }
    }

    // The shares of a line refunded in the parts given, which must add up to its quantity.
    fn run(total: i64, sold: i32, tax: i64, parts: &[i32]) -> Vec<Share> {
        let line = LineFacts {
            quantity: sold,
            ..line(1, true, total, total)
        };
        let mut refunded = 0;
        parts
            .iter()
            .map(|quantity| {
                let share = share(&line, tax, refunded, *quantity);
                refunded += quantity;
                share
            })
            .collect()
    }

    #[test]
    fn four_refunds_of_one_unit_of_a_line_of_2_rupiah_never_go_negative() {
        // Rounding each quarter alone and giving the last the rest would end at -1.
        let shares = run(2, 4, 0, &[1, 1, 1, 1]);
        let amounts: Vec<i64> = shares.iter().map(|share| share.amount).collect();
        assert_eq!(amounts, [1, 0, 1, 0]);
        assert!(amounts.iter().all(|amount| *amount >= 0));
        assert_eq!(amounts.iter().sum::<i64>(), 2);
    }

    #[test]
    fn a_whole_line_refunds_its_whole_total() {
        for (total, sold) in [
            (44_000, 2),
            (10_000, 3),
            (1, 7),
            (0, 5),
            (999_999_999_999, 13),
        ] {
            let shares = run(total, sold, 0, &[sold]);
            assert_eq!(shares[0].amount, total);
        }
    }

    #[test]
    fn a_third_of_10000_rounds_half_up_and_the_last_unit_takes_the_rest() {
        let amounts: Vec<i64> = run(10_000, 3, 0, &[1, 1, 1])
            .iter()
            .map(|share| share.amount)
            .collect();
        assert_eq!(amounts, [3_333, 3_334, 3_333]);
    }

    #[test]
    fn any_split_of_a_line_adds_up_to_its_cost() {
        let shares = [0, 1, 2].map(|refunded| cost_share(100_001, 3, refunded, 1));
        assert_eq!(shares, [33_334, 33_333, 33_334]);
        assert_eq!(cost_share(100_001, 3, 1, 0), 0);
    }

    #[test]
    fn a_negative_line_total_refunds_nothing() {
        let shares = run(-500, 2, 0, &[1, 1]);
        assert!(
            shares
                .iter()
                .all(|share| share.amount == 0 && share.tax == 0)
        );
    }

    #[test]
    fn the_tax_of_a_refund_line_is_never_above_its_amount() {
        // A line of 2 with a tax of 1 in four parts: the tax comes with the amount that carries it.
        let shares = run(2, 4, 1, &[1, 1, 1, 1]);
        for share in &shares {
            assert!(share.tax >= 0 && share.tax <= share.amount, "{share:?}");
        }
        assert_eq!(shares.iter().map(|share| share.tax).sum::<i64>(), 1);
    }

    #[test]
    fn a_tax_on_a_free_line_is_nothing() {
        assert_eq!(run(0, 3, 5, &[3])[0], Share { amount: 0, tax: 0 });
    }

    #[test]
    fn an_exclusive_bill_holds_the_tax_in_the_line_of_a_taxed_item() {
        let lines = [line(1, true, 40_000, 44_000), line(2, false, 5_000, 5_000)];
        assert_eq!(line_taxes(&lines, false, 4_000), [4_000, 0]);
    }

    #[test]
    fn an_inclusive_bill_splits_the_tax_of_the_sale_by_the_largest_remainder() {
        // Three equal lines and a tax of 10: 3 each and the leftover one to the lowest position.
        let lines = [
            line(3, true, 100, 100),
            line(1, true, 100, 100),
            line(2, true, 100, 100),
        ];
        assert_eq!(line_taxes(&lines, true, 10), [3, 4, 3]);
        // The free item and the untaxed one take none.
        let lines = [
            line(1, true, 3_000, 3_000),
            line(2, false, 1_000, 1_000),
            line(3, true, 0, 0),
        ];
        assert_eq!(line_taxes(&lines, true, 300), [300, 0, 0]);
    }

    #[test]
    fn a_tie_on_position_goes_to_the_lowest_id() {
        let mut lines = [line(1, true, 100, 100), line(1, true, 100, 100)];
        lines[0].id = Uuid::from_u128(9);
        lines[1].id = Uuid::from_u128(2);
        assert_eq!(line_taxes(&lines, true, 1), [0, 1]);
    }

    #[test]
    fn a_tax_with_nothing_to_weigh_it_by_is_nothing_and_a_flagged_value_is_clamped() {
        assert_eq!(line_taxes(&[line(1, true, 0, 0)], true, 500), [0]);
        assert_eq!(line_taxes(&[line(1, true, 100, 100)], true, -5), [0]);
        // The sale tax is above the line total, and a negative total.
        assert_eq!(line_taxes(&[line(1, true, 100, 100)], true, 900), [100]);
        assert_eq!(line_taxes(&[line(1, true, 100, -100)], false, 0), [0]);
        // An exclusive line whose total is below its net amount.
        assert_eq!(line_taxes(&[line(1, true, 200, 100)], false, 0), [0]);
    }

    // Splits `quantity` into parts: each pick takes 1 to what is left.
    fn partition(quantity: i32, picks: &[u32]) -> Vec<i32> {
        let mut left = quantity;
        let mut parts = Vec::new();
        for pick in picks.iter().cycle() {
            if left == 0 {
                break;
            }
            let part = i32::try_from(pick % u32::try_from(left).unwrap()).unwrap() + 1;
            parts.push(part);
            left -= part;
        }
        parts
    }

    proptest! {
        // Every way to refund a line in parts pays back its total exactly, never a negative
        // amount, and takes out the tax of the line exactly.
        #[test]
        fn any_split_of_a_line_adds_up_to_its_total_and_its_tax(
            total in 0_i64..=10_000_000_000_000,
            tax_percent in 0_i64..=100,
            sold in 1_i32..=200,
            picks in proptest::collection::vec(any::<u32>(), 1..8),
        ) {
            let tax = total / 100 * tax_percent;
            let parts = partition(sold, &picks);
            let shares = run(total, sold, tax, &parts);
            for share in &shares {
                prop_assert!(share.amount >= 0);
                prop_assert!(share.tax >= 0 && share.tax <= share.amount);
            }
            prop_assert_eq!(shares.iter().map(|share| share.amount).sum::<i64>(), total);
            prop_assert_eq!(shares.iter().map(|share| share.tax).sum::<i64>(), tax);
        }

        #[test]
        fn a_share_is_within_a_rupiah_of_the_share_from_zero(
            total in 0_i64..=10_000_000_000_000,
            sold in 1_i32..=200,
            picks in proptest::collection::vec(any::<u32>(), 1..8),
        ) {
            let parts = partition(sold, &picks);
            for (share, quantity) in run(total, sold, 0, &parts).iter().zip(&parts) {
                prop_assert!(!is_off_the_rule(share.amount, total, sold, *quantity));
            }
        }

        #[test]
        fn the_cost_of_a_line_is_given_back_exactly_in_any_split(
            cost in 0_i64..=i64::MAX,
            sold in 1_i32..=200,
            picks in proptest::collection::vec(any::<u32>(), 1..8),
        ) {
            let mut refunded = 0;
            let mut sum = 0;
            for counted in partition(sold, &picks) {
                let share = cost_share(cost, sold, refunded, counted);
                prop_assert!(share >= 0);
                refunded += counted;
                sum += share;
            }
            prop_assert_eq!(sum, cost);
        }

        // An inclusive split gives away the whole tax when some line can carry it, and no line
        // more than its total.
        #[test]
        fn the_split_of_an_inclusive_tax_gives_away_all_of_it(
            nets in proptest::collection::vec(1_i64..=1_000_000, 1..10),
            tax in 0_i64..=100_000,
        ) {
            let lines: Vec<LineFacts> = nets
                .iter()
                .enumerate()
                .map(|(index, net)| line(i32::try_from(index).unwrap(), true, *net, *net))
                .collect();
            let taxes = line_taxes(&lines, true, tax);
            for (tax, line) in taxes.iter().zip(&lines) {
                prop_assert!(*tax >= 0 && *tax <= line.total_amount);
            }
            let given: i64 = taxes.iter().sum();
            prop_assert!(given <= tax);
            // Only the clamp to the line total can keep some of it back.
            if tax <= nets.iter().sum::<i64>() {
                prop_assert_eq!(given, tax);
            }
        }
    }
}
