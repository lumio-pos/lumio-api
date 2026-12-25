// `listRefunds` and `getRefund`, and the readers that `createRefund` and `getSale` share. A refund
// of an outlet the caller does not work in is not found, as one of another tenant is.

use std::collections::{BTreeSet, HashMap};

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ColumnTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement,
    prelude::Uuid,
};
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use super::{
    Refund, RefundFlag, RefundLine, RefundReason, RefundSummary, StockAction, refund_example,
    summary_example,
};
use crate::{
    api::{
        business_dates::filter_range,
        cursor::{Cursor, CursorPaging, order_of},
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest,
            InvalidQueryRequest, NotSignedIn, database_error, response_examples, response_type,
        },
        fields::{path_uuid, stored_name, uuid_param},
        principal::AnyPrincipal,
        query::ApiQuery,
        stock::Costs,
        subscription::utc_text,
        tenders::TenderKind,
    },
    db::{
        Database, TenantTx,
        entity::{refund, tender},
    },
    permission::Permission,
};

success_body!(
    pub(in crate::api) RefundBody,
    "Body of a successful response that returns one refund.",
    Refund,
    object_result(Refund::name(), "The refund.", refund_example())
);

success_body!(
    pub(in crate::api) RefundListBody,
    "Body of a successful response that returns a page of refunds.",
    Vec<RefundSummary>,
    array_result(
        RefundSummary::name(),
        "The refunds of the page.",
        serde_json::json!([summary_example()])
    )
);

/// Query of `listRefunds`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct RefundListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged, with the same `sort`. Absent starts at the first refund.
    #[param(example = "1797674400000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001")]
    cursor: Option<String>,
    /// How many refunds a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// `createdAt`, or `-createdAt` for the newest first. Default `-createdAt`.
    #[param(example = "-createdAt")]
    sort: Option<String>,
    /// Only the refunds of this outlet.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// Only the refunds of this sale.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9a01")]
    sale_id: Option<String>,
    /// Only the refunds that name this shift.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10")]
    shift_id: Option<String>,
    /// Only the refunds made by this staff member.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20")]
    staff_id: Option<String>,
    /// Only the refunds paid back by this kind of tender.
    #[param(inline, example = "cash")]
    tender_kind: Option<TenderKind>,
    /// Only the refunds with this reason.
    #[param(inline, example = "customer_returned")]
    reason: Option<RefundReason>,
    /// Only the refunds whose business date is this day or later, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// Only the refunds whose business date is this day or earlier, written `YYYY-MM-DD`.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
}

response_examples!(
    ListRefundsRefused,
    "The user lacks `sales.view` (`E-110011`), or `outletId` is not an outlet the user works in (`E-180002`).",
    [
        (
            "permission",
            "The user lacks the permission.",
            ApiError::PermissionDenied
        ),
        (
            "outOfScope",
            "The outlet is outside the user's outlets.",
            ApiError::OutletOutOfScope
        ),
    ]
);

response_type!(
    GetRefundRefused,
    ApiError::PermissionDenied,
    "The user lacks `sales.view` (`E-110011`)."
);

response_type!(
    RefundMissing,
    ApiError::RefundNotFound,
    "The refund does not exist, belongs to another tenant, or is in an outlet the user does not work in (`E-400002`)."
);

/// The names that the tenders of the refunds have now.
async fn tender_names(
    tx: &TenantTx,
    rows: &[refund::Model],
) -> Result<HashMap<Uuid, String>, ApiError> {
    if rows.is_empty() {
        return Ok(HashMap::new());
    }
    let ids: BTreeSet<Uuid> = rows.iter().map(|row| row.tender_id).collect();
    let tenders = tender::Entity::find()
        .filter(tender::Column::TenantId.eq(tx.tenant_id()))
        .filter(tender::Column::Id.is_in(ids))
        .all(tx)
        .await
        .map_err(database_error)?;
    Ok(tenders.into_iter().map(|row| (row.id, row.name)).collect())
}

fn summary_of(
    row: &refund::Model,
    tenders: &HashMap<Uuid, String>,
) -> Result<RefundSummary, ApiError> {
    let tender_name = tenders.get(&row.tender_id).ok_or_else(|| {
        tracing::error!(refund_id = %row.id, "the tender of a refund is not there");
        ApiError::Internal
    })?;
    Ok(RefundSummary {
        id: row.id.to_string(),
        sale_id: row.sale_id.to_string(),
        outlet_id: row.outlet_id.to_string(),
        business_date: row.business_date.to_string(),
        created_at: utc_text(row.created_at),
        reason: stored_name("refund reason", &row.reason)?,
        kind: stored_name("tender kind", &row.kind)?,
        total_amount: row.total_amount,
        tax_amount: row.tax_amount,
        staff_id: row.staff_id.to_string(),
        flags: row
            .flags
            .iter()
            .map(|name| stored_name::<RefundFlag>("refund flag", name))
            .collect::<Result<_, _>>()?,
        staff_name: row.staff_name.clone(),
        tender_id: row.tender_id.to_string(),
        tender_name: tender_name.clone(),
    })
}

/// The refunds of a sale, oldest first.
pub(in crate::api) async fn summaries_of(
    tx: &TenantTx,
    sale_id: Uuid,
) -> Result<Vec<RefundSummary>, ApiError> {
    let rows = refund::Entity::find()
        .filter(refund::Column::TenantId.eq(tx.tenant_id()))
        .filter(refund::Column::SaleId.eq(sale_id))
        .order_by_asc(refund::Column::CreatedAt)
        .order_by_asc(refund::Column::Id)
        .all(tx)
        .await
        .map_err(database_error)?;
    let tenders = tender_names(tx, &rows).await?;
    rows.iter().map(|row| summary_of(row, &tenders)).collect()
}

#[derive(FromQueryResult)]
struct LineRow {
    sale_line_id: Uuid,
    item_name: String,
    quantity: i32,
    amount: i64,
    stock_action: String,
    cost_e4: Option<i64>,
}

/// One refund with its lines, in the order of the receipt, and the name its tender has now.
pub(in crate::api) async fn detail_of(
    tx: &TenantTx,
    row: refund::Model,
    costs: Costs,
) -> Result<Refund, ApiError> {
    let lines = LineRow::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select r.sale_line_id, l.item_name, r.quantity, r.amount, r.stock_action, r.cost_e4
         from refund_line r
         join sale_line l
             on l.tenant_id = r.tenant_id and l.sale_id = r.sale_id and l.id = r.sale_line_id
         where r.tenant_id = $1 and r.refund_id = $2
         order by l.position, l.id",
        [tx.tenant_id().into(), row.id.into()],
    ))
    .all(tx)
    .await
    .map_err(database_error)?;
    let tenders = tender_names(tx, std::slice::from_ref(&row)).await?;
    let summary = summary_of(&row, &tenders)?;
    Ok(Refund {
        id: summary.id,
        sale_id: summary.sale_id,
        outlet_id: summary.outlet_id,
        business_date: summary.business_date,
        created_at: summary.created_at,
        reason: summary.reason,
        kind: summary.kind,
        total_amount: summary.total_amount,
        tax_amount: summary.tax_amount,
        staff_id: summary.staff_id,
        flags: summary.flags,
        shift_id: row.shift_id.map(|id| id.to_string()),
        device_id: row.device_id.map(|id| id.to_string()),
        staff_name: summary.staff_name,
        note: row.note,
        tender_id: summary.tender_id,
        tender_name: summary.tender_name,
        reference_number: row.reference_number,
        lines: lines
            .into_iter()
            .map(|line| {
                Ok(RefundLine {
                    sale_line_id: line.sale_line_id.to_string(),
                    item_name: line.item_name,
                    quantity: line.quantity,
                    amount: line.amount,
                    stock_action: stored_name::<StockAction>("stock action", &line.stock_action)?,
                    cost_amount: line.cost_e4.and_then(|e4| costs.show(e4.into())),
                })
            })
            .collect::<Result<_, ApiError>>()?,
    })
}

#[utoipa::path(
    get,
    path = "/refunds",
    operation_id = "listRefunds",
    tag = crate::api::REFUNDS_TAG,
    summary = "List the refunds of the outlets the user can see",
    description = "Returns one page of refunds, newest first unless `sort` says otherwise. A user needs `sales.view` and sees the refunds of the outlets the user works in. An `outletId` that the user does not work in, an unknown one included, answers 403 `E-180002`. The filters combine with and. The date filters bound the business date of the refund, which is not the business date of its sale, and include both days. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort`, `reason` or `tenderKind` that is not listed answer 400 `E-100008`. The order is `sort`, then `id` in the same direction, so refunds made at the same time never skip or repeat across pages. Send a `cursor` only with the `sort` it came from. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether refunds follow, and `meta.nextCursor` is the `cursor` of the next page. It works when the tenant is `read_only`.",
    params(RefundListQuery),
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "A page of refunds.", body = RefundListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ListRefundsRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn list_refunds(
    principal: AnyPrincipal,
    State(database): State<Database>,
    query: Result<ApiQuery<RefundListQuery>, Response>,
) -> Result<Json<RefundListBody>, Response> {
    principal.require(Permission::SalesView)?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;
    let order = order_of(query.sort.as_deref(), "createdAt")?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let sale_id = uuid_param(query.sale_id.as_deref(), "saleId")?;
    let shift_id = uuid_param(query.shift_id.as_deref(), "shiftId")?;
    let staff_id = uuid_param(query.staff_id.as_deref(), "staffId")?;
    let session = &principal.session;
    if outlet_id.is_some_and(|id| !session.outlet_ids.contains(&id)) {
        return Err(ApiError::OutletOutOfScope.into());
    }

    let mut select = refund::Entity::find().filter(session.outlet_filter(refund::Column::OutletId));
    for (column, value) in [
        (refund::Column::OutletId, outlet_id),
        (refund::Column::SaleId, sale_id),
        (refund::Column::ShiftId, shift_id),
        (refund::Column::StaffId, staff_id),
    ] {
        if let Some(value) = value {
            select = select.filter(column.eq(value));
        }
    }
    if let Some(kind) = query.tender_kind {
        select = select.filter(refund::Column::Kind.eq(kind.name()));
    }
    if let Some(reason) = query.reason {
        select = select.filter(refund::Column::Reason.eq(reason.name()));
    }
    let select = filter_range(
        select,
        refund::Column::BusinessDate,
        refund::Column::CreatedAt,
        query.business_date_from.as_deref(),
        query.business_date_to.as_deref(),
    )?;
    let select = paging.page(select, order, refund::Column::CreatedAt, refund::Column::Id);

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let mut rows = select.all(&tx).await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.created_at, row.id));
    let tenders = tender_names(&tx, &rows).await?;
    tx.commit().await.map_err(database_error)?;
    let refunds = rows
        .iter()
        .map(|row| summary_of(row, &tenders))
        .collect::<Result<_, _>>()?;
    Ok(Json(RefundListBody::new(refunds, meta)))
}

#[utoipa::path(
    get,
    path = "/refunds/{refundId}",
    operation_id = "getRefund",
    tag = crate::api::REFUNDS_TAG,
    summary = "Get a refund with its lines",
    description = "Returns one refund with its lines, the tender it was paid back by, and the shift and device it names. A user needs `sales.view`. A refund that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-400002`. `tenderName` is the name the tender has now, and `itemName` is the name the item had when it was sold. `costAmount` of a line is null without `costs.view`, and when the cost of the sale line is unknown. It works when the tenant is `read_only`.",
    params(("refundId" = String, Path, format = "uuid", description = "The refund.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7ba001")),
    security(("session" = []), ("bearer" = [])),
    responses(
        (status = OK, description = "The refund.", body = RefundBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(GetRefundRefused)),
        (status = NOT_FOUND, response = inline(RefundMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_refund(
    principal: AnyPrincipal,
    State(database): State<Database>,
    Path(refund_id): Path<String>,
) -> Result<Json<RefundBody>, Response> {
    principal.require(Permission::SalesView)?;
    let refund_id = path_uuid(&refund_id, "refundId")?;
    let session = &principal.session;

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let row = refund::Entity::find_by_id((tx.tenant_id(), refund_id))
        .filter(session.outlet_filter(refund::Column::OutletId))
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or(ApiError::RefundNotFound)?;
    let refund = detail_of(&tx, row, Costs::of(session)).await?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(RefundBody::new(refund, Meta::default())))
}
