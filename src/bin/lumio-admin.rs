// The commands of Lumio staff, run on the server with the URL of the `lumio_operator` role.

use std::{error::Error, ffi::OsString, process::ExitCode};

use lumio_api::{
    ConfigError, OwnerLink, console_origin, create_owner_link, database_url,
    db::{
        DatabaseUrl,
        operator::{MarkInvoicePaid, mark_invoice_paid},
    },
};

const OPERATOR_DATABASE_URL: &str = "LUMIO_OPERATOR_DATABASE_URL";
const USAGE: &str = "\
usage: lumio-admin mark-invoice-paid --invoice <number> --paid-on <YYYY-MM-DD> --staff <name> [--reference <text>]
       lumio-admin owner-link --email <email> --name <name> --staff <name>";

enum Command {
    MarkInvoicePaid {
        invoice: String,
        paid_on: String,
        staff: String,
        reference: Option<String>,
    },
    OwnerLink {
        email: String,
        name: String,
        staff: String,
    },
}

// The command, then `--flag value` pairs, and anything else is a usage error. Parsed by hand
// because two commands with a few flags do not need a crate.
fn parse(mut arguments: impl Iterator<Item = OsString>) -> Option<Command> {
    match arguments.next()?.to_str()? {
        "mark-invoice-paid" => {
            let names = ["--invoice", "--paid-on", "--staff", "--reference"];
            let [invoice, paid_on, staff, reference] = flag_values(names, arguments)?;
            Some(Command::MarkInvoicePaid {
                invoice: invoice?,
                paid_on: paid_on?,
                staff: staff?,
                reference,
            })
        }
        "owner-link" => {
            let names = ["--email", "--name", "--staff"];
            let [email, name, staff] = flag_values(names, arguments)?;
            Some(Command::OwnerLink {
                email: email?,
                name: name?,
                staff: staff?,
            })
        }
        _ => None,
    }
}

// The value of each flag, in the order of `names`. None when a flag is unknown, comes twice or has
// no value.
fn flag_values<const N: usize>(
    names: [&str; N],
    mut arguments: impl Iterator<Item = OsString>,
) -> Option<[Option<String>; N]> {
    let mut values = [const { None }; N];
    while let Some(flag) = arguments.next() {
        let value = arguments.next()?.into_string().ok()?;
        let index = names.iter().position(|name| flag == *name)?;
        if values[index].replace(value).is_some() {
            return None;
        }
    }
    Some(values)
}

fn operator_database_url() -> Result<DatabaseUrl, ConfigError> {
    database_url(OPERATOR_DATABASE_URL, |name| std::env::var_os(name))
}

async fn run(command: Command) -> Result<(), Box<dyn Error>> {
    match command {
        Command::MarkInvoicePaid {
            invoice,
            paid_on,
            staff,
            reference,
        } => {
            let request = MarkInvoicePaid::new(&invoice, &paid_on, &staff, reference.as_deref())?;
            let marked = mark_invoice_paid(&operator_database_url()?, &request).await?;
            println!(
                "{invoice} paid: tenant {}, period {} to {}",
                marked.tenant_id, marked.period_start, marked.period_end
            );
        }
        Command::OwnerLink { email, name, staff } => {
            let request = OwnerLink::new(&email, &name, &staff)?;
            let origin = console_origin(|name| std::env::var_os(name))?;
            let link = create_owner_link(&operator_database_url()?, &origin, &request).await?;
            // The link is alone on standard output, so it can be read without the note.
            println!("{}", link.url);
            eprintln!("the link works once, until {}", link.expires_at);
        }
    }
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Some(command) = parse(std::env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::FAILURE;
    };
    match run(command).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
