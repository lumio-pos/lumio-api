// A shop that Lumio staff extend and suspend, seen from the shop and from the console.

use axum::http::Method;
use lumio_api::sync_invoices;
use serde_json::{Value, json};

use super::{
    Reply, SignedIn, billing,
    device::Till,
    fixture::{Fixture, ok},
    platform::{Platform, Staff},
    send,
    sync::{Ctx, till_shop},
};

pub const TENANTS: &str = "/platform/tenants";
pub const SUBSCRIPTION: &str = "/subscription";
pub const REASON: &str = "Transfer was reversed";
pub const UNKNOWN: &str = "0196a3f0-7b3c-7d2e-9c1a-5e4f6a7b8c9e";

// A shop with an outlet and a till, and an Owner of the console, all on one app.
pub struct Shop {
    pub f: Fixture,
    pub owner: SignedIn,
    pub till: Till,
    pub ctx: Ctx,
    pub tenant: String,
    pub console: Staff,
}

impl Shop {
    pub async fn open() -> Self {
        let (mut f, owner, till, ctx) = till_shop(&["Pusat"]).await;
        let tenant = f.tenant().await;
        let mut p = Platform::on(f.db).await;
        let console = p.owner().await;
        let f = Fixture {
            db: p.db,
            app: p.app,
            inbox: f.inbox,
            superuser: p.superuser,
        };
        Self {
            f,
            owner,
            till,
            ctx,
            tenant,
            console,
        }
    }

    pub async fn suspend(&self) -> Reply {
        let path = format!("{TENANTS}/{}/suspend", self.tenant);
        let body = json!({"reason": REASON});
        send(&self.f.app, self.console.send(Method::POST, &path, body)).await
    }

    pub async fn unsuspend(&self, suspended_at: &Value) -> Reply {
        let path = format!("{TENANTS}/{}/unsuspend", self.tenant);
        let body = json!({"suspendedAt": suspended_at, "reason": "Paid in full"});
        send(&self.f.app, self.console.send(Method::POST, &path, body)).await
    }

    pub async fn on_console(&self, path: &str) -> Value {
        ok(&send(&self.f.app, self.console.get(path)).await).clone()
    }

    pub async fn detail(&self) -> Value {
        self.on_console(&format!("{TENANTS}/{}", self.tenant)).await
    }

    pub async fn as_shop(&self, path: &str) -> Value {
        ok(&self.f.get(path, &self.owner).await).clone()
    }

    pub async fn set_dates(&mut self, dates: &str) {
        self.f
            .run(&format!("update subscription set {dates}"))
            .await;
    }

    // The date in WIB as YYYY-MM-DD.
    pub async fn today(&mut self) -> String {
        self.f
            .scalar("select to_char((now() at time zone 'Asia/Jakarta')::date, 'YYYY-MM-DD')")
            .await
    }

    // Marks an invoice of the shop paid on the console.
    pub async fn pay(&self, invoice: &Value, paid_on: &str) -> Reply {
        let id = invoice["id"].as_str().unwrap();
        let path = format!("/platform/invoices/{id}/mark-paid");
        let body = json!({"total": invoice["total"], "paidOn": paid_on});
        send(&self.f.app, self.console.send(Method::POST, &path, body)).await
    }

    // Runs the invoice job for now, and tells how many invoices it issued or amended.
    pub async fn issue(&mut self) -> u64 {
        let now = self.f.scalar("select now()").await;
        sync_invoices(&self.f.db.database(), billing().prices, now)
            .await
            .unwrap()
            .try_into()
            .unwrap()
    }

    // The state filters of the list that hold the shop.
    pub async fn filters(&self) -> Vec<&'static str> {
        let mut found = Vec::new();
        for state in ["trial", "active", "grace", "read_only", "suspended"] {
            let list = self.on_console(&format!("{TENANTS}?state={state}")).await;
            if !list.as_array().unwrap().is_empty() {
                found.push(state);
            }
        }
        found
    }
}
