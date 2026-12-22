// Hand-written, with no regex crate. A browser error report is free text from a page that may hold
// a person's data, so it is cleaned before it reaches a log line. The cleaning is best effort: it
// removes what a report is known to carry by accident (query strings, email addresses, tokens) and
// not names, phone numbers or form values, which the web client must never send.

use std::borrow::Cow;

const EMAIL: &str = "[email]";
const HEX: &str = "[hex]";
// A session, app, device or CSRF token is 64 hex characters and a reset token is as long. Chunk
// hashes in a stack are 8 to 10, so this stays well above them.
const HEX_MIN: usize = 32;

/// Replaces the controls a log reader may act on, cuts URL credentials, queries and fragments, then
/// replaces email addresses and long hex runs.
pub(super) fn redact(text: &str) -> String {
    redact_hex(&redact_emails(&cut_urls(&replace_controls(text))))
}

// serde_json escapes the controls below U+0020 but writes DEL and the C1 controls as they are.
// Journald treats a line with them as binary, and U+009B is a terminal's escape introducer. The
// bidirectional controls can make a line read in another order than it is written.
fn replace_controls(text: &str) -> String {
    text.chars()
        .map(|c| {
            if matches!(c, '\u{7f}'..='\u{9f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                '\u{fffd}'
            } else {
                c
            }
        })
        .collect()
}

fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || "\"'<>(){}`".contains(c)
}

// A URL runs to the next delimiter, so a stack line `at f (https://host/a.js?v=1:12:34)` ends at
// the bracket. The brackets of an IPv6 host are not delimiters, so such a URL stays in one piece.
fn cut_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(is_delimiter) {
        let token = piece.strip_suffix(is_delimiter).unwrap_or(piece);
        push_cut(&mut out, token);
        out.push_str(&piece[token.len()..]);
    }
    out
}

fn push_cut(out: &mut String, token: &str) {
    let token = without_userinfo(token);
    let token = token.as_ref();
    match query_start(token) {
        None => out.push_str(token),
        Some(cut) => {
            out.push_str(&token[..cut]);
            out.push_str(position(&token[cut..]));
        }
    }
}

// `https://user:secret@host/` carries a password in the address. The userinfo ends at the last `@`
// before the path, a query or a fragment.
fn without_userinfo(token: &str) -> Cow<'_, str> {
    let Some((scheme, rest)) = token.split_once("://") else {
        return Cow::Borrowed(token);
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => Cow::Owned(format!("{scheme}://{}", &rest[at + 1..])),
        None => Cow::Borrowed(token),
    }
}

// A word that starts with `/` or holds `://` is a path or a URL, which a fetch error quotes with
// its query. Any other word loses its query only when a `/` comes before the `?`.
fn query_start(token: &str) -> Option<usize> {
    if token.starts_with('/') || token.contains("://") {
        token.find(['?', '#'])
    } else {
        token.find('?').filter(|&at| token[..at].contains('/'))
    }
}

// The `:12` or `:12:34` that ends a stack line, which stays when the query before it goes.
fn position(dropped: &str) -> &str {
    let mut start = dropped.len();
    for _ in 0..2 {
        let head = &dropped[..start];
        let before_digits = head.trim_end_matches(|c: char| c.is_ascii_digit());
        if before_digits.len() == head.len() || !before_digits.ends_with(':') {
            break;
        }
        start = before_digits.len() - 1;
    }
    &dropped[start..]
}

// A byte of 0x80 or more is part of a character that no ASCII byte can split, so the scans below
// stop on character boundaries, and an address in a non-Latin script is found as well.
fn is_local(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"._%+-".contains(&byte) || !byte.is_ascii()
}

fn is_domain(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || !byte.is_ascii()
}

// `package@18.2.0` in a stack path and `user@localhost` are not addresses: an address has a dot in
// its domain, and its last label, a top-level domain, has a letter. A version never does.
fn is_address_domain(domain: &str) -> bool {
    domain
        .rsplit_once('.')
        .is_some_and(|(_, label)| label.chars().any(char::is_alphabetic))
}

fn redact_emails(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    // `text[..copied]` is already in `out`, and a later address never reaches back into it.
    let mut copied = 0;
    let mut search = 0;
    while let Some(offset) = text[search..].find('@') {
        let at = search + offset;
        let start = bytes[copied..at]
            .iter()
            .rposition(|&byte| !is_local(byte))
            .map_or(copied, |index| copied + index + 1);
        let domain_end = bytes[at + 1..]
            .iter()
            .position(|&byte| !is_domain(byte))
            .map_or(bytes.len(), |index| at + 1 + index);
        // A dot that ends a sentence is not part of the domain.
        let domain = text[at + 1..domain_end].trim_end_matches('.');
        if start < at && is_address_domain(domain) {
            out.push_str(&text[copied..start]);
            out.push_str(EMAIL);
            copied = at + 1 + domain.len();
            search = copied;
        } else {
            search = at + 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

// A word is a run of ASCII letters and digits, so a token glued to a letter of another script is
// still a word of its own. A hex string inside a longer word (`deadbeef...xyz`) is not a token.
fn redact_hex(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in text.split_inclusive(|c: char| !c.is_ascii_alphanumeric()) {
        let word = piece.trim_end_matches(|c: char| !c.is_ascii_alphanumeric());
        if word.len() >= HEX_MIN && word.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            out.push_str(HEX);
            out.push_str(&piece[word.len()..]);
        } else {
            out.push_str(piece);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn an_email_address_becomes_a_marker() {
        for (text, expected) in [
            ("siti@warungsiti.example", "[email]"),
            ("siti+shop@warungsiti.example", "[email]"),
            (
                "Login failed for siti@warungsiti.example.",
                "Login failed for [email].",
            ),
            ("(siti@warungsiti.example)", "([email])"),
            ("\"siti@warungsiti.example\"", "\"[email]\""),
            ("a@b.co and c.d@e.fg", "[email] and [email]"),
            ("é@warungsiti.example", "[email]"),
        ] {
            assert_eq!(redact(text), expected, "{text}");
        }
    }

    #[test]
    fn a_package_version_and_a_bare_host_are_not_addresses() {
        for text in [
            "at node_modules/react@18.2.0/index.js:3:5",
            "pkg@1.0.0-rc.2",
            "user@localhost",
            "@ alone, and a@",
            "@warungsiti.example",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn a_url_loses_its_query_and_fragment_and_keeps_the_line_and_column() {
        for (text, expected) in [
            (
                "Failed at https://app.lumio.test/items?search=teh#top now",
                "Failed at https://app.lumio.test/items now",
            ),
            (
                "at load (https://app.lumio.test/assets/app.js?v=3:12:34)",
                "at load (https://app.lumio.test/assets/app.js:12:34)",
            ),
            (
                "at https://app.lumio.test/assets/app.js#frag:7",
                "at https://app.lumio.test/assets/app.js:7",
            ),
            (
                "url=https://app.lumio.test/a?b=1",
                "url=https://app.lumio.test/a",
            ),
            (
                "https://app.lumio.test/a.js:12:34",
                "https://app.lumio.test/a.js:12:34",
            ),
            (
                "https://[2001:db8::1]:8443/a?email=x",
                "https://[2001:db8::1]:8443/a",
            ),
        ] {
            assert_eq!(redact(text), expected, "{text}");
        }
    }

    // The browser reports the URLs it called, which have the `/api` prefix of the web host.
    #[test]
    fn a_path_token_loses_its_query() {
        assert_eq!(
            redact("GET /api/items?search=teh 500"),
            "GET /api/items 500"
        );
        assert_eq!(
            redact("fetch '/api/sales?from=2026-12-01' failed"),
            "fetch '/api/sales' failed"
        );
        // Only a URL or a path is cut: a question mark in a sentence stays.
        assert_eq!(redact("Why did it fail?"), "Why did it fail?");
    }

    #[test]
    fn a_word_with_a_slash_before_its_question_mark_loses_its_query() {
        for (text, expected) in [
            ("path=/api/items?search=Siti", "path=/api/items"),
            ("api/items?q=1", "api/items"),
            ("items?q=1", "items?q=1"),
        ] {
            assert_eq!(redact(text), expected, "{text}");
        }
    }

    #[test]
    fn the_userinfo_of_a_url_is_dropped() {
        for (text, expected) in [
            ("https://user:secret@10.0.0.1/", "https://10.0.0.1/"),
            ("https://user:secret@localhost/a", "https://localhost/a"),
            ("https://user:p!ss@host.example/a", "https://host.example/a"),
            ("https://user@host.example?x=1", "https://host.example"),
            // An `@` after the path is not userinfo.
            (
                "https://host.example/@scope/pkg",
                "https://host.example/@scope/pkg",
            ),
        ] {
            assert_eq!(redact(text), expected, "{text}");
        }
    }

    #[test]
    fn del_c1_and_bidirectional_controls_are_replaced() {
        assert_eq!(
            redact("a\u{7f}b\u{85}c\u{9b}d\u{202e}e\u{2066}f\u{2069}g"),
            "a\u{fffd}b\u{fffd}c\u{fffd}d\u{fffd}e\u{fffd}f\u{fffd}g"
        );
        // The controls below U+0020 are left to the JSON formatter, which escapes them.
        assert_eq!(redact("line\none\ttab"), "line\none\ttab");
    }

    #[test]
    fn an_email_in_a_query_goes_with_the_query() {
        assert_eq!(
            redact("see /reset?email=siti@warungsiti.example"),
            "see /reset"
        );
    }

    #[test]
    fn a_long_hex_run_becomes_a_marker_and_a_short_one_stays() {
        let token = "3f9a1c5e7b2d40869e1a7c3b5d8f02a46c9e1b7d3a5f80c2e4b6d9a1c3e5f708";
        assert_eq!(redact(&format!("token {token}")), "token [hex]");
        assert_eq!(
            redact(&format!("__Host-lumio_session={token};")),
            "__Host-lumio_session=[hex];"
        );
        // A token that touches a letter of another script is still a word of its own.
        assert_eq!(redact(&format!("トークン{token}")), "トークン[hex]");
        for text in [
            "chunk-3f9a1c5e.js",
            "id 0198a3b2-7c4d-7e11-9f6a-2b8c4d1e5f30",
            // A word that merely starts with hex digits is not a token.
            &format!("{token}xyz"),
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn text_with_nothing_to_hide_is_unchanged() {
        for text in [
            "",
            "TypeError: Cannot read properties of undefined (reading 'name')",
            "Gagal memuat daftar menu: koneksi terputus",
            "日本語のエラー\nsecond line\twith a tab",
        ] {
            assert_eq!(redact(text), text);
        }
    }
}
