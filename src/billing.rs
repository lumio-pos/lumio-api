// What a tenant pays for its subscription (`docs/contract/billing.md`): the plan prices and the bank
// account of Lumio, which come from the environment, and the invoice that the background job
// issues and amends (`invoice.rs`).

mod invoice;
mod pro_rata;

use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub(crate) use invoice::{lock_subscription, sync_invoice};

// The most a price can be, so that the price of an outlet times any number of outlets fits in a
// 64-bit amount.
const PRICE_MAX: i64 = 1_000_000_000;
const BANK_TEXT_MAX: usize = 100;
const ACCOUNT_NUMBER_MAX: usize = 40;

/// How often the tenant is billed.
///
/// - `monthly`: one invoice for each month.
/// - `yearly`: one invoice for each year.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(examples("monthly"))]
pub(crate) enum BillingInterval {
    Monthly,
    Yearly,
}

impl BillingInterval {
    // The value is also the text of the `billing_interval` columns.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Monthly => "monthly",
            Self::Yearly => "yearly",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::Monthly, Self::Yearly]
            .into_iter()
            .find(|interval| interval.name() == name)
    }
}

/// What one outlet costs for a month and for a year, in whole rupiah.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlanPrices {
    pub(crate) monthly_per_outlet: i64,
    pub(crate) yearly_per_outlet: i64,
}

/// The price that is out of range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanPriceField {
    Monthly,
    Yearly,
}

impl PlanPrices {
    /// Fails with the price that is not from 1 to 1,000,000,000.
    pub fn new(monthly_per_outlet: i64, yearly_per_outlet: i64) -> Result<Self, PlanPriceField> {
        let in_range = |price: i64| (1..=PRICE_MAX).contains(&price);
        if !in_range(monthly_per_outlet) {
            return Err(PlanPriceField::Monthly);
        }
        if !in_range(yearly_per_outlet) {
            return Err(PlanPriceField::Yearly);
        }
        Ok(Self {
            monthly_per_outlet,
            yearly_per_outlet,
        })
    }

    pub(crate) fn per_outlet(self, interval: BillingInterval) -> i64 {
        match interval {
            BillingInterval::Monthly => self.monthly_per_outlet,
            BillingInterval::Yearly => self.yearly_per_outlet,
        }
    }
}

/// The one bank account that every tenant transfers its subscription to.
#[derive(Clone)]
pub struct BankAccount {
    pub(crate) bank_name: String,
    pub(crate) account_number: String,
    pub(crate) account_holder: String,
}

// The number is left out, so no log line that prints the configuration holds it.
impl fmt::Debug for BankAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BankAccount")
            .field("bank_name", &self.bank_name)
            .field("account_holder", &self.account_holder)
            .finish_non_exhaustive()
    }
}

/// The bank detail that is not valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BankDetail {
    Name,
    AccountNumber,
    AccountHolder,
}

impl BankAccount {
    /// Fails with the first detail that is not valid: a bank name and a holder are 1 to 100
    /// printable characters, and an account number is up to 40 digits, spaces and dashes with at
    /// least one digit.
    pub fn new(
        bank_name: &str,
        account_number: &str,
        account_holder: &str,
    ) -> Result<Self, BankDetail> {
        Ok(Self {
            bank_name: parse_bank_text(bank_name).ok_or(BankDetail::Name)?,
            account_number: parse_account_number(account_number)
                .ok_or(BankDetail::AccountNumber)?,
            account_holder: parse_bank_text(account_holder).ok_or(BankDetail::AccountHolder)?,
        })
    }
}

/// The prices and the bank account, which have no default: the API refuses to start without them.
#[derive(Clone, Debug)]
pub struct BillingConfig {
    pub prices: PlanPrices,
    pub bank: BankAccount,
}

// Whole rupiah in digits only, so no sign, no decimal point and no exponent. The range is the
// business of `PlanPrices::new`.
pub(crate) fn parse_rupiah(text: &str) -> Option<i64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

// The name of a bank or of the holder: printable, no blank at either end.
pub(crate) fn parse_bank_text(text: &str) -> Option<String> {
    let text = text.trim();
    let length = text.chars().count();
    ((1..=BANK_TEXT_MAX).contains(&length) && !text.chars().any(char::is_control))
        .then(|| text.to_owned())
}

// Digits, with spaces and dashes the way a bank prints them.
pub(crate) fn parse_account_number(text: &str) -> Option<String> {
    let text = text.trim();
    let valid = text.len() <= ACCOUNT_NUMBER_MAX
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b' ' || byte == b'-')
        && text.bytes().any(|byte| byte.is_ascii_digit());
    valid.then(|| text.to_owned())
}
