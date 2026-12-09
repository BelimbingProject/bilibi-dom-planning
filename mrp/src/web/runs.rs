//! The runs page: record a run, read past runs, and curate item policy.
use super::{
    columns, decimal, flash_map, form_values, integer, item_id, pager, payload, permits, render,
    state_of, text, Pages, RUNS_DESCRIPTION, RUNS_SPEC,
};
use crate::{
    authorize, operations, quantity,
    reads::{self, PolicyRow},
    PAGES, RUN, VIEW,
};
use askama::Template;
use bilibi_agent_api::page::Call;
use bilibi_agent_api::Error as ContractError;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    list_state::FILTERS_FORM,
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, BuiltinColumn, Button, ButtonVariant, Choice, ConfirmDialog, Field, FlexRow, FlexTable,
    Form, Header, Html, IconButton, IconKind, InputKind, ListColumns, ListState, Modal, PageCounts,
    RecordLink, RowMode, StatusKind, TableEmpty,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

// ---------------------------------------------------------------- runs page

#[derive(Clone)]
struct RunDraft {
    as_of: String,
    horizon_days: String,
    item_filter: String,
    lead_time_days: String,
    lot_size: String,
    minimum_order_quantity: String,
    safety_stock: String,
    errors: BTreeMap<String, Vec<String>>,
}

impl Default for RunDraft {
    fn default() -> Self {
        Self {
            as_of: jiff::Timestamp::now()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date()
                .to_string(),
            horizon_days: "30".into(),
            item_filter: String::new(),
            lead_time_days: "0".into(),
            lot_size: "0".into(),
            minimum_order_quantity: "0".into(),
            safety_stock: "0".into(),
            errors: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
struct PolicyDraft {
    item_ref: String,
    source: String,
    lead_time_days: String,
    lot_size: String,
    minimum_order_quantity: String,
    safety_stock: String,
    from_company_id: String,
    errors: BTreeMap<String, Vec<String>>,
}

impl Default for PolicyDraft {
    fn default() -> Self {
        Self {
            item_ref: String::new(),
            source: "auto".into(),
            lead_time_days: "0".into(),
            lot_size: "0".into(),
            minimum_order_quantity: "0".into(),
            safety_stock: "0".into(),
            from_company_id: String::new(),
            errors: BTreeMap::new(),
        }
    }
}

pub(super) struct RunsPage {
    pages: Pages,
    tenant: i64,
    company: i64,
    state: ListState,
    columns: ListColumns,
    policy_columns: ListColumns,
    rows_changed: bool,
    policies_changed: bool,
    shown: usize,
    may_run: bool,
    flash: Option<(StatusKind, String)>,
    notice: String,
    run: RunDraft,
    policy: Option<PolicyDraft>,
    remove: Option<String>,
}

impl RunsPage {
    pub(super) fn new(
        pages: Pages,
        scope: &Scope,
        company: i64,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            pages,
            tenant: scope.tenant(),
            company,
            state: state_of(query, &RUNS_SPEC)?,
            columns: columns(
                "planning-mrp-runs",
                vec![
                    BuiltinColumn::new("number", "Run"),
                    BuiltinColumn::new("as_of", "As of"),
                    BuiltinColumn::new("horizon", "Horizon (days)"),
                    BuiltinColumn::new("items", "Items"),
                    BuiltinColumn::new("orders", "Planned orders"),
                    BuiltinColumn::new("messages", "Messages"),
                    BuiltinColumn::new("created", "Created"),
                ],
            )?,
            policy_columns: columns(
                "planning-mrp-policies",
                vec![
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("source", "Source"),
                    BuiltinColumn::new("lead", "Lead time (days)"),
                    BuiltinColumn::new("lot", "Lot size"),
                    BuiltinColumn::new("minimum", "Minimum"),
                    BuiltinColumn::new("safety", "Safety stock"),
                ],
            )?,
            rows_changed: true,
            policies_changed: true,
            shown: 0,
            may_run: false,
            flash: None,
            notice: String::new(),
            run: RunDraft::default(),
            policy: None,
            remove: None,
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
        self.notice.clear();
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
            "policies_grid" => {
                let _ = self.policy_columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.policies_changed = false;
            }
            "clear-flash" => {
                if self
                    .flash
                    .as_ref()
                    .is_some_and(|(_, message)| get("key") == Some(message))
                {
                    self.flash = None;
                }
            }
            "run" => {
                let values = form_values(value, "run")?;
                self.run = RunDraft {
                    as_of: text(&values, "as_of"),
                    horizon_days: text(&values, "horizon_days"),
                    item_filter: text(&values, "item_filter"),
                    lead_time_days: text(&values, "default_lead_time_days"),
                    lot_size: text(&values, "default_lot_size"),
                    minimum_order_quantity: text(&values, "default_minimum_order_quantity"),
                    safety_stock: text(&values, "default_safety_stock"),
                    errors: BTreeMap::new(),
                };
                let input = json!({
                    "company_id": self.company,
                    "as_of": self.run.as_of,
                    "horizon_days": integer(&values, "horizon_days", 30)?,
                    "item_filter": self.run.item_filter,
                    "default_lead_time_days": integer(&values, "default_lead_time_days", 0)?,
                    "default_lot_size": decimal(&values, "default_lot_size")?.normalize().to_string(),
                    "default_minimum_order_quantity": decimal(&values, "default_minimum_order_quantity")?.normalize().to_string(),
                    "default_safety_stock": decimal(&values, "default_safety_stock")?.normalize().to_string(),
                });
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "run", operations::RUN_CREATE),
                        input,
                    )
                    .await
                {
                    Ok(value) => {
                        let answer = payload(&value);
                        self.run = RunDraft::default();
                        self.flash = Some((
                            StatusKind::Success,
                            format!(
                                "Run {} recorded {} planned orders.",
                                answer
                                    .get("run_number")
                                    .and_then(Value::as_str)
                                    .unwrap_or(""),
                                answer
                                    .get("planned_orders")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0)
                            ),
                        ));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.run.errors = fields;
                        self.notice = "Check the run form.".into();
                    }
                    Err(other) => {
                        self.flash = Some((StatusKind::Error, other.to_string()));
                    }
                }
            }
            "open_policy" => {
                let client = db.get().await?;
                authorize(&**client, scope, self.company, RUN).await?;
                self.policy = Some(PolicyDraft::default())
            }
            "edit_policy" => {
                let item = get("key").unwrap_or_default();
                let client = db.get().await?;
                authorize(&**client, scope, self.company, RUN).await?;
                if let Some(row) = reads::policy(&**client, self.tenant, self.company, item).await?
                {
                    self.policy = Some(PolicyDraft {
                        item_ref: row.item_ref,
                        source: row.source,
                        lead_time_days: row.lead_time_days.to_string(),
                        lot_size: quantity(row.lot_size),
                        minimum_order_quantity: quantity(row.minimum_order_quantity),
                        safety_stock: quantity(row.safety_stock),
                        from_company_id: row
                            .from_company_id
                            .map(|id| id.to_string())
                            .unwrap_or_default(),
                        errors: BTreeMap::new(),
                    });
                }
            }
            "close_policy" => self.policy = None,
            "save_policy" => {
                let values = form_values(value, "policy")?;
                let from = text(&values, "from_company_id");
                let draft = PolicyDraft {
                    item_ref: text(&values, "item_ref"),
                    source: text(&values, "source"),
                    lead_time_days: text(&values, "lead_time_days"),
                    lot_size: text(&values, "lot_size"),
                    minimum_order_quantity: text(&values, "minimum_order_quantity"),
                    safety_stock: text(&values, "safety_stock"),
                    from_company_id: from.clone(),
                    errors: BTreeMap::new(),
                };
                let mut input = json!({
                    "company_id": self.company,
                    "item_ref": draft.item_ref,
                    "source": draft.source,
                    "lead_time_days": integer(&values, "lead_time_days", 0)?,
                    "lot_size": decimal(&values, "lot_size")?.normalize().to_string(),
                    "minimum_order_quantity": decimal(&values, "minimum_order_quantity")?.normalize().to_string(),
                    "safety_stock": decimal(&values, "safety_stock")?.normalize().to_string(),
                });
                if !from.trim().is_empty() {
                    input["from_company_id"] =
                        json!(from.trim().parse::<i64>().map_err(|_| Error::Invalid)?);
                }
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "save_policy", operations::POLICY_SET),
                        input,
                    )
                    .await
                {
                    Ok(_) => {
                        self.policy = None;
                        self.flash =
                            Some((StatusKind::Success, "The item policy was saved.".into()));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.policy = Some(PolicyDraft {
                            errors: fields,
                            ..draft
                        });
                    }
                    Err(other) => {
                        self.policy = Some(draft);
                        self.flash = Some((StatusKind::Error, other.to_string()));
                    }
                }
            }
            "request_remove_policy" => {
                let client = db.get().await?;
                authorize(&**client, scope, self.company, RUN).await?;
                self.remove = Some(get("key").unwrap_or_default().to_owned())
            }
            "cancel_policy" => self.remove = None,
            "remove_policy" => {
                let Some(item) = self.remove.clone() else {
                    return Ok(());
                };
                let result = self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(
                            scope,
                            credential,
                            "remove_policy",
                            operations::POLICY_REMOVE,
                        ),
                        json!({"company_id": self.company, "item_ref": item}),
                    )
                    .await;
                match result {
                    Ok(_) => {
                        self.remove = None;
                        self.flash =
                            Some((StatusKind::Success, "The item policy was removed.".into()));
                    }
                    Err(other) => self.flash = Some((StatusKind::Error, other.to_string())),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn run_fields(&self) -> Vec<Field> {
        let errors = |key: &str| self.run.errors.get(key).cloned().unwrap_or_default();
        vec![
            Field::in_form("run", "as_of")
                .id("mrp-run-as-of")
                .label("Planning date")
                .kind(InputKind::Date)
                .value(self.run.as_of.clone())
                .errors(errors("as_of"))
                .required(),
            Field::in_form("run", "horizon_days")
                .id("mrp-run-horizon")
                .label("Horizon (days)")
                .value(self.run.horizon_days.clone())
                .hint("Open demand is dated at the end of this horizon.")
                .errors(errors("horizon_days"))
                .required(),
            Field::in_form("run", "item_filter")
                .id("mrp-run-filter")
                .label("Item (optional)")
                .value(self.run.item_filter.clone())
                .hint("Plan only this item's independent demand; its components still explode."),
            Field::in_form("run", "default_lead_time_days")
                .id("mrp-run-lead")
                .label("Default lead time (days)")
                .value(self.run.lead_time_days.clone()),
            Field::in_form("run", "default_lot_size")
                .id("mrp-run-lot")
                .label("Default lot size")
                .value(self.run.lot_size.clone())
                .hint("Round up to this multiple; 0 is lot for lot."),
            Field::in_form("run", "default_minimum_order_quantity")
                .id("mrp-run-minimum")
                .label("Default minimum order")
                .value(self.run.minimum_order_quantity.clone()),
            Field::in_form("run", "default_safety_stock")
                .id("mrp-run-safety")
                .label("Default safety stock")
                .value(self.run.safety_stock.clone()),
        ]
    }

    pub(super) async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<String> {
        let client = db.get().await?;
        authorize(&**client, scope, self.company, VIEW).await?;
        self.may_run = permits(&**client, scope, self.company, RUN).await;
        let limit = i64::try_from(self.state.page_size).map_err(|_| Error::Invalid)?;
        let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
        let (mut runs, mut total) =
            reads::runs(&**client, self.tenant, self.company, limit, offset).await?;
        let mut counts = PageCounts::new(
            self.state.page,
            self.state.page_size,
            u64::try_from(total).unwrap_or(0),
        );
        if self.state.clamp_to_last_page(counts.total_pages, true) {
            let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
            (runs, total) =
                reads::runs(&**client, self.tenant, self.company, limit, offset).await?;
            counts = PageCounts::new(
                self.state.page,
                self.state.page_size,
                u64::try_from(total).unwrap_or(0),
            );
        }
        self.shown = runs.len();
        if self.rows_changed {
            self.columns.load(&runs, |run| run.run_number.clone());
        }
        let policies = reads::policies(&**client, self.tenant, self.company).await?;
        if self.policies_changed {
            self.policy_columns
                .load(&policies, |policy| policy.item_ref.clone());
        }
        let compact = self.columns.mode() == RowMode::Compact;
        let mut rows = Vec::with_capacity(runs.len());
        for run in &runs {
            let href = format!("/planning/mrp/{}", run.id);
            let mut row = FlexRow::new(run.run_number.clone())
                .slot(
                    "number",
                    render(&RecordLink {
                        workspace: false,
                        kind: "planning/mrp",
                        record_id: &run.run_number,
                        href: &href,
                        class: "",
                        body: Html::text(&run.run_number),
                    })?,
                )
                .cell("as_of", bilibi_ui::Cell::text(&run.as_of))
                .cell(
                    "horizon",
                    bilibi_ui::Cell::text(run.horizon_days.to_string()),
                )
                .cell("items", bilibi_ui::Cell::text(run.items.to_string()))
                .cell(
                    "orders",
                    bilibi_ui::Cell::text(run.planned_orders.to_string()),
                )
                .cell("messages", bilibi_ui::Cell::text(run.messages.to_string()))
                .cell(
                    "created",
                    bilibi_ui::Cell::text(if compact {
                        run.created_at.split(' ').next().unwrap_or("").to_owned()
                    } else {
                        run.created_at.clone()
                    }),
                );
            row.dom_id = Some(format!("mrp-run-{}", run.id));
            rows.push(row);
        }
        let mut table = FlexTable::new("mrp-runs", self.columns.flex_columns(), rows);
        table.zoom = self.columns.zoom;
        table.suggestions = self.columns.flex_suggestions();
        table.add_query = &self.columns.add_query;
        table.caption = "MRP runs";
        table.framed = false;
        if total == 0 {
            table.empty = Some(TableEmpty::Content(Html::text(
                "No MRP run recorded for this company yet.",
            )));
        }

        let mut policy_rows = Vec::with_capacity(policies.len());
        for policy in &policies {
            let mut row = FlexRow::new(policy.item_ref.clone())
                .cell("item", bilibi_ui::Cell::text(&policy.item_ref))
                .cell("source", bilibi_ui::Cell::text(&policy.source))
                .cell(
                    "lead",
                    bilibi_ui::Cell::text(policy.lead_time_days.to_string()),
                )
                .cell("lot", bilibi_ui::Cell::text(quantity(policy.lot_size)))
                .cell(
                    "minimum",
                    bilibi_ui::Cell::text(quantity(policy.minimum_order_quantity)),
                )
                .cell(
                    "safety",
                    bilibi_ui::Cell::text(quantity(policy.safety_stock)),
                );
            row.actions = self.policy_actions(policy)?;
            row.dom_id = Some(format!("mrp-policy-{}", item_id(&policy.item_ref)));
            policy_rows.push(row);
        }
        let mut policies_table = FlexTable::new(
            "mrp-policies",
            self.policy_columns.flex_columns(),
            policy_rows,
        );
        policies_table.event = "policies_grid";
        policies_table.zoom = self.policy_columns.zoom;
        policies_table.caption = "Item planning policy";
        policies_table.framed = false;
        policies_table.actions = self.may_run;
        if policies.is_empty() {
            policies_table.empty = Some(TableEmpty::Content(Html::text(
                "No item policy yet: every item uses the run defaults.",
            )));
        }

        let header = render(&Header {
            title: Html::text("Material requirements planning"),
            subtitle: RUNS_DESCRIPTION,
            actions: if self.may_run {
                render(&Button {
                    id: "mrp-open-policy",
                    event: "open_policy",
                    body: Html::text("Add item policy"),
                    ..Button::default()
                })?
            } else {
                Html::EMPTY
            },
            ..Header::default()
        })?;
        let view = RunsView {
            no_company: false,
            header: header.to_string(),
            flash: flash_map(&self.flash)?,
            notice: self.notice.clone(),
            may_run: self.may_run,
            run_fields: self.run_fields(),
            runs_table: render(&table)?.to_string(),
            runs_pagination: pager("mrp-runs-pagination", counts, "filters", "page")?,
            policies_table: render(&policies_table)?.to_string(),
            dialogs: self.dialogs()?.to_string(),
        };
        view.render().map_err(|_| Error::Internal)
    }

    fn policy_actions(&self, policy: &PolicyRow) -> Result<Html> {
        if !self.may_run {
            return Ok(Html::EMPTY);
        }
        let mut html = Html::EMPTY;
        html.push(&render(&IconButton {
            id: &format!("mrp-policy-{}-edit", item_id(&policy.item_ref)),
            kind: IconKind::Neutral,
            event: "edit_policy",
            name: "key",
            value: &policy.item_ref,
            ..IconButton::new("edit", "Edit policy")
        })?);
        html.push(&render(&IconButton {
            id: &format!("mrp-policy-{}-remove", item_id(&policy.item_ref)),
            kind: IconKind::Danger,
            event: "request_remove_policy",
            name: "key",
            value: &policy.item_ref,
            ..IconButton::new("archive", "Remove policy")
        })?);
        Ok(html)
    }

    fn dialogs(&self) -> Result<Html> {
        let mut html = Html::EMPTY;
        if let Some(policy) = &self.policy {
            let errors = |key: &str| policy.errors.get(key).cloned().unwrap_or_default();
            let sources = ["auto", "make", "buy", "transfer"]
                .into_iter()
                .map(|source| Choice::new(source, source))
                .collect();
            let fields = vec![
                if policy.item_ref.is_empty() {
                    Field::in_form("policy", "item_ref")
                        .id("mrp-policy-item")
                        .label("Item")
                        .value(policy.item_ref.clone())
                        .errors(errors("item_ref"))
                        .required()
                } else {
                    Field::in_form("policy", "item_ref")
                        .id("mrp-policy-item")
                        .label("Item")
                        .value(policy.item_ref.clone())
                        .errors(errors("item_ref"))
                        .readonly()
                },
                Field::in_form("policy", "source")
                    .id("mrp-policy-source")
                    .label("Source")
                    .kind(InputKind::Select)
                    .options(sources)
                    .value(policy.source.clone())
                    .errors(errors("source")),
                Field::in_form("policy", "lead_time_days")
                    .id("mrp-policy-lead")
                    .label("Lead time (days)")
                    .value(policy.lead_time_days.clone())
                    .errors(errors("lead_time_days")),
                Field::in_form("policy", "lot_size")
                    .id("mrp-policy-lot")
                    .label("Lot size")
                    .value(policy.lot_size.clone())
                    .errors(errors("lot_size")),
                Field::in_form("policy", "minimum_order_quantity")
                    .id("mrp-policy-minimum")
                    .label("Minimum order quantity")
                    .value(policy.minimum_order_quantity.clone())
                    .errors(errors("minimum_order_quantity")),
                Field::in_form("policy", "safety_stock")
                    .id("mrp-policy-safety")
                    .label("Safety stock")
                    .value(policy.safety_stock.clone())
                    .errors(errors("safety_stock")),
                Field::in_form("policy", "from_company_id")
                    .id("mrp-policy-from")
                    .label("From company (transfer)")
                    .value(policy.from_company_id.clone())
                    .errors(errors("from_company_id")),
            ];
            let mut body = Html::EMPTY;
            for field in &fields {
                body.push(&render(field)?);
            }
            let mut actions = render(&Button {
                event: "close_policy",
                button_type: "button",
                body: Html::text("Cancel"),
                ..Button::default()
            })?;
            actions.push(&render(&Button {
                variant: ButtonVariant::Primary,
                button_type: "submit",
                working: "Saving…",
                body: Html::text("Save policy"),
                ..Button::default()
            })?);
            let form = render(&Form {
                id: "mrp-policy-form",
                event: "save_policy",
                body,
                actions,
                ..Form::default()
            })?;
            html.push(&render(&Modal {
                id: "mrp-policy-dialog",
                title: "Item planning policy",
                description:
                    "Lead time, lot size, minimum, safety stock and where the order comes from.",
                cancel_event: "close_policy",
                body: form,
                ..Modal::default()
            })?);
        }
        if let Some(item) = &self.remove {
            html.push(&render(&ConfirmDialog {
                id: "mrp-policy-remove-confirm",
                consequence: &format!("Remove the policy for {item}?"),
                detail: "The item goes back to the run defaults. Its past runs are unchanged.",
                confirm: "Remove",
                working: "Removing…",
                confirm_event: "remove_policy",
                cancel_event: "cancel_policy",
            })?);
        }
        Ok(html)
    }
}

impl LiveState<Scope, Error> for RunsPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            self.policies_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => self.state = state_of(values, &RUNS_SPEC)?,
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
#[template(path = "mrp_runs.html")]
pub(super) struct RunsView {
    no_company: bool,
    header: String,
    flash: String,
    notice: String,
    may_run: bool,
    run_fields: Vec<Field>,
    runs_table: String,
    runs_pagination: String,
    policies_table: String,
    dialogs: String,
}

impl RunsView {
    pub(super) fn no_company() -> Self {
        Self {
            no_company: true,
            header: String::new(),
            flash: String::new(),
            notice: String::new(),
            may_run: false,
            run_fields: Vec::new(),
            runs_table: String::new(),
            runs_pagination: String::new(),
            policies_table: String::new(),
            dialogs: String::new(),
        }
    }
}
