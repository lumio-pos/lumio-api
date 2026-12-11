use std::{collections::HashSet, io::ErrorKind, num::NonZeroU32};

use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header},
};
use lumio_api::db::{self, Database};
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

// The pool is lazy, so only a readiness request tries to connect, and port 1 refuses it.
fn unreachable_database() -> Database {
    let url = "postgres://lumio_app@127.0.0.1:1/lumio".parse().unwrap();
    Database::new(db::pool(&url, NonZeroU32::MIN))
}

async fn send(request: Request<Body>) -> Reply {
    let response = lumio_api::app(unreachable_database())
        .oneshot(request)
        .await
        .unwrap();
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
async fn readiness_answers_the_documented_503_without_detail_when_the_database_is_down() {
    let reply = get("/health/ready").await;
    assert_json_error(
        &reply,
        StatusCode::SERVICE_UNAVAILABLE,
        "database_unavailable",
    );
    let body = String::from_utf8(reply.body.clone()).unwrap();
    for detail in ["127.0.0.1", "refused", "lumio_app"] {
        assert!(!body.contains(detail), "{body}");
    }
    let document = get("/openapi.json").await.json();
    assert_eq!(
        document["paths"]["/health/ready"]["get"]["responses"]["503"]["content"]["application/json"]
            ["example"],
        reply.json()
    );
}

#[tokio::test]
async fn connect_once_reports_why_the_database_cannot_be_reached() {
    let error = unreachable_database()
        .connect_once()
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(&error, sqlx::Error::Io(io) if io.kind() == ErrorKind::ConnectionRefused),
        "{error:?}"
    );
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
async fn only_the_first_request_id_header_is_checked() {
    let send_ids = |first: &str, second: &str| {
        send(
            Request::get("/health/live")
                .header("x-request-id", first)
                .header("x-request-id", second)
                .body(Body::empty())
                .unwrap(),
        )
    };
    let usable_first = send_ids("till-7-0042", "a b").await;
    assert_eq!(usable_first.headers["x-request-id"], "till-7-0042");
    let unusable_first = send_ids("a b", "till-7-0042").await;
    assert_eq!(unusable_first.headers["x-request-id"].len(), 36);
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

#[tokio::test]
async fn served_openapi_document_matches_committed_file() {
    let reply = get("/openapi.json").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/json");
    assert!(
        reply.body == include_str!("../openapi.json").trim_end().as_bytes(),
        "openapi.json is stale, regenerate it: cargo run --example openapi > openapi.json"
    );
}

const OPERATION_KEYS: [&str; 9] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace", "query",
];
const ERROR_BODY_REF: &str = "#/components/schemas/ErrorBody";

fn non_empty_str(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.trim().is_empty())
}

fn has_example(value: &Value) -> bool {
    value.get("example").is_some() || value.get("examples").is_some()
}

// Path items also hold parameters, summary, description and servers, which are not operations.
fn operations(document: &Value) -> Vec<(&str, &str, &Value)> {
    document["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, item)| {
            item.as_object()
                .unwrap()
                .iter()
                .filter(|(key, _)| OPERATION_KEYS.contains(&key.as_str()))
                .map(move |(method, operation)| (path.as_str(), method.as_str(), operation))
        })
        .collect()
}

fn resolve<'a>(document: &'a Value, node: &'a Value) -> &'a Value {
    match node["$ref"].as_str() {
        Some(reference) => document
            .pointer(reference.strip_prefix('#').unwrap())
            .unwrap_or_else(|| panic!("dangling reference {reference}")),
        None => node,
    }
}

fn assert_named_bodies(at: &str, body: &Value) {
    let content = body["content"].as_object();
    for media in content.into_iter().flatten().map(|(_, media)| media) {
        assert!(
            media["schema"]["$ref"].is_string(),
            "{at}: body is not a named schema"
        );
    }
}

#[tokio::test]
async fn every_operation_is_fully_documented() {
    let document = get("/openapi.json").await.json();
    let declared_tags: Vec<&str> = document["tags"]
        .as_array()
        .unwrap()
        .iter()
        .inspect(|tag| {
            assert!(
                non_empty_str(&tag["description"]),
                "tag {tag} has no description"
            )
        })
        .map(|tag| tag["name"].as_str().unwrap())
        .collect();

    let mut operation_ids = HashSet::new();
    for (path, method, operation) in operations(&document) {
        let at = format!("{method} {path}");
        for field in ["operationId", "summary", "description"] {
            assert!(non_empty_str(&operation[field]), "{at}: no {field}");
        }
        assert!(
            operation_ids.insert(operation["operationId"].as_str().unwrap()),
            "{at}: operationId is not unique"
        );
        let tags = operation["tags"].as_array().unwrap();
        assert!(!tags.is_empty(), "{at}: no tag");
        for tag in tags {
            assert!(
                declared_tags.contains(&tag.as_str().unwrap()),
                "{at}: undeclared tag {tag}"
            );
        }
        assert!(
            operation["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|parameter| parameter["$ref"] == "#/components/parameters/RequestId"),
            "{at}: no x-request-id parameter"
        );
        if operation.get("requestBody").is_some() {
            let request_body = resolve(&document, &operation["requestBody"]);
            assert!(
                request_body["content"]
                    .as_object()
                    .is_some_and(|content| !content.is_empty()),
                "{at}: request body has no content"
            );
            assert_named_bodies(&format!("{at} request"), request_body);
        }
        let responses = operation["responses"].as_object().unwrap();
        assert!(!responses.is_empty(), "{at}: no responses");
        for (status, response) in responses {
            let response = resolve(&document, response);
            assert!(
                non_empty_str(&response["description"]),
                "{at} {status}: no description"
            );
            assert_eq!(
                response["headers"]["x-request-id"]["$ref"], "#/components/headers/RequestId",
                "{at} {status}: no x-request-id header"
            );
            // The OpenAPI document is the one body that cannot have a named schema.
            if operation["operationId"] != "getOpenApiDocument" {
                assert_named_bodies(&format!("{at} {status}"), response);
            }
        }
    }
}

#[tokio::test]
async fn every_error_response_uses_the_error_body() {
    let document = get("/openapi.json").await.json();
    let assert_error_body = |at: &str, response: &Value| {
        let content = response["content"].as_object().unwrap();
        assert!(!content.is_empty(), "{at}: no body");
        for media in content.values() {
            assert_eq!(media["schema"]["$ref"], ERROR_BODY_REF, "{at}");
        }
    };
    for (path, method, operation) in operations(&document) {
        for (status, response) in operation["responses"].as_object().unwrap() {
            if status.starts_with(['4', '5']) {
                assert_error_body(
                    &format!("{method} {path} {status}"),
                    resolve(&document, response),
                );
            }
        }
    }
    // Reusable responses have no status code, and the only ones this API defines are errors.
    for (name, response) in document["components"]["responses"].as_object().unwrap() {
        assert_error_body(name, response);
    }
}

#[tokio::test]
async fn reusable_error_responses_show_what_the_service_sends() {
    let document = get("/openapi.json").await.json();
    let components = &document["components"];
    let example =
        |name: &str| &components["responses"][name]["content"]["application/json"]["example"];

    assert_eq!(*example("NotFound"), get("/no/such/route").await.json());

    let wrong_method = send(Request::post("/health/live").body(Body::empty()).unwrap()).await;
    assert_eq!(*example("MethodNotAllowed"), wrong_method.json());
    assert_eq!(
        components["headers"]["Allow"]["schema"]["examples"][0],
        wrong_method.headers[header::ALLOW].to_str().unwrap()
    );
}

#[tokio::test]
async fn reusable_parameters_and_headers_are_described() {
    let document = get("/openapi.json").await.json();
    for section in ["parameters", "headers"] {
        for (name, item) in document["components"][section].as_object().unwrap() {
            assert!(
                non_empty_str(&item["description"]),
                "{section}.{name}: no description"
            );
            assert!(
                item["schema"]["examples"]
                    .as_array()
                    .is_some_and(|examples| !examples.is_empty()),
                "{section}.{name}: schema has no examples"
            );
        }
    }
}

#[tokio::test]
async fn every_route_answers_only_with_documented_statuses_and_405_otherwise() {
    const PROBED: [Method; 6] = [
        Method::GET,
        Method::PUT,
        Method::POST,
        Method::DELETE,
        Method::PATCH,
        Method::OPTIONS,
    ];
    let document = get("/openapi.json").await.json();
    let probe = async |path: &str, method: Method| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .unwrap();
        send(request).await.status
    };

    for path in document["paths"].as_object().unwrap().keys() {
        assert!(
            !path.contains('{'),
            "{path}: fill in path parameters to probe it"
        );
        let mut documented = HashSet::new();
        for (_, key, operation) in operations(&document)
            .into_iter()
            .filter(|(operation_path, ..)| operation_path == path)
        {
            let method = Method::from_bytes(key.to_uppercase().as_bytes()).unwrap();
            let statuses: Vec<&str> = operation["responses"]
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            let mut probed = vec![method.clone()];
            if method == Method::GET {
                probed.push(Method::HEAD);
            }
            for method in probed {
                let status = probe(path, method.clone()).await;
                assert!(
                    statuses.contains(&status.as_str()),
                    "{method} {path}: undocumented status {status}"
                );
                documented.insert(method);
            }
        }
        for method in PROBED
            .into_iter()
            .filter(|method| !documented.contains(method))
        {
            assert_eq!(
                probe(path, method.clone()).await,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path} is not documented"
            );
        }
    }
}

fn assert_property_documented(at: &str, definition: &Value) {
    assert!(
        non_empty_str(&definition["description"]),
        "{at}: no description"
    );
    assert!(has_example(definition), "{at}: no example");
    assert!(
        definition.get("type").is_some() || definition.get("$ref").is_some(),
        "{at}: no type or $ref"
    );
    for (name, property) in definition["properties"].as_object().into_iter().flatten() {
        assert_property_documented(&format!("{at}.{name}"), property);
    }
    if let Some(items) = definition.get("items") {
        assert_property_documented(&format!("{at}[]"), items);
    }
}

#[tokio::test]
async fn every_schema_property_has_description_and_example() {
    let document = get("/openapi.json").await.json();
    for (name, schema) in document["components"]["schemas"].as_object().unwrap() {
        assert!(
            non_empty_str(&schema["description"]),
            "{name}: no description"
        );
        let properties = schema["properties"].as_object();
        assert!(
            properties.is_some_and(|p| !p.is_empty()),
            "{name}: free-form object"
        );
        for (property, definition) in properties.unwrap() {
            assert_property_documented(&format!("{name}.{property}"), definition);
        }
    }
}
