use axum::{
    Router,
    http::{Method, StatusCode, header},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

mod common;
use common::{
    APP_SIGN_IN, COOKIE_NAME, EMAIL, GET_SESSION, Inbox, PASSWORD, Reply, SIGN_IN,
    SUBSCRIPTION_STATUS, SignedIn, TestDb, app_with_inbox, assert_error, assert_not_signed_in,
    authorization, bearer, capture_logs, post_json, request, run, scalar, send, sign_up,
};

const OTHER_EMAIL: &str = "budi@kopibudi.example";
const TIME_FORMAT: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"'"#;

struct Fixture {
    // Held so the container lives as long as the test.
    _db: TestDb,
    app: Router,
    inbox: Inbox,
    superuser: PgConnection,
}

impl Fixture {
    async fn signed_up() -> Self {
        let db = TestDb::start().await;
        let (app, mut inbox) = app_with_inbox(db.database()).await;
        let superuser = db.connect("postgres").await;
        sign_up(&app, &mut inbox, EMAIL).await;
        Self {
            _db: db,
            app,
            inbox,
            superuser,
        }
    }

    async fn web_sign_in(&self, email: &str) -> Reply {
        post_json(
            &self.app,
            SIGN_IN,
            json!({"email": email, "password": PASSWORD}),
        )
        .await
    }

    async fn web(&self, email: &str) -> SignedIn {
        let reply = self.web_sign_in(email).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    }

    async fn access(&self, email: &str) -> String {
        let reply = post_json(
            &self.app,
            APP_SIGN_IN,
            json!({"email": email, "password": PASSWORD}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.body["result"]["accessToken"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn status_by_cookie(&self, cookie: &str) -> Reply {
        send(
            &self.app,
            request(Method::GET, SUBSCRIPTION_STATUS, Some(cookie), None),
        )
        .await
    }

    async fn status_by_bearer(&self, access: &str) -> Reply {
        send(&self.app, bearer(Method::GET, SUBSCRIPTION_STATUS, access)).await
    }

    // The 200 body's result, after the envelope is checked.
    fn result(reply: &Reply) -> Value {
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.headers[header::CACHE_CONTROL], "no-store");
        assert_eq!(reply.body["success"], true);
        assert_eq!(reply.body["errors"], json!([]));
        reply.body["result"].clone()
    }

    // A time of the subscription row, written as the API writes it.
    async fn time(&mut self, expression: &str) -> String {
        self.scalar(&format!(
            "select to_char(({expression}) at time zone 'UTC', {TIME_FORMAT}) from subscription"
        ))
        .await
    }

    async fn scalar<T>(&mut self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        scalar(&mut self.superuser, sql).await
    }

    async fn run(&mut self, sql: &str) {
        run(&mut self.superuser, sql).await;
    }
}

#[tokio::test]
async fn a_new_business_is_in_a_30_day_trial_that_cookie_and_bearer_callers_read() {
    let mut f = Fixture::signed_up().await;
    let web = f.web(EMAIL).await;
    let access = f.access(EMAIL).await;

    let by_cookie = Fixture::result(&f.status_by_cookie(&web.cookie).await);
    let by_bearer = Fixture::result(&f.status_by_bearer(&access).await);
    assert_eq!(by_cookie, by_bearer);

    let rows: i64 = f.scalar("select count(*) from subscription").await;
    assert_eq!(rows, 1);
    let thirty_days: bool = f
        .scalar("select trial_ends_at - created_at = interval '30 days' from subscription")
        .await;
    assert!(thirty_days);
    let (period, interval): (i64, i64) = sqlx::query_as(
        "select count(current_period_start) + count(current_period_end), count(billing_interval)
         from subscription",
    )
    .fetch_one(&mut f.superuser)
    .await
    .unwrap();
    assert_eq!((period, interval), (0, 0));

    assert_eq!(
        by_cookie,
        json!({
            "state": "trial",
            "sellingAllowed": true,
            "stateEndsAt": f.time("trial_ends_at").await,
            "changedAt": f.time("created_at").await,
        })
    );
}

#[tokio::test]
async fn the_response_holds_the_state_and_nothing_to_pay_with() {
    let f = Fixture::signed_up().await;
    let web = f.web(EMAIL).await;
    let result = Fixture::result(&f.status_by_cookie(&web.cookie).await);
    let mut fields: Vec<&String> = result.as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(
        fields,
        ["changedAt", "sellingAllowed", "state", "stateEndsAt"]
    );
}

#[tokio::test]
async fn a_request_without_one_live_credential_gets_e_110006() {
    let f = Fixture::signed_up().await;
    let web = f.web(EMAIL).await;
    let access = f.access(EMAIL).await;

    assert_not_signed_in(
        &send(
            &f.app,
            request(Method::GET, SUBSCRIPTION_STATUS, None, None),
        )
        .await,
    );
    let unknown = format!("{COOKIE_NAME}={}", "0".repeat(64));
    assert_not_signed_in(&f.status_by_cookie(&unknown).await);
    assert_not_signed_in(&f.status_by_bearer(&"0".repeat(64)).await);
    assert_not_signed_in(
        &send(
            &f.app,
            authorization(Method::GET, SUBSCRIPTION_STATUS, "Basic abc"),
        )
        .await,
    );
    // Two claims to who the caller is are refused, as everywhere.
    let both = axum::http::Request::get(SUBSCRIPTION_STATUS)
        .header(header::COOKIE, &web.cookie)
        .header(header::AUTHORIZATION, format!("Bearer {access}"))
        .body(axum::body::Body::empty())
        .unwrap();
    assert_not_signed_in(&send(&f.app, both).await);
}

// Each case sets the stored dates, as the billing paths will, and names the times the answer must
// carry as expressions over the row.
#[tokio::test]
async fn the_state_follows_the_stored_dates() {
    struct Case {
        name: &'static str,
        set: &'static str,
        state: &'static str,
        selling_allowed: bool,
        state_ends_at: Option<&'static str>,
        changed_at: &'static str,
    }
    let cases = [
        Case {
            name: "trial",
            set: "trial_ends_at = now() + interval '1 hour'",
            state: "trial",
            selling_allowed: true,
            state_ends_at: Some("trial_ends_at"),
            changed_at: "created_at",
        },
        Case {
            name: "grace after the trial",
            set: "trial_ends_at = now() - interval '1 day'",
            state: "grace",
            selling_allowed: true,
            state_ends_at: Some("trial_ends_at + interval '7 days'"),
            changed_at: "trial_ends_at",
        },
        Case {
            name: "read only after the trial",
            set: "trial_ends_at = now() - interval '8 days'",
            state: "read_only",
            selling_allowed: false,
            state_ends_at: None,
            changed_at: "trial_ends_at + interval '7 days'",
        },
        Case {
            name: "active",
            set: "trial_ends_at = now() - interval '40 days', billing_interval = 'monthly',
                  current_period_start = now() - interval '10 days',
                  current_period_end = now() + interval '20 days'",
            state: "active",
            selling_allowed: true,
            state_ends_at: Some("current_period_end"),
            changed_at: "current_period_start",
        },
        Case {
            name: "grace after a period",
            set: "trial_ends_at = now() - interval '60 days', billing_interval = 'yearly',
                  current_period_start = now() - interval '30 days',
                  current_period_end = now() - interval '1 day'",
            state: "grace",
            selling_allowed: true,
            state_ends_at: Some("current_period_end + interval '7 days'"),
            changed_at: "current_period_end",
        },
        Case {
            name: "read only after a period",
            set: "trial_ends_at = now() - interval '60 days', billing_interval = 'monthly',
                  current_period_start = now() - interval '40 days',
                  current_period_end = now() - interval '10 days'",
            state: "read_only",
            selling_allowed: false,
            state_ends_at: None,
            changed_at: "current_period_end + interval '7 days'",
        },
    ];

    let mut f = Fixture::signed_up().await;
    let web = f.web(EMAIL).await;
    let access = f.access(EMAIL).await;
    for case in cases {
        f.run(
            "update subscription set billing_interval = null,
                current_period_start = null, current_period_end = null",
        )
        .await;
        f.run(&format!("update subscription set {}", case.set))
            .await;
        let expected = json!({
            "state": case.state,
            "sellingAllowed": case.selling_allowed,
            "stateEndsAt": match case.state_ends_at {
                Some(expression) => Value::String(f.time(expression).await),
                None => Value::Null,
            },
            "changedAt": f.time(case.changed_at).await,
        });
        for reply in [
            f.status_by_cookie(&web.cookie).await,
            f.status_by_bearer(&access).await,
        ] {
            assert_eq!(Fixture::result(&reply), expected, "{}", case.name);
        }
    }
}

// A tenant that cannot sell can still sign in and ask, so a client learns why.
#[tokio::test]
async fn a_tenant_in_read_only_can_sign_in_and_read_its_state() {
    let mut f = Fixture::signed_up().await;
    f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    let web = f.web(EMAIL).await;
    let access = f.access(EMAIL).await;
    for reply in [
        f.status_by_cookie(&web.cookie).await,
        f.status_by_bearer(&access).await,
    ] {
        let result = Fixture::result(&reply);
        assert_eq!(result["state"], "read_only");
        assert_eq!(result["sellingAllowed"], false);
        assert_eq!(result["stateEndsAt"], Value::Null);
    }
}

#[tokio::test]
async fn the_session_carries_the_state_of_the_status_route() {
    let mut f = Fixture::signed_up().await;
    for set in [
        "trial_ends_at = now() + interval '5 days'",
        "trial_ends_at = now() - interval '2 days'",
        "trial_ends_at = now() - interval '60 days'",
        "billing_interval = 'monthly', current_period_start = now() - interval '1 day',
         current_period_end = now() + interval '29 days'",
    ] {
        f.run(&format!("update subscription set {set}")).await;
        let signed_in = f.web_sign_in(EMAIL).await;
        let web = SignedIn::of(&signed_in);
        let access = f.access(EMAIL).await;
        let expected = Fixture::result(&f.status_by_cookie(&web.cookie).await);

        let get_by_cookie = send(
            &f.app,
            request(Method::GET, GET_SESSION, Some(&web.cookie), None),
        )
        .await;
        let get_by_bearer = send(&f.app, bearer(Method::GET, GET_SESSION, &access)).await;
        for reply in [&signed_in, &get_by_cookie, &get_by_bearer] {
            assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
            assert_eq!(
                reply.body["result"]["subscriptionStatus"], expected,
                "{set}"
            );
        }
    }
}

#[tokio::test]
async fn each_tenant_reads_only_its_own_state() {
    let mut f = Fixture::signed_up().await;
    sign_up(&f.app, &mut f.inbox, OTHER_EMAIL).await;
    f.run(
        "update subscription set trial_ends_at = now() - interval '8 days'
         where tenant_id = (select tenant_id from account where email = 'budi@kopibudi.example')",
    )
    .await;

    for (email, state, selling_allowed) in
        [(EMAIL, "trial", true), (OTHER_EMAIL, "read_only", false)]
    {
        let web = f.web(email).await;
        let access = f.access(email).await;
        for reply in [
            f.status_by_cookie(&web.cookie).await,
            f.status_by_bearer(&access).await,
        ] {
            let result = Fixture::result(&reply);
            assert_eq!(result["state"], state, "{email}");
            assert_eq!(result["sellingAllowed"], selling_allowed, "{email}");
        }
    }
    let rows: i64 = f.scalar("select count(*) from subscription").await;
    assert_eq!(rows, 2);
}

// The row is made with the tenant, so a tenant without one is a bug. No state is made up for it,
// and the log says which tenant without naming the user.
#[tokio::test]
async fn a_tenant_without_a_subscription_row_gets_the_internal_error() {
    let (logs, _default) = capture_logs();
    let mut f = Fixture::signed_up().await;
    let web = f.web(EMAIL).await;
    let access = f.access(EMAIL).await;
    f.run("delete from subscription").await;

    for reply in [
        f.status_by_cookie(&web.cookie).await,
        f.status_by_bearer(&access).await,
        send(
            &f.app,
            request(Method::GET, GET_SESSION, Some(&web.cookie), None),
        )
        .await,
    ] {
        assert_error(
            &reply,
            StatusCode::INTERNAL_SERVER_ERROR,
            "E-100001",
            "_root",
        );
    }

    let text = logs.text();
    assert!(
        text.contains("the tenant has no subscription row"),
        "{text}"
    );
    for secret in [EMAIL, PASSWORD, web.token.as_str(), access.as_str()] {
        assert!(!text.contains(secret), "a log line holds a secret");
    }
}
