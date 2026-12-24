use std::{ffi::OsString, net::SocketAddr, os::unix::ffi::OsStringExt};

use lumio_api::{Config, ConfigError, MailConfig, ServiceAccountError, database_url};

use crate::common::fcm::{GOOGLE_TOKEN_URI, PRIVATE_KEY, key_file, key_file_with};

const OWNER_DATABASE_URL: &str = "LUMIO_OWNER_DATABASE_URL";
const WEB_ORIGIN: (&str, &str) = ("LUMIO_WEB_ORIGIN", "https://app.lumio.test");
// Production is the default and needs a mail key, which most tests are not about, so `lookup_dev`
// adds this.
const DEVELOPMENT: (&str, &str) = ("LUMIO_ENV", "development");
const DATABASE_URL: (&str, &str) = (
    "LUMIO_DATABASE_URL",
    "postgres://lumio_app:s3cret@127.0.0.1:5432/lumio",
);

// Made-up plan prices and bank details, which every environment must set. A test that is about
// something else gets them from `lookup`, and a test that is about them names its own first.
const BILLING: [(&str, &str); 5] = [
    ("LUMIO_PLAN_MONTHLY_PER_OUTLET", "10000"),
    ("LUMIO_PLAN_YEARLY_PER_OUTLET", "100000"),
    ("LUMIO_BANK_NAME", "Bank Uji"),
    ("LUMIO_BANK_ACCOUNT_NUMBER", "000-000-0000"),
    ("LUMIO_BANK_ACCOUNT_HOLDER", "PT Uji Lumio"),
];

fn billing_var(name: &str) -> Option<OsString> {
    BILLING
        .iter()
        .find(|(var, _)| *var == name)
        .map(|(_, value)| value.into())
}

fn lookup<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        vars.iter()
            .find(|(var, _)| *var == name)
            .map(|(_, value)| value.into())
            .or_else(|| billing_var(name))
    }
}

fn lookup_dev<'a>(vars: &[(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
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

// A URL whose password ends the host part too early is refused as a whole, because PostgreSQL or the
// driver would put the rest of the password in the log.
#[test]
fn invalid_database_url_is_rejected_without_echoing_it() {
    for invalid in [
        "postgres://lumio_app:s3cret@db:notaport/lumio",
        "postgres://lumio_app:/s3cret@localhost/lumio?host=/var/run/postgresql",
        "postgres://lumio_app:12/s3cret@127.0.0.1/lumio",
        "postgres://lumio_app:?s3cret@127.0.0.1/lumio",
        "postgres://lumio_app:#s3cret@127.0.0.1/lumio",
        "postgres://lumio_app:ab@cd/s3cret@127.0.0.1/lumio",
        "postgres:/lumio_app:s3cret@127.0.0.1/lumio",
    ] {
        let message =
            Config::from_lookup(lookup_dev(&[("LUMIO_DATABASE_URL", invalid), WEB_ORIGIN]))
                .unwrap_err()
                .to_string();
        assert!(message.contains("LUMIO_DATABASE_URL"), "{message}");
        assert!(!message.contains("s3cret"), "{message}");
    }
}

#[test]
fn non_utf8_database_url_is_rejected_without_echoing_it() {
    let error = Config::from_lookup(|name| match name {
        "LUMIO_DATABASE_URL" => Some(OsString::from_vec(
            b"postgres://lumio_app:pa\xffss@127.0.0.1/lumio".to_vec(),
        )),
        "LUMIO_WEB_ORIGIN" => Some(WEB_ORIGIN.1.into()),
        "LUMIO_ENV" => Some(DEVELOPMENT.1.into()),
        _ => billing_var(name),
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
const PHOTO_URL: (&str, &str) = (
    "LUMIO_PHOTO_CONTAINER_URL",
    "https://lumio.blob.core.windows.net/photos",
);
const PHOTO_SAS: (&str, &str) = (
    "LUMIO_PHOTO_CONTAINER_SAS",
    "sv=2023-11-03&sr=c&sp=racwd&se=2027-12-31T00%3A00%3A00Z&sig=t0pS3cretSig%3D",
);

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
        let mail = mail_of(&[
            ("LUMIO_ENV", environment),
            API_KEY,
            MAIL_FROM,
            PHOTO_URL,
            PHOTO_SAS,
        ])
        .unwrap();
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
        _ => billing_var(name),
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
    let config = Config::from_lookup(lookup(&[
        DATABASE_URL,
        WEB_ORIGIN,
        API_KEY,
        MAIL_FROM,
        PHOTO_URL,
        PHOTO_SAS,
    ]))
    .unwrap();
    let debug = format!("{config:?}");
    assert!(debug.contains("hidden"), "{debug}");
    assert!(!debug.contains("s3cret"), "{debug}");
    assert!(!debug.contains("t0pS3cretSig"), "{debug}");
}

fn photos_of(
    vars: &[(&'static str, &'static str)],
) -> Result<Option<lumio_api::PhotoConfig>, ConfigError> {
    let mut all = vec![DATABASE_URL, WEB_ORIGIN];
    all.extend_from_slice(vars);
    Config::from_lookup(lookup(&all)).map(|config| config.photos)
}

#[test]
fn production_refuses_to_start_without_a_photo_container() {
    let error = photos_of(&[API_KEY, MAIL_FROM]).unwrap_err();
    assert!(
        matches!(error, ConfigError::MissingPhotoStorage),
        "{error:?}"
    );
    let text = error.to_string();
    assert!(text.contains("LUMIO_PHOTO_CONTAINER_URL"), "{text}");
    assert!(text.contains("LUMIO_PHOTO_CONTAINER_SAS"), "{text}");
}

#[test]
fn development_without_a_photo_container_has_photos_off() {
    let photos = photos_of(&[DEVELOPMENT]).unwrap();
    assert!(photos.is_none());
}

#[test]
fn one_photo_setting_without_the_other_is_refused_in_both_environments() {
    for environment in ["production", "development"] {
        for (present, missing) in [
            (PHOTO_URL, "LUMIO_PHOTO_CONTAINER_SAS"),
            (PHOTO_SAS, "LUMIO_PHOTO_CONTAINER_URL"),
        ] {
            let error =
                photos_of(&[("LUMIO_ENV", environment), API_KEY, MAIL_FROM, present]).unwrap_err();
            assert!(
                matches!(&error, ConfigError::IncompletePhotoStorage { name } if *name == missing),
                "{error:?}"
            );
        }
    }
}

#[test]
fn both_photo_settings_select_the_storage_and_never_show_the_signature() {
    let photos = photos_of(&[DEVELOPMENT, PHOTO_URL, PHOTO_SAS])
        .unwrap()
        .unwrap();
    assert_eq!(
        photos.container_url.as_str(),
        "https://lumio.blob.core.windows.net/photos"
    );
    let debug = format!("{photos:?}");
    assert!(debug.contains("hidden"), "{debug}");
    assert!(!debug.contains("t0pS3cretSig"), "{debug}");
}

#[test]
fn a_photo_container_url_that_is_not_a_container_is_refused_without_echoing_the_signature() {
    for url in [
        "not a url",
        "https://lumio.blob.core.windows.net",
        "https://lumio.blob.core.windows.net/photos?sig=abc",
        "https://user:pw@lumio.blob.core.windows.net/photos",
        "ftp://lumio.blob.core.windows.net/photos",
    ] {
        let error =
            photos_of(&[DEVELOPMENT, ("LUMIO_PHOTO_CONTAINER_URL", url), PHOTO_SAS]).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidPhotoContainerUrl),
            "{url}: {error:?}"
        );
        let text = error.to_string();
        assert!(!text.contains("abc") && !text.contains("pw@"), "{text}");
    }
}

#[test]
fn production_refuses_a_plain_http_photo_container_and_development_accepts_it() {
    let http = ("LUMIO_PHOTO_CONTAINER_URL", "http://127.0.0.1:10000/photos");
    let error = photos_of(&[API_KEY, MAIL_FROM, http, PHOTO_SAS]).unwrap_err();
    assert!(
        matches!(error, ConfigError::InsecurePhotoContainerUrl),
        "{error:?}"
    );
    assert!(
        photos_of(&[DEVELOPMENT, http, PHOTO_SAS])
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_photo_sas_that_is_not_a_container_sas_with_all_four_rights_is_refused() {
    for sas in [
        // An account SAS reaches every container of the account, the backups included.
        "sv=2023-11-03&ss=b&srt=sco&sp=racwd&sig=abc",
        // An object SAS, a missing right, no signature, a leading question mark, a space.
        "sv=2023-11-03&sr=b&sp=racwd&sig=abc",
        "sv=2023-11-03&sr=c&sp=rcw&sig=abc",
        "sv=2023-11-03&sr=c&sp=racwd",
        "?sv=2023-11-03&sr=c&sp=racwd&sig=abc",
        "sv=2023-11-03&sr=c&sp=racwd&sig=a bc",
        // A `#` would end the URL, so every request would go out without the signature.
        "sv=2023-11-03&sr=c&sp=racwd&sig=abc#frag",
    ] {
        let error =
            photos_of(&[DEVELOPMENT, PHOTO_URL, ("LUMIO_PHOTO_CONTAINER_SAS", sas)]).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidPhotoSas),
            "{sas}: {error:?}"
        );
        assert!(!error.to_string().contains("abc"), "{error}");
    }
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
        let mail = mail_of(&[API_KEY, ("LUMIO_MAIL_FROM", from), PHOTO_URL, PHOTO_SAS]).unwrap();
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
            PHOTO_URL,
            PHOTO_SAS,
        ]))
    };
    let error = production("http://app.lumio.test").unwrap_err();
    assert!(matches!(error, ConfigError::InsecureWebOrigin), "{error:?}");
    assert!(production("https://app.lumio.test").is_ok());
    assert!(with_web_origin("http://app.lumio.test").is_ok());
}

// The other mistakes in a setting of the console are in `startup.rs`.
#[test]
fn production_refuses_a_plain_http_console_origin_and_development_accepts_it() {
    let console = |environment: &'static str| {
        Config::from_lookup(lookup(&[
            ("LUMIO_ENV", environment),
            DATABASE_URL,
            WEB_ORIGIN,
            API_KEY,
            MAIL_FROM,
            PHOTO_URL,
            PHOTO_SAS,
            ("LUMIO_CONSOLE_ORIGIN", "http://console.lumio.test"),
            ("LUMIO_OPERATOR_DATABASE_URL", DATABASE_URL.1),
            ("LUMIO_CONSOLE_KEY", &"5ec2e7a1".repeat(8)),
        ]))
        .unwrap()
        .console
    };
    assert!(matches!(
        console("production"),
        Err(ConfigError::InsecureConsoleOrigin)
    ));
    assert_eq!(
        console("development").unwrap().unwrap().origin.as_str(),
        "http://console.lumio.test"
    );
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
        _ => billing_var(name),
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

// A key file of the test's own, removed when the guard drops.
struct KeyFile(std::path::PathBuf);

impl KeyFile {
    fn write(name: &str, content: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("lumio-fcm-{}-{name}.json", std::process::id()));
        std::fs::write(&path, content).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        // A leftover in the temp folder harms nothing, so a failure is not worth a panic in a drop.
        let _ = std::fs::remove_file(&self.0);
    }
}

fn fcm_of(
    environment: &str,
    file: Option<&str>,
) -> Result<Option<lumio_api::FcmServiceAccount>, ConfigError> {
    let mut vars = vec![
        DATABASE_URL,
        WEB_ORIGIN,
        API_KEY,
        MAIL_FROM,
        PHOTO_URL,
        PHOTO_SAS,
        ("LUMIO_ENV", environment),
    ];
    if let Some(file) = file {
        vars.push(("LUMIO_FCM_SERVICE_ACCOUNT_FILE", file));
    }
    Config::from_lookup(lookup(&vars)).map(|config| config.fcm)
}

#[test]
fn without_a_key_file_push_is_off_in_both_environments() {
    for environment in ["development", "production"] {
        assert!(
            fcm_of(environment, None).unwrap().is_none(),
            "{environment}"
        );
    }
}

#[test]
fn a_key_file_selects_push_and_debug_output_hides_the_key() {
    let file = KeyFile::write("usable", &key_file(GOOGLE_TOKEN_URI).to_string());
    let account = fcm_of("production", Some(file.path())).unwrap().unwrap();
    let debug = format!("{account:?}");
    assert!(debug.contains("hidden"), "{debug}");
    assert!(!debug.contains("PRIVATE"), "{debug}");
    assert!(
        !debug.contains(PRIVATE_KEY.lines().nth(1).unwrap()),
        "{debug}"
    );
}

#[test]
fn a_missing_key_file_stops_startup_without_its_path() {
    let error = fcm_of("development", Some("/nonexistent/lumio-fcm.json")).unwrap_err();
    assert!(
        matches!(
            error,
            ConfigError::UnreadableFcmServiceAccountFile(std::io::ErrorKind::NotFound)
        ),
        "{error:?}"
    );
    assert!(!error.to_string().contains("nonexistent"), "{error}");
}

#[test]
fn a_key_file_that_cannot_be_used_stops_startup_without_quoting_it() {
    let secret = "TOPSECRETVALUE";
    let armoured = format!("-----BEGIN PRIVATE KEY-----\n{secret}\n-----END PRIVATE KEY-----\n");
    let pkcs1 = "-----BEGIN RSA PRIVATE KEY-----\nMAA=\n-----END RSA PRIVATE KEY-----\n";
    let cases = [
        ("not-json", format!("{{ {secret}")),
        ("no-fields", format!(r#"{{"type": "{secret}"}}"#)),
        ("wrong-type", key_file_with("type", secret)),
        (
            "project-id",
            key_file_with("project_id", &format!("Lumio_{secret}")),
        ),
        ("empty-email", key_file_with("client_email", "")),
        ("token-uri", key_file_with("token_uri", secret)),
        ("armour-only", key_file_with("private_key", &armoured)),
        ("pkcs1", key_file_with("private_key", pkcs1)),
        ("not-a-key", key_file_with("private_key", secret)),
    ];
    for (name, content) in cases {
        let file = KeyFile::write(name, &content);
        let error = fcm_of("development", Some(file.path())).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidFcmServiceAccount(_)),
            "{name}: {error:?}"
        );
        assert!(!error.to_string().contains(secret), "{name}: {error}");
        assert!(!error.to_string().contains("MAA="), "{name}: {error}");
    }
}

#[test]
fn production_takes_only_the_token_endpoint_of_google_and_development_any() {
    for (name, uri) in [
        ("http", "http://127.0.0.1:9099/token"),
        ("other-host", "https://oauth2.example.test/token"),
    ] {
        let file = KeyFile::write(name, &key_file_with("token_uri", uri));
        let error = fcm_of("production", Some(file.path())).unwrap_err();
        assert!(
            matches!(
                error,
                ConfigError::InvalidFcmServiceAccount(ServiceAccountError::ForeignTokenUri)
            ),
            "{name}: {error:?}"
        );
        assert!(fcm_of("development", Some(file.path())).unwrap().is_some());
    }
}

const PLAN_MONTHLY: &str = "LUMIO_PLAN_MONTHLY_PER_OUTLET";
const PLAN_YEARLY: &str = "LUMIO_PLAN_YEARLY_PER_OUTLET";
const BANK_NAME: &str = "LUMIO_BANK_NAME";
const BANK_ACCOUNT_NUMBER: &str = "LUMIO_BANK_ACCOUNT_NUMBER";
const BANK_ACCOUNT_HOLDER: &str = "LUMIO_BANK_ACCOUNT_HOLDER";

// A development environment where `name` is set to `value`, or is not set at all.
fn billing_of(name: &'static str, value: Option<&'static str>) -> Result<Config, ConfigError> {
    Config::from_lookup(|var| {
        if var == name {
            value.map(Into::into)
        } else {
            lookup_dev(&[DATABASE_URL, WEB_ORIGIN])(var)
        }
    })
}

#[test]
fn the_prices_and_the_bank_account_are_read_from_the_environment() {
    let config = Config::from_lookup(lookup_dev(&[
        DATABASE_URL,
        WEB_ORIGIN,
        (PLAN_MONTHLY, "10500"),
        (PLAN_YEARLY, "1000000000"),
        (BANK_NAME, "  Bank Uji  "),
        (BANK_ACCOUNT_NUMBER, "111 222-333"),
        (BANK_ACCOUNT_HOLDER, "PT Lain"),
    ]))
    .unwrap();
    assert_eq!(
        format!("{:?}", config.billing.prices),
        "PlanPrices { monthly_per_outlet: 10500, yearly_per_outlet: 1000000000 }"
    );
    let debug = format!("{:?}", config.billing);
    assert!(debug.contains("Bank Uji"), "{debug}");
    assert!(debug.contains("PT Lain"), "{debug}");
}

#[test]
fn each_price_and_bank_detail_is_required_in_every_environment() {
    for name in [
        PLAN_MONTHLY,
        PLAN_YEARLY,
        BANK_NAME,
        BANK_ACCOUNT_NUMBER,
        BANK_ACCOUNT_HOLDER,
    ] {
        // An empty value counts as unset, as a blank line of an env file is meant.
        for value in [None, Some("")] {
            let error = billing_of(name, value).unwrap_err();
            assert!(
                matches!(error, ConfigError::MissingSetting { name: missing } if missing == name),
                "{name}: {error:?}"
            );
            assert!(error.to_string().starts_with(name), "{error}");
        }
    }
}

#[test]
fn a_price_that_is_not_a_whole_amount_of_rupiah_from_1_to_a_billion_stops_startup() {
    for name in [PLAN_MONTHLY, PLAN_YEARLY] {
        for value in [
            "0",
            "-1",
            "+100",
            "1.5",
            "1e5",
            "10 000",
            "10,000",
            " 100",
            "abc",
            "1000000001",
            "99999999999999999999",
        ] {
            let error = billing_of(name, Some(value)).unwrap_err();
            assert!(
                matches!(error, ConfigError::InvalidPlanPrice { name: failed } if failed == name),
                "{name} {value:?}: {error:?}"
            );
            // The whole message is fixed, so the value is not in it.
            assert_eq!(
                error.to_string(),
                format!(
                    "{name} must be a whole number of rupiah from 1 to 1000000000, in digits only"
                )
            );
        }
    }
}

#[test]
fn a_bank_detail_that_is_not_valid_stops_startup_without_echoing_it() {
    let too_long: &'static str = Box::leak("x".repeat(101).into_boxed_str());
    let number_too_long: &'static str = Box::leak("1".repeat(41).into_boxed_str());
    for (name, value) in [
        (BANK_NAME, "   "),
        (BANK_NAME, too_long),
        (BANK_NAME, "Bank\nUji"),
        (BANK_ACCOUNT_HOLDER, too_long),
        (BANK_ACCOUNT_HOLDER, "PT\tUji"),
        (BANK_ACCOUNT_NUMBER, "12a45"),
        (BANK_ACCOUNT_NUMBER, "12.345"),
        (BANK_ACCOUNT_NUMBER, "- -"),
        (BANK_ACCOUNT_NUMBER, number_too_long),
    ] {
        let error = billing_of(name, Some(value)).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidBankDetail { name: failed } if failed == name),
            "{name} {value:?}: {error:?}"
        );
        // The whole message is fixed, so the value is not in it.
        assert_eq!(
            error.to_string(),
            format!(
                "{name} is not valid: a bank name and a holder are 1 to 100 printable characters, and an account number is up to 40 digits, spaces and dashes with at least one digit"
            )
        );
    }
}

#[test]
fn debug_output_hides_the_account_number() {
    let config = Config::from_lookup(lookup_dev(&[
        DATABASE_URL,
        WEB_ORIGIN,
        (BANK_ACCOUNT_NUMBER, "987654321"),
    ]))
    .unwrap();
    let debug = format!("{config:?}");
    assert!(!debug.contains("987654321"), "{debug}");
    assert!(!format!("{:?}", config.billing.bank).contains("987654321"));
}

#[test]
fn the_turnstile_secret_is_optional_in_every_environment_and_never_shown() {
    let base = [
        DATABASE_URL,
        WEB_ORIGIN,
        API_KEY,
        MAIL_FROM,
        PHOTO_URL,
        PHOTO_SAS,
    ];
    let of = |value: &'static str| {
        let mut all = base.to_vec();
        all.push(("LUMIO_TURNSTILE_SECRET_KEY", value));
        Config::from_lookup(lookup(&all))
    };

    // An empty value counts as unset.
    assert!(of("").unwrap().turnstile.is_none());
    let production = Config::from_lookup(lookup(&base)).unwrap();
    assert!(production.turnstile.is_none() && !production.development);

    let config = of("0x4AAAA_s3cret").unwrap();
    assert!(config.turnstile.is_some());
    assert!(!format!("{config:?}").contains("s3cret"), "{config:?}");

    for key in ["0x4_s3cret ", "0x4_s3cret\n", "0x4 s3cret", "0x4_s3crét"] {
        let error = of(key).unwrap_err();
        assert!(
            matches!(error, ConfigError::InvalidTurnstileSecret),
            "{error:?}"
        );
        assert!(!error.to_string().contains("s3cr"), "{error}");
    }
}
