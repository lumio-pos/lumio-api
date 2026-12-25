// The time of an operation is the device clock. The server stores it only after this check says it
// is an instant in UTC, so the cast in SQL never reads `now`, `epoch` or `infinity`.

/// The most a till clock runs ahead of the server, as an interval of the database. A little is
/// normal.
pub(in crate::api) const CLOCK_AHEAD: &str = "5 minutes";
/// The oldest time a till sends, as an interval of the database: the lock of an offline till. An
/// older one is a wrong clock.
pub(in crate::api) const CLOCK_BEHIND: &str = "7 days";
/// The same for goods in, an adjustment and waste: twice the lock. One can be 7 days older than the
/// count behind it in the queue of a till, and at the time of the server it would count as after
/// that count.
pub(in crate::api) const STOCK_BEHIND: &str = "14 days";

/// Whether `text` is an RFC 3339 instant in UTC with a fixed shape: `2026-12-20T09:00:00Z`, with an
/// optional fraction of 1 to 9 digits, before year 9999. It does not say the date exists: the
/// database does.
pub(in crate::api) fn is_utc_instant(text: &str) -> bool {
    let Some(text) = text.strip_suffix('Z') else {
        return false;
    };
    let (whole, fraction) = text
        .split_once('.')
        .map_or((text, None), |(whole, fraction)| (whole, Some(fraction)));
    let digits_at = |index: usize| whole.as_bytes()[index].is_ascii_digit();
    let whole_ok = whole.len() == 19
        && [(4, b'-'), (7, b'-'), (10, b'T'), (13, b':'), (16, b':')]
            .iter()
            .all(|&(index, separator)| whole.as_bytes()[index] == separator)
        && (0..19)
            .filter(|index| ![4, 7, 10, 13, 16].contains(index))
            .all(digits_at);
    // An outlet east of UTC has business date 10000-01-01 in the last hours of year 9999, which the
    // lists cannot read, so the whole year is out.
    whole_ok
        && !whole.starts_with("9999")
        && fraction.is_none_or(|fraction| {
            (1..=9).contains(&fraction.len()) && fraction.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::is_utc_instant;

    #[test]
    fn only_a_utc_instant_of_the_fixed_shape_passes() {
        for good in [
            "2026-12-20T09:00:00Z",
            "2026-12-20T09:00:00.1Z",
            "2026-12-20T09:00:00.123456789Z",
            "9998-12-31T23:59:59Z",
            // The shape only: the database refuses a date that does not exist.
            "2026-13-45T25:61:61Z",
        ] {
            assert!(is_utc_instant(good), "{good}");
        }
        for bad in [
            "",
            "now",
            "epoch",
            "infinity",
            "2026-12-20",
            "2026-12-20 09:00:00Z",
            "2026-12-20T09:00:00",
            "2026-12-20T09:00:00+00:00",
            "2026-12-20T09:00:00+07:00",
            "2026-12-20T09:00:00.Z",
            "2026-12-20T09:00:00.1234567890Z",
            "2026-12-20T09:00:00,5Z",
            "2026-12-20T09:00:0aZ",
            "26-12-20T09:00:00Z",
            "２026-12-20T09:00:00Z",
            "9999-01-01T00:00:00Z",
            "9999-12-31T23:59:59.999Z",
        ] {
            assert!(!is_utc_instant(bad), "{bad}");
        }
    }
}
