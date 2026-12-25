// Whom the log of Lumio staff can be filtered by (`docs/contract/platform.md`). `listPlatformStaff`
// cannot say it: it belongs to the Owner role and leaves out everybody who was removed.

use axum::{Json, response::Response};
use sea_orm::{DbBackend, FromQueryResult, Statement, prelude::Uuid};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::{IntoParams, ToSchema};

use super::{ConsoleMissing, ReadRefused, principal::PlatformPrincipal};
use crate::{
    api::{
        envelope::{array_result, success_body},
        error::{DatabaseUnavailable, Internal, InvalidQueryRequest, NotSignedIn, database_error},
        paging::Paging,
        query::ApiQuery,
    },
    platform::{Console, permission::PlatformPermission},
};

/// An account that has an entry in the log of Lumio staff.
#[derive(Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformAuditActor {
    /// The account, for `actorStaffId` of `listPlatformAuditEntries`.
    #[schema(
        format = "uuid",
        pattern = "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        examples("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01")
    )]
    staff_id: String,
    /// The name the account has now. For a removed account, the name in its newest entry.
    #[schema(min_length = 1, max_length = 100, examples("Rina"))]
    name: String,
    /// True when the account was removed. Its entries stay.
    #[schema(examples(false))]
    is_removed: bool,
}

success_body!(
    pub(super) PlatformAuditActorListBody,
    "Body of a successful response that returns a page of the accounts in the log of Lumio staff.",
    Vec<PlatformAuditActor>,
    array_result(
        PlatformAuditActor::name(),
        "The accounts of the page.",
        json!([{
            "staffId": "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d01",
            "name": "Rina",
            "isRemoved": false,
        }])
    )
);

/// Query of `listPlatformAuditActors`.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlatformAuditActorListQuery {
    /// The page, counted from 1. Default 1.
    #[param(minimum = 1, example = 1)]
    page: Option<u64>,
    /// How many accounts a page holds, 1 to 200. Default 50.
    #[param(minimum = 1, maximum = 200, example = 50)]
    page_size: Option<u64>,
}

#[derive(FromQueryResult)]
struct Row {
    staff_id: Uuid,
    name: String,
    is_removed: bool,
}

// The log is read whole whatever the page is, so this runs once and the page is cut from its few
// rows. It groups the entries by account and name first, because sorting all of them by time to
// find the newest name costs several times as much.
const ACTORS: &str = "
    select newest.staff_id, coalesce(staff.name, newest.actor)::text as name,
        staff.id is null as is_removed
    from (
        select distinct on (staff_id) staff_id, actor
        from platform_audit
        where staff_id is not null
        group by staff_id, actor
        order by staff_id, max(at) desc
    ) newest
    left join platform_staff staff on staff.id = newest.staff_id
    order by lower(coalesce(staff.name, newest.actor)), newest.staff_id";

#[utoipa::path(
    get,
    path = "/platform/audit-actors",
    operation_id = "listPlatformAuditActors",
    tag = crate::api::PLATFORM_TAG,
    summary = "List who is in the log of Lumio staff",
    description = "Returns one page of the accounts that have an entry in the log, by name ignoring letter case and then by `staffId`. It gives the values for the filter by person of `listPlatformAuditEntries` and needs the same permissions, `audit.view` and `invoices.view` together. A removed account is listed for as long as the log holds an entry of it. An entry without an account, such as the one of a server command, adds nobody.",
    params(PlatformAuditActorListQuery),
    security(("platformSession" = [])),
    responses(
        (status = OK, description = "A page of accounts.", body = PlatformAuditActorListBody),
        (status = BAD_REQUEST, response = inline(InvalidQueryRequest)),
        (status = UNAUTHORIZED, response = NotSignedIn),
        (status = FORBIDDEN, response = inline(ReadRefused)),
        (status = NOT_FOUND, response = inline(ConsoleMissing)),
        (status = INTERNAL_SERVER_ERROR, response = Internal),
        (status = SERVICE_UNAVAILABLE, response = DatabaseUnavailable),
    ),
)]
pub(super) async fn list_platform_audit_actors(
    console: Console,
    principal: PlatformPrincipal,
    query: Result<ApiQuery<PlatformAuditActorListQuery>, Response>,
) -> Result<Json<PlatformAuditActorListBody>, Response> {
    principal.require(PlatformPermission::InvoicesView)?;
    principal.require(PlatformPermission::AuditView)?;
    let ApiQuery(query) = query?;
    let paging = Paging::new(query.page, query.page_size)?;

    let tx = console.database.begin().await.map_err(database_error)?;
    let rows = Row::find_by_statement(Statement::from_string(DbBackend::Postgres, ACTORS))
        .all(&tx)
        .await
        .map_err(database_error)?;
    tx.commit().await.map_err(database_error)?;
    let (page, total) = paging.slice(&rows);
    let actors = page
        .iter()
        .map(|row| PlatformAuditActor {
            staff_id: row.staff_id.to_string(),
            name: row.name.clone(),
            is_removed: row.is_removed,
        })
        .collect();
    Ok(Json(PlatformAuditActorListBody::new(
        actors,
        paging.meta(total),
    )))
}
