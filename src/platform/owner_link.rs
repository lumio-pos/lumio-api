use std::ops::RangeInclusive;

use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, prelude::Uuid};
use serde_json::json;
use thiserror::Error;

use super::{
    audit::{self, Actor},
    setup_link::{self, SetupLinkError},
};
use crate::{
    api::utc_text,
    config::WebOrigin,
    db::{DatabaseUrl, operator::APPLICATION_NAME, operator_pool, platform::PlatformDatabase},
    display_name,
    identity::Email,
};

const NAME_LEN: RangeInclusive<usize> = 1..=100;

/// The input of `lumio-admin owner-link`, checked without a connection. A failure names the field
/// and never repeats the value. It has no `Debug`, so no log line can print the email.
pub struct OwnerLink {
    email: Email,
    name: String,
    staff: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidOwnerLink {
    #[error("the email must be an address such as name@example.com")]
    Email,
    #[error("the name must be 1 to 100 printable characters")]
    Name,
    #[error("the staff name must be 1 to 100 printable characters")]
    Staff,
}

impl OwnerLink {
    /// `email` and `name` are those of the Owner, and `staff` is the person who runs the command.
    /// The names follow the `display_name` rules: no blank at either end and no control character.
    pub fn new(email: &str, name: &str, staff: &str) -> Result<Self, InvalidOwnerLink> {
        let email = Email::parse(email).ok_or(InvalidOwnerLink::Email)?;
        if !display_name::is_valid(name, NAME_LEN) {
            return Err(InvalidOwnerLink::Name);
        }
        if !display_name::is_valid(staff, NAME_LEN) {
            return Err(InvalidOwnerLink::Staff);
        }
        Ok(Self {
            email,
            name: name.to_owned(),
            staff: staff.to_owned(),
        })
    }
}

/// The link, which is a credential, and when it ends, as the API writes a time (UTC, with
/// milliseconds). It has no `Debug`, so no log line can print the link.
pub struct CreatedOwnerLink {
    pub url: String,
    pub expires_at: String,
}

#[derive(Debug, Error)]
pub enum OwnerLinkError {
    // The pool tries again until its timeout and then says only that. A URL for the wrong role ends
    // here too, so the text names the right one.
    #[error("no connection to the database as lumio_operator: {0}")]
    NoConnection(DbErr),
    #[error("database error: {0}")]
    Database(#[from] DbErr),
    #[error(transparent)]
    SetupLink(#[from] SetupLinkError),
}

/// Gives the person with the email the Owner role, whether the account exists or not, ends every
/// access they had and makes one new set-up link, in one transaction. `database_url` is the URL of
/// `lumio_operator`: a URL for a role that can bypass row-level security gets no connection.
pub async fn create_owner_link(
    database_url: &DatabaseUrl,
    console_origin: &WebOrigin,
    request: &OwnerLink,
) -> Result<CreatedOwnerLink, OwnerLinkError> {
    let database = PlatformDatabase::new(operator_pool(database_url, APPLICATION_NAME));
    let tx = database
        .begin()
        .await
        .map_err(OwnerLinkError::NoConnection)?;
    let staff_id = save_owner(&tx, request).await?;
    let link = setup_link::replace(&tx, staff_id).await?;
    let actor = Actor {
        name: &request.staff,
        staff_id: None,
    };
    let details = json!({
        "staffId": staff_id.to_string(),
        "name": request.name,
        "email": request.email.as_str(),
    });
    audit::record(&tx, actor, "staff.owner_link", Some(details)).await?;
    tx.commit().await?;
    Ok(CreatedOwnerLink {
        url: setup_link::url(console_origin, &link.token),
        expires_at: utc_text(link.expires_at),
    })
}

// Leaves the row of the person locked, which `setup_link::replace` needs.
async fn save_owner(tx: &impl ConnectionTrait, request: &OwnerLink) -> Result<Uuid, DbErr> {
    // Whoever changes who is an Owner takes this lock first, so two such changes never cross.
    tx.execute_unprepared("select from platform_role where is_owner for no key update")
        .await?;
    tx.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "insert into platform_staff (email, name, role_id)
         select $1, $2, id from platform_role where is_owner
         on conflict (email) do update set name = excluded.name, role_id = excluded.role_id
         returning id",
        [request.email.as_str().into(), request.name.as_str().into()],
    ))
    .await?
    .ok_or_else(|| DbErr::RecordNotFound("there is no Owner role".to_owned()))?
    .try_get_by_index(0)
}
