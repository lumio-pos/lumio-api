use axum::{Json, extract::State, response::Response};
use sea_orm::{
    ColumnTrait, ConnectionTrait, DbBackend, DbErr, EntityTrait, ExprTrait, FromQueryResult, Order,
    QueryFilter, QuerySelect, Statement,
    prelude::{TimeDateTimeWithTimeZone, Uuid},
    sea_query::{Alias, Expr, SimpleExpr},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::{
    IntoParams, ToSchema,
    openapi::{ObjectBuilder, Schema, Type, schema::SchemaType},
};

use super::{
    cursor::{Cursor, CursorPaging},
    envelope::{array_result, success_body},
    error::{
        ApiError, DatabaseUnavailable, Internal, InvalidQueryOrCursorRequest, NotSignedIn,
        PermissionRefused, database_error, invalid_query,
    },
    fields::{path_uuid, text_param},
    principal::Principal,
    query::ApiQuery,
    subscription::utc_text,
};
use crate::{
    db::{Database, TenantTx, entity::audit_event},
    permission::Permission,
};

/// One entry of the audit log of the tenant. The log is written and never edited or deleted.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuditEvent {
    /// Entry id.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb0")
    )]
    id: String,
    /// When the write happened.
    #[schema(format = DateTime, examples("2026-12-19T09:00:00.000Z"))]
    at: String,
    /// The staff member who acted. Null when only a device is named.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f")
    )]
    actor_staff_id: Option<String>,
    /// The device the call came from. Null for a back-office call. At least one of the two actor fields is set.
    #[schema(
        required = true,
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca3")
    )]
    actor_device_id: Option<String>,
    /// What happened, as `<entityType>.<verb>`, except that `item_photo.upload` and `item_photo.delete` have the entity type `item`, and `stock_adjustment.create` and `waste_entry.create` have `stock_movement`. `staff.lock` says that a till reported a locked PIN, or that wrong PINs in `createRefund` locked one for good: `entityType` is `staff`, `entityId` the locked profile, `actorDeviceId` the till, `actorStaffId` and `before` null, and `after` `{"event": "timed_lock" or "hard_lock", "applied": true or false}`. `applied` is true only when the entry locked the profile for good, so it is false for every `timed_lock` and for a report that changed nothing. `at` is when the server received the report or locked the profile.
    #[schema(examples("role.update"))]
    action: String,
    /// The kind of record, in snake_case.
    #[schema(examples("role"))]
    entity_type: String,
    /// The record.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")
    )]
    entity_id: String,
    #[schema(required = true, schema_with = before)]
    before: Option<Value>,
    #[schema(required = true, schema_with = after)]
    after: Option<Value>,
}

fn changed_fields(description: &'static str, example: Value) -> Schema {
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::Object, Type::Null]))
        .description(Some(description))
        .examples([example])
        .into()
}

fn before() -> Schema {
    changed_fields(
        "The fields the write changed, as they were, keyed by their names in the API. Null when the entry holds no earlier values, as for a create.",
        json!({"name": "Cashier"}),
    )
}

fn after() -> Schema {
    changed_fields(
        "The fields the write changed, as they are, keyed by their names in the API. Null when the entry holds no new values, as for a delete.",
        json!({"name": "Senior cashier"}),
    )
}

fn audit_event_example() -> Value {
    json!({
        "id": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb0",
        "at": "2026-12-19T09:00:00.000Z",
        "actorStaffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f",
        "actorDeviceId": null,
        "action": "role.update",
        "entityType": "role",
        "entityId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1",
        "before": {"name": "Cashier"},
        "after": {"name": "Senior cashier"},
    })
}

success_body!(
    pub(super) AuditEventListBody,
    "Body of a successful response that returns a page of audit entries.",
    Vec<AuditEvent>,
    array_result(
        AuditEvent::name(),
        "The audit entries of the page, newest first.",
        json!([audit_event_example()])
    )
);

/// Query of `listAuditEvents`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct AuditEventListQuery {
    /// Where the page starts: the `meta.nextCursor` of the previous page, sent unchanged. Absent starts at the newest entry.
    #[param(example = "1797674400000000~0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb0")]
    cursor: Option<String>,
    /// How many entries a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    limit: Option<u64>,
    /// Only entries at or after this instant, written as an RFC 3339 date-time with its zone.
    #[param(format = DateTime, example = "2026-12-19T00:00:00Z")]
    from: Option<String>,
    /// Only entries before this instant, written as an RFC 3339 date-time with its zone.
    #[param(format = DateTime, example = "2026-12-20T00:00:00Z")]
    to: Option<String>,
    /// Only entries of these kinds of record: one kind, or up to 10 separated by commas.
    #[param(example = "role,staff")]
    entity_type: Option<String>,
    /// Only entries of this record.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8cb1")]
    entity_id: Option<String>,
    /// Only entries of this staff member.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9f")]
    actor_staff_id: Option<String>,
    /// Only entries of calls from this device.
    #[param(format = "uuid", example = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca3")]
    actor_device_id: Option<String>,
    /// Only entries of this action, such as `role.update`.
    #[param(example = "role.update")]
    action: Option<String>,
    /// Leaves out the entries of this action, such as `sale.create`.
    #[param(example = "sale.create")]
    exclude_action: Option<String>,
}

// The most kinds `entityType` takes.
const ENTITY_TYPES_MAX: usize = 10;

// What a page reads. `before` and `after` come as text, which `entity::audit_event` explains.
#[derive(FromQueryResult)]
struct Row {
    id: Uuid,
    at: TimeDateTimeWithTimeZone,
    actor_staff_id: Option<Uuid>,
    actor_device_id: Option<Uuid>,
    action: String,
    entity_type: String,
    entity_id: Uuid,
    before: Option<String>,
    after: Option<String>,
}

pub(super) fn json_of(text: Option<String>) -> Result<Option<Value>, ApiError> {
    text.map(|text| {
        serde_json::from_str(&text).map_err(|error| {
            tracing::error!(%error, "an audit entry holds JSON that does not parse");
            ApiError::Internal
        })
    })
    .transpose()
}

impl TryFrom<Row> for AuditEvent {
    type Error = ApiError;

    fn try_from(row: Row) -> Result<Self, ApiError> {
        Ok(Self {
            id: row.id.to_string(),
            at: utc_text(row.at),
            actor_staff_id: row.actor_staff_id.map(|id| id.to_string()),
            actor_device_id: row.actor_device_id.map(|id| id.to_string()),
            action: row.action,
            entity_type: row.entity_type,
            entity_id: row.entity_id.to_string(),
            before: json_of(row.before)?,
            after: json_of(row.after)?,
        })
    }
}

// PostgreSQL's cast also takes a date with no zone, which it would read in the zone of the
// session, and words such as `now`. Digits stand for themselves in the shape that is compared.
fn is_date_time(text: &str) -> bool {
    let shape: String = text
        .chars()
        .map(|c| if c.is_ascii_digit() { '9' } else { c })
        .collect();
    let Some(rest) = shape.strip_prefix("9999-99-99T99:99:99") else {
        return false;
    };
    let rest = match rest.strip_prefix('.') {
        Some(fraction) => match fraction.strip_prefix('9') {
            Some(digits) => digits.trim_start_matches('9'),
            None => return false,
        },
        None => rest,
    };
    rest == "Z" || (rest.len() == 6 && rest.starts_with(['+', '-']) && rest[1..] == *"99:99")
}

fn instant_bound(text: &str, field: &'static str) -> Result<SimpleExpr, Response> {
    if is_date_time(text) {
        Ok(Expr::value(text.to_owned()).cast_as(Alias::new("timestamptz")))
    } else {
        Err(invalid_query(
            field,
            format!(
                "`{field}` is an RFC 3339 date-time with its zone, such as `2026-12-19T09:00:00Z`."
            ),
        ))
    }
}

// A value of the right shape that no instant has, such as month 13, fails the list statement in
// the database. PostgreSQL's own rules decide, because a copy of them in the code would be wrong at
// the edges, such as `T24:00:00Z`, which it accepts. The check is its own statement so that the
// list statement does not fail on a time. The other text filters are checked before the
// transaction, so the list statement fails only for a fault of the server.
async fn check_instants(
    tx: &TenantTx,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<(), Response> {
    let row = tx
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "select coalesce(pg_input_is_valid($1::text, 'timestamptz'), true) as from_ok,
                    coalesce(pg_input_is_valid($2::text, 'timestamptz'), true) as to_ok",
            [from.map(str::to_owned).into(), to.map(str::to_owned).into()],
        ))
        .await
        .map_err(database_error)?
        .ok_or_else(|| database_error(DbErr::RecordNotFound("validity check".to_owned())))?;
    for (field, column) in [("from", "from_ok"), ("to", "to_ok")] {
        if !row.try_get::<bool>("", column).map_err(database_error)? {
            return Err(invalid_query(
                field,
                format!("`{field}` is an instant that exists, such as `2026-12-19T09:00:00Z`."),
            ));
        }
    }
    Ok(())
}

#[utoipa::path(
    get,
    path = "/audit-events",
    operation_id = "listAuditEvents",
    tag = super::AUDIT_TAG,
    summary = "List the audit log of the tenant",
    description = "Returns one page of the audit entries of the whole tenant, newest first, by `at` and then `id`, so entries with the same time never skip or repeat across pages. It needs `audit.view`, which reads the entries of all outlets, whatever the outlets of the user. There is no `sort`. Each filter is an exact match, `from` and `to` bound `at`, and the filters combine with and. `entityType` takes up to 10 kinds separated by commas, and an empty part or more than 10 answer 400 `E-100008`. `excludeAction` leaves one action out. A malformed `cursor` answers 400 `E-100011`. The page holds no total: `meta.hasMore` says whether entries follow, and `meta.nextCursor` is the `cursor` of the next page.",
    params(AuditEventListQuery),
    security(("session" = [])),
    responses(
        (status = OK, description = "A page of audit entries.", body = AuditEventListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryOrCursorRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(PermissionRefused)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_audit_events(
    principal: Principal,
    State(database): State<Database>,
    query: Result<ApiQuery<AuditEventListQuery>, Response>,
) -> Result<Json<AuditEventListBody>, Response> {
    principal.require(Permission::AuditView)?;
    let ApiQuery(query) = query?;
    let paging = CursorPaging::new(query.cursor.as_deref(), query.limit)?;

    let mut select = audit_event::Entity::find()
        .column_as(Expr::cust("\"audit_event\".\"before\"::text"), "before")
        .column_as(Expr::cust("\"audit_event\".\"after\"::text"), "after");
    if let Some(from) = &query.from {
        select =
            select.filter(Expr::col(audit_event::Column::At).gte(instant_bound(from, "from")?));
    }
    if let Some(to) = &query.to {
        select = select.filter(Expr::col(audit_event::Column::At).lt(instant_bound(to, "to")?));
    }
    if let Some(entity_type) = text_param(query.entity_type.as_deref(), "entityType")? {
        let kinds: Vec<&str> = entity_type.split(',').collect();
        if kinds.len() > ENTITY_TYPES_MAX || kinds.contains(&"") {
            return Err(invalid_query(
                "entityType",
                format!("`entityType` is 1 to {ENTITY_TYPES_MAX} kinds separated by commas."),
            ));
        }
        select = select.filter(audit_event::Column::EntityType.is_in(kinds));
    }
    if let Some(entity_id) = &query.entity_id {
        select = select.filter(audit_event::Column::EntityId.eq(path_uuid(entity_id, "entityId")?));
    }
    if let Some(actor) = &query.actor_staff_id {
        select =
            select.filter(audit_event::Column::ActorStaffId.eq(path_uuid(actor, "actorStaffId")?));
    }
    if let Some(actor) = &query.actor_device_id {
        select = select
            .filter(audit_event::Column::ActorDeviceId.eq(path_uuid(actor, "actorDeviceId")?));
    }
    if let Some(action) = text_param(query.action.as_deref(), "action")? {
        select = select.filter(audit_event::Column::Action.eq(action));
    }
    if let Some(action) = text_param(query.exclude_action.as_deref(), "excludeAction")? {
        select = select.filter(audit_event::Column::Action.ne(action));
    }
    let select = paging.page(
        select,
        Order::Desc,
        audit_event::Column::At,
        audit_event::Column::Id,
    );

    let tx = TenantTx::begin(&database, principal.session.tenant_id)
        .await
        .map_err(database_error)?;
    if query.from.is_some() || query.to.is_some() {
        check_instants(&tx, query.from.as_deref(), query.to.as_deref()).await?;
    }
    let mut rows = select
        .into_model::<Row>()
        .all(&tx)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    let meta = paging.finish(&mut rows, |row| Cursor::new(row.at, row.id));
    let events = rows
        .into_iter()
        .map(AuditEvent::try_from)
        .collect::<Result<_, _>>()?;
    Ok(Json(AuditEventListBody::new(events, meta)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_date_time_with_a_zone_is_a_date_time() {
        for text in [
            "2026-12-19T09:00:00Z",
            "2026-12-19T09:00:00.5Z",
            "2026-12-19T09:00:00.123456Z",
            "2026-12-19T09:00:00+07:00",
            "2026-12-19T09:00:00-03:30",
        ] {
            assert!(is_date_time(text), "{text}");
        }
        for text in [
            "",
            "now",
            "2026-12-19",
            "2026-12-19T09:00:00",
            "2026-12-19 09:00:00Z",
            "2026-12-19T09:00:00.Z",
            "2026-12-19T09:00:00z",
            "2026-12-19T09:00:00+0700",
            "2026-12-19T09:00:00+07",
            "2026-12-19T09:00:00Z ",
            "2026-12-19T09:00:00Zé",
        ] {
            assert!(!is_date_time(text), "{text}");
        }
    }
}
