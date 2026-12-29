//! Planning's read model queries. Every read is tenant- and company-scoped;
//! the caller has already proved the company and the view capability.
use crate::MAX_LIMIT;
use bilibi_database::{Error, Result};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

#[derive(Clone, Debug)]
pub struct ItemSummary {
    pub item_ref: String,
    pub item_id: Option<i64>,
    pub description: String,
    pub unit: String,
    pub demand: Decimal,
    pub supply: Decimal,
    pub on_hand: Decimal,
    pub bom_components: i64,
}

#[derive(Clone, Debug)]
pub struct DemandLine {
    pub source_number: String,
    pub line_number: i32,
    pub description: String,
    pub unit: String,
    pub quantity: Decimal,
    pub delivered: Decimal,
    pub returned: Decimal,
    pub open: Decimal,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct SupplyLine {
    pub source: String,
    pub source_number: String,
    pub line_ref: String,
    pub item_ref: String,
    pub description: String,
    pub unit: String,
    pub quantity: Decimal,
    pub open: Decimal,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct StockLine {
    pub movement_ref: String,
    pub location_code: Option<String>,
    pub lot_code: Option<String>,
    pub movement_kind: String,
    pub quantity: Decimal,
    pub unit: String,
}

#[derive(Clone, Debug)]
pub struct BomLine {
    pub parent_item_ref: String,
    pub component_item_ref: String,
    pub line_number: i32,
    pub quantity: Decimal,
    pub unit: String,
    pub revision: i64,
}

#[derive(Clone, Debug)]
pub struct RoutingLine {
    pub operation_number: i32,
    pub operation_name: String,
    pub work_centre_ref: String,
    pub setup_minutes: Decimal,
    pub run_minutes: Decimal,
    pub revision: i64,
}

#[derive(Clone, Debug)]
pub struct ItemDetail {
    pub summary: ItemSummary,
    pub demand_lines: Vec<DemandLine>,
    pub supply_lines: Vec<SupplyLine>,
    pub stock_lines: Vec<StockLine>,
    pub stock_total: i64,
    pub bom_lines: Vec<BomLine>,
    pub routing_lines: Vec<RoutingLine>,
}

impl ItemSummary {
    pub fn to_json(&self) -> Value {
        json!({
            "item_ref": self.item_ref, "item_id": self.item_id,
            "description": self.description, "unit": self.unit,
            "demand_quantity": self.demand.normalize().to_string(),
            "supply_quantity": self.supply.normalize().to_string(),
            "on_hand_quantity": self.on_hand.normalize().to_string(),
            "bom_components": self.bom_components,
        })
    }
}

impl DemandLine {
    fn to_json(&self) -> Value {
        json!({"source_number": self.source_number, "line_number": self.line_number,
            "description": self.description, "unit": self.unit,
            "quantity": self.quantity.normalize().to_string(), "delivered": self.delivered.normalize().to_string(),
            "returned": self.returned.normalize().to_string(), "open": self.open.normalize().to_string(),
            "status": self.status})
    }
}
impl SupplyLine {
    fn to_json(&self) -> Value {
        json!({"source": self.source, "source_number": self.source_number,
            "line_ref": self.line_ref, "item_ref": self.item_ref,
            "description": self.description, "unit": self.unit,
            "quantity": self.quantity.normalize().to_string(), "open": self.open.normalize().to_string(),
            "status": self.status})
    }
}
impl StockLine {
    fn to_json(&self) -> Value {
        json!({"movement_ref": self.movement_ref, "location_code": self.location_code,
            "lot_code": self.lot_code, "movement_kind": self.movement_kind,
            "quantity": self.quantity.normalize().to_string(), "unit": self.unit})
    }
}
impl BomLine {
    fn to_json(&self) -> Value {
        json!({"parent_item_ref": self.parent_item_ref,
            "component_item_ref": self.component_item_ref, "line_number": self.line_number,
            "quantity": self.quantity.normalize().to_string(), "unit": self.unit,
            "revision": self.revision})
    }
}
impl RoutingLine {
    fn to_json(&self) -> Value {
        json!({"operation_number": self.operation_number,
            "operation_name": self.operation_name, "work_centre_ref": self.work_centre_ref,
            "setup_minutes": self.setup_minutes.normalize().to_string(),
            "run_minutes": self.run_minutes.normalize().to_string(), "revision": self.revision})
    }
}
impl ItemDetail {
    pub fn to_json(&self) -> Value {
        json!({
            "item": self.summary.to_json(),
            "demand": self.demand_lines.iter().map(DemandLine::to_json).collect::<Vec<_>>(),
            "supply": self.supply_lines.iter().map(SupplyLine::to_json).collect::<Vec<_>>(),
            "stock": self.stock_lines.iter().map(StockLine::to_json).collect::<Vec<_>>(),
            "bom": self.bom_lines.iter().map(BomLine::to_json).collect::<Vec<_>>(),
            "routing": self.routing_lines.iter().map(RoutingLine::to_json).collect::<Vec<_>>(),
        })
    }
}

const ITEM_REFS: &str = "\
WITH refs AS ( \
  SELECT item_ref FROM planning_projections_demand WHERE tenant_id=$1 AND company_id=$2 \
  UNION SELECT item_ref FROM planning_projections_supply WHERE tenant_id=$1 AND company_id=$2 AND item_ref<>'' \
  UNION SELECT item_ref FROM planning_projections_stock WHERE tenant_id=$1 AND company_id=$2 \
  UNION SELECT parent_item_ref FROM planning_projections_bom WHERE tenant_id=$1 AND company_id=$2 \
  UNION SELECT component_item_ref FROM planning_projections_bom WHERE tenant_id=$1 AND company_id=$2 \
), demand AS ( \
  SELECT d.item_ref, sum(GREATEST(d.quantity - coalesce(f.delivered,0) + coalesce(f.returned,0), 0)) AS qty \
  FROM planning_projections_demand d \
  LEFT JOIN (SELECT order_id, order_line_number, \
               sum(quantity) FILTER (WHERE source='delivery') AS delivered, \
               sum(quantity) FILTER (WHERE source='return') AS returned \
             FROM planning_projections_fulfilment WHERE tenant_id=$1 AND company_id=$2 \
             GROUP BY 1,2) f ON f.order_id=d.source_id AND f.order_line_number=d.line_number \
  WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.status='confirmed' GROUP BY 1 \
), supply AS ( \
  SELECT item_ref, GREATEST(sum(CASE \
      WHEN source='purchase_order' AND status IN ('approved','sent','partially_received') \
        THEN GREATEST(quantity - received_quantity, 0) \
      WHEN source='transfer_shipment' THEN quantity \
      WHEN source IN ('transfer_receipt','transfer_variance') THEN -quantity \
      ELSE 0 END), 0) AS qty \
  FROM planning_projections_supply WHERE tenant_id=$1 AND company_id=$2 AND item_ref<>'' GROUP BY 1 \
), stock AS ( \
  SELECT item_ref, sum(quantity) AS qty, max(item_id) AS item_id \
  FROM planning_projections_stock WHERE tenant_id=$1 AND company_id=$2 GROUP BY 1 \
), bom AS ( \
  SELECT parent_item_ref AS item_ref, count(*) AS lines \
  FROM planning_projections_bom WHERE tenant_id=$1 AND company_id=$2 GROUP BY 1 \
), meta AS ( \
  SELECT DISTINCT ON (item_ref) item_ref, item_id, description, unit FROM ( \
    SELECT item_ref, item_id, description, unit, 0 AS rank, updated_at FROM planning_projections_demand WHERE tenant_id=$1 AND company_id=$2 \
    UNION ALL SELECT item_ref, NULL::bigint, description, unit, 1, updated_at FROM planning_projections_supply WHERE tenant_id=$1 AND company_id=$2 AND item_ref<>'' \
    UNION ALL SELECT item_ref, item_id, '', unit, 2, occurred_at FROM planning_projections_stock WHERE tenant_id=$1 AND company_id=$2 \
  ) m ORDER BY item_ref, rank, updated_at DESC \
) \
SELECT r.item_ref, coalesce(m.item_id,s.item_id), coalesce(m.description,''), coalesce(m.unit,''), \
       coalesce(d.qty,0), coalesce(su.qty,0), coalesce(s.qty,0), coalesce(b.lines,0), count(*) OVER () \
FROM refs r LEFT JOIN meta m ON m.item_ref=r.item_ref LEFT JOIN demand d ON d.item_ref=r.item_ref \
LEFT JOIN supply su ON su.item_ref=r.item_ref LEFT JOIN stock s ON s.item_ref=r.item_ref \
LEFT JOIN bom b ON b.item_ref=r.item_ref \
WHERE (($6 AND r.item_ref = $3) OR (NOT $6 AND ($3='' OR r.item_ref ILIKE '%' || $3 || '%'))) \
ORDER BY r.item_ref LIMIT $4 OFFSET $5";

pub async fn items(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    search: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<ItemSummary>> {
    Ok(items_page(client, tenant, company, search, limit, offset)
        .await?
        .0)
}

pub async fn items_page(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    search: &str,
    limit: i64,
    offset: i64,
) -> Result<(Vec<ItemSummary>, i64)> {
    let limit = limit.clamp(1, MAX_LIMIT);
    let offset = offset.max(0);
    let search = search.trim();
    if search.chars().count() > 100 {
        return Err(Error::Invalid);
    }
    let rows = client
        .query(
            ITEM_REFS,
            &[&tenant, &company, &search, &limit, &offset, &false],
        )
        .await?;
    let total = rows.first().map(|row| row.get(8)).unwrap_or(0);
    Ok((rows.into_iter().map(summary).collect(), total))
}

fn summary(row: tokio_postgres::Row) -> ItemSummary {
    ItemSummary {
        item_ref: row.get(0),
        item_id: row.get(1),
        description: row.get(2),
        unit: row.get(3),
        demand: row.get(4),
        supply: row.get(5),
        on_hand: row.get(6),
        bom_components: row.get(7),
    }
}

pub async fn item(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
    item_ref: &str,
    stock_limit: i64,
    stock_offset: i64,
) -> Result<ItemDetail> {
    if item_ref.is_empty() || item_ref.chars().count() > 100 {
        return Err(Error::NotFound);
    }
    let rows = client
        .query(
            ITEM_REFS,
            &[&tenant, &company, &item_ref, &MAX_LIMIT, &0i64, &true],
        )
        .await?;
    let summary = rows
        .into_iter()
        .map(summary)
        .next()
        .ok_or(Error::NotFound)?;

    let demand_rows = client
        .query(
            "SELECT d.source_number, d.line_number, d.description, d.unit, d.quantity, \
                    coalesce(f.delivered,0), coalesce(f.returned,0), d.status \
             FROM planning_projections_demand d \
             LEFT JOIN (SELECT order_id, order_line_number, \
                          sum(quantity) FILTER (WHERE source='delivery') AS delivered, \
                          sum(quantity) FILTER (WHERE source='return') AS returned \
                        FROM planning_projections_fulfilment WHERE tenant_id=$1 AND company_id=$2 \
                        GROUP BY 1,2) f ON f.order_id=d.source_id AND f.order_line_number=d.line_number \
             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.item_ref=$3 \
             ORDER BY d.source_id DESC, d.line_number",
            &[&tenant, &company, &item_ref],
        )
        .await?
        .into_iter()
        .map(|row| {
            let quantity: Decimal = row.get(4);
            let delivered: Decimal = row.get(5);
            let returned: Decimal = row.get(6);
            let status: String = row.get(7);
            let open = if status == "confirmed" {
                (quantity - delivered + returned).max(Decimal::ZERO)
            } else {
                Decimal::ZERO
            };
            DemandLine {
                source_number: row.get(0),
                line_number: row.get(1),
                description: row.get(2),
                unit: row.get(3),
                quantity,
                delivered,
                returned,
                open,
                status,
            }
        })
        .collect();

    let supply_rows = client
        .query(
            "SELECT source, source_number, line_ref, item_ref, description, unit, quantity, status, \
                    CASE WHEN source='purchase_order' AND status IN ('approved','sent','partially_received') \
                           THEN GREATEST(quantity - received_quantity, 0) \
                         WHEN source='transfer_shipment' THEN quantity \
                         WHEN source IN ('transfer_receipt','transfer_variance') THEN -quantity \
                         ELSE 0 END \
             FROM planning_projections_supply \
             WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3 \
             ORDER BY event_id, id",
            &[&tenant, &company, &item_ref],
        )
        .await?
        .into_iter()
        .map(|row| SupplyLine {
            source: row.get(0),
            source_number: row.get(1),
            line_ref: row.get(2),
            item_ref: row.get(3),
            description: row.get(4),
            unit: row.get(5),
            quantity: row.get(6),
            status: row.get(7),
            open: row.get(8),
        })
        .collect();

    let stock_limit = stock_limit.clamp(1, MAX_LIMIT);
    let stock_offset = stock_offset.max(0);
    let stock_total = client
        .query_one(
            "SELECT count(*) FROM planning_projections_stock \
             WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3",
            &[&tenant, &company, &item_ref],
        )
        .await?
        .get(0);
    let stock_rows = client
        .query(
            "SELECT movement_ref, location_code, lot_code, movement_kind, quantity, unit \
             FROM planning_projections_stock \
             WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3 \
             ORDER BY id DESC LIMIT $4 OFFSET $5",
            &[&tenant, &company, &item_ref, &stock_limit, &stock_offset],
        )
        .await?
        .into_iter()
        .map(|row| StockLine {
            movement_ref: row.get(0),
            location_code: row.get(1),
            lot_code: row.get(2),
            movement_kind: row.get(3),
            quantity: row.get(4),
            unit: row.get(5),
        })
        .collect();

    let bom_rows = client
        .query(
            "SELECT parent_item_ref, component_item_ref, line_number, quantity, unit, revision \
             FROM planning_projections_bom \
             WHERE tenant_id=$1 AND company_id=$2 AND parent_item_ref=$3 ORDER BY line_number",
            &[&tenant, &company, &item_ref],
        )
        .await?
        .into_iter()
        .map(|row| BomLine {
            parent_item_ref: row.get(0),
            component_item_ref: row.get(1),
            line_number: row.get(2),
            quantity: row.get(3),
            unit: row.get(4),
            revision: row.get(5),
        })
        .collect();

    let routing_rows = client
        .query(
            "SELECT operation_number, operation_name, work_centre_ref, setup_minutes, \
                    run_minutes, revision \
             FROM planning_projections_routing \
             WHERE tenant_id=$1 AND company_id=$2 AND item_ref=$3 ORDER BY operation_number",
            &[&tenant, &company, &item_ref],
        )
        .await?
        .into_iter()
        .map(|row| RoutingLine {
            operation_number: row.get(0),
            operation_name: row.get(1),
            work_centre_ref: row.get(2),
            setup_minutes: row.get(3),
            run_minutes: row.get(4),
            revision: row.get(5),
        })
        .collect();

    Ok(ItemDetail {
        summary,
        demand_lines: demand_rows,
        supply_lines: supply_rows,
        stock_lines: stock_rows,
        stock_total,
        bom_lines: bom_rows,
        routing_lines: routing_rows,
    })
}

/// Supply the projections hold without item identity, because the publisher's
/// event does not carry one yet. The module README lists it as a follow-up.
pub async fn unassigned_supply(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    company: i64,
) -> Result<Value> {
    let row = client
        .query_one(
            "SELECT coalesce(sum(quantity) FILTER (WHERE source='purchase_order' AND status NOT IN ('superseded','cancelled')),0), \
                    coalesce(sum(received_quantity) FILTER (WHERE source='purchase_order' AND status NOT IN ('superseded','cancelled')),0), \
                    coalesce(sum(GREATEST(quantity - received_quantity, 0)) FILTER (WHERE source='purchase_order' AND status IN ('approved','sent','partially_received')),0), \
                    coalesce(sum(CASE status WHEN 'received' THEN quantity WHEN 'reversed' THEN -quantity END) \
                             FILTER (WHERE source='goods_receipt'),0), \
                    count(*) \
             FROM planning_projections_supply \
             WHERE tenant_id=$1 AND company_id=$2 AND item_ref=''",
            &[&tenant, &company],
        )
        .await?;
    let ordered: Decimal = row.get(0);
    let received: Decimal = row.get(1);
    let open: Decimal = row.get(2);
    let receipts: Decimal = row.get(3);
    let lines: i64 = row.get(4);
    Ok(json!({
        "purchase_order_ordered_quantity": ordered.to_string(),
        "purchase_order_received_quantity": received.to_string(),
        "purchase_order_open_quantity": open.to_string(),
        "goods_receipt_quantity": receipts.to_string(),
        "lines": lines,
    }))
}

/// Events kept in the inbox whose company is no longer live. They are
/// acknowledged and skipped, never folded.
pub async fn skipped_events(client: &(impl GenericClient + Sync), tenant: i64) -> Result<i64> {
    let row = client
        .query_one(
            "SELECT count(*) FROM planning_projections_events e \
             WHERE e.tenant_id=$1 AND NOT EXISTS ( \
               SELECT 1 FROM companies c \
               WHERE c.tenant_id=e.tenant_id AND c.id=e.company_id AND c.deleted_at IS NULL)",
            &[&tenant],
        )
        .await?;
    Ok(row.get(0))
}
