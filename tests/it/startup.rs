use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, ChildStdout, Command, Stdio},
};

use reqwest::{Client, StatusCode};
use serde_json::Value;

use crate::common::{
    WEB_ORIGIN, http_client,
    platform::{CONSOLE_HOST, CONSOLE_ORIGIN, GET_PLATFORM_SESSION},
};

#[test]
fn the_api_refuses_to_start_without_root_certificates_and_says_why() {
    let output = Command::new(env!("CARGO_BIN_EXE_lumio-api"))
        .env_clear()
        .env("LUMIO_ENV", "production")
        .env("LUMIO_BIND_ADDR", "127.0.0.1:0")
        .env("LUMIO_DATABASE_URL", "postgres://lumio@127.0.0.1:1/lumio")
        .env("LUMIO_WEB_ORIGIN", "https://app.example.com")
        .env("LUMIO_RESEND_API_KEY", "re_startup_test_key")
        .env("LUMIO_MAIL_FROM", "no-reply@example.com")
        .env(
            "LUMIO_PHOTO_CONTAINER_URL",
            "https://example.blob.core.windows.net/photos",
        )
        .env(
            "LUMIO_PHOTO_CONTAINER_SAS",
            "sv=2023-11-03&sr=c&sp=racwd&sig=startup_test_sig",
        )
        // Made-up plan prices and bank details: startup reads them before it builds the HTTP client.
        .env("LUMIO_PLAN_MONTHLY_PER_OUTLET", "10000")
        .env("LUMIO_PLAN_YEARLY_PER_OUTLET", "100000")
        .env("LUMIO_BANK_NAME", "Bank Uji")
        .env("LUMIO_BANK_ACCOUNT_NUMBER", "000-000-0000")
        .env("LUMIO_BANK_ACCOUNT_HOLDER", "PT Uji Lumio")
        // When SSL_CERT_FILE is set the roots come only from it, and /dev/null holds none.
        .env("SSL_CERT_FILE", "/dev/null")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(
        log.contains("No CA certificates were loaded from the system"),
        "{log}"
    );
    assert!(!log.contains("re_startup_test_key"), "{log}");
}

const ORIGIN: &str = "LUMIO_CONSOLE_ORIGIN";
const OPERATOR_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const KEY: &str = "LUMIO_CONSOLE_KEY";
// Each password holds the one, and each key the other.
const SECRETS: [&str; 2] = ["s3cret", "5ec2e7"];
const CONSOLE: [(&str, &str); 3] = [
    (ORIGIN, CONSOLE_ORIGIN),
    (
        OPERATOR_URL,
        "postgres://lumio_operator:s3cret@127.0.0.1:1/lumio",
    ),
    (
        KEY,
        "5ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2e75ec2",
    ),
];

// The API as a process of its own on a free port, which its log names.
struct Api {
    process: Child,
    output: BufReader<ChildStdout>,
    log: String,
    address: String,
    client: Client,
}

impl Api {
    fn start(console: impl IntoIterator<Item = (&'static str, &'static str)>) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_lumio-api"))
            .env_clear()
            .env("LUMIO_ENV", "development")
            .env("LUMIO_BIND_ADDR", "127.0.0.1:0")
            .env("LUMIO_DATABASE_URL", "postgres://lumio@127.0.0.1:1/lumio")
            .env("LUMIO_WEB_ORIGIN", WEB_ORIGIN)
            .env("LUMIO_PLAN_MONTHLY_PER_OUTLET", "10000")
            .env("LUMIO_PLAN_YEARLY_PER_OUTLET", "100000")
            .env("LUMIO_BANK_NAME", "Bank Uji")
            .env("LUMIO_BANK_ACCOUNT_NUMBER", "000-000-0000")
            .env("LUMIO_BANK_ACCOUNT_HOLDER", "PT Uji Lumio")
            .envs(console)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut api = Self {
            output: BufReader::new(process.stdout.take().unwrap()),
            process,
            log: String::new(),
            address: String::new(),
            client: http_client(),
        };
        while api.address.is_empty() {
            let mut line = String::new();
            api.output.read_line(&mut line).unwrap();
            assert!(!line.is_empty(), "it did not start: {}", api.log);
            let fields = &serde_json::from_str::<Value>(&line).unwrap()["fields"];
            if fields["message"] == "listening" {
                api.address = fields["addr"].as_str().unwrap().to_owned();
            }
            api.log.push_str(&line);
        }
        api
    }

    async fn get(&self, path: &str) -> StatusCode {
        self.client
            .get(format!("http://{}{path}", self.address))
            .header("host", CONSOLE_HOST)
            .send()
            .await
            .unwrap()
            .status()
    }

    // Ends the process, checks that no secret is in what it logged, and returns the lines of this
    // level about the console.
    fn end(mut self, level: &str) -> Vec<String> {
        self.process.kill().unwrap();
        self.output.read_to_string(&mut self.log).unwrap();
        for secret in SECRETS {
            assert!(!self.log.contains(secret), "{}", self.log);
        }
        self.log
            .lines()
            .filter(|line| line.contains(level) && line.contains("the console of Lumio staff"))
            .map(str::to_owned)
            .collect()
    }
}

// A test that fails leaves no process behind.
impl Drop for Api {
    fn drop(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }
}

// The shops do not need the console, so no mistake in its settings may stop them.
#[tokio::test]
async fn a_mistake_in_a_console_setting_switches_off_the_console_and_nothing_else() {
    for (wrong, value) in [
        (ORIGIN, None),
        (OPERATOR_URL, None),
        (KEY, None),
        (ORIGIN, Some("https://admin:s3cret@console.lumio.test")),
        (ORIGIN, Some(WEB_ORIGIN)),
        (
            OPERATOR_URL,
            Some("postgres://lumio_operator:s3cret@127.0.0.1:port/lumio"),
        ),
        (KEY, Some("5ec2e7")),
    ] {
        let settings = CONSOLE.into_iter().filter_map(|(name, right)| {
            let value = if name == wrong { value } else { Some(right) };
            value.map(|value| (name, value))
        });
        let api = Api::start(settings);
        assert_eq!(api.get("/health/live").await, StatusCode::OK);
        assert_eq!(api.get(GET_PLATFORM_SESSION).await, StatusCode::NOT_FOUND);
        let errors = api.end("ERROR");
        assert_eq!(errors.len(), 1, "{wrong} {value:?}: {errors:?}");
        // The line for a missing setting ends with all three names.
        let named = match value {
            None => format!("{wrong} is not set"),
            Some(_) => wrong.to_owned(),
        };
        assert!(errors[0].contains(&named), "{wrong} {value:?}: {errors:?}");
    }
}

#[tokio::test]
async fn the_console_is_on_with_its_three_settings_and_off_with_none() {
    let api = Api::start(CONSOLE);
    assert_eq!(
        api.get(GET_PLATFORM_SESSION).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(api.end("ERROR"), [""; 0]);

    let api = Api::start([]);
    assert_eq!(api.get("/health/live").await, StatusCode::OK);
    assert_eq!(api.get(GET_PLATFORM_SESSION).await, StatusCode::NOT_FOUND);
    assert_eq!(api.end("WARN").len(), 1);
}

// What production needs to start beyond what `Api::start` sets. All of it is made up.
const PRODUCTION: [(&str, &str); 5] = [
    ("LUMIO_ENV", "production"),
    ("LUMIO_RESEND_API_KEY", "re_startup_test_key"),
    ("LUMIO_MAIL_FROM", "no-reply@example.com"),
    (
        "LUMIO_PHOTO_CONTAINER_URL",
        "https://example.blob.core.windows.net/photos",
    ),
    (
        "LUMIO_PHOTO_CONTAINER_SAS",
        "sv=2023-11-03&sr=c&sp=racwd&sig=startup_test_sig",
    ),
];

#[test]
fn production_warns_once_at_startup_when_sign_up_has_no_challenge() {
    let secret = ("LUMIO_TURNSTILE_SECRET_KEY", "0x4_startup_s3cret");
    for (settings, expected) in [
        (PRODUCTION.to_vec(), 1),
        ([&PRODUCTION[..], &[secret]].concat(), 0),
        (Vec::new(), 0),
    ] {
        let api = Api::start(settings);
        let warnings = api
            .log
            .lines()
            .filter(|line| line.contains("WARN") && line.contains("sign-up has no challenge"))
            .count();
        assert_eq!(warnings, expected, "{}", api.log);
        assert!(!api.log.contains(secret.1), "{}", api.log);
    }
}
