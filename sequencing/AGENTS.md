# Project agent memory

- The engine is pure: `engine::sequence` takes a `Snapshot` and returns a `Sequence`. Load inputs in `inputs.rs`, store results in `writes.rs`, and keep minutes as `rust_decimal::Decimal`; never use `f64`.
- Every job is placed or reported: `placements + unscheduled == jobs read`. Never filter a job out without an `Unscheduled` row and a reason.
- Capacity is per machine and day, and counts job minutes plus the changeover minutes of the chosen order. A day's capacity is its calendar row, else the machine default; 0 closes it.
- A job's minutes and work centre come from `planning_projections_routing`, matched to a machine by `work_centre_ref`. Factory publishes no routing event yet, so an absent operation is reported (`no_routing`), never given silent zero minutes or a guessed machine.
- A schedule, its jobs and their placements are written inside one `MutationTransaction` from the schedule contract's `commit`. Do not write them from the page, a subscriber or a background task: the page calls the same contract agents call.
- Firm and unfirm lock the job row (`FOR UPDATE`), recheck the company and capability on that transaction, compare the version the caller read, and (firm) check the planned order is still planned and no other schedule holds it firmed. Never trust a job id, company or version from the browser without that lock and check.
- A firm is a capacity reservation: the job keeps its machine and day in later schedules. The partial unique index is the backstop; the lock check gives the readable refusal.
