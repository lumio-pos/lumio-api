use std::fmt;

use pbkdf2::hmac::{Hmac, KeyInit, Mac};
use sea_orm::prelude::Uuid;
use sha2::Sha256;

use super::{email_code::EmailCode, recovery::RecoveryCode, totp::TotpSecret};
use crate::identity::Email;

const KEY_CHARS: usize = 64;

/// The key that only the settings of the server hold (`LUMIO_CONSOLE_KEY`), ready to use. The
/// second factors and the hashes of the recovery codes and the email codes are worked out with it, so
/// a copy of the database gives none of them. `Debug` hides it, so no log line can print it.
#[derive(Clone)]
pub struct ConsoleKey(Hmac<Sha256>);

impl ConsoleKey {
    /// 32 bytes as 64 hex characters, which `openssl rand -hex 32` prints.
    pub fn parse(hex: &str) -> Option<Self> {
        // Checked before the pairs are read: `from_str_radix` also takes a sign, and a cut inside
        // a character of several bytes would panic and take the whole API down at start-up.
        if hex.len() != KEY_CHARS || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let key = (0..KEY_CHARS)
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).ok())
            .collect::<Option<Vec<_>>>()?;
        Hmac::new_from_slice(&key).ok().map(Self)
    }

    /// The secret of the second factor of a person, from the seed in their row.
    pub(crate) fn totp_secret(&self, staff_id: Uuid, seed: &[u8]) -> TotpSecret {
        let mac = self.mac("totp", staff_id.as_bytes(), seed);
        TotpSecret(std::array::from_fn(|at| mac[at]))
    }

    /// What the database stores of a recovery code and finds it by. A plain hash of its 50 bits
    /// could be searched after a leak.
    pub(crate) fn recovery_hash(&self, staff_id: Uuid, code: &RecoveryCode) -> Vec<u8> {
        self.mac("recovery", staff_id.as_bytes(), code.as_str().as_bytes())
            .to_vec()
    }

    /// What the database stores of the code of an email and finds it by. It takes the address and
    /// not the id, so an address that nobody has costs the same work.
    pub(crate) fn email_code_hash(&self, email: &Email, code: &EmailCode) -> Vec<u8> {
        self.mac("email", email.as_str().as_bytes(), code.as_str().as_bytes())
            .to_vec()
    }

    // The purpose and the person are part of the input, so a value made for one use or one person
    // is worth nothing for another.
    fn mac(&self, purpose: &str, person: &[u8], input: &[u8]) -> [u8; 32] {
        self.0
            .clone()
            .chain_update(purpose)
            .chain_update(person)
            .chain_update(input)
            .finalize()
            .into_bytes()
            .into()
    }
}

impl fmt::Debug for ConsoleKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConsoleKey(<hidden>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::totp::{TotpCode, step_at};

    const KEY: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
    const STAFF: Uuid = Uuid::from_u128(0x0196a3f0_7b3c_7d2e_9c1a_5e4f6a7b8ca0);

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    // The expected values come from the `hmac` module of Python and not from this code. A changed
    // derivation takes the second factor and the recovery codes from everybody at once.
    #[test]
    fn the_second_factor_and_the_hashes_of_the_codes_never_change() {
        let key = ConsoleKey::parse(KEY).unwrap();

        let seed: [u8; 32] = std::array::from_fn(|at| 0x20 + at as u8);
        let secret = key.totp_secret(STAFF, &seed);
        assert_eq!(secret.base32(), "MGOK2N4KSUI5SV7OIODDF64ZAHZ32B6L");
        let now = step_at(1_798_000_000);
        for (step, code) in [
            (59_933_332, "888537"),
            (59_933_333, "905488"),
            (59_933_334, "355351"),
        ] {
            let code = TotpCode::parse(code).unwrap();
            assert_eq!(secret.matching_step(&code, now, None), Some(step));
        }

        // Typed with a hyphen and in lower case, and hashed without either.
        let code = RecoveryCode::parse("k3m9x-2qrtb").unwrap();
        let hash = key.recovery_hash(STAFF, &code);
        assert_eq!(
            hex(&hash),
            "878c63bd6fa031a82c6abec9b205ec1b2ae686348f45df1f6343709932c2f1e9"
        );

        let email = Email::parse("Rina@Example.com").unwrap();
        let code = EmailCode::parse("7k2-m9qx-b4t").unwrap();
        assert_eq!(code.shown(), "7K2-M9QX-B4T");
        assert_eq!(
            hex(&key.email_code_hash(&email, &code)),
            "4572c0f89d14521d819393e2a07bec9bdc7a43183477f6d89f1e5f4b177671c0"
        );
    }

    #[test]
    fn a_key_that_is_not_64_hex_characters_is_refused() {
        for key in [
            String::new(),
            KEY[1..].to_owned(),
            format!("{KEY}20"),
            KEY.replace("0f", "+f"),
            KEY.replace("0f", "0g"),
            // 64 bytes, and a character that lies across two pairs.
            format!("0é0{}", &KEY[4..]),
        ] {
            assert!(ConsoleKey::parse(&key).is_none(), "{key:?}");
        }
    }
}
