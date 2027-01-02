//! The MRP pages: `/planning/mrp` records runs and item policies, and
//! `/planning/mrp/{run}` one run's planned orders with firm and cancel.
//!
//! A page never writes directly: every action goes through the same agent
//! contract (`PageContracts::submit`) that an agent calls, so the capability,
//! the owner's recheck and the audited transaction are the same at both doors.
//! A confirmation holds the order and version the server read, never a value
//! the browser sent.
mod run;
mod runs;

use askama::Template;
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Error, Result};
use bilibi_tenancy::{ProofClient, Scope};
use bilibi_ui::{
    page::{LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest},
    params, BuiltinColumn, Html, ListColumns, ListSpec, ListState, PageCounts, Pagination,
    StatusKind,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{
    collections::HashMap,
    str::FromStr,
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
pub(super) const RUNS_DESCRIPTION: &str =
    "Multi-level BOM explosion into planned batch, purchase and transfer orders.";

static RUNS_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 25,
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("MRP runs spec")
});
static ORDERS_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        page_sizes: PAGE_SIZES.to_vec(),
        default_page_size: 50,
        omit_defaults: true,
        ..ListSpec::default()
    }
    .shared()
    .expect("MRP orders spec")
});

fn state_of(query: &HashMap<String, String>, spec: &Arc<ListSpec>) -> Result<ListState> {
    ListState::parse(query, spec.clone()).map_err(|_| Error::Internal)
}

pub(super) fn columns(id: &str, builtins: Vec<BuiltinColumn>) -> Result<ListColumns> {
    ListColumns::mount(id, builtins).map_err(|_| Error::Internal)
}

fn pager(id: &str, counts: PageCounts, filters_event: &str, page_event: &str) -> Result<String> {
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

fn form_values(value: &Value, prefix: &str) -> Result<HashMap<String, String>> {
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

fn text(values: &HashMap<String, String>, key: &str) -> String {
    values.get(key).cloned().unwrap_or_default()
}

fn decimal(values: &HashMap<String, String>, key: &str) -> Result<Decimal> {
    let raw = text(values, key);
    if raw.trim().is_empty() {
        return Ok(Decimal::ZERO);
    }
    let value = Decimal::from_str(raw.trim()).map_err(|_| Error::Invalid)?;
    if value < Decimal::ZERO {
        return Err(Error::Invalid);
    }
    Ok(value)
}

fn integer(values: &HashMap<String, String>, key: &str, default: i64) -> Result<i64> {
    let raw = text(values, key);
    if raw.trim().is_empty() {
        return Ok(default);
    }
    raw.trim().parse().map_err(|_| Error::Invalid)
}

fn flash_map(flash: &Option<(StatusKind, String)>) -> Result<String> {
    let Some((kind, message)) = flash else {
        return Ok(String::new());
    };
    let html = bilibi_ui::Flash {
        id: "planning-mrp-flash",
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
            "runs" => Some("MRP"),
            "run" => Some("MRP run"),
            _ => None,
        }
    }

    fn description(&self, operation: &str) -> Option<&'static str> {
        match operation {
            "runs" => Some(RUNS_DESCRIPTION),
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
                    "run" => run::RunView::no_company()
                        .render()
                        .map_err(|_| Error::Internal)?,
                    _ => runs::RunsView::no_company()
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
                "runs" => {
                    let html = runs::RunsPage::new(self.clone(), scope, company, request.query)?
                        .body(request.db, scope)
                        .await?;
                    Ok(PageBody {
                        html,
                        live: true,
                        title: None,
                    })
                }
                "run" => {
                    let run_id = request
                        .path
                        .get("run")
                        .and_then(|value| value.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                        .ok_or(Error::NotFound)?;
                    let mut page =
                        run::RunPage::new(self.clone(), scope, company, run_id, request.query)?;
                    let html = page.body(request.db, scope).await?;
                    Ok(PageBody {
                        html,
                        live: true,
                        title: Some(format!("Run {run_id}")),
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
                "runs" => Box::new(runs::RunsPage::new(
                    self.clone(),
                    scope,
                    company,
                    request.query,
                )?),
                "run" => {
                    let run_id = request
                        .path
                        .get("run")
                        .and_then(|value| value.parse::<i64>().ok())
                        .filter(|id| *id > 0)
                        .ok_or(Error::NotFound)?;
                    Box::new(run::RunPage::new(
                        self.clone(),
                        scope,
                        company,
                        run_id,
                        request.query,
                    )?)
                }
                _ => return Ok(None),
            };
            Ok(Some(state))
        })
    }
}
