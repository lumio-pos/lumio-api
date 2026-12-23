use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::Response,
};
use sea_orm::{
    ColumnTrait, EntityTrait, ExprTrait, QueryFilter, Set, prelude::Uuid, sea_query::Expr,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{IntoParams, ToSchema};

use super::{
    business_dates::{body_date, check_order, date_bound},
    create::{self, CreateHash, Created},
    envelope::{EmptySuccessBody, Meta, array_result, object_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, IdConflictRefused, Internal, InvalidBodyRequest,
        InvalidQueryRequest, NotSignedIn, PayloadTooLarge, WriteRefused, database_error,
        invalid_field, response_type,
    },
    fields::{body_uuid, optional_text, path_uuid, stored_name, uuid_param},
    json::ApiJson,
    outlets::{OutletReadRefused, OutletSettingWriteRefused},
    paging::{Paging, SortBy},
    principal::Principal,
    query::ApiQuery,
    read_only::ensure_writable,
    shifts::MAX_AMOUNT,
    subscription::utc_text,
    till_close::in_scope,
};
use crate::{
    audit::{self, Actor},
    db::{Database, TenantTx, entity::expense},
    permission::Permission,
};

const NOTE_MAX: usize = 200;

/// What a cost was for.
///
/// - `rent`: rent of the shop.
/// - `wages`: pay of the staff.
/// - `utilities`: electricity, water, internet.
/// - `other`: any other cost, which needs a `note`.
// The value is also the `kind` column of `expense`.
#[derive(Clone, Copy, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("rent"))]
pub(super) enum ExpenseKind {
    Rent,
    Wages,
    Utilities,
    Other,
}

impl ExpenseKind {
    fn name(self) -> &'static str {
        match self {
            Self::Rent => "rent",
            Self::Wages => "wages",
            Self::Utilities => "utilities",
            Self::Other => "other",
        }
    }
}

/// A cost of the shop that was not paid from the drawer.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Expense {
    /// Expense id, made by the client.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9101")
    )]
    id: String,
    /// The outlet the cost belongs to. Null is a cost of the whole business.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: Option<String>,
    /// The date the cost counts on.
    #[schema(format = Date, examples("2026-12-01"))]
    business_date: String,
    #[schema(inline)]
    kind: ExpenseKind,
    /// Rupiah.
    #[schema(format = Int64, minimum = 1, maximum = 10_000_000_000_000_i64, examples(2_000_000))]
    amount: i64,
    /// What the person who entered the cost wrote about it. Null when nothing.
    #[schema(
        required = true,
        min_length = 1,
        max_length = 200,
        examples("Rent of December")
    )]
    note: Option<String>,
    /// When the cost was entered.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    created_at: String,
}

fn expense_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9101",
        "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
        "businessDate": "2026-12-01",
        "kind": "rent",
        "amount": 2_000_000,
        "note": "Rent of December",
        "createdAt": "2026-12-19T09:00:00.000Z",
    })
}

success_body!(
    pub(super) ExpenseBody,
    "Body of a successful response that returns one expense.",
    Expense,
    object_result(Expense::name(), "The expense.", expense_example())
);

success_body!(
    pub(super) ExpenseListBody,
    "Body of a successful response that returns expenses.",
    Vec<Expense>,
    array_result(Expense::name(), "The expenses.", json!([expense_example()]))
);

/// Request body of `createExpense`.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExpenseCreate {
    /// Id of the new expense, made by the client. A UUID in its 36-character form.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9101")
    )]
    id: String,
    /// The outlet the cost belongs to, one the user works in. Null is a cost of the whole business, which needs a user who works in all outlets.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")
    )]
    outlet_id: Option<String>,
    /// The date the cost counts on, written `YYYY-MM-DD`. A past or a future one.
    #[schema(format = Date, examples("2026-12-01"))]
    business_date: String,
    #[schema(inline)]
    kind: ExpenseKind,
    /// Rupiah.
    #[schema(format = Int64, minimum = 1, maximum = 10_000_000_000_000_i64, examples(2_000_000))]
    amount: i64,
    /// 1 to 200 characters, no blank at either end and no control character. Needed when `kind` is `other`. Null counts as absent.
    #[schema(min_length = 1, max_length = 200, examples("Rent of December"))]
    note: Option<String>,
}

/// Query of `listExpenses`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct ExpenseListQuery {
    /// The first date to list, included. Absent has no lower bound.
    #[param(format = Date, example = "2026-12-01")]
    business_date_from: Option<String>,
    /// The last date to list, included. Absent has no upper bound.
    #[param(format = Date, example = "2026-12-31")]
    business_date_to: Option<String>,
    /// Only the costs of this outlet. Absent lists every outlet the user works in, and the costs of the whole business for a user who works in all outlets.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0")]
    outlet_id: Option<String>,
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many expenses a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
    /// `businessDate` or `-businessDate`. Default `-businessDate`. Expenses of one date come in the order of `id`.
    #[param(example = "-businessDate")]
    sort: Option<String>,
}

response_type!(
    ExpenseMissing,
    ApiError::ExpenseNotFound,
    "The expense does not exist, belongs to another tenant, or is outside the outlets the user works in (`E-600005`)."
);

impl CreateHash for expense::Model {
    fn create_hash(&self) -> Option<&[u8]> {
        Some(&self.create_hash)
    }
}

impl TryFrom<expense::Model> for Expense {
    type Error = ApiError;

    fn try_from(row: expense::Model) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.id.to_string(),
            outlet_id: row.outlet_id.map(|id| id.to_string()),
            business_date: row.business_date.to_string(),
            kind: stored_name("expense kind", &row.kind)?,
            amount: row.amount,
            note: row.note,
            created_at: utc_text(row.created_at),
        })
    }
}

// A cost as the audit log keeps it, which is also what a repeat of its create must match.
fn values(
    outlet_id: Option<Uuid>,
    business_date: &str,
    kind: &str,
    amount: i64,
    note: Option<&str>,
) -> Value {
    json!({
        "outletId": outlet_id.map(|id| id.to_string()),
        "businessDate": business_date,
        "kind": kind,
        "amount": amount,
        "note": note,
    })
}

#[utoipa::path(
    get,
    path = "/expenses",
    operation_id = "listExpenses",
    tag = super::EXPENSES_TAG,
    summary = "List the costs that were not paid from the drawer",
    description = "Returns one page of the costs entered in the back office. It needs `expenses.manage`. A user who works in some outlets gets the costs of those outlets and none of the whole business. An `outletId` lists that outlet only, and one the user does not work in, an unknown one included, answers 403 `E-180002`. The date filters bound `businessDate` and include both days, with no limit on the range. `businessDateFrom` after `businessDateTo`, a date that is not written `YYYY-MM-DD` or does not exist, and a `sort` that is not listed answer 400 `E-100008`. The order is `sort`, then `id`. It works when the tenant is `read_only`.",
    params(ExpenseListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of expenses.", body = ExpenseListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletReadRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_expenses(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<ExpenseListQuery>, Response>,
) -> Result<Json<ExpenseListBody>, Response> {
    principal.require(Permission::ExpensesManage)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;
    let sort = SortBy::parse(
        Some(query.sort.as_deref().unwrap_or("-businessDate")),
        ("businessDate", expense::Column::BusinessDate),
        &[],
    )?;
    let outlet_id = uuid_param(query.outlet_id.as_deref(), "outletId")?;
    let from = query.business_date_from.as_deref();
    let to = query.business_date_to.as_deref();
    if let (Some(from), Some(to)) = (from, to) {
        check_order(from, to)?;
    }
    let session = &principal.session;
    let mut select =
        expense::Entity::find().filter(session.outlet_filter(expense::Column::OutletId));
    if let Some(from) = from {
        let from = date_bound(from, "businessDateFrom")?;
        select = select.filter(Expr::col(expense::Column::BusinessDate).gte(from));
    }
    if let Some(to) = to {
        let to = date_bound(to, "businessDateTo")?;
        select = select.filter(Expr::col(expense::Column::BusinessDate).lte(to));
    }
    if let Some(outlet_id) = outlet_id {
        in_scope(session, outlet_id)?;
        select = select.filter(expense::Column::OutletId.eq(outlet_id));
    }
    let select = sort.apply(select, &[expense::Column::Id]);

    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    let (rows, total) = paging.fetch(&tx, select).await?;
    tx.commit().await.map_err(database_error)?;
    let expenses = rows
        .into_iter()
        .map(Expense::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(ExpenseListBody::new(expenses, paging.meta(total))))
}

#[utoipa::path(
    post,
    path = "/expenses",
    operation_id = "createExpense",
    tag = super::EXPENSES_TAG,
    summary = "Enter a cost that was not paid from the drawer",
    description = "Stores a cost with the `id` the client made, such as rent or wages sent by transfer. It needs `expenses.manage`. A cost paid from the drawer is a cash record of its shift and is not entered here. An outlet the user does not work in, an unknown one included, and a null `outletId` from a user who works in some outlets answer 403 `E-180002`. An archived outlet is accepted. A repeat of the same `id` with the same values answers 200 with the stored cost and changes nothing, and the same `id` with other values answers 409 `E-100009`. A cost is never edited: delete it and enter it again. The write is recorded as `expense.create`.",
    request_body(
        content = ExpenseCreate,
        description = "The new expense.",
        example = json!({
            "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9101",
            "outletId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0",
            "businessDate": "2026-12-01",
            "kind": "rent",
            "amount": 2_000_000,
            "note": "Rent of December",
        }),
    ),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = CREATED, description = "The expense is stored.", body = ExpenseBody),
        (status = OK, description = "The `id` and the values repeat an earlier create, so the stored expense is returned and nothing changed.", body = ExpenseBody),
        (status = BAD_REQUEST, response = inline(InvalidBodyRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(OutletSettingWriteRefused)),
        (status = CONFLICT, response = inline(IdConflictRefused)),
        (status = PAYLOAD_TOO_LARGE, response = PayloadTooLarge),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn create_expense(
    principal: Principal,
    State(database): State<Database>,
    body: Result<ApiJson<ExpenseCreate>, Response>,
) -> Result<(StatusCode, Json<ExpenseBody>), Response> {
    principal.require(Permission::ExpensesManage)?;
    let ApiJson(body) = body?;
    let id = body_uuid(&body.id, "id")?;
    let outlet_id = body
        .outlet_id
        .as_deref()
        .map(|raw| body_uuid(raw, "outletId"))
        .transpose()?;
    let business_date = body_date(&body.business_date, "businessDate")?;
    if !(1..=MAX_AMOUNT).contains(&body.amount) {
        return Err(invalid_field(
            "amount",
            format!("`amount` is from 1 to {MAX_AMOUNT}."),
        ));
    }
    let note = optional_text(body.note, "note", NOTE_MAX)?;
    if matches!(body.kind, ExpenseKind::Other) && note.is_none() {
        return Err(invalid_field(
            "note",
            "`note` is needed when `kind` is `other`.".to_owned(),
        ));
    }
    match outlet_id {
        Some(outlet_id) => in_scope(&principal.session, outlet_id)?,
        None => principal.require_all_outlets()?,
    }

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    let values = values(
        outlet_id,
        &body.business_date,
        body.kind.name(),
        body.amount,
        note.as_deref(),
    );
    let hash = create::hash(&values);
    let row = expense::ActiveModel {
        tenant_id: Set(tx.tenant_id()),
        id: Set(id),
        outlet_id: Set(outlet_id),
        business_date: Set(business_date),
        kind: Set(body.kind.name().to_owned()),
        amount: Set(body.amount),
        note: Set(note),
        create_hash: Set(hash.clone()),
        ..Default::default()
    };
    let (status, row) = match create::insert::<expense::Entity>(&tx, id, row, &hash).await? {
        Created::New(row) => {
            audit::record(
                &tx,
                Actor::Staff(principal.session.staff_id),
                "expense.create",
                "expense",
                id,
                None,
                Some(values),
            )
            .await
            .map_err(database_error)?;
            (StatusCode::CREATED, row)
        }
        Created::Repeat(row) => (StatusCode::OK, row),
    };
    tx.commit().await.map_err(database_error)?;
    Ok((
        status,
        Json(ExpenseBody::new(row.try_into()?, Meta::default())),
    ))
}

#[utoipa::path(
    delete,
    path = "/expenses/{expenseId}",
    operation_id = "deleteExpense",
    tag = super::EXPENSES_TAG,
    summary = "Delete a cost that was entered wrongly",
    description = "Deletes a cost for good. It needs `expenses.manage`. A cost that does not exist, belongs to another tenant, or is outside the outlets the user works in answers 404 `E-600005`, so a repeat does too. A cost of the whole business is outside them for a user who works in some outlets. The write is recorded as `expense.delete` with the values of the cost.",
    params(("expenseId" = String, Path, format = "uuid", description = "The expense.", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b9101")),
    security(("session" = [], "csrf" = [])),
    responses(
        (status = OK, description = "The expense is deleted.", body = EmptySuccessBody, example = EmptySuccessBody::ok),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(WriteRefused)),
        (status = NOT_FOUND, response = inline(ExpenseMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn delete_expense(
    principal: Principal,
    State(database): State<Database>,
    Path(expense_id): Path<String>,
) -> Result<Json<EmptySuccessBody>, Response> {
    principal.require(Permission::ExpensesManage)?;
    let expense_id = path_uuid(&expense_id, "expenseId")?;
    let session = &principal.session;
    let tx = TenantTx::begin(&database, session.tenant_id)
        .await
        .map_err(database_error)?;
    ensure_writable(&tx).await?;
    // One statement, because a row lock needs an update grant, which the app role does not have.
    let row = expense::Entity::delete_many()
        .filter(expense::Column::TenantId.eq(session.tenant_id))
        .filter(expense::Column::Id.eq(expense_id))
        .filter(session.outlet_filter(expense::Column::OutletId))
        .exec_with_returning(&tx)
        .await
        .map_err(database_error)?
        .pop()
        .ok_or(ApiError::ExpenseNotFound)?;
    audit::record(
        &tx,
        Actor::Staff(session.staff_id),
        "expense.delete",
        "expense",
        expense_id,
        Some(values(
            row.outlet_id,
            &row.business_date.to_string(),
            &row.kind,
            row.amount,
            row.note.as_deref(),
        )),
        None,
    )
    .await
    .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    Ok(Json(EmptySuccessBody::ok()))
}
