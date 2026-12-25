// What the tests of the device enrolment share: the test keys, the signed proofs and the calls that
// make a code, enrol with it and refresh.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, EncodingKey, crypto};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    DEVICE_KEY_A, DEVICE_KEY_B, EMAIL, ENROL_DEVICE, REFRESH_DEVICE, Reply, SUBSCRIPTION_STATUS,
    SignedIn, assert_error,
    fixture::{Fixture, created, id},
    post_json, send,
};

// Test keys only: `tests/fixtures/device_keys/README.md`.
pub struct TestKey {
    pub pem: &'static str,
    pub public: &'static str,
}

pub const KEY_A: TestKey = TestKey {
    pem: include_str!("../fixtures/device_keys/device_a.key.pem"),
    public: DEVICE_KEY_A,
};
pub const KEY_B: TestKey = TestKey {
    pem: include_str!("../fixtures/device_keys/device_b.key.pem"),
    public: DEVICE_KEY_B,
};

fn sign_with(key: &TestKey, header: &Value, payload: &Value) -> String {
    let body: String = key
        .pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    let der = STANDARD.decode(body).unwrap();
    let encode = |value: &Value| URL_SAFE_NO_PAD.encode(value.to_string());
    let input = format!("{}.{}", encode(header), encode(payload));
    let signature = crypto::sign(
        input.as_bytes(),
        &EncodingKey::from_ec_der(&der),
        Algorithm::ES256,
    )
    .unwrap();
    format!("{input}.{signature}")
}

fn header() -> Value {
    json!({"alg": "ES256", "typ": "JWT"})
}

pub fn enrol_proof(key: &TestKey, typed_code: &str) -> String {
    sign_with(
        key,
        &header(),
        &json!({"code": typed_code, "iat": 1_797_068_400}),
    )
}

pub fn refresh_proof(key: &TestKey, device: &str, refresh_token_id: &str) -> String {
    sign_with(
        key,
        &header(),
        &json!({"deviceId": device, "refreshTokenId": refresh_token_id, "iat": 1_797_068_400}),
    )
}

// What a till signs to act for a staff member in the calls that carry the access token.
pub fn staff_claims(device: &str, staff: &str, access: &str) -> Value {
    json!({
        "deviceId": device,
        "staffId": staff,
        "tokenHash": URL_SAFE_NO_PAD.encode(Sha256::digest(access)),
        "iat": 1_797_068_400,
    })
}

pub fn staff_proof(key: &TestKey, claims: &Value) -> String {
    sign_with(key, &header(), claims)
}

pub const DEVICES: &str = "/devices";

pub fn device_path(device: &str) -> String {
    format!("{DEVICES}/{device}")
}

pub fn revoke_path(device: &str) -> String {
    format!("{DEVICES}/{device}/revoke")
}

pub fn codes_path(outlet: u32) -> String {
    format!("/outlets/{}/enrolment-codes", id(outlet))
}

// A secret that differs from the right one in its last character, still in the alphabet.
pub fn wrong_secret(code: &str) -> String {
    let last = if code.ends_with('0') { '1' } else { '0' };
    format!("{}{last}", &code[..code.len() - 1])
}

pub fn invalid_code(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-170002", "code");
}

pub fn invalid_key(reply: &Reply) {
    assert_error(reply, StatusCode::BAD_REQUEST, "E-170003", "publicKey");
}

pub fn invalid_proof(reply: &Reply) {
    assert_error(reply, StatusCode::UNAUTHORIZED, "E-170004", "_root");
}

pub struct Enrolled {
    pub device: String,
    pub epoch: String,
    pub letter: String,
    pub refresh: String,
    pub refresh_id: String,
}

impl Enrolled {
    pub fn of(reply: &Reply) -> Self {
        let result = created(reply);
        let tokens = &result["tokens"];
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        Self {
            device: text(&result["device"]["id"]),
            epoch: text(&result["deviceEpoch"]),
            letter: text(&result["device"]["deviceLetter"]),
            refresh: text(&tokens["refreshToken"]),
            refresh_id: text(&tokens["refreshTokenId"]),
        }
    }

    // The same device with the pair that a refresh gave.
    pub fn renewed(&self, pair: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        Self {
            device: self.device.clone(),
            epoch: self.epoch.clone(),
            letter: self.letter.clone(),
            refresh: text(&pair["refreshToken"]),
            refresh_id: text(&pair["refreshTokenId"]),
        }
    }
}

impl Fixture {
    // Makes a code for an outlet and checks that it answered 201.
    pub async fn code(&self, who: &SignedIn, outlet: u32, device: Option<&str>) -> String {
        let body = device.map_or(json!({}), |device| json!({"deviceId": device}));
        let reply = self.post(&codes_path(outlet), who, &body).await;
        created(&reply)["code"].as_str().unwrap().to_owned()
    }

    pub async fn enrol_with(&self, body: Value) -> Reply {
        post_json(&self.app, ENROL_DEVICE, body).await
    }

    // The code is sent as typed, and the proof is made over it.
    pub async fn enrol(&self, typed: &str, key: &TestKey, device: Option<&str>) -> Reply {
        let mut body = json!({
            "code": typed,
            "publicKey": key.public.trim(),
            "proof": enrol_proof(key, typed),
        });
        if let Some(device) = device {
            body["deviceId"] = json!(device);
        }
        self.enrol_with(body).await
    }

    pub async fn refresh(&self, token: &str, proof: &str) -> Reply {
        post_json(
            &self.app,
            REFRESH_DEVICE,
            json!({"refreshToken": token, "proof": proof}),
        )
        .await
    }

    pub async fn revoke(&self, device: &str, who: &SignedIn) -> Reply {
        self.post(&revoke_path(device), who, &json!({})).await
    }

    pub async fn refresh_with(&self, key: &TestKey, device: &Enrolled) -> Reply {
        let proof = refresh_proof(key, &device.device, &device.refresh_id);
        self.refresh(&device.refresh, &proof).await
    }
}

// An enrolled device with the access token of its enrolment.
pub struct Till {
    pub device: Enrolled,
    pub access: String,
}

impl Till {
    // The `x-lumio-staff` header of the till, enrolled with the key, for the staff member.
    pub fn acts_for(&self, staff: &str, key: &TestKey) -> String {
        staff_proof(key, &staff_claims(&self.device.device, staff, &self.access))
    }

    // The same till with the pair that a refresh gave.
    pub fn renewed(&self, pair: &Value) -> Self {
        Self {
            device: self.device.renewed(pair),
            access: pair["accessToken"].as_str().unwrap().to_owned(),
        }
    }
}

impl Fixture {
    // Makes a code for the outlet and enrols a device with it.
    pub async fn till(&self, who: &SignedIn, outlet: u32, key: &TestKey) -> Till {
        self.till_of(who, outlet, key, None).await
    }

    // The same for a device that is enrolled already, which gives it a new epoch and a new token.
    pub async fn till_of(
        &self,
        who: &SignedIn,
        outlet: u32,
        key: &TestKey,
        device: Option<&str>,
    ) -> Till {
        let code = self.code(who, outlet, device).await;
        let reply = self.enrol(&code, key, device).await;
        let access = created(&reply)["tokens"]["accessToken"]
            .as_str()
            .unwrap()
            .to_owned();
        Till {
            device: Enrolled::of(&reply),
            access,
        }
    }

    // A call with a bearer token, and with an `x-lumio-staff` header when there is one.
    pub async fn call_with_token(
        &self,
        method: Method,
        path: &str,
        token: &str,
        proof: Option<&str>,
        body: Option<&Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if let Some(proof) = proof {
            builder = builder.header("x-lumio-staff", proof);
        }
        let body = match body {
            Some(body) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        send(&self.app, builder.body(body).unwrap()).await
    }

    // A call with the access token of a device. It is no contact.
    pub async fn status_by(&self, access: &str) -> Reply {
        self.call_with_token(Method::GET, SUBSCRIPTION_STATUS, access, None, None)
            .await
    }

    // The tenant of the first account.
    pub async fn tenant(&mut self) -> String {
        self.scalar(&format!(
            "select tenant_id::text from account where email = '{EMAIL}'"
        ))
        .await
    }

    pub async fn last_contact(&mut self, device: &str) -> String {
        self.scalar(&format!(
            "select last_contact_at::text from device where id = '{device}'"
        ))
        .await
    }

    // The last change version handed out to the tenant.
    pub async fn version(&mut self, tenant: &str) -> i64 {
        self.scalar(&format!(
            "select coalesce(max(v), 0) from tenant_change_seq where tenant_id = '{tenant}'"
        ))
        .await
    }
}
