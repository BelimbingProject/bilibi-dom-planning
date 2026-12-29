//! The schedules page: sequence an MRP run, read past schedules, and curate
//! machines, their calendar, sequence attributes and the changeover matrix.
use super::{
    columns, decimal, flash_map, form_values, integer, item_id, pager, payload, permits, render,
    state_of, text, Pages, SCHEDULES_SPEC,
};
use crate::{
    authorize, operations, quantity,
    reads::{self, MachineRow, MrpRunRow, PlannedOrderRow},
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
    params, BuiltinColumn, Choice, ConfirmDialog, Field, FlexRow, FlexTable, Header, Html,
    IconButton, IconKind, InputKind, ListColumns, ListState, PageCounts, RecordLink, StatusKind,
    TableEmpty,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone)]
struct ScheduleDraft {
    mrp_run_id: String,
    as_of: String,
    horizon_days: String,
    errors: BTreeMap<String, Vec<String>>,
}

impl Default for ScheduleDraft {
    fn default() -> Self {
        Self {
            mrp_run_id: String::new(),
            as_of: jiff::Timestamp::now()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date()
                .to_string(),
            horizon_days: "30".into(),
            errors: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Default)]
struct MachineDraft {
    machine_ref: String,
    name: String,
    work_centre_ref: String,
    minutes_per_day: String,
    errors: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
struct CalendarDraft {
    machine_ref: String,
    calendar_date: String,
    available_minutes: String,
    errors: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
struct ChangeoverDraft {
    attribute_code: String,
    from_value: String,
    to_value: String,
    minutes: String,
    errors: BTreeMap<String, Vec<String>>,
}

#[derive(Clone, Default)]
struct AttributeDraft {
    planned_order_id: String,
    attribute_code: String,
    attribute_value: String,
    errors: BTreeMap<String, Vec<String>>,
}

pub(super) struct SchedulesPage {
    pages: Pages,
    tenant: i64,
    company: i64,
    state: ListState,
    columns: ListColumns,
    machine_columns: ListColumns,
    changeover_columns: ListColumns,
    attribute_columns: ListColumns,
    rows_changed: bool,
    machines_changed: bool,
    changeovers_changed: bool,
    attributes_changed: bool,
    shown: usize,
    may_run: bool,
    flash: Option<(StatusKind, String)>,
    notice: Option<(StatusKind, String)>,
    schedule: ScheduleDraft,
    machine: MachineDraft,
    calendar: CalendarDraft,
    changeover: ChangeoverDraft,
    attribute: AttributeDraft,
    remove_changeover: Option<(String, String, String)>,
}

impl SchedulesPage {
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
            state: state_of(query, &SCHEDULES_SPEC)?,
            columns: columns(
                "planning-sequencing-schedules",
                vec![
                    BuiltinColumn::new("number", "Schedule"),
                    BuiltinColumn::new("run", "MRP run"),
                    BuiltinColumn::new("as_of", "As of"),
                    BuiltinColumn::new("horizon", "Horizon (days)").right(),
                    BuiltinColumn::new("jobs", "Jobs").right(),
                    BuiltinColumn::new("unscheduled", "Unscheduled").right(),
                    BuiltinColumn::new("changeover", "Changeover (min)").right(),
                    BuiltinColumn::new("created", "Created"),
                ],
            )?,
            machine_columns: columns(
                "planning-sequencing-machines",
                vec![
                    BuiltinColumn::new("machine", "Machine"),
                    BuiltinColumn::new("name", "Name"),
                    BuiltinColumn::new("work_centre", "Work centre"),
                    BuiltinColumn::new("capacity", "Minutes/day").right(),
                ],
            )?,
            changeover_columns: columns(
                "planning-sequencing-changeovers",
                vec![
                    BuiltinColumn::new("code", "Attribute"),
                    BuiltinColumn::new("from", "From"),
                    BuiltinColumn::new("to", "To"),
                    BuiltinColumn::new("minutes", "Minutes").right(),
                ],
            )?,
            attribute_columns: columns(
                "planning-sequencing-attributes",
                vec![
                    BuiltinColumn::new("order", "Order"),
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("code", "Attribute"),
                    BuiltinColumn::new("value", "Value"),
                ],
            )?,
            rows_changed: true,
            machines_changed: true,
            changeovers_changed: true,
            attributes_changed: true,
            shown: 0,
            may_run: false,
            flash: None,
            notice: None,
            schedule: ScheduleDraft::default(),
            machine: MachineDraft::default(),
            calendar: CalendarDraft::default(),
            changeover: ChangeoverDraft::default(),
            attribute: AttributeDraft::default(),
            remove_changeover: None,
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
            "schedules_grid" => {
                let _ = self.columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.rows_changed = false;
            }
            "machines_grid" => {
                let _ = self.machine_columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.machines_changed = false;
            }
            "changeovers_grid" => {
                let _ = self.changeover_columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.changeovers_changed = false;
            }
            "attributes_grid" => {
                let _ = self.attribute_columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.attributes_changed = false;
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
            "schedule_draft" | "schedule" => {
                let values = form_values(value, "schedule")?;
                if self.schedule.mrp_run_id != text(&values, "mrp_run_id") {
                    self.attribute.planned_order_id.clear();
                    self.attribute.errors.clear();
                }
                self.schedule = ScheduleDraft {
                    mrp_run_id: text(&values, "mrp_run_id"),
                    as_of: text(&values, "as_of"),
                    horizon_days: text(&values, "horizon_days"),
                    errors: BTreeMap::new(),
                };
                if get("type") == Some("schedule_draft") {
                    return Ok(());
                }
                let input = json!({
                    "company_id": self.company,
                    "mrp_run_id": self.schedule.mrp_run_id.parse::<i64>().map_err(|_| Error::Invalid)?,
                    "as_of": self.schedule.as_of,
                    "horizon_days": integer(&values, "horizon_days", 30)?,
                });
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "schedule", operations::SCHEDULE_CREATE),
                        input,
                    )
                    .await
                {
                    Ok(value) => {
                        let answer = payload(&value);
                        self.flash = Some((
                            StatusKind::Success,
                            format!(
                                "Schedule {} placed {} jobs and left {} unscheduled.",
                                answer
                                    .get("schedule_number")
                                    .and_then(Value::as_str)
                                    .unwrap_or(""),
                                answer.get("jobs").and_then(Value::as_i64).unwrap_or(0),
                                answer
                                    .get("unscheduled")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(0)
                            ),
                        ));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.schedule.errors = fields;
                        self.notice = Some((StatusKind::Error, "Check the schedule form.".into()));
                    }
                    Err(other) => self.flash = Some((StatusKind::Error, other.to_string())),
                }
            }
            "machine" => {
                let values = form_values(value, "machine")?;
                let draft = MachineDraft {
                    machine_ref: text(&values, "machine_ref"),
                    name: text(&values, "name"),
                    work_centre_ref: text(&values, "work_centre_ref"),
                    minutes_per_day: text(&values, "minutes_per_day"),
                    errors: BTreeMap::new(),
                };
                let input = json!({
                    "company_id": self.company,
                    "machine_ref": draft.machine_ref,
                    "name": draft.name,
                    "work_centre_ref": draft.work_centre_ref,
                    "minutes_per_day": decimal(&values, "minutes_per_day")?.normalize().to_string(),
                });
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "machine", operations::MACHINE_SET),
                        input,
                    )
                    .await
                {
                    Ok(_) => {
                        self.machine = MachineDraft::default();
                        self.flash = Some((StatusKind::Success, "The machine was saved.".into()));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.machine = MachineDraft {
                            errors: fields,
                            ..draft
                        };
                    }
                    Err(other) => {
                        self.machine = draft;
                        self.flash = Some((StatusKind::Error, other.to_string()));
                    }
                }
            }
            "calendar" => {
                let values = form_values(value, "calendar")?;
                let draft = CalendarDraft {
                    machine_ref: text(&values, "machine_ref"),
                    calendar_date: text(&values, "calendar_date"),
                    available_minutes: text(&values, "available_minutes"),
                    errors: BTreeMap::new(),
                };
                let input = json!({
                    "company_id": self.company,
                    "machine_ref": draft.machine_ref,
                    "calendar_date": draft.calendar_date,
                    "available_minutes": decimal(&values, "available_minutes")?.normalize().to_string(),
                });
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "calendar", operations::CALENDAR_SET),
                        input,
                    )
                    .await
                {
                    Ok(_) => {
                        self.calendar = CalendarDraft::default();
                        self.flash =
                            Some((StatusKind::Success, "The day's capacity was saved.".into()));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.calendar = CalendarDraft {
                            errors: fields,
                            ..draft
                        };
                    }
                    Err(other) => {
                        self.calendar = draft;
                        self.flash = Some((StatusKind::Error, other.to_string()));
                    }
                }
            }
            "changeover" => {
                let values = form_values(value, "changeover")?;
                let draft = ChangeoverDraft {
                    attribute_code: text(&values, "attribute_code"),
                    from_value: text(&values, "from_value"),
                    to_value: text(&values, "to_value"),
                    minutes: text(&values, "minutes"),
                    errors: BTreeMap::new(),
                };
                let input = json!({
                    "company_id": self.company,
                    "attribute_code": draft.attribute_code,
                    "from_value": draft.from_value,
                    "to_value": draft.to_value,
                    "minutes": decimal(&values, "minutes")?.normalize().to_string(),
                });
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "changeover", operations::CHANGEOVER_SET),
                        input,
                    )
                    .await
                {
                    Ok(_) => {
                        self.changeover = ChangeoverDraft::default();
                        self.flash =
                            Some((StatusKind::Success, "The changeover was saved.".into()));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.changeover = ChangeoverDraft {
                            errors: fields,
                            ..draft
                        };
                    }
                    Err(other) => {
                        self.changeover = draft;
                        self.flash = Some((StatusKind::Error, other.to_string()));
                    }
                }
            }
            "attribute" => {
                let values = form_values(value, "attribute")?;
                let draft = AttributeDraft {
                    planned_order_id: text(&values, "planned_order_id"),
                    attribute_code: text(&values, "attribute_code"),
                    attribute_value: text(&values, "attribute_value"),
                    errors: BTreeMap::new(),
                };
                let input = json!({
                    "company_id": self.company,
                    "planned_order_id": draft.planned_order_id.parse::<i64>().map_err(|_| Error::Invalid)?,
                    "attribute_code": draft.attribute_code,
                    "attribute_value": draft.attribute_value,
                });
                match self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, "attribute", operations::ATTRIBUTE_SET),
                        input,
                    )
                    .await
                {
                    Ok(_) => {
                        self.attribute = AttributeDraft::default();
                        self.flash = Some((
                            StatusKind::Success,
                            "The sequence attribute was saved.".into(),
                        ));
                    }
                    Err(ContractError::InvalidInput(fields)) => {
                        self.attribute = AttributeDraft {
                            errors: fields,
                            ..draft
                        };
                    }
                    Err(other) => {
                        self.attribute = draft;
                        self.flash = Some((StatusKind::Error, other.to_string()));
                    }
                }
            }
            "request_remove_changeover" => {
                let key = get("key").unwrap_or_default();
                let parts: Vec<String> = serde_json::from_str(key).map_err(|_| Error::Invalid)?;
                let [code, from, to] =
                    <[String; 3]>::try_from(parts).map_err(|_| Error::Invalid)?;
                let client = db.get().await?;
                authorize(&**client, scope, self.company, RUN).await?;
                self.remove_changeover = Some((code, from, to));
            }
            "cancel_changeover" => self.remove_changeover = None,
            "remove_changeover" => {
                let Some((code, from, to)) = self.remove_changeover.clone() else {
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
                            "changeover_remove",
                            operations::CHANGEOVER_REMOVE,
                        ),
                        json!({"company_id": self.company, "attribute_code": code,
                            "from_value": from, "to_value": to}),
                    )
                    .await;
                match result {
                    Ok(_) => {
                        self.remove_changeover = None;
                        self.flash =
                            Some((StatusKind::Success, "The changeover was removed.".into()));
                    }
                    Err(other) => self.flash = Some((StatusKind::Error, other.to_string())),
                }
            }
            _ => return Err(Error::Invalid),
        }
        Ok(())
    }

    fn machine_choices(machines: &[MachineRow]) -> Vec<Choice> {
        machines
            .iter()
            .map(|machine| {
                Choice::new(
                    format!("{} · {}", machine.machine_ref, machine.name),
                    &machine.machine_ref,
                )
            })
            .collect()
    }

    fn schedule_fields(&self, runs: &[MrpRunRow]) -> Vec<Field> {
        let errors = |key: &str| self.schedule.errors.get(key).cloned().unwrap_or_default();
        vec![
            Field::in_form("schedule", "mrp_run_id")
                .id("sequencing-run")
                .label("MRP run")
                .kind(InputKind::Select)
                .prompt("Choose a recorded MRP run")
                .options(
                    runs.iter()
                        .map(|run| {
                            Choice::new(
                                format!(
                                    "{} · {} {} · {}",
                                    run.run_number,
                                    run.planned_orders,
                                    if run.planned_orders == 1 {
                                        "order"
                                    } else {
                                        "orders"
                                    },
                                    run.as_of
                                ),
                                run.id.to_string(),
                            )
                        })
                        .collect(),
                )
                .value(self.schedule.mrp_run_id.clone())
                .errors(errors("mrp_run_id"))
                .required(),
            Field::in_form("schedule", "as_of")
                .id("sequencing-as-of")
                .label("First day")
                .kind(InputKind::Date)
                .value(self.schedule.as_of.clone())
                .errors(errors("as_of"))
                .required(),
            Field::in_form("schedule", "horizon_days")
                .id("sequencing-horizon")
                .label("Horizon (days)")
                .value(self.schedule.horizon_days.clone())
                .errors(errors("horizon_days"))
                .required(),
        ]
    }

    fn machine_fields(&self) -> Vec<Field> {
        let errors = |key: &str| self.machine.errors.get(key).cloned().unwrap_or_default();
        vec![
            Field::in_form("machine", "machine_ref")
                .id("sequencing-machine-ref")
                .label("Machine")
                .value(self.machine.machine_ref.clone())
                .hint("Use an existing code to update a machine.")
                .errors(errors("machine_ref"))
                .required(),
            Field::in_form("machine", "name")
                .id("sequencing-machine-name")
                .label("Name")
                .value(self.machine.name.clone()),
            Field::in_form("machine", "work_centre_ref")
                .id("sequencing-machine-work-centre")
                .label("Work centre")
                .value(self.machine.work_centre_ref.clone()),
            Field::in_form("machine", "minutes_per_day")
                .id("sequencing-machine-minutes")
                .label("Minutes per day")
                .value(self.machine.minutes_per_day.clone())
                .hint("Leave blank for zero minutes."),
        ]
    }

    fn calendar_fields(&self, machines: &[MachineRow]) -> Vec<Field> {
        let errors = |key: &str| self.calendar.errors.get(key).cloned().unwrap_or_default();
        vec![
            Field::in_form("calendar", "machine_ref")
                .id("sequencing-calendar-machine")
                .label("Machine")
                .kind(InputKind::Select)
                .prompt("Choose a machine")
                .options(Self::machine_choices(machines))
                .value(self.calendar.machine_ref.clone())
                .errors(errors("machine_ref"))
                .required(),
            Field::in_form("calendar", "calendar_date")
                .id("sequencing-calendar-date")
                .label("Day")
                .kind(InputKind::Date)
                .value(self.calendar.calendar_date.clone())
                .errors(errors("calendar_date"))
                .required(),
            Field::in_form("calendar", "available_minutes")
                .id("sequencing-calendar-minutes")
                .label("Minutes")
                .value(self.calendar.available_minutes.clone())
                .errors(errors("available_minutes"))
                .required(),
        ]
    }

    fn changeover_fields(&self) -> Vec<Field> {
        let errors = |key: &str| self.changeover.errors.get(key).cloned().unwrap_or_default();
        vec![
            Field::in_form("changeover", "attribute_code")
                .id("sequencing-changeover-code")
                .label("Attribute")
                .value(self.changeover.attribute_code.clone())
                .errors(errors("attribute_code"))
                .required(),
            Field::in_form("changeover", "from_value")
                .id("sequencing-changeover-from")
                .label("From value")
                .value(self.changeover.from_value.clone())
                .errors(errors("from_value"))
                .required(),
            Field::in_form("changeover", "to_value")
                .id("sequencing-changeover-to")
                .label("To value")
                .value(self.changeover.to_value.clone())
                .errors(errors("to_value"))
                .required(),
            Field::in_form("changeover", "minutes")
                .id("sequencing-changeover-minutes")
                .label("Minutes")
                .value(self.changeover.minutes.clone())
                .hint("Leave blank for zero minutes."),
        ]
    }

    fn attribute_fields(&self, orders: &[PlannedOrderRow]) -> Vec<Field> {
        let errors = |key: &str| self.attribute.errors.get(key).cloned().unwrap_or_default();
        vec![
            Field::in_form("attribute", "planned_order_id")
                .id("sequencing-attribute-order")
                .label("Planned order")
                .kind(InputKind::Select)
                .prompt("Choose a planned order")
                .options(
                    orders
                        .iter()
                        .map(|order| {
                            Choice::new(
                                format!("{} · {}", order.order_number, order.item_ref),
                                order.id.to_string(),
                            )
                        })
                        .collect(),
                )
                .value(self.attribute.planned_order_id.clone())
                .errors(errors("planned_order_id"))
                .required(),
            Field::in_form("attribute", "attribute_code")
                .id("sequencing-attribute-code")
                .label("Attribute")
                .value(self.attribute.attribute_code.clone())
                .errors(errors("attribute_code"))
                .required(),
            Field::in_form("attribute", "attribute_value")
                .id("sequencing-attribute-value")
                .label("Value")
                .value(self.attribute.attribute_value.clone())
                .errors(errors("attribute_value"))
                .required(),
        ]
    }

    pub(super) async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<String> {
        let client = db.get().await?;
        authorize(&**client, scope, self.company, VIEW).await?;
        self.may_run = permits(&**client, scope, self.company, RUN).await;
        let limit = i64::try_from(self.state.page_size).map_err(|_| Error::Invalid)?;
        let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
        let (mut schedules, mut total) =
            reads::schedules(&**client, self.tenant, self.company, limit, offset).await?;
        let mut counts = PageCounts::new(
            self.state.page,
            self.state.page_size,
            u64::try_from(total).unwrap_or(0),
        );
        if self.state.clamp_to_last_page(counts.total_pages, true) {
            let offset = i64::try_from(self.state.offset()).map_err(|_| Error::Invalid)?;
            (schedules, total) =
                reads::schedules(&**client, self.tenant, self.company, limit, offset).await?;
            counts = PageCounts::new(
                self.state.page,
                self.state.page_size,
                u64::try_from(total).unwrap_or(0),
            );
        }
        self.shown = schedules.len();
        let machines = reads::machines(&**client, self.tenant, self.company).await?;
        let calendar = reads::calendar(&**client, self.tenant, self.company).await?;
        let changeovers = reads::changeovers(&**client, self.tenant, self.company).await?;
        let attributes = reads::attributes(&**client, self.tenant, self.company).await?;
        let runs = reads::mrp_runs(&**client, self.tenant, self.company, 100).await?;
        if self.schedule.mrp_run_id.is_empty() {
            if let Some(run) = runs.first() {
                self.schedule.mrp_run_id = run.id.to_string();
            }
        }
        let selected = runs
            .iter()
            .find(|run| run.id.to_string() == self.schedule.mrp_run_id);
        let orders = if let Some(run) = selected {
            reads::planned_orders(
                &**client,
                self.tenant,
                self.company,
                Some(run.id),
                crate::MAX_LIMIT,
            )
            .await?
        } else {
            Vec::new()
        };
        if self.rows_changed {
            self.columns.load(&schedules, |s| s.schedule_number.clone());
        }
        if self.machines_changed {
            self.machine_columns
                .load(&machines, |m| m.machine_ref.clone());
        }
        if self.changeovers_changed {
            self.changeover_columns.load(&changeovers, |c| {
                format!("{}/{}/{}", c.attribute_code, c.from_value, c.to_value)
            });
        }
        if self.attributes_changed {
            self.attribute_columns
                .load(&attributes, |a| a.planned_order_id.to_string());
        }
        let compact = self.columns.mode() == bilibi_ui::RowMode::Compact;

        let mut schedule_rows = Vec::with_capacity(schedules.len());
        for schedule in &schedules {
            let href = format!("/planning/sequencing/{}", schedule.id);
            let row = FlexRow::new(schedule.schedule_number.clone())
                .slot(
                    "number",
                    render(&RecordLink {
                        workspace: false,
                        kind: "planning/sequencing",
                        record_id: &schedule.schedule_number,
                        href: &href,
                        class: "",
                        body: Html::text(&schedule.schedule_number),
                    })?,
                )
                .cell("run", bilibi_ui::Cell::text(&schedule.mrp_run_number))
                .cell("as_of", bilibi_ui::Cell::text(&schedule.as_of))
                .cell(
                    "horizon",
                    bilibi_ui::Cell::text(schedule.horizon_days.to_string()),
                )
                .cell("jobs", bilibi_ui::Cell::text(schedule.jobs.to_string()))
                .cell(
                    "unscheduled",
                    bilibi_ui::Cell::text(schedule.unscheduled.to_string()),
                )
                .cell(
                    "changeover",
                    bilibi_ui::Cell::text(quantity(schedule.changeover_minutes)),
                )
                .cell(
                    "created",
                    bilibi_ui::Cell::text(if compact {
                        schedule
                            .created_at
                            .split(' ')
                            .next()
                            .unwrap_or("")
                            .to_owned()
                    } else {
                        schedule.created_at.clone()
                    }),
                );
            schedule_rows.push(row);
        }
        let mut schedules_table = FlexTable::new(
            "sequencing-schedules",
            self.columns.flex_columns(),
            schedule_rows,
        );
        self.columns.apply_to(&mut schedules_table);
        schedules_table.event = "schedules_grid";
        schedules_table.caption = "Schedules";
        schedules_table.framed = false;
        if total == 0 {
            schedules_table.empty = Some(TableEmpty::Content(Html::text("No schedules yet.")));
        }

        let mut machine_rows = Vec::with_capacity(machines.len());
        for machine in &machines {
            let row = FlexRow::new(machine.machine_ref.clone())
                .cell("machine", bilibi_ui::Cell::text(&machine.machine_ref))
                .cell("name", bilibi_ui::Cell::text(&machine.name))
                .cell(
                    "work_centre",
                    bilibi_ui::Cell::text(&machine.work_centre_ref),
                )
                .cell(
                    "capacity",
                    bilibi_ui::Cell::text(quantity(machine.minutes_per_day)),
                );
            machine_rows.push(row);
        }
        let mut machines_table = FlexTable::new(
            "sequencing-machines",
            self.machine_columns.flex_columns(),
            machine_rows,
        );
        machines_table.phone_columns = vec!["machine", "name", "work_centre", "capacity"];
        machines_table.event = "machines_grid";
        machines_table.zoom = self.machine_columns.zoom;
        machines_table.caption = "Machines";
        machines_table.framed = false;
        if machines.is_empty() {
            machines_table.empty = Some(TableEmpty::Content(Html::text("No machines yet.")));
        }

        let mut changeover_rows = Vec::with_capacity(changeovers.len());
        for changeover in &changeovers {
            let mut row = FlexRow::new(format!(
                "{}/{}/{}",
                changeover.attribute_code, changeover.from_value, changeover.to_value
            ))
            .cell("code", bilibi_ui::Cell::text(&changeover.attribute_code))
            .cell("from", bilibi_ui::Cell::text(&changeover.from_value))
            .cell("to", bilibi_ui::Cell::text(&changeover.to_value))
            .cell(
                "minutes",
                bilibi_ui::Cell::text(quantity(changeover.minutes)),
            );
            if self.may_run {
                let key = serde_json::json!([
                    changeover.attribute_code,
                    changeover.from_value,
                    changeover.to_value
                ])
                .to_string();
                row.actions = render(&IconButton {
                    id: &format!(
                        "sequencing-changeover-{}-remove",
                        item_id(&format!(
                            "{}-{}-{}",
                            changeover.attribute_code, changeover.from_value, changeover.to_value
                        ))
                    ),
                    kind: IconKind::Danger,
                    event: "request_remove_changeover",
                    name: "key",
                    value: &key,
                    ..IconButton::new("close", "Remove this changeover")
                })?;
            }
            changeover_rows.push(row);
        }
        let mut changeovers_table = FlexTable::new(
            "sequencing-changeovers",
            self.changeover_columns.flex_columns(),
            changeover_rows,
        );
        changeovers_table.phone_columns = vec!["code", "from", "to", "minutes"];
        changeovers_table.event = "changeovers_grid";
        changeovers_table.zoom = self.changeover_columns.zoom;
        changeovers_table.caption = "Changeover matrix";
        changeovers_table.framed = false;
        changeovers_table.actions = self.may_run;
        if changeovers.is_empty() {
            changeovers_table.empty = Some(TableEmpty::Content(Html::text("No changeovers yet.")));
        }

        let mut attribute_rows = Vec::with_capacity(attributes.len());
        for attribute in &attributes {
            attribute_rows.push(
                FlexRow::new(attribute.planned_order_id.to_string())
                    .cell("order", bilibi_ui::Cell::text(&attribute.order_number))
                    .cell("item", bilibi_ui::Cell::text(&attribute.item_ref))
                    .cell("code", bilibi_ui::Cell::text(&attribute.attribute_code))
                    .cell("value", bilibi_ui::Cell::text(&attribute.attribute_value)),
            );
        }
        let mut attributes_table = FlexTable::new(
            "sequencing-attributes",
            self.attribute_columns.flex_columns(),
            attribute_rows,
        );
        attributes_table.phone_columns = vec!["order", "item", "code", "value"];
        attributes_table.event = "attributes_grid";
        attributes_table.zoom = self.attribute_columns.zoom;
        attributes_table.caption = "Sequence attributes";
        attributes_table.framed = false;
        if attributes.is_empty() {
            attributes_table.empty = Some(TableEmpty::Content(Html::text(
                "No sequence attributes yet.",
            )));
        }

        let mut calendar_html = Html::EMPTY;
        if calendar.is_empty() {
            calendar_html.push(&Html::text("No daily overrides."));
        } else {
            for day in &calendar {
                calendar_html.push(&Html::text(&format!(
                    "{} {}: {} · ",
                    day.machine_ref,
                    day.calendar_date,
                    quantity(day.available_minutes)
                )));
            }
        }

        let header = render(&Header {
            title: Html::text("Machine sequencing"),
            ..Header::default()
        })?;
        let sequence_form = if self.may_run && !runs.is_empty() {
            render_form(
                "sequencing-schedule-form",
                "schedule",
                &self.schedule_fields(&runs),
                "Sequence orders",
                "Sequencing…",
                false,
            )?
        } else {
            String::new()
        };
        let no_runs_note = if runs.is_empty() {
            "<p class=\"text-sm text-ink-muted\">Record an MRP run to schedule its orders.</p>"
                .to_string()
        } else {
            String::new()
        };
        let machine_form = if self.may_run {
            render_form(
                "sequencing-machine-form",
                "machine",
                &self.machine_fields(),
                "Save machine",
                "Saving…",
                true,
            )?
        } else {
            String::new()
        };
        let calendar_form = if self.may_run && !machines.is_empty() {
            render_form(
                "sequencing-calendar-form",
                "calendar",
                &self.calendar_fields(&machines),
                "Save day capacity",
                "Saving…",
                false,
            )?
        } else {
            String::new()
        };
        let changeover_form = if self.may_run {
            render_form(
                "sequencing-changeover-form",
                "changeover",
                &self.changeover_fields(),
                "Save changeover",
                "Saving…",
                true,
            )?
        } else {
            String::new()
        };
        let attribute_form = if self.may_run && orders.is_empty() && selected.is_some() {
            Html::text("This run has no planned batch orders.").to_string()
        } else if self.may_run && !orders.is_empty() {
            render_form(
                "sequencing-attribute-form",
                "attribute",
                &self.attribute_fields(&orders),
                "Save attribute",
                "Saving…",
                false,
            )?
        } else {
            String::new()
        };

        let view = SchedulesView {
            no_company: false,
            header: header.to_string(),
            flash: flash_map(&self.flash)?,
            may_run: self.may_run,
            sequence_form,
            no_runs_note,
            schedules_table: render(&schedules_table)?.to_string(),
            schedules_pagination: pager(
                "sequencing-schedules-pagination",
                counts,
                "filters",
                "page",
            )?,
            machines_table: render(&machines_table)?.to_string(),
            machine_form,
            calendar_form,
            calendar_table: calendar_html.to_string(),
            changeovers_table: render(&changeovers_table)?.to_string(),
            changeover_form,
            attributes_table: render(&attributes_table)?.to_string(),
            attribute_form,
            dialogs: self.dialogs()?,
        };
        view.render().map_err(|_| Error::Internal)
    }

    fn dialogs(&self) -> Result<String> {
        let Some((code, from, to)) = &self.remove_changeover else {
            return Ok(String::new());
        };
        Ok(render(&ConfirmDialog {
            id: "sequencing-changeover-confirm",
            consequence: &format!("Remove the changeover {code}: {from} → {to}?"),
            detail: "A removed pair costs no changeover minutes; the sequence may then put these jobs next to each other.",
            confirm: "Remove",
            working: "Removing…",
            confirm_event: "remove_changeover",
            cancel_event: "cancel_changeover",
        })?
        .to_string())
    }
}

/// One inline form with its fields and submit button.
fn render_form(
    id: &str,
    event: &str,
    fields: &[Field],
    submit: &str,
    working: &str,
    wide: bool,
) -> Result<String> {
    let fields = fields
        .iter()
        .map(|field| {
            let html = if field.kind.is_select() {
                render(&bilibi_ui::Combobox {
                    id: field.id.clone(),
                    name: field.name.clone(),
                    label: field.label.clone(),
                    value: field.value.clone(),
                    options: field.options.clone(),
                    errors: field.errors.clone(),
                    placeholder: field.prompt.clone(),
                    attrs: field.attrs.clone(),
                    ..bilibi_ui::Combobox::default()
                })?
            } else {
                render(field)?
            };
            Ok(html.to_string())
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(render(&FormView {
        id,
        event: if event == "schedule" {
            "schedule_draft"
        } else {
            event
        },
        submit_event: if event == "schedule" { "schedule" } else { "" },
        fields,
        submit,
        working,
        wide,
    })?
    .to_string())
}

#[derive(Template)]
#[template(path = "sequencing_form.html")]
struct FormView<'a> {
    id: &'a str,
    event: &'a str,
    submit_event: &'a str,
    fields: Vec<String>,
    submit: &'a str,
    working: &'a str,
    wide: bool,
}

impl LiveState<Scope, Error> for SchedulesPage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            self.machines_changed = true;
            self.changeovers_changed = true;
            self.attributes_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => self.state = state_of(values, &SCHEDULES_SPEC)?,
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
                notice: self.notice.take(),
                ..LiveBody::default()
            })
        })
    }
}

#[derive(Template)]
#[template(path = "sequencing.html")]
pub(super) struct SchedulesView {
    no_company: bool,
    header: String,
    flash: String,
    may_run: bool,
    sequence_form: String,
    no_runs_note: String,
    schedules_table: String,
    schedules_pagination: String,
    machines_table: String,
    machine_form: String,
    calendar_form: String,
    calendar_table: String,
    changeovers_table: String,
    changeover_form: String,
    attributes_table: String,
    attribute_form: String,
    dialogs: String,
}

impl SchedulesView {
    pub(super) fn no_company() -> Self {
        Self {
            no_company: true,
            header: String::new(),
            flash: String::new(),
            may_run: false,
            sequence_form: String::new(),
            no_runs_note: String::new(),
            schedules_table: String::new(),
            schedules_pagination: String::new(),
            machines_table: String::new(),
            machine_form: String::new(),
            calendar_form: String::new(),
            calendar_table: String::new(),
            changeovers_table: String::new(),
            changeover_form: String::new(),
            attributes_table: String::new(),
            attribute_form: String::new(),
            dialogs: String::new(),
        }
    }
}
