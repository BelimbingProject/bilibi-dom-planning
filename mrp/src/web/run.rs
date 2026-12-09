//! One run: its inputs, messages, planned orders with firm and cancel, and
//! the item-by-item netting.
use super::{
    columns, flash_map, item_id, pager, payload, permits, render, state_of, Pages, ORDERS_SPEC,
    RUN_DESCRIPTION,
};
use crate::{
    authorize, operations, quantity,
    reads::{self, MessageRow, OrderRow, RunSummary},
    CANCEL, FIRM, PAGES, VIEW,
};
use askama::Template;
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, BuiltinColumn, Button, ConfirmDialog, FlexRow, FlexTable, Header,
    Html, IconButton, IconKind, ListColumns, ListState, PageCounts, StatusKind, TableEmpty,
};
use serde_json::{json, Value};
use std::collections::HashMap;

// ----------------------------------------------------------------- run page

enum Confirm {
    Firm(OrderRow),
    Cancel(OrderRow),
}

pub(super) struct RunPage {
    pages: Pages,
    tenant: i64,
    company: i64,
    run_id: i64,
    state: ListState,
    columns: ListColumns,
    line_columns: ListColumns,
    rows_changed: bool,
    shown: usize,
    may_firm: bool,
    may_cancel: bool,
    flash: Option<(StatusKind, String)>,
    notice: String,
    confirm: Option<Confirm>,
}

impl RunPage {
    pub(super) fn new(
        pages: Pages,
        scope: &Scope,
        company: i64,
        run_id: i64,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            pages,
            tenant: scope.tenant(),
            company,
            run_id,
            state: state_of(query, &ORDERS_SPEC)?,
            columns: columns(
                "planning-mrp-orders",
                vec![
                    BuiltinColumn::new("order", "Order"),
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("kind", "Kind"),
                    BuiltinColumn::new("quantity", "Quantity"),
                    BuiltinColumn::new("need", "Need"),
                    BuiltinColumn::new("start", "Start"),
                    BuiltinColumn::new("status", "Status"),
                ],
            )?,
            line_columns: columns(
                "planning-mrp-lines",
                vec![
                    BuiltinColumn::new("level", "Level"),
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("source", "Source"),
                    BuiltinColumn::new("gross", "Gross"),
                    BuiltinColumn::new("on_hand", "On hand"),
                    BuiltinColumn::new("supply", "Supply"),
                    BuiltinColumn::new("net", "Net"),
                    BuiltinColumn::new("planned", "Planned"),
                    BuiltinColumn::new("start", "Start"),
                ],
            )?,
            rows_changed: true,
            shown: 0,
            may_firm: false,
            may_cancel: false,
            flash: None,
            notice: String::new(),
            confirm: None,
        })
    }

    fn call<'a>(
        scope: &'a Scope,
        credential: &'a str,
        event: &'a str,
        contract: &'static str,
    ) -> Call<'a> {
        Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        }
    }

    async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        value: &Value,
    ) -> Result<()> {
        let get = |key: &str| value.get(key).and_then(Value::as_str);
        match get("type").ok_or(Error::Invalid)? {
            "filters" => self.state.apply_filters(
                &params::form_values_checked(value, FILTERS_FORM, params::FIELD_LIMIT)
                    .map_err(Error::refused)?,
            ),
            "page" => self.state.put_page(get("page")),
            "grid" => {
                let _ = self.columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.rows_changed = false;
            }
            "lines_grid" => {
                let _ = self.line_columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.rows_changed = false;
            }
            "clear-flash" => self.flash = None,
            "request_firm" | "request_cancel" => {
                let id = get("key")
                    .unwrap_or_default()
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                let client = db.get().await?;
                authorize(
                    &**client,
                    scope,
                    self.company,
                    if get("type") == Some("request_firm") {
                        FIRM
                    } else {
                        CANCEL
                    },
                )
                .await?;
                let order = reads::order(&**client, self.tenant, self.company, id).await?;
                self.confirm = Some(if get("type") == Some("request_firm") {
                    Confirm::Firm(order)
                } else {
                    Confirm::Cancel(order)
                });
            }
            "cancel_confirm" => self.confirm = None,
            "firm" | "cancel" => {
                let action = get("type").unwrap_or_default();
                let Some(confirm) = self.confirm.take() else {
                    return Ok(());
                };
                let order = match confirm {
                    Confirm::Firm(order) if action == "firm" => order,
                    Confirm::Cancel(order) if action == "cancel" => order,
                    other => {
                        self.confirm = Some(other);
                        return Ok(());
                    }
                };
                let contract = if action == "firm" {
                    operations::ORDER_FIRM
                } else {
                    operations::ORDER_CANCEL
                };
                let result = self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, action, contract),
                        json!({"company_id": self.company, "order_id": order.id, "version": order.version}),
                    )
                    .await;
                match result {
                    Ok(value) => {
                        let via = payload(&value).get("firmed_via").and_then(Value::as_str);
                        self.flash = Some((
                            StatusKind::Success,
                            match via {
                                Some("port") => format!("{} was firmed through its owning Domain.", order.order_number),
                                Some("event") => format!("{} was firmed and Planning recorded the event for its owning Domain.", order.order_number),
                                _ => format!("{} was cancelled.", order.order_number),
                            },
                        ));
                    }
                    Err(other) => self.flash = Some((StatusKind::Error, other.to_string())),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    pub(super) async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<String> {
        let client = db.get().await?;
        authorize(&**client, scope, self.company, VIEW).await?;
        self.may_firm = permits(&**client, scope, self.company, FIRM).await;
        self.may_cancel = permits(&**client, scope, self.company, CANCEL).await;
        let run = reads::run(&**client, self.tenant, self.company, self.run_id).await?;
        let messages = reads::messages(&**client, self.tenant, self.company, self.run_id).await?;
        let lines = reads::lines(&**client, self.tenant, self.company, self.run_id).await?;
        let limit = i64::try_from(self.state.page_size).map_err(|_| Error::Invalid)?;
        let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
        let (mut orders, mut order_total) = reads::orders(
            &**client,
            self.tenant,
            self.company,
            self.run_id,
            limit,
            offset,
        )
        .await?;
        let mut counts = PageCounts::new(
            self.state.page,
            self.state.page_size,
            u64::try_from(order_total).unwrap_or(0),
        );
        if self.state.clamp_to_last_page(counts.total_pages, true) {
            let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
            (orders, order_total) = reads::orders(
                &**client,
                self.tenant,
                self.company,
                self.run_id,
                limit,
                offset,
            )
            .await?;
            counts = PageCounts::new(
                self.state.page,
                self.state.page_size,
                u64::try_from(order_total).unwrap_or(0),
            );
        }
        self.shown = orders.len();
        if self.rows_changed {
            self.columns
                .load(&orders, |order| order.order_number.clone());
            self.line_columns.load(&lines, |line| line.item_ref.clone());
        }

        let mut rows = Vec::with_capacity(orders.len());
        for order in &orders {
            let kind = match order.order_kind.as_str() {
                "batch" => "Batch",
                "transfer" => "Transfer",
                _ => "Purchase",
            };
            let mut row = FlexRow::new(order.order_number.clone())
                .cell("order", bilibi_ui::Cell::text(&order.order_number))
                .cell("item", bilibi_ui::Cell::text(&order.item_ref))
                .cell("kind", bilibi_ui::Cell::text(kind))
                .cell("quantity", bilibi_ui::Cell::text(quantity(order.quantity)))
                .cell("need", bilibi_ui::Cell::text(&order.need_date))
                .cell("start", bilibi_ui::Cell::text(&order.start_date))
                .slot("status", render(&status_badge(order))?);
            row.actions = self.order_actions(order)?;
            row.dom_id = Some(format!("mrp-order-{}", order.id));
            rows.push(row);
        }
        let mut table = FlexTable::new("mrp-orders", self.columns.flex_columns(), rows);
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.add_query = &self.columns.add_query;
        table.caption = "Planned orders";
        table.framed = false;
        table.actions = self.may_firm || self.may_cancel;
        table.phone_columns = vec!["order", "item", "quantity", "status"];
        if order_total == 0 {
            table.empty = Some(TableEmpty::Content(Html::text(
                "This run planned no orders: demand was covered by stock and open supply, or there was no demand.",
            )));
        }

        let mut line_rows = Vec::with_capacity(lines.len());
        for line in &lines {
            let mut row = FlexRow::new(line.item_ref.clone())
                .cell("level", bilibi_ui::Cell::text(line.level.to_string()))
                .cell("item", bilibi_ui::Cell::text(&line.item_ref))
                .cell("source", bilibi_ui::Cell::text(&line.source))
                .cell("gross", bilibi_ui::Cell::text(quantity(line.gross)))
                .cell("on_hand", bilibi_ui::Cell::text(quantity(line.on_hand)))
                .cell("supply", bilibi_ui::Cell::text(quantity(line.supply)))
                .cell("net", bilibi_ui::Cell::text(quantity(line.net)))
                .cell("planned", bilibi_ui::Cell::text(quantity(line.planned)))
                .cell(
                    "start",
                    bilibi_ui::Cell::text(line.start_date.clone().unwrap_or_default()),
                );
            row.dom_id = Some(format!("mrp-line-{}", item_id(&line.item_ref)));
            line_rows.push(row);
        }
        let mut lines_table =
            FlexTable::new("mrp-lines", self.line_columns.flex_columns(), line_rows);
        lines_table.zoom = self.line_columns.zoom;
        lines_table.event = "lines_grid";
        lines_table.caption = "Item by item";
        lines_table.framed = false;
        if lines.is_empty() {
            lines_table.empty = Some(TableEmpty::Content(Html::text(
                "This run planned no items.",
            )));
        }

        let mut messages_html = Html::EMPTY;
        for message in &messages {
            messages_html.push(&render_message(message)?);
        }

        let header = render(&Header {
            title: Html::text(&format!("Run {}", run.run_number)),
            subtitle: RUN_DESCRIPTION,
            actions: render(&Button {
                href: "/planning/mrp",
                body: Html::text("All runs"),
                ..Button::default()
            })?,
            ..Header::default()
        })?;
        let facts = render_facts(&run)?;
        let view = RunView {
            no_company: false,
            header: header.to_string(),
            flash: flash_map(&self.flash)?,
            notice: self.notice.clone(),
            facts: facts.to_string(),
            messages: messages_html.to_string(),
            orders_table: render(&table)?.to_string(),
            orders_pagination: pager("mrp-orders-pagination", counts, "filters", "page")?,
            lines_table: render(&lines_table)?.to_string(),
            dialogs: self.dialogs()?.to_string(),
        };
        view.render().map_err(|_| Error::Internal)
    }

    fn order_actions(&self, order: &OrderRow) -> Result<Html> {
        if order.status != "planned" {
            return Ok(Html::EMPTY);
        }
        let mut html = Html::EMPTY;
        if self.may_firm {
            html.push(&render(&IconButton {
                id: &format!("mrp-order-{}-firm", order.id),
                kind: IconKind::Neutral,
                event: "request_firm",
                name: "key",
                value: &order.id.to_string(),
                ..IconButton::new("confirm", "Firm this order")
            })?);
        }
        if self.may_cancel {
            html.push(&render(&IconButton {
                id: &format!("mrp-order-{}-cancel", order.id),
                kind: IconKind::Danger,
                event: "request_cancel",
                name: "key",
                value: &order.id.to_string(),
                ..IconButton::new("close", "Cancel this order")
            })?);
        }
        Ok(html)
    }

    fn dialogs(&self) -> Result<Html> {
        let Some(confirm) = &self.confirm else {
            return Ok(Html::EMPTY);
        };
        let (order, firm) = match confirm {
            Confirm::Firm(order) => (order, true),
            Confirm::Cancel(order) => (order, false),
        };
        let consequence = if firm {
            format!("Firm {}?", order.order_number)
        } else {
            format!("Cancel {}?", order.order_number)
        };
        let detail = if firm {
            "Firming turns it into a real order in the Domain that owns it. When that Domain is mounted Planning asks its port; otherwise Planning records an event for it to read. This cannot be undone here."
        } else {
            "The planned order is dropped. Nothing was created in another Domain, so this cannot be undone. You can plan it again with a new run."
        };
        render(&ConfirmDialog {
            id: "mrp-order-confirm",
            consequence: &consequence,
            detail,
            confirm: if firm { "Firm" } else { "Cancel order" },
            working: if firm { "Firming…" } else { "Cancelling…" },
            confirm_event: if firm { "firm" } else { "cancel" },
            cancel_event: "cancel_confirm",
        })
    }
}

fn status_badge(order: &OrderRow) -> Badge<'_> {
    let (kind, label) = match order.status.as_str() {
        "firmed" => (BadgeKind::Success, "Firmed"),
        "cancelled" => (BadgeKind::Neutral, "Cancelled"),
        _ => (BadgeKind::Plain, "Planned"),
    };
    Badge::status(kind, label)
}

fn render_message(message: &MessageRow) -> Result<Html> {
    let label = match message.kind.as_str() {
        "no_bom" => "No BOM",
        "bom_cycle" => "BOM cycle",
        "depth_limit" => "Depth limit",
        "item_limit" => "Item limit",
        "quantity_precision" => "Quantity precision",
        _ => "Message",
    };
    let mut html = Html::EMPTY;
    html.push(&render(&bilibi_ui::Badge::status(
        BadgeKind::Warning,
        label,
    ))?);
    html.push(&Html::text(&format!(
        " {} (level {}) {}",
        message.item_ref, message.level, message.message
    )));
    Ok(html)
}

fn render_facts(run: &RunSummary) -> Result<Html> {
    let mut html = Html::EMPTY;
    let facts = [
        ("As of", run.as_of.clone()),
        ("Horizon", format!("{} days", run.horizon_days)),
        (
            "Item filter",
            if run.item_filter.is_empty() {
                "Every item".into()
            } else {
                run.item_filter.clone()
            },
        ),
        ("Items planned", run.items.to_string()),
        ("Planned orders", run.planned_orders.to_string()),
        ("Messages", run.messages.to_string()),
        ("Recorded", run.created_at.clone()),
    ];
    for (label, value) in facts {
        html.push(&Html::text(&format!("{label}: {value} · ")));
    }
    Ok(html)
}

impl LiveState<Scope, Error> for RunPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => self.state = state_of(values, &ORDERS_SPEC)?,
                LiveInput::Event(value) => {
                    self.event(request.db, request.scope, request.credential, value)
                        .await?
                }
            }
            let html = self.body(request.db, request.scope).await?;
            Ok(LiveBody {
                html,
                query: self.state.to_params(),
                rows: self.shown,
                notice: self.notice.clone(),
                ..LiveBody::default()
            })
        })
    }
}

#[derive(Template)]
#[template(path = "mrp_run.html")]
pub(super) struct RunView {
    no_company: bool,
    header: String,
    flash: String,
    notice: String,
    facts: String,
    messages: String,
    orders_table: String,
    orders_pagination: String,
    lines_table: String,
    dialogs: String,
}

impl RunView {
    pub(super) fn no_company() -> Self {
        Self {
            no_company: true,
            header: String::new(),
            flash: String::new(),
            notice: String::new(),
            facts: String::new(),
            messages: String::new(),
            orders_table: String::new(),
            orders_pagination: String::new(),
            lines_table: String::new(),
            dialogs: String::new(),
        }
    }
}
