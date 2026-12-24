use std::{collections::HashSet, io::ErrorKind};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{HeaderMap, Method, Request, StatusCode, header, request},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lumio_api::ApiJson;
use serde::Deserialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::common::{
    WEB_ORIGIN, app, from_peer,
    platform::{CONSOLE_HOST, CONSOLE_ORIGIN, GET_PLATFORM_SESSION, on_console},
    unreachable_database,
};

// The three successes whose body is not an envelope: the OpenAPI document itself, the CSV file of
// `exportReport` and the event stream of `streamOwnerDashboard`. Their failures are an `ErrorBody`
// like every other operation's.
const RAW_BODY_RESPONSES: [(&str, &str); 3] = [
    ("getOpenApiDocument", "200"),
    ("exportReport", "200"),
    ("streamOwnerDashboard", "200"),
];

fn is_raw_body(operation: &Value, status: &str) -> bool {
    RAW_BODY_RESPONSES
        .iter()
        .any(|(id, raw_status)| operation["operationId"] == *id && status == *raw_status)
}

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
    send_to(app(unreachable_database()), request).await
}

async fn send_to(app: Router, request: Request<Body>) -> Reply {
    let response = app.oneshot(request).await.unwrap();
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

fn post_request(path: &str) -> Request<Body> {
    Request::post(path).body(Body::empty()).unwrap()
}

async fn post_with(headers: &[(&str, &str)]) -> Reply {
    send_with(Request::post("/health/live"), headers).await
}

async fn send_with(request: request::Builder, headers: &[(&str, &str)]) -> Reply {
    let request = headers.iter().fold(request, |request, (name, value)| {
        request.header(*name, *value)
    });
    send(request.body(Body::empty()).unwrap()).await
}

// With the address of a client, which the server adds and the limit of `/openapi.json` needs.
async fn get(path: &str) -> Reply {
    let request = Request::get(path).body(Body::empty()).unwrap();
    send(from_peer(request, "203.0.113.7:50000")).await
}

fn assert_json_error(reply: &Reply, status: StatusCode, code: &str) {
    assert_eq!(reply.status, status);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/json");
    let body = reply.json();
    let message = &body["message"];
    assert!(non_empty_str(message), "{body}");
    assert_eq!(
        body,
        json!({
            "success": false,
            "message": message,
            "meta": {},
            "errors": [{"code": code, "field": "_root", "message": message}],
            "result": null,
        })
    );
}

#[tokio::test]
async fn liveness_answers_the_documented_200() {
    let reply = get("/health/live").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/json");
    assert_eq!(
        reply.body,
        br#"{"success":true,"message":"OK.","meta":{},"errors":[],"result":null}"#
    );
    let document = get("/openapi.json").await.json();
    assert_eq!(
        document["paths"]["/health/live"]["get"]["responses"]["200"]["content"]["application/json"]
            ["example"],
        reply.json()
    );
}

#[tokio::test]
async fn readiness_answers_the_documented_503_without_detail_when_the_database_is_down() {
    let reply = get("/health/ready").await;
    assert_json_error(&reply, StatusCode::SERVICE_UNAVAILABLE, "E-100004");
    let body = String::from_utf8(reply.body.clone()).unwrap();
    for detail in ["127.0.0.1", "refused", "lumio_app"] {
        assert!(!body.contains(detail), "{body}");
    }
    let document = get("/openapi.json").await.json();
    assert_eq!(
        document["components"]["responses"]["DatabaseUnavailable"]["content"]["application/json"]["example"],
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
    assert_json_error(&reply, StatusCode::NOT_FOUND, "E-100002");
    assert_eq!(
        reply.body,
        br#"{"success":false,"message":"No route matches this path.","meta":{},"errors":[{"code":"E-100002","field":"_root","message":"No route matches this path."}],"result":null}"#
    );
    assert!(reply.headers.contains_key("x-request-id"));
}

#[tokio::test]
async fn a_path_that_starts_with_api_gets_the_json_404() {
    for path in [
        "/api",
        "/api/health/live",
        "/api/openapi.json",
        "/api/outlets",
    ] {
        assert_json_error(&get(path).await, StatusCode::NOT_FOUND, "E-100002");
    }
}

#[tokio::test]
async fn no_documented_path_starts_with_api() {
    let document = get("/openapi.json").await.json();
    for path in document["paths"].as_object().unwrap().keys() {
        assert!(
            path != "/api" && !path.starts_with("/api/"),
            "{path} starts with /api"
        );
    }
}

#[tokio::test]
async fn wrong_method_gets_json_405_with_allow_header() {
    let reply = send(post_request("/health/live")).await;
    assert_json_error(&reply, StatusCode::METHOD_NOT_ALLOWED, "E-100003");
    assert!(
        reply.headers[header::ALLOW]
            .to_str()
            .unwrap()
            .contains("GET")
    );
}

// A client with no credential can hold as many bodies open as it can open connections.
#[tokio::test]
async fn a_public_route_reads_at_most_16_kib_of_body() {
    let document: Value = serde_json::from_str(&lumio_api::openapi_json()).unwrap();
    let public: Vec<_> = operations(&document)
        .into_iter()
        .filter(|(path, _, operation)| {
            operation.get("requestBody").is_some()
                && operation["security"]
                    .as_array()
                    .is_none_or(|schemes| schemes.is_empty())
                // It has its own limit (`tests/it/browser_errors.rs`).
                && *path != "/browser-errors"
        })
        .collect();
    assert!(!public.is_empty());

    for (path, method, _) in public {
        for (length, over) in [(16 * 1024, false), (16 * 1024 + 1, true)] {
            let request = Request::builder()
                .method(method.to_ascii_uppercase().as_str())
                .uri(path)
                .header(header::HOST, CONSOLE_HOST)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(vec![b' '; length]))
                .unwrap();
            let reply = send(request).await;
            assert_eq!(
                reply.status == StatusCode::PAYLOAD_TOO_LARGE,
                over,
                "{path} with {length} bytes answered {}",
                reply.status
            );
        }
    }
}

#[tokio::test]
async fn served_openapi_document_matches_committed_file() {
    let reply = get("/openapi.json").await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::CONTENT_TYPE], "application/json");
    assert!(
        reply.body == include_str!("../../openapi.json").trim_end().as_bytes(),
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
pub(crate) fn operations(document: &Value) -> Vec<(&str, &str, &Value)> {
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
            assert_eq!(
                response["headers"]["cache-control"]["$ref"], "#/components/headers/CacheControl",
                "{at} {status}: no cache-control header"
            );
            // The OpenAPI document and the CSV file are the bodies that cannot have a named schema.
            if !is_raw_body(operation, status) {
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

    let wrong_method = send(post_request("/health/live")).await;
    assert_eq!(*example("MethodNotAllowed"), wrong_method.json());
    assert_eq!(
        components["headers"]["Allow"]["schema"]["examples"][0],
        wrong_method.headers[header::ALLOW].to_str().unwrap()
    );
    assert_eq!(
        *example("CrossSiteRequest"),
        post_with(&[("origin", "https://evil.example")])
            .await
            .json()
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

// Every path parameter of this API is an id, so a UUID fills each one.
pub(crate) fn fill_path_parameters(template: &str) -> String {
    let mut path = String::new();
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        path.push_str(before);
        path.push_str("0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8ca0");
        rest = after.split_once('}').unwrap().1;
    }
    path.push_str(rest);
    path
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
    // One app for all of the about 600 requests, because building it takes about 0.1 s.
    let app = app(unreachable_database());
    let probe = async |path: &str, method: Method| {
        // A path under `/platform` is there on this host only, and no other path reads it.
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, CONSOLE_HOST)
            .body(Body::empty())
            .unwrap();
        let reply = send_to(app.clone(), request).await;
        assert_eq!(
            reply.headers[header::CACHE_CONTROL],
            "no-store",
            "{path}: no-store is missing"
        );
        reply.status
    };

    for template in document["paths"].as_object().unwrap().keys() {
        let path = &fill_path_parameters(template);
        let mut documented = HashSet::new();
        for (_, key, operation) in operations(&document)
            .into_iter()
            .filter(|(operation_path, ..)| operation_path == template)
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

// A nullable object is the one property that may have no `type`: a `oneOf` of exactly the null type
// and a reference.
fn is_nullable_reference(definition: &Value) -> bool {
    match definition["oneOf"].as_array().map(Vec::as_slice) {
        Some([first, second]) => {
            *first == json!({"type": "null"})
                && second
                    .as_object()
                    .is_some_and(|only| only.len() == 1 && only.contains_key("$ref"))
        }
        _ => false,
    }
}

fn assert_property_documented(at: &str, definition: &Value) {
    assert!(
        non_empty_str(&definition["description"]),
        "{at}: no description"
    );
    assert!(has_example(definition), "{at}: no example");
    assert!(
        definition.get("type").is_some()
            || definition.get("$ref").is_some()
            || is_nullable_reference(definition),
        "{at}: no type, $ref or nullable reference"
    );
    assert!(
        definition.get("allOf").is_none() || definition["type"].is_string(),
        "{at}: a null fails the reference of an `allOf`"
    );
    // The Kotlin generator names a class for a bare null type and never writes it.
    assert!(definition["type"] != "null", "{at}: a bare null type");
    for (name, property) in definition["properties"].as_object().into_iter().flatten() {
        assert_property_documented(&format!("{at}.{name}"), property);
    }
    // A referenced schema is checked on its own in the components loop.
    if let Some(items) = definition
        .get("items")
        .filter(|items| items.get("$ref").is_none())
    {
        assert_property_documented(&format!("{at}[]"), items);
    }
}

#[tokio::test]
async fn an_operation_lists_the_failures_of_the_database_and_of_the_origin_check() {
    let document = get("/openapi.json").await.json();
    let mut missing = Vec::new();
    for (path, method, operation) in operations(&document) {
        let responses = operation["responses"].as_object().unwrap();
        // The readiness check answers 503 for a database that is down, and has no other failure.
        if path != "/health/ready"
            && responses.contains_key("503")
            && !responses.contains_key("500")
        {
            missing.push(format!("{method} {path}: 500"));
        }
        let is_platform = path.starts_with("/platform/");
        if (is_platform || method != "get") && !responses.contains_key("403") {
            missing.push(format!("{method} {path}: 403"));
        }
        // On another host than the one of the console, and while the console is off.
        if is_platform && !responses.contains_key("404") {
            missing.push(format!("{method} {path}: 404"));
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
}

#[tokio::test]
async fn the_example_pin_verifier_has_the_layout_the_server_writes() {
    let document = get("/openapi.json").await.json();
    let example = document["components"]["schemas"]["DeviceStaffProfile"]["properties"]
        ["pinVerifier"]["examples"][0]
        .as_str()
        .unwrap();
    let parts: Vec<&str> = example.split('$').collect();
    assert_eq!(parts.len(), 4, "{example}");
    assert_eq!(STANDARD.decode(parts[2]).unwrap().len(), 16, "{example}");
    assert_eq!(STANDARD.decode(parts[3]).unwrap().len(), 32, "{example}");
}

#[tokio::test]
async fn every_schema_property_has_description_and_example() {
    let document = get("/openapi.json").await.json();
    for (name, schema) in document["components"]["schemas"].as_object().unwrap() {
        assert!(
            non_empty_str(&schema["description"]),
            "{name}: no description"
        );
        // An enum has no properties: its values are the content.
        if schema["enum"]
            .as_array()
            .is_some_and(|values| !values.is_empty())
        {
            assert!(schema.get("type").is_some(), "{name}: no type");
            continue;
        }
        // A request body that is a file has no properties either: its type is a binary string.
        if schema["type"] == "string" && schema["format"] == "binary" {
            continue;
        }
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

#[tokio::test]
async fn every_reference_resolves() {
    fn check(document: &Value, node: &Value) {
        match node {
            Value::Object(object) => {
                if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
                    assert!(
                        reference.starts_with("#/"),
                        "external reference {reference}"
                    );
                    resolve(document, node);
                }
                object.values().for_each(|value| check(document, value));
            }
            Value::Array(items) => items.iter().for_each(|value| check(document, value)),
            _ => {}
        }
    }
    let document = get("/openapi.json").await.json();
    check(&document, &document);
}

#[tokio::test]
async fn every_success_response_is_an_envelope() {
    let document = get("/openapi.json").await.json();
    for (path, method, operation) in operations(&document) {
        let responses = operation["responses"].as_object().unwrap();
        for (status, response) in responses
            .iter()
            .filter(|(status, _)| status.starts_with('2') && !is_raw_body(operation, status))
        {
            let at = format!("{method} {path} {status}");
            let content = resolve(&document, response)["content"].as_object();
            let content = content.filter(|content| !content.is_empty());
            for media in content.unwrap_or_else(|| panic!("{at}: no body")).values() {
                let schema = resolve(&document, &media["schema"]);
                assert_eq!(
                    schema["required"],
                    json!(["success", "message", "meta", "errors", "result"]),
                    "{at}"
                );
                assert_eq!(
                    schema["properties"]["success"]["enum"],
                    json!([true]),
                    "{at}"
                );
                assert_eq!(schema["properties"]["errors"]["maxItems"], 0, "{at}");
            }
        }
    }
}

#[tokio::test]
async fn error_codes_follow_the_registry_format() {
    let document = get("/openapi.json").await.json();
    let code = &document["components"]["schemas"]["ErrorDetail"]["properties"]["code"];
    let description = code["description"].as_str().unwrap();
    let codes = code["enum"].as_array().unwrap();
    let mut seen = HashSet::new();
    for code in codes {
        let code = code.as_str().unwrap();
        let digits = code.strip_prefix("E-").unwrap_or_default();
        assert!(
            digits.len() == 6 && digits.bytes().all(|byte| byte.is_ascii_digit()),
            "{code} is not E-<dd><nnnn>"
        );
        assert!(seen.insert(code), "{code} is listed twice");
        assert!(
            description.contains(&format!("- `{code}`: status ")),
            "{code} has no line in the code description"
        );
    }
}

// The origin layer wraps every route, its 405 fallback and the 404 fallback, so a refused request gets 403 before any of them.
#[tokio::test]
async fn requests_from_another_site_get_e_110007() {
    for headers in [
        &[("origin", "https://evil.example")][..],
        &[("origin", "null")],
        &[("origin", "https://app.lumio.test.evil.example")],
        &[("origin", CONSOLE_ORIGIN)],
        &[("sec-fetch-site", "cross-site")],
        &[("sec-fetch-site", "same-site")],
        &[("origin", WEB_ORIGIN), ("sec-fetch-site", "cross-site")],
    ] {
        let reply = post_with(headers).await;
        assert_json_error(&reply, StatusCode::FORBIDDEN, "E-110007");
    }

    // The back office is another site for the console, although both are on one domain. A read is
    // refused too, or a page of the back office could keep a session of the console alive.
    for method in [Method::POST, Method::GET] {
        for header in [("origin", WEB_ORIGIN), ("sec-fetch-site", "same-site")] {
            let request = on_console(method.clone(), GET_PLATFORM_SESSION);
            let reply = send_with(request, &[header]).await;
            assert_json_error(&reply, StatusCode::FORBIDDEN, "E-110007");
        }
    }
}

#[tokio::test]
async fn requests_from_the_web_origin_or_without_browser_headers_pass_the_origin_check() {
    for headers in [
        &[][..],
        &[("origin", WEB_ORIGIN)],
        &[("sec-fetch-site", "same-origin")],
        &[("sec-fetch-site", "none")],
        &[("origin", WEB_ORIGIN), ("sec-fetch-site", "same-origin")],
    ] {
        let reply = post_with(headers).await;
        assert_json_error(&reply, StatusCode::METHOD_NOT_ALLOWED, "E-100003");
    }
    for (method, status, code) in [
        (Method::POST, StatusCode::METHOD_NOT_ALLOWED, "E-100003"),
        (Method::GET, StatusCode::UNAUTHORIZED, "E-110006"),
    ] {
        let headers = [
            ("origin", CONSOLE_ORIGIN),
            ("sec-fetch-site", "same-origin"),
        ];
        let reply = send_with(on_console(method, GET_PLATFORM_SESSION), &headers).await;
        assert_json_error(&reply, status, code);
    }

    let safe = send(
        Request::get("/health/live")
            .header("origin", "https://evil.example")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(safe.status, StatusCode::OK);
}

#[derive(Deserialize)]
struct Probe {
    #[expect(dead_code, reason = "read by the deserializer only")]
    name: String,
}

async fn accept(ApiJson(_): ApiJson<Probe>) -> StatusCode {
    StatusCode::NO_CONTENT
}

#[tokio::test]
#[expect(
    clippy::disallowed_methods,
    reason = "a route only this test needs, kept out of the documented API"
)]
async fn a_bad_json_body_gets_e_100005() {
    let send_raw = async |request: axum::http::request::Builder, body: Body| {
        Router::new()
            .route("/", post(accept))
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap()
    };
    let send_body = async |body: &'static str| {
        send_raw(
            Request::post("/").header(header::CONTENT_TYPE, "application/json"),
            Body::from(body),
        )
        .await
    };

    let ok = send_body(r#"{"name":"Kopi"}"#).await;
    assert_eq!(ok.status(), StatusCode::NO_CONTENT);

    for body in ["{", r#"{"name":1}"#, "{}"] {
        let response = send_body(body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["success"], false);
        assert_eq!(body["errors"][0]["code"], "E-100005");
        assert_eq!(body["errors"][0]["field"], "_root");
        assert!(non_empty_str(&body["errors"][0]["message"]), "{body}");
        assert_eq!(body["message"], body["errors"][0]["message"]);
    }

    let wrong_type = send_body(r#"{"name":482913}"#).await;
    assert_eq!(wrong_type.status(), StatusCode::BAD_REQUEST);
    let bytes = to_bytes(wrong_type.into_body(), usize::MAX).await.unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("482913"));

    for request in [
        Request::post("/"),
        Request::post("/").header(header::CONTENT_TYPE, "text/plain"),
    ] {
        let response = send_raw(request, Body::from(r#"{"name":"Kopi"}"#)).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["errors"][0]["code"], "E-100005");
    }

    let too_large = send_raw(
        Request::post("/").header(header::CONTENT_TYPE, "application/json"),
        Body::from(vec![b' '; 2 * 1024 * 1024 + 1]),
    )
    .await;
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let bytes = to_bytes(too_large.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["errors"][0]["code"], "E-100006");
}
