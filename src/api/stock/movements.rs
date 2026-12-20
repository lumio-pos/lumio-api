// `listStockMovements` (`docs/contract/stock.md`, "Operations"): the ledger of an outlet, which is
// also the waste log. It is a cursor list, because the ledger only grows.

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ColumnTrait, EntityTrait, ExprTrait, Order, QueryFilter, QueryOrder, QuerySelect,
    prelude::Uuid, sea_query::Expr,
};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{
    Costs, StockMovementListBody, StockMovementType, StockReadRefused, StockReason, ledger,
    movement_of,
};
use crate::{
    api::{
        cursor::{Cursor, CursorPaging},
        error::{
            DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest, NotSignedIn,
            database_error, invalid_query, sqlstate,
        },
        fields::path_uuid,
        outlets::{OutletMissing, find_in_scope},
        principal::Principal,
        query::ApiQuery,
        shifts::{date_bound, is_date},
    },
    db::{Database, TenantTx, entity::stock_movement},
    permission::Permission,
};

/// Query of `listStockMovements`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct StockMovementListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged, with the same `sort`. Absent starts at the first movement.
    #[param(example = "1797674400123456~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8a01")]
    cursor: Option<String>,
    /// How many movements a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// `occurredAt`, or `-occurredAt` for the newest first. Default `-occurredAt`.
    #[param(example = "-occurredAt")]
    sort: Option<String>,
    /// Only the movements of this item. An unknown item has none.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8f01")]
    item_id: Option<String>,
    /// Only the movements of this type. `waste` with no `reason` is the waste log.
    #[param(inline, rename = "type", example = "waste")]
    #[serde(rename = "type")]
    kind: Option<StockMovementType>,
    /// Only the movements with this reason.
    #[param(inline, example = "expired")]
    reason: Option<StockReason>,
    /// Only the movements whose business date is this day or later, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// Only the movements whose business date is this day or earlier, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
}

#[utoipa::path(
    get,
    path = "/outlets/{outletId}/stock-movements",
    operation_id = "listStockMovements",
    tag = crate::api::STOCK_TAG,
    summary = "List the stock ledger of an outlet",
    description = "Returns one page of the ledger of the outlet, which holds every change of every stock level and is never edited. It needs `stock.view`, and the outlet must be one the user works in. This is also the waste log: filter `type` `waste`, and a `reason` if wanted. The filters combine with and. An `itemId` that no item has lists nothing, and the date filters bound `businessDate` and include both days. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort`, `type` or `reason` that is not listed answer 400 `E-100008`. The order is `sort`, then `id` in the same direction, so movements with the same time never skip or repeat across pages. Send a `cursor` only with the `sort` it came from. A page read oldest first can miss a movement that a slower write commits later with an earlier time, so read the newest first when following the ledger. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether movements follow, and `meta.nextCursor` is the `cursor` of the next page. The cost fields of a movement are null without `costs.view`. It works when the tenant is `read_only`.",
    params(
        ("outletId" = String, Path, format = "uuid", description = "The outlet.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0"),
        StockMovementListQuery,
    ),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of stock movements.", body = StockMovementListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StockReadRefused)),
        (status = NOT_FOUND, response = inline(OutletMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_stock_movements(
    principal: Principal,
    State(database): State<Database>,
    Path(outlet_id): Path<String>,
    query: Result<ApiQuery<StockMovementListQuery>, Response>,
) -> Result<Json<StockMovementListBody>, Response> {
    principal.require(Permission::StockView)?;
    let outlet_id = path_uuid(&outlet_id, "outletId")?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;
    let order = match query.sort.as_deref() {
        None | Some("-occurredAt") => Order::Desc,
        Some("occurredAt") => Order::Asc,
        Some(_) => {
            return Err(invalid_query(
                "`sort` is `occurredAt` or `-occurredAt`.".to_owned(),
            ));
        }
    };
    let item_id = query
        .item_id
        .as_deref()
        .map(|id| path_uuid(id, "itemId"))
        .transpose()?;
    if let (Some(from), Some(to)) = (&query.business_date_from, &query.business_date_to)
        && is_date(from)
        && is_date(to)
        && from > to
    {
        return Err(invalid_query(
            "`businessDateFrom` is after `businessDateTo`.".to_owned(),
        ));
    }
    let session = &principal.session;
    let costs = Costs::of(session);

    let mut select =
        stock_movement::Entity::find().filter(stock_movement::Column::OutletId.eq(outlet_id));
    if let Some(item_id) = item_id {
        select = select.filter(stock_movement::Column::ItemId.eq(item_id));
    }
    if let Some(kind) = query.kind {
        select = select.filter(stock_movement::Column::Kind.eq(kind.name()));
    }
    if let Some(reason) = query.reason {
        select = select.filter(stock_movement::Column::Reason.eq(reason.name()));
    }
    if let Some(from) = &query.business_date_from {
        select = select.filter(
            Expr::col(stock_movement::Column::BusinessDate)
                .gte(date_bound(from, "businessDateFrom")?),
        );
    }
    if let Some(to) = &query.business_date_to {
        select = select.filter(
            Expr::col(stock_movement::Column::BusinessDate).lte(date_bound(to, "businessDateTo")?),
        );
    }
    if let Some(after) = paging.after() {
        select = select.filter(after.rows_after(
            order.clone(),
            stock_movement::Column::OccurredAt,
            stock_movement::Column::Id,
        ));
    }
    let select = select
        .order_by(stock_movement::Column::OccurredAt, order.clone())
        .order_by(stock_movement::Column::Id, order)
        .limit(paging.fetch_limit());

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, session, outlet_id, false).await?;
    let mut rows = select.all(&tx).await.map_err(|error| {
        // A date of the right shape that no day has, such as the 30th of February, is an error of
        // the class 22, data exception.
        if sqlstate(&error).is_some_and(|code| code.starts_with("22")) {
            invalid_query(
                "`businessDateFrom` and `businessDateTo` are days that exist, such as `2026-12-20`."
                    .to_owned(),
            )
        } else {
            database_error(error).into()
        }
    })?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.occurred_at, row.id));
    let item_ids: Vec<Uuid> = rows.iter().map(|row| row.item_id).collect();
    let items = ledger::items(&tx, &item_ids).await?;
    tx.commit().await.map_err(database_error)?;
    let movements = rows
        .iter()
        .map(|row| movement_of(row, &items, costs))
        .collect::<Result<_, _>>()?;
    Ok(Json(StockMovementListBody::new(movements, meta)))
}
