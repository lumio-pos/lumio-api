use std::{ffi::OsString, net::SocketAddr};

use lumio_api::Config;

fn lookup_bind_addr(value: &'static str) -> impl Fn(&str) -> Option<OsString> {
    move |name| (name == "LUMIO_BIND_ADDR").then(|| value.into())
}

#[test]
fn bind_addr_defaults_to_loopback_port_8080() {
    let config = Config::from_lookup(|_| None).unwrap();
    assert_eq!(
        config.bind_addr,
        "127.0.0.1:8080".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn bind_addr_is_read_from_lumio_bind_addr() {
    let config = Config::from_lookup(lookup_bind_addr("10.0.0.4:9000")).unwrap();
    assert_eq!(
        config.bind_addr,
        "10.0.0.4:9000".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn invalid_bind_addr_is_rejected_with_the_variable_and_value() {
    let error = Config::from_lookup(lookup_bind_addr("localhost:8080")).unwrap_err();
    let message = error.to_string();
    assert!(message.contains("LUMIO_BIND_ADDR"), "{message}");
    assert!(message.contains("localhost:8080"), "{message}");
}
