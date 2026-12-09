//! `DATABASE_URL=… cargo run -p bilibi-planning-sequencing-walkthrough`
#[tokio::main]
async fn main() -> bilibi_database::Result<()> {
    let url = std::env::var("DATABASE_URL").map_err(|_| bilibi_database::Error::Invalid)?;
    bilibi_planning_sequencing_walkthrough::run(&url).await
}
