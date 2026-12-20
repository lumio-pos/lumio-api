use std::{ffi::OsString, net::SocketAddr, os::unix::ffi::OsStringExt};

use lumio_api::{Config, ConfigError, MailConfig, database_url};

const OWNER_DATABASE_URL: &str = "LUMIO_OWNER_DATABASE_URL";
const WEB_ORIGIN: (&str, &str) = ("LUMIO_WEB_ORIGIN", "https://app.lumio.test");
// Production is the default and needs a mail key, which most tests are not about, so `lookup_dev`
// adds this.
const DEVELOPMENT: (&str, &str) = ("LUMIO_ENV", "development");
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

fn lookup_dev(vars: &[(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
    let all: Vec<_> = std::iter::once(DEVELOPMENT)
        .chain(vars.iter().copied())
        .collect();
    move |name| lookup(&all)(name)
}

#[test]
fn bind_addr_defaults_to_loopback_port_8080() {
    let config = Config::from_lookup(lookup_dev(&[DATABASE_URL, WEB_ORIGIN])).unwrap();
    assert_eq!(
        config.bind_addr,
        "127.0.0.1:8080".parse::<SocketAddr>().unwrap()
    );
}

#[test]
fn bind_addr_is_read_from_lumio_bind_addr() {
    let config = Config::from_lookup(lookup_dev(&[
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
    let error = Config::from_lookup(lookup_dev(&[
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
            ConfigError::NotUtf8 {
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
    let message = Config::from_lookup(lookup_dev(&[WEB_ORIGIN]))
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
    let message = Config::from_lookup(lookup_dev(&[invalid, WEB_ORIGIN]))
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
        "LUMIO_ENV" => Some(DEVELOPMENT.1.into()),
        _ => None,
    })
    .unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::NotUtf8 {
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
    let config = Config::from_lookup(lookup_dev(&[DATABASE_URL, WEB_ORIGIN])).unwrap();
    let debug = format!("{config:?}");
    assert!(!debug.contains("s3cret"), "{debug}");
}

#[test]
fn web_origin_is_required() {
    let error = Config::from_lookup(lookup_dev(&[DATABASE_URL])).unwrap_err();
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
    Config::from_lookup(lookup_dev(&[DATABASE_URL, ("LUMIO_WEB_ORIGIN", value)]))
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

const API_KEY: (&str, &str) = ("LUMIO_RESEND_API_KEY", "re_s3cret_key");
const MAIL_FROM: (&str, &str) = ("LUMIO_MAIL_FROM", "Lumio <no-reply@lumio.test>");

fn mail_of(vars: &[(&'static str, &'static str)]) -> Result<MailConfig, ConfigError> {
    let mut all = vec![DATABASE_URL, WEB_ORIGIN];
    all.extend_from_slice(vars);
    Config::from_lookup(lookup(&all)).map(|config| config.mail)
}

#[test]
fn production_is_the_default_and_refuses_to_start_without_a_resend_key() {
    for vars in [&[][..], &[("LUMIO_ENV", "production")], &[MAIL_FROM]] {
        let error = mail_of(vars).unwrap_err();
        assert!(
            matches!(error, ConfigError::MissingResendApiKey),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("LUMIO_RESEND_API_KEY"),
            "{error}"
        );
    }
    // An empty value counts as unset.
    let error = mail_of(&[("LUMIO_RESEND_API_KEY", ""), MAIL_FROM]).unwrap_err();
    assert!(
        matches!(error, ConfigError::MissingResendApiKey),
        "{error:?}"
    );
}

#[test]
fn a_resend_key_needs_a_sender() {
    for environment in ["production", "development"] {
        let error = mail_of(&[("LUMIO_ENV", environment), API_KEY]).unwrap_err();
        assert!(matches!(error, ConfigError::MissingMailFrom), "{error:?}");
        assert!(error.to_string().contains("LUMIO_MAIL_FROM"), "{error}");
    }
}

#[test]
fn development_without_a_key_uses_the_log_transport() {
    let mail = mail_of(&[DEVELOPMENT]).unwrap();
    assert!(matches!(mail, MailConfig::Log), "{mail:?}");
}

#[test]
fn a_key_and_a_sender_select_resend_in_both_environments() {
    for environment in ["production", "development"] {
        let mail = mail_of(&[("LUMIO_ENV", environment), API_KEY, MAIL_FROM]).unwrap();
        assert!(matches!(mail, MailConfig::Resend { .. }), "{mail:?}");
    }
}

#[test]
fn an_unknown_environment_is_refused() {
    let error = mail_of(&[("LUMIO_ENV", "staging")]).unwrap_err();
    assert!(
        matches!(error, ConfigError::InvalidEnvironment),
        "{error:?}"
    );
}

#[test]
fn a_key_that_is_not_utf8_is_refused_without_echoing_it() {
    let error = Config::from_lookup(|name| match name {
        "LUMIO_DATABASE_URL" => Some(DATABASE_URL.1.into()),
        "LUMIO_WEB_ORIGIN" => Some(WEB_ORIGIN.1.into()),
        "LUMIO_RESEND_API_KEY" => Some(OsString::from_vec(b"re_s3\xffcret".to_vec())),
        _ => None,
    })
    .unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::NotUtf8 {
                name: "LUMIO_RESEND_API_KEY"
            }
        ),
        "{error:?}"
    );
    assert!(!error.to_string().contains("s3"), "{error}");
}

#[test]
fn debug_output_hides_the_resend_key() {
    let config =
        Config::from_lookup(lookup(&[DATABASE_URL, WEB_ORIGIN, API_KEY, MAIL_FROM])).unwrap();
    let debug = format!("{config:?}");
    assert!(debug.contains("hidden"), "{debug}");
    assert!(!debug.contains("s3cret"), "{debug}");
}

#[test]
fn a_sender_that_resend_would_refuse_fails_at_startup() {
    for from in [
        "Lumio no-reply@lumio.test",
        "no-reply@lumio",
        "Lumio <no-reply@lumio>",
        "\"Lumio\" <no-reply@lumio.test>",
        "Lumio <no-reply@lumio.test",
    ] {
        let error = mail_of(&[API_KEY, ("LUMIO_MAIL_FROM", from)]).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidMailFrom),
            "{from:?}: {error:?}"
        );
    }
    for from in ["Lumio <no-reply@lumio.test>", "no-reply@lumio.test"] {
        let mail = mail_of(&[API_KEY, ("LUMIO_MAIL_FROM", from)]).unwrap();
        assert!(matches!(mail, MailConfig::Resend { .. }), "{mail:?}");
    }
}

#[test]
fn a_key_with_a_space_or_a_newline_fails_at_startup_without_echoing_it() {
    for key in ["re_abc ", "re_abc\n", "re abc"] {
        let error = mail_of(&[("LUMIO_RESEND_API_KEY", key), MAIL_FROM]).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidResendApiKey),
            "{error:?}"
        );
        assert!(!error.to_string().contains("re_abc"), "{error}");
    }
}

#[test]
fn production_refuses_a_plain_http_web_origin_and_development_accepts_it() {
    let production = |origin: &'static str| {
        Config::from_lookup(lookup(&[
            DATABASE_URL,
            ("LUMIO_WEB_ORIGIN", origin),
            API_KEY,
            MAIL_FROM,
        ]))
    };
    let error = production("http://app.lumio.test").unwrap_err();
    assert!(matches!(error, ConfigError::InsecureWebOrigin), "{error:?}");
    assert!(production("https://app.lumio.test").is_ok());
    assert!(with_web_origin("http://app.lumio.test").is_ok());
}

#[test]
fn an_empty_or_non_utf8_environment_is_read_like_the_mail_settings() {
    let error = mail_of(&[("LUMIO_ENV", "")]).unwrap_err();
    assert!(
        matches!(error, ConfigError::MissingResendApiKey),
        "{error:?}"
    );

    let error = Config::from_lookup(|name| match name {
        "LUMIO_DATABASE_URL" => Some(DATABASE_URL.1.into()),
        "LUMIO_WEB_ORIGIN" => Some(WEB_ORIGIN.1.into()),
        "LUMIO_ENV" => Some(OsString::from_vec(b"develop\xffment".to_vec())),
        _ => None,
    })
    .unwrap_err();
    assert!(
        matches!(error, ConfigError::NotUtf8 { name: "LUMIO_ENV" }),
        "{error:?}"
    );
}

const PIN_ITERATIONS: &str = "LUMIO_PIN_ITERATIONS";

fn pin_iterations(value: &'static str) -> Result<u32, ConfigError> {
    Config::from_lookup(lookup_dev(&[
        DATABASE_URL,
        WEB_ORIGIN,
        (PIN_ITERATIONS, value),
    ]))
    .map(|config| config.pin_iterations.get())
}

#[test]
fn pin_iterations_default_to_100000() {
    let config = Config::from_lookup(lookup_dev(&[DATABASE_URL, WEB_ORIGIN])).unwrap();
    assert_eq!(config.pin_iterations.get(), 100_000);
}

#[test]
fn pin_iterations_are_read_from_lumio_pin_iterations() {
    assert_eq!(pin_iterations("600000").unwrap(), 600_000);
    assert_eq!(pin_iterations("1").unwrap(), 1);
    assert_eq!(pin_iterations("2147483647").unwrap(), 2_147_483_647);
}

#[test]
fn a_pin_iteration_count_outside_the_range_or_not_a_number_stops_startup() {
    for value in [
        "0",
        "2147483648",
        "-1",
        "abc",
        "1.5",
        "1e5",
        " 100000",
        "100000 ",
    ] {
        let error = pin_iterations(value).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidPinIterations),
            "{value:?}: {error:?}"
        );
        assert_eq!(
            error.to_string(),
            "LUMIO_PIN_ITERATIONS must be a whole number from 1 to 2147483647"
        );
    }
}

const MIN_ANDROID: &str = "LUMIO_MIN_VERSION_CASHIER_ANDROID";
const MIN_DESKTOP: &str = "LUMIO_MIN_VERSION_CASHIER_DESKTOP";

fn min_versions(vars: &[(&'static str, &'static str)]) -> Result<(String, String), ConfigError> {
    let mut all = vec![DATABASE_URL, WEB_ORIGIN];
    all.extend_from_slice(vars);
    Config::from_lookup(lookup_dev(&all)).map(|config| {
        (
            config.min_versions.cashier_android.as_str().to_owned(),
            config.min_versions.cashier_desktop.as_str().to_owned(),
        )
    })
}

#[test]
fn the_minimum_versions_default_to_none_and_are_kept_as_written() {
    assert_eq!(min_versions(&[]).unwrap(), ("0".to_owned(), "0".to_owned()));
    assert_eq!(
        min_versions(&[(MIN_ANDROID, "1.5"), (MIN_DESKTOP, "2.0.1.4")]).unwrap(),
        ("1.5".to_owned(), "2.0.1.4".to_owned())
    );
    // An empty value counts as unset, as a blank line of an env file is meant.
    assert_eq!(
        min_versions(&[(MIN_ANDROID, "")]).unwrap(),
        ("0".to_owned(), "0".to_owned())
    );
}

#[test]
fn a_minimum_version_that_is_not_a_dotted_number_stops_startup() {
    for (name, value) in [
        (MIN_ANDROID, "1.2.3-beta"),
        (MIN_ANDROID, "v1"),
        (MIN_DESKTOP, "1.2.3.4.5"),
        (MIN_DESKTOP, "1..2"),
        (MIN_DESKTOP, "1000000000"),
        (MIN_DESKTOP, " 1"),
    ] {
        let error = min_versions(&[(name, value)]).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidMinVersion { name: failed } if failed == name),
            "{value:?}: {error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!("{name} must be a version of 1 to 4 numbers separated by dots, such as 1.4.2")
        );
    }
}
