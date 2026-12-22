use std::net::{IpAddr, Ipv6Addr};

use axum::http::{HeaderMap, HeaderName};

const X_FORWARDED_FOR: HeaderName = HeaderName::from_static("x-forwarded-for");

// An IPv6 client is keyed by its /48: a tunnel broker or a server host hands out a /48
// for free, and any longer prefix gives one attacker tens of thousands of keys, enough to fill
// the client table and push every honest newcomer into the overflow bucket.
const IPV6_PREFIX_BYTES: usize = 6;

// The address a client's budgets are kept under. Caddy runs on the same VM, so every request
// reaches this service from loopback and the real client is in `X-Forwarded-For`. Caddy replaces
// the header with one address: the one in `Cf-Connecting-Ip` when the peer is in Cloudflare's
// ranges, the peer itself otherwise (`deploy/caddy/Caddyfile`). It also refuses a connection that
// shows no client certificate of this zone, so a client cannot name its own address. Only the
// rightmost value is trusted, so a value that is ever left of it cannot choose the key. A peer that
// is not loopback is a client that reached the port directly, and its header is its own claim and
// is ignored.
pub(super) fn client_key(peer: IpAddr, headers: &HeaderMap) -> IpAddr {
    let peer = peer.to_canonical();
    let address = if peer.is_loopback() {
        forwarded_client(headers).unwrap_or(peer)
    } else {
        peer
    };
    prefix(address)
}

// Each header line is one list, and a second line is appended after the first, so the last value
// of the last line is the rightmost one.
fn forwarded_client(headers: &HeaderMap) -> Option<IpAddr> {
    let line = headers.get_all(X_FORWARDED_FOR).iter().next_back()?;
    let value = line.to_str().ok()?.rsplit(',').next()?;
    value
        .trim()
        .parse::<IpAddr>()
        .ok()
        .map(|ip| ip.to_canonical())
}

fn prefix(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V4(_) => address,
        IpAddr::V6(v6) => {
            let mut octets = v6.octets();
            octets[IPV6_PREFIX_BYTES..].fill(0);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
    }
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::*;

    fn headers(lines: &[&str]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for line in lines {
            map.append(X_FORWARDED_FOR, HeaderValue::from_str(line).unwrap());
        }
        map
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn the_key_of_a_request_follows_the_trust_rules() {
        let cases: &[(&str, &str, &[&str], &str)] = &[
            (
                "a peer with no header is its own client",
                "203.0.113.7",
                &[],
                "203.0.113.7",
            ),
            (
                "a header from a public peer is ignored",
                "203.0.113.7",
                &["198.51.100.9"],
                "203.0.113.7",
            ),
            (
                "a header from a private peer is ignored",
                "10.0.0.5",
                &["198.51.100.9"],
                "10.0.0.5",
            ),
            (
                "loopback takes the forwarded address",
                "127.0.0.1",
                &["198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "IPv6 loopback takes the forwarded address",
                "::1",
                &["198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "mapped loopback takes the forwarded address",
                "::ffff:127.0.0.1",
                &["198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "only the rightmost value of a list counts",
                "127.0.0.1",
                &["6.6.6.6, 7.7.7.7,198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "only the last header line counts",
                "127.0.0.1",
                &["6.6.6.6, 7.7.7.7", "198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "the rightmost value of the last line counts",
                "127.0.0.1",
                &["6.6.6.6", "7.7.7.7, 198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "an unparsable rightmost value falls back to the peer",
                "127.0.0.1",
                &["198.51.100.9, not-an-address"],
                "127.0.0.1",
            ),
            (
                "a value with a port falls back to the peer",
                "127.0.0.1",
                &["198.51.100.9:443"],
                "127.0.0.1",
            ),
            (
                "an empty header falls back to the peer",
                "127.0.0.1",
                &[""],
                "127.0.0.1",
            ),
            (
                "a trailing comma falls back to the peer",
                "127.0.0.1",
                &["198.51.100.9,"],
                "127.0.0.1",
            ),
            (
                "a forwarded mapped address is its IPv4 address",
                "127.0.0.1",
                &["::ffff:198.51.100.9"],
                "198.51.100.9",
            ),
            (
                "a mapped public peer is its IPv4 address",
                "::ffff:203.0.113.7",
                &[],
                "203.0.113.7",
            ),
            (
                "an IPv6 peer is keyed by its /48",
                "2001:db8:1:2:aaaa:bbbb:cccc:dddd",
                &[],
                "2001:db8:1::",
            ),
            (
                "a forwarded IPv6 client is keyed by its /48",
                "127.0.0.1",
                &["2001:db8:1:2:aaaa:bbbb:cccc:dddd"],
                "2001:db8:1::",
            ),
        ];
        for (name, peer, lines, expected) in cases {
            assert_eq!(
                client_key(ip(peer), &headers(lines)),
                ip(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn two_addresses_of_one_ipv6_48_share_a_key() {
        let none = HeaderMap::new();
        assert_eq!(
            client_key(ip("2001:db8:1:2::1"), &none),
            client_key(ip("2001:db8:1:2:ffff::9"), &none)
        );
        assert_eq!(
            client_key(ip("2001:db8:1:2::1"), &none),
            client_key(ip("2001:db8:1:3::1"), &none)
        );
        assert_ne!(
            client_key(ip("2001:db8:1:2::1"), &none),
            client_key(ip("2001:db8:2::1"), &none)
        );
    }
}
