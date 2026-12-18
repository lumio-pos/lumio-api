// Each test binary uses a part of this module.
#![allow(dead_code)]

use std::num::NonZeroU32;

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use lumio_api::{
    WebOrigin,
    db::{self, Database, DatabaseUrl},
};
use serde_json::Value;
use sqlx::{Connection, PgConnection, PgPool};
use testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor, wait::LogWaitStrategy},
    runners::AsyncRunner,
};
use tower::ServiceExt;

pub const WEB_ORIGIN: &str = "https://app.lumio.test";
const POSTGRES_TAG: &str = "18.7";

// The pool is lazy, so only a readiness request tries to connect, and port 1 refuses it.
pub fn unreachable_database() -> Database {
    let url = "postgres://lumio_app@127.0.0.1:1/lumio".parse().unwrap();
    Database::new(db::pool(&url, NonZeroU32::MIN))
}

pub fn app(database: Database) -> Router {
    lumio_api::app(database, WebOrigin::parse(WEB_ORIGIN).unwrap())
}

pub struct Reply {
    pub status: StatusCode,
    pub body: Value,
}

impl Reply {
    // The code of the first entry of `errors`, or None on a success.
    pub fn error_code(&self) -> Option<&str> {
        self.body["errors"][0]["code"].as_str()
    }
}

pub async fn post_json(app: &Router, path: &str, body: Value) -> Reply {
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    Reply {
        status,
        body: serde_json::from_slice(&bytes).unwrap(),
    }
}

// One container per test: each test gets a fresh schema, and the container is removed when its
// TestDb drops, which a static container shared by all tests never is.
pub struct TestDb {
    _container: ContainerAsync<GenericImage>,
    host: String,
    port: u16,
}

impl TestDb {
    pub async fn start() -> Self {
        let container = GenericImage::new("postgres", POSTGRES_TAG)
            .with_exposed_port(5432.tcp())
            // Once and on stderr: the image's temporary init server logs the same line on stdout.
            .with_wait_for(WaitFor::log(LogWaitStrategy::stderr(
                "database system is ready to accept connections",
            )))
            .with_env_var("POSTGRES_HOST_AUTH_METHOD", "trust")
            .with_env_var("POSTGRES_DB", "lumio")
            .start()
            .await
            .unwrap();
        let test_db = Self {
            host: container.get_host().await.unwrap().to_string(),
            port: container.get_host_port_ipv4(5432.tcp()).await.unwrap(),
            _container: container,
        };
        let mut superuser = test_db.connect("postgres").await;
        sqlx::raw_sql(include_str!("../../db/bootstrap.sql"))
            .execute(&mut superuser)
            .await
            .unwrap();
        db::migrate(&test_db.url("lumio_owner")).await.unwrap();
        test_db
    }

    fn connection_string(&self, role: &str) -> String {
        format!("postgres://{role}@{}:{}/lumio", self.host, self.port)
    }

    pub fn url(&self, role: &str) -> DatabaseUrl {
        self.connection_string(role).parse().unwrap()
    }

    pub async fn connect(&self, role: &str) -> PgConnection {
        PgConnection::connect(&self.connection_string(role))
            .await
            .unwrap()
    }

    pub fn app_pool(&self, max_connections: u32) -> PgPool {
        db::pool(
            &self.url("lumio_app"),
            NonZeroU32::new(max_connections).unwrap(),
        )
    }

    // Roomy enough that a test may hold several transactions at once.
    pub fn database(&self) -> Database {
        Database::new(self.app_pool(6))
    }
}
