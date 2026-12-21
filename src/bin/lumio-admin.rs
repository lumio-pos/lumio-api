// The commands of Lumio staff, run on the server with the URL of the `lumio_operator` role.

use std::{ffi::OsString, process::ExitCode};

use lumio_api::{
    database_url,
    db::operator::{MarkInvoicePaid, mark_invoice_paid},
};

const OPERATOR_DATABASE_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const USAGE: &str = "usage: lumio-admin mark-invoice-paid --invoice <number> --paid-on <YYYY-MM-DD> --staff <name> [--reference <text>]";

struct Arguments {
    invoice: String,
    paid_on: String,
    staff: String,
    reference: Option<String>,
}

// The command, then `--flag value` pairs. Anything else is a usage error: an unknown, repeated or
// valueless flag, `--flag=value`, a missing required flag and an argument that is not UTF-8. Parsed
// by hand because one command with four flags does not need a crate.
fn parse(mut arguments: impl Iterator<Item = OsString>) -> Option<Arguments> {
    if arguments.next()?.to_str()? != "mark-invoice-paid" {
        return None;
    }
    let (mut invoice, mut paid_on, mut staff, mut reference) = (None, None, None, None);
    while let Some(flag) = arguments.next() {
        let value = arguments.next()?.into_string().ok()?;
        let slot = match flag.to_str()? {
            "--invoice" => &mut invoice,
            "--paid-on" => &mut paid_on,
            "--staff" => &mut staff,
            "--reference" => &mut reference,
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some(Arguments {
        invoice: invoice?,
        paid_on: paid_on?,
        staff: staff?,
        reference,
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some(arguments) = parse(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    let request = match MarkInvoicePaid::new(
        &arguments.invoice,
        &arguments.paid_on,
        &arguments.staff,
        arguments.reference.as_deref(),
    ) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let url = match database_url(OPERATOR_DATABASE_URL, |name| std::env::var_os(name)) {
        Ok(url) => url,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    match mark_invoice_paid(&url, &request).await {
        Ok(marked) => {
            println!(
                "{} paid: tenant {}, period {} to {}",
                arguments.invoice, marked.tenant_id, marked.period_start, marked.period_end
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
