use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use serde_json::Value;
use tower::ServiceExt;

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

async fn send(request: Request<Body>) -> Reply {
    let response = lumio_api::app().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    Reply {
        status,
        headers,
        body,
    }
}

async fn get(path: &str) -> Reply {
    send(Request::get(path).body(Body::empty()).unwrap()).await
}

fn assert_json_error(reply: &Reply, status: StatusCode, code: &str) {
    assert_eq!(reply.status, status);
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/json");
    let body = reply.json();
    assert_eq!(body["code"], code);
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
}

#[tokio::test]
async fn liveness_answers_204_without_body() {
    let reply = get("/health/live").await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert!(reply.body.is_empty());
}

#[tokio::test]
async fn request_id_is_generated_when_the_client_sends_none() {
    let first = get("/health/live").await;
    let second = get("/health/live").await;
    let first_id = first.headers["x-request-id"].to_str().unwrap();
    let second_id = second.headers["x-request-id"].to_str().unwrap();
    assert!(!first_id.is_empty());
    assert_ne!(first_id, second_id);
}

#[tokio::test]
async fn request_id_from_the_client_is_echoed() {
    let request = Request::get("/health/live")
        .header("x-request-id", "till-7-0042")
        .body(Body::empty())
        .unwrap();
    let reply = send(request).await;
    assert_eq!(reply.headers["x-request-id"], "till-7-0042");
}

#[tokio::test]
async fn request_id_from_the_client_is_replaced_when_unusable() {
    for unusable in ["", "a b", &"x".repeat(65)] {
        let request = Request::get("/health/live")
            .header("x-request-id", unusable)
            .body(Body::empty())
            .unwrap();
        let reply = send(request).await;
        let echoed = reply.headers["x-request-id"].to_str().unwrap();
        assert_ne!(echoed, unusable);
        assert_eq!(echoed.len(), 36, "not a generated UUID: {echoed:?}");
    }
}

#[tokio::test]
async fn unknown_path_gets_json_404_with_request_id() {
    let reply = get("/no/such/route").await;
    assert_json_error(&reply, StatusCode::NOT_FOUND, "not_found");
    assert!(reply.headers.contains_key("x-request-id"));
}

#[tokio::test]
async fn wrong_method_gets_json_405_with_allow_header() {
    let request = Request::builder()
        .method(Method::POST)
        .uri("/health/live")
        .body(Body::empty())
        .unwrap();
    let reply = send(request).await;
    assert_json_error(&reply, StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    assert!(
        reply.headers[header::ALLOW]
            .to_str()
            .unwrap()
            .contains("GET")
    );
}
