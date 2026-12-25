// `listStockMovements` (`docs/contract/stock.md`, "Operations"): the ledger of an outlet, which is
// also the waste log. It is a cursor list, because the ledger only grows.

use std::collections::HashMap;

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QuerySelect, prelude::Uuid};
use serde::Deserialize;
use utoipa::IntoParams;

use super::{
    Costs, SoldNames, StockMovementListBody, StockMovementType, StockReadRefused, StockReason,
    ledger, movement_of,
};
use crate::{
    api::{
        business_dates::filter_range,
        cursor::{Cursor, CursorPaging, order_of},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest, NotSignedIn,
            database_error,
        },
        fields::{path_uuid, uuid_param},
        outlets::{OutletMissing, find_in_scope},
        principal::Principal,
        query::ApiQuery,
    },
    db::{
        Database, TenantTx,
        entity::{sale_line, stock_movement},
    },
    permission::Permission,
};

// One query for the page. A sale id and a line id only name a line together, so a line that shares
// one of the two is read and never looked up.
async fn sold_names(tx: &TenantTx, rows: &[stock_movement::Model]) -> Result<SoldNames, ApiError> {
    let (sale_ids, line_ids): (Vec<Uuid>, Vec<Uuid>) = rows
        .iter()
        .filter_map(|row| row.sale_id.zip(row.sale_line_id))
        .unzip();
    if line_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let lines: Vec<(Uuid, Uuid, String)> = sale_line::Entity::find()
        .select_only()
        .columns([
            sale_line::Column::SaleId,
            sale_line::Column::Id,
            sale_line::Column::ItemName,
        ])
        .filter(sale_line::Column::TenantId.eq(tx.tenant_id()))
        .filter(sale_line::Column::SaleId.is_in(sale_ids))
        .filter(sale_line::Column::Id.is_in(line_ids))
        .into_tuple()
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(lines
        .into_iter()
        .map(|(sale_id, id, name)| ((sale_id, id), name))
        .collect())
}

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
    description = "Returns one page of the ledger of the outlet, which holds every change of every stock level and is never edited. It needs `stock.view`, and the outlet must be one the user works in. This is also the waste log: filter `type` `waste`, and a `reason` if wanted. The filters combine with and. An `itemId` that no item has lists nothing, and the date filters bound `businessDate` and include both days. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort`, `type` or `reason` that is not listed answer 400 `E-100008`. The order is `sort`, then `id` in the same direction, so movements with the same time never skip or repeat across pages. Send a `cursor` only with the `sort` it came from. A movement from a cashier device has the time it happened there, so a till that was offline adds movements days back. A client that keeps a copy reads the last days again, whatever the order. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether movements follow, and `meta.nextCursor` is the `cursor` of the next page. The cost fields of a movement are null without `costs.view`. It works when the tenant is `read_only`.",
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
    let order = order_of(query.sort.as_deref(), "occurredAt")?;
    let item_id = uuid_param(query.item_id.as_deref(), "itemId")?;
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
    let select = filter_range(
        select,
        stock_movement::Column::BusinessDate,
        stock_movement::Column::OccurredAt,
        query.business_date_from.as_deref(),
        query.business_date_to.as_deref(),
    )?;
    let select = paging.page(
        select,
        order,
        stock_movement::Column::OccurredAt,
        stock_movement::Column::Id,
    );

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    find_in_scope(&tx, session, outlet_id, false).await?;
    let mut rows = select.all(&tx).await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.occurred_at, row.id));
    let item_ids: Vec<Uuid> = rows.iter().map(|row| row.item_id).collect();
    let items = ledger::items(&tx, &item_ids).await?;
    let sold = sold_names(&tx, &rows).await?;
    tx.commit().await.map_err(database_error)?;
    let movements = rows
        .iter()
        .map(|row| movement_of(row, &items, &sold, costs))
        .collect::<Result<_, _>>()?;
    Ok(Json(StockMovementListBody::new(movements, meta)))
}
