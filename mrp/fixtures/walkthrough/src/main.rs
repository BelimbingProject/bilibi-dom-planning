//! `DATABASE_URL=… cargo run -p bilibi-planning-mrp-walkthrough`
#[tokio::main]
async fn main() -> bilibi_database::Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| bilibi_database::Error::Invalid)?;
    bilibi_planning_mrp_walkthrough::run(&url).await
}
