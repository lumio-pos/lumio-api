// The HTTP side of the run: the web back office as the owner, a cashier device that enrols and
// pushes, and the two reads and writes the owner keeps making while the tills drain.

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, EncodingKey, crypto};
use reqwest::{Client, Response, header};
use serde_json::{Value, json};
use tokio::{sync::watch, time::MissedTickBehavior};

use crate::{
    LoadError,
    sales::{self, Backlog, Deduction, Menu, Setup, catalogue_id},
};

const CLIENT_VERSION: &str = "1.4.2";
// The most operations in one request (`src/api/sync/budget.rs`).
const BATCH: usize = 50;
// A till keeps trying, so a batch that is refused this often is a failure of the run and is said so.
const MAX_ATTEMPTS: u32 = 100;
// The most lines of a stock receipt (`src/api/stock/writes.rs`).
const RECEIPT_LINES: usize = 200;
const SERVER_ERRORS_PER_BATCH: u32 = 3;
const SERVER_ERROR_PAUSE: Duration = Duration::from_secs(2);
const DEFAULT_RETRY_AFTER_SECONDS: u64 = 2;
const READ_EVERY: Duration = Duration::from_millis(500);
const RECEIPT_EVERY: Duration = Duration::from_secs(1);
const BODY_SNIPPET: usize = 300;

// Test keys only, as `tests/fixtures/device_keys/README.md` says. Devices take them in turn.
pub struct Key {
    pem: &'static str,
    public: &'static str,
}

pub static KEYS: [Key; 2] = [
    Key {
        pem: include_str!("../../tests/fixtures/device_keys/device_a.key.pem"),
        public: include_str!("../../tests/fixtures/device_keys/device_a.spki.b64"),
    },
    Key {
        pem: include_str!("../../tests/fixtures/device_keys/device_b.key.pem"),
        public: include_str!("../../tests/fixtures/device_keys/device_b.spki.b64"),
    },
];

fn snippet(text: &str) -> String {
    text.chars().take(BODY_SNIPPET).collect()
}

fn now_seconds() -> u64 {
    (crate::now_ms() / 1000) as u64
}

fn text(value: &Value, what: &str) -> Result<String, LoadError> {
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| LoadError::Setup(format!("the reply has no {what}")))
}

// The `result` of a reply that answered one of the statuses in `ok`.
async fn result_of(what: &str, response: Response, ok: &[u16]) -> Result<Value, LoadError> {
    let status = response.status().as_u16();
    let body = response.text().await?;
    if !ok.contains(&status) {
        return Err(LoadError::Reply {
            what: what.to_owned(),
            status,
            body: snippet(&body),
        });
    }
    let mut reply: Value = serde_json::from_str(&body)?;
    Ok(reply["result"].take())
}

// A request that needs no session: the sign-up, the sign-in and the calls of a device.
pub async fn open_post(
    http: &Client,
    base: &str,
    what: &str,
    path: &str,
    body: &Value,
) -> Result<Value, LoadError> {
    let response = http.post(format!("{base}{path}")).json(body).send().await?;
    result_of(what, response, &[200, 201]).await
}

// The owner in the web back office.
#[derive(Clone)]
pub struct Web {
    http: Client,
    base: String,
    cookie: String,
    csrf: String,
}

impl Web {
    pub async fn sign_in(
        http: &Client,
        base: &str,
        email: &str,
        password: &str,
    ) -> Result<Self, LoadError> {
        let response = http
            .post(format!("{base}/api/auth/sign-in/email"))
            .json(&json!({"email": email, "password": password}))
            .send()
            .await?;
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(str::to_owned)
            .ok_or_else(|| LoadError::Setup("the sign-in set no cookie".to_owned()))?;
        let result = result_of("sign in", response, &[200]).await?;
        Ok(Self {
            http: http.clone(),
            base: base.to_owned(),
            cookie,
            csrf: text(&result["csrfToken"], "csrfToken")?,
        })
    }

    pub async fn get(&self, what: &str, path: &str) -> Result<Value, LoadError> {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .header(header::COOKIE, &self.cookie)
            .send()
            .await?;
        result_of(what, response, &[200]).await
    }

    pub async fn post(&self, what: &str, path: &str, body: &Value) -> Result<Value, LoadError> {
        let response = self
            .http
            .post(format!("{}{path}", self.base))
            .header(header::COOKIE, &self.cookie)
            .header("x-csrf-token", &self.csrf)
            .json(body)
            .send()
            .await?;
        result_of(what, response, &[200, 201]).await
    }
}

pub async fn create_outlet(web: &Web) -> Result<(), LoadError> {
    let body = json!({
        "id": catalogue_id(sales::OUTLET), "name": "Kedai load test", "timeZone": "Asia/Jakarta",
    });
    web.post("create outlet", "/api/outlets", &body).await?;
    Ok(())
}

// Makes the items, the options, the recipes, the discounts and the QRIS tender through the routes
// of the back office, and returns the ids the server made.
pub async fn build_catalogue(
    web: &Web,
    setup: &Setup,
    cash_tender: String,
) -> Result<Menu, LoadError> {
    for body in &setup.ingredients {
        web.post("create ingredient", "/api/items", body).await?;
    }
    let mut options = BTreeMap::new();
    for body in &setup.groups {
        let group = web
            .post("create modifier group", "/api/modifier-groups", body)
            .await?;
        for option in group["options"].as_array().into_iter().flatten() {
            options.insert(
                text(&option["name"], "option name")?,
                text(&option["id"], "option id")?,
            );
        }
    }
    for body in &setup.items {
        web.post("create item", "/api/items", body).await?;
    }
    for (item, body) in &setup.recipes {
        let path = format!("/api/items/{item}/recipe-versions");
        web.post("create recipe", &path, body).await?;
    }
    for body in &setup.discounts {
        web.post("create discount", "/api/discounts", body).await?;
    }
    web.post("create tender", "/api/tenders", &setup.tender)
        .await?;
    Menu::new(cash_tender, &options)
        .ok_or_else(|| LoadError::Setup("an option the tills sell is missing".to_owned()))
}

// Goods receipts of what the sales will take out and a tenth more, so every level starts above
// zero and every average cost is above zero. A receipt holds up to 200 lines, so there are
// several. Returns the quantity received per item, in thousandths.
pub async fn receive_stock(
    web: &Web,
    setup: &Setup,
    deduction: &Deduction,
) -> Result<BTreeMap<u64, i128>, LoadError> {
    let mut received = BTreeMap::new();
    let mut lines = Vec::new();
    for (item, milli) in &deduction.milli {
        let quantity = milli + milli / 10 + 1_000;
        let cost = setup
            .costs
            .get(item)
            .ok_or_else(|| LoadError::Setup(format!("item {item} has no unit cost")))?;
        received.insert(*item, quantity);
        lines.push(json!({
            "itemId": catalogue_id(*item), "quantity": sales::decimal(quantity),
            "unitCostAmount": cost,
        }));
    }
    let path = format!(
        "/api/outlets/{}/stock-receipts",
        catalogue_id(sales::OUTLET)
    );
    for (number, chunk) in lines.chunks(RECEIPT_LINES).enumerate() {
        let body = json!({
            "id": sales::setup_receipt_id(number as u64), "reference": null, "note": null,
            "lines": chunk,
        });
        web.post("receive stock", &path, &body).await?;
    }
    Ok(received)
}

fn sign(key: &Key, claims: &Value) -> Result<String, LoadError> {
    let pem: String = key
        .pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = STANDARD
        .decode(pem)
        .map_err(|error| LoadError::Setup(format!("the device key: {error}")))?;
    let encode = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let input = format!(
        "{}.{}",
        encode(&json!({"alg": "ES256", "typ": "JWT"})),
        encode(claims)
    );
    let signature = crypto::sign(
        input.as_bytes(),
        &EncodingKey::from_ec_der(&der),
        Algorithm::ES256,
    )
    .map_err(|error| LoadError::Setup(format!("the device proof: {error}")))?;
    Ok(format!("{input}.{signature}"))
}

// An enrolled cashier device and its tokens.
pub struct Device {
    pub number: u64,
    pub letter: char,
    pub epoch: String,
    id: String,
    key: &'static Key,
    access: String,
    refresh: String,
    refresh_id: String,
}

impl Device {
    pub fn id(&self) -> &str {
        &self.id
    }

    // Makes an enrolment code in the outlet and enrols with it.
    pub async fn enrol(web: &Web, number: u64, key: &'static Key) -> Result<Self, LoadError> {
        let path = format!(
            "/api/outlets/{}/enrolment-codes",
            catalogue_id(sales::OUTLET)
        );
        let code = text(
            &web.post("enrolment code", &path, &json!({})).await?["code"],
            "code",
        )?;
        let body = json!({
            "code": code, "publicKey": key.public.trim(),
            "proof": sign(key, &json!({"code": code, "iat": now_seconds()}))?,
        });
        let reply = open_post(&web.http, &web.base, "enrol", "/api/devices/enrol", &body).await?;
        let letter = text(&reply["device"]["deviceLetter"], "deviceLetter")?
            .chars()
            .next()
            .ok_or_else(|| LoadError::Setup("the device letter is empty".to_owned()))?;
        Ok(Self {
            number,
            letter,
            epoch: text(&reply["deviceEpoch"], "deviceEpoch")?,
            id: text(&reply["device"]["id"], "device id")?,
            key,
            access: text(&reply["tokens"]["accessToken"], "accessToken")?,
            refresh: text(&reply["tokens"]["refreshToken"], "refreshToken")?,
            refresh_id: text(&reply["tokens"]["refreshTokenId"], "refreshTokenId")?,
        })
    }

    // A refresh token works once, so this is safe only between the pushes of one device.
    async fn renew(&mut self, http: &Client, base: &str) -> Result<(), LoadError> {
        let proof = sign(
            self.key,
            &json!({
                "deviceId": self.id, "refreshTokenId": self.refresh_id, "iat": now_seconds(),
            }),
        )?;
        let body = json!({"refreshToken": self.refresh, "proof": proof});
        let pair = open_post(http, base, "refresh", "/api/devices/refresh", &body).await?;
        self.access = text(&pair["accessToken"], "accessToken")?;
        self.refresh = text(&pair["refreshToken"], "refreshToken")?;
        self.refresh_id = text(&pair["refreshTokenId"], "refreshTokenId")?;
        Ok(())
    }
}

// What the server must answer for every operation of a log.
#[derive(Clone, Copy)]
pub enum Expect {
    Applied,
    Duplicate,
}

impl Expect {
    fn status(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Duplicate => "duplicate",
        }
    }
}

#[derive(Default)]
pub struct Stats {
    pub elapsed: Duration,
    pub requests: u64,
    pub throttled: u64,
    pub server_errors: u64,
    pub refreshes: u64,
    pub largest_body: usize,
    // How long each batch took from its first send to its answer, the waits after a 429 included.
    pub batch_times: Vec<Duration>,
    // Batches that the server stopped part way, answering the rest `not_processed`.
    pub cut_batches: u64,
    // From sending a request that answered 200 to the end of its body.
    pub latencies: Vec<Duration>,
    pub failures: Vec<String>,
}

impl Stats {
    // The longest a batch took, which is where a till that waited for its place shows.
    pub fn longest_batch(&self) -> Duration {
        self.batch_times.iter().max().copied().unwrap_or_default()
    }
}

// Pushes the log of a device in batches, one request in flight, as a till does. It waits when it
// is told to, resends a batch after a server error, sends again from the first operation that the
// server left `not_processed`, and stops at the first answer a till could not live with, which it
// records as a failure.
pub async fn drain(
    http: Client,
    base: String,
    mut device: Device,
    backlog: Backlog,
    expect: Expect,
) -> (Device, Stats) {
    let started = Instant::now();
    let mut stats = Stats::default();
    let total = backlog.total_ops();
    let mut next = 0;
    while next < total {
        let end = (next + BATCH).min(total);
        let operations: Vec<Value> = (next..end).map(|k| backlog.op(k)).collect();
        let body = json!({
            "deviceEpoch": device.epoch, "clientVersion": CLIENT_VERSION,
            "operations": operations, "pendingOperationCount": total - end,
        });
        let body = match serde_json::to_vec(&body) {
            Ok(body) => body,
            Err(error) => {
                stats.failures.push(error.to_string());
                break;
            }
        };
        stats.largest_body = stats.largest_body.max(body.len());
        let batch_started = Instant::now();
        match push_batch(
            &http,
            &base,
            &mut device,
            &body,
            end - next,
            expect,
            &mut stats,
        )
        .await
        {
            Ok(done) => {
                stats.batch_times.push(batch_started.elapsed());
                if done < end - next {
                    stats.cut_batches += 1;
                }
                next += done;
            }
            Err(failure) => {
                stats
                    .failures
                    .push(format!("device {}: {failure}", device.number));
                break;
            }
        }
    }
    stats.elapsed = started.elapsed();
    (device, stats)
}

async fn push_batch(
    http: &Client,
    base: &str,
    device: &mut Device,
    body: &[u8],
    count: usize,
    expect: Expect,
    stats: &mut Stats,
) -> Result<usize, String> {
    let (mut renewed, mut server_errors) = (false, 0);
    for _ in 0..MAX_ATTEMPTS {
        let sent = Instant::now();
        let response = http
            .post(format!("{base}/api/sync/push"))
            .bearer_auth(&device.access)
            .header("x-lumio-app", "cashier-android")
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .send()
            .await
            .map_err(|error| format!("the push failed: {error}"))?;
        let status = response.status().as_u16();
        let answer = response
            .text()
            .await
            .map_err(|error| format!("the answer failed: {error}"))?;
        stats.requests += 1;
        let reply: Value = serde_json::from_str(&answer).unwrap_or(Value::Null);
        match status {
            200 => {
                stats.latencies.push(sent.elapsed());
                return check_results(&reply["result"]["results"], count, expect);
            }
            429 => {
                stats.throttled += 1;
                let seconds = reply["meta"]["retryAfterSeconds"]
                    .as_u64()
                    .unwrap_or(DEFAULT_RETRY_AFTER_SECONDS);
                tokio::time::sleep(Duration::from_secs(seconds)).await;
            }
            401 if !renewed => {
                device
                    .renew(http, base)
                    .await
                    .map_err(|error| error.to_string())?;
                stats.refreshes += 1;
                renewed = true;
            }
            500..=599 => {
                stats.server_errors += 1;
                server_errors += 1;
                if server_errors >= SERVER_ERRORS_PER_BATCH {
                    return Err(format!("the push answered {status}: {}", snippet(&answer)));
                }
                tokio::time::sleep(SERVER_ERROR_PAUSE).await;
            }
            other => return Err(format!("the push answered {other}: {}", snippet(&answer))),
        }
    }
    Err(format!(
        "the push was refused {MAX_ATTEMPTS} times, which a till would not give up on"
    ))
}

// How many operations from the start of the batch the answer holds as the log expects. An
// operation after them may be `not_processed`, which is a batch that the server stopped.
fn check_results(results: &Value, count: usize, expect: Expect) -> Result<usize, String> {
    let results = results
        .as_array()
        .filter(|results| results.len() == count)
        .ok_or_else(|| format!("the answer holds no list of {count} results"))?;
    let holds = |result: &Value| {
        let clean = result["flags"].as_array().is_some_and(Vec::is_empty);
        result["status"] == expect.status() && (matches!(expect, Expect::Duplicate) || clean)
    };
    let done = results.iter().take_while(|result| holds(result)).count();
    let stopped = matches!(expect, Expect::Applied) && done > 0;
    for (n, result) in results.iter().enumerate().skip(done) {
        if !(stopped && result["status"] == "not_processed") {
            return Err(format!(
                "operation {n} of the batch should be {}: {}",
                expect.status(),
                snippet(&result.to_string())
            ));
        }
    }
    Ok(done)
}

#[derive(Default)]
pub struct Samples {
    pub latencies: Vec<Duration>,
    pub failures: Vec<String>,
    // Calls that the server accepted.
    pub accepted: u64,
    // The longest a call took to be answered, whatever the answer.
    pub longest: Duration,
}

impl Samples {
    fn record(&mut self, started: Instant, outcome: Result<Value, LoadError>) {
        self.longest = self.longest.max(started.elapsed());
        match outcome {
            Ok(_) => {
                self.latencies.push(started.elapsed());
                self.accepted += 1;
            }
            Err(error) => self.failures.push(error.to_string()),
        }
    }
}

// The owner lists the shifts of the outlet every 500 ms until told to stop.
pub async fn read_shifts(web: Web, mut stop: watch::Receiver<bool>) -> Samples {
    let path = format!(
        "/api/shifts?outletId={}&limit=50",
        catalogue_id(sales::OUTLET)
    );
    let mut samples = Samples::default();
    let mut tick = tokio::time::interval(READ_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.changed() => break,
        }
        let started = Instant::now();
        let outcome = web.get("list shifts", &path).await;
        samples.record(started, outcome);
    }
    samples
}

// The owner receives one gram of sugar every second, so each call has to take the stock lock of the
// outlet that a push holds. The count that was accepted goes into the check of the levels. The
// receipts of one phase number from `first`, so no two phases send the same id.
pub async fn receive_sugar(web: Web, mut stop: watch::Receiver<bool>, first: u64) -> Samples {
    let path = format!(
        "/api/outlets/{}/stock-receipts",
        catalogue_id(sales::OUTLET)
    );
    let mut samples = Samples::default();
    let mut tick = tokio::time::interval(RECEIPT_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            _ = stop.changed() => break,
        }
        let body = json!({
            "id": sales::probe_receipt_id(first + samples.accepted + samples.failures.len() as u64),
            "reference": null, "note": null,
            "lines": [{
                "itemId": catalogue_id(sales::SUGAR), "quantity": "1", "unitCostAmount": "12.5",
            }],
        });
        let started = Instant::now();
        let outcome = web.post("receive sugar", &path, &body).await;
        samples.record(started, outcome);
    }
    samples
}
