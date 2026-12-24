// A business signed up through the API, with the helpers that the tests of one area share.

use std::time::Duration;

use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use lumio_api::PhotoStorage;
use serde_json::{Value, json};
use sqlx::PgConnection;

use super::{
    APP_SIGN_IN, DEVICE_KEY_A, EMAIL, Inbox, PASSWORD, Reply, SIGN_IN, SignedIn, TestDb,
    app_with_inbox, app_with_photos, app_with_slow_pins, post_json, run, scalar, send, sign_up,
    until_waiting,
};

pub struct Fixture {
    pub db: TestDb,
    pub app: Router,
    pub inbox: Inbox,
    pub superuser: PgConnection,
}

// The tokens of one sign-in of the owner app.
pub struct AppTokens {
    pub access: String,
    pub refresh: String,
}

impl Fixture {
    pub async fn signed_up() -> Self {
        let db = TestDb::start().await;
        let (app, mut inbox) = app_with_inbox(db.database()).await;
        let superuser = db.connect("postgres").await;
        sign_up(&app, &mut inbox, EMAIL).await;
        Self {
            db,
            app,
            inbox,
            superuser,
        }
    }

    // The same business behind an app whose PIN verifiers use `pin_iterations` rounds.
    pub fn with_slow_pins(mut self, pin_iterations: u32) -> Self {
        self.app = app_with_slow_pins(self.db.database(), pin_iterations);
        self
    }

    // The same business behind an app that stores item photos in `photos`.
    pub fn with_photos(mut self, photos: PhotoStorage) -> Self {
        self.app = app_with_photos(self.db.database(), photos);
        self
    }

    // A PUT whose body is a file, with the content type a client declared, or none.
    pub async fn put_file(
        &self,
        path: &str,
        who: &SignedIn,
        content_type: Option<&str>,
        bytes: Vec<u8>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(Method::PUT)
            .uri(path)
            .header(header::COOKIE, &who.cookie)
            .header("x-csrf-token", &who.csrf);
        if let Some(content_type) = content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        send(&self.app, builder.body(Body::from(bytes)).unwrap()).await
    }

    pub async fn sign_in(&self, email: &str) -> SignedIn {
        let reply = post_json(
            &self.app,
            SIGN_IN,
            json!({"email": email, "password": PASSWORD}),
        )
        .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        SignedIn::of(&reply)
    }

    // Another staff profile of the first tenant, who signs in with the same password. It works in
    // the outlets named, or in all when none is.
    pub async fn add_staff(&mut self, email: &str, role: &str, outlets: &[&str]) -> SignedIn {
        let staff: String = self
            .scalar(&format!(
                "with a as (
                     insert into account (tenant_id, email, password_hash)
                     select tenant_id, '{email}', password_hash from account where email = '{EMAIL}'
                     returning id, tenant_id)
                 insert into staff (tenant_id, name, role_id, has_all_outlets, account_id)
                 select a.tenant_id, '{email}', r.id, {}, a.id
                 from a join role r on r.tenant_id = a.tenant_id and r.name = '{role}'
                 returning id::text",
                outlets.is_empty()
            ))
            .await;
        for outlet in outlets {
            self.run(&format!(
                "insert into staff_outlet (tenant_id, staff_id, outlet_id)
                 select tenant_id, '{staff}', '{outlet}' from staff where id = '{staff}'"
            ))
            .await;
        }
        self.sign_in(email).await
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        who: &SignedIn,
        body: Option<&Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, &who.cookie)
            .header("x-csrf-token", &who.csrf);
        let body = match body {
            Some(body) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        send(&self.app, builder.body(body).unwrap()).await
    }

    pub async fn get(&self, path: &str, who: &SignedIn) -> Reply {
        self.call(Method::GET, path, who, None).await
    }

    pub async fn post(&self, path: &str, who: &SignedIn, body: &Value) -> Reply {
        self.call(Method::POST, path, who, Some(body)).await
    }

    // Signs the person in to the owner app, with the password the tests give every account.
    pub async fn sign_in_app(&self, email: &str) -> AppTokens {
        let reply = post_json(
            &self.app,
            APP_SIGN_IN,
            json!({"email": email, "password": PASSWORD}),
        )
        .await;
        let result = ok(&reply);
        AppTokens {
            access: result["accessToken"].as_str().unwrap().to_owned(),
            refresh: result["refreshToken"].as_str().unwrap().to_owned(),
        }
    }

    pub async fn put(&self, path: &str, who: &SignedIn, body: &Value) -> Reply {
        self.call(Method::PUT, path, who, Some(body)).await
    }

    // Replaces the item with the same fields and this typed cost.
    pub async fn type_cost(&self, who: &SignedIn, item: u32, cost: &str) {
        let path = item_path(item);
        let mut body = ok(&self.get(&path, who).await).clone();
        body["costAmount"] = json!(cost);
        ok(&self.put(&path, who, &body).await);
    }

    pub async fn patch(&self, path: &str, who: &SignedIn, body: &Value) -> Reply {
        self.call(Method::PATCH, path, who, Some(body)).await
    }

    pub async fn delete(&self, path: &str, who: &SignedIn) -> Reply {
        self.call(Method::DELETE, path, who, None).await
    }

    pub async fn run(&mut self, sql: &str) {
        run(&mut self.superuser, sql).await;
    }

    pub async fn scalar<T>(&mut self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        scalar(&mut self.superuser, sql).await
    }

    // A second connection that has begun a transaction and run `sql`, so a request that needs the
    // same lock waits until `commit_later` commits it.
    pub async fn hold(&self, sql: &str) -> PgConnection {
        let mut held = self.db.connect("postgres").await;
        run(&mut held, "begin").await;
        run(&mut held, sql).await;
        held
    }

    // Creates an outlet and checks that it answered 201.
    pub async fn add_outlet(&self, who: &SignedIn, number: u32, name: &str) {
        let body = json!({"id": id(number), "name": name, "timeZone": "Asia/Jakarta"});
        created(&self.post("/outlets", who, &body).await);
    }

    // Deactivates a staff profile of the tenant.
    pub async fn deactivate(&self, who: &SignedIn, number: u32) -> Reply {
        let path = format!("/staff/{}/deactivate", id(number));
        self.post(&path, who, &json!({})).await
    }

    // Puts a device with each letter in the outlet, straight into the table.
    pub async fn add_devices(&mut self, outlet: u32, letters: &[&str]) {
        self.run(&format!(
            "insert into device (tenant_id, outlet_id, name, public_key, device_letter)
             select o.tenant_id, o.id, 'Till ' || l, decode('{}', 'base64'), l
             from outlet o, unnest(array[{}]) l where o.id = '{}'",
            DEVICE_KEY_A.trim(),
            letters
                .iter()
                .map(|letter| format!("'{letter}'"))
                .collect::<Vec<_>>()
                .join(","),
            id(outlet),
        ))
        .await;
    }

    // The id of the device with the letter in the outlet.
    pub async fn device_id(&mut self, outlet: u32, letter: &str) -> String {
        self.scalar(&format!(
            "select id::text from device where outlet_id = '{}' and device_letter = '{letter}'",
            id(outlet)
        ))
        .await
    }

    // Creates a staff profile and checks that it answered 201. The outlet numbers are `id` numbers,
    // and no outlet means all of them.
    pub async fn create_profile(&self, who: &SignedIn, number: u32, role: &str, outlets: &[u32]) {
        let outlet_ids: Vec<String> = outlets.iter().map(|outlet| id(*outlet)).collect();
        let body = json!({
            "id": id(number),
            "name": format!("Profile {number}"),
            "roleId": role,
            "hasAllOutlets": outlets.is_empty(),
            "outletIds": outlet_ids,
        });
        created(&self.post("/staff", who, &body).await);
    }

    // The number of rows in a table, over all tenants.
    pub async fn count(&mut self, table: &str) -> i64 {
        self.scalar(&format!("select count(*) from {table}")).await
    }

    pub async fn audit_entries(&mut self, action: &str) -> i64 {
        self.scalar(&format!(
            "select count(*) from audit_event where action = '{action}'"
        ))
        .await
    }

    // The `before` and `after` of the latest entry of the action.
    pub async fn audit_values(&mut self, action: &str) -> (Option<Value>, Option<Value>) {
        let (before, after): (Option<String>, Option<String>) = sqlx::query_as(
            "select before::text, after::text from audit_event where action = $1
             order by id desc limit 1",
        )
        .bind(action)
        .fetch_one(&mut self.superuser)
        .await
        .unwrap();
        let parse = |text: Option<String>| text.map(|text| serde_json::from_str(&text).unwrap());
        (parse(before), parse(after))
    }

    // Takes the permission from the Manager role.
    pub async fn take_from_managers(&mut self, permission: &str) {
        self.run(&format!(
            "update role set permissions = array_remove(permissions, '{permission}')
             where name = 'Manager'"
        ))
        .await;
    }

    // The id of a role of the first tenant, by name.
    pub async fn role_id(&mut self, name: &str) -> String {
        self.scalar(&format!("select id::text from role where name = '{name}'"))
            .await
    }
}

pub fn ok(reply: &Reply) -> &Value {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.body["success"], true);
    assert_eq!(reply.body["errors"], json!([]));
    &reply.body["result"]
}

// The string field `key` of every row of an array result.
pub fn column<'a>(rows: &'a Value, key: &str) -> Vec<&'a str> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| row[key].as_str().unwrap())
        .collect()
}

pub fn created(reply: &Reply) -> &Value {
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    assert_eq!(reply.body["success"], true);
    &reply.body["result"]
}

pub const PROFIT_FIELDS: [&str; 3] = ["costAmount", "grossProfitAmount", "uncostedAmount"];

// The profit fields of the totals of a day. The item rows of the day must add up to them.
pub fn profit(totals: &Value, items: &Value) -> Value {
    let amount = |value: &Value| -> f64 {
        let text = value.to_string();
        text.trim_matches('"').parse().unwrap()
    };
    for field in PROFIT_FIELDS {
        let rows = items.as_array().unwrap().iter();
        let sum: f64 = rows.map(|row| amount(&row[field])).sum();
        assert_eq!(sum, amount(&totals[field]), "{field}: {totals} {items}");
    }
    json!(PROFIT_FIELDS.map(|field| &totals[field]))
}

// The path of the operation that archives the outlet with the `id` number.
pub fn archive_path(number: u32) -> String {
    format!("/outlets/{}/archive", id(number))
}

pub const CATEGORIES: &str = "/categories";
pub const ITEMS: &str = "/items";

pub fn category_path(number: u32) -> String {
    format!("{CATEGORIES}/{}", id(number))
}

pub fn item_path(number: u32) -> String {
    format!("{ITEMS}/{}", id(number))
}

// An item body with every field a replace needs, so `replace_of` of it is valid too.
pub fn item(number: u32, name: &str) -> Value {
    json!({
        "id": id(number), "name": name, "categoryId": null, "barcode": null, "price": 8000,
        "costAmount": null, "unit": "pcs", "isStocked": false, "isIngredient": false, "isTaxed": true,
        "isActive": true, "saleKind": "goods", "modifierGroupIds": [], "unavailableOutletIds": [],
    })
}

// An ingredient: an item that is not sold, so it has no price.
pub fn ingredient(number: u32, name: &str) -> Value {
    let mut body = item(number, name);
    body["isIngredient"] = json!(true);
    body["price"] = Value::Null;
    body
}

pub const GROUPS: &str = "/modifier-groups";

pub fn group_path(number: u32) -> String {
    format!("{GROUPS}/{}", id(number))
}

pub fn recipes_path(number: u32) -> String {
    format!("{ITEMS}/{}/recipe-versions", id(number))
}

// An option of a modifier group body, on and with the amounts given.
pub fn option(name: &str, price_delta: i64, deltas: Vec<Value>) -> Value {
    json!({"name": name, "priceDelta": price_delta, "isActive": true, "ingredientDeltas": deltas})
}

// The body of a replace: the same fields without the `id`.
pub fn replace_of(body: &Value) -> Value {
    let mut body = body.clone();
    body.as_object_mut().unwrap().remove("id");
    body
}

// An id of the tests: the same shape as the ones clients make, and distinct per number.
pub fn id(number: u32) -> String {
    format!("0196a3f0-7b3c-7d2e-9c1a-{number:012x}")
}

// Commits the transaction of `held` after a pause, long enough for the waiting request to start.
pub async fn commit_later(held: &mut PgConnection) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    run(held, "commit").await;
}

// Commits the transaction of `held` once `count` requests wait for a lock.
pub async fn commit_once_waiting(f: &Fixture, held: &mut PgConnection, count: i64) {
    let mut watch = f.db.connect("postgres").await;
    until_waiting(&mut watch, count).await;
    run(held, "commit").await;
}
