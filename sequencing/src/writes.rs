//! Sequencing writes, all inside the caller's `MutationBoundary` transaction.
//!
//! Every write first re-proves the company and the capability on that
//! transaction (never on an earlier read), keeps its tenant predicate, and
//! returns every affected record as a `Change`. A schedule run loads its
//! snapshot, sequences it and stores the schedule and its jobs in the same
//! transaction; firming locks the job row and rechecks it before it reserves
//! capacity.
use crate::engine::{attribute_text, Sequence};
use crate::inputs::{self, ScheduleInput};
use crate::{FIRM, RUN};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use jiff::civil::Date;
use rust_decimal::Decimal;
use serde_json::{json, Value};

fn writable(error: bilibi_company::WriteError) -> Error {
    match error {
        bilibi_company::WriteError::Access(error) => error,
        bilibi_company::WriteError::Archived => Error::Forbidden,
        _ => Error::NotFound,
    }
}

/// The owner's recheck on its own mutation transaction: the capability now,
/// a live company, and a desk that may write where a person is acting.
pub(crate) async fn prove(
    tx: &MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> Result<()> {
    bilibi_company::authorize_work_target(tx.sql(), scope, company, capability).await?;
    bilibi_company::require_writable_in(tx.sql(), scope.tenant(), company, false)
        .await
        .map_err(writable)?;
    Ok(())
}

fn bounded(text: &str, max: usize) -> Result<()> {
    if text.is_empty() || text.chars().count() > max {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn minutes(value: Decimal) -> Result<()> {
    if !(Decimal::ZERO..=Decimal::from(10080)).contains(&value) {
        return Err(Error::Invalid);
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct MachineInput {
    pub company_id: i64,
    pub machine_ref: String,
    pub name: String,
    pub work_centre_ref: String,
    pub minutes_per_day: Decimal,
}

#[derive(Clone, Debug)]
pub struct CalendarInput {
    pub company_id: i64,
    pub machine_ref: String,
    pub calendar_date: Date,
    pub available_minutes: Decimal,
}

#[derive(Clone, Debug)]
pub struct AttributeInput {
    pub company_id: i64,
    pub planned_order_id: i64,
    pub attribute_code: String,
    pub attribute_value: String,
}

#[derive(Clone, Debug)]
pub struct ChangeoverInput {
    pub company_id: i64,
    pub attribute_code: String,
    pub from_value: String,
    pub to_value: String,
    pub minutes: Decimal,
}

pub async fn save_machine(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &MachineInput,
) -> Result<Value> {
    prove(tx, scope, input.company_id, RUN).await?;
    bounded(&input.machine_ref, 40)?;
    if input.name.chars().count() > 120 || input.work_centre_ref.chars().count() > 100 {
        return Err(Error::Invalid);
    }
    minutes(input.minutes_per_day)?;
    let tenant = scope.tenant();
    let company = input.company_id;
    let machine_ref = input.machine_ref.clone();
    let name = input.name.clone();
    let work_centre = input.work_centre_ref.clone();
    let per_day = input.minutes_per_day;
    tx.mutate(|sql| {
        Box::pin(async move {
            let old = sql
                .query_opt(
                    "SELECT id, name, work_centre_ref, minutes_per_day \
                     FROM planning_sequencing_machines \
                     WHERE tenant_id=$1 AND company_id=$2 AND machine_ref=$3",
                    &[&tenant, &company, &machine_ref],
                )
                .await?;
            let row = sql
                .query_one(
                    "INSERT INTO planning_sequencing_machines \
                     (tenant_id, company_id, machine_ref, name, work_centre_ref, minutes_per_day) \
                     VALUES ($1,$2,$3,$4,$5,$6) \
                     ON CONFLICT (tenant_id, company_id, machine_ref) DO UPDATE SET \
                       name=EXCLUDED.name, work_centre_ref=EXCLUDED.work_centre_ref, \
                       minutes_per_day=EXCLUDED.minutes_per_day, version=planning_sequencing_machines.version+1, \
                       updated_at=now() \
                     RETURNING id",
                    &[&tenant, &company, &machine_ref, &name, &work_centre, &per_day],
                )
                .await?;
            let id: i64 = row.get(0);
            let new = json!({"machine_ref": machine_ref, "name": name,
                "work_centre_ref": work_centre, "minutes_per_day": per_day.normalize().to_string()});
            Ok((
                new.clone(),
                vec![Change {
                    kind: "planning/sequencing.machine".into(),
                    id,
                    old: old
                        .map(|row| {
                            json!({"machine_ref": machine_ref, "name": row.get::<_, String>(1),
                                "work_centre_ref": row.get::<_, String>(2),
                                "minutes_per_day": row.get::<_, Decimal>(3).normalize().to_string()})
                        })
                        .unwrap_or(Value::Null),
                    new,
                }],
            ))
        })
    })
    .await
}

pub async fn save_calendar(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &CalendarInput,
) -> Result<Value> {
    prove(tx, scope, input.company_id, RUN).await?;
    bounded(&input.machine_ref, 40)?;
    minutes(input.available_minutes)?;
    let tenant = scope.tenant();
    let company = input.company_id;
    let machine_ref = input.machine_ref.clone();
    let day = input.calendar_date.to_string();
    let available = input.available_minutes;
    tx.mutate(|sql| {
        Box::pin(async move {
            let machine: i64 = sql
                .query_opt(
                    "SELECT id FROM planning_sequencing_machines \
                     WHERE tenant_id=$1 AND company_id=$2 AND machine_ref=$3 AND status='active'",
                    &[&tenant, &company, &machine_ref],
                )
                .await?
                .ok_or(Error::NotFound)?
                .get(0);
            let old = sql
                .query_opt(
                    "SELECT id, available_minutes FROM planning_sequencing_machine_calendar \
                     WHERE tenant_id=$1 AND company_id=$2 AND machine_id=$3 AND calendar_date=$4::text::date",
                    &[&tenant, &company, &machine, &day],
                )
                .await?;
            let row = sql
                .query_one(
                    "INSERT INTO planning_sequencing_machine_calendar \
                     (tenant_id, company_id, machine_id, calendar_date, available_minutes) \
                     VALUES ($1,$2,$3,$4::text::date,$5) \
                     ON CONFLICT (tenant_id, company_id, machine_id, calendar_date) DO UPDATE SET \
                       available_minutes=EXCLUDED.available_minutes, updated_at=now() \
                     RETURNING id",
                    &[&tenant, &company, &machine, &day, &available],
                )
                .await?;
            let id: i64 = row.get(0);
            let new = json!({"machine_ref": machine_ref, "calendar_date": day,
                "available_minutes": available.normalize().to_string()});
            Ok((
                new.clone(),
                vec![Change {
                    kind: "planning/sequencing.calendar".into(),
                    id,
                    old: old
                        .map(|row| {
                            json!({"machine_ref": machine_ref, "calendar_date": day,
                                "available_minutes": row.get::<_, Decimal>(1).normalize().to_string()})
                        })
                        .unwrap_or(Value::Null),
                    new,
                }],
            ))
        })
    })
    .await
}

pub async fn save_attribute(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &AttributeInput,
) -> Result<Value> {
    prove(tx, scope, input.company_id, RUN).await?;
    bounded(&input.attribute_code, 40)?;
    bounded(&input.attribute_value, 100)?;
    let tenant = scope.tenant();
    let company = input.company_id;
    let order = input.planned_order_id;
    let code = input.attribute_code.clone();
    let value = input.attribute_value.clone();
    tx.mutate(|sql| {
        Box::pin(async move {
            sql.query_opt(
                "SELECT id FROM planning_mrp_planned_orders \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &order],
            )
            .await?
            .ok_or(Error::NotFound)?;
            let old = sql
                .query_opt(
                    "SELECT id, attribute_value FROM planning_sequencing_order_attributes \
                     WHERE tenant_id=$1 AND company_id=$2 AND planned_order_id=$3 \
                       AND attribute_code=$4",
                    &[&tenant, &company, &order, &code],
                )
                .await?;
            let row = sql
                .query_one(
                    "INSERT INTO planning_sequencing_order_attributes \
                     (tenant_id, company_id, planned_order_id, attribute_code, attribute_value) \
                     VALUES ($1,$2,$3,$4,$5) \
                     ON CONFLICT (tenant_id, company_id, planned_order_id, attribute_code) \
                     DO UPDATE SET attribute_value=EXCLUDED.attribute_value, updated_at=now() \
                     RETURNING id",
                    &[&tenant, &company, &order, &code, &value],
                )
                .await?;
            let id: i64 = row.get(0);
            let new = json!({"planned_order_id": order, "attribute_code": code,
                "attribute_value": value});
            Ok((
                new.clone(),
                vec![Change {
                    kind: "planning/sequencing.attribute".into(),
                    id,
                    old: old
                        .map(|row| {
                            json!({"planned_order_id": order, "attribute_code": code,
                                "attribute_value": row.get::<_, String>(1)})
                        })
                        .unwrap_or(Value::Null),
                    new,
                }],
            ))
        })
    })
    .await
}

pub async fn save_changeover(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &ChangeoverInput,
) -> Result<Value> {
    prove(tx, scope, input.company_id, RUN).await?;
    bounded(&input.attribute_code, 40)?;
    bounded(&input.from_value, 100)?;
    bounded(&input.to_value, 100)?;
    minutes(input.minutes)?;
    let tenant = scope.tenant();
    let company = input.company_id;
    let code = input.attribute_code.clone();
    let from = input.from_value.clone();
    let to = input.to_value.clone();
    let cost = input.minutes;
    tx.mutate(|sql| {
        Box::pin(async move {
            let old = sql
                .query_opt(
                    "SELECT id, minutes FROM planning_sequencing_changeovers \
                     WHERE tenant_id=$1 AND company_id=$2 AND attribute_code=$3 \
                       AND from_value=$4 AND to_value=$5",
                    &[&tenant, &company, &code, &from, &to],
                )
                .await?;
            let row = sql
                .query_one(
                    "INSERT INTO planning_sequencing_changeovers \
                     (tenant_id, company_id, attribute_code, from_value, to_value, minutes) \
                     VALUES ($1,$2,$3,$4,$5,$6) \
                     ON CONFLICT (tenant_id, company_id, attribute_code, from_value, to_value) \
                     DO UPDATE SET minutes=EXCLUDED.minutes, updated_at=now() \
                     RETURNING id",
                    &[&tenant, &company, &code, &from, &to, &cost],
                )
                .await?;
            let id: i64 = row.get(0);
            let new = json!({"attribute_code": code, "from_value": from, "to_value": to,
                "minutes": cost.normalize().to_string()});
            Ok((
                new.clone(),
                vec![Change {
                    kind: "planning/sequencing.changeover".into(),
                    id,
                    old: old
                        .map(|row| {
                            json!({"attribute_code": code, "from_value": from, "to_value": to,
                                "minutes": row.get::<_, Decimal>(1).normalize().to_string()})
                        })
                        .unwrap_or(Value::Null),
                    new,
                }],
            ))
        })
    })
    .await
}

pub async fn remove_changeover(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    code: &str,
    from: &str,
    to: &str,
) -> Result<Value> {
    prove(tx, scope, company, RUN).await?;
    let tenant = scope.tenant();
    let code = code.to_owned();
    let from = from.to_owned();
    let to = to.to_owned();
    tx.mutate(|sql| {
        Box::pin(async move {
            let row = sql
                .query_opt(
                    "DELETE FROM planning_sequencing_changeovers \
                     WHERE tenant_id=$1 AND company_id=$2 AND attribute_code=$3 \
                       AND from_value=$4 AND to_value=$5 RETURNING id, minutes",
                    &[&tenant, &company, &code, &from, &to],
                )
                .await?
                .ok_or(Error::NotFound)?;
            let id: i64 = row.get(0);
            Ok((
                json!({"removed": true}),
                vec![Change {
                    kind: "planning/sequencing.changeover".into(),
                    id,
                    old: json!({"attribute_code": code, "from_value": from, "to_value": to,
                        "minutes": row.get::<_, Decimal>(1).normalize().to_string()}),
                    new: Value::Null,
                }],
            ))
        })
    })
    .await
}

/// The settings a schedule used, kept verbatim so it can be repeated.
fn settings_json(snapshot: &crate::engine::Snapshot, input: &ScheduleInput, run: &str) -> Value {
    let machines: Vec<Value> = snapshot
        .machines
        .values()
        .map(|machine| {
            json!({"machine_ref": machine.machine_ref,
                "work_centre_ref": machine.work_centre_ref,
                "minutes_per_day": machine.minutes_per_day.normalize().to_string(),
                "calendar": machine.calendar.iter()
                    .map(|(day, minutes)| (day.to_string(), minutes.normalize().to_string()))
                    .collect::<std::collections::BTreeMap<_, _>>()})
        })
        .collect();
    let changeovers: Vec<Value> = snapshot
        .changeovers
        .iter()
        .map(|((code, from, to), minutes)| {
            json!({"attribute_code": code, "from_value": from, "to_value": to,
                "minutes": minutes.normalize().to_string()})
        })
        .collect();
    let jobs: Vec<Value> = snapshot
        .jobs
        .iter()
        .map(|job| {
            json!({"planned_order_id": job.planned_order_id,
                "operation_number": job.operation_number,
                "order_number": job.order_number, "item_ref": job.item_ref,
                "machine_ref": job.machine_ref,
                "work_centre_ref": job.work_centre_ref,
                "minutes": job.minutes.normalize().to_string(),
                "need_date": job.need_date.to_string(),
                "attributes": job.attributes, "reason": job.reason})
        })
        .collect();
    let reserved: Vec<Value> = snapshot
        .reserved
        .iter()
        .map(|reservation| {
            json!({"planned_order_id": reservation.planned_order_id,
                "operation_number": reservation.operation_number,
                "machine_ref": reservation.machine_ref, "day": reservation.day.to_string(),
                "minutes": reservation.minutes.normalize().to_string(),
                "attributes": reservation.attributes})
        })
        .collect();
    json!({
        "company_id": input.company_id,
        "mrp_run_id": input.mrp_run_id,
        "mrp_run_number": run,
        "as_of": input.as_of.to_string(),
        "horizon_days": input.horizon_days,
        "machines": machines,
        "changeovers": changeovers,
        "jobs": jobs,
        "reserved": reserved,
    })
}

pub async fn save_schedule(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &ScheduleInput,
) -> Result<Value> {
    if !(1..=crate::engine::MAX_HORIZON_DAYS).contains(&input.horizon_days) {
        return Err(Error::Invalid);
    }
    prove(tx, scope, input.company_id, RUN).await?;
    let tenant = scope.tenant();
    let company = input.company_id;
    let created_by = scope.user();
    let loaded = inputs::load(tx.sql(), tenant, input).await?;
    let sequence: Sequence = crate::engine::sequence(&loaded.snapshot);
    let settings = settings_json(&loaded.snapshot, input, &loaded.run_number);
    let machine_ids: std::collections::BTreeMap<String, i64> = loaded
        .snapshot
        .machines
        .values()
        .map(|machine| (machine.machine_ref.clone(), machine.id))
        .collect();
    let as_of = input.as_of.to_string();
    let horizon = input.horizon_days;
    let run_id = input.mrp_run_id;
    let jobs = i32::try_from(sequence.scheduled()).unwrap_or(i32::MAX);
    let unscheduled = i32::try_from(sequence.unscheduled.len()).unwrap_or(i32::MAX);
    let changeover_minutes = sequence.changeover_minutes;
    let days = sequence.days.clone();
    let day_plans = Value::Array(
        days.iter()
            .map(|day| {
                json!({"machine_ref": day.machine_ref, "day": day.day.to_string(),
                    "capacity": day.capacity.normalize().to_string(),
                    "minutes": day.minutes.normalize().to_string(),
                    "changeover_minutes": day.changeover_minutes.normalize().to_string(),
                    "over_capacity": day.over_capacity})
            })
            .collect(),
    );
    let missed = sequence.unscheduled.clone();
    let (schedule_id, schedule_number) = tx
        .mutate(|sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "WITH n AS (SELECT nextval('planning_sequencing_schedules_id_seq') AS id) \
                         INSERT INTO planning_sequencing_schedules \
                           (id, tenant_id, company_id, schedule_number, mrp_run_id, as_of, \
                            horizon_days, input, jobs, unscheduled, changeover_minutes, days, created_by) \
                         SELECT id, $1, $2, 'SEQ-'||id, $3, $4::text::date, $5, $6, $7, $8, $9, $10, $11 \
                         FROM n RETURNING id, schedule_number",
                        &[&tenant, &company, &run_id, &as_of, &horizon, &settings, &jobs,
                          &unscheduled, &changeover_minutes, &day_plans, &created_by],
                    )
                    .await?;
                let schedule_id: i64 = row.get(0);
                let schedule_number: String = row.get(1);
                let mut changes = vec![Change {
                    kind: "planning/sequencing.schedule".into(),
                    id: schedule_id,
                    old: Value::Null,
                    new: json!({"schedule_number": schedule_number, "company_id": company,
                        "mrp_run_id": run_id, "as_of": as_of, "horizon_days": horizon,
                        "jobs": jobs, "unscheduled": unscheduled,
                        "changeover_minutes": changeover_minutes.normalize().to_string()}),
                }];
                // A carried-forward reservation moves to this schedule: the older
                // schedule's row is released in the same transaction, so one job
                // is firmed in exactly one place.
                for day in &days {
                    for placement in day.placements.iter().filter(|p| p.reserved) {
                        sql.execute(
                            "UPDATE planning_sequencing_jobs SET firm_state='unfirmed', \
                               version=version+1, updated_at=now() \
                             WHERE tenant_id=$1 AND company_id=$2 AND planned_order_id=$3 \
                               AND operation_number=$4 AND firm_state='firmed'",
                            &[&tenant, &company, &placement.planned_order_id,
                              &placement.operation_number],
                        )
                        .await?;
                    }
                }
                for day in &days {
                    for placement in &day.placements {
                        let machine_id = machine_ids.get(&placement.machine_ref).copied();
                        let attributes: String = attribute_text(&placement.attributes)
                            .chars()
                            .take(500)
                            .collect();
                        let row = sql
                            .query_one(
                                "INSERT INTO planning_sequencing_jobs \
                                 (tenant_id, company_id, schedule_id, machine_id, machine_ref, \
                                  planned_order_id, order_number, item_ref, operation_number, \
                                  sequence_day, position, minutes, changeover_minutes, \
                                  attributes, status, firm_state) \
                                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10::text::date,$11,$12,$13,$14, \
                                         'scheduled',$15) RETURNING id",
                                &[&tenant, &company, &schedule_id, &machine_id,
                                  &placement.machine_ref, &placement.planned_order_id,
                                  &placement.order_number, &placement.item_ref,
                                  &placement.operation_number, &placement.day.to_string(),
                                  &placement.position, &placement.minutes,
                                  &placement.changeover_minutes, &attributes,
                                  &if placement.reserved { "firmed" } else { "unfirmed" }],
                            )
                            .await?;
                        changes.push(Change {
                            kind: "planning/sequencing.job".into(),
                            id: row.get(0),
                            old: Value::Null,
                            new: json!({"schedule_id": schedule_id,
                                "machine_ref": placement.machine_ref,
                                "order_number": placement.order_number,
                                "sequence_day": placement.day.to_string(),
                                "position": placement.position,
                                "minutes": placement.minutes.normalize().to_string(),
                                "changeover_minutes": placement.changeover_minutes.normalize().to_string()}),
                        });
                    }
                }
                for job in &missed {
                    let row = sql
                        .query_one(
                            "INSERT INTO planning_sequencing_jobs \
                             (tenant_id, company_id, schedule_id, planned_order_id, order_number, \
                              item_ref, operation_number, minutes, status, reason, detail) \
                             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'unscheduled',$9,$10) RETURNING id",
                            &[&tenant, &company, &schedule_id, &job.planned_order_id,
                              &job.order_number, &job.item_ref, &job.operation_number,
                              &job.minutes, &job.reason, &job.detail],
                        )
                        .await?;
                    changes.push(Change {
                        kind: "planning/sequencing.job".into(),
                        id: row.get(0),
                        old: Value::Null,
                        new: json!({"schedule_id": schedule_id,
                            "order_number": job.order_number, "status": "unscheduled",
                            "reason": job.reason, "detail": job.detail}),
                    });
                }
                Ok(((schedule_id, schedule_number), changes))
            })
        })
        .await?;
    Ok(
        json!({"schedule_id": schedule_id, "schedule_number": schedule_number,
        "jobs": jobs, "unscheduled": unscheduled,
        "changeover_minutes": changeover_minutes.normalize().to_string()}),
    )
}

#[derive(Clone, Debug)]
struct JobLock {
    id: i64,
    planned_order_id: i64,
    operation_number: i32,
    status: String,
    firm_state: String,
    version: i64,
}

const JOB_LOCK: &str = "SELECT id, planned_order_id, operation_number, status, firm_state, \
    version FROM planning_sequencing_jobs \
    WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE";

async fn lock_job(
    tx: &MutationTransaction<'_>,
    tenant: i64,
    company: i64,
    id: i64,
    version: i64,
) -> Result<JobLock> {
    let row = tx
        .sql()
        .query_opt(JOB_LOCK, &[&tenant, &company, &id])
        .await?
        .ok_or(Error::NotFound)?;
    let job = JobLock {
        id: row.get(0),
        planned_order_id: row.get(1),
        operation_number: row.get(2),
        status: row.get(3),
        firm_state: row.get(4),
        version: row.get(5),
    };
    if job.status != "scheduled" || job.version != version {
        return Err(Error::Conflict);
    }
    Ok(job)
}

/// Reserves a job's machine and day. The row is locked, the company and
/// capability are rechecked on this transaction, the planned order must still
/// be planned, and no other schedule may already hold it firmed.
pub async fn firm(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    version: i64,
) -> Result<Value> {
    prove(tx, scope, company, FIRM).await?;
    let tenant = scope.tenant();
    let job = lock_job(tx, tenant, company, id, version).await?;
    if job.firm_state != "unfirmed" {
        return Err(Error::Conflict);
    }
    let order = tx
        .sql()
        .query_opt(
            "SELECT status FROM planning_mrp_planned_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE",
            &[&tenant, &company, &job.planned_order_id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    if order.get::<_, String>(0) != "planned" {
        return Err(Error::Conflict);
    }
    if tx
        .sql()
        .query_opt(
            "SELECT id FROM planning_sequencing_jobs \
             WHERE tenant_id=$1 AND company_id=$2 AND planned_order_id=$3 \
               AND operation_number=$4 AND firm_state='firmed' AND id<>$5",
            &[
                &tenant,
                &company,
                &job.planned_order_id,
                &job.operation_number,
                &job.id,
            ],
        )
        .await?
        .is_some()
    {
        return Err(Error::Conflict);
    }
    tx.mutate(|sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE planning_sequencing_jobs SET firm_state='firmed', \
                       version=version+1, updated_at=now() \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                       AND firm_state='unfirmed' AND version=$4 RETURNING version",
                    &[&tenant, &company, &id, &version],
                )
                .await?;
            let next: i64 = row.get(0);
            Ok((
                json!({"id": id, "firm_state": "firmed", "version": next}),
                vec![Change {
                    kind: "planning/sequencing.job".into(),
                    id,
                    old: json!({"firm_state": "unfirmed", "version": version}),
                    new: json!({"firm_state": "firmed", "version": next}),
                }],
            ))
        })
    })
    .await
}

/// Releases a job's capacity reservation. Nothing outside Planning changes.
pub async fn unfirm(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    version: i64,
) -> Result<Value> {
    prove(tx, scope, company, FIRM).await?;
    let tenant = scope.tenant();
    let job = lock_job(tx, tenant, company, id, version).await?;
    if job.firm_state != "firmed" {
        return Err(Error::Conflict);
    }
    tx.mutate(|sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE planning_sequencing_jobs SET firm_state='unfirmed', \
                       version=version+1, updated_at=now() \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                       AND firm_state='firmed' AND version=$4 RETURNING version",
                    &[&tenant, &company, &id, &version],
                )
                .await?;
            let next: i64 = row.get(0);
            Ok((
                json!({"id": id, "firm_state": "unfirmed", "version": next}),
                vec![Change {
                    kind: "planning/sequencing.job".into(),
                    id,
                    old: json!({"firm_state": "firmed", "version": version}),
                    new: json!({"firm_state": "unfirmed", "version": next}),
                }],
            ))
        })
    })
    .await
}
