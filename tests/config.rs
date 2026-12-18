use std::{ffi::OsString, net::SocketAddr, os::unix::ffi::OsStringExt};

use lumio_api::{Config, ConfigError, database_url};

const OWNER_DATABASE_URL: &str = "LUMIO_OWNER_DATABASE_URL";
const WEB_ORIGIN: (&str, &str) = ("LUMIO_WEB_ORIGIN", "https://app.lumio.test");
const DATABASE_URL: (&str, &str) = (
    "LUMIO_DATABASE_URL",
    "postgres://lumio_app:s3cret@127.0.0.1:5432/lumio",
);

fn lookup(vars: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
    move |name| {
        vars.iter()
            .find(|(var, _)| *var == name)
            .map(|(_, value)| value.into())
    }
}

#[test]
fn bind_addr_defaults_to_loopback_port_8080() {
    let config = Config::from_lookup(lookup(&[DATABASE_URL, WEB_ORIGIN])).unwrap();
    assert_eq!(
        config.bind_addr,
        "127.0.0.1:8080".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn bind_addr_is_read_from_lumio_bind_addr() {
    let config = Config::from_lookup(lookup(&[
        ("LUMIO_BIND_ADDR", "10.0.0.4:9000"),
        DATABASE_URL,
        WEB_ORIGIN,
    ]))
    .unwrap();
    assert_eq!(
        config.bind_addr,
        "10.0.0.4:9000".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn invalid_bind_addr_is_rejected_with_the_variable_and_value() {
    let error = Config::from_lookup(lookup(&[
        ("LUMIO_BIND_ADDR", "localhost:8080"),
        DATABASE_URL,
        WEB_ORIGIN,
    ]))
    .unwrap_err();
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

#[test]
fn database_url_is_required() {
    let message = Config::from_lookup(lookup(&[WEB_ORIGIN]))
        .unwrap_err()
        .to_string();
    assert!(message.contains("LUMIO_DATABASE_URL"), "{message}");
}

#[test]
fn invalid_database_url_is_rejected_without_echoing_it() {
    let invalid = (
        "LUMIO_DATABASE_URL",
        "postgres://lumio_app:s3cret@db:notaport/lumio",
    );
    let message = Config::from_lookup(lookup(&[invalid, WEB_ORIGIN]))
        .unwrap_err()
        .to_string();
    assert!(message.contains("LUMIO_DATABASE_URL"), "{message}");
    assert!(!message.contains("s3cret"), "{message}");
}

#[test]
fn non_utf8_database_url_is_rejected_without_echoing_it() {
    let error = Config::from_lookup(|name| match name {
        "LUMIO_DATABASE_URL" => Some(OsString::from_vec(
            b"postgres://lumio_app:pa\xffss@127.0.0.1/lumio".to_vec(),
        )),
        "LUMIO_WEB_ORIGIN" => Some(WEB_ORIGIN.1.into()),
        _ => None,
    })
    .unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::DatabaseUrlNotUtf8 {
                name: "LUMIO_DATABASE_URL"
            }
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("LUMIO_DATABASE_URL"), "{message}");
    assert!(!message.contains("ss@127.0.0.1"), "{message}");
}

#[test]
fn debug_output_hides_the_database_password() {
    let config = Config::from_lookup(lookup(&[DATABASE_URL, WEB_ORIGIN])).unwrap();
    let debug = format!("{config:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
}

#[test]
fn web_origin_is_required() {
    let error = Config::from_lookup(lookup(&[DATABASE_URL])).unwrap_err();
    assert!(matches!(error, ConfigError::MissingWebOrigin), "{error:?}");
    assert_eq!(error.to_string(), "LUMIO_WEB_ORIGIN is not set");
}

#[test]
fn web_origin_is_read_in_its_browser_form() {
    let origin = |value: &'static str| {
        with_web_origin(value)
            .unwrap()
            .web_origin
            .as_str()
            .to_owned()
    };
    assert_eq!(origin("https://app.lumio.test"), "https://app.lumio.test");
    assert_eq!(origin("https://App.Lumio.test/"), "https://app.lumio.test");
    assert_eq!(origin("http://localhost:3000"), "http://localhost:3000");
    assert_eq!(
        origin("https://app.lumio.test:443"),
        "https://app.lumio.test"
    );
    assert_eq!(origin("http://app.lumio.test:80"), "http://app.lumio.test");
    assert_eq!(origin("https://app.lumio.test:"), "https://app.lumio.test");
    assert_eq!(
        origin("https://app.lumio.test:8443"),
        "https://app.lumio.test:8443"
    );
}

fn with_web_origin(value: &'static str) -> Result<Config, ConfigError> {
    Config::from_lookup(lookup(&[DATABASE_URL, ("LUMIO_WEB_ORIGIN", value)]))
}

#[test]
fn a_web_origin_that_is_not_an_origin_is_rejected() {
    for value in [
        "",
        "app.lumio.test",
        "ftp://app.lumio.test",
        "https://app.lumio.test/admin",
        "https://app.lumio.test?x=1",
        "https://user:pass@app.lumio.test",
    ] {
        let error = with_web_origin(value).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidWebOrigin),
            "{value:?}: {error:?}"
        );
        assert!(!error.to_string().contains("pass@"), "{error}");
    }
}
