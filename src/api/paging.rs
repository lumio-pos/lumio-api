use axum::response::Response;
use sea_orm::{
    ColumnTrait, ColumnType, ConnectionTrait, DbBackend, EntityTrait, FromQueryResult,
    IntoSimpleExpr, Order, PaginatorTrait, QueryOrder, Select, Statement, Value,
    sea_query::{Expr, Func},
};

use super::{
    envelope::Meta,
    error::{ApiError, database_error, invalid_query},
};
use crate::db::TenantTx;

pub(super) const DEFAULT_PAGE_SIZE: u64 = 50;
pub(super) const MAX_PAGE_SIZE: u64 = 200;

/// The page of an offset list (`docs/contract/conventions.md`, "Paging and sorting").
#[derive(Clone, Copy)]
pub(super) struct Paging {
    page: u64,
    page_size: u64,
}

impl Paging {
    pub(super) fn new(page: Option<u64>, page_size: Option<u64>) -> Result<Self, Response> {
        let page = page.unwrap_or(1);
        let page_size = page_size.unwrap_or(DEFAULT_PAGE_SIZE);
        if page < 1 {
            return Err(invalid_query("page", "`page` counts from 1.".to_owned()));
        }
        if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
            return Err(invalid_query(
                "pageSize",
                format!("`pageSize` is from 1 to {MAX_PAGE_SIZE}."),
            ));
        }
        // PostgreSQL takes the offset as a signed 64-bit number.
        let offset = page_size.saturating_mul(page - 1);
        if i64::try_from(offset).is_err() {
            return Err(invalid_query("page", "`page` is too large.".to_owned()));
        }
        Ok(Self { page, page_size })
    }

    pub(super) fn meta(self, total: u64) -> Meta {
        Meta {
            page: Some(self.page),
            page_size: Some(self.page_size),
            total: Some(total),
            ..Meta::default()
        }
    }

    /// The rows of the page of a list that is in memory, and the number of rows in all pages.
    pub(super) fn slice<T>(self, items: &[T]) -> (&[T], u64) {
        let size = usize::try_from(self.page_size).unwrap_or(usize::MAX);
        let start = usize::try_from(self.page - 1)
            .unwrap_or(usize::MAX)
            .saturating_mul(size)
            .min(items.len());
        let end = start.saturating_add(size).min(items.len());
        (
            &items[start..end],
            u64::try_from(items.len()).unwrap_or(u64::MAX),
        )
    }

    /// The rows of the page and the number of rows in all pages.
    pub(super) async fn fetch<E>(
        self,
        tx: &TenantTx,
        select: Select<E>,
    ) -> Result<(Vec<E::Model>, u64), ApiError>
    where
        E: EntityTrait,
        E::Model: FromQueryResult + Send + Sync,
    {
        let paginator = select.paginate(tx, self.page_size);
        let total = paginator.num_items().await.map_err(database_error)?;
        let rows = paginator
            .fetch_page(self.page - 1)
            .await
            .map_err(database_error)?;
        Ok((rows, total))
    }

    /// As `fetch`, for a statement of the caller: `from_where` is the select up to its filters and
    /// `order_by` the columns it is ordered by. The rows are counted without the order, and the page
    /// is cut with a `limit` of its own, because PostgreSQL does not promise that an order inside a
    /// subquery survives the wrapper that a generic paginator puts around it.
    pub(super) async fn fetch_sql<M>(
        self,
        tx: &impl ConnectionTrait,
        from_where: &str,
        order_by: &str,
        mut values: Vec<Value>,
    ) -> Result<(Vec<M>, u64), ApiError>
    where
        M: FromQueryResult + Send + Sync,
    {
        let count = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                format!("select count(*) as num_items from ({from_where}) as counted"),
                values.clone(),
            ))
            .await
            .map_err(database_error)?
            .ok_or(ApiError::Internal)?
            .try_get::<i64>("", "num_items")
            .map_err(database_error)?;
        let offset = self.page_size.saturating_mul(self.page - 1);
        values.push(self.page_size.into());
        values.push(offset.into());
        let rows = M::find_by_statement(Statement::from_sql_and_values(
            DbBackend::Postgres,
            format!(
                "{from_where} order by {order_by} limit ${} offset ${}",
                values.len() - 1,
                values.len()
            ),
            values,
        ))
        .all(tx)
        .await
        .map_err(database_error)?;
        Ok((rows, u64::try_from(count).unwrap_or(0)))
    }
}

/// The field an offset list can be ordered by: `name` or `createdAt`.
#[derive(Clone, Copy)]
enum SortField {
    Name,
    CreatedAt,
}

/// The `sort` of a list: a field name, with `-` in front for descending order.
#[derive(Clone, Copy)]
pub(super) struct Sort {
    field: SortField,
    descending: bool,
}

impl Sort {
    pub(super) fn parse(raw: Option<&str>) -> Result<Self, Response> {
        let raw = raw.unwrap_or("name");
        let (descending, name) = raw
            .strip_prefix('-')
            .map_or((false, raw), |name| (true, name));
        let field = match name {
            "name" => SortField::Name,
            "createdAt" => SortField::CreatedAt,
            _ => {
                return Err(invalid_query(
                    "sort",
                    "`sort` is `name` or `createdAt`, with `-` in front for descending order."
                        .to_owned(),
                ));
            }
        };
        Ok(Self { field, descending })
    }

    /// Orders by the field, then by `id`, so rows with the same value never skip or repeat across pages.
    pub(super) fn apply<E: EntityTrait>(
        self,
        select: Select<E>,
        name: E::Column,
        created_at: E::Column,
        id: E::Column,
    ) -> Select<E> {
        let column = match self.field {
            SortField::Name => name,
            SortField::CreatedAt => created_at,
        };
        let order = if self.descending {
            Order::Desc
        } else {
            Order::Asc
        };
        select.order_by(sort_key(column), order).order_by_asc(id)
    }

    /// The order of `apply` for `Paging::fetch_sql`, over a statement with the columns `name` and
    /// `created_at`.
    pub(super) fn order_by(self, id: &str) -> String {
        let column = match self.field {
            SortField::Name => "lower(name)",
            SortField::CreatedAt => "created_at",
        };
        let direction = if self.descending { "desc" } else { "asc" };
        format!("{column} {direction}, {id}")
    }
}

/// What a list orders by for `column`: a text in lowercase. The database compares text by its own
/// locale, and under `C.UTF-8` every name in lowercase comes after "Z".
pub(super) fn sort_key<C: ColumnTrait>(column: C) -> Expr {
    if matches!(column.def().get_column_type(), ColumnType::String(_)) {
        Func::lower(column.into_expr()).into()
    } else {
        column.into_simple_expr()
    }
}

/// The `sort` of a list that offers its own fields: a field name, with `-` in front for descending
/// order. `Sort` is the form for the lists that offer `name` and `createdAt`.
#[derive(Clone, Copy)]
pub(super) struct SortBy<C> {
    column: C,
    descending: bool,
}

impl<C: ColumnTrait> SortBy<C> {
    /// `default` is the order of a list with no `sort`.
    pub(super) fn parse(
        raw: Option<&str>,
        default: (&str, C),
        others: &[(&str, C)],
    ) -> Result<Self, Response> {
        let raw = raw.unwrap_or(default.0);
        let (descending, name) = raw
            .strip_prefix('-')
            .map_or((false, raw), |name| (true, name));
        std::iter::once(&default)
            .chain(others)
            .find(|(field, _)| *field == name)
            .map(|(_, column)| Self {
                column: *column,
                descending,
            })
            .ok_or_else(|| {
                let fields: Vec<String> = std::iter::once(&default)
                    .chain(others)
                    .map(|(field, _)| format!("`{field}`"))
                    .collect();
                invalid_query(
                    "sort",
                    format!(
                        "`sort` is one of {}, with `-` in front for descending order.",
                        fields.join(", ")
                    ),
                )
            })
    }

    /// Orders by the field, then by each column of `then`, so rows with the same value never skip
    /// or repeat across pages.
    pub(super) fn apply<E: EntityTrait<Column = C>>(
        self,
        select: Select<E>,
        then: &[C],
    ) -> Select<E> {
        let order = if self.descending {
            Order::Desc
        } else {
            Order::Asc
        };
        then.iter().fold(
            select.order_by(sort_key(self.column), order),
            |select, column| select.order_by_asc(sort_key(*column)),
        )
    }
}
