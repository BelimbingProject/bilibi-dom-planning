//! Sequencing reads. Every query is tenant- and company-scoped; the caller
//! has already proved the company and the capability it needs.
use bilibi_database::{Error, Result};
use rust_decimal::Decimal;
use serde_json::Value;
use std::str::FromStr;
use tokio_postgres::GenericClient;

#[derive(Clone, Debug)]
pub struct MrpRunRow {
    pub id: i64,
    pub run_number: String,
    pub as_of: String,
    pub horizon_days: i32,
    pub planned_orders: i64,
}

#[derive(Clone, Debug)]
pub struct DayRow {
    pub machine_ref: String,
    pub day: String,
    pub capacity: Decimal,
    pub minutes: Decimal,
    pub changeover_minutes: Decimal,
    pub over_capacity: bool,
}

#[derive(Clone, Debug)]
pub struct ScheduleSummary {
    pub id: i64,
    pub schedule_number: String,
    pub mrp_run_id: i64,
    pub mrp_run_number: String,
    pub as_of: String,
    pub horizon_days: i32,
    pub jobs: i64,
    pub unscheduled: i64,
    pub changeover_minutes: Decimal,
    pub days: Vec<DayRow>,
    pub created_at: String,
}

#[derive(Clone, Debug)]
pub struct JobRow {
    pub id: i64,
    pub machine_ref: String,
    pub order_number: String,
    pub item_ref: String,
    pub operation_number: i32,
    pub sequence_day: Option<String>,
    pub position: Option<i32>,
    pub minutes: Decimal,
    pub changeover_minutes: Decimal,
    pub attributes: String,
    pub status: String,
    pub firm_state: String,
    pub reason: String,
    pub detail: String,
    pub version: i64,
}

#[derive(Clone, Debug)]
pub struct MachineRow {
    pub id: i64,
    pub machine_ref: String,
    pub name: String,
    pub work_centre_ref: String,
    pub minutes_per_day: Decimal,
}

#[derive(Clone, Debug)]
pub struct CalendarRow {
    pub machine_ref: String,
    pub calendar_date: String,
    pub available_minutes: Decimal,
}

#[derive(Clone, Debug)]
pub struct AttributeRow {
    pub planned_order_id: i64,
    pub order_number: String,
    pub item_ref: String,
    pub attribute_code: String,
    pub attribute_value: String,
}

#[derive(Clone, Debug)]
pub struct ChangeoverRow {
    pub attribute_code: String,
    pub from_value: String,
    pub to_value: String,
    pub minutes: Decimal,
}

#[derive(Clone, Debug)]
pub struct PlannedOrderRow {
    pub id: i64,
    pub order_number: String,
    pub item_ref: String,
}

const SCHEDULE_COLUMNS: &str = "s.id, s.schedule_number, s.mrp_run_id, r.run_number, \
    s.as_of::text, s.horizon_days, s.jobs::bigint, s.unscheduled::bigint, \
    s.changeover_minutes, s.days, to_char(s.created_at, 'YYYY-MM-DD HH24:MI')";

fn day_rows(value: &Value) -> Vec<DayRow> {
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    Some(DayRow {
                        machine_ref: row.get("machine_ref")?.as_str()?.to_owned(),
                        day: row.get("day")?.as_str()?.to_owned(),
                        capacity: Decimal::from_str(row.get("capacity")?.as_str()?).ok()?,
                        minutes: Decimal::from_str(row.get("minutes")?.as_str()?).ok()?,
                        changeover_minutes: Decimal::from_str(
                            row.get("changeover_minutes")?.as_str()?,
                        )
                        .ok()?,
                        over_capacity: row.get("over_capacity")?.as_bool()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn summary_row(row: tokio_postgres::Row) -> ScheduleSummary {
    ScheduleSummary {
        id: row.get(0),
        schedule_number: row.get(1),
        mrp_run_id: row.get(2),
        mrp_run_number: row.get(3),
        as_of: row.get(4),
        horizon_days: row.get(5),
        jobs: row.get(6),
        unscheduled: row.get(7),
        changeover_minutes: row.get(8),
        days: day_rows(&row.get(9)),
        created_at: row.get(10),
    }
}

pub async fn schedules(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    limit: i64,
    offset: i64,
) -> Result<(Vec<ScheduleSummary>, i64)> {
    let total: i64 = client
        .query_one(
            "SELECT count(*) FROM planning_sequencing_schedules \
             WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?
        .get(0);
    let rows = client
        .query(
            &format!(
                "SELECT {SCHEDULE_COLUMNS} \
                 FROM planning_sequencing_schedules s \
                 JOIN planning_mrp_runs r ON r.id=s.mrp_run_id AND r.tenant_id=s.tenant_id \
                 WHERE s.tenant_id=$1 AND s.company_id=$2 ORDER BY s.id DESC LIMIT $3 OFFSET $4"
            ),
            &[&tenant, &company, &limit, &offset],
        )
        .await?;
    Ok((rows.into_iter().map(summary_row).collect(), total))
}

pub async fn schedule(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<ScheduleSummary> {
    client
        .query_opt(
            &format!(
                "SELECT {SCHEDULE_COLUMNS} \
                 FROM planning_sequencing_schedules s \
                 JOIN planning_mrp_runs r ON r.id=s.mrp_run_id AND r.tenant_id=s.tenant_id \
                 WHERE s.tenant_id=$1 AND s.company_id=$2 AND s.id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
        .map(summary_row)
        .ok_or(Error::NotFound)
}

const JOB_COLUMNS: &str = "id, machine_ref, order_number, item_ref, operation_number, \
    sequence_day::text, position, minutes, changeover_minutes, attributes, status, \
    firm_state, reason, detail, version";

fn job_row(row: tokio_postgres::Row) -> JobRow {
    JobRow {
        id: row.get(0),
        machine_ref: row.get(1),
        order_number: row.get(2),
        item_ref: row.get(3),
        operation_number: row.get(4),
        sequence_day: row.get(5),
        position: row.get(6),
        minutes: row.get(7),
        changeover_minutes: row.get(8),
        attributes: row.get(9),
        status: row.get(10),
        firm_state: row.get(11),
        reason: row.get(12),
        detail: row.get(13),
        version: row.get(14),
    }
}

pub async fn jobs(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    schedule_id: i64,
) -> Result<Vec<JobRow>> {
    Ok(client
        .query(
            &format!(
                "SELECT {JOB_COLUMNS} FROM planning_sequencing_jobs \
                 WHERE tenant_id=$1 AND company_id=$2 AND schedule_id=$3 \
                   AND status='scheduled' \
                 ORDER BY machine_ref, sequence_day, position, id"
            ),
            &[&tenant, &company, &schedule_id],
        )
        .await?
        .into_iter()
        .map(job_row)
        .collect())
}

pub async fn unscheduled(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    schedule_id: i64,
) -> Result<Vec<JobRow>> {
    Ok(client
        .query(
            &format!(
                "SELECT {JOB_COLUMNS} FROM planning_sequencing_jobs \
                 WHERE tenant_id=$1 AND company_id=$2 AND schedule_id=$3 \
                   AND status='unscheduled' ORDER BY reason, order_number, operation_number, id"
            ),
            &[&tenant, &company, &schedule_id],
        )
        .await?
        .into_iter()
        .map(job_row)
        .collect())
}

pub async fn job(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<JobRow> {
    client
        .query_opt(
            &format!(
                "SELECT {JOB_COLUMNS} FROM planning_sequencing_jobs \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3"
            ),
            &[&tenant, &company, &id],
        )
        .await?
        .map(job_row)
        .ok_or(Error::NotFound)
}

pub async fn machines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Vec<MachineRow>> {
    Ok(client
        .query(
            "SELECT id, machine_ref, name, work_centre_ref, minutes_per_day \
             FROM planning_sequencing_machines \
             WHERE tenant_id=$1 AND company_id=$2 AND status='active' ORDER BY machine_ref",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .map(|row| MachineRow {
            id: row.get(0),
            machine_ref: row.get(1),
            name: row.get(2),
            work_centre_ref: row.get(3),
            minutes_per_day: row.get(4),
        })
        .collect())
}

pub async fn calendar(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Vec<CalendarRow>> {
    Ok(client
        .query(
            "SELECT m.machine_ref, c.calendar_date::text, c.available_minutes \
             FROM planning_sequencing_machine_calendar c \
             JOIN planning_sequencing_machines m \
               ON m.id=c.machine_id AND m.tenant_id=c.tenant_id AND m.company_id=c.company_id \
             WHERE c.tenant_id=$1 AND c.company_id=$2 ORDER BY m.machine_ref, c.calendar_date",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .map(|row| CalendarRow {
            machine_ref: row.get(0),
            calendar_date: row.get(1),
            available_minutes: row.get(2),
        })
        .collect())
}

pub async fn attributes(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Vec<AttributeRow>> {
    Ok(client
        .query(
            "SELECT a.planned_order_id, o.order_number, o.item_ref, \
                    a.attribute_code, a.attribute_value \
             FROM planning_sequencing_order_attributes a \
             JOIN planning_mrp_planned_orders o \
               ON o.id=a.planned_order_id AND o.tenant_id=a.tenant_id AND o.company_id=a.company_id \
             WHERE a.tenant_id=$1 AND a.company_id=$2 \
             ORDER BY o.order_number, a.attribute_code",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .map(|row| AttributeRow {
            planned_order_id: row.get(0),
            order_number: row.get(1),
            item_ref: row.get(2),
            attribute_code: row.get(3),
            attribute_value: row.get(4),
        })
        .collect())
}

pub async fn changeovers(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Vec<ChangeoverRow>> {
    Ok(client
        .query(
            "SELECT attribute_code, from_value, to_value, minutes \
             FROM planning_sequencing_changeovers \
             WHERE tenant_id=$1 AND company_id=$2 \
             ORDER BY attribute_code, from_value, to_value",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .map(|row| ChangeoverRow {
            attribute_code: row.get(0),
            from_value: row.get(1),
            to_value: row.get(2),
            minutes: row.get(3),
        })
        .collect())
}

/// The MRP runs a schedule can read, newest first.
pub async fn mrp_runs(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    limit: i64,
) -> Result<Vec<MrpRunRow>> {
    Ok(client
        .query(
            "SELECT id, run_number, as_of::text, horizon_days, planned_orders::bigint \
             FROM planning_mrp_runs WHERE tenant_id=$1 AND company_id=$2 \
             ORDER BY id DESC LIMIT $3",
            &[&tenant, &company, &limit],
        )
        .await?
        .into_iter()
        .map(|row| MrpRunRow {
            id: row.get(0),
            run_number: row.get(1),
            as_of: row.get(2),
            horizon_days: row.get(3),
            planned_orders: row.get(4),
        })
        .collect())
}

/// Planned batch orders in the selected run, defaulting to the latest.
pub async fn planned_orders(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    run_id: Option<i64>,
    limit: i64,
) -> Result<Vec<PlannedOrderRow>> {
    Ok(client
        .query(
            "SELECT id, order_number, item_ref FROM planning_mrp_planned_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND status='planned' \
               AND order_kind='batch' \
               AND run_id=coalesce($4, (SELECT max(id) FROM planning_mrp_runs \
                           WHERE tenant_id=$1 AND company_id=$2)) \
             ORDER BY id LIMIT $3",
            &[&tenant, &company, &limit, &run_id],
        )
        .await?
        .into_iter()
        .map(|row| PlannedOrderRow {
            id: row.get(0),
            order_number: row.get(1),
            item_ref: row.get(2),
        })
        .collect())
}

/// One MRP run of this company, for the schedule input.
pub async fn run(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<MrpRunRow> {
    client
        .query_opt(
            "SELECT id, run_number, as_of::text, horizon_days, planned_orders::bigint \
             FROM planning_mrp_runs WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company, &id],
        )
        .await?
        .map(|row| MrpRunRow {
            id: row.get(0),
            run_number: row.get(1),
            as_of: row.get(2),
            horizon_days: row.get(3),
            planned_orders: row.get(4),
        })
        .ok_or(Error::NotFound)
}
