// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use axum::{
    body::Body,
    http::{Request, header},
};
use serde_json::{Value, json};

mod common;
use common::{
    EMAIL, ENROL_DEVICE, REFRESH_DEVICE, capture_logs,
    device::{
        Enrolled, KEY_A, KEY_B, enrol_proof, invalid_code, invalid_key, invalid_proof,
        refresh_proof, wrong_secret,
    },
    fixture::{Fixture, created, ok},
    send,
};

fn remember(secrets: &mut Vec<String>, tokens: &Value) {
    for token in ["accessToken", "refreshToken"] {
        secrets.push(tokens[token].as_str().unwrap().to_owned());
    }
}

// The code and the tokens reach the service in a body or leave it in a reply, so no request log,
// error log or body rejection may print them, whether the call works, is refused, or is not even
// JSON. The public key marks a logged request body: it is no secret, but nothing may print bodies.
// The test sends no SQL of its own that holds a secret while the capture runs, because `sqlx` logs
// every statement at DEBUG, the test's own included. It reads what it needs from the replies.
#[tokio::test]
async fn no_log_line_holds_an_enrolment_code_or_a_device_token() {
    let (logs, _default) = capture_logs();
    let f = Fixture::signed_up().await;
    let owner = f.sign_in(EMAIL).await;
    f.add_outlet(&owner, 1, "Kedai 1").await;

    let code = f.code(&owner, 1, None).await;
    let mut secrets = vec![code[4..].to_owned()];

    let wrong = wrong_secret(&code);
    secrets.push(wrong[4..].to_owned());
    invalid_code(&f.enrol(&wrong, &KEY_A, None).await);
    // Another key, then a proof over another code.
    let body = json!({
        "code": code,
        "publicKey": KEY_B.public.trim(),
        "proof": enrol_proof(&KEY_A, &code),
    });
    invalid_key(&f.enrol_with(body).await);
    let body = json!({
        "code": code,
        "publicKey": KEY_A.public.trim(),
        "proof": enrol_proof(&KEY_A, "ZZZZZZZZZZ"),
    });
    invalid_key(&f.enrol_with(body).await);
    let not_json = Request::post(ENROL_DEVICE)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(format!(
            r#"{{"code": "{code}", "publicKey": "{}""#,
            KEY_A.public.trim()
        )))
        .unwrap();
    let reply = send(&f.app, not_json).await;
    assert_eq!(
        reply.body["errors"][0]["code"], "E-100005",
        "{}",
        reply.body
    );

    // The till types the code in lower case with a hyphen.
    let typed = format!("{}-{}", code[..4].to_lowercase(), code[4..].to_lowercase());
    secrets.push(code[4..].to_lowercase());
    let reply = f.enrol(&typed, &KEY_A, None).await;
    remember(&mut secrets, &created(&reply)["tokens"]);
    let device = Enrolled::of(&reply);

    let bad = refresh_proof(&KEY_B, &device.device, &device.refresh_id);
    invalid_proof(&f.refresh(&device.refresh, &bad).await);
    let reply = f.refresh_with(&KEY_A, &device).await;
    let pair = ok(&reply);
    remember(&mut secrets, pair);
    let renewed = device.renewed(pair);
    let reply = f.refresh_with(&KEY_A, &renewed).await;
    remember(&mut secrets, ok(&reply));

    let again = f.code(&owner, 1, Some(&device.device)).await;
    secrets.push(again[4..].to_owned());
    let reply = f.enrol(&again, &KEY_B, Some(&device.device)).await;
    remember(&mut secrets, &created(&reply)["tokens"]);

    let text = logs.text();
    for path in [ENROL_DEVICE, REFRESH_DEVICE] {
        assert!(text.contains(path), "no log line names {path}");
    }
    secrets.extend([KEY_A, KEY_B].map(|key| key.public.trim().to_owned()));
    // A proof carries the code it was made over in its payload, encoded, where the check for the
    // code itself cannot see it.
    for sent in [&wrong, &code, &typed, &again] {
        let proof = enrol_proof(&KEY_A, sent);
        secrets.push(proof.split('.').nth(1).unwrap().to_owned());
    }
    for secret in &secrets {
        assert!(!text.contains(secret.as_str()), "a log line holds {secret}");
    }
}
