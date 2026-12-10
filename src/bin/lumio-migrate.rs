use std::process::ExitCode;

use lumio_api::{database_url, db};

const OWNER_DATABASE_URL: &str = "LUMIO_OWNER_DATABASE_URL";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let url = match database_url(OWNER_DATABASE_URL, |name| std::env::var_os(name)) {
        Ok(url) => url,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match db::migrate(&url).await {
        Ok(()) => {
            println!("migrations applied");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("migration failed: {error}");
            ExitCode::FAILURE
        }
    }
}
