//! One schedule: its jobs per machine and day, with firm and unfirm, and what
//! it could not place.
use super::{
    columns, flash_map, item_id, permits, render, state_of, Pages, JOBS_SPEC, SCHEDULE_DESCRIPTION,
};
use crate::{
    authorize, operations, quantity,
    reads::{self, JobRow},
    FIRM, PAGES, VIEW,
};
use askama::Template;
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    params, Badge, BadgeKind, BuiltinColumn, ConfirmDialog, FlexRow, FlexTable, Header, Html,
    IconButton, IconKind, ListColumns, ListState, StatusKind, TableEmpty,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

enum Confirm {
    Firm(JobRow),
    Unfirm(JobRow),
}

pub(super) struct SchedulePage {
    pages: Pages,
    tenant: i64,
    company: i64,
    schedule_id: i64,
    state: ListState,
    columns: ListColumns,
    unscheduled_columns: ListColumns,
    rows_changed: bool,
    shown: usize,
    may_firm: bool,
    flash: Option<(StatusKind, String)>,
    notice: String,
    confirm: Option<Confirm>,
}

impl SchedulePage {
    pub(super) fn new(
        pages: Pages,
        scope: &Scope,
        company: i64,
        schedule_id: i64,
        query: &HashMap<String, String>,
    ) -> Result<Self> {
        Ok(Self {
            pages,
            tenant: scope.tenant(),
            company,
            schedule_id,
            state: state_of(query, &JOBS_SPEC)?,
            columns: columns(
                "planning-sequencing-jobs",
                vec![
                    BuiltinColumn::new("position", "Seq"),
                    BuiltinColumn::new("order", "Order"),
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("operation", "Op"),
                    BuiltinColumn::new("day", "Day"),
                    BuiltinColumn::new("minutes", "Minutes"),
                    BuiltinColumn::new("changeover", "Changeover"),
                    BuiltinColumn::new("capacity", "Used/Capacity"),
                    BuiltinColumn::new("over", "Capacity"),
                    BuiltinColumn::new("attributes", "Attributes"),
                    BuiltinColumn::new("firm", "Reserved"),
                ],
            )?,
            unscheduled_columns: columns(
                "planning-sequencing-unscheduled",
                vec![
                    BuiltinColumn::new("order", "Order"),
                    BuiltinColumn::new("item", "Item"),
                    BuiltinColumn::new("operation", "Op"),
                    BuiltinColumn::new("minutes", "Minutes"),
                    BuiltinColumn::new("reason", "Reason"),
                    BuiltinColumn::new("detail", "Detail"),
                ],
            )?,
            rows_changed: true,
            shown: 0,
            may_firm: false,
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
            "jobs_grid" => {
                let _ = self.columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.rows_changed = false;
            }
            "unscheduled_grid" => {
                let _ = self.unscheduled_columns.handle(
                    &params::string_values_checked(value, params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                self.rows_changed = false;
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
            "request_firm" | "request_unfirm" => {
                let id = get("key")
                    .unwrap_or_default()
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                let client = db.get().await?;
                authorize(&**client, scope, self.company, FIRM).await?;
                let job = reads::job(&**client, self.tenant, self.company, id).await?;
                self.confirm = Some(if get("type") == Some("request_firm") {
                    Confirm::Firm(job)
                } else {
                    Confirm::Unfirm(job)
                });
            }
            "cancel_confirm" => self.confirm = None,
            "firm" | "unfirm" => {
                let action = get("type").unwrap_or_default();
                let Some(confirm) = self.confirm.take() else {
                    return Ok(());
                };
                let job = match confirm {
                    Confirm::Firm(job) if action == "firm" => job,
                    Confirm::Unfirm(job) if action == "unfirm" => job,
                    other => {
                        self.confirm = Some(other);
                        return Ok(());
                    }
                };
                let contract = if action == "firm" {
                    operations::JOB_FIRM
                } else {
                    operations::JOB_UNFIRM
                };
                let result = self
                    .pages
                    .contracts
                    .submit(
                        db,
                        &Self::call(scope, credential, action, contract),
                        json!({"company_id": self.company, "job_id": job.id, "version": job.version}),
                    )
                    .await;
                match result {
                    Ok(_) => {
                        self.flash = Some((
                            StatusKind::Success,
                            if action == "firm" {
                                format!("{} reserves its machine and day.", job.order_number)
                            } else {
                                format!("{} was released.", job.order_number)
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

    fn job_actions(&self, job: &JobRow) -> Result<Html> {
        if !self.may_firm || job.status != "scheduled" {
            return Ok(Html::EMPTY);
        }
        let firmed = job.firm_state == "firmed";
        render(&IconButton {
            id: &format!(
                "sequencing-job-{}-{}",
                job.id,
                if firmed { "unfirm" } else { "firm" }
            ),
            kind: IconKind::Neutral,
            event: if firmed {
                "request_unfirm"
            } else {
                "request_firm"
            },
            name: "key",
            value: &job.id.to_string(),
            ..IconButton::new(
                if firmed { "lock-open" } else { "lock-closed" },
                if firmed {
                    "Release this reservation"
                } else {
                    "Firm this job"
                },
            )
        })
    }

    pub(super) async fn body(&mut self, db: &mut Db, scope: &Scope) -> Result<String> {
        let client = db.get().await?;
        authorize(&**client, scope, self.company, VIEW).await?;
        self.may_firm = permits(&**client, scope, self.company, FIRM).await;
        let schedule =
            reads::schedule(&**client, self.tenant, self.company, self.schedule_id).await?;
        let jobs = reads::jobs(&**client, self.tenant, self.company, self.schedule_id).await?;
        let unscheduled =
            reads::unscheduled(&**client, self.tenant, self.company, self.schedule_id).await?;
        let day_plans: BTreeMap<(String, String), &crate::DayRow> = schedule
            .days
            .iter()
            .map(|day| ((day.machine_ref.clone(), day.day.clone()), day))
            .collect();
        self.shown = jobs.len() + unscheduled.len();
        if self.rows_changed {
            self.columns.load(&jobs, |job| {
                format!("{}-{}", job.order_number, job.operation_number)
            });
            self.unscheduled_columns.load(&unscheduled, |job| {
                format!("{}-{}", job.order_number, job.operation_number)
            });
        }

        let mut by_machine: BTreeMap<String, Vec<&JobRow>> = BTreeMap::new();
        for job in &jobs {
            by_machine
                .entry(job.machine_ref.clone())
                .or_default()
                .push(job);
        }
        let mut sections = Vec::new();
        for (machine_ref, machine_jobs) in &by_machine {
            let mut rows = Vec::with_capacity(machine_jobs.len());
            for job in machine_jobs {
                let plan = job
                    .sequence_day
                    .as_ref()
                    .and_then(|day| day_plans.get(&(job.machine_ref.clone(), day.clone())))
                    .copied();
                let mut row =
                    FlexRow::new(format!("{}-{}", job.order_number, job.operation_number))
                        .cell(
                            "position",
                            bilibi_ui::Cell::text(job.position.unwrap_or_default().to_string()),
                        )
                        .cell("order", bilibi_ui::Cell::text(&job.order_number))
                        .cell("item", bilibi_ui::Cell::text(&job.item_ref))
                        .cell(
                            "operation",
                            bilibi_ui::Cell::text(job.operation_number.to_string()),
                        )
                        .cell(
                            "day",
                            bilibi_ui::Cell::text(job.sequence_day.clone().unwrap_or_default()),
                        )
                        .cell("minutes", bilibi_ui::Cell::text(quantity(job.minutes)))
                        .cell(
                            "changeover",
                            bilibi_ui::Cell::text(quantity(job.changeover_minutes)),
                        )
                        .cell(
                            "capacity",
                            bilibi_ui::Cell::text(match plan {
                                Some(day) => format!(
                                    "{}/{}",
                                    quantity(day.minutes + day.changeover_minutes),
                                    quantity(day.capacity)
                                ),
                                None => "-".to_string(),
                            }),
                        )
                        .slot("over", render(&day_badge(plan))?)
                        .cell(
                            "attributes",
                            bilibi_ui::Cell::text(if job.attributes.is_empty() {
                                "None".to_string()
                            } else {
                                job.attributes.clone()
                            }),
                        )
                        .slot("firm", render(&firm_badge(job))?);
                row.actions = self.job_actions(job)?;
                row.dom_id = Some(format!("sequencing-job-{}", job.id));
                rows.push(row);
            }
            let table_id = format!("sequencing-jobs-{}", item_id(machine_ref));
            let mut table = FlexTable::new(&table_id, self.columns.flex_columns(), rows);
            table.event = "jobs_grid";
            table.zoom = self.columns.zoom;
            table.suggestions = self.columns.flex_suggestions();
            table.add_query = &self.columns.add_query;
            table.caption = "Jobs";
            table.framed = false;
            table.actions = self.may_firm;
            table.phone_columns = vec!["day", "order", "minutes", "over", "firm"];
            sections.push(MachineSection {
                machine_ref: machine_ref.clone(),
                table: render(&table)?.to_string(),
            });
        }

        let mut unscheduled_rows = Vec::with_capacity(unscheduled.len());
        for job in &unscheduled {
            let mut row = FlexRow::new(format!("{}-{}", job.order_number, job.operation_number))
                .cell("order", bilibi_ui::Cell::text(&job.order_number))
                .cell("item", bilibi_ui::Cell::text(&job.item_ref))
                .cell(
                    "operation",
                    bilibi_ui::Cell::text(job.operation_number.to_string()),
                )
                .cell("minutes", bilibi_ui::Cell::text(quantity(job.minutes)))
                .cell("reason", bilibi_ui::Cell::text(reason_label(&job.reason)))
                .cell("detail", bilibi_ui::Cell::text(&job.detail));
            row.dom_id = Some(format!("sequencing-unscheduled-{}", job.id));
            unscheduled_rows.push(row);
        }
        let mut unscheduled_table = FlexTable::new(
            "sequencing-unscheduled",
            self.unscheduled_columns.flex_columns(),
            unscheduled_rows,
        );
        unscheduled_table.event = "unscheduled_grid";
        unscheduled_table.zoom = self.unscheduled_columns.zoom;
        unscheduled_table.caption = "Unscheduled";
        unscheduled_table.framed = false;
        if unscheduled.is_empty() {
            unscheduled_table.empty = Some(TableEmpty::Content(Html::text(
                "Every job was placed inside capacity.",
            )));
        }

        let facts = [
            ("MRP run", schedule.mrp_run_number.clone()),
            ("First day", schedule.as_of.clone()),
            ("Horizon", format!("{} days", schedule.horizon_days)),
            ("Jobs", schedule.jobs.to_string()),
            ("Unscheduled", schedule.unscheduled.to_string()),
            (
                "Changeover",
                format!("{} minutes", quantity(schedule.changeover_minutes)),
            ),
            ("Recorded", schedule.created_at.clone()),
        ]
        .iter()
        .map(|(label, value)| format!("{label}: {value} · "))
        .collect::<String>();

        let header = render(&Header {
            title: Html::text(&format!("Schedule {}", schedule.schedule_number)),
            subtitle: SCHEDULE_DESCRIPTION,
            actions: render(&bilibi_ui::Button {
                href: "/planning/sequencing",
                body: Html::text("All schedules"),
                ..bilibi_ui::Button::default()
            })?,
            ..Header::default()
        })?;
        let view = ScheduleView {
            no_company: false,
            header: header.to_string(),
            flash: flash_map(&self.flash)?,
            notice: self.notice.clone(),
            facts,
            machines: sections,
            machines_empty: by_machine.is_empty(),
            unscheduled_table: render(&unscheduled_table)?.to_string(),
            dialogs: self.dialogs()?,
        };
        view.render().map_err(|_| Error::Internal)
    }

    fn dialogs(&self) -> Result<String> {
        let Some(confirm) = &self.confirm else {
            return Ok(String::new());
        };
        let (job, firm) = match confirm {
            Confirm::Firm(job) => (job, true),
            Confirm::Unfirm(job) => (job, false),
        };
        Ok(render(&ConfirmDialog {
            id: "sequencing-job-confirm",
            consequence: &if firm {
                format!("Firm {} on {}?", job.order_number, job.machine_ref)
            } else {
                format!("Release {} on {}?", job.order_number, job.machine_ref)
            },
            detail: if firm {
                "Firming reserves this job's machine and day, so later schedule runs keep it there. It does not create anything outside Planning."
            } else {
                "Releasing the reservation lets a later schedule run move this job again."
            },
            confirm: if firm { "Firm" } else { "Release" },
            working: if firm { "Firming…" } else { "Releasing…" },
            confirm_event: if firm { "firm" } else { "unfirm" },
            cancel_event: "cancel_confirm",
        })?
        .to_string())
    }
}

fn reason_label(reason: &str) -> &str {
    match reason {
        "no_routing" => "No routing",
        "no_machine" => "No machine",
        "no_minutes" => "No minutes",
        "too_large" => "Larger than a day",
        "capacity" => "No capacity",
        "job_limit" => "Job limit",
        "precedence" => "Precedence",
        "firmed_elsewhere" => "Firmed elsewhere",
        _ => "Reason",
    }
}

fn firm_badge(job: &JobRow) -> Badge<'_> {
    if job.firm_state == "firmed" {
        Badge::status(BadgeKind::Success, "Reserved")
    } else {
        Badge::status(BadgeKind::Plain, "Open")
    }
}

fn day_badge(plan: Option<&crate::DayRow>) -> Badge<'_> {
    match plan {
        Some(day) if day.over_capacity => Badge::status(BadgeKind::Warning, "Over capacity"),
        Some(_) => Badge::status(BadgeKind::Plain, "Within capacity"),
        None => Badge::status(BadgeKind::Plain, "No day"),
    }
}

impl LiveState<Scope, Error> for SchedulePage {
    fn update<'a>(&'a mut self, request: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            self.rows_changed = true;
            match request.input {
                LiveInput::Refresh => {}
                LiveInput::Params(values) => self.state = state_of(values, &JOBS_SPEC)?,
                LiveInput::Event(value) => {
                    self.event(request.db, request.scope, request.credential, value)
                        .await?
                }
            }
            let html = self.body(request.db, request.scope).await?;
            Ok(LiveBody {
                html,
                rows: self.shown,
                notice: self.notice.clone(),
                ..LiveBody::default()
            })
        })
    }
}

pub(super) struct MachineSection {
    pub machine_ref: String,
    pub table: String,
}

#[derive(Template)]
#[template(path = "sequence.html")]
pub(super) struct ScheduleView {
    no_company: bool,
    header: String,
    flash: String,
    notice: String,
    facts: String,
    machines: Vec<MachineSection>,
    machines_empty: bool,
    unscheduled_table: String,
    dialogs: String,
}

impl ScheduleView {
    pub(super) fn no_company() -> Self {
        Self {
            no_company: true,
            header: String::new(),
            flash: String::new(),
            notice: String::new(),
            facts: String::new(),
            machines: Vec::new(),
            machines_empty: true,
            unscheduled_table: String::new(),
            dialogs: String::new(),
        }
    }
}
