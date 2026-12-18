// Alone in its own test binary: tracing caches whether a callsite is enabled, so a test in
// another thread that logs first, with no subscriber, can hide these logs from the one set here.

use std::{
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::json;

mod common;
use common::{TestDb, app, post_json};

const START: &str = "/api/auth/sign-up/email";
const CONFIRM: &str = "/api/auth/verify-email";
const EMAIL: &str = "siti@warungsiti.example";
const PASSWORD: &str = "kopi-tubruk-pagi";
const BUSINESS: &str = "Warung Bu Siti";

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }

    fn mails(&self, kind: &str) -> usize {
        self.text().matches(&format!(r#""kind":"{kind}""#)).count()
    }
}

impl io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// The mail runs in a task spawned after the answer.
async fn let_the_mail_task_run() {
    tokio::time::sleep(Duration::from_millis(50)).await;
}

// Which mail goes out is the only thing the log transport shows, and it never shows a secret.
#[tokio::test]
async fn a_code_and_a_notice_are_mailed_after_the_answer_and_no_secret_is_logged() {
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _default = tracing::subscriber::set_default(subscriber);

    let db = TestDb::start().await;
    let app = app(db.database());
    let mut superuser = db.connect("postgres").await;

    post_json(&app, START, json!({"email": EMAIL})).await;
    let_the_mail_task_run().await;
    assert_eq!(logs.mails("registration_code"), 1);
    assert_eq!(logs.mails("account_exists"), 0);

    // Only the hash of the code is stored, so the test searches the 1,000,000 codes for it.
    let code: String = sqlx::query_scalar(
        "select lpad(n::text, 6, '0')
         from pending_registration p, generate_series(0, 999999) n
         where p.code_hash = sha256(convert_to(p.email || ':' || lpad(n::text, 6, '0'), 'UTF8'))",
    )
    .fetch_one(&mut superuser)
    .await
    .unwrap();
    let confirmed = post_json(
        &app,
        CONFIRM,
        json!({"email": EMAIL, "code": code, "password": PASSWORD, "businessName": BUSINESS}),
    )
    .await;
    assert_eq!(confirmed.status, 200, "{}", confirmed.body);

    post_json(&app, START, json!({"email": EMAIL})).await;
    let_the_mail_task_run().await;
    assert_eq!(logs.mails("registration_code"), 1);
    assert_eq!(logs.mails("account_exists"), 1);

    sqlx::query(
        "insert into registration_failure (email, wrong_code_count, window_started_at)
         values ('dropped@example.test', 100, now())",
    )
    .execute(&mut superuser)
    .await
    .unwrap();
    post_json(&app, START, json!({"email": "dropped@example.test"})).await;
    let_the_mail_task_run().await;
    assert_eq!(logs.mails("registration_code"), 1);
    assert_eq!(logs.mails("account_exists"), 1);

    let text = logs.text();
    assert!(text.contains("email not sent"), "{text}");
    for secret in [&code, PASSWORD, EMAIL, BUSINESS] {
        assert!(!text.contains(secret), "a log line holds {secret}");
    }
}
