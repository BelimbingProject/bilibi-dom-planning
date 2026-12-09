//! The two read-only Planning pages over the same read contract agents use:
//! the item list and one item's projected demand, supply, stock and BOM.
use crate::{authorize, records, ItemDetail, ItemSummary};
use askama::Template;
use bilibi_database::Error;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{Page, PageBody, PageFuture, PageRequest};

pub(crate) struct Pages;

const LIST_TITLE: &str = "Projections";
const LIST_DESCRIPTION: &str =
    "Demand, supply and stock copied from Commerce, Supply Chain and Factory events.";

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "projections" => Some(LIST_TITLE),
            "item" => Some("Projected item"),
            _ => None,
        }
    }

    fn description(&self, operation: &str) -> Option<&'static str> {
        (operation == "projections").then_some(LIST_DESCRIPTION)
    }

    fn render<'a>(&'a self, request: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            if self.title(request.operation).is_none() {
                return Err(Error::NotFound);
            }
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let Some(company) = scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| *id > 0)
            else {
                let html = match request.operation {
                    "item" => ItemView::no_company()
                        .render()
                        .map_err(|_| Error::Internal)?,
                    _ => ListView::no_company()
                        .render()
                        .map_err(|_| Error::Internal)?,
                };
                return Ok(PageBody {
                    html,
                    live: false,
                    title: None,
                });
            };
            let search = request.query.get("search").cloned().unwrap_or_default();
            let client = request.db.get().await?;
            authorize(&**client, scope, company).await?;
            match request.operation {
                "projections" => {
                    let items =
                        records::items(&**client, scope.tenant(), company, &search, 100, 0).await?;
                    let unassigned =
                        records::unassigned_supply(&**client, scope.tenant(), company).await?;
                    let skipped_events = records::skipped_events(&**client, scope.tenant()).await?;
                    let view = ListView {
                        company: company.to_string(),
                        search_field: bilibi_ui::Field::named("search")
                            .label("Find an item")
                            .hint("Matches the item reference, such as a product code.")
                            .value(search.clone()),
                        no_company: false,
                        items: items.iter().map(ItemRow::of).collect(),
                        unassigned: UnassignedRow::of(&unassigned),
                        skipped_events,
                    };
                    Ok(PageBody {
                        html: view.render().map_err(|_| Error::Internal)?,
                        live: false,
                        title: None,
                    })
                }
                "item" => {
                    let item_ref = request
                        .path
                        .get("item")
                        .filter(|value| !value.is_empty())
                        .ok_or(Error::NotFound)?;
                    let detail =
                        records::item(&**client, scope.tenant(), company, item_ref).await?;
                    Ok(PageBody {
                        html: ItemView::of(&detail)
                            .render()
                            .map_err(|_| Error::Internal)?,
                        live: false,
                        title: Some(detail.summary.item_ref.clone()),
                    })
                }
                _ => Err(Error::NotFound),
            }
        })
    }
}

#[derive(Template)]
#[template(path = "projections.html")]
struct ListView {
    company: String,
    search_field: bilibi_ui::Field,
    no_company: bool,
    items: Vec<ItemRow>,
    unassigned: UnassignedRow,
    skipped_events: i64,
}

impl ListView {
    fn no_company() -> Self {
        Self {
            company: String::new(),
            search_field: bilibi_ui::Field::named("search").label("Find an item"),
            no_company: true,
            items: Vec::new(),
            unassigned: UnassignedRow::default(),
            skipped_events: 0,
        }
    }
}

struct ItemRow {
    item_ref: String,
    description: String,
    unit: String,
    demand: String,
    supply: String,
    on_hand: String,
    bom_components: i64,
}

impl ItemRow {
    fn of(item: &ItemSummary) -> Self {
        Self {
            item_ref: item.item_ref.clone(),
            description: item.description.clone(),
            unit: item.unit.clone(),
            demand: item.demand.normalize().to_string(),
            supply: item.supply.normalize().to_string(),
            on_hand: item.on_hand.normalize().to_string(),
            bom_components: item.bom_components,
        }
    }
}

#[derive(Default)]
struct UnassignedRow {
    ordered: String,
    received: String,
    open: String,
    receipts: String,
    lines: i64,
}

impl UnassignedRow {
    fn of(value: &serde_json::Value) -> Self {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or("0")
                .to_owned()
        };
        Self {
            ordered: text("purchase_order_ordered_quantity"),
            received: text("purchase_order_received_quantity"),
            open: text("purchase_order_open_quantity"),
            receipts: text("goods_receipt_quantity"),
            lines: value
                .get("lines")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0),
        }
    }
}

#[derive(Template)]
#[template(path = "item.html")]
struct ItemView {
    no_company: bool,
    item_ref: String,
    description: String,
    unit: String,
    demand: String,
    supply: String,
    on_hand: String,
    demand_lines: Vec<DemandRow>,
    supply_lines: Vec<SupplyRow>,
    stock_lines: Vec<StockRow>,
    bom_lines: Vec<BomRow>,
    routing_lines: Vec<RoutingRow>,
}

impl ItemView {
    fn no_company() -> Self {
        Self {
            no_company: true,
            item_ref: String::new(),
            description: String::new(),
            unit: String::new(),
            demand: String::new(),
            supply: String::new(),
            on_hand: String::new(),
            demand_lines: Vec::new(),
            supply_lines: Vec::new(),
            stock_lines: Vec::new(),
            bom_lines: Vec::new(),
            routing_lines: Vec::new(),
        }
    }

    fn of(detail: &ItemDetail) -> Self {
        Self {
            no_company: false,
            item_ref: detail.summary.item_ref.clone(),
            description: detail.summary.description.clone(),
            unit: detail.summary.unit.clone(),
            demand: detail.summary.demand.to_string(),
            supply: detail.summary.supply.to_string(),
            on_hand: detail.summary.on_hand.to_string(),
            demand_lines: detail
                .demand_lines
                .iter()
                .map(|line| DemandRow {
                    source: line.source_number.clone(),
                    line: line.line_number.to_string(),
                    description: line.description.clone(),
                    quantity: line.quantity.normalize().to_string(),
                    delivered: line.delivered.normalize().to_string(),
                    returned: line.returned.normalize().to_string(),
                    open: line.open.normalize().to_string(),
                    status: line.status.clone(),
                })
                .collect(),
            supply_lines: detail
                .supply_lines
                .iter()
                .map(|line| SupplyRow {
                    source: line.source.clone(),
                    number: line.source_number.clone(),
                    line: line.line_ref.clone(),
                    quantity: line.quantity.normalize().to_string(),
                    unit: line.unit.clone(),
                    status: line.status.clone(),
                })
                .collect(),
            stock_lines: detail
                .stock_lines
                .iter()
                .map(|line| StockRow {
                    movement: line.movement_ref.clone(),
                    location: line.location_code.clone().unwrap_or_default(),
                    lot: line.lot_code.clone().unwrap_or_default(),
                    kind: line.movement_kind.clone(),
                    quantity: line.quantity.normalize().to_string(),
                    unit: line.unit.clone(),
                })
                .collect(),
            bom_lines: detail
                .bom_lines
                .iter()
                .map(|line| BomRow {
                    component: line.component_item_ref.clone(),
                    line: line.line_number.to_string(),
                    quantity: line.quantity.normalize().to_string(),
                    unit: line.unit.clone(),
                })
                .collect(),
            routing_lines: detail
                .routing_lines
                .iter()
                .map(|line| RoutingRow {
                    operation: line.operation_number.to_string(),
                    name: line.operation_name.clone(),
                    work_centre: line.work_centre_ref.clone(),
                    setup: line.setup_minutes.normalize().to_string(),
                    run: line.run_minutes.normalize().to_string(),
                })
                .collect(),
        }
    }
}

struct DemandRow {
    source: String,
    line: String,
    description: String,
    quantity: String,
    delivered: String,
    returned: String,
    open: String,
    status: String,
}
struct SupplyRow {
    source: String,
    number: String,
    line: String,
    quantity: String,
    unit: String,
    status: String,
}
struct StockRow {
    movement: String,
    location: String,
    lot: String,
    kind: String,
    quantity: String,
    unit: String,
}
struct BomRow {
    component: String,
    line: String,
    quantity: String,
    unit: String,
}
struct RoutingRow {
    operation: String,
    name: String,
    work_centre: String,
    setup: String,
    run: String,
}
