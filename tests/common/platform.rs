// The console of Lumio staff in a test. The role, the person and the session of a `Staff` are rows
// put in by SQL, so a test of one area does not go through the sign-in. An `Invited` and a `Person`
// are for the tests of the way in.

use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header, request},
};
use lumio_api::{
    AppParts, Console, ConsoleKey, MailTransport, WebOrigin,
    db::{self, DatabaseUrl, platform::PlatformDatabase},
};
use pbkdf2::hmac::{Hmac, KeyInit, Mac};
use sea_orm::prelude::Uuid;
use serde_json::{Value, json};
use sha1::Sha1;
use sqlx::PgConnection;

use super::{
    Inbox, PASSWORD, Reply, TestDb, app_of, app_parts, fixture::ok, resend_to, run, scalar, send,
    stand_in, until_waiting,
};

pub const CONSOLE_ORIGIN: &str = "https://console.lumio.test";
pub const CONSOLE_HOST: &str = "console.lumio.test";
pub const CONSOLE_COOKIE: &str = "__Host-lumio_console";
pub const GET_PLATFORM_SESSION: &str = "/platform/auth/get-session";
pub const AUDIT_ENTRIES: &str = "/platform/audit-entries";
pub const AUDIT_ACTORS: &str = "/platform/audit-actors";
pub const PLATFORM_SIGN_IN: &str = "/platform/auth/sign-in";
pub const START_EMAIL_SIGN_IN: &str = "/platform/auth/sign-in/email/start";
pub const CONFIRM_EMAIL_SIGN_IN: &str = "/platform/auth/sign-in/email";
pub const COMPLETE_SIGN_IN: &str = "/platform/auth/sign-in/second-step";
pub const SIGN_IN_COOKIE: &str = "__Host-lumio_console_sign_in";
pub const START_SETUP: &str = "/platform/auth/setup/start";
pub const COMPLETE_SETUP: &str = "/platform/auth/setup";

pub fn console(database: PlatformDatabase) -> Console {
    Console {
        origin: WebOrigin::parse(CONSOLE_ORIGIN).unwrap(),
        database,
        key: ConsoleKey::parse(&"5ec2e7a1".repeat(8)).unwrap(),
    }
}

// The database as the operator role, with the one connection the API gives it.
pub fn operator_database(url: &DatabaseUrl) -> PlatformDatabase {
    PlatformDatabase::new(db::operator_pool(url, "lumio-test"))
}

// The app with the tenants and the console on the same database.
pub fn app_with_console(db: &TestDb) -> Router {
    app_that_mails(db, MailTransport::log())
}

fn app_that_mails(db: &TestDb, mail: MailTransport) -> Router {
    app_of(AppParts {
        mail,
        console: Some(console(operator_database(&db.url("lumio_operator")))),
        ..app_parts(db.database())
    })
}

pub struct Platform {
    pub db: TestDb,
    pub app: Router,
    pub superuser: PgConnection,
}

impl Platform {
    pub async fn start() -> Self {
        Self::on(TestDb::start().await).await
    }

    // The console on a database that holds something already, such as a shop.
    pub async fn on(db: TestDb) -> Self {
        Self {
            app: app_with_console(&db),
            superuser: db.connect("postgres").await,
            db,
        }
    }

    // The emails that `app` sends from now on.
    pub async fn inbox(&mut self) -> Inbox {
        let (endpoint, requests) = stand_in(StatusCode::OK, Duration::ZERO).await;
        self.mail_to(&endpoint);
        Inbox(requests)
    }

    // `app` sends its emails to this URL from now on.
    pub fn mail_to(&mut self, endpoint: &str) {
        self.app = app_that_mails(&self.db, resend_to(endpoint));
    }

    pub async fn owner(&mut self) -> Staff {
        let role = self.owner_role().await;
        self.sign_in(role).await
    }

    // Each call makes a role of its own with these permissions.
    pub async fn staff(&mut self, permissions: &[&str]) -> Staff {
        let role = self.role(permissions).await;
        self.sign_in(role).await
    }

    pub async fn owner_role(&mut self) -> Uuid {
        let owner = "select id from platform_role where is_owner";
        scalar(&mut self.superuser, owner).await
    }

    pub async fn role(&mut self, permissions: &[&str]) -> Uuid {
        sqlx::query_scalar(
            "insert into platform_role (name, permissions) values ('Role ' || $1, $2) returning id",
        )
        .bind(next_number())
        .bind(permissions)
        .fetch_one(&mut self.superuser)
        .await
        .unwrap()
    }

    // A new person with the role and a finished set-up, whose password and second factor are made
    // up, and a session that starts now.
    async fn sign_in(&mut self, role: Uuid) -> Staff {
        let (id, name, token, csrf): (Uuid, String, String, String) = sqlx::query_as(
            "with person as (
                 insert into platform_staff
                     (email, name, role_id, password_hash, totp_seed, totp_last_step)
                 values ('staff-' || $1 || '@lumio.test', 'Staff ' || $1, $2, 'made up',
                     sha256('made up'), 0)
                 returning id, name
             ), secret as (
                 select encode(sha256(uuid_send(gen_random_uuid())), 'hex') as token,
                     encode(sha256(uuid_send(gen_random_uuid())), 'hex') as csrf
             ), session as (
                 insert into platform_session
                     (token_hash, staff_id, csrf_token, idle_expires_at, expires_at)
                 select sha256(convert_to(token, 'UTF8')), person.id, csrf,
                     now() + interval '30 minutes', now() + interval '8 hours'
                 from person, secret
             )
             select person.id, person.name::text, token, csrf from person, secret",
        )
        .bind(next_number())
        .bind(role)
        .fetch_one(&mut self.superuser)
        .await
        .unwrap();
        Staff {
            id,
            name,
            cookie: format!("{CONSOLE_COOKIE}={token}"),
            token,
            csrf,
        }
    }
}

// Names and emails are unique, and a test can make as many people as it likes.
fn next_number() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

// A signed-in member of the Lumio staff.
pub struct Staff {
    pub id: Uuid,
    pub name: String,
    pub token: String,
    pub cookie: String,
    pub csrf: String,
}

impl Staff {
    pub fn get(&self, path: &str) -> Request<Body> {
        self.request(Method::GET, path).body(Body::empty()).unwrap()
    }

    pub fn send(&self, method: Method, path: &str, body: Value) -> Request<Body> {
        self.request(method, path)
            .header(header::CONTENT_TYPE, "application/json")
            .header("x-csrf-token", &self.csrf)
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    fn request(&self, method: Method, path: &str) -> request::Builder {
        on_console(method, path).header(header::COOKIE, &self.cookie)
    }
}

// A request on the host of the console, with no credential.
pub fn on_console(method: Method, path: &str) -> request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, CONSOLE_HOST)
}

// A request of the console from somebody who is not signed in.
pub fn post_on_console(path: &str, body: &Value) -> Request<Body> {
    on_console(Method::POST, path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

// As `post_on_console`, from a browser that holds this cookie.
pub fn post_with_cookie(path: &str, cookie: &str, body: &Value) -> Request<Body> {
    let mut request = post_on_console(path, body);
    let cookie = cookie.parse().unwrap();
    request.headers_mut().insert(header::COOKIE, cookie);
    request
}

// The value of a `Set-Cookie` that stores a session of the console.
pub fn console_cookie(token: &str) -> String {
    format!("{CONSOLE_COOKIE}={token}; Path=/; Max-Age=28800; Secure; HttpOnly; SameSite=Strict")
}

pub const CLEARED_SIGN_IN_COOKIE: &str =
    "__Host-lumio_console_sign_in=; Path=/; Max-Age=0; Secure; HttpOnly; SameSite=Strict";

// Every cookie that an answer sets, in its order.
pub fn cookies_set(reply: &Reply) -> Vec<&str> {
    reply
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .collect()
}

/// The pair of a `Set-Cookie`, as the browser sends it back.
pub fn cookie_pair(set_cookie: &str) -> &str {
    set_cookie.split_once(';').unwrap().0
}

/// The code in the text of a sign-in email.
pub fn emailed_code(text: &str) -> &str {
    let (_, rest) = text.split_once("console is ").unwrap();
    &rest[..12]
}

pub fn read_session(cookie: &str) -> Request<Body> {
    get_with_cookie(GET_PLATFORM_SESSION, cookie)
}

pub fn get_with_cookie(path: &str, cookie: &str) -> Request<Body> {
    on_console(Method::GET, path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

// A member of the staff with a set-up link and no access.
pub struct Invited {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub token: String,
}

impl Invited {
    pub fn finish(&self, password: &str, code: &str) -> Value {
        json!({"token": self.token, "password": password, "code": code})
    }
}

// A member of the staff who has finished the set-up with `PASSWORD`.
pub struct Person {
    pub id: Uuid,
    pub email: String,
    pub phone: Authenticator,
    pub recovery_codes: Vec<String>,
}

impl Person {
    pub fn credentials(&self, password: &str, code: &str) -> Value {
        json!({"email": self.email, "password": password, "code": code})
    }
}

impl Platform {
    pub async fn post(&self, path: &str, body: Value) -> Reply {
        send(&self.app, post_on_console(path, &body)).await
    }

    pub async fn invite(&mut self, role: Uuid) -> Invited {
        let (id, name, email, token) = sqlx::query_as(
            "with person as (
                 insert into platform_staff (email, name, role_id)
                 values ('invited-' || $1 || '@lumio.test', 'Invited ' || $1, $2)
                 returning id, name, email
             ), secret as (
                 select encode(sha256(uuid_send(gen_random_uuid())), 'hex') as token
             ), link as (
                 insert into platform_setup_link (staff_id, token_hash, totp_seed, expires_at)
                 select person.id, sha256(convert_to(token, 'UTF8')), sha256('no opening yet'),
                     now() + interval '24 hours'
                 from person, secret
             )
             select person.id, person.name::text, person.email, token from person, secret",
        )
        .bind(next_number())
        .bind(role)
        .fetch_one(&mut self.superuser)
        .await
        .unwrap();
        Invited {
            id,
            name,
            email,
            token,
        }
    }

    // Opens the link as its page does, and gives the authenticator app the secret.
    pub async fn open(&self, invited: &Invited) -> Authenticator {
        let reply = self
            .post(START_SETUP, json!({"token": invited.token}))
            .await;
        Authenticator::with_secret(ok(&reply)["secret"].as_str().unwrap())
    }

    pub async fn person(&mut self, role: Uuid) -> Person {
        let invited = self.invite(role).await;
        let phone = self.open(&invited).await;
        let body = invited.finish(PASSWORD, &phone.code(0));
        let reply = self.post(COMPLETE_SETUP, body).await;
        let person = Person {
            id: invited.id,
            email: invited.email,
            phone,
            recovery_codes: serde_json::from_value(ok(&reply)["recoveryCodes"].clone()).unwrap(),
        };
        self.forget_used_codes().await;
        // The set-up signs the person in too, and a test of a sign-in starts without a session.
        run(
            &mut self.superuser,
            &format!(
                "delete from platform_session where staff_id = '{}'",
                invited.id
            ),
        )
        .await;
        person
    }

    // The code of the current 30 seconds passes once more, so a test does not wait for the next.
    pub async fn forget_used_codes(&mut self) {
        run(
            &mut self.superuser,
            "update platform_staff set totp_last_step = 0 where totp_last_step is not null",
        )
        .await;
    }

    // Sends the requests so that each of them waits for the lock on its staff row at the same
    // moment, runs `meanwhile` before they get it, and returns the replies in their order.
    pub async fn send_at_once(
        &mut self,
        requests: Vec<Request<Body>>,
        meanwhile: &str,
    ) -> Vec<Reply> {
        run(
            &mut self.superuser,
            "begin; select from platform_staff for update",
        )
        .await;
        let expected = requests.len() as i64;
        let sent: Vec<_> = requests
            .into_iter()
            .map(|request| {
                // An app has one connection as the operator, so two requests need two apps.
                let app = app_with_console(&self.db);
                tokio::spawn(async move { send(&app, request).await })
            })
            .collect();
        until_waiting(&mut self.db.connect("postgres").await, expected).await;
        run(&mut self.superuser, &format!("{meanwhile}; commit")).await;
        let mut replies = Vec::new();
        for reply in sent {
            replies.push(reply.await.unwrap());
        }
        replies
    }

    // The log so far, oldest first: action, actor, account and details.
    pub async fn log(&mut self) -> Vec<(String, String, Uuid, Value)> {
        let entries: Vec<(String, String, Uuid, String)> = sqlx::query_as(
            "select action, actor::text, staff_id, details::text from platform_audit order by at, id",
        )
        .fetch_all(&mut self.superuser)
        .await
        .unwrap();
        entries
            .into_iter()
            .map(|(action, actor, staff_id, details)| {
                let details = serde_json::from_str(&details).unwrap();
                (action, actor, staff_id, details)
            })
            .collect()
    }
}

// The authenticator app on the phone of a person: RFC 6238, written apart from the code under test.
pub struct Authenticator(Vec<u8>);

impl Authenticator {
    pub fn with_secret(base32: &str) -> Self {
        const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
        let bits: Vec<u8> = base32
            .chars()
            .map(|c| ALPHABET.find(c).unwrap() as u8)
            .flat_map(|value| (0..5).rev().map(move |place| (value >> place) & 1))
            .collect();
        let (bytes, _) = bits.as_chunks::<8>();
        Self(
            bytes
                .iter()
                .map(|byte| byte.iter().fold(0, |byte, bit| (byte << 1) | bit))
                .collect(),
        )
    }

    // What the app shows in the current 30 seconds, or `later` times 30 seconds after them.
    pub fn code(&self, later: i64) -> String {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let step = now.as_secs() as i64 / 30 + later;
        let mut mac = Hmac::<Sha1>::new_from_slice(&self.0).unwrap();
        mac.update(&step.to_be_bytes());
        let hash = mac.finalize().into_bytes();
        let start = usize::from(hash[19] & 0x0f);
        let word: [u8; 4] = hash[start..start + 4].try_into().unwrap();
        format!(
            "{:06}",
            (u32::from_be_bytes(word) & 0x7fff_ffff) % 1_000_000
        )
    }

    // 6 digits that the app shows neither now nor in the minutes around now.
    pub fn wrong_code(&self) -> String {
        let near: Vec<_> = (-4..=4).map(|later| self.code(later)).collect();
        (0..)
            .map(|digits| format!("{digits:06}"))
            .find(|code| !near.contains(code))
            .unwrap()
    }
}
