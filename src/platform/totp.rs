// The codes of the authenticator app: TOTP (RFC 6238) with SHA-1, 6 digits and steps of 30 seconds,
// which every app reads. Many ignore any other setting. HMAC does not depend on the collision
// resistance that SHA-1 has lost.

use pbkdf2::hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

const STEP_SECONDS: i64 = 30;
const DIGITS: usize = 6;
const CODE_VALUES: u32 = 1_000_000;
const SECRET_BYTES: usize = 20;
const SHA1_BLOCK_BYTES: usize = 64;
const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// The 6 digits a person typed. It has no `Debug`, so no log line can print them.
pub(crate) struct TotpCode(u32);

impl TotpCode {
    /// 6 digits. An app shows them in two groups, so spaces do not matter.
    pub(crate) fn parse(typed: &str) -> Option<Self> {
        let digits: String = typed.chars().filter(|c| !c.is_whitespace()).collect();
        // Checked first, because `u32::from_str` also takes a sign.
        if digits.len() != DIGITS || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        digits.parse().ok().map(Self)
    }
}

/// The number of the 30-second step that a time is in.
pub(crate) fn step_at(unix_seconds: i64) -> i64 {
    unix_seconds.div_euclid(STEP_SECONDS)
}

/// The secret that the server and the authenticator app share. It is stored nowhere:
/// `ConsoleKey::totp_secret` works it out. It has no `Debug`, so no log line can print it.
pub(crate) struct TotpSecret(pub(super) [u8; SECRET_BYTES]);

impl TotpSecret {
    /// The 32 characters an authenticator app takes, in the Base32 of RFC 4648. 20 bytes need no
    /// padding.
    pub(crate) fn base32(&self) -> String {
        let (groups, _) = self.0.as_chunks::<5>();
        groups
            .iter()
            .flat_map(|&[a, b, c, d, e]| {
                let bits = u64::from_be_bytes([0, 0, 0, a, b, c, d, e]);
                (0..8)
                    .rev()
                    .map(move |place| char::from(BASE32[(bits >> (5 * place)) as usize & 0x1f]))
            })
            .collect()
    }

    // HOTP of RFC 4226, section 5.3.
    fn code(&self, step: i64) -> u32 {
        // HMAC fills a shorter key up to one block with zeros (RFC 2104, section 2). A key that
        // comes as one block has no length to refuse, so there is no error to pass on.
        let mut key = [0; SHA1_BLOCK_BYTES];
        key[..SECRET_BYTES].copy_from_slice(&self.0);
        let mut mac = Hmac::<Sha1>::new(&key.into());
        mac.update(&step.to_be_bytes());
        let hash = mac.finalize().into_bytes();
        let start = usize::from(hash[19] & 0x0f);
        let word = [
            hash[start],
            hash[start + 1],
            hash[start + 2],
            hash[start + 3],
        ];
        (u32::from_be_bytes(word) & 0x7fff_ffff) % CODE_VALUES
    }

    /// The step whose code this is, or none: the step before `current_step`, that step or the one
    /// after it, and never one at or before `last_step`, which was used. Two of the three can share
    /// a code, and then it is the later one, so the same digits do not pass again.
    pub(crate) fn matching_step(
        &self,
        code: &TotpCode,
        current_step: i64,
        last_step: Option<i64>,
    ) -> Option<i64> {
        (current_step - 1..=current_step + 1)
            .rev()
            .filter(|&step| last_step.is_none_or(|last_step| step > last_step))
            .find(|&step| self.code(step) == code.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The secret of the test values in RFC 4226 and RFC 6238.
    const SECRET: TotpSecret = TotpSecret(*b"12345678901234567890");

    fn accepted(code: &str, current_step: i64, last_step: Option<i64>) -> Option<i64> {
        let code = TotpCode::parse(code).unwrap();
        SECRET.matching_step(&code, current_step, last_step)
    }

    // The SHA-1 rows of RFC 6238, appendix B, with the last 6 of their 8 digits.
    #[test]
    fn the_codes_of_rfc_6238_are_those_of_their_time() {
        for (time, code) in [
            (59, "287082"),
            (1_111_111_109, "081804"),
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ] {
            let step = step_at(time);
            assert_eq!(accepted(code, step, None), Some(step), "{time}");
        }
    }

    // The codes of the steps 3 to 7 are those of RFC 4226, appendix D.
    #[test]
    fn a_code_passes_one_step_early_or_late_and_never_twice() {
        for (code, unused, after_step_5) in [
            ("969429", None, None),
            ("338314", Some(4), None),
            ("254676", Some(5), None),
            ("287922", Some(6), Some(6)),
            ("162583", None, None),
        ] {
            assert_eq!(accepted(code, 5, None), unused, "{code}");
            assert_eq!(accepted(code, 5, Some(5)), after_step_5, "{code}");
        }
        // The steps 153567 and 153569 have the same code.
        assert_eq!(accepted("468457", 153_568, None), Some(153_569));
    }
}
