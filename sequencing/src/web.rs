//! The sequencing pages: `/planning/sequencing` curates machines, their
//! calendar, sequence attributes and the changeover matrix, and records
//! schedules; `/planning/sequencing/{schedule}` is one schedule per machine
//! with firm and unfirm.
//!
//! A page never writes directly: every action goes through the same agent
//! contract (`PageContracts::submit`) that an agent calls, so the capability,
//! the owner's recheck and the audited transaction are the same at both doors.
//! A confirmation holds the job and version the server read, never a value the
//! browser sent.
mod schedule;
mod schedules;

use askama::Template;
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Error, Result};
use bilibi_tenancy::{ProofClient, Scope};
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    params, BuiltinColumn, Html, ListColumns, ListSpec, ListState, PageCounts, Pagination,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

#[derive(Clone)]
pub(crate) struct Pages {
    pub contracts: Arc<PageContracts>,
}

pub(super) fn render(fragment: &impl Template) -> Result<Html> {
    Html::render(fragment).map_err(|_| Error::Internal)
}

pub(super) fn call<'a>(
    scope: &'a Scope,
    credential: &'a str,
    event: &'a str,
    contract: &'static str,
) -> Call<'a> {
    Call {
        scope,
        credential,
        service: crate::PAGES,
        event,
        contract,
    }
}

const PAGE_SIZES: &[u64] = &[25, 50, 100];
pub(super) const SCHEDULES_DESCRIPTION: &str =
    "Finite capacity reservation and changeover sequencing of planned orders.";
pub(super) const SCHEDULE_DESCRIPTION: &str =
    "One recorded schedule: its jobs per machine and day, and what it could not place.";

pub(super) static SCHEDULES_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 25,
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("sequencing schedules spec")
});
pub(super) static JOBS_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 50,
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("sequencing jobs spec")
});
pub(super) fn state_of(query: &HashMap<String, String>, spec: &Arc<ListSpec>) -> Result<ListState> {
    ListState::parse(query, spec.clone()).map_err(|_| Error::Internal)
}

pub(super) fn columns(id: &str, builtins: Vec<BuiltinColumn>) -> Result<ListColumns> {
    ListColumns::mount(id, builtins).map_err(|_| Error::Internal)
}

pub(super) fn pager(
    id: &str,
    counts: PageCounts,
    filters_event: &str,
    page_event: &str,
) -> Result<String> {
    let mut pagination = Pagination::new(id, counts, PAGE_SIZES);
    pagination.filters_event = filters_event;
    pagination.page_event = page_event;
    Ok(pagination
        .render()
        .map_err(|_| Error::Internal)?
        .to_string())
}

/// Whether the person may use a capability here, for deciding what to draw.
/// The action itself re-proves it on its own transaction.
pub(super) async fn permits(
    client: &dyn ProofClient,
    scope: &Scope,
    company: i64,
    capability: &str,
) -> bool {
    crate::authorize(client, scope, company, capability)
        .await
        .is_ok()
}

pub(super) fn form_values(value: &Value, prefix: &str) -> Result<HashMap<String, String>> {
    params::form_values_checked(value, prefix, params::FIELD_LIMIT).map_err(Error::refused)
}

/// A stable DOM id from a record reference.
pub(super) fn item_id(item: &str) -> String {
    let mut id = String::with_capacity(item.len());
    for character in item.chars() {
        if character.is_ascii_alphanumeric() {
            id.push(character);
        } else {
            id.push('-');
            id.push_str(&format!("{:x}", character as u32));
        }
    }
    id
}

/// The operation's own answer, under the envelope when the door adds one.
pub(super) fn payload(value: &Value) -> &Value {
    value
        .get("result")
        .filter(|inner| inner.is_object())
        .unwrap_or(value)
}

pub(super) fn text(values: &HashMap<String, String>, key: &str) -> String {
    values.get(key).cloned().unwrap_or_default()
}

pub(super) fn integer(values: &HashMap<String, String>, key: &str, default: i64) -> Result<i64> {
    let raw = text(values, key);
    if raw.trim().is_empty() {
        return Ok(default);
    }
    raw.trim().parse().map_err(|_| Error::Invalid)
}

pub(super) fn decimal(
    values: &HashMap<String, String>,
    key: &str,
) -> Result<rust_decimal::Decimal> {
    use std::str::FromStr;
    let raw = text(values, key);
    if raw.trim().is_empty() {
        return Ok(rust_decimal::Decimal::ZERO);
    }
    let value = rust_decimal::Decimal::from_str(raw.trim()).map_err(|_| Error::Invalid)?;
    if value < rust_decimal::Decimal::ZERO {
        return Err(Error::Invalid);
    }
    Ok(value)
}

pub(super) fn flash_map(flash: &Option<(bilibi_ui::StatusKind, String)>) -> Result<String> {
    let Some((kind, message)) = flash else {
        return Ok(String::new());
    };
    let html = bilibi_ui::Flash {
        id: "planning-sequencing-flash",
        ..bilibi_ui::Flash::new(*kind, message)
    }
    .render()
    .map_err(|_| Error::Internal)?;
    Ok(html.to_string())
}

// --------------------------------------------------------------- page service

impl Page<Scope, Error> for Pages {
    fn title(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "schedules" => Some("Sequencing"),
            "schedule" => Some("Schedule"),
            _ => None,
        }
    }

    fn description(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "schedules" => Some(SCHEDULES_DESCRIPTION),
            _ => None,
        }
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
                    "schedule" => schedule::ScheduleView::no_company()
                        .render()
                        .map_err(|_| Error::Internal)?,
                    _ => schedules::SchedulesView::no_company()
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
                "schedules" => {
                    let html =
                        schedules::SchedulesPage::new(self.clone(), scope, company, request.query)?
                            .body(request.db, scope)
                            .await?;
                    Ok(PageBody {
                        html,
                        live: true,
                        title: None,
                    })
                }
                "schedule" => {
                    let schedule_id = request
                        .path
                        .get("schedule")
                        .and_then(|value| value.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                        .ok_or(Error::NotFound)?;
                    let mut page = schedule::SchedulePage::new(
                        self.clone(),
                        scope,
                        company,
                        schedule_id,
                        request.query,
                    )?;
                    let html = page.body(request.db, scope).await?;
                    Ok(PageBody {
                        html,
                        live: true,
                        title: Some(format!("Schedule {schedule_id}")),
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
                "schedules" => Box::new(schedules::SchedulesPage::new(
                    self.clone(),
                    scope,
                    company,
                    request.query,
                )?),
                "schedule" => {
                    let schedule_id = request
                        .path
                        .get("schedule")
                        .and_then(|value| value.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                        .ok_or(Error::NotFound)?;
                    Box::new(schedule::SchedulePage::new(
                        self.clone(),
                        scope,
                        company,
                        schedule_id,
                        request.query,
                    )?)
                }
                _ => return Ok(None),
            };
            Ok(Some(state))
        })
    }
}
