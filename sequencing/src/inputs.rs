//! Loading one schedule's snapshot from Planning's own tables.
//!
//! The engine takes a [`Snapshot`], never SQL: this is the one place that
//! turns Planning's machines, calendar, planned orders, routing projection,
//! sequence attributes, changeover matrix and firmed reservations into it.
//! Factory publishes no machine or routing event yet, so machines and
//! attributes are Planning-owned rows here and the routing projection may be
//! empty; an operation with no machine or no routing minutes is reported by
//! the engine, never given a silent zero.
use crate::engine::{Attributes, Changeovers, Job, Machine, Reservation, Snapshot};
use bilibi_database::{Error, Result};
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

/// What a person asked one schedule to do. It is stored with the schedule.
#[derive(Clone, Debug)]
pub struct ScheduleInput {
    pub company_id: i64,
    pub mrp_run_id: i64,
    pub as_of: Date,
    pub horizon_days: i32,
}

impl ScheduleInput {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "company_id": self.company_id,
            "mrp_run_id": self.mrp_run_id,
            "as_of": self.as_of.to_string(),
            "horizon_days": self.horizon_days,
        })
    }
}

/// The snapshot plus what the page and the stored input need to name it.
pub struct Loaded {
    pub snapshot: Snapshot,
    pub run_number: String,
}

/// Reads everything the engine needs for one company inside the caller's
/// transaction.
pub async fn load(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    input: &ScheduleInput,
) -> Result<Loaded> {
    let company = input.company_id;
    let run = crate::reads::run(client, tenant, company, input.mrp_run_id).await?;

    let mut machines: BTreeMap<String, Machine> = BTreeMap::new();
    for row in client
        .query(
            "SELECT id, machine_ref, work_centre_ref, minutes_per_day \
             FROM planning_sequencing_machines \
             WHERE tenant_id=$1 AND company_id=$2 AND status='active' \
             ORDER BY machine_ref",
            &[&tenant, &company],
        )
        .await?
    {
        let machine_ref: String = row.get(1);
        machines.insert(
            machine_ref.clone(),
            Machine {
                id: row.get(0),
                machine_ref,
                work_centre_ref: row.get(2),
                minutes_per_day: row.get(3),
                calendar: BTreeMap::new(),
            },
        );
    }
    let last_day = crate::engine::add_days(input.as_of, input.horizon_days.clamp(1, 365) - 1);
    for row in client
        .query(
            "SELECT m.machine_ref, c.calendar_date::text, c.available_minutes \
             FROM planning_sequencing_machine_calendar c \
             JOIN planning_sequencing_machines m \
               ON m.id=c.machine_id AND m.tenant_id=c.tenant_id AND m.company_id=c.company_id \
             WHERE c.tenant_id=$1 AND c.company_id=$2 AND c.calendar_date BETWEEN $3::text::date AND $4::text::date",
            &[&tenant, &company, &input.as_of.to_string(), &last_day.to_string()],
        )
        .await?
    {
        let machine_ref: String = row.get(0);
        if let Some(machine) = machines.get_mut(&machine_ref) {
            machine
                .calendar
                .insert(date(&row.get::<_, String>(1))?, row.get(2));
        }
    }
    // A work centre may be covered by several machines; the engine picks one.

    let mut attributes: BTreeMap<i64, Attributes> = BTreeMap::new();
    for row in client
        .query(
            "SELECT planned_order_id, attribute_code, attribute_value \
             FROM planning_sequencing_order_attributes \
             WHERE tenant_id=$1 AND company_id=$2 ORDER BY planned_order_id, attribute_code",
            &[&tenant, &company],
        )
        .await?
    {
        attributes
            .entry(row.get(0))
            .or_default()
            .insert(row.get(1), row.get(2));
    }

    let mut changeovers = Changeovers::new();
    for row in client
        .query(
            "SELECT attribute_code, from_value, to_value, minutes \
             FROM planning_sequencing_changeovers \
             WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?
    {
        changeovers.insert((row.get(0), row.get(1), row.get(2)), row.get(3));
    }

    let mut reserved = Vec::new();
    for row in client
        .query(
            "SELECT DISTINCT ON (j.planned_order_id, j.operation_number) \
                    j.planned_order_id, j.operation_number, m.machine_ref, j.sequence_day::text, j.minutes \
             FROM planning_sequencing_jobs j \
             JOIN planning_sequencing_machines m \
               ON m.id=j.machine_id AND m.tenant_id=j.tenant_id AND m.company_id=j.company_id \
             JOIN planning_mrp_planned_orders o \
               ON o.id=j.planned_order_id AND o.tenant_id=j.tenant_id AND o.company_id=j.company_id \
             WHERE j.tenant_id=$1 AND j.company_id=$2 AND j.firm_state='firmed' \
               AND j.status='scheduled' AND o.status IN ('planned','firmed') \
               AND ((o.run_id=$3 AND o.status='planned') \
                    OR j.sequence_day BETWEEN $4::text::date AND $5::text::date) \
             ORDER BY j.planned_order_id, j.operation_number, j.schedule_id DESC",
            &[&tenant, &company, &input.mrp_run_id, &input.as_of.to_string(), &last_day.to_string()],
        )
        .await?
    {
        reserved.push(Reservation {
            planned_order_id: row.get(0),
            operation_number: row.get(1),
            machine_ref: row.get(2),
            day: date(&row.get::<_, String>(3))?,
            minutes: row.get(4),
            attributes: attributes.get(&row.get::<_, i64>(0)).cloned().unwrap_or_default(),
        });
    }

    let mut jobs = Vec::new();
    for row in client
        .query(
            "SELECT o.id, o.order_number, o.item_ref, o.need_date::text, \
                    r.operation_number, r.setup_minutes, r.run_minutes, r.work_centre_ref \
             FROM planning_mrp_planned_orders o \
             LEFT JOIN planning_projections_routing r \
               ON r.tenant_id=o.tenant_id AND r.company_id=o.company_id \
              AND r.item_ref=o.item_ref \
             WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.run_id=$3 \
               AND o.status='planned' AND o.order_kind='batch' \
             ORDER BY o.id, r.operation_number",
            &[&tenant, &company, &input.mrp_run_id],
        )
        .await?
    {
        let planned_order_id: i64 = row.get(0);
        let operation: Option<i32> = row.get(4);
        let job_attributes = attributes
            .get(&planned_order_id)
            .cloned()
            .unwrap_or_default();
        let Some(operation_number) = operation else {
            jobs.push(Job {
                planned_order_id,
                operation_number: 1,
                order_number: row.get(1),
                item_ref: row.get(2),
                machine_ref: String::new(),
                work_centre_ref: String::new(),
                minutes: Decimal::ZERO,
                need_date: date(&row.get::<_, String>(3))?,
                attributes: job_attributes,
                reason: "no_routing",
            });
            continue;
        };
        let setup: Decimal = row.get(5);
        let run: Decimal = row.get(6);
        let work_centre: String = row.get(7);
        jobs.push(Job {
            planned_order_id,
            operation_number,
            order_number: row.get(1),
            item_ref: row.get(2),
            machine_ref: String::new(),
            work_centre_ref: work_centre,
            minutes: setup + run,
            need_date: date(&row.get::<_, String>(3))?,
            attributes: job_attributes.clone(),
            reason: "",
        });
    }

    Ok(Loaded {
        snapshot: Snapshot {
            as_of: input.as_of,
            horizon_days: input.horizon_days,
            machines,
            jobs,
            reserved,
            changeovers,
        },
        run_number: run.run_number,
    })
}

/// Parses a stored `date` text (PostgreSQL's `YYYY-MM-DD`).
pub fn date(text: &str) -> Result<Date> {
    text.parse().map_err(|_| Error::Invalid)
}
