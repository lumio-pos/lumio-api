// `getShiftReport`: the data of the printed shift report, computed from what the tills have pushed.

use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use sea_orm::{
    ColumnTrait, DbBackend, EntityTrait, FromQueryResult, QueryFilter, QueryOrder, Statement,
    prelude::TimeDateTimeWithTimeZone,
};
use serde::Serialize;
use serde_json::{Value, json};
use utoipa::{ToSchema, openapi::Schema};

use super::{
    CashMovement, Shift, ShiftCashBreakdown, TenderTotal, detail_example, detail_of, find,
    movement_example, staff_names,
};
use crate::{
    api::{
        business_day::{OutletTimeZone, zone_at},
        envelope::{Meta, array_result, object_result, success_body},
        error::{
            ApiError, DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn,
            StaffReadRefused, database_error, response_type,
        },
        fields::path_uuid,
        principal::{AnyPrincipal, StaffPrincipal},
        subscription::utc_text,
        till_close::report_tx,
    },
    db::{
        Database,
        entity::{cash_movement, outlet},
    },
    permission::Permission,
};

/// The data of the printed report of a shift.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(in crate::api) struct ShiftReport {
    #[schema(schema_with = super::detail_shift)]
    shift: Shift,
    #[schema(schema_with = super::detail_breakdown)]
    cash_breakdown: ShiftCashBreakdown,
    #[schema(schema_with = super::detail_tenders)]
    tender_totals: Vec<TenderTotal>,
    /// The name of the outlet now.
    #[schema(min_length = 1, max_length = 100, examples("Kedai Pusat"))]
    outlet_name: String,
    #[schema(inline)]
    time_zone: OutletTimeZone,
    /// How many sales the shift has, refunded ones included.
    #[schema(minimum = 0, examples(42))]
    sales_count: i64,
    /// The sum of the totals of those sales, which are after discount and tax, in rupiah. Without the money of `passThroughAmount`. A till can send a negative amount, so it has no minimum.
    #[schema(format = Int64, examples(1_250_000))]
    total_amount: i64,
    /// The money of those sales that the shop only hands on, in rupiah, before refunds. `totalAmount` leaves it out, and the two add up to the payments of the shift. A till can send a negative amount, so it has no minimum.
    #[schema(format = Int64, examples(100_000))]
    pass_through_amount: i64,
    /// The sum of the discounts of those sales, in rupiah. A till can send a negative amount, so it has no minimum.
    #[schema(format = Int64, examples(40_000))]
    discount_amount: i64,
    /// The sum of the PBJT of those sales, in rupiah. A till can send a negative amount, so it has no minimum.
    #[schema(format = Int64, examples(113_636))]
    tax_amount: i64,
    #[schema(schema_with = cash_movements)]
    cash_movements: Vec<CashMovement>,
    /// When the server computed the report.
    #[schema(format = DateTime, examples("2026-12-20T17:05:00.000Z"))]
    generated_at: String,
}

fn cash_movements() -> Schema {
    array_result(
        "CashMovement",
        "Every pay-in, pay-out and cash refund of the shift, oldest first by `createdAt`.",
        json!([movement_example()]),
    )
}

fn report_example() -> Value {
    let mut example = detail_example();
    example["outletName"] = json!("Kedai Pusat");
    example["timeZone"] = json!("Asia/Makassar");
    example["salesCount"] = json!(42);
    example["totalAmount"] = json!(1_250_000);
    example["passThroughAmount"] = json!(100_000);
    example["discountAmount"] = json!(40_000);
    example["taxAmount"] = json!(113_636);
    example["cashMovements"] = json!([movement_example()]);
    example["generatedAt"] = json!("2026-12-20T17:05:00.000Z");
    example
}

success_body!(
    pub(in crate::api) ShiftReportBody,
    "Body of a successful response that returns the report of one shift.",
    ShiftReport,
    object_result(
        ShiftReport::name(),
        "The report of the shift.",
        report_example()
    )
);

response_type!(
    ShiftReportMissing,
    ApiError::ShiftNotFound,
    "The shift does not exist, belongs to another tenant, or is in an outlet the user does not work in (`E-150001`)."
);

#[derive(FromQueryResult)]
struct SaleSums {
    sales_count: i64,
    total_amount: i64,
    pass_through_amount: i64,
    discount_amount: i64,
    tax_amount: i64,
}

#[utoipa::path(
    get,
    path = "/shifts/{shiftId}/report",
    operation_id = "getShiftReport",
    tag = crate::api::SHIFTS_TAG,
    summary = "Get the report of a shift",
    description = "Returns the figures of the shift report: the shift with the parts of its expected cash and its totals per tender, the sales of the shift added up, and every cash movement. It needs `shifts.view`. A shift that does not exist, belongs to another tenant, or is in an outlet the user does not work in answers 404 `E-150001`. A cashier device calls it for its staff member, in its own outlet only. The report is computed on every read from what the tills have pushed, so it can differ from the slip the till printed when it closed: a refund can still name the shift until the close of the till reaches the server, and it then lowers the cash and the tender totals, and a sale, a cash movement or a refund that the till pushes can reach the server after the close. A refund counts in the shift it names, whatever day it is made. A sale that names this shift counts here, also when the shift was closed or opened on another till. `timeZone` is the zone the outlet had when the shift opened, and `outletName` is the name now. It works when the tenant is `read_only`. A statement that takes longer than 10 seconds answers 503 `E-100004`.",
    params(
        ("shiftId" = String, Path, format = "uuid", description = "The shift.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8e10"),
        StaffPrincipal,
    ),
    security(("session" = []), ("bearer" = []), ("device" = [])),
    responses(
        (status = OK, description = "The report of the shift.", body = ShiftReportBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(StaffReadRefused)),
        (status = NOT_FOUND, response = inline(ShiftReportMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(in crate::api) async fn get_shift_report(
    principal: StaffPrincipal<AnyPrincipal>,
    State(database): State<Database>,
    Path(shift_id): Path<String>,
) -> Result<Json<ShiftReportBody>, Response> {
    principal.require(Permission::ShiftsView)?;
    let shift_id = path_uuid(&shift_id, "shiftId")?;
    let person = principal.person_for_read();

    let tx = report_tx(&database, person.tenant_id).await?;
    let row = find(&tx, person, shift_id, false).await?;
    let (outlet_id, opened_at) = (row.outlet_id, row.opened_at);
    let detail = detail_of(&tx, row).await?;
    let outlet = outlet::Entity::find_by_id((tx.tenant_id(), outlet_id))
        .one(&tx)
        .await
        .map_err(database_error)?
        .ok_or_else(|| {
            tracing::error!(%outlet_id, "the outlet of a shift is not there");
            ApiError::Internal
        })?;
    let time_zone = zone_at(&tx, outlet_id, opened_at).await?;
    let sums = SaleSums::find_by_statement(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "select count(*) as sales_count,
                (coalesce(sum(s.total_amount), 0) - coalesce(sum(p.amount), 0))::bigint
                    as total_amount,
                coalesce(sum(p.amount), 0)::bigint as pass_through_amount,
                coalesce(sum(s.discount_amount), 0)::bigint as discount_amount,
                coalesce(sum(s.tax_amount), 0)::bigint as tax_amount
         from sale s
         cross join lateral (
             select sum(l.total_amount) as amount from sale_line l
             where l.tenant_id = s.tenant_id and l.sale_id = s.id and l.is_pass_through) p
         where s.tenant_id = $1 and s.shift_id = $2",
        [tx.tenant_id().into(), shift_id.into()],
    ))
    .one(&tx)
    .await
    .map_err(database_error)?
    .ok_or(ApiError::Internal)?;
    let movements = cash_movement::Entity::find()
        .filter(cash_movement::Column::ShiftId.eq(shift_id))
        .order_by_asc(cash_movement::Column::CreatedAt)
        .order_by_asc(cash_movement::Column::Id)
        .all(&tx)
        .await
        .map_err(database_error)?;
    let names = staff_names(&tx, movements.iter().map(|row| row.created_by)).await?;
    tx.commit().await.map_err(database_error)?;

    let cash_movements = movements
        .into_iter()
        .map(|row| CashMovement::of(row, &names))
        .collect::<Result<_, ApiError>>()?;
    let report = ShiftReport {
        shift: detail.shift,
        cash_breakdown: detail.cash_breakdown,
        tender_totals: detail.tender_totals,
        outlet_name: outlet.name,
        time_zone,
        sales_count: sums.sales_count,
        total_amount: sums.total_amount,
        pass_through_amount: sums.pass_through_amount,
        discount_amount: sums.discount_amount,
        tax_amount: sums.tax_amount,
        cash_movements,
        generated_at: utc_text(TimeDateTimeWithTimeZone::now_utc()),
    };
    Ok(Json(ShiftReportBody::new(report, Meta::default())))
}
