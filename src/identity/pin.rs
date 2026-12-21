use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pbkdf2::pbkdf2_hmac_array;
use sha2::Sha256;
use thiserror::Error;

const DIGITS: usize = 6;
pub(super) const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;

// The easy-PIN rules of `docs/contract/staff.md`, "The PIN" (C121), which follow the blocklists
// of Windows Hello and NIST SP 800-63B (`docs/research/staff-pin-and-device-auth.md`).
//
// A constant step modulo 10, from 0 to 9, covers 100 values, which include every digit the same.
// A pair written three times covers 100 values and a triple written twice 1000. The six PINs
// below are on none of those, so together the rules refuse 1176 of the 10^6 PINs.
const FIXED_EASY: [[u8; DIGITS]; 6] = [
    *b"112233", *b"123321", *b"135790", *b"147258", *b"159357", *b"258369",
];

/// Why a PIN is refused. It never says which easy rule matched.
#[derive(Debug, PartialEq, Eq, Error)]
pub enum PinError {
    #[error("a PIN is exactly 6 digits")]
    NotSixDigits,
    #[error("the PIN is too easy")]
    TooEasy,
}

/// A staff PIN: 6 ASCII digits. Its `Debug` hides the digits and it has no `Serialize`, so no log
/// line or response can print it.
#[derive(Clone)]
pub struct Pin([u8; DIGITS]);

impl Pin {
    /// A PIN to store: 6 ASCII digits that are not easy.
    pub fn parse(raw: &str) -> Result<Self, PinError> {
        let digits = six_digits(raw).ok_or(PinError::NotSixDigits)?;
        if is_easy(&digits) {
            return Err(PinError::TooEasy);
        }
        Ok(Self(digits))
    }

    /// A PIN that someone typed to prove who they are: 6 ASCII digits, easy or not. A PIN that was
    /// set before the easy rules changed must still verify, and an easy guess is a wrong PIN that
    /// counts, so the rules of `parse` do not apply.
    pub fn attempt(raw: &str) -> Option<Self> {
        six_digits(raw).map(Self)
    }
}

fn six_digits(raw: &str) -> Option<[u8; DIGITS]> {
    let digits: [u8; DIGITS] = raw.as_bytes().try_into().ok()?;
    digits.iter().all(u8::is_ascii_digit).then_some(digits)
}

impl fmt::Debug for Pin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Pin(..)")
    }
}

fn is_easy(digits: &[u8; DIGITS]) -> bool {
    let step = |pair: &[u8]| (pair[1] + 10 - pair[0]) % 10;
    let first = step(&digits[..2]);
    let constant_step = digits.windows(2).all(|pair| step(pair) == first);
    let repeated_pair = digits[..4] == digits[2..];
    let repeated_triple = digits[..3] == digits[3..];
    constant_step || repeated_pair || repeated_triple || FIXED_EASY.contains(digits)
}

/// The PBKDF2 iteration count of a new verifier. A till reads the count from each verifier, so a
/// change of it needs no client release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinIterations(u32);

impl PinIterations {
    /// The count of the test vector in `docs/contract/staff.md`, "The PIN verifier".
    pub const DEFAULT: Self = Self(100_000);

    /// A count from 1 to 2147483647, the range the verifier format allows.
    pub fn new(count: u32) -> Option<Self> {
        (1..=i32::MAX as u32)
            .contains(&count)
            .then_some(Self(count))
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

/// `pbkdf2-sha256$<iterations>$<salt>$<key>` of `docs/contract/staff.md`, "The PIN verifier".
pub(super) fn verifier(pin: &Pin, salt: &[u8; SALT_LEN], iterations: PinIterations) -> String {
    let key = pbkdf2_hmac_array::<Sha256, KEY_LEN>(&pin.0, salt, iterations.get());
    format!(
        "pbkdf2-sha256${}${}${}",
        iterations.get(),
        STANDARD.encode(salt),
        STANDARD.encode(key)
    )
}

/// A stored verifier that is not in the layout of `docs/contract/staff.md`. Only the server writes
/// verifiers, so this is a fault of the service and never of the caller.
#[derive(Debug, PartialEq, Eq, Error)]
#[error("the stored PIN verifier is malformed")]
pub struct VerifierError;

/// Whether the PIN gives the stored key. The count and the salt are read from the verifier, as a
/// till reads them. The keys are compared in constant time, so the time taken does not say how many
/// bytes were right.
pub(super) fn matches(pin: &Pin, stored: &str) -> Result<bool, VerifierError> {
    let mut parts = stored.split('$');
    let (Some("pbkdf2-sha256"), Some(count), Some(salt), Some(key), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(VerifierError);
    };
    // Digits only: `u32::from_str` also takes a sign.
    let iterations = count
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| count.parse().ok().and_then(PinIterations::new))
        .flatten()
        .ok_or(VerifierError)?;
    let salt = STANDARD.decode(salt).map_err(|_| VerifierError)?;
    let key: [u8; KEY_LEN] = STANDARD
        .decode(key)
        .map_err(|_| VerifierError)?
        .try_into()
        .map_err(|_| VerifierError)?;
    if salt.len() != SALT_LEN {
        return Err(VerifierError);
    }
    let computed = pbkdf2_hmac_array::<Sha256, KEY_LEN>(&pin.0, &salt, iterations.get());
    Ok(computed
        .iter()
        .zip(&key)
        .fold(0, |difference, (a, b)| difference | (a ^ b))
        == 0)
}

/// The work of `matches` for a profile that has no verifier, at the configured count, so an unknown
/// profile costs what a wrong PIN costs. It always answers false.
pub(super) fn dummy(pin: &Pin, iterations: PinIterations) -> bool {
    let key = pbkdf2_hmac_array::<Sha256, KEY_LEN>(&pin.0, &[0; SALT_LEN], iterations.get());
    std::hint::black_box(key);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_refused_as_easy(pin: &str) -> bool {
        matches!(Pin::parse(pin), Err(PinError::TooEasy))
    }

    #[test]
    fn the_test_vector_of_the_contract_is_reproduced() {
        let salt: [u8; SALT_LEN] = std::array::from_fn(|i| i as u8);
        let pin = Pin::parse("482916").unwrap();
        assert_eq!(
            verifier(&pin, &salt, PinIterations::DEFAULT),
            "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY="
        );
    }

    #[test]
    fn only_six_ascii_digits_are_a_pin() {
        for raw in [
            "",
            "12345",
            "1234567",
            "12345a",
            " 48291",
            "48291 ",
            "-48291",
            "４８２９１６",
        ] {
            assert_eq!(
                Pin::parse(raw).unwrap_err(),
                PinError::NotSixDigits,
                "{raw:?}"
            );
        }
        assert!(Pin::parse("482916").is_ok());
    }

    #[test]
    fn the_rules_refuse_the_values_they_name_and_their_edges() {
        for easy in [
            "000000", "111111", "123456", "654321", "024680", "098765", "901234", "121212",
            "123123", "112233", "123321", "135790", "147258", "159357", "258369",
        ] {
            assert!(is_refused_as_easy(easy), "{easy}");
        }
        for nearly_easy in ["123457", "123455", "121213", "123124", "112234", "135792"] {
            assert!(Pin::parse(nearly_easy).is_ok(), "{nearly_easy}");
        }
    }

    #[test]
    fn the_rules_refuse_1176_of_the_million_pins() {
        let easy = (0..1_000_000)
            .filter(|number| is_refused_as_easy(&format!("{number:06}")))
            .count();
        assert_eq!(easy, 1176);
    }

    const VECTOR: &str = "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=";

    #[test]
    fn the_verifier_of_the_contract_matches_its_pin_and_no_other() {
        assert_eq!(matches(&Pin::parse("482916").unwrap(), VECTOR), Ok(true));
        assert_eq!(matches(&Pin::parse("482917").unwrap(), VECTOR), Ok(false));
        assert_eq!(matches(&Pin::parse("382916").unwrap(), VECTOR), Ok(false));
    }

    #[test]
    fn a_verifier_made_here_matches_at_its_own_count() {
        let salt = [7; SALT_LEN];
        let pin = Pin::parse("482916").unwrap();
        let stored = verifier(&pin, &salt, PinIterations::new(1000).unwrap());
        assert_eq!(matches(&pin, &stored), Ok(true));
    }

    #[test]
    fn a_verifier_out_of_layout_is_refused_not_answered_false() {
        let pin = Pin::parse("482916").unwrap();
        for stored in [
            "",
            "482916",
            "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==",
            "pbkdf2-sha1$100000$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=",
            "pbkdf2-sha256$0$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=",
            "pbkdf2-sha256$+5$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=",
            "pbkdf2-sha256$2147483648$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=",
            "pbkdf2-sha256$100000$c2FsdA==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=",
            "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$aGFzaA==",
            "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$not base64",
            "pbkdf2-sha256$100000$AAECAwQFBgcICQoLDA0ODw==$NXPNhI1SFbpSCwK0pN4tp13JDC1L6Cwo+BTbNCuYgmY=$x",
        ] {
            assert_eq!(matches(&pin, stored), Err(VerifierError), "{stored:?}");
        }
    }

    #[test]
    fn a_typed_attempt_is_only_checked_for_its_shape() {
        assert!(Pin::attempt("123456").is_some());
        assert!(Pin::attempt("000000").is_some());
        for raw in ["", "12345", "1234567", "12345a", " 12345", "４８２９１６"] {
            assert!(Pin::attempt(raw).is_none(), "{raw:?}");
        }
    }

    #[test]
    fn the_dummy_check_never_matches() {
        assert!(!dummy(
            &Pin::attempt("123456").unwrap(),
            PinIterations::DEFAULT
        ));
    }

    #[test]
    fn debug_hides_the_digits() {
        let pin = Pin::parse("482916").unwrap();
        assert_eq!(format!("{pin:?}"), "Pin(..)");
    }
}
