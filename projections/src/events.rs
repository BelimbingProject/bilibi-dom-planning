//! The inbound event subscriber. One delivery is one inbox row plus the fold
//! it drives, all in the delivery transaction: a retry re-delivers the same
//! event id, finds the inbox row and changes nothing.
use crate::project::{self, Recorded};
use bilibi_authz::SystemScope;
use bilibi_database::{Error, Result};
use bilibi_events::{Event, Subscribe, SubscriberFuture};
use tokio_postgres::Transaction;

pub(crate) struct ProjectionSubscriber;

impl Subscribe for ProjectionSubscriber {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move {
            let tenant = scope.tenant();
            let version = i32::from(event.version);
            let inserted = tx
                .query_opt(
                    "INSERT INTO planning_projections_events \
                     (tenant_id, event_id, event_name, event_version, event_key, subject, \
                      company_id, payload) \
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8) \
                     ON CONFLICT (tenant_id, event_id) DO NOTHING RETURNING id",
                    &[
                        &tenant,
                        &event.id,
                        &event.name,
                        &version,
                        &event.key,
                        &event.subject,
                        &company_of(event)?,
                        &event.payload,
                    ],
                )
                .await?;
            if inserted.is_none() {
                return Ok(Vec::new());
            }
            project::apply(
                tx,
                tenant,
                &Recorded {
                    id: event.id,
                    name: &event.name,
                    version: event.version,
                    payload: &event.payload,
                },
            )
            .await
        })
    }
}

fn company_of(event: &Event) -> Result<i64> {
    event
        .payload
        .get("company_id")
        .and_then(serde_json::Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or(Error::Invalid)
}
