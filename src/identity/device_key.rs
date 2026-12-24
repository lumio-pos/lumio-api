// The key of a till and the proofs it signs (`docs/contract/devices.md`, "The device proof"). The
// key and the proof are input from outside, so the shape is checked here, by hand, before the
// crate sees any of it: the crate verifies one signature and decides nothing else.

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use jsonwebtoken::{Algorithm, DecodingKey, crypto};
use sea_orm::prelude::Uuid;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use super::DeviceAccessToken;

// The X.509 SubjectPublicKeyInfo of an EC P-256 key up to the point: the key type, the curve and
// the header of the bit string that holds it.
const SPKI_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];
const UNCOMPRESSED: u8 = 0x04;
const POINT_LEN: usize = 65;
const SPKI_LEN: usize = SPKI_PREFIX.len() + POINT_LEN;
// 91 bytes in standard base64 with padding.
const SPKI_BASE64_LEN: usize = 124;
const COORDINATE_LEN: usize = 32;
const MAX_PROOF_LEN: usize = 1024;

/// The EC P-256 public key of a till, as an X.509 SubjectPublicKeyInfo of 91 bytes. Holding one
/// means the prefix and the point format are right. Whether the point is on the curve is checked
/// when a proof is verified with it, which every enrolment does before the key is stored.
#[derive(Debug)]
pub struct DevicePublicKey(Vec<u8>);

impl DevicePublicKey {
    /// The key a till sent, as standard base64.
    pub fn parse(base64: &str) -> Option<Self> {
        if base64.len() != SPKI_BASE64_LEN {
            return None;
        }
        Self::from_der(STANDARD.decode(base64).ok()?)
    }

    /// The key as the database stores it.
    pub fn from_der(der: Vec<u8>) -> Option<Self> {
        (der.len() == SPKI_LEN
            && der.starts_with(&SPKI_PREFIX)
            && der[SPKI_PREFIX.len()] == UNCOMPRESSED)
            .then_some(Self(der))
    }

    pub fn as_der(&self) -> &[u8] {
        &self.0
    }

    fn decoding_key(&self) -> Option<DecodingKey> {
        let point = &self.0[SPKI_PREFIX.len() + 1..];
        let (x, y) = point.split_at(COORDINATE_LEN);
        DecodingKey::from_ec_components(&URL_SAFE_NO_PAD.encode(x), &URL_SAFE_NO_PAD.encode(y)).ok()
    }
}

// Exactly these two members and no other: a `jwk`, `jku`, `x5u`, `x5c`, `kid` or `crit` makes the
// proof invalid, and so does a repeated member.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Header {
    alg: String,
    typ: String,
}

type Claims = Map<String, Value>;

// `iat` is the device time in whole seconds. It is not compared, because a till clock can be wrong
// after days offline. It is there so a log can tell two proofs apart.
fn has_iat(claims: &Claims) -> bool {
    claims.get("iat").is_some_and(Value::is_i64)
}

// Exactly these four members, each once, as in `Header`. `Claims` keeps the last of two members
// with one name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct StaffClaims {
    device_id: String,
    staff_id: String,
    token_hash: String,
    #[serde(rename = "iat")]
    _iat: i64,
}

/// Whether `proof` is a compact JWS that the key signed, with the header and the payload of an
/// enrolment: exactly the code as the till typed it, and `iat`.
pub fn verify_enrolment_proof(proof: &str, key: &DevicePublicKey, typed_code: &str) -> bool {
    signed_claims(proof, key).is_some_and(|claims: Claims| {
        claims.len() == 2
            && claims.get("code").and_then(Value::as_str) == Some(typed_code)
            && has_iat(&claims)
    })
}

/// Whether `proof` is a compact JWS that the key signed, with the header and the payload of a
/// refresh: exactly the device, the refresh token and `iat`.
pub fn verify_refresh_proof(
    proof: &str,
    key: &DevicePublicKey,
    device_id: Uuid,
    refresh_token_id: Uuid,
) -> bool {
    signed_claims(proof, key).is_some_and(|claims: Claims| {
        claims.len() == 3
            && claims.get("deviceId").and_then(Value::as_str) == Some(&device_id.to_string())
            && claims.get("refreshTokenId").and_then(Value::as_str)
                == Some(&refresh_token_id.to_string())
            && has_iat(&claims)
    })
}

/// The staff member that `proof` names, when it is a compact JWS that the key signed, with the header
/// and the payload of a call for a staff member: exactly the device, the staff member, the SHA-256 of
/// the access token the call carries and `iat`. The proof ends with that token.
pub fn verify_staff_proof(
    proof: &str,
    key: &DevicePublicKey,
    device_id: Uuid,
    access_token: &DeviceAccessToken,
) -> Option<Uuid> {
    let claims: StaffClaims = signed_claims(proof, key)?;
    let staff_id: Uuid = claims.staff_id.parse().ok()?;
    let is_of_this_call = claims.device_id == device_id.to_string()
        && claims.token_hash == URL_SAFE_NO_PAD.encode(access_token.hash())
        // `parse` also takes an id in capitals, in braces or without its hyphens.
        && claims.staff_id == staff_id.to_string();
    is_of_this_call.then_some(staff_id)
}

// The algorithm and the key never come from the token: the header must say ES256 and the crate is
// told ES256 and the key the server holds.
fn signed_claims<T: DeserializeOwned>(proof: &str, key: &DevicePublicKey) -> Option<T> {
    if proof.len() > MAX_PROOF_LEN {
        return None;
    }
    let (signing_input, signature) = proof.rsplit_once('.')?;
    let (header, payload) = signing_input.split_once('.')?;
    let header: Header = json_object(header)?;
    if header.alg != "ES256" || header.typ != "JWT" {
        return None;
    }
    let verified = crypto::verify(
        signature,
        signing_input.as_bytes(),
        &key.decoding_key()?,
        Algorithm::ES256,
    )
    .ok()?;
    if !verified {
        return None;
    }
    json_object(payload)
}

// serde also reads a struct from an array, which names no member.
fn json_object<T: DeserializeOwned>(part: &str) -> Option<T> {
    let json = URL_SAFE_NO_PAD.decode(part).ok()?;
    if !json.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    serde_json::from_slice(&json).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::EncodingKey;
    use serde_json::json;

    const KEY_A: &str = include_str!("../../tests/fixtures/device_keys/device_a.spki.b64");
    const KEY_B: &str = include_str!("../../tests/fixtures/device_keys/device_b.spki.b64");
    const PEM_A: &str = include_str!("../../tests/fixtures/device_keys/device_a.key.pem");
    // Signed once with `openssl dgst -sha256 -sign`, not with this crate: the proofs of a real
    // till come from another implementation.
    const ENROL_PROOF: &str =
        include_str!("../../tests/fixtures/device_keys/device_a.enrol_proof.txt");
    const REFRESH_PROOF: &str =
        include_str!("../../tests/fixtures/device_keys/device_a.refresh_proof.txt");
    const STAFF_PROOF: &str =
        include_str!("../../tests/fixtures/device_keys/device_a.staff_proof.txt");
    const CODE: &str = "7K2M-9QXB4T";
    const DEVICE: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d10";
    const TOKEN: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d20";
    const STAFF: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c20";
    const ACCESS_TOKEN: &str = "5c8e2b0d4f6a1937e2b4d6f8a0c3e5b71d9f2a4c6e8b0d3f5a7c9e1b3d5f7a92";
    // The SHA-256 of the 64 characters of `ACCESS_TOKEN`, worked out with openssl.
    const TOKEN_HASH: &str = "rBTYI4ZbFpPCGZCbwQlebwbambRw7W1JVyl0ZEPfrUs";

    fn key(base64: &str) -> DevicePublicKey {
        DevicePublicKey::parse(base64.trim()).unwrap()
    }

    // The payload is a `Value`, or its text when a `Value` cannot hold it.
    fn sign(header: &Value, payload: &impl ToString) -> String {
        let body: String = PEM_A
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        let der = STANDARD.decode(body).unwrap();
        let encode = |json: String| URL_SAFE_NO_PAD.encode(json);
        let input = format!(
            "{}.{}",
            encode(header.to_string()),
            encode(payload.to_string())
        );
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

    // The staff member that the proof names for the device `DEVICE` and `ACCESS_TOKEN`.
    fn staff_of(proof: &str) -> Option<String> {
        let token = DeviceAccessToken::parse(ACCESS_TOKEN).unwrap();
        verify_staff_proof(proof, &key(KEY_A), DEVICE.parse().unwrap(), &token)
            .map(|id| id.to_string())
    }

    #[test]
    fn proofs_made_by_openssl_verify() {
        let key = key(KEY_A);
        assert!(verify_enrolment_proof(ENROL_PROOF.trim(), &key, CODE));
        assert!(verify_refresh_proof(
            REFRESH_PROOF.trim(),
            &key,
            DEVICE.parse().unwrap(),
            TOKEN.parse().unwrap()
        ));
        assert_eq!(staff_of(STAFF_PROOF.trim()).as_deref(), Some(STAFF));
    }

    #[test]
    fn a_staff_proof_and_the_other_two_do_not_pass_for_each_other() {
        assert!(staff_of(ENROL_PROOF.trim()).is_none());
        assert!(staff_of(REFRESH_PROOF.trim()).is_none());
        let proof = STAFF_PROOF.trim();
        assert!(!verify_enrolment_proof(proof, &key(KEY_A), CODE));
        assert!(!verify_refresh_proof(
            proof,
            &key(KEY_A),
            DEVICE.parse().unwrap(),
            TOKEN.parse().unwrap()
        ));
    }

    #[test]
    fn only_the_exact_header_and_payload_of_a_staff_proof_pass() {
        let payload = json!({
            "deviceId": DEVICE, "staffId": STAFF, "tokenHash": TOKEN_HASH, "iat": 1,
        });
        assert_eq!(staff_of(&sign(&header(), &payload)).as_deref(), Some(STAFF));

        for header in [
            json!({"alg": "ES256", "typ": "JWT", "kid": "1"}),
            json!({"alg": "none", "typ": "JWT"}),
            json!({"alg": "HS256", "typ": "JWT"}),
            json!(["ES256", "JWT"]),
        ] {
            assert!(staff_of(&sign(&header, &payload)).is_none(), "{header}");
        }
        for (member, value) in [
            ("deviceId", json!(TOKEN)),
            ("staffId", json!("siti")),
            ("staffId", json!(7)),
            ("staffId", json!(STAFF.to_uppercase())),
            ("staffId", json!(format!("{{{STAFF}}}"))),
            ("staffId", json!(STAFF.replace('-', ""))),
            ("tokenHash", json!(ACCESS_TOKEN)),
            ("iat", json!("1")),
            // A fifth member.
            ("role", json!("Owner")),
        ] {
            let mut payload = payload.clone();
            payload[member] = value;
            assert!(staff_of(&sign(&header(), &payload)).is_none(), "{payload}");
        }
        for member in ["deviceId", "staffId", "tokenHash", "iat"] {
            // Twice with its right value, which only a text can hold.
            let all = payload.to_string();
            let twice = format!(r#"{{"{member}":{},{}"#, payload[member], &all[1..]);
            assert!(staff_of(&sign(&header(), &twice)).is_none(), "{twice}");
            let mut payload = payload.clone();
            payload.as_object_mut().unwrap().remove(member);
            assert!(staff_of(&sign(&header(), &payload)).is_none(), "{payload}");
        }
        let values = json!([DEVICE, STAFF, TOKEN_HASH, 1]);
        assert!(staff_of(&sign(&header(), &values)).is_none());
    }

    #[test]
    fn a_proof_is_bound_to_its_key_its_code_and_its_ids() {
        let enrol = ENROL_PROOF.trim();
        assert!(!verify_enrolment_proof(enrol, &key(KEY_B), CODE));
        assert!(!verify_enrolment_proof(enrol, &key(KEY_A), "7K2M9QXB4T"));
        let refresh = REFRESH_PROOF.trim();
        let other: Uuid = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8d99".parse().unwrap();
        assert!(!verify_refresh_proof(
            refresh,
            &key(KEY_B),
            DEVICE.parse().unwrap(),
            TOKEN.parse().unwrap()
        ));
        assert!(!verify_refresh_proof(
            refresh,
            &key(KEY_A),
            other,
            TOKEN.parse().unwrap()
        ));
        assert!(!verify_refresh_proof(
            refresh,
            &key(KEY_A),
            DEVICE.parse().unwrap(),
            other
        ));
        // The two payloads are not interchangeable.
        assert!(!verify_enrolment_proof(refresh, &key(KEY_A), CODE));
    }

    #[test]
    fn only_the_exact_header_and_payload_pass() {
        let key = key(KEY_A);
        let payload = json!({"code": CODE, "iat": 1});
        assert!(verify_enrolment_proof(
            &sign(&header(), &payload),
            &key,
            CODE
        ));

        let headers = [
            json!({"alg": "ES256", "typ": "JWT", "kid": "1"}),
            json!({"alg": "ES256", "typ": "JWT", "jwk": {}}),
            json!({"alg": "ES256"}),
            json!({"alg": "ES384", "typ": "JWT"}),
            json!({"alg": "none", "typ": "JWT"}),
            json!({"alg": "ES256", "typ": "jwt"}),
        ];
        for header in headers {
            assert!(
                !verify_enrolment_proof(&sign(&header, &payload), &key, CODE),
                "{header}"
            );
        }
        let payloads = [
            json!({"code": CODE}),
            json!({"code": CODE, "iat": 1, "exp": 2}),
            json!({"code": CODE, "iat": "1"}),
            json!({"code": CODE, "iat": 1.5}),
            json!({"code": 7, "iat": 1}),
            json!([CODE, 1]),
        ];
        for payload in payloads {
            assert!(
                !verify_enrolment_proof(&sign(&header(), &payload), &key, CODE),
                "{payload}"
            );
        }
    }

    #[test]
    fn a_damaged_or_oversized_proof_is_refused() {
        let key = key(KEY_A);
        let proof = ENROL_PROOF.trim();
        assert!(verify_enrolment_proof(proof, &key, CODE));
        let (head, signature) = proof.rsplit_once('.').unwrap();
        for bad in [
            String::new(),
            "a.b".to_owned(),
            format!("{head}."),
            format!("{head}.{}", &signature[1..]),
            format!("{head}.{signature}.{signature}"),
            format!("{head}.{signature}{}", "A".repeat(MAX_PROOF_LEN)),
            format!("{head}.{}", signature.replace(&signature[..2], "AA")),
        ] {
            assert!(!verify_enrolment_proof(&bad, &key, CODE), "{bad}");
        }
    }

    #[test]
    fn a_key_must_be_the_91_bytes_of_an_uncompressed_p256_spki() {
        assert!(DevicePublicKey::parse(KEY_A.trim()).is_some());
        let der = STANDARD.decode(KEY_A.trim()).unwrap();
        let mut compressed = der.clone();
        compressed[SPKI_PREFIX.len()] = 0x02;
        let mut other_curve = der.clone();
        other_curve[20] ^= 1;
        for bad in [
            der[..90].to_vec(),
            [der.clone(), vec![0]].concat(),
            compressed,
            other_curve,
        ] {
            assert!(DevicePublicKey::from_der(bad.clone()).is_none());
            assert!(DevicePublicKey::parse(&STANDARD.encode(bad)).is_none());
        }
        for bad in [
            "",
            "not base64",
            &KEY_A.trim()[..123],
            &format!("{}A", KEY_A.trim()),
        ] {
            assert!(DevicePublicKey::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_point_off_the_curve_cannot_verify_anything() {
        let mut der = STANDARD.decode(KEY_A.trim()).unwrap();
        der[90] ^= 1;
        let key = DevicePublicKey::from_der(der).unwrap();
        let proof = sign(&header(), &json!({"code": CODE, "iat": 1}));
        assert!(!verify_enrolment_proof(&proof, &key, CODE));
    }
}
