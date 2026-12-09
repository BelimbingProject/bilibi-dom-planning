//! The sequencing operations agents call (`planning.sequencing.*`): the
//! recorded schedules, machines and calendar, sequence attributes, the
//! changeover matrix and a job's firm state. Each write is a reviewed safe
//! write whose commit runs on the plan's own `MutationBoundary` transaction;
//! the page calls the same contracts.
use crate::{
    authorize,
    inputs::{self, ScheduleInput},
    reads, AttributeInput, CalendarInput, ChangeoverInput, MachineInput, FIRM, MODULE, RUN, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Guide, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{MutationTransaction, Result as DbResult};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{str::FromStr, sync::OnceLock};

pub(crate) const SCHEDULE_LIST: &str = "planning.sequencing.schedule.list";
pub(crate) const SCHEDULE_GET: &str = "planning.sequencing.schedule.get";
pub(crate) const SCHEDULE_CREATE: &str = "planning.sequencing.schedule.create";
pub(crate) const MACHINE_SET: &str = "planning.sequencing.machine.set";
pub(crate) const CALENDAR_SET: &str = "planning.sequencing.calendar.set";
pub(crate) const ATTRIBUTE_SET: &str = "planning.sequencing.attribute.set";
pub(crate) const CHANGEOVER_SET: &str = "planning.sequencing.changeover.set";
pub(crate) const CHANGEOVER_REMOVE: &str = "planning.sequencing.changeover.remove";
pub(crate) const JOB_FIRM: &str = "planning.sequencing.job.firm";
pub(crate) const JOB_UNFIRM: &str = "planning.sequencing.job.unfirm";

static BOUND: OnceLock<std::sync::Arc<crate::Sequencing>> = OnceLock::new();
pub(crate) fn bind(
    sequencing: std::sync::Arc<crate::Sequencing>,
) -> bilibi_module_registry::Result<()> {
    BOUND.set(sequencing).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate sequencing agent binding".into())
    })
}
fn bound() -> bilibi_agent_api::Result<&'static std::sync::Arc<crate::Sequencing>> {
    BOUND
        .get()
        .ok_or(Error::from(bilibi_database::Error::Internal))
}

fn company(input: &Value) -> bilibi_agent_api::Result<i64> {
    input
        .get("company_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| bilibi_agent_api::invalid("company_id", "Choose the company to work in."))
}

fn positive(input: &Value, field: &str) -> bilibi_agent_api::Result<i64> {
    input
        .get(field)
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| bilibi_agent_api::invalid(field, "Choose an existing record."))
}

fn text(input: &Value, field: &str) -> String {
    input
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned()
}

fn integer(
    input: &Value,
    field: &str,
    default: i64,
    min: i64,
    max: i64,
) -> bilibi_agent_api::Result<i64> {
    let value = input.get(field).and_then(Value::as_i64).unwrap_or(default);
    if !(min..=max).contains(&value) {
        return Err(bilibi_agent_api::invalid(field, "Choose a value in range."));
    }
    Ok(value)
}

fn decimal(input: &Value, field: &str) -> bilibi_agent_api::Result<Decimal> {
    let value = match input.get(field) {
        None | Some(Value::Null) => Decimal::ZERO,
        Some(Value::String(text)) => Decimal::from_str(text.trim())
            .map_err(|_| bilibi_agent_api::invalid(field, "Enter a number."))?,
        Some(Value::Number(number)) => Decimal::from_str(&number.to_string())
            .map_err(|_| bilibi_agent_api::invalid(field, "Enter a number."))?,
        _ => return Err(bilibi_agent_api::invalid(field, "Enter a number.")),
    };
    if value < Decimal::ZERO {
        return Err(bilibi_agent_api::invalid(field, "Enter zero or more."));
    }
    if value > Decimal::from(10080) {
        return Err(bilibi_agent_api::invalid(
            field,
            "Enter at most 10080 minutes.",
        ));
    }
    Ok(value)
}

fn schedule_input(input: &Value) -> bilibi_agent_api::Result<ScheduleInput> {
    let as_of = text(input, "as_of");
    if as_of.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "as_of",
            "Choose the first scheduling day.",
        ));
    }
    Ok(ScheduleInput {
        company_id: company(input)?,
        mrp_run_id: positive(input, "mrp_run_id")?,
        as_of: inputs::date(&as_of)
            .map_err(|_| bilibi_agent_api::invalid("as_of", "Use a date like 2026-11-06."))?,
        horizon_days: i32::try_from(integer(input, "horizon_days", 30, 1, 365)?)
            .map_err(|_| bilibi_agent_api::invalid("horizon_days", "Choose a value in range."))?,
    })
}

fn machine_input(input: &Value) -> bilibi_agent_api::Result<MachineInput> {
    Ok(MachineInput {
        company_id: company(input)?,
        machine_ref: text(input, "machine_ref"),
        name: text(input, "name"),
        work_centre_ref: text(input, "work_centre_ref"),
        minutes_per_day: decimal(input, "minutes_per_day")?,
    })
}

fn calendar_input(input: &Value) -> bilibi_agent_api::Result<CalendarInput> {
    let day = text(input, "calendar_date");
    if day.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "calendar_date",
            "Choose the day.",
        ));
    }
    Ok(CalendarInput {
        company_id: company(input)?,
        machine_ref: text(input, "machine_ref"),
        calendar_date: inputs::date(&day).map_err(|_| {
            bilibi_agent_api::invalid("calendar_date", "Use a date like 2026-11-06.")
        })?,
        available_minutes: decimal(input, "available_minutes")?,
    })
}

fn attribute_input(input: &Value) -> bilibi_agent_api::Result<AttributeInput> {
    Ok(AttributeInput {
        company_id: company(input)?,
        planned_order_id: positive(input, "planned_order_id")?,
        attribute_code: text(input, "attribute_code"),
        attribute_value: text(input, "attribute_value"),
    })
}

fn changeover_input(input: &Value) -> bilibi_agent_api::Result<ChangeoverInput> {
    Ok(ChangeoverInput {
        company_id: company(input)?,
        attribute_code: text(input, "attribute_code"),
        from_value: text(input, "from_value"),
        to_value: text(input, "to_value"),
        minutes: decimal(input, "minutes")?,
    })
}

fn found(error: bilibi_database::Error) -> bilibi_agent_api::Error {
    match error {
        bilibi_database::Error::NotFound => Error::NotFound,
        other => other.into(),
    }
}

// ------------------------------------------------------------------- reads

enum Read {
    Schedules,
    Schedule,
}
static SCHEDULES_READ: Read = Read::Schedules;
static SCHEDULE_READ: Read = Read::Schedule;

impl ReadHandler for Read {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        client: &'a dyn OperationClient,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = company(input)?;
            let limit = integer(input, "limit", crate::DEFAULT_LIMIT, 1, crate::MAX_LIMIT)?;
            let offset = integer(input, "offset", 0, 0, i64::MAX)?;
            let schedule_id = match self {
                Read::Schedule => Some(positive(input, "schedule_id")?),
                Read::Schedules => None,
            };
            let tenant = scope.tenant();
            let result = match client.transaction() {
                Some(tx) => {
                    authorize(tx, scope, company, VIEW)
                        .await
                        .map_err(Error::from)?;
                    read_any(tx, tenant, company, limit, offset, schedule_id).await
                }
                None => {
                    let sql = client.sql_client().await?;
                    authorize(sql, scope, company, VIEW)
                        .await
                        .map_err(Error::from)?;
                    read_any(sql, tenant, company, limit, offset, schedule_id).await
                }
            };
            Ok(result?.into())
        })
    }
}

async fn read_any(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    tenant: i64,
    company: i64,
    limit: i64,
    offset: i64,
    schedule_id: Option<i64>,
) -> bilibi_agent_api::Result<Value> {
    if let Some(schedule_id) = schedule_id {
        let schedule = reads::schedule(sql, tenant, company, schedule_id)
            .await
            .map_err(found)?;
        let jobs = reads::jobs(sql, tenant, company, schedule_id)
            .await
            .map_err(found)?;
        let unscheduled = reads::unscheduled(sql, tenant, company, schedule_id)
            .await
            .map_err(found)?;
        return Ok(json!({
            "schedule": summary_json(&schedule),
            "jobs": jobs.iter().map(job_json).collect::<Vec<_>>(),
            "unscheduled": unscheduled.iter().map(job_json).collect::<Vec<_>>(),
        }));
    }
    let (schedules, total) = reads::schedules(sql, tenant, company, limit, offset)
        .await
        .map_err(found)?;
    let machines = reads::machines(sql, tenant, company).await.map_err(found)?;
    let calendar = reads::calendar(sql, tenant, company).await.map_err(found)?;
    let changeovers = reads::changeovers(sql, tenant, company)
        .await
        .map_err(found)?;
    let attributes = reads::attributes(sql, tenant, company)
        .await
        .map_err(found)?;
    let runs = reads::mrp_runs(sql, tenant, company, crate::MAX_LIMIT)
        .await
        .map_err(found)?;
    Ok(json!({
        "schedules": schedules.iter().map(summary_json).collect::<Vec<_>>(),
        "total": total,
        "machines": machines.iter().map(|m| json!({"machine_ref": m.machine_ref,
            "name": m.name, "work_centre_ref": m.work_centre_ref,
            "minutes_per_day": crate::quantity(m.minutes_per_day)})).collect::<Vec<_>>(),
        "calendar": calendar.iter().map(|c| json!({"machine_ref": c.machine_ref,
            "calendar_date": c.calendar_date,
            "available_minutes": crate::quantity(c.available_minutes)})).collect::<Vec<_>>(),
        "changeovers": changeovers.iter().map(|c| json!({"attribute_code": c.attribute_code,
            "from_value": c.from_value, "to_value": c.to_value,
            "minutes": crate::quantity(c.minutes)})).collect::<Vec<_>>(),
        "attributes": attributes.iter().map(|a| json!({"planned_order_id": a.planned_order_id,
            "order_number": a.order_number, "item_ref": a.item_ref,
            "attribute_code": a.attribute_code,
            "attribute_value": a.attribute_value})).collect::<Vec<_>>(),
        "mrp_runs": runs.iter().map(|r| json!({"id": r.id, "run_number": r.run_number,
            "as_of": r.as_of, "horizon_days": r.horizon_days,
            "planned_orders": r.planned_orders})).collect::<Vec<_>>(),
    }))
}

fn summary_json(schedule: &crate::ScheduleSummary) -> Value {
    json!({"id": schedule.id, "schedule_number": schedule.schedule_number,
        "mrp_run_id": schedule.mrp_run_id, "mrp_run_number": schedule.mrp_run_number,
        "as_of": schedule.as_of, "horizon_days": schedule.horizon_days,
        "jobs": schedule.jobs, "unscheduled": schedule.unscheduled,
        "changeover_minutes": crate::quantity(schedule.changeover_minutes),
        "days": schedule.days.iter().map(|day| json!({
            "machine_ref": day.machine_ref, "day": day.day,
            "capacity": crate::quantity(day.capacity),
            "minutes": crate::quantity(day.minutes),
            "changeover_minutes": crate::quantity(day.changeover_minutes),
            "over_capacity": day.over_capacity})).collect::<Vec<_>>(),
        "created_at": schedule.created_at})
}

fn job_json(job: &crate::JobRow) -> Value {
    json!({"id": job.id, "machine_ref": job.machine_ref,
        "order_number": job.order_number, "item_ref": job.item_ref,
        "operation_number": job.operation_number, "sequence_day": job.sequence_day,
        "position": job.position, "minutes": crate::quantity(job.minutes),
        "changeover_minutes": crate::quantity(job.changeover_minutes),
        "attributes": job.attributes, "status": job.status,
        "firm_state": job.firm_state, "reason": job.reason, "detail": job.detail,
        "version": job.version})
}

// ------------------------------------------------------------------ writes

enum Write {
    Schedule,
    Machine,
    Calendar,
    Attribute,
    Changeover,
    ChangeoverRemove,
    Firm,
    Unfirm,
}
static SCHEDULE_WRITE: Write = Write::Schedule;
static MACHINE_WRITE: Write = Write::Machine;
static CALENDAR_WRITE: Write = Write::Calendar;
static ATTRIBUTE_WRITE: Write = Write::Attribute;
static CHANGEOVER_WRITE: Write = Write::Changeover;
static CHANGEOVER_REMOVE_WRITE: Write = Write::ChangeoverRemove;
static FIRM_WRITE: Write = Write::Firm;
static UNFIRM_WRITE: Write = Write::Unfirm;

fn preview_effect(self_: &Write, input: &Value) -> bilibi_agent_api::Result<Value> {
    Ok(match self_ {
        Write::Schedule => {
            let input = schedule_input(input)?;
            json!({"effect": "Reserve finite capacity and sequence this MRP run's planned orders, and record the schedule.",
                "company_id": input.company_id, "mrp_run_id": input.mrp_run_id,
                "as_of": input.as_of.to_string(), "horizon_days": input.horizon_days})
        }
        Write::Machine => {
            let machine = machine_input(input)?;
            json!({"effect": "Save this machine and its default daily capacity.",
                "machine_ref": machine.machine_ref,
                "minutes_per_day": machine.minutes_per_day.normalize().to_string()})
        }
        Write::Calendar => {
            let day = calendar_input(input)?;
            json!({"effect": "Set this machine's capacity for one day; 0 closes it.",
                "machine_ref": day.machine_ref, "calendar_date": day.calendar_date.to_string(),
                "available_minutes": day.available_minutes.normalize().to_string()})
        }
        Write::Attribute => {
            let attribute = attribute_input(input)?;
            json!({"effect": "Set one sequence attribute on a planned order.",
                "planned_order_id": attribute.planned_order_id,
                "attribute_code": attribute.attribute_code,
                "attribute_value": attribute.attribute_value})
        }
        Write::Changeover => {
            let changeover = changeover_input(input)?;
            json!({"effect": "Set the changeover minutes between two attribute values.",
                "attribute_code": changeover.attribute_code,
                "from_value": changeover.from_value, "to_value": changeover.to_value,
                "minutes": changeover.minutes.normalize().to_string()})
        }
        Write::ChangeoverRemove => {
            json!({"effect": "Remove one changeover pair; it then costs nothing.",
                "attribute_code": text(input, "attribute_code"),
                "from_value": text(input, "from_value"),
                "to_value": text(input, "to_value")})
        }
        Write::Firm => {
            json!({"effect": "Reserve this job's machine and day so later schedules keep it.",
                "job_id": positive(input, "job_id")?,
                "version": positive(input, "version")?})
        }
        Write::Unfirm => {
            json!({"effect": "Release this job's capacity reservation.",
                "job_id": positive(input, "job_id")?,
                "version": positive(input, "version")?})
        }
    })
}

impl WriteHandler for Write {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move { Ok(preview_effect(self, input)?.into()) })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let sequencing = bound()?;
            let result: DbResult<Value> = match self {
                Self::Schedule => match schedule_input(input) {
                    Ok(schedule) => sequencing.schedule_in(tx, scope, &schedule).await,
                    Err(error) => return Err(error),
                },
                Self::Machine => match machine_input(input) {
                    Ok(machine) => sequencing.set_machine_in(tx, scope, &machine).await,
                    Err(error) => return Err(error),
                },
                Self::Calendar => match calendar_input(input) {
                    Ok(day) => sequencing.set_calendar_in(tx, scope, &day).await,
                    Err(error) => return Err(error),
                },
                Self::Attribute => match attribute_input(input) {
                    Ok(attribute) => sequencing.set_attribute_in(tx, scope, &attribute).await,
                    Err(error) => return Err(error),
                },
                Self::Changeover => match changeover_input(input) {
                    Ok(changeover) => sequencing.set_changeover_in(tx, scope, &changeover).await,
                    Err(error) => return Err(error),
                },
                Self::ChangeoverRemove => {
                    let company = company(input)?;
                    sequencing
                        .remove_changeover_in(
                            tx,
                            scope,
                            company,
                            &text(input, "attribute_code"),
                            &text(input, "from_value"),
                            &text(input, "to_value"),
                        )
                        .await
                }
                Self::Firm => {
                    let company = company(input)?;
                    let id = positive(input, "job_id")?;
                    let version = positive(input, "version")?;
                    sequencing.firm_in(tx, scope, company, id, version).await
                }
                Self::Unfirm => {
                    let company = company(input)?;
                    let id = positive(input, "job_id")?;
                    let version = positive(input, "version")?;
                    sequencing.unfirm_in(tx, scope, company, id, version).await
                }
            };
            Ok(result.map_err(found)?.into())
        })
    }
}

// -------------------------------------------------------------- contracts

fn company_schema() -> Value {
    json!({"type":"integer","minimum":1,"description":"The company you work in."})
}
fn list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],
        "properties":{"company_id":company_schema(),
            "limit":{"type":"integer","minimum":1,"maximum":crate::MAX_LIMIT},
            "offset":{"type":"integer","minimum":0}}})
}
fn get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","schedule_id"],
        "properties":{"company_id":company_schema(),
            "schedule_id":{"type":"integer","minimum":1}}})
}
fn schedule_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","mrp_run_id","as_of"],
        "properties":{"company_id":company_schema(),
            "mrp_run_id":{"type":"integer","minimum":1,"description":"The recorded MRP run whose planned orders are sequenced."},
            "as_of":{"type":"string","maxLength":10,"description":"First scheduling day, YYYY-MM-DD."},
            "horizon_days":{"type":"integer","minimum":1,"maximum":365,"description":"How many days to schedule over. Default 30."}}})
}
fn machine_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","machine_ref"],
        "properties":{"company_id":company_schema(),
            "machine_ref":{"type":"string","maxLength":40,"description":"The machine's own code, for example MC-01."},
            "name":{"type":"string","maxLength":120},
            "work_centre_ref":{"type":"string","maxLength":100,"description":"The routing operations' work centre this machine runs."},
            "minutes_per_day":{"type":"string","maxLength":30,"description":"Default capacity per day; a calendar day overrides it. Default 480."}}})
}
fn calendar_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","machine_ref","calendar_date","available_minutes"],
        "properties":{"company_id":company_schema(),
            "machine_ref":{"type":"string","maxLength":40},
            "calendar_date":{"type":"string","maxLength":10,"description":"YYYY-MM-DD."},
            "available_minutes":{"type":"string","maxLength":30,"description":"Capacity that day; 0 closes it."}}})
}
fn attribute_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","planned_order_id","attribute_code","attribute_value"],
        "properties":{"company_id":company_schema(),
            "planned_order_id":{"type":"integer","minimum":1},
            "attribute_code":{"type":"string","maxLength":40,"description":"For example colour or material."},
            "attribute_value":{"type":"string","maxLength":100}}})
}
fn changeover_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","attribute_code","from_value","to_value"],
        "properties":{"company_id":company_schema(),
            "attribute_code":{"type":"string","maxLength":40},
            "from_value":{"type":"string","maxLength":100},
            "to_value":{"type":"string","maxLength":100},
            "minutes":{"type":"string","maxLength":30,"description":"Changeover minutes; a missing pair costs nothing."}}})
}
fn changeover_remove_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","attribute_code","from_value","to_value"],
        "properties":{"company_id":company_schema(),
            "attribute_code":{"type":"string","maxLength":40},
            "from_value":{"type":"string","maxLength":100},
            "to_value":{"type":"string","maxLength":100}}})
}
fn job_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","job_id","version"],
        "properties":{"company_id":company_schema(),
            "job_id":{"type":"integer","minimum":1},
            "version":{"type":"integer","minimum":1,"description":"The version you read; a changed job is refused."}}})
}
fn record_output() -> Value {
    json!({"type":"object"})
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "planning/sequencing.operations", Provenance {
        module: MODULE, source: file!(), line: line!(),
    }, &Definitions {
        operations: &[
            Operation { key: SCHEDULE_LIST, title: "List sequencing schedules", summary: "This company's recorded schedules, newest first, with its machines, calendar, changeover matrix and sequence attributes.",
                keywords: &["sequencing", "planning", "schedule", "capacity", "machine"], capability: VIEW,
                input: list_schema, output: record_output, handler: Handler::Read(&SCHEDULES_READ),
                channels: Channels::Every, step_up: &[] },
            Operation { key: SCHEDULE_GET, title: "Read a sequencing schedule", summary: "One schedule's placed jobs per machine and day, and what it could not place with the reason.",
                keywords: &["sequencing", "planning", "schedule", "unscheduled"], capability: VIEW,
                input: get_schema, output: record_output, handler: Handler::Read(&SCHEDULE_READ),
                channels: Channels::Every, step_up: &[] },
            Operation { key: SCHEDULE_CREATE, title: "Sequence an MRP run", summary: "Reserve finite machine capacity day by day and order each machine and day to minimise attribute changeovers; record the schedule.",
                keywords: &["sequencing", "planning", "capacity", "changeover", "schedule"], capability: RUN,
                input: schedule_schema, output: record_output, handler: Handler::SafeWrite(&SCHEDULE_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: MACHINE_SET, title: "Save a machine", summary: "Add or update a machine, its work centre and its default daily capacity.",
                keywords: &["sequencing", "planning", "machine", "capacity", "work centre"], capability: RUN,
                input: machine_schema, output: record_output, handler: Handler::SafeWrite(&MACHINE_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: CALENDAR_SET, title: "Set a machine's day capacity", summary: "Override one machine's capacity for one day; 0 closes the day.",
                keywords: &["sequencing", "planning", "calendar", "capacity", "holiday"], capability: RUN,
                input: calendar_schema, output: record_output, handler: Handler::SafeWrite(&CALENDAR_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: ATTRIBUTE_SET, title: "Set a sequence attribute", summary: "Set an attribute such as colour or material on a planned order; the changeover matrix is keyed by it.",
                keywords: &["sequencing", "planning", "attribute", "colour", "material"], capability: RUN,
                input: attribute_schema, output: record_output, handler: Handler::SafeWrite(&ATTRIBUTE_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: CHANGEOVER_SET, title: "Set a changeover", summary: "Set the changeover minutes between two attribute values.",
                keywords: &["sequencing", "planning", "changeover", "setup"], capability: RUN,
                input: changeover_schema, output: record_output, handler: Handler::SafeWrite(&CHANGEOVER_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: CHANGEOVER_REMOVE, title: "Remove a changeover", summary: "Remove one changeover pair; it then costs nothing.",
                keywords: &["sequencing", "planning", "changeover"], capability: RUN,
                input: changeover_remove_schema, output: record_output, handler: Handler::SafeWrite(&CHANGEOVER_REMOVE_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: JOB_FIRM, title: "Firm a sequenced job", summary: "Reserve the job's machine and day so later schedule runs keep it there.",
                keywords: &["sequencing", "planning", "firm", "reservation"], capability: FIRM,
                input: job_schema, output: record_output, handler: Handler::SafeWrite(&FIRM_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: JOB_UNFIRM, title: "Unfirm a sequenced job", summary: "Release the job's capacity reservation so a later run may move it.",
                keywords: &["sequencing", "planning", "unfirm", "reservation"], capability: FIRM,
                input: job_schema, output: record_output, handler: Handler::SafeWrite(&UNFIRM_WRITE),
                channels: Channels::Every, step_up: &[] },
        ],
        guides: &[Guide { key: "planning.sequencing", title: "Machine sequencing",
            summary: "How finite capacity and changeover sequencing place an MRP run's orders.",
            keywords: &["sequencing", "planning", "capacity", "changeover", "machine"], capability: VIEW,
            body: "Sequencing places an MRP run's planned batch orders on machines. A machine is Planning-owned data with a default daily capacity and optional calendar days (0 closes a day). Each planned order's routing operation gives its minutes and work centre; a work centre may be covered by several machines, and the least-loaded machine with room runs it, ties going to the lower machine reference. An operation with no routing, no machine or no minutes is reported unscheduled with that reason, never dropped. Operations of one order stay in order: a later operation is never placed on an earlier day, and if an earlier operation cannot be placed the later one is reported with precedence. Jobs are placed day by day without exceeding a machine's capacity, overflowing to later days; what the horizon cannot hold is reported with its reason. Within a machine and day the jobs are ordered to minimise changeover minutes from the changeover matrix (keyed by attribute code and value pair), set with planning.sequencing.changeover.set; sequence attributes on a planned order are set with planning.sequencing.attribute.set. Configure machines with planning.sequencing.machine.set and calendar days with planning.sequencing.calendar.set. Run with planning.sequencing.schedule.create, read with planning.sequencing.schedule.list and .get. A scheduled job is firmed with planning.sequencing.job.firm: it reserves its machine and day for later runs, and a later run whose horizon does not contain it reports it firmed elsewhere. Unfirm it with planning.sequencing.job.unfirm." }],
    })
}
