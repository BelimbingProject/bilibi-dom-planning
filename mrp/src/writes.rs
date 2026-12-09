//! MRP writes, all inside the caller's `MutationBoundary` transaction.
//!
//! Every write first re-proves the company and the capability on that
//! transaction (never on an earlier read), keeps its tenant predicate, and
//! returns every affected record as a `Change`. Firming an order also asks the
//! owning Domain through its port when one is mounted, or records Planning's
//! own event when none is; the order update and that ask commit together.
use crate::engine::Plan;
use crate::inputs::RunInput;
use crate::{CANCEL, FIRM, FIRMED_EVENT, RUN, VIEW};
use bilibi_database::{Change, Error, MutationTransaction, Result};
use bilibi_events::{Events, NewEvent};
use bilibi_ports::{PortError, Ports};
use bilibi_tenancy::Scope;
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

pub struct PolicyInput {
    pub company_id: i64,
    pub item_ref: String,
    pub source: String,
    pub lead_time_days: i32,
    pub lot_size: Decimal,
    pub minimum_order_quantity: Decimal,
    pub safety_stock: Decimal,
    pub from_company_id: Option<i64>,
}

pub async fn save_run(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    input: &RunInput,
    plan: &Plan,
) -> Result<Value> {
    prove(tx, scope, input.company_id, RUN).await?;
    let tenant = scope.tenant();
    let company = input.company_id;
    let created_by = scope.user();
    let input_json = input.to_json();
    let as_of = input.as_of.to_string();
    let horizon = input.horizon_days;
    let filter = input.item_filter.clone();
    let lines = plan.lines.clone();
    let messages = plan.messages.clone();
    let items = i32::try_from(plan.lines.len()).unwrap_or(i32::MAX);
    let planned = i32::try_from(
        plan.lines
            .iter()
            .filter(|line| line.order.is_some())
            .count(),
    )
    .unwrap_or(i32::MAX);
    let message_count = i32::try_from(plan.messages.len()).unwrap_or(i32::MAX);
    let (run_id, run_number, order_count) = tx
        .mutate(|sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "WITH n AS (SELECT nextval('planning_mrp_runs_id_seq') AS id) \
                         INSERT INTO planning_mrp_runs \
                           (id, tenant_id, company_id, run_number, as_of, horizon_days, \
                            item_filter, input, items, planned_orders, messages, created_by) \
                         SELECT id, $1, $2, 'MRP-'||id, $3::text::date, $4, $5, $6, $7, $8, $9, $10 \
                         FROM n RETURNING id, run_number",
                        &[
                            &tenant, &company, &as_of, &horizon, &filter, &input_json, &items,
                            &planned, &message_count, &created_by,
                        ],
                    )
                    .await?;
                let run_id: i64 = row.get(0);
                let run_number: String = row.get(1);
                let mut changes = vec![Change {
                    kind: "planning/mrp.run".into(),
                    id: run_id,
                    old: Value::Null,
                    new: json!({"run_number": run_number, "company_id": company,
                        "as_of": as_of, "horizon_days": horizon, "items": items,
                        "planned_orders": planned, "messages": message_count}),
                }];
                let mut order_index = 0i64;
                for line in &lines {
                    sql.execute(
                        "INSERT INTO planning_mrp_run_lines \
                         (tenant_id, company_id, run_id, level, item_ref, source, \
                          gross_quantity, on_hand_quantity, supply_quantity, safety_stock, \
                          net_quantity, planned_quantity, need_date, start_date, lead_time_days) \
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13::text::date,$14::text::date,$15)",
                        &[
                            &tenant, &company, &run_id, &line.level, &line.item_ref,
                            &line.source.as_str(), &line.gross, &line.on_hand, &line.supply,
                            &line.safety_stock, &line.net, &line.planned,
                            &line.order.as_ref().map(|order| order.need_date.to_string()),
                            &line.order.as_ref().map(|order| order.start_date.to_string()),
                            &line.order.as_ref().map(|order| order.lead_time_days),
                        ],
                    )
                    .await?;
                    let Some(order) = &line.order else { continue };
                    order_index += 1;
                    let order_number = format!("PL-{run_id}-{order_index:04}");
                    let row = sql
                        .query_one(
                            "INSERT INTO planning_mrp_planned_orders \
                             (tenant_id, company_id, run_id, order_number, item_ref, order_kind, \
                              quantity, need_date, start_date, lead_time_days, from_company_id) \
                             VALUES ($1,$2,$3,$4,$5,$6,$7,$8::text::date,$9::text::date,$10,$11) \
                             RETURNING id",
                            &[
                                &tenant, &company, &run_id, &order_number, &order.item_ref,
                                &order.kind, &order.quantity, &order.need_date.to_string(),
                                &order.start_date.to_string(), &order.lead_time_days,
                                &order.from_company_id,
                            ],
                        )
                        .await?;
                    let order_id: i64 = row.get(0);
                    changes.push(Change {
                        kind: "planning/mrp.planned_order".into(),
                        id: order_id,
                        old: Value::Null,
                        new: json!({"order_number": order_number, "item_ref": order.item_ref,
                            "order_kind": order.kind, "quantity": order.quantity.normalize().to_string(),
                            "need_date": order.need_date.to_string(),
                            "start_date": order.start_date.to_string(),
                            "lead_time_days": order.lead_time_days,
                            "from_company_id": order.from_company_id, "status": "planned"}),
                    });
                }
                for message in &messages {
                    sql.execute(
                        "INSERT INTO planning_mrp_messages \
                         (tenant_id, company_id, run_id, level, item_ref, kind, message) \
                         VALUES ($1,$2,$3,$4,$5,$6,$7)",
                        &[
                            &tenant, &company, &run_id, &message.level, &message.item_ref,
                            &message.kind, &message.text,
                        ],
                    )
                    .await?;
                }
                Ok(((run_id, run_number, order_index), changes))
            })
        })
        .await?;
    Ok(json!({"run_id": run_id, "run_number": run_number, "planned_orders": order_count}))
}

pub async fn set_policy(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    policy: &PolicyInput,
) -> Result<Value> {
    prove(tx, scope, policy.company_id, RUN).await?;
    if policy.item_ref.is_empty() || policy.item_ref.chars().count() > 100 {
        return Err(Error::Invalid);
    }
    if !matches!(policy.source.as_str(), "auto" | "make" | "buy" | "transfer")
        || (policy.source == "transfer" && policy.from_company_id.is_none())
    {
        return Err(Error::Invalid);
    }
    if policy.lead_time_days < 0
        || policy.lead_time_days > 3650
        || policy.lot_size < Decimal::ZERO
        || policy.minimum_order_quantity < Decimal::ZERO
        || policy.safety_stock < Decimal::ZERO
    {
        return Err(Error::Invalid);
    }
    if let Some(from) = policy.from_company_id {
        bilibi_company::require_live(tx.sql(), scope, from).await?;
        if from == policy.company_id {
            return Err(Error::Invalid);
        }
    }
    let tenant = scope.tenant();
    let company = policy.company_id;
    let item = policy.item_ref.clone();
    let source = policy.source.clone();
    let lead = policy.lead_time_days;
    let lot = policy.lot_size;
    let minimum = policy.minimum_order_quantity;
    let safety = policy.safety_stock;
    let from = policy.from_company_id;
    tx.mutate(|sql| {
        Box::pin(async move {
            let old = sql
                .query_opt(
                    "SELECT id FROM planning_mrp_policies \
                     WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3",
                    &[&tenant, &company, &item],
                )
                .await?;
            let row = sql
                .query_one(
                    "INSERT INTO planning_mrp_policies \
                     (tenant_id, company_id, item_ref, source, lead_time_days, lot_size, \
                      minimum_order_quantity, safety_stock, from_company_id) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) \
                     ON CONFLICT (tenant_id, company_id, item_ref) DO UPDATE SET \
                       source=EXCLUDED.source, lead_time_days=EXCLUDED.lead_time_days, \
                       lot_size=EXCLUDED.lot_size, \
                       minimum_order_quantity=EXCLUDED.minimum_order_quantity, \
                       safety_stock=EXCLUDED.safety_stock, \
                       from_company_id=EXCLUDED.from_company_id, updated_at=now() \
                     RETURNING id",
                    &[
                        &tenant, &company, &item, &source, &lead, &lot, &minimum, &safety, &from,
                    ],
                )
                .await?;
            let id: i64 = row.get(0);
            let new = json!({"item_ref": item, "source": source, "lead_time_days": lead,
                "lot_size": lot.normalize().to_string(),
                "minimum_order_quantity": minimum.normalize().to_string(),
                "safety_stock": safety.normalize().to_string(), "from_company_id": from});
            Ok((
                new.clone(),
                vec![Change {
                    kind: "planning/mrp.policy".into(),
                    id,
                    old: old
                        .map(|_| json!({"item_ref": item}))
                        .unwrap_or(Value::Null),
                    new,
                }],
            ))
        })
    })
    .await
}

pub async fn remove_policy(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    item_ref: &str,
) -> Result<Value> {
    prove(tx, scope, company, RUN).await?;
    let tenant = scope.tenant();
    let item = item_ref.to_owned();
    tx.mutate(|sql| {
        Box::pin(async move {
            let row = sql
                .query_opt(
                    "DELETE FROM planning_mrp_policies \
                     WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3 RETURNING id",
                    &[&tenant, &company, &item],
                )
                .await?
                .ok_or(Error::NotFound)?;
            let id: i64 = row.get(0);
            Ok((
                json!({"item_ref": item, "removed": true}),
                vec![Change {
                    kind: "planning/mrp.policy".into(),
                    id,
                    old: json!({"item_ref": item}),
                    new: Value::Null,
                }],
            ))
        })
    })
    .await
}

#[derive(Clone, Debug)]
pub struct OrderLock {
    id: i64,
    order_number: String,
    item_ref: String,
    order_kind: String,
    quantity: Decimal,
    need_date: String,
    start_date: String,
    from_company_id: Option<i64>,
    status: String,
    version: i64,
}

const ORDER_LOCK: &str = "SELECT id, order_number, item_ref, order_kind, quantity, \
    need_date::text, start_date::text, from_company_id, status, version \
    FROM planning_mrp_planned_orders \
    WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE";

async fn lock_order(
    tx: &MutationTransaction<'_>,
    tenant: i64,
    company: i64,
    id: i64,
    version: i64,
) -> Result<OrderLock> {
    let row = tx
        .sql()
        .query_opt(ORDER_LOCK, &[&tenant, &company, &id])
        .await?
        .ok_or(Error::NotFound)?;
    let order = OrderLock {
        id: row.get(0),
        order_number: row.get(1),
        item_ref: row.get(2),
        order_kind: row.get(3),
        quantity: row.get(4),
        need_date: row.get(5),
        start_date: row.get(6),
        from_company_id: row.get(7),
        status: row.get(8),
        version: row.get(9),
    };
    if order.status != "planned" {
        return Err(Error::Conflict);
    }
    if order.version != version {
        return Err(Error::Conflict);
    }
    Ok(order)
}

/// The port Planning asks, by order kind. A mounted owning Domain answers it;
/// otherwise Planning records [`FIRMED_EVENT`].
fn port_for(kind: &str) -> &'static str {
    match kind {
        "batch" => "factory/production.planned_order",
        "transfer" => "supply_chain/warehouse.planned_transfer",
        _ => "supply_chain/purchasing.planned_order",
    }
}

/// The reference an owning Domain's answer gives, when it is usable.
fn released_ref(answer: &Value) -> Option<String> {
    for key in ["reference", "order_number"] {
        if let Some(value) = answer.get(key).and_then(Value::as_str) {
            if !value.is_empty() && value.chars().count() <= 120 {
                return Some(value.to_owned());
            }
        }
    }
    answer
        .get("id")
        .and_then(Value::as_i64)
        .map(|id| id.to_string())
}

pub async fn firm(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    ports: &Ports,
    events: &Events,
    company: i64,
    id: i64,
    version: i64,
) -> Result<Value> {
    prove(tx, scope, company, FIRM).await?;
    let tenant = scope.tenant();
    let order = lock_order(tx, tenant, company, id, version).await?;
    let port = port_for(&order.order_kind);
    let request = json!({
        "company_id": company,
        "planned_order_id": order.id,
        "order_number": order.order_number,
        "item_ref": order.item_ref,
        "order_kind": order.order_kind,
        "quantity": order.quantity.normalize().to_string(),
        "need_date": order.need_date,
        "start_date": order.start_date,
        "from_company_id": order.from_company_id,
    });
    let (via, released_ref) = if ports.available(port) {
        match ports.call::<_, Value>(&*tx, scope, port, &request).await {
            Ok(answer) => ("port", released_ref(&answer)),
            Err(PortError::Refused(error)) => return Err(error),
            Err(PortError::Unavailable(_)) => return Err(Error::Internal),
            Err(PortError::Shape { .. }) => return Err(Error::Internal),
        }
    } else {
        events
            .record(
                tx,
                NewEvent {
                    name: FIRMED_EVENT,
                    subject: &format!("planned_order:{}", order.id),
                    key: &format!("firm:{}:v{}", order.id, order.version),
                    payload: request,
                },
            )
            .await?;
        ("event", None)
    };
    let released = released_ref.clone();
    tx.mutate(|sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE planning_mrp_planned_orders SET status='firmed', firmed_via=$4, \
                       released_ref=$5, version=version+1, updated_at=now() \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status='planned' \
                       AND version=$6 RETURNING version",
                    &[&tenant, &company, &id, &via, &released, &version],
                )
                .await?;
            let next: i64 = row.get(0);
            Ok((
                json!({"id": id, "status": "firmed", "firmed_via": via,
                    "released_ref": released, "version": next}),
                vec![Change {
                    kind: "planning/mrp.planned_order".into(),
                    id,
                    old: json!({"status": "planned", "version": version}),
                    new: json!({"status": "firmed", "firmed_via": via,
                        "released_ref": released, "version": next}),
                }],
            ))
        })
    })
    .await
}

pub async fn cancel(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    id: i64,
    version: i64,
) -> Result<Value> {
    prove(tx, scope, company, CANCEL).await?;
    let tenant = scope.tenant();
    let order = lock_order(tx, tenant, company, id, version).await?;
    tx.mutate(|sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE planning_mrp_planned_orders SET status='cancelled', \
                       version=version+1, updated_at=now() \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND status='planned' \
                       AND version=$4 RETURNING version",
                    &[&tenant, &company, &id, &version],
                )
                .await?;
            let next: i64 = row.get(0);
            Ok((
                json!({"id": id, "status": "cancelled", "version": next}),
                vec![Change {
                    kind: "planning/mrp.planned_order".into(),
                    id,
                    old: json!({"status": order.status, "version": order.version}),
                    new: json!({"status": "cancelled", "version": next}),
                }],
            ))
        })
    })
    .await
}

/// The read capability is re-exported for the page's own checks.
pub(crate) const _VIEW: &str = VIEW;
