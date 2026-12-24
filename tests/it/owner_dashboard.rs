// `getOwnerDashboard` and `streamOwnerDashboard` (`docs/contract/reports-owner-app.md`). A stream
// needs a socket that stays open, so these tests serve the app on a loopback port and read it with
// a client, as `tests/it/server.rs` does. Every sale is made by pushing it through `pushOperations`,
// as a till does, and every refund through `createRefund`, so the figures under test are the ones
// the server keeps as it stores them. Each wait is bounded, and a wait for silence is shorter than
// the keep-alive comment of 15 seconds, so a quiet stream is clean.

use std::time::{Duration, Instant};

use axum::{Router, http::Method};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle, time::timeout};

use crate::common::{
    self, APP_SIGN_IN, EMAIL, PASSWORD, SignedIn, assert_not_signed_in, bearer, capture_logs,
    denied,
    device::Till,
    fixture::{Fixture, ITEMS, PROFIT_FIELDS, created, id, item, ok},
    http_client, post_json, request, send, sign_up,
    sync::{
        COFFEE, Ctx, bill, cash_and_qris, changed, paid_sale, service_lines, statuses, till_shop,
    },
};

const SNAPSHOT: &str = "/owner-dashboard";
const EVENTS: &str = "/owner-dashboard/events";
const OTHER_EMAIL: &str = "budi@kopibudi.example";
const MANAGER_EMAIL: &str = "dewi@warungsiti.example";
const CASHIER_EMAIL: &str = "agus@warungsiti.example";
// An event is waited for this long. The throttle is 1 second and a read takes milliseconds.
const WAIT: Duration = Duration::from_secs(10);
// A wait for no event: longer than the throttle and shorter than the keep-alive.
const QUIET: Duration = Duration::from_millis(1500);
const DRAIN: Duration = Duration::from_secs(5);

struct Shop {
    f: Fixture,
    owner: SignedIn,
    till: Till,
    ctx: Ctx,
    cash: String,
    // The sequence of the next operation of the till. The open shift is the first.
    next: i64,
}

impl Shop {
    // Two outlets and a till at the first, whose shift is open. The cut-off of the outlets is 12
    // hours from now, so now and the hour before it, when the till sells, are on one business date
    // whatever the time of day.
    async fn start() -> Self {
        let (mut f, owner, till, ctx) = till_shop(&["Kedai Pusat", "Kedai Cabang"]).await;
        created(&f.post(ITEMS, &owner, &item(COFFEE, "Es kopi susu")).await);
        let (cash, _) = cash_and_qris(&mut f).await;
        // The till was enrolled long before the hour it sells in.
        f.run("update device_enrolment set enrolled_at = '2025-01-01T00:00:00Z'")
            .await;
        let cutoff: String = f
            .scalar(
                "select to_char(now() at time zone 'Asia/Jakarta' - interval '12 hours', 'HH24:MI')",
            )
            .await;
        f.run(&format!(
            "update outlet set business_day_cutoff = '{cutoff}';
             update outlet_business_day set business_day_cutoff = '{cutoff}'"
        ))
        .await;
        let mut shop = Self {
            f,
            owner,
            till,
            ctx,
            cash,
            next: 1,
        };
        let open = shop.ctx.open(shop.next, 1, 0);
        shop.next += 1;
        ok(&shop.f.push(&shop.till, &[open], 0).await);
        shop
    }

    async fn push(&mut self, payload: Value) -> Vec<String> {
        let operation = self.ctx.sale(self.next, payload);
        self.next += 1;
        let reply = self.f.push(&self.till, &[operation], 0).await;
        statuses(&reply).into_iter().map(str::to_owned).collect()
    }

    // The clean bill `n` of the first outlet, which the server applies.
    async fn sell(&mut self, n: u32) {
        let payload = bill(&self.ctx, &self.cash, n, 1);
        assert_eq!(self.push(payload).await, ["applied"]);
    }

    async fn app_token(&self, email: &str) -> String {
        let reply = post_json(
            &self.f.app,
            APP_SIGN_IN,
            json!({"email": email, "password": PASSWORD}),
        )
        .await;
        ok(&reply)["accessToken"].as_str().unwrap().to_owned()
    }

    async fn snapshot(&self, token: &str) -> common::Reply {
        send(&self.f.app, bearer(Method::GET, SNAPSHOT, token)).await
    }

    async fn serve(&self) -> Served {
        Served::start(self.f.app.clone()).await
    }

    // The business date the database gives the outlet now.
    async fn today(&mut self, outlet: u32) -> String {
        self.f
            .scalar(&format!(
                "select business_date(now(), '{}')::text",
                id(outlet)
            ))
            .await
    }
}

// What a clean bill adds, `count` times, with `refund` paid back in 2 equal parts of 22,000.
fn bills(count: i64, refunds: i64) -> Value {
    json!({
        "salesCount": count,
        "itemsAmount": 44_000 * count,
        "discountAmount": 4_000 * count,
        "taxAmount": 4_000 * count,
        "totalAmount": 44_000 * count,
        "salesExcludingTaxAmount": 40_000 * count,
        "refundAmount": 22_000 * refunds,
        "refundTaxAmount": 2_000 * refunds,
        "passThroughAmount": 0,
        "costAmount": "0",
        "grossProfitAmount": "0",
        "uncostedAmount": 40_000 * count - 20_000 * refunds,
    })
}

struct Served {
    base: String,
    client: reqwest::Client,
    stop: Option<oneshot::Sender<()>>,
    server: JoinHandle<std::io::Result<()>>,
}

impl Served {
    async fn start(app: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (stop, stopped) = oneshot::channel::<()>();
        // A dropped sender also starts the shutdown.
        let shutdown = async { stopped.await.unwrap_or(()) };
        let server = tokio::spawn(lumio_api::serve(listener, app, shutdown, DRAIN));
        Self {
            base,
            client: http_client(),
            stop: Some(stop),
            server,
        }
    }

    // The answer to a stream request, whose body nobody has read yet.
    async fn open(&self, token: &str) -> reqwest::Response {
        self.client
            .get(format!("{}{EVENTS}", self.base))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    async fn stream(&self, token: &str) -> Events {
        let response = self.open(token).await;
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        Events {
            response,
            buffer: String::new(),
        }
    }
}

#[derive(Debug)]
struct Frame {
    event: String,
    id: String,
    data: Value,
}

// The frames of a stream, read as the client gets them in chunks.
struct Events {
    response: reqwest::Response,
    buffer: String,
}

impl Events {
    fn take(&mut self) -> Option<Frame> {
        while let Some(end) = self.buffer.find("\n\n") {
            let block: String = self.buffer.drain(..end + 2).collect();
            if block.starts_with(':') {
                continue;
            }
            let field = |name: &str| {
                block
                    .lines()
                    .find_map(|line| line.strip_prefix(&format!("{name}: ")))
                    .unwrap_or_else(|| panic!("no {name} in {block:?}"))
                    .to_owned()
            };
            return Some(Frame {
                event: field("event"),
                id: field("id"),
                data: serde_json::from_str(&field("data")).unwrap(),
            });
        }
        None
    }

    // The next frame, or none when the body has ended. A keep-alive comment is no frame.
    async fn frame(&mut self) -> Option<Frame> {
        loop {
            if let Some(frame) = self.take() {
                return Some(frame);
            }
            match self.response.chunk().await {
                Ok(Some(bytes)) => self.buffer.push_str(std::str::from_utf8(&bytes).unwrap()),
                Ok(None) | Err(_) => return None,
            }
        }
    }

    async fn next(&mut self) -> Frame {
        timeout(WAIT, self.frame())
            .await
            .expect("no event came in time")
            .expect("the stream ended")
    }

    // The next `dashboard` event, whose body has the outlet named.
    async fn dashboard(&mut self) -> Value {
        let frame = self.next().await;
        assert_eq!(frame.event, "dashboard", "{frame:?}");
        frame.data
    }

    // Reads events until one satisfies `done`, so a burst of sales is waited out whatever the
    // number of reads the throttle made of it.
    async fn until(&mut self, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let dashboard = self.dashboard().await;
            if done(&dashboard) {
                return dashboard;
            }
            assert!(Instant::now() < deadline, "the event never came");
        }
    }

    async fn quiet(&mut self) {
        if let Ok(frame) = timeout(QUIET, self.frame()).await {
            panic!("an event came: {frame:?}");
        }
    }

    async fn ended(&mut self) {
        let frame = timeout(WAIT, self.frame())
            .await
            .expect("the stream did not end");
        assert!(frame.is_none(), "{frame:?}");
    }
}

// The outlet of the dashboard body by name.
fn outlet<'a>(dashboard: &'a Value, name: &str) -> &'a Value {
    dashboard["outlets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|outlet| outlet["outletName"] == name)
        .unwrap_or_else(|| panic!("no outlet {name} in {dashboard}"))
}

#[tokio::test]
async fn a_stream_opens_with_the_dashboard_and_follows_the_sales_of_its_tenant_only() {
    let mut s = Shop::start().await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let (owner, other) = (s.app_token(EMAIL).await, s.app_token(OTHER_EMAIL).await);
    let served = s.serve().await;
    let mut mine = served.stream(&owner).await;
    let mut theirs = served.stream(&other).await;

    let first = mine.next().await;
    assert_eq!(
        (first.event.as_str(), first.id.as_str()),
        ("dashboard", "1")
    );
    let names: Vec<&str> = first.data["outlets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|outlet| outlet["outletName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Kedai Cabang", "Kedai Pusat"]);
    assert_eq!(outlet(&first.data, "Kedai Pusat")["totals"], bills(0, 0));
    assert_eq!(first.data["allOutlets"], bills(0, 0));
    assert!(first.data["generatedAt"].as_str().unwrap().ends_with('Z'));
    let today = s.today(1).await;
    assert_eq!(outlet(&first.data, "Kedai Pusat")["businessDate"], today);
    assert_eq!(theirs.dashboard().await["outlets"], json!([]));

    s.sell(1).await;
    let second = mine.next().await;
    assert_eq!(
        (second.event.as_str(), second.id.as_str()),
        ("dashboard", "2")
    );
    assert_eq!(second.data["outlets"][1]["outletId"], id(1));
    assert_eq!(outlet(&second.data, "Kedai Pusat")["totals"], bills(1, 0));
    assert_eq!(outlet(&second.data, "Kedai Cabang")["totals"], bills(0, 0));
    assert_eq!(second.data["allOutlets"], bills(1, 0));
    // The other business hears nothing of it, and the keep-alive is far away.
    theirs.quiet().await;

    // A burst is read once for the sales that arrive together, and the last event has them all.
    for n in 2..=4 {
        s.sell(n).await;
    }
    let last = mine
        .until(|dashboard| dashboard["allOutlets"]["salesCount"] == 4)
        .await;
    assert_eq!(last["allOutlets"], bills(4, 0));
    theirs.quiet().await;
}

#[tokio::test]
async fn a_refused_sale_and_a_sale_seen_again_send_no_event() {
    let mut s = Shop::start().await;
    let token = s.app_token(EMAIL).await;
    let served = s.serve().await;
    let mut events = served.stream(&token).await;
    events.dashboard().await;

    // A quantity of 1.5 is a payload the server cannot read, so the sale is quarantined.
    let unreadable = changed(
        bill(&s.ctx, &s.cash, 1, 1),
        &[("/lines/0/quantity", json!(1.5))],
    );
    assert_eq!(s.push(unreadable).await, ["quarantined"]);
    events.quiet().await;

    s.sell(2).await;
    let applied = events.dashboard().await;
    assert_eq!(applied["allOutlets"], bills(1, 0));

    // The same operation again is a duplicate, and the same sale in a new operation is held
    // already. The server counts a sale once and announces it once.
    let operation = s.ctx.sale(s.next, bill(&s.ctx, &s.cash, 3, 1));
    s.next += 1;
    let reply = s.f.push(&s.till, std::slice::from_ref(&operation), 0).await;
    assert_eq!(statuses(&reply), ["applied"]);
    events.dashboard().await;
    let reply = s.f.push(&s.till, &[operation], 0).await;
    assert_eq!(statuses(&reply), ["duplicate"]);
    events.quiet().await;
    s.push(bill(&s.ctx, &s.cash, 3, 1)).await;
    events.quiet().await;
}

#[tokio::test]
async fn a_refund_made_today_is_sent_on_the_business_date_of_the_refund() {
    let mut s = Shop::start().await;
    s.sell(1).await;
    let token = s.app_token(EMAIL).await;
    let served = s.serve().await;
    let mut events = served.stream(&token).await;
    assert_eq!(events.dashboard().await["allOutlets"], bills(1, 0));

    let refund = json!({
        "id": id(8001),
        "reason": "customer_returned",
        "note": null,
        "lines": [{"saleLineId": id(5001), "quantity": 1, "stockAction": "waste"}],
        "tenderId": s.cash,
        "referenceNumber": null,
        "shiftId": id(1001),
    });
    let path = format!("/sales/{}/refunds", id(4001));
    created(&s.f.post(&path, &s.owner, &refund).await);
    let after = events.dashboard().await;
    assert_eq!(after["allOutlets"], bills(1, 1));
    // The sales stay as they were: refunds are not taken off.
    assert_eq!(
        outlet(&after, "Kedai Pusat")["totals"]["totalAmount"],
        44_000
    );
    assert_eq!(
        outlet(&after, "Kedai Pusat")["totals"]["refundAmount"],
        22_000
    );
}

#[tokio::test]
async fn a_top_up_shows_its_fee_as_sales_and_the_money_apart() {
    let mut s = Shop::start().await;
    let lines = service_lines(1, COFFEE, 1, 100_000, 2_500);
    let sale = paid_sale(&s.ctx, 1, lines, &s.cash, "cash");
    assert_eq!(s.push(sale).await, ["applied"]);
    let token = s.app_token(EMAIL).await;
    let snapshot = s.snapshot(&token).await;
    let totals = &ok(&snapshot)["allOutlets"];
    assert_eq!(totals["totalAmount"], 2_500);
    assert_eq!(totals["passThroughAmount"], 100_000);
}

#[tokio::test]
async fn a_stream_closes_when_its_token_expires() {
    let mut s = Shop::start().await;
    let token = s.app_token(EMAIL).await;
    s.f.run(
        "update credential set expires_at = now() + interval '4 seconds',
                idle_expires_at = now() + interval '4 seconds' where kind = 'app_access'",
    )
    .await;
    let served = s.serve().await;
    let mut events = served.stream(&token).await;
    events.dashboard().await;
    let closing = events.next().await;
    assert_eq!(closing.event, "closing");
    assert_eq!(closing.id, "2");
    assert_eq!(closing.data, json!({"reason": "token_expired"}));
    events.ended().await;
    // The token is gone for a new request too.
    assert_eq!(served.open(&token).await.status(), 401);
}

// The answer of a stream that a limit turns away.
async fn assert_full(response: reqwest::Response) {
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()["retry-after"], "30");
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["errors"][0]["code"], "E-600004");
}

// A stream of `token` once the server has seen that another one ended and gave its place back.
async fn opens_once_a_place_is_free(served: &Served, token: &str) -> reqwest::Response {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let response = served.open(token).await;
        if response.status() == 200 {
            return response;
        }
        assert_eq!(response.status(), 503);
        assert!(Instant::now() < deadline, "the place was never freed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

// The 10 streams one tenant may hold, over 4 sign-ins of `email`, and the last of those tokens.
async fn fill_tenant(s: &Shop, served: &Served, email: &str) -> (Vec<reqwest::Response>, String) {
    let mut open = Vec::new();
    let mut last = String::new();
    for streams in [3, 3, 3, 1] {
        last = s.app_token(email).await;
        for _ in 0..streams {
            let response = served.open(&last).await;
            assert_eq!(response.status(), 200);
            open.push(response);
        }
    }
    (open, last)
}

#[tokio::test]
async fn a_sign_in_holds_three_streams_and_a_tenant_ten() {
    let mut s = Shop::start().await;
    sign_up(&s.f.app, &mut s.f.inbox, OTHER_EMAIL).await;
    let served = s.serve().await;
    let first = s.app_token(EMAIL).await;
    let mut open = Vec::new();
    for _ in 0..3 {
        let response = served.open(&first).await;
        assert_eq!(response.status(), 200);
        open.push(response);
    }
    assert_full(served.open(&first).await).await;

    // Other sign-ins of the tenant still get their places, up to 10 in all.
    let mut last = String::new();
    for streams in [3, 3, 1] {
        last = s.app_token(EMAIL).await;
        for _ in 0..streams {
            let response = served.open(&last).await;
            assert_eq!(response.status(), 200);
            open.push(response);
        }
    }
    assert_full(served.open(&last).await).await;
    let other = s.app_token(OTHER_EMAIL).await;
    let _theirs = served.stream(&other).await;

    drop(open.pop());
    open.push(opens_once_a_place_is_free(&served, &last).await);
    assert_full(served.open(&last).await).await;
}

#[tokio::test]
async fn only_fifty_streams_are_open_at_once_and_a_closed_one_frees_its_place() {
    let (logs, _guard) = capture_logs();
    let mut s = Shop::start().await;
    let others = [1, 2, 3, 4, 5].map(|n| format!("owner{n}@toko.example"));
    for email in &others {
        sign_up(&s.f.app, &mut s.f.inbox, email).await;
    }
    let served = s.serve().await;
    let (mut open, _) = fill_tenant(&s, &served, EMAIL).await;
    for email in &others[..4] {
        open.extend(fill_tenant(&s, &served, email).await.0);
    }
    assert_eq!(open.len(), 50);

    // A sign-in and a tenant that hold nothing are refused too.
    let token = s.app_token(&others[4]).await;
    assert_full(served.open(&token).await).await;
    // A busy answer is logged, and not as the ERROR that raises an alert.
    assert!(logs.text().contains("response failed"), "{}", logs.text());
    assert!(
        !logs.text().contains(r#""level":"ERROR""#),
        "{}",
        logs.text()
    );
    // A caller with no token learns nothing of the places, and a cookie neither.
    let anonymous = served
        .client
        .get(format!("{}{EVENTS}", served.base))
        .send()
        .await
        .unwrap();
    assert_eq!(anonymous.status(), 401);
    let cookie = served
        .client
        .get(format!("{}{EVENTS}", served.base))
        .header("cookie", &s.owner.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(cookie.status(), 401);

    drop(open.pop());
    open.push(opens_once_a_place_is_free(&served, &token).await);
}

#[tokio::test]
async fn the_listener_listens_again_after_its_connection_is_cut() {
    let mut s = Shop::start().await;
    let token = s.app_token(EMAIL).await;
    let served = s.serve().await;
    let mut events = served.stream(&token).await;
    events.dashboard().await;

    let cut: i64 =
        s.f.scalar(
            "select count(pg_terminate_backend(pid)) from pg_stat_activity
             where application_name = 'lumio-api-listen' and datname = current_database()",
        )
        .await;
    assert_eq!(cut, 1);
    // Sales made while it was deaf are not heard, so every stream reads again.
    let again = events.dashboard().await;
    assert_eq!(again["allOutlets"], bills(0, 0));

    s.sell(1).await;
    let sale = events
        .until(|dashboard| dashboard["allOutlets"]["salesCount"] == 1)
        .await;
    assert_eq!(sale["allOutlets"], bills(1, 0));
}

#[tokio::test]
async fn an_open_stream_does_not_hold_the_shutdown() {
    let s = Shop::start().await;
    let token = s.app_token(EMAIL).await;
    let mut served = s.serve().await;
    let mut events = served.stream(&token).await;
    events.dashboard().await;

    let started = Instant::now();
    served.stop.take().unwrap().send(()).unwrap();
    timeout(DRAIN, &mut served.server)
        .await
        .expect("the server did not stop")
        .unwrap()
        .unwrap();
    assert!(started.elapsed() < DRAIN / 2, "{:?}", started.elapsed());
    events.ended().await;
}

#[tokio::test]
async fn only_the_owner_app_with_the_permission_reads_the_dashboard() {
    let mut s = Shop::start().await;
    let token = s.app_token(EMAIL).await;
    let served = s.serve().await;

    // A cookie, a cookie with a token, a till and no credential are no owner app.
    for path in [SNAPSHOT, EVENTS] {
        let cookie = send(
            &s.f.app,
            request(
                Method::GET,
                path,
                Some(&s.owner.cookie),
                Some(&s.owner.csrf),
            ),
        )
        .await;
        assert_not_signed_in(&cookie);
        let mut both = request(Method::GET, path, Some(&s.owner.cookie), None);
        both.headers_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
        assert_not_signed_in(&send(&s.f.app, both).await);
        assert_not_signed_in(&send(&s.f.app, bearer(Method::GET, path, &s.till.access)).await);
        assert_not_signed_in(&send(&s.f.app, request(Method::GET, path, None, None)).await);
    }

    // A cashier has no `reports.view`.
    s.f.add_staff(CASHIER_EMAIL, "Cashier", &[]).await;
    let cashier = s.app_token(CASHIER_EMAIL).await;
    denied(&s.snapshot(&cashier).await);
    let refused = send(&s.f.app, bearer(Method::GET, EVENTS, &cashier)).await;
    denied(&refused);

    // A manager of the first outlet sees that outlet and its sales, and not the other.
    s.f.add_staff(MANAGER_EMAIL, "Manager", &[&id(1)]).await;
    let manager = s.app_token(MANAGER_EMAIL).await;
    s.sell(1).await;
    let snapshot = s.snapshot(&manager).await;
    let result = ok(&snapshot);
    assert_eq!(result["outlets"].as_array().unwrap().len(), 1);
    assert_eq!(result["outlets"][0]["outletName"], "Kedai Pusat");
    assert_eq!(result["allOutlets"], bills(1, 0));
    let mut events = served.stream(&manager).await;
    let first = events.dashboard().await;
    assert_eq!(first["outlets"].as_array().unwrap().len(), 1);
    assert_eq!(first["allOutlets"], bills(1, 0));

    // A tenant that is read only still sees its sales.
    s.f.run("update subscription set trial_ends_at = now() - interval '8 days'")
        .await;
    ok(&s.snapshot(&token).await);
    let mut owner_events = served.stream(&token).await;
    assert_eq!(owner_events.dashboard().await["allOutlets"], bills(1, 0));
}

#[tokio::test]
async fn the_dashboard_and_its_stream_hide_profit_without_costs_view() {
    let mut s = Shop::start().await;
    s.f.type_cost(&s.owner, COFFEE, "8000").await;
    s.sell(1).await;
    s.f.add_staff(MANAGER_EMAIL, "Manager", &[]).await;
    s.f.take_from_managers("costs.view").await;
    let served = s.serve().await;
    for (email, shown) in [
        (EMAIL, [json!("16000"), json!("24000"), json!(0)]),
        (MANAGER_EMAIL, [Value::Null, Value::Null, Value::Null]),
    ] {
        let token = s.app_token(email).await;
        let snapshot = ok(&s.snapshot(&token).await).clone();
        let event = served.stream(&token).await.dashboard().await;
        for dashboard in [snapshot, event] {
            for totals in [
                &dashboard["allOutlets"],
                &outlet(&dashboard, "Kedai Pusat")["totals"],
            ] {
                assert_eq!(totals["totalAmount"], 44_000);
                assert_eq!(PROFIT_FIELDS.map(|field| totals[field].clone()), shown);
            }
        }
    }
}

#[tokio::test]
async fn each_outlet_shows_its_own_business_date_and_an_archived_outlet_only_while_it_sells() {
    let mut s = Shop::start().await;
    let token = s.app_token(EMAIL).await;
    s.f.add_outlet(&s.owner, 3, "Gudang lama").await;
    s.f.add_outlet(&s.owner, 4, "Kios lama").await;
    // Two outlets whose current business dates differ at any time of day. A cut-off of 23:59
    // puts the second on the day before the first. From 21:59 in Jakarta, when Jayapura is a
    // minute from midnight or past it, the cut-offs swap to keep them apart.
    s.f.run(&format!(
        "update outlet_business_day set time_zone = 'Asia/Jakarta', business_day_cutoff = '00:00'
             where outlet_id = '{first}';
         update outlet_business_day set time_zone = 'Asia/Jayapura', business_day_cutoff = '23:59'
             where outlet_id = '{second}';",
        first = id(1),
        second = id(2),
    ))
    .await;
    let local: String =
        s.f.scalar("select to_char(now() at time zone 'Asia/Jakarta', 'HH24:MI')")
            .await;
    if local.as_str() >= "21:59" {
        s.f.run(&format!(
            "update outlet_business_day set business_day_cutoff = '23:59' where outlet_id = '{}';
             update outlet_business_day set business_day_cutoff = '00:00' where outlet_id = '{}';",
            id(1),
            id(2),
        ))
        .await;
    }
    let (first_date, second_date) = (s.today(1).await, s.today(2).await);
    assert_ne!(first_date, second_date);

    // Rollup rows on the current date of each outlet, one on its previous day, and a sale of the
    // archived outlet that still pushes.
    s.f.run(&format!(
        "insert into daily_sales_rollup (tenant_id, business_date, outlet_id, sales_count,
                                        items_amount, discount_amount, tax_amount, total_amount,
                                        refund_amount, refund_tax_amount)
         select tenant_id, '{first_date}'::date, '{first}'::uuid, 2, 10000, 1000, 900, 9900, 100, 10
         from outlet where id = '{first}'
         union all
         select tenant_id, '{second_date}'::date, '{second}'::uuid, 3, 7000, 0, 636, 7000, 0, 0
         from outlet where id = '{second}'
         union all
         select tenant_id, '{first_date}'::date - 1, '{first}'::uuid, 9, 90000, 0, 0, 90000, 0, 0
         from outlet where id = '{first}'
         union all
         select tenant_id, business_date(now(), id), id, 1, 500, 0, 0, 500, 0, 0
         from outlet where id = '{third}';
         update outlet set archived_at = now() where id in ('{third}', '{fourth}')",
        first = id(1),
        second = id(2),
        third = id(3),
        fourth = id(4),
    ))
    .await;

    let snapshot = s.snapshot(&token).await;
    let result = ok(&snapshot);
    let names: Vec<&str> = result["outlets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|outlet| outlet["outletName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Gudang lama", "Kedai Cabang", "Kedai Pusat"]);
    assert_eq!(outlet(result, "Kedai Pusat")["businessDate"], first_date);
    assert_eq!(outlet(result, "Kedai Cabang")["businessDate"], second_date);
    assert_eq!(
        outlet(result, "Kedai Pusat")["totals"],
        json!({
            "salesCount": 2, "itemsAmount": 10_000, "discountAmount": 1_000, "taxAmount": 900,
            "totalAmount": 9_900, "salesExcludingTaxAmount": 9_000, "refundAmount": 100,
            "refundTaxAmount": 10, "passThroughAmount": 0, "costAmount": "0",
            "grossProfitAmount": "0", "uncostedAmount": 8_910,
        })
    );
    assert_eq!(outlet(result, "Kedai Cabang")["totals"]["salesCount"], 3);
    assert_eq!(outlet(result, "Gudang lama")["totals"]["totalAmount"], 500);
    // The sum of the three, each on its own date, and not the day before.
    assert_eq!(
        result["allOutlets"],
        json!({
            "salesCount": 6, "itemsAmount": 17_500, "discountAmount": 1_000, "taxAmount": 1_536,
            "totalAmount": 17_400, "salesExcludingTaxAmount": 15_864, "refundAmount": 100,
            "refundTaxAmount": 10, "passThroughAmount": 0, "costAmount": "0",
            "grossProfitAmount": "0", "uncostedAmount": 15_774,
        })
    );
    assert_eq!(snapshot.body["meta"], json!({}));
    assert_eq!(snapshot.headers["cache-control"], "no-store");
}
