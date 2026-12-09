//! Planning projections (`planning/projections`): the read model PLN-MRP-2
//! and PLN-SEQ-1 build on. It subscribes to Commerce, Supply Chain and
//! Factory events through the Platform event seam, keeps its own copy of
//! demand, supply, BOM/routing and stock facts, and serves them through one
//! read contract shared by the page and agents. See README.md.
mod agent;
mod contributions;
mod events;
mod project;
mod records;
mod web;

pub use contributions::{REBUILD, VIEW};
pub use records::{
    BomLine, DemandLine, ItemDetail, ItemSummary, RoutingLine, StockLine, SupplyLine,
};

use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;

pub const MODULE: &str = "planning/projections";
pub const SERVICE: &str = "planning/projections.projections";
pub const PAGES: &str = "planning/projections.pages";
pub const DEFAULT_LIMIT: i64 = 100;
pub const MAX_LIMIT: i64 = 500;

/// The read facade. Writes arrive only through the event subscriber and the
/// reviewed rebuild operation; both use the same fold in [`project`].
#[derive(Clone, Copy, Default)]
pub struct Projections;

impl Projections {
    pub async fn items(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        search: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<ItemSummary>> {
        let client = db.get().await?;
        authorize(&**client, scope, company).await?;
        records::items(&**client, scope.tenant(), company, search, limit, offset).await
    }

    pub async fn item(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        item_ref: &str,
    ) -> Result<ItemDetail> {
        let client = db.get().await?;
        authorize(&**client, scope, company).await?;
        records::item(
            &**client,
            scope.tenant(),
            company,
            item_ref,
            DEFAULT_LIMIT,
            0,
        )
        .await
    }
}

pub(crate) async fn authorize(
    client: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    company: i64,
) -> Result<()> {
    if company < 1 {
        return Err(bilibi_database::Error::NotFound);
    }
    bilibi_company::authorize_work_target(client, scope, company, VIEW).await?;
    Ok(())
}
