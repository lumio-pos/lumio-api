use axum::response::Response;
use sea_orm::{EntityTrait, FromQueryResult, Order, PaginatorTrait, QueryOrder, Select};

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
            return Err(invalid_query("`page` counts from 1.".to_owned()));
        }
        if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
            return Err(invalid_query(format!(
                "`pageSize` is from 1 to {MAX_PAGE_SIZE}."
            )));
        }
        // PostgreSQL takes the offset as a signed 64-bit number.
        let offset = page_size.saturating_mul(page - 1);
        if i64::try_from(offset).is_err() {
            return Err(invalid_query("`page` is too large.".to_owned()));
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
        select.order_by(column, order).order_by_asc(id)
    }
}
