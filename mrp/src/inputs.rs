//! Loading one run's snapshot from Planning's own projections.
//!
//! The MRP engine takes a [`Snapshot`], never SQL: this is the one place that
//! turns `planning/projections`' tables and Planning's policy table into it.
//! The BOM comes from the Planning BOM input (`planning_projections_bom`
//! today). Factory publishes no formula event yet, so that table can be empty;
//! the engine then reports "no BOM" for a make item instead of exploding a
//! silent zero.
use crate::engine::{BomLine, ItemQuantity, OrderSource, Policy, Snapshot};
use bilibi_database::{Error, Result};
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::collections::BTreeMap;
use tokio_postgres::GenericClient;

/// What a person asked one run to do. It is stored with the run verbatim.
#[derive(Clone, Debug)]
pub struct RunInput {
    pub company_id: i64,
    pub as_of: Date,
    pub horizon_days: i32,
    pub item_filter: String,
    pub default_lead_time_days: i32,
    pub default_lot_size: Decimal,
    pub default_minimum_order_quantity: Decimal,
    pub default_safety_stock: Decimal,
}

impl RunInput {
    pub fn defaults(&self) -> Policy {
        Policy {
            source: OrderSource::Auto,
            lead_time_days: self.default_lead_time_days,
            lot_size: self.default_lot_size,
            minimum_order_quantity: self.default_minimum_order_quantity,
            safety_stock: self.default_safety_stock,
            from_company_id: None,
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "company_id": self.company_id,
            "as_of": self.as_of.to_string(),
            "horizon_days": self.horizon_days,
            "item_filter": self.item_filter,
            "defaults": {
                "lead_time_days": self.default_lead_time_days,
                "lot_size": self.default_lot_size.normalize().to_string(),
                "minimum_order_quantity": self.default_minimum_order_quantity.normalize().to_string(),
                "safety_stock": self.default_safety_stock.normalize().to_string(),
            },
        })
    }
}

/// Reads everything the engine needs for one company inside the caller's
/// transaction.
pub async fn load(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    input: &RunInput,
) -> Result<Snapshot> {
    let company = input.company_id;
    let demand = quantities(
        client,
        "SELECT d.item_ref, sum(GREATEST(d.quantity - coalesce(f.delivered,0) + coalesce(f.returned,0), 0)) \
         FROM planning_projections_demand d \
         LEFT JOIN (SELECT order_id, order_line_number, \
                      sum(quantity) FILTER (WHERE source='delivery') AS delivered, \
                      sum(quantity) FILTER (WHERE source='return') AS returned \
                    FROM planning_projections_fulfilment WHERE tenant_id=$1 AND company_id=$2 \
                    GROUP BY 1,2) f ON f.order_id=d.source_id AND f.order_line_number=d.line_number \
         WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.status='confirmed' AND d.item_ref<>'' \
         GROUP BY d.item_ref",
        tenant,
        company,
    )
    .await?;
    let supply = quantities(
        client,
        "SELECT item_ref, GREATEST(sum(CASE \
             WHEN source='purchase_order' AND status IN ('approved','sent','partially_received') \
               THEN GREATEST(quantity - received_quantity, 0) \
             WHEN source='transfer_shipment' THEN quantity \
             WHEN source IN ('transfer_receipt','transfer_variance') THEN -quantity \
             ELSE 0 END), 0) \
         FROM planning_projections_supply \
         WHERE tenant_id=$1 AND company_id=$2 AND item_ref<>'' GROUP BY item_ref",
        tenant,
        company,
    )
    .await?;
    let stock = quantities(
        client,
        "SELECT item_ref, sum(quantity) FROM planning_projections_stock \
         WHERE tenant_id=$1 AND company_id=$2 GROUP BY item_ref",
        tenant,
        company,
    )
    .await?;
    let bom = client
        .query(
            "SELECT parent_item_ref, component_item_ref, quantity \
             FROM planning_projections_bom \
             WHERE tenant_id=$1 AND company_id=$2 ORDER BY parent_item_ref, line_number",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .map(|row| BomLine {
            parent_item_ref: row.get(0),
            component_item_ref: row.get(1),
            quantity: row.get(2),
        })
        .collect();
    let policies = client
        .query(
            "SELECT item_ref, source, lead_time_days, lot_size, minimum_order_quantity, \
                    safety_stock, from_company_id \
             FROM planning_mrp_policies WHERE tenant_id=$1 AND company_id=$2",
            &[&tenant, &company],
        )
        .await?
        .into_iter()
        .filter_map(|row| {
            let item: String = row.get(0);
            let source: String = row.get(1);
            Some((
                item,
                Policy {
                    source: OrderSource::parse(&source)?,
                    lead_time_days: row.get(2),
                    lot_size: row.get(3),
                    minimum_order_quantity: row.get(4),
                    safety_stock: row.get(5),
                    from_company_id: row.get(6),
                },
            ))
        })
        .collect::<BTreeMap<_, _>>();
    Ok(Snapshot {
        as_of: input.as_of,
        horizon_days: input.horizon_days,
        item_filter: input.item_filter.clone(),
        demand,
        supply,
        stock,
        bom,
        policies,
        defaults: input.defaults(),
    })
}

async fn quantities(
    client: &(impl GenericClient + Sync),
    sql: &str,
    tenant: i64,
    company: i64,
) -> Result<Vec<ItemQuantity>> {
    Ok(client
        .query(sql, &[&tenant, &company])
        .await?
        .into_iter()
        .map(|row| ItemQuantity {
            item_ref: row.get(0),
            quantity: row.get(1),
        })
        .collect())
}

/// Parses a stored `date` text (PostgreSQL's `YYYY-MM-DD`).
pub fn date(text: &str) -> Result<Date> {
    text.parse().map_err(|_| Error::Invalid)
}
