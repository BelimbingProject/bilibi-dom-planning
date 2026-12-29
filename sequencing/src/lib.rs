//! Planning sequencing (`planning/sequencing`): finite capacity reservation
//! and attribute-based machine sequencing.
//!
//! It reads only Planning's own data: machines with their calendar capacity,
//! sequence attributes on planned orders, a changeover matrix and the routing
//! projection. It turns an MRP run's planned orders into a recorded schedule -
//! per machine and day, within capacity, or unscheduled with a reason - and
//! lets a person firm a job's capacity reservation or release it. The facade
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
    add_days, attribute_text, changeover, Attributes, Changeovers, DayPlan, Job, Machine,
    Placement, Reservation, Sequence, Snapshot, Unscheduled,
};
pub use inputs::ScheduleInput;
pub use reads::{
    AttributeRow, CalendarRow, ChangeoverRow, DayRow, JobRow, MachineRow, MrpRunRow,
    PlannedOrderRow, ScheduleSummary,
};
pub use writes::{AttributeInput, CalendarInput, ChangeoverInput, MachineInput};

/// Sequences one snapshot without a database. The page and the schedule
/// operation use it through the same code; the walkthrough uses it to prove
/// the engine in isolation.
pub fn sequence(snapshot: &Snapshot) -> Sequence {
    engine::sequence(snapshot)
}

use bilibi_database::{Db, Error, MutationTransaction, Result};
use bilibi_tenancy::{ProofClient, Scope};
use rust_decimal::Decimal;

pub const MODULE: &str = "planning/sequencing";
/// The sequencing facade.
pub const SERVICE: &str = "planning/sequencing.sequencing";
/// The sequencing pages.
pub const PAGES: &str = "planning/sequencing.pages";
pub const VIEW: &str = "planning.sequencing.view";
pub const RUN: &str = "planning.sequencing.run";
pub const FIRM: &str = "planning.sequencing.firm";
pub const DEFAULT_LIMIT: i64 = 50;
pub const MAX_LIMIT: i64 = 500;

/// The sequencing facade. It holds nothing: every read and write takes the
/// caller's unit or transaction.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sequencing;

impl Sequencing {
    pub fn new() -> Self {
        Self
    }

    pub async fn schedules(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<ScheduleSummary>, i64)> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::schedules(
            &**client,
            scope.tenant(),
            company,
            limit.clamp(1, MAX_LIMIT),
            offset.max(0),
        )
        .await
    }

    pub async fn schedule(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<ScheduleSummary> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::schedule(&**client, scope.tenant(), company, id).await
    }

    pub async fn jobs(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        schedule_id: i64,
    ) -> Result<Vec<JobRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::jobs(&**client, scope.tenant(), company, schedule_id).await
    }

    pub async fn unscheduled(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        schedule_id: i64,
    ) -> Result<Vec<JobRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::unscheduled(&**client, scope.tenant(), company, schedule_id).await
    }

    pub async fn machines(&self, db: &Db, scope: &Scope, company: i64) -> Result<Vec<MachineRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::machines(&**client, scope.tenant(), company).await
    }

    pub async fn changeovers(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<ChangeoverRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::changeovers(&**client, scope.tenant(), company).await
    }

    pub async fn attributes(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Vec<AttributeRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::attributes(&**client, scope.tenant(), company).await
    }

    pub async fn planned_orders(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        limit: i64,
    ) -> Result<Vec<PlannedOrderRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::planned_orders(
            &**client,
            scope.tenant(),
            company,
            None,
            limit.clamp(1, MAX_LIMIT),
        )
        .await
    }

    pub async fn mrp_runs(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        limit: i64,
    ) -> Result<Vec<MrpRunRow>> {
        let client = db.get().await?;
        authorize(&**client, scope, company, VIEW).await?;
        reads::mrp_runs(
            &**client,
            scope.tenant(),
            company,
            limit.clamp(1, MAX_LIMIT),
        )
        .await
    }

    /// Sequences an MRP run into a recorded schedule on the caller's write
    /// transaction.
    pub async fn schedule_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        input: &ScheduleInput,
    ) -> Result<serde_json::Value> {
        writes::save_schedule(tx, scope, input).await
    }

    pub async fn set_machine_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        machine: &MachineInput,
    ) -> Result<serde_json::Value> {
        writes::save_machine(tx, scope, machine).await
    }

    pub async fn set_calendar_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        day: &CalendarInput,
    ) -> Result<serde_json::Value> {
        writes::save_calendar(tx, scope, day).await
    }

    pub async fn set_attribute_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        attribute: &AttributeInput,
    ) -> Result<serde_json::Value> {
        writes::save_attribute(tx, scope, attribute).await
    }

    pub async fn set_changeover_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        changeover: &ChangeoverInput,
    ) -> Result<serde_json::Value> {
        writes::save_changeover(tx, scope, changeover).await
    }

    pub async fn remove_changeover_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        code: &str,
        from: &str,
        to: &str,
    ) -> Result<serde_json::Value> {
        writes::remove_changeover(tx, scope, company, code, from, to).await
    }

    /// Firms one job's capacity reservation.
    pub async fn firm_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        version: i64,
    ) -> Result<serde_json::Value> {
        writes::firm(tx, scope, company, id, version).await
    }

    /// Releases one job's capacity reservation.
    pub async fn unfirm_in(
        &self,
        tx: &mut MutationTransaction<'_>,
        scope: &Scope,
        company: i64,
        id: i64,
        version: i64,
    ) -> Result<serde_json::Value> {
        writes::unfirm(tx, scope, company, id, version).await
    }
}

/// The company and capability check every sequencing read does before it
/// reads.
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
