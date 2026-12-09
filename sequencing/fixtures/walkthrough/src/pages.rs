//! Rendering the sequencing pages in the walkthrough, exactly as the web host calls
//! them, so the proof reads the HTML a planner would see.
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;

pub(super) async fn render_schedules(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    who: &Scope,
) -> Result<String> {
    let path = std::collections::HashMap::new();
    let query = std::collections::HashMap::new();
    let body = pages
        .0
        .render(bilibi_ui::page::PageRequest {
            db,
            operation: "schedules",
            scope: Some(who),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?;
    Ok(body.html)
}

pub(super) async fn render_schedule(
    db: &mut Db,
    pages: &PageService<Scope, Error>,
    who: &Scope,
    schedule_id: i64,
) -> Result<String> {
    let path = std::collections::HashMap::from([("schedule".to_string(), schedule_id.to_string())]);
    let query = std::collections::HashMap::new();
    let body = pages
        .0
        .render(bilibi_ui::page::PageRequest {
            db,
            operation: "schedule",
            scope: Some(who),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?;
    Ok(body.html)
}
