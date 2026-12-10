use std::{ffi::OsString, net::SocketAddr, os::unix::ffi::OsStringExt};

use lumio_api::{Config, ConfigError, database_url};

const OWNER_DATABASE_URL: &str = "LUMIO_OWNER_DATABASE_URL";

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

#[test]
fn database_url_errors_name_the_variable_and_never_echo_its_value() {
    let lookup = |value: &'static [u8]| {
        move |name: &str| (name == OWNER_DATABASE_URL).then(|| OsString::from_vec(value.to_vec()))
    };

    let error = database_url(OWNER_DATABASE_URL, |_| None).unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::MissingDatabaseUrl {
                name: OWNER_DATABASE_URL
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.to_string(), "LUMIO_OWNER_DATABASE_URL is not set");

    let error = database_url(
        OWNER_DATABASE_URL,
        lookup(b"postgres://lumio_owner:pa\xffss@127.0.0.1/lumio"),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::DatabaseUrlNotUtf8 {
                name: OWNER_DATABASE_URL
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "LUMIO_OWNER_DATABASE_URL is not valid UTF-8"
    );

    let error = database_url(
        OWNER_DATABASE_URL,
        lookup(b"postgres://lumio_owner:s3cret@db:notaport/lumio"),
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::InvalidDatabaseUrl {
                name: OWNER_DATABASE_URL,
                ..
            }
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(
        message.starts_with("LUMIO_OWNER_DATABASE_URL is not a valid PostgreSQL URL"),
        "{message}"
    );
    assert!(!message.contains("s3cret"), "{message}");
}
