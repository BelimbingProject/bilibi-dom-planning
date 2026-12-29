//! The one fold from recorded events into Planning's read model. The event
//! subscriber calls it for a new delivery, and the rebuild operation calls it
//! again for every inbox row, so a projection can always be thrown away and
//! rebuilt from what was recorded.
use bilibi_database::{Change, Error, Result};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;
use tokio_postgres::Transaction;

/// One event as the inbox keeps it.
pub(crate) struct Recorded<'a> {
    pub id: i64,
    pub name: &'a str,
    pub version: u16,
    pub payload: &'a Value,
}

fn positive(value: Option<&Value>, field: &str) -> Result<i64> {
    value
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            eprintln!("planning: event field {field} is not a positive id");
            Error::Invalid
        })
}

fn optional_id(value: Option<&Value>) -> Result<Option<i64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or(Error::Invalid),
    }
}

fn text(value: Option<&Value>, max: usize) -> Result<String> {
    match value {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(value)) if value.chars().count() <= max => Ok(value.clone()),
        Some(Value::Number(value)) => {
            let value = value.to_string();
            if value.len() <= max {
                Ok(value)
            } else {
                Err(Error::Invalid)
            }
        }
        _ => Err(Error::Invalid),
    }
}

fn decimal(value: Option<&Value>, field: &str) -> Result<Decimal> {
    let raw = match value {
        Some(Value::String(value)) => value.parse::<Decimal>(),
        Some(Value::Number(value)) => Decimal::from_str(&value.to_string()),
        _ => return Err(Error::Invalid),
    };
    let value = raw.map_err(|_| {
        eprintln!("planning: event field {field} is not a decimal");
        Error::Invalid
    })?;
    if value.scale() > 4 {
        return Err(Error::Invalid);
    }
    Ok(value)
}

fn item_ref(code: &str, id: Option<i64>) -> String {
    if !code.is_empty() {
        code.to_owned()
    } else if let Some(id) = id {
        format!("product:{id}")
    } else {
        "unassigned".into()
    }
}

fn change(kind: &str, id: i64, new: Value) -> Change {
    Change {
        kind: format!("planning/projections.{kind}"),
        id,
        old: json!({}),
        new,
    }
}

/// Validate the envelope, then fold the payload. Returns every row written.
pub(crate) async fn apply(
    sql: &Transaction<'_>,
    tenant: i64,
    event: &Recorded<'_>,
) -> Result<Vec<Change>> {
    let valid_version = match event.name {
        "commerce/sales.order_status_changed" | "commerce/sales.return_received" => {
            matches!(event.version, 1 | 2)
        }
        _ => event.version == 1,
    };
    if event.id <= 0 || !valid_version || event.name.is_empty() {
        return Err(Error::Invalid);
    }
    let company = positive(event.payload.get("company_id"), "company_id")?;
    let live = sql
        .query_opt(
            "SELECT 1 FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL",
            &[&tenant, &company],
        )
        .await?;
    if live.is_none() {
        // A company deleted after its events were recorded must not block the
        // tenant's rebuild or retry a delivery forever. The inbox row is the
        // acknowledgement; the skipped count is read from it.
        return Ok(Vec::new());
    }
    match event.name {
        "commerce/sales.order_status_changed" => {
            sales_order(sql, tenant, company, event.id, event.payload).await
        }
        "commerce/sales.delivery_delivered" => {
            fulfilment(sql, tenant, company, event.id, "delivery", event.payload).await
        }
        "commerce/sales.return_received" => {
            fulfilment(sql, tenant, company, event.id, "return", event.payload).await
        }
        "supply_chain/purchasing.order_approved"
        | "supply_chain/purchasing.order_amended"
        | "supply_chain/purchasing.order_status_changed" => {
            purchase_order(sql, tenant, company, event.id, event.payload).await
        }
        "supply_chain/receiving.goods_received" | "supply_chain/receiving.receipt_reversed" => {
            goods_receipt(sql, tenant, company, event.id, event.payload).await
        }
        "supply_chain/warehouse.shipment_shipped" => {
            transfer(
                sql,
                tenant,
                company,
                event.id,
                "transfer_shipment",
                "in_transit",
                event.payload,
            )
            .await
        }
        "supply_chain/warehouse.receipt_received" => {
            transfer(
                sql,
                tenant,
                company,
                event.id,
                "transfer_receipt",
                "received",
                event.payload,
            )
            .await
        }
        "supply_chain/warehouse.order_closed" => {
            transfer(
                sql,
                tenant,
                company,
                event.id,
                "transfer_variance",
                "closed",
                event.payload,
            )
            .await
        }
        "factory/inventory.cost_posted" | "factory/inventory.cost_reversed" => {
            stock_movement(sql, tenant, company, event.id, event.payload).await
        }
        other => {
            eprintln!("planning: no fold for event {other}; recording nothing");
            Ok(Vec::new())
        }
    }
}

async fn sales_order(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    event_id: i64,
    payload: &Value,
) -> Result<Vec<Change>> {
    let order_id = positive(payload.get("order_id"), "order_id")?;
    let order_number = text(payload.get("order_number"), 64)?;
    let status = text(payload.get("order_status"), 20)?;
    if status.is_empty() {
        return Err(Error::Invalid);
    }
    let revision = payload.get("revision").and_then(Value::as_i64).unwrap_or(0);
    let lines = payload
        .get("lines")
        .and_then(Value::as_array)
        .ok_or(Error::Invalid)?;
    let mut changes = Vec::new();
    for line in lines {
        let line_number = positive(line.get("line_number"), "line_number")?;
        let line_number = i32::try_from(line_number).map_err(|_| Error::Invalid)?;
        let item_id = optional_id(line.get("product_id"))?;
        let item_ref = item_ref(&text(line.get("product_code"), 100)?, item_id);
        let description = text(line.get("description"), 500)?;
        let unit = text(line.get("unit"), 20)?;
        let quantity = decimal(line.get("quantity"), "quantity")?;
        if quantity < Decimal::ZERO {
            return Err(Error::Invalid);
        }
        let row = sql
            .query_opt(
                "INSERT INTO planning_projections_demand \
                 (tenant_id, company_id, source, source_id, source_number, line_number, \
                  item_ref, item_id, description, unit, quantity, status, revision, event_id) \
                 VALUES ($1,$2,'commerce_sales_order',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
                 ON CONFLICT (tenant_id, company_id, source, source_id, line_number) DO UPDATE SET \
                   source_number = EXCLUDED.source_number, item_ref = EXCLUDED.item_ref, \
                   item_id = EXCLUDED.item_id, description = EXCLUDED.description, \
                   unit = EXCLUDED.unit, quantity = EXCLUDED.quantity, status = EXCLUDED.status, \
                   revision = EXCLUDED.revision, event_id = EXCLUDED.event_id, updated_at = now() \
                 WHERE planning_projections_demand.revision <= EXCLUDED.revision \
                 RETURNING id",
                &[
                    &tenant,
                    &company,
                    &order_id,
                    &order_number,
                    &line_number,
                    &item_ref,
                    &item_id,
                    &description,
                    &unit,
                    &quantity,
                    &status,
                    &revision,
                    &event_id,
                ],
            )
            .await?;
        if let Some(row) = row {
            changes.push(change(
                "demand",
                row.get(0),
                json!({"order_id": order_id, "line_number": line_number, "item_ref": item_ref, "quantity": quantity.to_string(), "status": status}),
            ));
        }
    }
    Ok(changes)
}

async fn fulfilment(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    event_id: i64,
    source: &str,
    payload: &Value,
) -> Result<Vec<Change>> {
    let source_id = positive(
        payload
            .get("delivery_id")
            .or_else(|| payload.get("return_id")),
        "id",
    )?;
    let source_number = text(
        payload
            .get("delivery_number")
            .or_else(|| payload.get("return_number")),
        64,
    )?;
    let order_id = positive(payload.get("order_id"), "order_id")?;
    let part_index = positive(payload.get("part_index"), "part_index")?;
    let part_index = i32::try_from(part_index).map_err(|_| Error::Invalid)?;
    let lines = payload
        .get("lines")
        .and_then(Value::as_array)
        .ok_or(Error::Invalid)?;
    let mut changes = Vec::new();
    for line in lines {
        let order_line_number = positive(line.get("order_line_number"), "order_line_number")?;
        let order_line_number = i32::try_from(order_line_number).map_err(|_| Error::Invalid)?;
        let quantity = decimal(line.get("quantity"), "quantity")?;
        if quantity <= Decimal::ZERO {
            return Err(Error::Invalid);
        }
        let row = sql
            .query_opt(
                "INSERT INTO planning_projections_fulfilment \
                 (tenant_id, company_id, source, source_id, source_number, order_id, \
                  order_line_number, part_index, quantity, event_id) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) \
                 ON CONFLICT (tenant_id, company_id, source, source_id, part_index, order_line_number) DO UPDATE SET \
                   source_number = EXCLUDED.source_number, order_id = EXCLUDED.order_id, \
                   quantity = EXCLUDED.quantity, event_id = EXCLUDED.event_id, updated_at = now() \
                 WHERE planning_projections_fulfilment.event_id <= EXCLUDED.event_id \
                 RETURNING id",
                &[
                    &tenant,
                    &company,
                    &source,
                    &source_id,
                    &source_number,
                    &order_id,
                    &order_line_number,
                    &part_index,
                    &quantity,
                    &event_id,
                ],
            )
            .await?;
        if let Some(row) = row {
            changes.push(change(
                "fulfilment",
                row.get(0),
                json!({"source": source, "source_id": source_id, "order_id": order_id, "order_line_number": order_line_number, "quantity": quantity.to_string()}),
            ));
        }
    }
    Ok(changes)
}

async fn purchase_order(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    event_id: i64,
    payload: &Value,
) -> Result<Vec<Change>> {
    let order_id = positive(payload.get("order_id"), "order_id")?;
    let order_number = text(payload.get("order_number"), 64)?;
    let status = text(payload.get("order_status"), 20)?;
    if status.is_empty() {
        return Err(Error::Invalid);
    }
    let lines = payload
        .get("lines")
        .and_then(Value::as_array)
        .ok_or(Error::Invalid)?;
    let mut changes = Vec::new();
    for line in lines {
        let Some(line_id) = line.get("id").and_then(Value::as_i64).filter(|id| *id > 0) else {
            continue;
        };
        let superseded = line
            .get("superseded_by_amendment_id")
            .is_some_and(|value| !value.is_null());
        let quantity = decimal(line.get("quantity"), "quantity")?;
        if quantity < Decimal::ZERO {
            return Err(Error::Invalid);
        }
        let received = match line.get("received_quantity") {
            None | Some(Value::Null) => Decimal::ZERO,
            Some(value) => decimal(Some(value), "received_quantity")?,
        };
        if received < Decimal::ZERO {
            return Err(Error::Invalid);
        }
        let item_ref = text(line.get("external_item_ref"), 100)?;
        let unit = text(line.get("unit"), 32)?;
        let state = if superseded {
            "superseded"
        } else {
            status.as_str()
        };
        let row = sql
            .query_opt(
                "INSERT INTO planning_projections_supply \
                 (tenant_id, company_id, source, source_id, source_number, line_ref, item_ref, \
                  description, unit, quantity, received_quantity, status, revision, event_id) \
                 VALUES ($1,$2,'purchase_order',$3,$4,$5,$12,'',$6,$7,$8,$9,$10,$11) \
                 ON CONFLICT (tenant_id, company_id, source, source_id, line_ref) DO UPDATE SET \
                   source_number = EXCLUDED.source_number, item_ref = EXCLUDED.item_ref, unit = EXCLUDED.unit, \
                   quantity = EXCLUDED.quantity, received_quantity = EXCLUDED.received_quantity, \
                   status = EXCLUDED.status, \
                   revision = EXCLUDED.revision, event_id = EXCLUDED.event_id, updated_at = now() \
                 WHERE planning_projections_supply.revision <= EXCLUDED.revision \
                 RETURNING id",
                &[
                    &tenant,
                    &company,
                    &order_id,
                    &order_number,
                    &line_id.to_string(),
                    &unit,
                    &quantity,
                    &received,
                    &state,
                    &event_id,
                    &event_id,
                    &item_ref,
                ],
            )
            .await?;
        if let Some(row) = row {
            changes.push(change(
                "supply",
                row.get(0),
                json!({"source": "purchase_order", "order_id": order_id, "line_id": line_id, "item_ref": item_ref, "quantity": quantity.to_string(), "status": state}),
            ));
        }
    }
    Ok(changes)
}

async fn goods_receipt(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    event_id: i64,
    payload: &Value,
) -> Result<Vec<Change>> {
    let receipt_id = positive(payload.get("receipt_id"), "receipt_id")?;
    let receipt_number = text(payload.get("receipt_number"), 64)?;
    let kind = text(payload.get("kind"), 20)?;
    let line = payload.get("line").ok_or(Error::Invalid)?;
    let line_id = positive(line.get("id"), "line.id")?;
    let description = text(line.get("description"), 500)?;
    let item_ref = text(line.get("external_item_ref"), 100)?;
    let unit = text(line.get("unit"), 32)?;
    let quantity = decimal(line.get("received_quantity"), "received_quantity")?;
    if quantity <= Decimal::ZERO {
        return Ok(Vec::new());
    }
    let status = if kind == "reversal" {
        "reversed"
    } else {
        "received"
    };
    let row = sql
        .query_opt(
            "INSERT INTO planning_projections_supply \
             (tenant_id, company_id, source, source_id, source_number, line_ref, item_ref, \
              description, unit, quantity, status, revision, event_id) \
             VALUES ($1,$2,'goods_receipt',$3,$4,$5,$12,$6,$7,$8,$9,$10,$11) \
             ON CONFLICT (tenant_id, company_id, source, source_id, line_ref) DO UPDATE SET \
               source_number = EXCLUDED.source_number, item_ref = EXCLUDED.item_ref, description = EXCLUDED.description, \
               unit = EXCLUDED.unit, quantity = EXCLUDED.quantity, status = EXCLUDED.status, \
               revision = EXCLUDED.revision, event_id = EXCLUDED.event_id, updated_at = now() \
             WHERE planning_projections_supply.revision <= EXCLUDED.revision \
             RETURNING id",
            &[
                &tenant,
                &company,
                &receipt_id,
                &receipt_number,
                &line_id.to_string(),
                &description,
                &unit,
                &quantity,
                &status,
                &event_id,
                &event_id,
                &item_ref,
            ],
        )
        .await?;
    Ok(row
        .map(|row| {
            vec![change(
                "supply",
                row.get(0),
                json!({"source": "goods_receipt", "receipt_id": receipt_id, "item_ref": item_ref, "quantity": quantity.to_string(), "status": status}),
            )]
        })
        .unwrap_or_default())
}

async fn transfer(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    event_id: i64,
    source: &str,
    status: &str,
    payload: &Value,
) -> Result<Vec<Change>> {
    let (document, line, id_field, quantity_field) = if source == "transfer_variance" {
        // Close has one part per short shipment line, or null for a full receipt.
        let variance = payload.get("variance_line").ok_or(Error::Invalid)?;
        if variance.is_null() {
            return Ok(Vec::new());
        }
        (variance, variance, "shipment_line_id", "variance_quantity")
    } else {
        (
            payload,
            payload.get("line").ok_or(Error::Invalid)?,
            "id",
            "quantity",
        )
    };
    let source_id = positive(
        document
            .get("shipment_id")
            .or_else(|| document.get("receipt_id")),
        "id",
    )?;
    let source_number = text(
        document
            .get("shipment_number")
            .or_else(|| document.get("receipt_number")),
        64,
    )?;
    let line_id = positive(line.get(id_field), id_field)?;
    let item_ref = text(line.get("item_ref"), 100)?;
    let description = text(line.get("description"), 500)?;
    let unit = text(line.get("unit"), 32)?;
    let quantity = decimal(line.get(quantity_field), quantity_field)?;
    if quantity <= Decimal::ZERO {
        return Err(Error::Invalid);
    }
    let row = sql
        .query_opt(
            "INSERT INTO planning_projections_supply \
             (tenant_id, company_id, source, source_id, source_number, line_ref, item_ref, \
              description, unit, quantity, status, revision, event_id) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
             ON CONFLICT (tenant_id, company_id, source, source_id, line_ref) DO UPDATE SET \
               source_number = EXCLUDED.source_number, item_ref = EXCLUDED.item_ref, \
               description = EXCLUDED.description, unit = EXCLUDED.unit, \
               quantity = EXCLUDED.quantity, status = EXCLUDED.status, \
               revision = EXCLUDED.revision, event_id = EXCLUDED.event_id, updated_at = now() \
             WHERE planning_projections_supply.revision <= EXCLUDED.revision \
             RETURNING id",
            &[
                &tenant,
                &company,
                &source,
                &source_id,
                &source_number,
                &line_id.to_string(),
                &item_ref,
                &description,
                &unit,
                &quantity,
                &status,
                &event_id,
                &event_id,
            ],
        )
        .await?;
    if let Some(row) = row {
        let mut changes = vec![change(
            "supply",
            row.get(0),
            json!({"source": source, "source_id": source_id, "item_ref": item_ref, "quantity": quantity.to_string(), "status": status}),
        )];
        if source == "transfer_receipt" {
            let movement_ref = format!("transfer_receipt:{line_id}");
            let location = match payload.get("destination_location_code") {
                None | Some(Value::Null) => None,
                value => Some(text(value, 64)?),
            };
            let stock = sql
                .query_opt(
                    "INSERT INTO planning_projections_stock \
                     (tenant_id, company_id, movement_ref, source, item_ref, item_id, lot_code, \
                      location_code, movement_kind, quantity, unit, event_id) \
                     VALUES ($1,$2,$3,'warehouse_transfer',$4,NULL,NULL,$5,'transfer_receipt',$6,$7,$8) \
                     ON CONFLICT (tenant_id, company_id, movement_ref) DO NOTHING RETURNING id",
                    &[
                        &tenant,
                        &company,
                        &movement_ref,
                        &item_ref,
                        &location,
                        &quantity,
                        &unit,
                        &event_id,
                    ],
                )
                .await?;
            if let Some(stock) = stock {
                changes.push(change(
                    "stock",
                    stock.get(0),
                    json!({"movement_ref": movement_ref, "item_ref": item_ref, "quantity": quantity.to_string(), "movement_kind": "transfer_receipt"}),
                ));
            }
        }
        return Ok(changes);
    }
    Ok(Vec::new())
}

async fn stock_movement(
    sql: &Transaction<'_>,
    tenant: i64,
    company: i64,
    event_id: i64,
    payload: &Value,
) -> Result<Vec<Change>> {
    let movement_ref = text(payload.get("movement_id"), 100)?;
    if movement_ref.is_empty() {
        return Err(Error::Invalid);
    }
    let item_id = optional_id(payload.get("item_id"))?;
    let sku = text(payload.get("sku"), 100)?;
    if item_id.is_none() && sku.is_empty() {
        return Err(Error::Invalid);
    }
    let item_ref = item_ref(&sku, item_id);
    let quantity = decimal(payload.get("quantity"), "quantity")?;
    if quantity.is_zero() {
        return Ok(Vec::new());
    }
    let unit = text(payload.get("native_unit_code"), 32)?;
    let movement_kind = text(payload.get("movement_kind"), 40)?;
    let lot_code = match payload.get("lot_code") {
        None | Some(Value::Null) => None,
        value => Some(text(value, 120)?),
    };
    let location = payload
        .get("analytical_dimensions")
        .and_then(|dimensions| dimensions.get("location_code"))
        .map(|value| text(Some(value), 64))
        .transpose()?;
    let row = sql
        .query_opt(
            "INSERT INTO planning_projections_stock \
             (tenant_id, company_id, movement_ref, source, item_ref, item_id, lot_code, \
              location_code, movement_kind, quantity, unit, event_id) \
             VALUES ($1,$2,$3,'factory_inventory',$4,$5,$6,$7,$8,$9,$10,$11) \
             ON CONFLICT (tenant_id, company_id, movement_ref) DO NOTHING RETURNING id",
            &[
                &tenant,
                &company,
                &movement_ref,
                &item_ref,
                &item_id,
                &lot_code,
                &location,
                &movement_kind,
                &quantity,
                &unit,
                &event_id,
            ],
        )
        .await?;
    Ok(row
        .map(|row| {
            vec![change(
                "stock",
                row.get(0),
                json!({"movement_ref": movement_ref, "item_ref": item_ref, "quantity": quantity.to_string(), "movement_kind": movement_kind}),
            )]
        })
        .unwrap_or_default())
}

/// Fold every inbox row of `tenant` again, in recording order. The caller has
/// already cleared the derived tables in its own transaction.
pub(crate) async fn rebuild(sql: &Transaction<'_>, tenant: i64) -> Result<(i64, i64)> {
    let rows = sql
        .query(
            "SELECT event_id, event_name, event_version, payload \
             FROM planning_projections_events WHERE tenant_id=$1 ORDER BY id",
            &[&tenant],
        )
        .await?;
    let mut last = 0i64;
    for row in &rows {
        let id: i64 = row.get(0);
        let name: String = row.get(1);
        let version: i32 = row.get(2);
        let payload: Value = row.get(3);
        apply(
            sql,
            tenant,
            &Recorded {
                id,
                name: &name,
                version: u16::try_from(version).map_err(|_| Error::Invalid)?,
                payload: &payload,
            },
        )
        .await?;
        last = id;
    }
    Ok((last, i64::try_from(rows.len()).unwrap_or(i64::MAX)))
}
