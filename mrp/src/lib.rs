//! Planning MRP (`planning/mrp`): the multi-level BOM explosion that turns
//! Planning's projections into planned batch, purchase and transfer orders,
//! records each run, and lets a person firm or cancel a planned order.
//!
//! It reads only Planning's own projections (never another Domain), takes the
//! BOM through the Planning BOM input, and asks another Domain only when it
//! firms an order, through an optional port or Planning's own event. The facade
//! here is the one surface the page and agents share; `README.md` is the
//! contract.
mod contributions;
mod engine;
mod inputs;
mod operations;
mod reads;
mod web;
mod writes;

pub use engine::{
    BomLine, ItemQuantity, Message, OrderSource, Plan, PlanLine, PlannedOrder, Policy, Snapshot,
};
pub use inputs::RunInput;
pub use reads::{LineRow, MessageRow, OrderRow, PolicyRow, RunSummary};
pub use writes::PolicyInput;

/// Explodes one snapshot without a database. The page and the run operation
/// use it through the same code; the walkthrough uses it to prove the engine
/// in isolation.
pub fn explode(snapshot: &Snapshot) -> Plan {
    engine::plan(snapshot)
}

use bilibi_database::{Db, Error, MutationTransaction, Result};
use bilibi_events::Events;
use bilibi_ports::Ports;
use bilibi_tenancy::{ProofClient, Scope};
use rust_decimal::Decimal;
use std::sync::Arc;

pub const MODULE: &str = "planning/mrp";
/// The MRP facade.
pub const SERVICE: &str = "planning/mrp.mrp";
/// The MRP pages.
pub const PAGES: &str = "planning/mrp.pages";
pub const VIEW: &str = "planning.mrp.view";
pub const RUN: &str = "planning.mrp.run";
pub const FIRM: &str = "planning.mrp.firm";
pub const CANCEL: &str = "planning.mrp.cancel";
/// The event a firming records when no owning Domain port is mounted.
pub const FIRMED_EVENT: &str = "planning/mrp.planned_order_firmed";
pub const DEFAULT_LIMIT: i64 = 50;
pub const MAX_LIMIT: i64 = 500;

/// The MRP facade. It holds only the shared services a firming needs; every
/// read and write takes the caller's unit or transaction.
#[derive(Clone)]
pub struct Mrp {
    pub(crate) ports: Arc<Ports>,
    pub(crate) events: Arc<Events>,
}

impl Mrp {
    pub fn new(ports: Arc<Ports>, events: Arc<Events>) -> Self {
        Self { ports, events }
    }

    pub async fn runs(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<RunSummary>, i64)> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::runs(
            &**client,
            scope.tenant(),
            company,
            limit.clamp(1, MAX_LIMIT),
            offset.max(0),
        )
        .await
    }

    pub async fn run(&self, db: &Db, scope: &Scope, company: i64, id: i64) -> Result<RunSummary> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::run(&**client, scope.tenant(), company, id).await
    }

    pub async fn orders(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<OrderRow>, i64)> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::orders(
            &**client,
            scope.tenant(),
            company,
            run_id,
            limit.clamp(1, MAX_LIMIT),
            offset.max(0),
        )
        .await
    }

    pub async fn lines(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
    ) -> Result<Vec<LineRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::lines(&**client, scope.tenant(), company, run_id).await
    }

    pub async fn messages(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        run_id: i64,
    ) -> Result<Vec<MessageRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::messages(&**client, scope.tenant(), company, run_id).await
    }

    pub async fn policies(&self, db: &Db, scope: &Scope, company: i64) -> Result<Vec<PolicyRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::policies(&**client, scope.tenant(), company).await
    }

    /// Plans and records one run on the caller's write transaction.
    pub async fn run_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &RunInput,
    ) -> Result<serde_json::Value> {
        let snapshot = inputs::load(tx.sql(), scope.tenant(), input).await?;
        let plan = engine::plan(&snapshot);
        writes::save_run(tx, scope, input, &plan).await
    }

    pub async fn set_policy_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        policy: &PolicyInput,
    ) -> Result<serde_json::Value> {
        writes::set_policy(tx, scope, policy).await
    }

    pub async fn remove_policy_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        item_ref: &str,
    ) -> Result<serde_json::Value> {
        writes::remove_policy(tx, scope, company, item_ref).await
    }

    /// Firms one planned order: the owning Domain answers its port when
    /// mounted, otherwise Planning records [`FIRMED_EVENT`].
    pub async fn firm_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        version: i64,
    ) -> Result<serde_json::Value> {
        writes::firm(tx, scope, &self.ports, &self.events, company, id, version).await
    }

    pub async fn cancel_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        version: i64,
    ) -> Result<serde_json::Value> {
        writes::cancel(tx, scope, company, id, version).await
    }
}

/// The company and capability check every MRP read does before it reads.
pub(crate) async fn authorize(
    client: &dyn ProofClient,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<()> {
    if company < 1 {
        return Err(Error::NotFound);
    }
    bilibi_company::authorize_work_target(client, scope, company, capability).await?;
    Ok(())
}

/// A quantity as the exact decimal text every surface shows.
pub(crate) fn quantity(value: Decimal) -> String {
    value.normalize().to_string()
}
