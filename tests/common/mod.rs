use std::num::NonZeroU32;

use axum::Router;
use lumio_api::{
    WebOrigin,
    db::{self, Database},
};

pub const WEB_ORIGIN: &str = "https://app.lumio.test";

// The pool is lazy, so only a readiness request tries to connect, and port 1 refuses it.
pub fn unreachable_database() -> Database {
    let url = "postgres://lumio_app@127.0.0.1:1/lumio".parse().unwrap();
    Database::new(db::pool(&url, NonZeroU32::MIN))
}

pub fn app(database: Database) -> Router {
    lumio_api::app(database, WebOrigin::parse(WEB_ORIGIN).unwrap())
}
