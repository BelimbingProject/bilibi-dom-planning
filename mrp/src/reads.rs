//! MRP reads. Every query is tenant- and company-scoped; the caller has
//! already proved the company and the capability it needs.
use bilibi_database::{Error, Result};
use rust_decimal::Decimal;
use serde_json::Value;
use tokio_postgres::GenericClient;

#[derive(Clone, Debug)]
pub struct RunSummary {
    pub id: i64,
    pub run_number: String,
    pub as_of: String,
    pub horizon_days: i32,
    pub item_filter: String,
    pub items: i64,
    pub planned_orders: i64,
    pub messages: i64,
    pub created_at: String,
    pub input: Value,
}

#[derive(Clone, Debug)]
pub struct OrderRow {
    pub id: i64,
    pub order_number: String,
    pub item_ref: String,
    pub order_kind: String,
    pub quantity: Decimal,
    pub need_date: String,
    pub start_date: String,
    pub lead_time_days: i32,
    pub from_company_id: Option<i64>,
    pub status: String,
    pub firmed_via: Option<String>,
    pub released_ref: Option<String>,
    pub version: i64,
}

#[derive(Clone, Debug)]
pub struct LineRow {
    pub level: i32,
    pub item_ref: String,
    pub source: String,
    pub gross: Decimal,
    pub on_hand: Decimal,
    pub supply: Decimal,
    pub safety_stock: Decimal,
    pub net: Decimal,
    pub planned: Decimal,
    pub need_date: Option<String>,
    pub start_date: Option<String>,
    pub lead_time_days: Option<i32>,
}

#[derive(Clone, Debug)]
pub struct MessageRow {
    pub level: i32,
    pub item_ref: String,
    pub kind: String,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct PolicyRow {
    pub item_ref: String,
    pub source: String,
    pub lead_time_days: i32,
    pub lot_size: Decimal,
    pub minimum_order_quantity: Decimal,
    pub safety_stock: Decimal,
    pub from_company_id: Option<i64>,
}

pub async fn runs(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    limit: i64,
    offset: i64,
) -> Result<(Vec<RunSummary>, i64)> {
    let total: i64 = client
        .query_one(
            "SELECT count(*) FROM planning_mrp_runs WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?
        .get(0);
    let rows = client
        .query(
            "SELECT id, run_number, as_of::text, horizon_days, item_filter, items::bigint, \
                    planned_orders::bigint, messages::bigint, \
                    to_char(created_at, 'YYYY-MM-DD HH24:MI'), input \
             FROM planning_mrp_runs WHERE tenant_id=$1 AND company_id=$2 \
             ORDER BY id DESC LIMIT $3 OFFSET $4",
            &[&tenant, &company, &limit, &offset],
        )
        .await?;
    Ok((rows.into_iter().map(summary).collect(), total))
}

pub async fn run(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<RunSummary> {
    client
        .query_opt(
            "SELECT id, run_number, as_of::text, horizon_days, item_filter, items::bigint, \
                    planned_orders::bigint, messages::bigint, \
                    to_char(created_at, 'YYYY-MM-DD HH24:MI'), input \
             FROM planning_mrp_runs WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company, &id],
        )
        .await?
        .map(summary)
        .ok_or(Error::NotFound)
}

fn summary(row: tokio_postgres::Row) -> RunSummary {
    RunSummary {
        id: row.get(0),
        run_number: row.get(1),
        as_of: row.get(2),
        horizon_days: row.get(3),
        item_filter: row.get(4),
        items: row.get(5),
        planned_orders: row.get(6),
        messages: row.get(7),
        created_at: row.get(8),
        input: row.get(9),
    }
}

pub async fn orders(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    run_id: i64,
    limit: i64,
    offset: i64,
) -> Result<(Vec<OrderRow>, i64)> {
    let total: i64 = client
        .query_one(
            "SELECT count(*) FROM planning_mrp_planned_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3",
            &[&tenant, &company, &run_id],
        )
        .await?
        .get(0);
    let rows = client
        .query(
            "SELECT id, order_number, item_ref, order_kind, quantity, need_date::text, \
                    start_date::text, lead_time_days, from_company_id, status, firmed_via, \
                    released_ref, version \
             FROM planning_mrp_planned_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3 \
             ORDER BY id LIMIT $4 OFFSET $5",
            &[&tenant, &company, &run_id, &limit, &offset],
        )
        .await?;
    Ok((
        rows.into_iter()
            .map(|row| OrderRow {
                id: row.get(0),
                order_number: row.get(1),
                item_ref: row.get(2),
                order_kind: row.get(3),
                quantity: row.get(4),
                need_date: row.get(5),
                start_date: row.get(6),
                lead_time_days: row.get(7),
                from_company_id: row.get(8),
                status: row.get(9),
                firmed_via: row.get(10),
                released_ref: row.get(11),
                version: row.get(12),
            })
            .collect(),
        total,
    ))
}

pub async fn lines(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    run_id: i64,
) -> Result<Vec<LineRow>> {
    Ok(client
        .query(
            "SELECT level, item_ref, source, gross_quantity, on_hand_quantity, supply_quantity, \
                    safety_stock, net_quantity, planned_quantity, need_date::text, \
                    start_date::text, lead_time_days \
             FROM planning_mrp_run_lines WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3 \
             ORDER BY level, item_ref",
            &[&tenant, &company, &run_id],
        )
        .await?
        .into_iter()
        .map(|row| LineRow {
            level: row.get(0),
            item_ref: row.get(1),
            source: row.get(2),
            gross: row.get(3),
            on_hand: row.get(4),
            supply: row.get(5),
            safety_stock: row.get(6),
            net: row.get(7),
            planned: row.get(8),
            need_date: row.get(9),
            start_date: row.get(10),
            lead_time_days: row.get(11),
        })
        .collect())
}

pub async fn messages(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    run_id: i64,
) -> Result<Vec<MessageRow>> {
    Ok(client
        .query(
            "SELECT level, item_ref, kind, message FROM planning_mrp_messages \
             WHERE tenant_id=$1 AND company_id=$2 AND run_id=$3 ORDER BY id",
            &[&tenant, &company, &run_id],
        )
        .await?
        .into_iter()
        .map(|row| MessageRow {
            level: row.get(0),
            item_ref: row.get(1),
            kind: row.get(2),
            message: row.get(3),
        })
        .collect())
}

pub async fn policies(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Vec<PolicyRow>> {
    Ok(client
        .query(
            "SELECT item_ref, source, lead_time_days, lot_size, minimum_order_quantity, \
                    safety_stock, from_company_id \
             FROM planning_mrp_policies WHERE tenant_id=$1 AND company_id=$2 ORDER BY item_ref",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .map(|row| PolicyRow {
            item_ref: row.get(0),
            source: row.get(1),
            lead_time_days: row.get(2),
            lot_size: row.get(3),
            minimum_order_quantity: row.get(4),
            safety_stock: row.get(5),
            from_company_id: row.get(6),
        })
        .collect())
}

pub async fn order(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<OrderRow> {
    let row = client
        .query_opt(
            "SELECT id, order_number, item_ref, order_kind, quantity, need_date::text, \
                    start_date::text, lead_time_days, from_company_id, status, firmed_via, \
                    released_ref, version \
             FROM planning_mrp_planned_orders \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company, &id],
        )
        .await?
        .ok_or(Error::NotFound)?;
    Ok(OrderRow {
        id: row.get(0),
        order_number: row.get(1),
        item_ref: row.get(2),
        order_kind: row.get(3),
        quantity: row.get(4),
        need_date: row.get(5),
        start_date: row.get(6),
        lead_time_days: row.get(7),
        from_company_id: row.get(8),
        status: row.get(9),
        firmed_via: row.get(10),
        released_ref: row.get(11),
        version: row.get(12),
    })
}

pub async fn policy(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    item_ref: &str,
) -> Result<Option<PolicyRow>> {
    Ok(client
        .query_opt(
            "SELECT item_ref, source, lead_time_days, lot_size, minimum_order_quantity, \
                    safety_stock, from_company_id \
             FROM planning_mrp_policies \
             WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3",
            &[&tenant, &company, &item_ref],
        )
        .await?
        .map(|row| PolicyRow {
            item_ref: row.get(0),
            source: row.get(1),
            lead_time_days: row.get(2),
            lot_size: row.get(3),
            minimum_order_quantity: row.get(4),
            safety_stock: row.get(5),
            from_company_id: row.get(6),
        }))
}
