// What the tests of the operations that a till calls for its staff member share: a shop with a till
// and a cashier, the calls, and whom the audit log names.

use std::convert::Infallible;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::{
    Reply, SignedIn, assert_error,
    device::Till,
    fixture::{Fixture, ITEMS, created, id, item, ok},
    send,
    sync::till_shop,
};

const PIN: &str = "482916";
const CASHIER: u32 = 41;
// The stocked item of the shop.
pub const SUGAR: u32 = 101;

// An operation that a till calls for its staff member, with the action of its audit entry.
pub struct Call {
    pub method: Method,
    pub path: String,
    pub body: Option<Value>,
    pub action: Option<&'static str>,
}

pub fn post(path: String, body: Value, action: &'static str) -> Call {
    Call {
        method: Method::POST,
        path,
        body: Some(body),
        action: Some(action),
    }
}

pub fn put(path: String, body: Value, action: &'static str) -> Call {
    Call {
        method: Method::PUT,
        ..post(path, body, action)
    }
}

pub fn patch(path: String, body: Value, action: &'static str) -> Call {
    Call {
        method: Method::PATCH,
        ..post(path, body, action)
    }
}

pub fn done(reply: &Reply) -> bool {
    matches!(reply.status, StatusCode::OK | StatusCode::CREATED)
}

// The answer to a person who may not act on this till.
pub fn not_on_this_till(reply: &Reply) {
    assert_error(reply, StatusCode::FORBIDDEN, "E-160007", "_root");
}

pub fn staff_of(user: &SignedIn) -> String {
    user.result["staffId"].as_str().unwrap().to_owned()
}

// The statement that gives the permission to the Manager role (`append`) or takes it (`remove`).
pub fn manager_role(change: &str, permission: &str) -> String {
    format!(
        "update role set permissions = array_{change}(permissions, '{permission}')
         where name = 'Manager'"
    )
}

pub struct Shop {
    pub f: Fixture,
    pub owner: SignedIn,
    // Enrolled in the first outlet with the key `KEY_A`.
    pub till: Till,
    // Of the first outlet, with a PIN. The Cashier template records stock and sees no cost.
    pub cashier: String,
}

pub async fn shop() -> Shop {
    let (f, owner, till, _) = till_shop(&["Kedai 1", "Kedai 2"]).await;
    let mut sugar = item(SUGAR, "Sugar");
    sugar["isStocked"] = json!(true);
    created(&f.post(ITEMS, &owner, &sugar).await);
    let mut s = Shop {
        f,
        owner,
        till,
        cashier: id(CASHIER),
    };
    s.profile(CASHIER, "Cashier", &[1]).await;
    s
}

impl Shop {
    // A profile with a PIN that works in the outlets named, or in all of them.
    pub async fn profile(&mut self, number: u32, role: &str, outlets: &[u32]) -> String {
        let role = self.f.role_id(role).await;
        self.f
            .create_profile(&self.owner, number, &role, outlets)
            .await;
        self.set_pin(&id(number)).await;
        id(number)
    }

    pub async fn set_pin(&self, staff: &str) {
        let path = format!("/staff/{staff}/pin");
        ok(&self.f.put(&path, &self.owner, &json!({"pin": PIN})).await);
    }

    // The Owner with a PIN. They work in all outlets, and on a till they hold every permission but
    // `roles.manage`.
    pub async fn owner_on_till(&self) -> String {
        let owner = staff_of(&self.owner);
        self.set_pin(&owner).await;
        owner
    }

    // The records of the calls, made in the back office.
    pub async fn made_by_owner(&self, calls: &[Call]) {
        for call in calls {
            let (method, body) = (call.method.clone(), call.body.as_ref());
            let reply = self.f.call(method, &call.path, &self.owner, body).await;
            assert!(done(&reply), "{} {}", call.path, reply.body);
        }
    }

    pub async fn by_till(&self, call: &Call, proof: Option<&str>) -> Reply {
        self.f
            .call_with_token(
                call.method.clone(),
                &call.path,
                &self.till.access,
                proof,
                call.body.as_ref(),
            )
            .await
    }

    // A write whose body arrives when `change` is done. `change` starts when the API has checked who
    // calls and waits for the body.
    pub async fn by_till_during(
        &self,
        call: &Call,
        proof: &str,
        change: impl Future<Output = ()>,
    ) -> Reply {
        let (pieces, body) = mpsc::channel(1);
        let request = Request::builder()
            .method(call.method.clone())
            .uri(&call.path)
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", self.till.access),
            )
            .header("x-lumio-staff", proof)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from_stream(ReceiverStream::new(body)))
            .unwrap();
        let text = call.body.as_ref().unwrap().to_string();
        let arrive = async move {
            // The channel holds one piece, so there is room for the second when the API has read
            // the first.
            for _ in 0..2 {
                pieces
                    .send(Ok::<_, Infallible>(" ".to_owned()))
                    .await
                    .unwrap();
            }
            change.await;
            pieces.send(Ok(text)).await.unwrap();
        };
        let (reply, ()) = tokio::join!(send(&self.f.app, request), arrive);
        reply
    }

    pub async fn read_by_till(&self, path: &str, proof: Option<&str>) -> Reply {
        let access = &self.till.access;
        self.f
            .call_with_token(Method::GET, path, access, proof, None)
            .await
    }

    // The staff member and the device of the latest entry of the action.
    pub async fn actors(&self, action: &str) -> (Value, Value) {
        let path = format!("/audit-events?limit=1&action={action}");
        let log = self.f.get(&path, &self.owner).await;
        let entry = &ok(&log)[0];
        (
            entry["actorStaffId"].clone(),
            entry["actorDeviceId"].clone(),
        )
    }
}
