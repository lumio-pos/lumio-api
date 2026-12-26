use axum::response::Response;
use sea_orm::{
    EntityTrait, ExprTrait, Order, QueryFilter, QueryOrder, QuerySelect, Select, Value,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
    sea_query::{Expr, Iden, SimpleExpr},
};

use super::{
    envelope::Meta,
    error::{ApiError, invalid_query},
    fields,
    paging::{DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE},
};

const MICROS_TO_NANOS: i128 = 1_000;

// PostgreSQL's first `timestamptz`, 4714-11-24 00:00:00 UTC BC, in Unix microseconds. Binding an
// earlier time fails the whole statement, so such a cursor is refused here as a malformed one. Its
// last instant is above `i64::MAX`, so there is no upper bound to check.
const FIRST_MICROS: i64 = -210_866_803_200_000_000;

/// The place a page of a cursor list ends: the time and the id of its last row. The list is
/// ordered by time and then id, both in the same direction, so the pair names one place even when
/// rows share a time. The text carries no tenant data and is not trusted, because the tenant
/// always comes from the transaction.
#[derive(Clone, Copy)]
pub(super) struct Cursor {
    at: TimeDateTimeWithTimeZone,
    id: Uuid,
}

impl Cursor {
    pub(super) fn new(at: TimeDateTimeWithTimeZone, id: Uuid) -> Self {
        Self { at, id }
    }

    // Microseconds, which is all the precision PostgreSQL keeps, so the text names the exact row. A
    // time before 1970, which a device clock can send, is negative.
    fn text(self) -> String {
        format!(
            "{}~{}",
            self.at.unix_timestamp_nanos() / MICROS_TO_NANOS,
            self.id
        )
    }

    fn parse(text: &str) -> Option<Self> {
        let (micros, id) = text.split_once('~')?;
        let digits = micros.strip_prefix('-').unwrap_or(micros);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let micros = micros
            .parse::<i64>()
            .ok()
            .filter(|&at| at >= FIRST_MICROS)?;
        let nanos = i128::from(micros) * MICROS_TO_NANOS;
        Some(Self {
            at: TimeDateTimeWithTimeZone::from_unix_timestamp_nanos(nanos).ok()?,
            id: fields::uuid(id)?,
        })
    }

    /// The rows after this place in the order `at`, then `id`, both in the direction `order`. A
    /// row comparison, so rows with the same `at` neither repeat nor go missing between pages.
    pub(super) fn rows_after(
        self,
        order: Order,
        at: impl Iden + 'static,
        id: impl Iden + 'static,
    ) -> SimpleExpr {
        let rows = Expr::tuple([Expr::col(at), Expr::col(id)]);
        let place = Expr::tuple([Expr::value(self.at), Expr::value(self.id)]);
        match order {
            Order::Desc => rows.lt(place),
            _ => rows.gt(place),
        }
    }
}

/// The order of a list that `sort` names: the field for oldest first, `-` and the field for newest
/// first, and newest first when `sort` is absent.
pub(super) fn order_of(sort: Option<&str>, field: &str) -> Result<Order, Response> {
    match sort {
        None => Ok(Order::Desc),
        Some(sort) if sort.strip_prefix('-') == Some(field) => Ok(Order::Desc),
        Some(sort) if sort == field => Ok(Order::Asc),
        Some(_) => Err(invalid_query(
            "sort",
            format!("`sort` is `{field}` or `-{field}`."),
        )),
    }
}

/// The `cursor` and `limit` of a cursor list (`docs/contract/conventions.md`, "Paging and sorting").
pub(super) struct CursorPaging {
    limit: u64,
    after: Option<Cursor>,
}

impl CursorPaging {
    pub(super) fn new(cursor: Option<&str>, limit: Option<u64>) -> Result<Self, Response> {
        let limit = limit.unwrap_or(DEFAULT_PAGE_SIZE);
        if !(1..=MAX_PAGE_SIZE).contains(&limit) {
            return Err(invalid_query(
                "limit",
                format!("`limit` is from 1 to {MAX_PAGE_SIZE}."),
            ));
        }
        let after = cursor
            .map(|text| Cursor::parse(text).ok_or(ApiError::InvalidCursor))
            .transpose()?;
        Ok(Self { limit, after })
    }

    /// The rows after the cursor, in the order `at`, then `id`, both in the direction `order`,
    /// and one row more than a page, so that row says whether rows follow.
    pub(super) fn page<E: EntityTrait>(
        &self,
        select: Select<E>,
        order: Order,
        at: E::Column,
        id: E::Column,
    ) -> Select<E> {
        let select = match self.after {
            Some(after) => select.filter(after.rows_after(order.clone(), at, id)),
            None => select,
        };
        select
            .order_by(at, order.clone())
            .order_by(id, order)
            .limit(self.limit + 1)
    }

    /// As `page`, for a function of the database that makes the page: the time and the id of the
    /// place that it starts after, both null for the first page, and how many rows it returns.
    pub(super) fn values(&self) -> [Value; 3] {
        [
            self.after.map(|after| after.at).into(),
            self.after.map(|after| after.id).into(),
            (self.limit + 1).into(),
        ]
    }

    /// Cuts the extra row off `rows` and returns the `meta` of the page.
    pub(super) fn finish<T>(&self, rows: &mut Vec<T>, cursor_of: impl Fn(&T) -> Cursor) -> Meta {
        let limit = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let has_more = rows.len() > limit;
        rows.truncate(limit);
        Meta {
            has_more: Some(has_more),
            next_cursor: rows
                .last()
                .filter(|_| has_more)
                .map(|row| cursor_of(row).text()),
            ..Meta::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb0";

    #[test]
    fn a_cursor_text_parses_back_to_the_same_text() {
        // The last one is a device clock before 1970.
        for micros in ["1797674400123456", "0", "-1", "-86400000000"] {
            let text = format!("{micros}~{ID}");
            assert_eq!(Cursor::parse(&text).unwrap().text(), text);
        }
    }

    #[test]
    fn a_time_before_the_first_instant_of_postgresql_is_refused() {
        let first = format!("{FIRST_MICROS}~{ID}");
        assert_eq!(Cursor::parse(&first).unwrap().text(), first);
        let before = format!("{}~{ID}", FIRST_MICROS - 1);
        assert!(Cursor::parse(&before).is_none());
    }

    #[test]
    fn text_that_is_not_microseconds_and_a_uuid_is_refused() {
        for text in [
            "",
            "~",
            ID,
            &format!("~{ID}"),
            &format!("-~{ID}"),
            &format!("--1~{ID}"),
            &format!("+1~{ID}"),
            &format!("1.5~{ID}"),
            &format!("99999999999999999999~{ID}"),
            &format!("9223372036854775807~{ID}"),
            "1797674400123456~not-a-uuid",
            &format!("1797674400123456~{ID}~{ID}"),
            &format!("1797674400123456~{}", ID.replace('-', "")),
        ] {
            assert!(Cursor::parse(text).is_none(), "{text}");
        }
    }
}
