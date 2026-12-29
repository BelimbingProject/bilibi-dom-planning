//! The two read-only Planning pages over the same read contract agents use:
//! the item list and one item's projected demand, supply, stock and BOM.
use crate::{authorize, records, ItemDetail, ItemSummary};
use askama::Template;
use bilibi_database::{Db, Error};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    params, BuiltinColumn, Cell, FlexRow, FlexTable, Html, ListColumns, ListSpec, ListState,
    PageCounts, Pagination,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

pub(crate) struct Pages;

const LIST_TITLE: &str = "Projections";
const LIST_DESCRIPTION: &str =
    "Demand, supply and stock copied from Commerce, Supply Chain and Factory events.";
const PAGE_SIZES: &[u64] = &[25, 50, 100, 300];

static LIST_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 100,
        omit_defaults: true,
        omit_blank: vec!["search".into()],
        ..ListSpec::default()
    }
    .shared()
    .expect("planning list spec")
});

fn list_state(query: &HashMap<String, String>) -> Result<ListState, Error> {
    ListState::parse(query, LIST_SPEC.clone()).map_err(|_| Error::Internal)
}

fn pagination(id: &str, counts: PageCounts) -> Result<String, Error> {
    let mut pagination = Pagination::new(id, counts, PAGE_SIZES);
    pagination.filters_event = "filters";
    pagination.page_event = "page";
    pagination.render().map_err(|_| Error::Internal)
}

fn pager_event(state: &mut ListState, value: &Value) -> Result<(), Error> {
    let get = |key: &str| value.get(key).and_then(Value::as_str);
    match get("type").ok_or(Error::Invalid)? {
        "filters" => state.apply_filters(
            &params::form_values_checked(value, FILTERS_FORM, params::FIELD_LIMIT)
                .map_err(Error::refused)?,
        ),
        "page" => state.put_page(get("page")),
        _ => return Err(Error::Invalid),
    }
    Ok(())
}

struct ListPage {
    tenant: i64,
    company: i64,
    state: ListState,
}

impl ListPage {
    fn new(scope: &Scope, company: i64, query: &HashMap<String, String>) -> Result<Self, Error> {
        Ok(Self {
            tenant: scope.tenant(),
            company,
            state: list_state(query)?,
        })
    }

    async fn load(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
    ) -> Result<(Vec<ItemSummary>, i64), Error> {
        let limit = i64::try_from(self.state.page_size).map_err(|_| Error::Invalid)?;
        let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
        records::items_page(
            client,
            self.tenant,
            self.company,
            &self.state.search,
            limit,
            offset,
        )
        .await
    }

    async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<String, Error> {
        let client = db.get().await?;
        authorize(&**client, scope, self.company).await?;
        let (mut items, mut total) = self.load(&**client).await?;
        let mut counts = PageCounts::new(
            self.state.page,
            self.state.page_size,
            u64::try_from(total).unwrap_or(0),
        );
        if self.state.clamp_to_last_page(counts.total_pages, true) {
            (items, total) = self.load(&**client).await?;
            counts = PageCounts::new(
                self.state.page,
                self.state.page_size,
                u64::try_from(total).unwrap_or(0),
            );
        }
        let unassigned = records::unassigned_supply(&**client, self.tenant, self.company).await?;
        let skipped_events = records::skipped_events(&**client, self.tenant).await?;
        let view = ListView {
            company: self.company.to_string(),
            search_field: bilibi_ui::Field::named("search")
                .label("Find an item")
                .hint("Matches the item reference, such as a product code.")
                .value(self.state.search.clone()),
            no_company: false,
            items: items.iter().map(ItemRow::of).collect(),
            pagination: pagination("planning-items-pagination", counts)?,
            unassigned: UnassignedRow::of(&unassigned),
            skipped_events,
        };
        view.render().map_err(|_| Error::Internal)
    }
}

struct ItemPage {
    tenant: i64,
    company: i64,
    item_ref: String,
    supply: ListColumns,
    stock: ListColumns,
    state: ListState,
}

impl ItemPage {
    fn new(
        scope: &Scope,
        company: i64,
        item_ref: String,
        query: &HashMap<String, String>,
    ) -> Result<Self, Error> {
        Ok(Self {
            tenant: scope.tenant(),
            company,
            item_ref,
            // no table: signed contributions from the open item's purchase and transfer history
            supply: ListColumns::mount(
                "planning-item-supply-lines",
                vec![
                    BuiltinColumn::new("source", "Source"),
                    BuiltinColumn::new("number", "Number"),
                    BuiltinColumn::new("line", "Line"),
                    BuiltinColumn::new("quantity", "Quantity").right(),
                    BuiltinColumn::new("open", "Open").right(),
                    BuiltinColumn::new("unit", "Unit"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            // no table: movement history embedded in the same item detail read
            stock: ListColumns::mount(
                "planning-item-stock-lines",
                vec![
                    BuiltinColumn::new("movement", "Movement"),
                    BuiltinColumn::new("location", "Location"),
                    BuiltinColumn::new("lot", "Lot"),
                    BuiltinColumn::new("kind", "Kind"),
                    BuiltinColumn::new("quantity", "Quantity").right(),
                    BuiltinColumn::new("unit", "Unit"),
                ],
            )
            .map_err(|_| Error::Internal)?,
            state: list_state(query)?,
        })
    }

    async fn load(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
    ) -> Result<ItemDetail, Error> {
        let limit = i64::try_from(self.state.page_size).map_err(|_| Error::Invalid)?;
        let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
        records::item(
            client,
            self.tenant,
            self.company,
            &self.item_ref,
            limit,
            offset,
        )
        .await
    }

    async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<String, Error> {
        let client = db.get().await?;
        authorize(&**client, scope, self.company).await?;
        let mut detail = self.load(&**client).await?;
        let mut counts = PageCounts::new(
            self.state.page,
            self.state.page_size,
            u64::try_from(detail.stock_total).unwrap_or(0),
        );
        if self.state.clamp_to_last_page(counts.total_pages, true) {
            detail = self.load(&**client).await?;
            counts = PageCounts::new(
                self.state.page,
                self.state.page_size,
                u64::try_from(detail.stock_total).unwrap_or(0),
            );
        }
        let rows = detail
            .supply_lines
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let purchase;
                let source = match line.source.as_str() {
                    "transfer_shipment" => "Transfer shipped",
                    "transfer_receipt" => "Transfer received",
                    "transfer_variance" => "Transfer shortfall",
                    "purchase_order" => {
                        purchase = format!("Purchase order ({})", line.status.replace('_', " "));
                        &purchase
                    }
                    "goods_receipt" if line.status == "reversed" => "Receipt reversed",
                    "goods_receipt" => "Goods receipt",
                    other => other,
                };
                FlexRow::new(index.to_string())
                    .cell("source", Cell::text(source))
                    .cell("number", Cell::text(&line.source_number))
                    .cell("line", Cell::text(&line.line_ref))
                    .cell(
                        "quantity",
                        Cell::text(line.quantity.normalize().to_string()),
                    )
                    .cell("open", Cell::text(line.open.normalize().to_string()))
                    .cell("unit", Cell::text(&line.unit))
            })
            .collect();
        let mut supply = FlexTable::new(
            "planning-item-supply-lines",
            self.supply.flex_columns(),
            rows,
        )
        .phone_table();
        self.supply.apply_to(&mut supply);
        supply.event = "supply_grid";
        supply.caption = "Supply";
        supply.framed = false;
        let rows = detail
            .stock_lines
            .iter()
            .map(|line| {
                FlexRow::new(&line.movement_ref)
                    .cell("movement", Cell::text(&line.movement_ref))
                    .cell(
                        "location",
                        Cell::text(line.location_code.as_deref().unwrap_or_default()),
                    )
                    .cell(
                        "lot",
                        Cell::text(line.lot_code.as_deref().unwrap_or_default()),
                    )
                    .cell("kind", Cell::text(&line.movement_kind))
                    .cell(
                        "quantity",
                        Cell::text(line.quantity.normalize().to_string()),
                    )
                    .cell("unit", Cell::text(&line.unit))
            })
            .collect();
        let mut stock =
            FlexTable::new("planning-item-stock-lines", self.stock.flex_columns(), rows)
                .phone_table();
        self.stock.apply_to(&mut stock);
        stock.event = "stock_grid";
        stock.caption = "Stock movements";
        stock.framed = false;
        let view = ItemView::of(
            &detail,
            Html::render(&supply).map_err(|_| Error::Internal)?,
            Html::render(&stock).map_err(|_| Error::Internal)?,
            pagination("planning-item-stock-pagination", counts)?,
        );
        view.render().map_err(|_| Error::Internal)
    }
}

impl LiveState<Scope, Error> for ListPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => self.state = list_state(values)?,
                LiveInput::Event(value) => pager_event(&mut self.state, value)?,
            }
            let html = self.body(request.db, request.scope).await?;
            Ok(LiveBody {
                html,
                query: self.state.to_params(),
                ..LiveBody::default()
            })
        })
    }
}

impl LiveState<Scope, Error> for ItemPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => self.state = list_state(values)?,
                LiveInput::Event(value) if value["type"] == "stock_grid" => {
                    let _ = self.stock.handle(
                        &params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?,
                    );
                }
                LiveInput::Event(value) if value["type"] == "supply_grid" => {
                    let _ = self.supply.handle(
                        &params::string_values_checked(value, params::FIELD_LIMIT)
                            .map_err(Error::refused)?,
                    );
                }
                LiveInput::Event(value) => pager_event(&mut self.state, value)?,
            }
            let html = self.body(request.db, request.scope).await?;
            Ok(LiveBody {
                html,
                query: self.state.to_params(),
                ..LiveBody::default()
            })
        })
    }
}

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
            match request.operation {
                "projections" => {
                    let html = ListPage::new(scope, company, request.query)?
                        .body(request.db, scope)
                        .await?;
                    Ok(PageBody {
                        html,
                        live: true,
                        title: None,
                    })
                }
                "item" => {
                    let item_ref = request
                        .path
                        .get("item")
                        .filter(|value| !value.is_empty())
                        .ok_or(Error::NotFound)?
                        .clone();
                    let mut page = ItemPage::new(scope, company, item_ref, request.query)?;
                    let html = page.body(request.db, scope).await?;
                    Ok(PageBody {
                        html,
                        live: true,
                        title: Some(page.item_ref),
                    })
                }
                _ => Err(Error::NotFound),
            }
        })
    }

    fn mount<'a>(&'a self, request: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let scope = request.scope.ok_or(Error::Unauthorized)?;
            let Some(company) = scope
                .current_company()
                .map(|id| id.get())
                .filter(|id| *id > 0)
            else {
                return Ok(None);
            };
            let state: Box<dyn LiveState<Scope, Error>> = match request.operation {
                "projections" => Box::new(ListPage::new(scope, company, request.query)?),
                "item" => {
                    let item_ref = request
                        .path
                        .get("item")
                        .filter(|value| !value.is_empty())
                        .ok_or(Error::NotFound)?
                        .clone();
                    Box::new(ItemPage::new(scope, company, item_ref, request.query)?)
                }
                _ => return Ok(None),
            };
            Ok(Some(state))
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
    pagination: String,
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
            pagination: String::new(),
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
    supply_table: Html,
    stock_table: Html,
    bom_lines: Vec<BomRow>,
    routing_lines: Vec<RoutingRow>,
    pagination: String,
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
            supply_table: Html::EMPTY,
            stock_table: Html::EMPTY,
            bom_lines: Vec::new(),
            routing_lines: Vec::new(),
            pagination: String::new(),
        }
    }

    fn of(detail: &ItemDetail, supply_table: Html, stock_table: Html, pagination: String) -> Self {
        Self {
            no_company: false,
            item_ref: detail.summary.item_ref.clone(),
            description: detail.summary.description.clone(),
            unit: detail.summary.unit.clone(),
            demand: detail.summary.demand.normalize().to_string(),
            supply: detail.summary.supply.normalize().to_string(),
            on_hand: detail.summary.on_hand.normalize().to_string(),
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
            supply_table,
            stock_table,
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
            pagination,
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
