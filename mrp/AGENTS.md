# Project agent memory

- MRP reads Planning's own projections and never another Domain's tables or crate. The only outward step is firming a planned order, through an optional port (`base/ports`) or Planning's own event (`base/events`); do not add a Cargo edge or SQL to the owning Domain.
- The engine is pure: `engine::plan` takes a `Snapshot` and returns a `Plan`. Load inputs in `inputs.rs`, store results in `writes.rs`, and keep quantities as `rust_decimal::Decimal` throughout; never round in SQL and never use `f64`.
- A run, its lines, messages and planned orders are written inside one `MutationTransaction` from the run contract's `commit`. Do not write them from the page, a subscriber or a background task: the page calls the same contract agents call.
- Firm and cancel lock the planned-order row (`FOR UPDATE`), recheck the company and capability on that transaction, and compare the version the caller read. Never trust an order id, company or version from the browser without that lock and check.
- A make item with no BOM lines is reported as `no_bom`; never let a missing BOM read as zero components. The BOM input is `Snapshot.bom`, filled from `planning_projections_bom` today.
- Sales demand has no requested date in the projections, so independent demand is dated at the horizon end. If a publisher later carries a due date, add it to the projection and the snapshot instead of guessing per item.
