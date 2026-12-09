//! The reviewed Planning operations: two reads shared by the page and agents,
//! and the rebuild that folds the inbox again. No page-only write path.
use crate::{
    authorize, project, records, ItemSummary, DEFAULT_LIMIT, MAX_LIMIT, MODULE, REBUILD, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Change, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const ITEM_LIST: &str = "planning.projections.item.list";
pub(crate) const ITEM_GET: &str = "planning.projections.item.get";
pub(crate) const REBUILD_OP: &str = "planning.projections.rebuild";

fn company(input: &Value) -> std::result::Result<i64, bilibi_agent_api::Error> {
    input
        .get("company_id")
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| bilibi_agent_api::invalid("company_id", "Choose the company to read."))
}

fn list_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id"],
        "properties":{"company_id":{"type":"integer","minimum":1},
            "search":{"type":"string","maxLength":100},
            "limit":{"type":"integer","minimum":1,"maximum":MAX_LIMIT},
            "offset":{"type":"integer","minimum":0}}})
}

fn get_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["company_id","item_ref"],
        "properties":{"company_id":{"type":"integer","minimum":1},
            "item_ref":{"type":"string","maxLength":100}}})
}

fn rebuild_schema() -> Value {
    json!({"type":"object","additionalProperties":false,"properties":{}})
}

fn list_output() -> Value {
    json!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object"}},
        "unassigned_supply":{"type":"object"},
        "skipped_events":{"type":"integer"}}})
}

fn record_output() -> Value {
    json!({"type":"object"})
}

struct ItemList;
struct ItemRead;
struct Rebuild;
static ITEM_LIST_HANDLER: ItemList = ItemList;
static ITEM_READ_HANDLER: ItemRead = ItemRead;
static REBUILD_HANDLER: Rebuild = Rebuild;

impl ReadHandler for ItemList {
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
            authorize(client, scope, company)
                .await
                .map_err(Error::from)?;
            let search = input.get("search").and_then(Value::as_str).unwrap_or("");
            let limit = input
                .get("limit")
                .and_then(Value::as_i64)
                .unwrap_or(DEFAULT_LIMIT);
            let offset = input.get("offset").and_then(Value::as_i64).unwrap_or(0);
            let (items, unassigned, skipped) = if let Some(tx) = client.transaction() {
                (
                    records::items(tx, scope.tenant(), company, search, limit, offset)
                        .await
                        .map_err(Error::from)?,
                    records::unassigned_supply(tx, scope.tenant(), company)
                        .await
                        .map_err(Error::from)?,
                    records::skipped_events(tx, scope.tenant())
                        .await
                        .map_err(Error::from)?,
                )
            } else {
                let sql = client.sql_client().await.map_err(Error::from)?;
                (
                    records::items(sql, scope.tenant(), company, search, limit, offset)
                        .await
                        .map_err(Error::from)?,
                    records::unassigned_supply(sql, scope.tenant(), company)
                        .await
                        .map_err(Error::from)?,
                    records::skipped_events(sql, scope.tenant())
                        .await
                        .map_err(Error::from)?,
                )
            };
            Ok(json!({
                "items": items.iter().map(ItemSummary::to_json).collect::<Vec<_>>(),
                "unassigned_supply": unassigned,
                "skipped_events": skipped,
            })
            .into())
        })
    }
}

impl ReadHandler for ItemRead {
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
            let item_ref = input
                .get("item_ref")
                .and_then(Value::as_str)
                .ok_or_else(|| bilibi_agent_api::invalid("item_ref", "Choose an item."))?;
            authorize(client, scope, company)
                .await
                .map_err(Error::from)?;
            let detail = if let Some(tx) = client.transaction() {
                records::item(tx, scope.tenant(), company, item_ref, DEFAULT_LIMIT, 0).await
            } else {
                let sql = client.sql_client().await.map_err(Error::from)?;
                records::item(sql, scope.tenant(), company, item_ref, DEFAULT_LIMIT, 0).await
            }
            .map_err(Error::from)?;
            Ok(detail.to_json().into())
        })
    }
}

impl WriteHandler for Rebuild {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn requires_work_company(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        _client: &'a dyn OperationClient,
        _scope: &'a Scope,
        _input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            Ok(json!({"effect":"Clear the Planning projections and fold the kept events again in recording order."}).into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        _input: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let tenant = scope.tenant();
            let result = tx
                .mutate(|sql| {
                    Box::pin(async move {
                        for table in [
                            "planning_projections_bom",
                            "planning_projections_routing",
                            "planning_projections_stock",
                            "planning_projections_supply",
                            "planning_projections_fulfilment",
                            "planning_projections_demand",
                        ] {
                            sql.execute(
                                &format!("DELETE FROM {table} WHERE tenant_id=$1"),
                                &[&tenant],
                            )
                            .await?;
                        }
                        let (last, folded) = project::rebuild(sql, tenant).await?;
                        let row = sql
                            .query_one(
                                "INSERT INTO planning_projections_state \
                                 (tenant_id, last_event_id, folded_events, rebuilt_at, updated_at) \
                                 VALUES ($1,$2,$3,now(),now()) \
                                 ON CONFLICT (tenant_id) DO UPDATE SET \
                                   last_event_id=EXCLUDED.last_event_id, \
                                   folded_events=EXCLUDED.folded_events, \
                                   rebuilt_at=EXCLUDED.rebuilt_at, updated_at=now() \
                                 RETURNING last_event_id, folded_events",
                                &[&tenant, &last, &folded],
                            )
                            .await?;
                        let last: i64 = row.get(0);
                        let folded: i64 = row.get(1);
                        Ok((
                            json!({"last_event_id": last, "folded_events": folded}),
                            vec![Change {
                                kind: "planning/projections.state".into(),
                                id: 1,
                                old: json!({}),
                                new: json!({"last_event_id": last, "folded_events": folded}),
                            }],
                        ))
                    })
                })
                .await?;
            Ok(result.into())
        })
    }
}

const fn read_op(
    key: &'static str,
    title: &'static str,
    summary: &'static str,
    input: fn() -> Value,
    output: fn() -> Value,
    handler: &'static dyn ReadHandler,
) -> Operation {
    Operation {
        key,
        title,
        summary,
        keywords: &["planning", "projection", "mrp"],
        capability: VIEW,
        input,
        output,
        handler: Handler::Read(handler),
        channels: Channels::Every,
        step_up: &[],
    }
}

static OPERATIONS: &[Operation] = &[
    read_op(
        ITEM_LIST,
        "List projected items",
        "List items with projected demand, supply and on-hand stock.",
        list_schema,
        list_output,
        &ITEM_LIST_HANDLER,
    ),
    read_op(
        ITEM_GET,
        "Read a projected item",
        "Read one item's demand, supply, stock, BOM components and routing.",
        get_schema,
        record_output,
        &ITEM_READ_HANDLER,
    ),
    Operation {
        key: REBUILD_OP,
        title: "Rebuild planning projections",
        summary: "Clear the projections and fold every kept event again.",
        keywords: &["planning", "projection", "rebuild", "replay"],
        capability: REBUILD,
        input: rebuild_schema,
        output: record_output,
        handler: Handler::SafeWrite(&REBUILD_HANDLER),
        channels: Channels::Every,
        step_up: &[],
    },
];

static GUIDES: &[bilibi_agent_api::Guide] = &[bilibi_agent_api::Guide {
    key: "planning.projections.reading",
    title: "Planning projections",
    summary: "Demand, supply, stock and BOM facts copied from other Domains' events.",
    keywords: &["planning", "projection", "mrp"],
    capability: VIEW,
    body: "Planning keeps its own copy of Commerce sales demand, Supply Chain purchase and transfer supply, Factory stock movements and, once Factory publishes them, formula and routing lines. Read it with planning.projections.item.list and planning.projections.item.get for one company you can work in. Quantities are exact decimal strings; demand is open (ordered minus delivered plus returned), supply is open commitments, and on hand is the sum of the stock ledger. A purchase-order or receipt line with no item identity is reported under unassigned_supply. Rebuild with planning.projections.rebuild; it changes no source record and the result is the same as replaying every event.",
}];

inventory::submit! {
    Contribution::new(DEFINITIONS, "planning/projections.operations", Provenance {
        module: MODULE, source: file!(), line: line!(),
    }, &Definitions { operations: OPERATIONS, guides: GUIDES })
}
