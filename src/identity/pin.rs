use std::fmt;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pbkdf2::pbkdf2_hmac;
use sha2::Sha256;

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
#[derive(Debug, PartialEq, Eq)]
pub enum PinError {
    NotSixDigits,
    TooEasy,
}

/// A staff PIN: 6 ASCII digits that are not easy. Its `Debug` hides the digits and it has no
/// `Serialize`, so no log line or response can print it.
pub struct Pin([u8; DIGITS]);

impl Pin {
    pub fn parse(raw: &str) -> Result<Self, PinError> {
        let digits: [u8; DIGITS] = raw
            .as_bytes()
            .try_into()
            .map_err(|_| PinError::NotSixDigits)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            return Err(PinError::NotSixDigits);
        }
        if is_easy(&digits) {
            return Err(PinError::TooEasy);
        }
        Ok(Self(digits))
    }
}

impl fmt::Debug for Pin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Pin(..)")
    }
}

fn is_easy(digits: &[u8; DIGITS]) -> bool {
    let step = |pair: &[u8]| (pair[1] + 10 - pair[0]) % 10;
    let constant_step = digits
        .windows(2)
        .all(|pair| step(pair) == step(&digits[..2]));
    let repeated_pair = digits[..2] == digits[2..4] && digits[2..4] == digits[4..];
    let repeated_triple = digits[..3] == digits[3..];
    constant_step || repeated_pair || repeated_triple || FIXED_EASY.contains(digits)
}

/// The PBKDF2 iteration count of a new verifier. A till reads the count from each verifier, so a
/// change of it needs no client release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinIterations(u32);

impl PinIterations {
    /// The count the session settled on 19 December 2026 (`docs/contract/staff.md`, "The PIN
    /// verifier").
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
    let mut key = [0; KEY_LEN];
    pbkdf2_hmac::<Sha256>(&pin.0, salt, iterations.get(), &mut key);
    format!(
        "pbkdf2-sha256${}${}${}",
        iterations.get(),
        STANDARD.encode(salt),
        STANDARD.encode(key)
    )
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

    #[test]
    fn debug_hides_the_digits() {
        let pin = Pin::parse("482916").unwrap();
        assert_eq!(format!("{pin:?}"), "Pin(..)");
    }

    #[test]
    fn the_iteration_count_is_one_to_2147483647() {
        assert!(PinIterations::new(0).is_none());
        assert_eq!(PinIterations::new(1).unwrap().get(), 1);
        assert_eq!(
            PinIterations::new(2_147_483_647).unwrap().get(),
            2_147_483_647
        );
        assert!(PinIterations::new(2_147_483_648).is_none());
    }
}
