use std::process::Command;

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
