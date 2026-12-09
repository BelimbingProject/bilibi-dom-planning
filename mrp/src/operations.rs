//! The MRP operations agents call (`planning.mrp.*`): the run, its planned
//! orders and the item policy. Each write is a reviewed safe write whose
//! commit runs on the plan's own `MutationBoundary` transaction; the page
//! calls the same contracts.
use crate::{
    authorize,
    inputs::{self, RunInput},
    reads, PolicyInput, CANCEL, FIRM, MODULE, RUN, VIEW,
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

pub(crate) const RUN_LIST: &str = "planning.mrp.run.list";
pub(crate) const RUN_GET: &str = "planning.mrp.run.get";
pub(crate) const RUN_CREATE: &str = "planning.mrp.run.create";
pub(crate) const ORDER_FIRM: &str = "planning.mrp.planned_order.firm";
pub(crate) const ORDER_CANCEL: &str = "planning.mrp.planned_order.cancel";
pub(crate) const POLICY_SET: &str = "planning.mrp.policy.set";
pub(crate) const POLICY_REMOVE: &str = "planning.mrp.policy.remove";

static BOUND: OnceLock<std::sync::Arc<crate::Mrp>> = OnceLock::new();
pub(crate) fn bind(mrp: std::sync::Arc<crate::Mrp>) -> bilibi_module_registry::Result<()> {
    BOUND.set(mrp).map_err(|_| {
        bilibi_module_registry::RegistryError::Service("duplicate MRP agent binding".into())
    })
}
fn bound() -> bilibi_agent_api::Result<&'static std::sync::Arc<crate::Mrp>> {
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

fn integer(input: &Value, field: &str, default: i64, max: i64) -> bilibi_agent_api::Result<i64> {
    let value = input.get(field).and_then(Value::as_i64).unwrap_or(default);
    if !(0..=max).contains(&value) {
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
    if value > Decimal::from(1_000_000_000_000i64) {
        return Err(bilibi_agent_api::invalid(field, "Enter a smaller number."));
    }
    Ok(value)
}

fn run_input(input: &Value) -> bilibi_agent_api::Result<RunInput> {
    let company_id = company(input)?;
    let as_of = text(input, "as_of");
    if as_of.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "as_of",
            "Choose the planning date.",
        ));
    }
    Ok(RunInput {
        company_id,
        as_of: inputs::date(&as_of)
            .map_err(|_| bilibi_agent_api::invalid("as_of", "Use a date like 2026-11-06."))?,
        horizon_days: i32::try_from(integer(input, "horizon_days", 30, 3650)?)
            .map_err(|_| bilibi_agent_api::invalid("horizon_days", "Choose a value in range."))?,
        item_filter: {
            let filter = text(input, "item_filter");
            if filter.chars().count() > 100 {
                return Err(bilibi_agent_api::invalid(
                    "item_filter",
                    "Use a shorter item reference.",
                ));
            }
            filter
        },
        default_lead_time_days: i32::try_from(integer(input, "default_lead_time_days", 0, 3650)?)
            .map_err(|_| {
            bilibi_agent_api::invalid("default_lead_time_days", "Choose a value in range.")
        })?,
        default_lot_size: decimal(input, "default_lot_size")?,
        default_minimum_order_quantity: decimal(input, "default_minimum_order_quantity")?,
        default_safety_stock: decimal(input, "default_safety_stock")?,
    })
}

fn policy_input(input: &Value) -> bilibi_agent_api::Result<PolicyInput> {
    let source = text(input, "source");
    let source = if source.is_empty() {
        "auto".to_owned()
    } else {
        source
    };
    let from_company_id = input
        .get("from_company_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0);
    Ok(PolicyInput {
        company_id: company(input)?,
        item_ref: text(input, "item_ref"),
        source,
        lead_time_days: i32::try_from(integer(input, "lead_time_days", 0, 3650)?)
            .map_err(|_| bilibi_agent_api::invalid("lead_time_days", "Choose a value in range."))?,
        lot_size: decimal(input, "lot_size")?,
        minimum_order_quantity: decimal(input, "minimum_order_quantity")?,
        safety_stock: decimal(input, "safety_stock")?,
        from_company_id,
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
    Runs,
    Run,
}
static RUNS_READ: Read = Read::Runs;
static RUN_READ: Read = Read::Run;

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
            let limit = integer(input, "limit", crate::DEFAULT_LIMIT, crate::MAX_LIMIT)?;
            let offset = integer(input, "offset", 0, i64::MAX)?;
            let run_id = match self {
                Read::Run => Some(positive(input, "run_id")?),
                Read::Runs => None,
            };
            let tenant = scope.tenant();
            let result = match client.transaction() {
                Some(tx) => {
                    authorize(tx, scope, company, VIEW)
                        .await
                        .map_err(Error::from)?;
                    read_any(tx, tenant, company, limit, offset, run_id).await
                }
                None => {
                    let sql = client.sql_client().await?;
                    authorize(sql, scope, company, VIEW)
                        .await
                        .map_err(Error::from)?;
                    read_any(sql, tenant, company, limit, offset, run_id).await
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
    run_id: Option<i64>,
) -> bilibi_agent_api::Result<Value> {
    if let Some(run_id) = run_id {
        let run = reads::run(sql, tenant, company, run_id)
            .await
            .map_err(found)?;
        let (orders, order_total) = reads::orders(sql, tenant, company, run_id, limit, offset)
            .await
            .map_err(found)?;
        let messages = reads::messages(sql, tenant, company, run_id)
            .await
            .map_err(found)?;
        let lines = reads::lines(sql, tenant, company, run_id)
            .await
            .map_err(found)?;
        return Ok(json!({
            "run": summary_json(&run),
            "orders": orders.iter().map(order_json).collect::<Vec<_>>(),
            "order_total": order_total,
            "messages": messages.iter().map(|m| json!({"level": m.level,
                "item_ref": m.item_ref, "kind": m.kind, "message": m.message}))
                .collect::<Vec<_>>(),
            "lines": lines.iter().map(line_json).collect::<Vec<_>>(),
        }));
    }
    let (runs, total) = reads::runs(sql, tenant, company, limit, offset)
        .await
        .map_err(found)?;
    let policies = reads::policies(sql, tenant, company).await.map_err(found)?;
    Ok(json!({
        "runs": runs.iter().map(summary_json).collect::<Vec<_>>(),
        "total": total,
        "policies": policies.iter().map(|p| json!({"item_ref": p.item_ref,
            "source": p.source, "lead_time_days": p.lead_time_days,
            "lot_size": crate::quantity(p.lot_size),
            "minimum_order_quantity": crate::quantity(p.minimum_order_quantity),
            "safety_stock": crate::quantity(p.safety_stock),
            "from_company_id": p.from_company_id})).collect::<Vec<_>>(),
    }))
}

fn summary_json(run: &crate::RunSummary) -> Value {
    json!({"id": run.id, "run_number": run.run_number, "as_of": run.as_of,
        "horizon_days": run.horizon_days, "item_filter": run.item_filter,
        "items": run.items, "planned_orders": run.planned_orders,
        "messages": run.messages, "created_at": run.created_at, "input": run.input})
}
fn order_json(order: &crate::OrderRow) -> Value {
    json!({"id": order.id, "order_number": order.order_number,
        "item_ref": order.item_ref, "order_kind": order.order_kind,
        "quantity": crate::quantity(order.quantity), "need_date": order.need_date,
        "start_date": order.start_date, "lead_time_days": order.lead_time_days,
        "from_company_id": order.from_company_id, "status": order.status,
        "firmed_via": order.firmed_via, "released_ref": order.released_ref,
        "version": order.version})
}
fn line_json(line: &crate::LineRow) -> Value {
    json!({"level": line.level, "item_ref": line.item_ref, "source": line.source,
        "gross": crate::quantity(line.gross), "on_hand": crate::quantity(line.on_hand),
        "supply": crate::quantity(line.supply),
        "safety_stock": crate::quantity(line.safety_stock),
        "net": crate::quantity(line.net), "planned": crate::quantity(line.planned),
        "need_date": line.need_date, "start_date": line.start_date,
        "lead_time_days": line.lead_time_days})
}

// ------------------------------------------------------------------ writes

enum Write {
    Run,
    Firm,
    Cancel,
    PolicySet,
    PolicyRemove,
}
static RUN_WRITE: Write = Write::Run;
static FIRM_WRITE: Write = Write::Firm;
static CANCEL_WRITE: Write = Write::Cancel;
static POLICY_SET_WRITE: Write = Write::PolicySet;
static POLICY_REMOVE_WRITE: Write = Write::PolicyRemove;

fn preview_effect(self_: &Write, input: &Value) -> bilibi_agent_api::Result<Value> {
    Ok(match self_ {
        Write::Run => {
            let input = run_input(input)?;
            json!({"effect": "Plan this company's items and record a new MRP run.",
                "company_id": input.company_id, "as_of": input.as_of.to_string(),
                "horizon_days": input.horizon_days, "item_filter": input.item_filter})
        }
        Write::Firm => {
            json!({"effect": "Firm this planned order into a real order in its owning Domain, or record Planning's firming event when that Domain is not mounted.",
            "order_id": positive(input, "order_id")?, "version": positive(input, "version")?})
        }
        Write::Cancel => {
            json!({"effect": "Cancel this planned order. Nothing is created in another Domain.",
            "order_id": positive(input, "order_id")?, "version": positive(input, "version")?})
        }
        Write::PolicySet => {
            let policy = policy_input(input)?;
            json!({"effect": "Save this item's planning policy.", "item_ref": policy.item_ref})
        }
        Write::PolicyRemove => {
            json!({"effect": "Remove this item's planning policy; the run defaults apply again.",
            "item_ref": text(input, "item_ref")})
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
            let mrp = bound()?;
            let result: DbResult<Value> = match self {
                Self::Run => match run_input(input) {
                    Ok(run) => mrp.run_in(tx, scope, &run).await,
                    Err(error) => return Err(error),
                },
                Self::Firm => {
                    let company = company(input)?;
                    let id = positive(input, "order_id")?;
                    let version = positive(input, "version")?;
                    mrp.firm_in(tx, scope, company, id, version).await
                }
                Self::Cancel => {
                    let company = company(input)?;
                    let id = positive(input, "order_id")?;
                    let version = positive(input, "version")?;
                    mrp.cancel_in(tx, scope, company, id, version).await
                }
                Self::PolicySet => match policy_input(input) {
                    Ok(policy) => mrp.set_policy_in(tx, scope, &policy).await,
                    Err(error) => return Err(error),
                },
                Self::PolicyRemove => {
                    let company = company(input)?;
                    let item = text(input, "item_ref");
                    if item.is_empty() {
                        return Err(bilibi_agent_api::invalid("item_ref", "Choose an item."));
                    }
                    mrp.remove_policy_in(tx, scope, company, &item).await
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
fn run_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","as_of"],
        "properties":{
            "company_id":company_schema(),
            "as_of":{"type":"string","maxLength":10,"description":"Planning date, YYYY-MM-DD."},
            "horizon_days":{"type":"integer","minimum":0,"maximum":3650,"description":"Demand is dated at the end of this horizon. Default 30."},
            "item_filter":{"type":"string","maxLength":100,"description":"Plan only this item's independent demand; its components still explode."},
            "default_lead_time_days":{"type":"integer","minimum":0,"maximum":3650},
            "default_lot_size":{"type":"string","maxLength":30,"description":"Round planned quantities up to this multiple; 0 is lot for lot."},
            "default_minimum_order_quantity":{"type":"string","maxLength":30},
            "default_safety_stock":{"type":"string","maxLength":30}}})
}
fn list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],
        "properties":{"company_id":company_schema(),
            "limit":{"type":"integer","minimum":1,"maximum":crate::MAX_LIMIT},
            "offset":{"type":"integer","minimum":0}}})
}
fn get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","run_id"],
        "properties":{"company_id":company_schema(),
            "run_id":{"type":"integer","minimum":1},
            "limit":{"type":"integer","minimum":1,"maximum":crate::MAX_LIMIT},
            "offset":{"type":"integer","minimum":0}}})
}
fn order_schema() -> Value {
    json!({"type":"object","additionalProperties":false,
        "required":["company_id","order_id","version"],
        "properties":{"company_id":company_schema(),
            "order_id":{"type":"integer","minimum":1},
            "version":{"type":"integer","minimum":1,"description":"The version you read; a changed order is refused."}}})
}
fn policy_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","item_ref"],
        "properties":{"company_id":company_schema(),
            "item_ref":{"type":"string","maxLength":100},
            "source":{"type":"string","enum":["auto","make","buy","transfer"]},
            "lead_time_days":{"type":"integer","minimum":0,"maximum":3650},
            "lot_size":{"type":"string","maxLength":30},
            "minimum_order_quantity":{"type":"string","maxLength":30},
            "safety_stock":{"type":"string","maxLength":30},
            "from_company_id":{"type":"integer","minimum":1,"description":"Required when source is transfer."}}})
}
fn remove_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","item_ref"],
        "properties":{"company_id":company_schema(),
            "item_ref":{"type":"string","maxLength":100}}})
}
fn record_output() -> Value {
    json!({"type":"object"})
}

inventory::submit! {
    Contribution::new(DEFINITIONS, "planning/mrp.operations", Provenance {
        module: MODULE, source: file!(), line: line!(),
    }, &Definitions {
        operations: &[
            Operation { key: RUN_LIST, title: "List MRP runs", summary: "This company's recorded MRP runs, newest first, with its item policies.",
                keywords: &["mrp", "planning", "run", "material requirements"], capability: VIEW,
                input: list_schema, output: record_output, handler: Handler::Read(&RUNS_READ),
                channels: Channels::Every, step_up: &[] },
            Operation { key: RUN_GET, title: "Read an MRP run", summary: "One run's inputs and counts, its planned orders, messages and item calculations.",
                keywords: &["mrp", "planning", "run", "planned orders"], capability: VIEW,
                input: get_schema, output: record_output, handler: Handler::Read(&RUN_READ),
                channels: Channels::Every, step_up: &[] },
            Operation { key: RUN_CREATE, title: "Run MRP", summary: "Explode demand through multi-level BOMs, net on hand and open supply, and record planned batch, purchase and transfer orders.",
                keywords: &["mrp", "planning", "explode", "bom", "planned order"], capability: RUN,
                input: run_schema, output: record_output, handler: Handler::SafeWrite(&RUN_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: ORDER_FIRM, title: "Firm a planned order", summary: "Turn a planned order into a real one through its owning Domain's port, or record Planning's firming event when that Domain is not mounted.",
                keywords: &["mrp", "planning", "firm", "release", "planned order"], capability: FIRM,
                input: order_schema, output: record_output, handler: Handler::SafeWrite(&FIRM_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: ORDER_CANCEL, title: "Cancel a planned order", summary: "Drop a planned order nothing has been created for yet.",
                keywords: &["mrp", "planning", "cancel", "planned order"], capability: CANCEL,
                input: order_schema, output: record_output, handler: Handler::SafeWrite(&CANCEL_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: POLICY_SET, title: "Set an item's MRP policy", summary: "Save an item's source, lead time, lot size, minimum and safety stock for this company.",
                keywords: &["mrp", "planning", "lead time", "lot size", "safety stock"], capability: RUN,
                input: policy_schema, output: record_output, handler: Handler::SafeWrite(&POLICY_SET_WRITE),
                channels: Channels::Every, step_up: &[] },
            Operation { key: POLICY_REMOVE, title: "Remove an item's MRP policy", summary: "Return an item to the run defaults.",
                keywords: &["mrp", "planning", "policy"], capability: RUN,
                input: remove_schema, output: record_output, handler: Handler::SafeWrite(&POLICY_REMOVE_WRITE),
                channels: Channels::Every, step_up: &[] },
        ],
        guides: &[Guide { key: "planning.mrp", title: "Material requirements planning",
            summary: "How a run explodes BOMs and how to firm what it plans.",
            keywords: &["mrp", "planning", "bom", "lead time", "planned order"], capability: VIEW,
            body: "An MRP run reads only Planning's own projections: open sales demand, open purchase and transfer supply, on-hand stock and the BOM. It plans items top-down by BOM level. At each item it adds safety stock, subtracts on hand and open supply, applies the item's lot size and minimum, and offsets the start date by its lead time. A make item explodes its BOM lines into the next level; when no BOM is projected for it the run says so in its messages and plans no components, rather than treating it as having none. A run is recorded with its inputs, horizon, item calculations, messages and planned orders; the same inputs and projections give the same plan again. Read runs with planning.mrp.run.list and one with planning.mrp.run.get. Firm a planned order with planning.mrp.planned_order.firm: when the owning Domain is mounted its port creates the real order, otherwise Planning records planning/mrp.planned_order_firmed for it to read. Cancel with planning.mrp.planned_order.cancel. Item policy (source, lead time, lot size, minimum, safety stock) is set with planning.mrp.policy.set." }],
    })
}
