// A stand-in for Cloudflare's siteverify on loopback, so no test calls Cloudflare.

use std::time::Duration;

use axum::{Json, Router, extract::State, http::StatusCode};
use lumio_api::{Turnstile, TurnstileSecret};
use serde_json::Value;
use tokio::{net::TcpListener, sync::mpsc};

pub const SECRET: &str = "0x4AAAAAAA_test_secret_key";
pub const TOKEN: &str = "test-turnstile-token";

#[derive(Clone)]
struct StandIn {
    status: StatusCode,
    body: String,
    delay: Duration,
    received: mpsc::UnboundedSender<Value>,
}

async fn siteverify(
    State(stand_in): State<StandIn>,
    Json(body): Json<Value>,
) -> (StatusCode, String) {
    stand_in.received.send(body).unwrap();
    tokio::time::sleep(stand_in.delay).await;
    (stand_in.status, stand_in.body)
}

pub fn turnstile_at(endpoint: &str) -> Turnstile {
    Turnstile::new(endpoint, TurnstileSecret::parse(SECRET.to_owned()).unwrap()).unwrap()
}

// Answers every check with `status` and `body` after `delay`. Returns the check that asks it and
// the request bodies it gets.
pub async fn siteverify_stand_in(
    status: StatusCode,
    body: impl Into<String>,
    delay: Duration,
) -> (Turnstile, mpsc::UnboundedReceiver<Value>) {
    let (received, requests) = mpsc::unbounded_channel();
    let router = Router::new().fallback(siteverify).with_state(StandIn {
        status,
        body: body.into(),
        delay,
        received,
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/siteverify", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    (turnstile_at(&url), requests)
}
